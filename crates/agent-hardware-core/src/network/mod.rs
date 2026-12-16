//! A network adapter's far side: the small network at the other end of its cable, which the
//! daemon runs and the agent controls. It is not the host's real network. [`Lan`] takes the
//! host's Ethernet frames and returns the frames for the host, whatever carries them (a USB
//! NCM function, a VM's NIC); [`NetworkState`] is what the agent set: the link, its
//! conditions, the fake hosts, and the DNS and flow rules.
//!
//! Nothing here keeps time or picks random numbers by itself. The caller passes the time in
//! microseconds, and losses come from a generator seeded at plug time, so the code builds for
//! wasm and a run can be repeated.

mod dhcp;
mod dns;
mod lan;
mod pcap;
mod portal;
mod responder;
mod tcp;
mod uplink;
mod wire;

pub use lan::Lan;
pub use lan::NetEvent;
pub use pcap::Capture;
pub use uplink::{Uplink, UplinkRead, UplinkStatus};

use crate::{Error, Result};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::json;
use std::collections::BTreeMap;
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

named_enum!(
    /// What the adapter's DHCP lease and router advertisement give the host, and so how much
    /// of the host's own traffic it can take. `link`: an address and nothing else, so the host
    /// reaches the subnet only, and its traffic and DNS stay where they were. `domain`: the
    /// address, plus this network's DNS server for names under its own domain only.
    /// `default`: a default gateway and DNS server, so the adapter becomes the host's way to
    /// the network.
    RouteMode, "route mode" {
    Link => "link",
    Domain => "domain",
    Default => "default",
});

named_enum!(
    /// What lies past the far side. `none`: nothing, so only its fake hosts, rules and portal
    /// answer. `nat`: the internet, through the daemon's own sockets, for the flows the rules
    /// allow.
    Internet, "internet" {
    Off => "none",
    Nat => "nat",
});

named_enum!(
    /// Which IP versions the far side offers.
    IpMode, "IP mode" {
    V4 => "v4" | "ipv4",
    V6 => "v6" | "ipv6",
    Dual => "dual",
});

impl IpMode {
    pub fn v4(self) -> bool {
        matches!(self, IpMode::V4 | IpMode::Dual)
    }

    pub fn v6(self) -> bool {
        matches!(self, IpMode::V6 | IpMode::Dual)
    }
}

named_enum!(
    /// What happens to a connection a flow rule matches. `allow` lets it through to whatever
    /// listens there (an HTTP route), and is refused as a closed port is where nothing does.
    /// `refuse` refuses it at once: a TCP reset, or ICMP port unreachable for UDP. `drop`
    /// sends nothing back, so the app waits until it gives up. `reset-after` lets a TCP
    /// connection work until the host has received the rule's number of bytes, then resets
    /// it, as a connection that breaks partway through.
    FlowAction, "flow action" {
    Allow => "allow",
    Refuse => "refuse",
    Drop => "drop",
    ResetAfter => "reset-after",
});

named_enum!(
    /// A captive portal's state, as the agent sets it. `closed` redirects plain HTTP to the
    /// portal's page and refuses every other flow; `open` lets the network be used.
    PortalState, "portal state" {
    Closed => "closed",
    Open => "open",
});

named_enum!(
    /// A DNS answer that is not an address. `timeout` sends no answer at all, so the host's
    /// resolver times out.
    DnsFailure, "DNS failure" {
    NxDomain => "nxdomain",
    ServFail => "servfail",
    Timeout => "timeout",
});

/// An IPv4 subnet: a base address and a prefix length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Subnet {
    pub base: Ipv4Addr,
    pub prefix: u8,
}

/// The fake hosts' addresses start here, in the subnet's numbering.
const FIRST_HOST: u32 = 10;
/// The host's DHCP lease comes from here up.
pub(crate) const FIRST_LEASE: u32 = 100;
const LAST_LEASE: u32 = 199;

impl Subnet {
    /// Room for the gateway, the fake hosts and the leases: at least a /24.
    pub const MAX_PREFIX: u8 = 24;
    pub const MIN_PREFIX: u8 = 16;

    /// RFC 2544's benchmarking range, 198.18.0.0/15, where the default subnet is taken from:
    /// set aside for testing, so it rarely clashes with a real network.
    pub const POOL: Subnet = Subnet {
        base: Ipv4Addr::new(198, 18, 0, 0),
        prefix: 15,
    };

    pub fn parse(text: &str) -> Result<Subnet> {
        let bad = || {
            Error::invalid(format!(
                "'{text}' is not an IPv4 subnet such as 198.18.5.0/24"
            ))
        };
        let (address, prefix) = text.trim().split_once('/').ok_or_else(bad)?;
        let address: Ipv4Addr = address.parse().map_err(|_| bad())?;
        let prefix: u8 = prefix.parse().map_err(|_| bad())?;
        if !(Self::MIN_PREFIX..=Self::MAX_PREFIX).contains(&prefix) {
            return Err(Error::invalid(format!(
                "a network's subnet is a /{} to a /{}: room for the gateway, fake hosts from .{FIRST_HOST} and leases from .{FIRST_LEASE}",
                Self::MIN_PREFIX,
                Self::MAX_PREFIX
            )));
        }
        let subnet = Subnet::new(address, prefix);
        if subnet.base != address {
            return Err(Error::invalid(format!(
                "{text} has host bits set: the subnet is {subnet}"
            )));
        }
        Ok(subnet)
    }

    pub fn new(address: Ipv4Addr, prefix: u8) -> Subnet {
        Subnet {
            base: Ipv4Addr::from(u32::from(address) & mask(prefix)),
            prefix,
        }
    }

    pub fn mask(&self) -> Ipv4Addr {
        Ipv4Addr::from(mask(self.prefix))
    }

    pub fn broadcast(&self) -> Ipv4Addr {
        Ipv4Addr::from(u32::from(self.base) | !mask(self.prefix))
    }

    pub fn contains(&self, ip: Ipv4Addr) -> bool {
        u32::from(ip) & mask(self.prefix) == u32::from(self.base)
    }

    pub fn overlaps(&self, other: &Subnet) -> bool {
        let shorter = self.prefix.min(other.prefix);
        u32::from(self.base) & mask(shorter) == u32::from(other.base) & mask(shorter)
    }

    /// The address `offset` into the subnet: 1 is the gateway.
    pub fn at(&self, offset: u32) -> Ipv4Addr {
        Ipv4Addr::from(u32::from(self.base) + offset)
    }

    pub fn gateway(&self) -> Ipv4Addr {
        self.at(1)
    }

    /// The first /24 of [`Subnet::POOL`] that none of the host's routes covers. A default
    /// route (prefix 0) covers everything and so is passed over: our own subnet is more
    /// specific than it, and wins for its own addresses.
    pub fn choose(routes: &[Subnet]) -> Result<Subnet> {
        (0..512u32)
            .map(|n| Subnet {
                base: Ipv4Addr::from(u32::from(Self::POOL.base) + (n << 8)),
                prefix: 24,
            })
            .find(|s| {
                !routes
                    .iter()
                    .filter(|r| r.prefix > 0)
                    .any(|r| r.overlaps(s))
            })
            .ok_or_else(|| {
                Error::invalid(
                    "every /24 of 198.18.0.0/15 is in use on this computer: give one with --subnet",
                )
            })
    }
}

fn mask(prefix: u8) -> u32 {
    if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix as u32)
    }
}

impl fmt::Display for Subnet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.base, self.prefix)
    }
}

impl Serialize for Subnet {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

/// An Ethernet address.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Mac(pub [u8; 6]);

impl Mac {
    /// Locally administered unicast addresses (IEEE 802 bit 1 of the first octet set, bit 0
    /// clear) that start 02:41:48, "AH" after the 0x02, so they read as ours (principle 10).
    const OURS: [u8; 3] = [0x02, 0x41, 0x48];

    pub fn parse(text: &str) -> Result<Mac> {
        let bad = || {
            Error::invalid(format!(
                "'{text}' is not a MAC address such as 02:41:48:00:00:01"
            ))
        };
        let parts: Vec<&str> = text.trim().split([':', '-']).collect();
        if parts.len() != 6 {
            return Err(bad());
        }
        let mut mac = [0u8; 6];
        for (byte, part) in mac.iter_mut().zip(parts) {
            if part.len() != 2 {
                return Err(bad());
            }
            *byte = u8::from_str_radix(part, 16).map_err(|_| bad())?;
        }
        if mac[0] & 1 != 0 {
            return Err(Error::invalid(format!(
                "{text} is a group (multicast) address; an adapter's is unicast"
            )));
        }
        if mac == [0; 6] {
            return Err(Error::invalid("00:00:00:00:00:00 is no adapter's address"));
        }
        Ok(Mac(mac))
    }

    /// The `n`th of a few addresses a backend reuses, whatever the device's id, where the OS
    /// keeps something for each address it sees: macOS a network service and an `enN` name
    /// for each new Ethernet interface, kept after unplug. `0xEE` is not a gateway's fourth
    /// octet, which is the subnet's second (198.18.0.0/15: 0x12 or 0x13).
    pub fn of_slot(n: u8) -> Mac {
        Mac([Self::OURS[0], Self::OURS[1], Self::OURS[2], 0xEE, 0x00, n])
    }

    /// The host's adapter, from the device's serial.
    pub fn of_adapter(serial: &str) -> Mac {
        let h = fnv(serial.as_bytes()).to_be_bytes();
        let mut mac = Mac([
            Self::OURS[0],
            Self::OURS[1],
            Self::OURS[2],
            h[0],
            h[1],
            h[2],
        ]);
        // Never the gateway's, which ends 0x01 after the subnet's two middle octets.
        if mac.0[5] == 0x01 {
            mac.0[5] = 0x02;
        }
        mac
    }

    /// The far side's gateway. The same subnet gets the same address, so Windows and
    /// NetworkManager, which know a network by its gateway's MAC address, remember one
    /// network rather than one a plug.
    pub fn of_gateway(subnet: &Subnet) -> Mac {
        let o = subnet.base.octets();
        Mac([
            Self::OURS[0],
            Self::OURS[1],
            Self::OURS[2],
            o[1],
            o[2],
            0x01,
        ])
    }

    /// Twelve hex digits, as the iMACAddress string of a USB network function wants (CDC ECM
    /// 1.2 table 3).
    pub fn hex(&self) -> String {
        self.0.iter().map(|b| format!("{b:02X}")).collect()
    }
}

impl fmt::Display for Mac {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [a, b, c, d, e, g] = self.0;
        write!(f, "{a:02x}:{b:02x}:{c:02x}:{d:02x}:{e:02x}:{g:02x}")
    }
}

impl Serialize for Mac {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

fn fnv(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0x811c_9dc5u32, |h, b| {
        (h ^ *b as u32).wrapping_mul(0x0100_0193)
    })
}

/// A unique local /64 (RFC 4193) from the device's serial: fd, a 40-bit global id, a zero
/// subnet id.
pub fn ula_prefix(serial: &str) -> Ipv6Addr {
    let a = fnv(serial.as_bytes()).to_be_bytes();
    let b = fnv(&[serial.as_bytes(), b"/ula"].concat()).to_be_bytes();
    Ipv6Addr::from([
        0xFD, a[0], a[1], a[2], a[3], b[0], 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    ])
}

/// The network flags of `plug` as the CLI sends them, unparsed.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct NetworkArgs {
    /// `link`, `domain` or `default` (a [`RouteMode`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<String>,
    /// Let `--route default` take this computer's own traffic.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_default_route: bool,
    /// An IPv4 subnet, a /16 to a /24.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subnet: Option<String>,
    /// `v4`, `v6` or `dual` (an [`IpMode`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ip: Option<String>,
    /// The host adapter's MAC address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mac: Option<String>,
    /// Seeds the link's losses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<u64>,
    /// Put a captive portal, closed, in front of the network.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub portal: bool,
    /// `none` or `nat`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub internet: Option<String>,
    /// Offer the network as metered.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub metered: bool,
}

impl NetworkArgs {
    pub fn is_empty(&self) -> bool {
        *self == NetworkArgs::default()
    }
}

/// What a layer-3 link (a tunnel) gives the host in place of DHCP and the router
/// advertisement: its addresses, the routes it takes, and the DNS server for its names. The
/// far side's addresses are the same as on Ethernet; the host's are the first lease's
/// (`.100`) and `::100` in the /64.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TunnelSettings {
    pub mtu: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ipv4: Option<TunnelV4>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ipv6: Option<TunnelV6>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dns: Option<TunnelDns>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TunnelV4 {
    pub address: Ipv4Addr,
    pub mask: Ipv4Addr,
    /// The routes through the tunnel, as (destination, mask); 0.0.0.0/0 is the default route.
    pub routes: Vec<(Ipv4Addr, Ipv4Addr)>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TunnelV6 {
    pub address: Ipv6Addr,
    pub prefix: u8,
    /// The routes through the tunnel, as (destination, prefix length); ::/0 is the default.
    pub routes: Vec<(Ipv6Addr, u8)>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TunnelDns {
    pub servers: Vec<IpAddr>,
    /// The names whose lookups go to these servers. Empty: every name, as the computer's
    /// whole DNS.
    pub match_domains: Vec<String>,
    pub search_domains: Vec<String>,
}

/// What a network adapter is plugged with. Fixed for the device's life; the agent changes
/// [`NetworkState`] afterwards.
#[derive(Debug, Clone, PartialEq)]
pub struct NetworkSpec {
    pub route: RouteMode,
    pub ip: IpMode,
    pub subnet: Subnet,
    /// The IPv6 /64, a ULA.
    pub prefix6: Ipv6Addr,
    /// The host adapter's address; `None` for one from the serial.
    pub mac: Option<Mac>,
    /// Seeds the losses `loss=` causes; `None` seeds from the serial.
    pub seed: Option<u64>,
    /// The network's own DNS domain, `<id>.test` (RFC 2606 reserves .test).
    pub domain: String,
    /// A captive portal, closed at first.
    pub portal: bool,
    pub internet: Internet,
    /// DHCP says the network is metered (option 43, `ANDROID_METERED`).
    pub metered: bool,
}

impl Default for NetworkSpec {
    fn default() -> Self {
        NetworkSpec {
            route: RouteMode::Link,
            ip: IpMode::Dual,
            subnet: Subnet {
                base: Ipv4Addr::new(198, 18, 0, 0),
                prefix: 24,
            },
            prefix6: ula_prefix(""),
            mac: None,
            seed: None,
            domain: "net.test".into(),
            portal: false,
            internet: Internet::Off,
            metered: false,
        }
    }
}

/// What the link does to every frame, in each direction.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize)]
pub struct Conditions {
    /// The cable is pulled.
    pub down: bool,
    pub latency_ms: u32,
    /// Each frame's delay varies by up to this much either way.
    pub jitter_ms: u32,
    /// Percent of frames lost.
    pub loss: f64,
    /// Bits a second, or none for no cap.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rate: Option<u64>,
}

/// Where a flow rule applies.
#[derive(Debug, Clone, PartialEq)]
pub enum FlowTarget {
    Any,
    /// A DNS name the far side answered: a fake host, or a `dns` rule's name.
    Name(String),
    /// An address, or a CIDR block of them.
    Net(IpAddr, u8),
}

impl FlowTarget {
    pub fn matches(&self, ip: IpAddr, names: &[&str]) -> bool {
        match self {
            FlowTarget::Any => true,
            FlowTarget::Name(n) => names.contains(&n.as_str()),
            FlowTarget::Net(IpAddr::V4(base), prefix) => {
                matches!(ip, IpAddr::V4(a) if u32::from(a) & mask(*prefix) == u32::from(*base) & mask(*prefix))
            }
            FlowTarget::Net(IpAddr::V6(base), prefix) => {
                let m = if *prefix == 0 {
                    0
                } else {
                    u128::MAX << (128 - *prefix as u32)
                };
                matches!(ip, IpAddr::V6(a) if u128::from(a) & m == u128::from(*base) & m)
            }
        }
    }
}

impl fmt::Display for FlowTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FlowTarget::Any => f.write_str("*"),
            FlowTarget::Name(n) => f.write_str(n),
            FlowTarget::Net(ip, p) if *p == if ip.is_ipv4() { 32 } else { 128 } => {
                write!(f, "{ip}")
            }
            FlowTarget::Net(ip, p) => write!(f, "{ip}/{p}"),
        }
    }
}

/// One flow rule: where, which port (any when none), and what happens. `bytes` is
/// `reset-after`'s count.
#[derive(Debug, Clone, PartialEq)]
pub struct FlowRule {
    pub target: FlowTarget,
    pub port: Option<u16>,
    pub action: FlowAction,
    pub bytes: Option<u64>,
}

impl Serialize for FlowRule {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        let mut v = json!({ "to": self.target.to_string(), "action": self.action });
        if let Some(port) = self.port {
            v["port"] = json!(port);
        }
        if let Some(bytes) = self.bytes {
            v["bytes"] = json!(bytes);
        }
        v.serialize(s)
    }
}

/// The largest body an HTTP route serves: it is held in memory, in the daemon.
const MAX_BODY: usize = 16 << 20;

/// What a fake host answers over plain HTTP for one URL: `http://<host>[:port]<path>`. A path
/// ending in `*` matches every path that starts with what comes before it.
#[derive(Debug, Clone, PartialEq)]
pub struct HttpRoute {
    /// A fake host's name, or an address of one.
    pub host: String,
    pub port: u16,
    pub path: String,
    pub status: u16,
    /// Headers besides Content-Length, Content-Type and Connection, which the responder sets.
    pub headers: Vec<(String, String)>,
    pub content_type: String,
    pub body: Vec<u8>,
    /// How long the responder waits before it answers.
    pub delay_ms: u32,
}

impl HttpRoute {
    pub fn url(&self) -> String {
        let host = if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        match self.port {
            80 => format!("http://{host}{}", self.path),
            port => format!("http://{host}:{port}{}", self.path),
        }
    }

    /// Whether the route answers `path` (its query string left off).
    pub fn matches(&self, path: &str) -> bool {
        match self.path.strip_suffix('*') {
            Some(prefix) => path.starts_with(prefix),
            None => path == self.path,
        }
    }
}

impl Serialize for HttpRoute {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        let mut v = json!({ "url": self.url(), "status": self.status, "content_type": self.content_type, "body_bytes": self.body.len() });
        if !self.headers.is_empty() {
            v["headers"] = self
                .headers
                .iter()
                .map(|(k, val)| format!("{k}: {val}"))
                .collect();
        }
        if self.delay_ms > 0 {
            v["delay_ms"] = json!(self.delay_ms);
        }
        v.serialize(s)
    }
}

/// What the far side answers for a name a `dns` rule set.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum DnsAnswer {
    Records(Vec<DnsRecord>),
    Failure(DnsFailure),
}

/// A record a `dns` rule gives a name (RFC 1035 §3.3, RFC 2782 for SRV).
#[derive(Debug, Clone, PartialEq)]
pub enum DnsRecord {
    /// An A or AAAA record.
    Address(IpAddr),
    Cname(String),
    Txt(String),
    Mx {
        preference: u16,
        exchange: String,
    },
    Srv {
        priority: u16,
        weight: u16,
        port: u16,
        target: String,
    },
}

/// The record types a `dns` rule can give, by the word that names them.
const RECORD_KINDS: [&str; 4] = ["cname", "txt", "mx", "srv"];

impl DnsRecord {
    /// Its type's number, as a query asks for it.
    pub fn qtype(&self) -> u16 {
        match self {
            DnsRecord::Address(IpAddr::V4(_)) => 1,
            DnsRecord::Address(IpAddr::V6(_)) => 28,
            DnsRecord::Cname(_) => 5,
            DnsRecord::Txt(_) => 16,
            DnsRecord::Mx { .. } => 15,
            DnsRecord::Srv { .. } => 33,
        }
    }

    /// The word a rule names its kind by: a rule replaces the earlier records of its kind, and
    /// addresses of both versions are one kind.
    fn kind(&self) -> &'static str {
        match self {
            DnsRecord::Address(_) => "address",
            DnsRecord::Cname(_) => "cname",
            DnsRecord::Txt(_) => "txt",
            DnsRecord::Mx { .. } => "mx",
            DnsRecord::Srv { .. } => "srv",
        }
    }

    /// As a rule writes it and the query log shows it: an address, or `txt <text>` and so on.
    pub fn text(&self) -> String {
        match self {
            DnsRecord::Address(ip) => ip.to_string(),
            DnsRecord::Cname(target) => format!("cname {target}"),
            DnsRecord::Txt(text) => format!("txt {text}"),
            DnsRecord::Mx {
                preference,
                exchange,
            } => format!("mx {preference} {exchange}"),
            DnsRecord::Srv {
                priority,
                weight,
                port,
                target,
            } => format!("srv {priority} {weight} {port} {target}"),
        }
    }
}

impl Serialize for DnsRecord {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(&self.text())
    }
}

/// What the agent set on a network adapter.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NetworkState {
    #[serde(flatten)]
    pub conditions: Conditions,
    pub route: RouteMode,
    pub ip: IpMode,
    pub subnet: Subnet,
    pub prefix6: Ipv6Addr,
    pub domain: String,
    pub internet: Internet,
    pub metered: bool,
    /// Fake hosts: names the far side answers, at addresses it owns.
    pub hosts: BTreeMap<String, Vec<IpAddr>>,
    /// DNS answers the agent set, which win over the fake hosts'.
    pub dns: BTreeMap<String, DnsAnswer>,
    /// Flow rules, oldest first; the newest that matches decides.
    pub flows: Vec<FlowRule>,
    /// What fake hosts answer over plain HTTP, one route per host, port and path.
    pub http: Vec<HttpRoute>,
    /// The captive portal, if the network has one.
    pub portal: Option<PortalState>,
    /// Counts `portal` commands, so the far side forgets the host's own acceptance of the
    /// portal when the agent sets it again, even to the state it was in.
    #[serde(skip)]
    pub portal_set: u32,
    /// A recording of the cable is running (`record`).
    pub recording: bool,
}

/// What clears, for `network <id> clear`.
const CLEARABLE: &[&str] = &["hosts", "dns", "flows", "http"];
const CONDITION_WORDS: &[&str] = &[
    "up",
    "down",
    "ready",
    "latency=<ms>",
    "jitter=<ms>",
    "loss=<percent>",
    "rate=<bits/s>",
];

impl NetworkState {
    pub fn new(spec: &NetworkSpec) -> NetworkState {
        NetworkState {
            conditions: Conditions::default(),
            route: spec.route,
            ip: spec.ip,
            subnet: spec.subnet,
            prefix6: spec.prefix6,
            domain: spec.domain.clone(),
            internet: spec.internet,
            metered: spec.metered,
            hosts: BTreeMap::new(),
            dns: BTreeMap::new(),
            flows: Vec::new(),
            http: Vec::new(),
            portal: spec.portal.then_some(PortalState::Closed),
            portal_set: 0,
            recording: false,
        }
    }

    /// This state with the `network` command's words applied: conditions (`down`,
    /// `latency=200 loss=1`, `ready`), or a rule (`host`, `dns`, `flow`, `http`), or `clear`.
    /// An `http` route's `--body-file` cannot be read here; see [`NetworkState::with_files`].
    pub fn with(&self, words: &[String]) -> Result<NetworkState> {
        self.with_files(words, &|path| {
            Err(Error::invalid(format!("cannot read {path} here")))
        })
    }

    /// [`NetworkState::with`], reading an `http` route's `--body-file` with `read`: core
    /// reads no files itself, so it builds for wasm.
    pub fn with_files(
        &self,
        words: &[String],
        read: &dyn Fn(&str) -> Result<Vec<u8>>,
    ) -> Result<NetworkState> {
        let mut next = self.clone();
        let Some(first) = words.first() else {
            return Err(Error::invalid(
                "say what to set: a condition (down, latency=200), host, dns, flow, http or clear",
            ));
        };
        match first.to_ascii_lowercase().as_str() {
            "host" => next.add_host(&words[1..])?,
            "dns" => next.add_dns(&words[1..])?,
            "flow" => next.add_flow(&words[1..])?,
            "http" => next.add_http(&words[1..], read)?,
            "portal" => {
                let [state] = &words[1..] else {
                    return Err(Error::invalid("network <id> portal open|closed"));
                };
                if next.portal.is_none() {
                    return Err(Error::invalid("this network has no captive portal")
                        .with_fix("plug it with --portal"));
                }
                next.portal = Some(PortalState::parse(state)?);
                next.portal_set += 1;
            }
            "clear" => {
                let what: Vec<String> = words[1..].iter().map(|w| w.to_ascii_lowercase()).collect();
                if let Some(bad) = what.iter().find(|w| !CLEARABLE.contains(&w.as_str())) {
                    return Err(Error::invalid(format!("cannot clear '{bad}'"))
                        .with_details(json!({ "valid": CLEARABLE })));
                }
                let all = what.is_empty();
                let has = |w: &str| all || what.iter().any(|x| x == w);
                if has("hosts") {
                    next.hosts.clear();
                }
                if has("dns") {
                    next.dns.clear();
                }
                if has("flows") {
                    next.flows.clear();
                }
                if has("http") {
                    next.http.clear();
                }
            }
            _ => {
                for word in words {
                    next.conditions = apply_condition(next.conditions, word)?;
                }
            }
        }
        Ok(next)
    }

    fn add_host(&mut self, words: &[String]) -> Result<()> {
        let Some(name) = words.first() else {
            return Err(Error::invalid(
                "name the host: network <id> host <name> [<address>...]",
            ));
        };
        let name = dns_name(name)?;
        let mut addresses = words[1..]
            .iter()
            .map(|w| self.address(w))
            .collect::<Result<Vec<_>>>()?;
        // A fake host on the gateway's address, the host's leases or the subnet's network or
        // broadcast address would answer ARP for them, and the host would see its own address
        // in use.
        if let Some(ip) = addresses.iter().find(|ip| self.reserved(**ip)) {
            return Err(Error::invalid(format!(
                "{ip} is the gateway's, the network's, or in the range the host's lease comes from"
            ))
            .with_fix("leave out the address for a free one"));
        }
        if addresses.is_empty() {
            addresses = match self.hosts.get(&name) {
                Some(kept) => kept.clone(),
                None => self.allocate()?,
            };
        }
        self.hosts.insert(name, addresses);
        Ok(())
    }

    /// A rule gives a name its addresses, or its records of one kind, replacing that kind's
    /// earlier ones and keeping the rest; or a failure, which replaces them all. A CNAME stands
    /// alone, as RFC 1034 §3.6.2 says, so it and the other kinds replace each other.
    fn add_dns(&mut self, words: &[String]) -> Result<()> {
        const USAGE: &str = "network <id> dns <name> <address...|cname <name>|txt <text>...|mx <preference> <name>...|srv <priority> <weight> <port> <name>...|nxdomain|servfail|timeout>";
        let [name, answers @ ..] = words else {
            return Err(Error::invalid(USAGE));
        };
        let name = dns_name(name)?;
        let new = match answers {
            [] => {
                return Err(Error::invalid(
                    "give the answer: addresses, records, or nxdomain, servfail or timeout",
                )
                .with_fix(USAGE))
            }
            [one] if DnsFailure::from_name(one).is_some() => {
                self.dns
                    .insert(name, DnsAnswer::Failure(DnsFailure::parse(one)?));
                return Ok(());
            }
            [kind, data @ ..] if RECORD_KINDS.contains(&kind.to_ascii_lowercase().as_str()) => {
                records(&kind.to_ascii_lowercase(), data)?
            }
            many => many
                .iter()
                .map(|w| self.address(w).map(DnsRecord::Address))
                .collect::<Result<_>>()?,
        };
        let cname = new.iter().any(|r| matches!(r, DnsRecord::Cname(_)));
        let mut kept = match self.dns.remove(&name) {
            Some(DnsAnswer::Records(r)) => r,
            Some(DnsAnswer::Failure(_)) | None => Vec::new(),
        };
        kept.retain(|r| {
            !cname && !matches!(r, DnsRecord::Cname(_)) && !new.iter().any(|n| n.kind() == r.kind())
        });
        kept.extend(new);
        self.dns.insert(name, DnsAnswer::Records(kept));
        Ok(())
    }

    fn add_flow(&mut self, words: &[String]) -> Result<()> {
        let [target, action] = words else {
            return Err(Error::invalid("network <id> flow <name|address|cidr|*|any>[:port] allow|refuse|drop|reset-after=<bytes>"));
        };
        let (target, port) = flow_target(target)?;
        let (action, bytes) = match action.split_once('=') {
            Some((name, n)) => {
                let action = FlowAction::parse(name)?;
                if action != FlowAction::ResetAfter {
                    return Err(Error::invalid(format!("{action} takes no value")));
                }
                let bytes = n
                    .parse::<u64>()
                    .map_err(|_| Error::invalid(format!("'{n}' is not a number of bytes")))?;
                (action, Some(bytes))
            }
            None => {
                let action = FlowAction::parse(action)?;
                if action == FlowAction::ResetAfter {
                    return Err(Error::invalid(
                        "reset-after takes the bytes the host receives first: reset-after=<bytes>",
                    ));
                }
                (action, None)
            }
        };
        self.flows
            .retain(|r| !(r.target == target && r.port == port));
        self.flows.push(FlowRule {
            target,
            port,
            action,
            bytes,
        });
        Ok(())
    }

    /// `http <url> [--status <n>] [--body <text> | --body-file <path>] [--type <mime>]
    /// [--header <name>:<value>]... [--delay <ms>]`. The URL's host is a fake host, by name or
    /// address. A route for the same host, port and path replaces the old one.
    fn add_http(&mut self, words: &[String], read: &dyn Fn(&str) -> Result<Vec<u8>>) -> Result<()> {
        const USAGE: &str = "network <id> http http://<host>[:port]/<path> [--status <n>] [--body <text> | --body-file <file>] [--type <mime>] [--header <name>:<value>] [--delay <ms>]";
        let Some((url, flags)) = words.split_first() else {
            return Err(Error::invalid(USAGE));
        };
        let (host, port, path) = http_url(url)?;
        let known = match host.parse::<IpAddr>() {
            Ok(ip) => self.hosts.values().flatten().any(|a| *a == ip),
            Err(_) => self.hosts.contains_key(&host),
        };
        if !known {
            return Err(
                Error::invalid(format!("{host} is not a fake host of this network"))
                    .with_fix(format!("add it first: network <id> host {host}")),
            );
        }
        let mut route = HttpRoute {
            host,
            port,
            path,
            status: 200,
            headers: Vec::new(),
            content_type: String::new(),
            body: Vec::new(),
            delay_ms: 0,
        };
        let mut content_type = None;
        let mut file_type = None;
        let mut flags = flags.iter();
        while let Some(flag) = flags.next() {
            let mut value = || {
                flags
                    .next()
                    .ok_or_else(|| Error::invalid(format!("{flag} takes a value")).with_fix(USAGE))
            };
            match flag.as_str() {
                "--status" => {
                    let v = value()?;
                    // A 1xx is not a final answer: the client would wait for one forever.
                    route.status = v
                        .parse()
                        .ok()
                        .filter(|s| (200..=599).contains(s))
                        .ok_or_else(|| {
                            Error::invalid(format!("'{v}' is not a final HTTP status (200 to 599)"))
                        })?;
                }
                "--body" => route.body = value()?.as_bytes().to_vec(),
                "--body-file" => {
                    let path = value()?;
                    route.body = read(path)?;
                    file_type = Some(type_of(path));
                }
                "--type" => {
                    let v = value()?;
                    if v.contains(['\r', '\n']) {
                        return Err(Error::invalid("a content type is one line"));
                    }
                    content_type = Some(v.clone());
                }
                "--header" => {
                    let v = value()?;
                    let (name, val) = v.split_once(':').ok_or_else(|| {
                        Error::invalid(format!("'{v}' is not a header: <name>:<value>"))
                    })?;
                    let name = name.trim();
                    let reserved = [
                        "content-length",
                        "content-type",
                        "connection",
                        "transfer-encoding",
                    ];
                    if name.is_empty()
                        || !name
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
                    {
                        return Err(Error::invalid(format!("'{name}' is not a header name")));
                    }
                    if reserved.contains(&name.to_ascii_lowercase().as_str()) {
                        return Err(Error::invalid(format!("the responder sets {name} itself"))
                            .with_fix("give a content type with --type"));
                    }
                    if val.contains(['\r', '\n']) {
                        return Err(Error::invalid("a header value is one line"));
                    }
                    route
                        .headers
                        .push((name.to_string(), val.trim().to_string()));
                }
                "--delay" => {
                    let v = value()?;
                    route.delay_ms = v.parse().ok().filter(|d| *d <= 600_000).ok_or_else(|| {
                        Error::invalid(format!("'{v}' is not a delay of 0 to 600000 ms"))
                    })?;
                }
                other => {
                    return Err(
                        Error::invalid(format!("unknown http flag '{other}'")).with_fix(USAGE)
                    )
                }
            }
        }
        if route.body.len() > MAX_BODY {
            return Err(Error::invalid(format!(
                "the body is {} bytes; a route serves at most {MAX_BODY}",
                route.body.len()
            )));
        }
        route.content_type = content_type
            .or(file_type.map(String::from))
            .unwrap_or_else(|| "text/plain; charset=utf-8".into());
        self.http
            .retain(|r| !(r.host == route.host && r.port == route.port && r.path == route.path));
        self.http.push(route);
        Ok(())
    }

    /// The far side's own addresses and the host's: the gateway (and its IPv6 one), the
    /// subnet's network and broadcast addresses, and the lease range.
    fn reserved(&self, ip: IpAddr) -> bool {
        match ip {
            IpAddr::V4(a) => {
                let leases = (FIRST_LEASE..=LAST_LEASE).any(|n| self.subnet.at(n) == a);
                a == self.subnet.gateway()
                    || a == self.subnet.base
                    || a == self.subnet.broadcast()
                    || leases
            }
            IpAddr::V6(a) => a == Ipv6Addr::from(u128::from(self.prefix6) + 1) || a == self.prefix6,
        }
    }

    /// An address the agent gave, of a version this network carries.
    fn address(&self, word: &str) -> Result<IpAddr> {
        let ip: IpAddr = word
            .parse()
            .map_err(|_| Error::invalid(format!("'{word}' is not an IP address")))?;
        match ip {
            IpAddr::V4(_) if !self.ip.v4() => Err(Error::invalid(format!(
                "{word} is IPv4, and this network is IPv6-only (--ip v6)"
            ))),
            IpAddr::V6(_) if !self.ip.v6() => Err(Error::invalid(format!(
                "{word} is IPv6, and this network is IPv4-only (--ip v4)"
            ))),
            _ => Ok(ip),
        }
    }

    /// The next free address of each version the network carries: from .10 in the subnet,
    /// and from ::10 (hex) in the /64.
    fn allocate(&self) -> Result<Vec<IpAddr>> {
        let used: Vec<IpAddr> = self.hosts.values().flatten().copied().collect();
        let mut fresh = Vec::new();
        if self.ip.v4() {
            let free = (FIRST_HOST..FIRST_LEASE)
                .map(|n| IpAddr::V4(self.subnet.at(n)))
                .find(|a| !used.contains(a));
            fresh.push(free.ok_or_else(|| {
                Error::invalid(format!(
                    "the subnet's {} addresses for fake hosts are all taken",
                    FIRST_LEASE - FIRST_HOST
                ))
            })?);
        }
        if self.ip.v6() {
            let base = u128::from(self.prefix6);
            let free = (0x10u128..0x1_0000)
                .map(|n| IpAddr::V6(Ipv6Addr::from(base + n)))
                .find(|a| !used.contains(a));
            fresh.push(free.expect("a /64 has room"));
        }
        Ok(fresh)
    }
}

fn apply_condition(mut c: Conditions, word: &str) -> Result<Conditions> {
    let lower = word.to_ascii_lowercase();
    let (name, value) = match lower.split_once('=') {
        Some((n, v)) => (n, Some(v)),
        None => (lower.as_str(), None),
    };
    let off = |v: &str| v == "off" || v == "0";
    let number = |v: Option<&str>, max: f64, unit: &str| -> Result<f64> {
        let v =
            v.ok_or_else(|| Error::invalid(format!("{name} takes a value: {name}=<{unit}>")))?;
        if off(v) {
            return Ok(0.0);
        }
        let n: f64 = v
            .trim_end_matches(unit)
            .parse()
            .map_err(|_| Error::invalid(format!("'{v}' is not a number of {unit}")))?;
        if !(0.0..=max).contains(&n) {
            return Err(Error::invalid(format!("{name} is 0 to {max} {unit}")));
        }
        Ok(n)
    };
    match (name, value) {
        ("down", None) => c.down = true,
        ("up", None) => c.down = false,
        ("ready", None) => c = Conditions::default(),
        ("latency", v) => c.latency_ms = number(v, 60_000.0, "ms")? as u32,
        ("jitter", v) => c.jitter_ms = number(v, 60_000.0, "ms")? as u32,
        ("loss", v) => c.loss = number(v.map(|v| v.trim_end_matches('%')), 100.0, "percent")?,
        ("rate", Some(v)) if off(v) => c.rate = None,
        ("rate", Some(v)) => c.rate = Some(parse_rate(v)?),
        _ => {
            return Err(Error::invalid(format!("unknown network condition '{word}'")).with_details(json!({
                "valid": CONDITION_WORDS,
                "rules": ["host <name> [<address>...]", "dns <name> <address...|nxdomain|servfail|timeout>", "flow <target>[:port] allow|refuse|drop|reset-after=<bytes>", "http http://<host>[:port]/<path> [--status <n>] [--body <text>|--body-file <file>] [--type <mime>] [--header <k>:<v>] [--delay <ms>]", "portal open|closed", "clear [hosts|dns|flows|http]"],
            })))
        }
    }
    Ok(c)
}

/// Bits a second from `1mbit`, `500kbit`, `2gbit` or a bare number of bits.
fn parse_rate(v: &str) -> Result<u64> {
    let (digits, scale) = [("gbit", 1e9), ("mbit", 1e6), ("kbit", 1e3), ("bit", 1.0)]
        .iter()
        .find_map(|(unit, scale)| v.strip_suffix(unit).map(|d| (d, *scale)))
        .unwrap_or((v, 1.0));
    let n: f64 = digits.parse().map_err(|_| {
        Error::invalid(format!(
            "'{v}' is not a rate such as 1mbit, 500kbit or 2gbit"
        ))
    })?;
    let bits = n * scale;
    // Below 8 kbit/s a full-size frame takes over a second to send; above 10 Gbit/s nothing
    // here could keep up anyway.
    if !(8e3..=1e10).contains(&bits) {
        return Err(Error::invalid("rate is 8kbit to 10gbit"));
    }
    Ok(bits as u64)
}

/// An `http://` URL's host (a DNS name, or an address without brackets), port and path.
fn http_url(url: &str) -> Result<(String, u16, String)> {
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("https://") {
        return Err(Error::invalid("a fake host answers plain HTTP only: it has no certificate it could honestly present, so port 443 is refused"));
    }
    let rest = lower
        .strip_prefix("http://")
        .ok_or_else(|| Error::invalid(format!("'{url}' is not an http:// URL")))?;
    // The authority ends at the path, the query or the fragment (RFC 3986 §3.2).
    let at = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    // The path keeps the case it was given: paths are case-sensitive.
    let path = url["http://".len() + at..]
        .split(['?', '#'])
        .next()
        .filter(|p| !p.is_empty())
        .unwrap_or("/")
        .to_string();
    let authority = &rest[..at];
    let (host, port) = if let Some(inside) = authority.strip_prefix('[') {
        let (host, after) = inside
            .split_once(']')
            .ok_or_else(|| Error::invalid(format!("'{url}' has no closing ]")))?;
        if !after.is_empty() && !after.starts_with(':') {
            return Err(Error::invalid(format!(
                "'{url}' has '{after}' after its address"
            )));
        }
        (host.to_string(), after.strip_prefix(':'))
    } else {
        match authority.split_once(':') {
            Some((h, p)) => (h.to_string(), Some(p)),
            None => (authority.to_string(), None),
        }
    };
    let port = match port {
        Some(p) => p
            .parse::<u16>()
            .ok()
            .filter(|p| *p != 0)
            .ok_or_else(|| Error::invalid(format!("'{p}' is not a port")))?,
        None => 80,
    };
    let host = match host.parse::<IpAddr>() {
        Ok(ip) => ip.to_string(),
        Err(_) => dns_name(&host)?,
    };
    Ok((host, port, path))
}

/// A body file's content type, by its extension.
fn type_of(path: &str) -> &'static str {
    let ext = path
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "txt" => "text/plain; charset=utf-8",
        "json" => "application/json",
        "js" | "mjs" => "text/javascript",
        "css" => "text/css",
        "xml" => "application/xml",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "pdf" => "application/pdf",
        "wasm" => "application/wasm",
        _ => "application/octet-stream",
    }
}

/// The records of one kind a `dns` rule gives: `cname <name>`, `txt <text>...` (each word a
/// record), `mx <preference> <name>...` or `srv <priority> <weight> <port> <name>...`.
fn records(kind: &str, data: &[String]) -> Result<Vec<DnsRecord>> {
    let number = |w: &String| {
        w.parse::<u16>()
            .map_err(|_| Error::invalid(format!("'{w}' is not a number from 0 to 65535")))
    };
    let bad = |usage: &str| Error::invalid(format!("dns <name> {usage}"));
    match kind {
        "cname" => match data {
            [target] => Ok(vec![DnsRecord::Cname(dns_name(target)?)]),
            _ => Err(bad("cname <name>")),
        },
        // A TXT record's strings are at most 255 bytes each (RFC 1035 §3.3.14); one longer is
        // sent as several, which is how SPF and DKIM records carry long text.
        "txt" if !data.is_empty() => data
            .iter()
            .map(|t| {
                if t.len() > 4000 {
                    Err(Error::invalid("a TXT record is at most 4000 bytes here"))
                } else {
                    Ok(DnsRecord::Txt(t.clone()))
                }
            })
            .collect(),
        "txt" => Err(bad("txt <text>...")),
        "mx" if !data.is_empty() && data.len() % 2 == 0 => data
            .chunks(2)
            .map(|c| {
                Ok(DnsRecord::Mx {
                    preference: number(&c[0])?,
                    exchange: dns_name(&c[1])?,
                })
            })
            .collect(),
        "mx" => Err(bad("mx <preference> <name>...")),
        "srv" if !data.is_empty() && data.len() % 4 == 0 => data
            .chunks(4)
            .map(|c| {
                Ok(DnsRecord::Srv {
                    priority: number(&c[0])?,
                    weight: number(&c[1])?,
                    port: number(&c[2])?,
                    target: dns_name(&c[3])?,
                })
            })
            .collect(),
        "srv" => Err(bad("srv <priority> <weight> <port> <name>...")),
        other => Err(Error::internal(format!("no record kind {other}"))),
    }
}

/// A DNS name the agent gave, lower case and without a trailing dot.
fn dns_name(word: &str) -> Result<String> {
    let name = word.trim_end_matches('.').to_ascii_lowercase();
    let ok = !name.is_empty()
        && name.len() <= 253
        && name.split('.').all(|l| {
            !l.is_empty()
                && l.len() <= 63
                && l.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        });
    if !ok {
        return Err(Error::invalid(format!("'{word}' is not a DNS name")));
    }
    Ok(name)
}

/// `name`, `address`, `cidr`, `*`, `[v6]` or `[v6]/n`, each with an optional `:port`; a bare
/// IPv6 address takes no port (its colons would be ambiguous).
fn flow_target(word: &str) -> Result<(FlowTarget, Option<u16>)> {
    let bad_port = |p: &str| Error::invalid(format!("'{p}' is not a port"));
    let (target, port) = if let Some(rest) = word.strip_prefix('[') {
        let (inside, after) = rest
            .split_once(']')
            .ok_or_else(|| Error::invalid(format!("'{word}' has no closing ]")))?;
        let (cidr, port) = match after.split_once(':') {
            Some((cidr, port)) => (format!("{inside}{cidr}"), Some(port)),
            None => (format!("{inside}{after}"), None),
        };
        (cidr, port)
    } else if word.matches(':').count() == 1 {
        let (target, port) = word.split_once(':').expect("one colon");
        (target.to_string(), Some(port))
    } else {
        (word.to_string(), None)
    };
    let port = port
        .map(|p| {
            p.parse::<u16>()
                .ok()
                .filter(|p| *p != 0)
                .ok_or_else(|| bad_port(p))
        })
        .transpose()?;
    // `any` too, as the docs say it, so it is not taken for a host of that name.
    if target == "*" || target.eq_ignore_ascii_case("any") {
        return Ok((FlowTarget::Any, port));
    }
    let (address, prefix) = match target.split_once('/') {
        Some((a, p)) => (a, Some(p)),
        None => (target.as_str(), None),
    };
    if let Ok(ip) = address.parse::<IpAddr>() {
        let max = if ip.is_ipv4() { 32 } else { 128 };
        let prefix = match prefix {
            Some(p) => p
                .parse::<u8>()
                .ok()
                .filter(|p| *p <= max)
                .ok_or_else(|| Error::invalid(format!("'/{p}' is not a prefix length")))?,
            None => max,
        };
        return Ok((FlowTarget::Net(ip, prefix), port));
    }
    if prefix.is_some() {
        return Err(Error::invalid(format!("'{target}' is not a CIDR block")));
    }
    Ok((FlowTarget::Name(dns_name(&target)?), port))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(text: &str) -> Vec<String> {
        text.split_whitespace().map(String::from).collect()
    }

    fn state() -> NetworkState {
        NetworkState::new(&NetworkSpec {
            prefix6: "fd12:3456:789a::".parse().unwrap(),
            ..NetworkSpec::default()
        })
    }

    #[test]
    fn subnets_skip_the_hosts_routes() {
        let routes = [
            Subnet::parse("198.18.0.0/24").unwrap(),
            Subnet::new(Ipv4Addr::UNSPECIFIED, 0),
            Subnet::new(Ipv4Addr::new(10, 0, 0, 0), 8),
        ];
        assert_eq!(
            Subnet::choose(&routes).unwrap().to_string(),
            "198.18.1.0/24"
        );
        // A /16 route covering the first half of the pool pushes past it.
        let routes = [Subnet::new(Ipv4Addr::new(198, 18, 0, 0), 16)];
        assert_eq!(
            Subnet::choose(&routes).unwrap().to_string(),
            "198.19.0.0/24"
        );
        assert!(Subnet::parse("198.18.0.5/24").is_err(), "host bits set");
        assert!(
            Subnet::parse("10.1.2.0/25").is_err(),
            "too small for the leases"
        );
    }

    #[test]
    fn macs_read_as_ours() {
        let mac = Mac::of_adapter("AH12345678-net1");
        assert_eq!(&mac.0[..3], &[0x02, 0x41, 0x48]);
        assert_eq!(
            Mac::of_gateway(&Subnet::parse("198.18.5.0/24").unwrap()).to_string(),
            "02:41:48:12:05:01"
        );
        assert!(Mac::parse("01:00:5e:00:00:01").is_err(), "multicast");
        assert_eq!(
            Mac::parse("02-41-48-AA-BB-CC").unwrap().hex(),
            "024148AABBCC"
        );
    }

    #[test]
    fn conditions_combine_and_clear() {
        let s = state()
            .with(&words("latency=200 jitter=20 loss=1.5% rate=2mbit down"))
            .unwrap();
        assert_eq!(
            s.conditions,
            Conditions {
                down: true,
                latency_ms: 200,
                jitter_ms: 20,
                loss: 1.5,
                rate: Some(2_000_000)
            }
        );
        let s = s.with(&words("up latency=off")).unwrap();
        assert!(!s.conditions.down);
        assert_eq!(s.conditions.latency_ms, 0);
        assert_eq!(
            s.with(&words("ready")).unwrap().conditions,
            Conditions::default()
        );
        assert!(state().with(&words("loss=101")).is_err());
        assert!(state().with(&words("bogus")).is_err());
    }

    #[test]
    fn hosts_get_the_next_free_addresses() {
        let s = state()
            .with(&words("host api.example.com"))
            .unwrap()
            .with(&words("host db"))
            .unwrap();
        assert_eq!(
            s.hosts["api.example.com"],
            [
                "198.18.0.10".parse::<IpAddr>().unwrap(),
                "fd12:3456:789a::10".parse().unwrap()
            ]
        );
        assert_eq!(s.hosts["db"][0], "198.18.0.11".parse::<IpAddr>().unwrap());
        // Re-adding a host keeps its addresses.
        assert_eq!(
            s.with(&words("host db")).unwrap().hosts["db"],
            s.hosts["db"]
        );
        let v6 = NetworkState {
            ip: IpMode::V6,
            ..state()
        };
        assert!(
            v6.with(&words("host x 1.2.3.4")).is_err(),
            "IPv4 on an IPv6-only network"
        );
        for taken in [
            "198.18.0.1",
            "198.18.0.0",
            "198.18.0.255",
            "198.18.0.100",
            "fd12:3456:789a::1",
        ] {
            assert!(
                state().with(&words(&format!("host x {taken}"))).is_err(),
                "{taken}"
            );
        }
    }

    #[test]
    fn http_routes_are_checked() {
        let s = state().with(&words("host api")).unwrap();
        assert_eq!(
            http_url("http://api?x=1").unwrap(),
            ("api".into(), 80, "/".into())
        );
        assert_eq!(
            http_url("http://[fd00::1]:8080/a").unwrap(),
            ("fd00::1".into(), 8080, "/a".into())
        );
        assert!(http_url("http://[fd00::1]junk/").is_err());
        assert!(
            s.with(&words("http http://api/ --status 101")).is_err(),
            "not a final status"
        );
        assert!(
            s.with(&[
                "http".into(),
                "http://api/".into(),
                "--type".into(),
                "a\r\nX: 1".into()
            ])
            .is_err(),
            "a type that splits the headers"
        );
        assert!(Mac::parse("00:00:00:00:00:00").is_err());
    }

    #[test]
    fn flow_targets_parse() {
        assert_eq!(
            flow_target("api.example.com:443").unwrap(),
            (FlowTarget::Name("api.example.com".into()), Some(443))
        );
        assert_eq!(
            flow_target("10.0.0.0/8").unwrap(),
            (FlowTarget::Net("10.0.0.0".parse().unwrap(), 8), None)
        );
        assert_eq!(
            flow_target("[fd00::]/8:53").unwrap(),
            (FlowTarget::Net("fd00::".parse().unwrap(), 8), Some(53))
        );
        assert_eq!(
            flow_target("fd00::1").unwrap(),
            (FlowTarget::Net("fd00::1".parse().unwrap(), 128), None)
        );
        assert_eq!(flow_target("*:80").unwrap(), (FlowTarget::Any, Some(80)));
        assert_eq!(
            flow_target("any:443").unwrap(),
            (FlowTarget::Any, Some(443))
        );
        assert!(flow_target("x:0").is_err());
        // The newest rule for a target and port replaces the old one.
        let s = state()
            .with(&words("flow x:443 drop"))
            .unwrap()
            .with(&words("flow x:443 refuse"))
            .unwrap();
        assert_eq!(s.flows.len(), 1);
        assert_eq!(s.flows[0].action, FlowAction::Refuse);
    }

    #[test]
    fn http_routes_parse() {
        let s = state().with(&words("host api")).unwrap();
        let s = s
            .with(&words(
                "http http://api/v1/* --status 503 --body busy --header Retry-After:5 --delay 250",
            ))
            .unwrap();
        let r = &s.http[0];
        assert_eq!(
            (
                r.host.as_str(),
                r.port,
                r.path.as_str(),
                r.status,
                r.delay_ms
            ),
            ("api", 80, "/v1/*", 503, 250)
        );
        assert_eq!(r.headers, [("Retry-After".to_string(), "5".to_string())]);
        assert_eq!(r.content_type, "text/plain; charset=utf-8");
        assert!(r.matches("/v1/users") && !r.matches("/v2"));
        // By address, on another port, with the path's case kept; a file's type from its name.
        let read = |p: &str| -> Result<Vec<u8>> { Ok(format!("<p>{p}</p>").into_bytes()) };
        let s = s
            .with_files(
                &words("http http://198.18.0.10:8080/Index.HTML?x=1 --body-file page.html"),
                &read,
            )
            .unwrap();
        assert_eq!(s.http[1].url(), "http://198.18.0.10:8080/Index.HTML");
        assert_eq!(s.http[1].content_type, "text/html; charset=utf-8");
        // The same URL replaces the old route.
        let s = s.with(&words("http http://api/v1/* --status 200")).unwrap();
        assert_eq!(s.http.len(), 2);
        assert!(
            state().with(&words("http http://nobody/")).is_err(),
            "not a fake host"
        );
        assert!(
            s.with(&words("http https://api/")).is_err(),
            "no certificate"
        );
        assert!(s
            .with(&words("http http://api/ --header Content-Length:3"))
            .is_err());
        assert!(
            s.with(&words("http http://api/ --body-file x")).is_err(),
            "no files here"
        );
        assert!(s.with(&words("clear http")).unwrap().http.is_empty());
        let s = s.with(&words("flow api:80 reset-after=1000")).unwrap();
        assert_eq!(
            (s.flows[0].action, s.flows[0].bytes),
            (FlowAction::ResetAfter, Some(1000))
        );
        assert!(s.with(&words("flow api reset-after")).is_err());
        assert!(s.with(&words("flow api drop=3")).is_err());
    }

    #[test]
    fn dns_rules_take_addresses_or_a_failure() {
        let s = state()
            .with(&words("dns a.example.com nxdomain"))
            .unwrap()
            .with(&words("dns b.example.com 192.0.2.1 2001:db8::1"))
            .unwrap();
        assert_eq!(
            s.dns["a.example.com"],
            DnsAnswer::Failure(DnsFailure::NxDomain)
        );
        assert!(matches!(&s.dns["b.example.com"], DnsAnswer::Records(a) if a.len() == 2));
        let json = serde_json::to_value(&s).unwrap();
        assert_eq!(json["dns"]["a.example.com"], "nxdomain");
        assert_eq!(json["dns"]["b.example.com"][0], "192.0.2.1");
        assert!(s.with(&words("clear dns")).unwrap().dns.is_empty());

        // Each kind of record replaces only its own kind; a CNAME stands alone.
        let s = s
            .with(&words("dns b.example.com txt v=spf1 hello"))
            .unwrap()
            .with(&words(
                "dns b.example.com MX 10 mail.example.com 20 b.example.com",
            ))
            .unwrap();
        let json = serde_json::to_value(&s).unwrap();
        assert_eq!(
            json["dns"]["b.example.com"],
            json!([
                "192.0.2.1",
                "2001:db8::1",
                "txt v=spf1",
                "txt hello",
                "mx 10 mail.example.com",
                "mx 20 b.example.com"
            ])
        );
        let s = s
            .with(&words("dns b.example.com 192.0.2.7"))
            .unwrap()
            .with(&words(
                "dns _sip._tcp.b.example.com srv 10 5 5060 sip.example.com",
            ))
            .unwrap();
        assert_eq!(
            serde_json::to_value(&s).unwrap()["dns"]["b.example.com"][0],
            "txt v=spf1",
            "addresses go to the end"
        );
        assert_eq!(
            serde_json::to_value(&s).unwrap()["dns"]["_sip._tcp.b.example.com"],
            json!(["srv 10 5 5060 sip.example.com"])
        );
        let s = s
            .with(&words("dns b.example.com cname c.example.com"))
            .unwrap();
        assert_eq!(
            s.dns["b.example.com"],
            DnsAnswer::Records(vec![DnsRecord::Cname("c.example.com".into())])
        );
        assert_eq!(
            serde_json::to_value(s.with(&words("dns b.example.com 192.0.2.1")).unwrap()).unwrap()
                ["dns"]["b.example.com"],
            json!(["192.0.2.1"])
        );
        for bad in [
            "dns x mx 10",
            "dns x mx ten mail",
            "dns x srv 1 2 3",
            "dns x cname a b",
            "dns x cname a..b",
            "dns x txt",
        ] {
            assert!(s.with(&words(bad)).is_err(), "{bad}");
        }
    }
}
