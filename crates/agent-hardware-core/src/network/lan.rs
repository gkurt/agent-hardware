//! The far side's link: everything behind the cable. It answers what a host sends on a small
//! network of its own (DHCP, ARP, neighbour discovery, ping, DNS) and decides each new flow
//! by the agent's rules. A TCP connection to a port an HTTP route listens on is taken, and
//! smoltcp ends it ([`super::tcp`]). Every frame passes the link's conditions both ways:
//! down, loss, a rate cap, latency and jitter.

use super::pcap::{Direction, Recorder};
use super::portal;
use super::responder::{self, Context, Responder, Served};
use super::tcp::{Key, Tcp, MAX_CONNECTIONS};
use super::wire::{self, Ip, Packet};
use super::{
    dhcp, dns, Capture, DnsAnswer, DnsFailure, DnsRecord, FlowAction, FlowRule, Internet, Mac,
    NetworkSpec, NetworkState, PortalState, RouteMode, TunnelDns, TunnelSettings, TunnelV4,
    TunnelV6, Uplink, UplinkRead, UplinkStatus, FIRST_LEASE, LAST_LEASE,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

/// How long a DHCP lease lasts. An hour: a host renews at half of it, so a lease seen in
/// `get` is never far out of date.
const LEASE_SECS: u32 = 3600;
/// Entries kept in each of `observed`'s logs.
const LOG_LEN: usize = 32;
/// Events kept for `expect`, past which the oldest go: a ping a second fills it in 17
/// minutes, and an agent that waits reads them long before.
const MAX_EVENTS: usize = 1024;

/// One thing the host did on the network, for `expect`: a DNS answer, a new flow, or an HTTP
/// request. Unlike `observed`'s logs, a repeat is an event of its own.
#[derive(Debug, Clone, PartialEq)]
pub struct NetEvent {
    /// Counted from the first event of the plug.
    pub seq: u64,
    /// What an agent's pattern is matched against: `dns A api.net1.test -> 198.18.0.20`,
    /// `flow tcp 198.18.0.20:443 (api) refused`, `http GET http://api/x -> 200`.
    pub line: String,
    pub json: Value,
}
/// Frames held in each direction, past which more are dropped, as a router's buffer
/// overflows: a host sending faster than `rate` must not grow the daemon without bound.
const MAX_QUEUE: usize = 4096;
/// Host addresses and multicast groups kept for `observed`.
const MAX_SEEN: usize = 32;
/// The router advertisement's lifetimes (RFC 4861 §4.2, §4.6.2; RFC 8106 §5.1).
const ROUTER_LIFETIME: u16 = 1800;
const PREFIX_VALID: u32 = 86_400;
const PREFIX_PREFERRED: u32 = 14_400;
const DNS_LIFETIME: u32 = 600;
pub(super) const MTU: u32 = 1500;
/// The MAC address a layer-3 link's host is given: a tunnel carries no Ethernet header, so
/// the far side puts one on each packet, from this address to the gateway's. Locally
/// administered, and "AH" after 0x02, as the adapters' are.
const TUNNEL_HOST_MAC: [u8; 6] = [0x02, 0x41, 0x48, 0x00, 0x00, 0x01];
/// The host's IPv6 address on a tunnel, in the network's /64: there is no SLAAC to pick one.
const TUNNEL_HOST6: u128 = 0x100;

struct Queued {
    due: u64,
    seq: u64,
    frame: Vec<u8>,
}

struct Lease {
    ip: Ipv4Addr,
    state: &'static str,
    host_name: Option<String>,
    vendor_class: Option<String>,
    client_id: Option<String>,
    parameters: Vec<u8>,
}

struct DnsEntry {
    name: String,
    qtype: String,
    answer: Value,
    from: &'static str,
    count: u64,
}

impl DnsEntry {
    fn line(&self) -> String {
        format!(
            "{} {} -> {}",
            self.qtype,
            self.name,
            answer_text(&self.answer)
        )
    }

    fn json(&self) -> Value {
        json!({ "name": self.name, "type": self.qtype, "answer": self.answer, "from": self.from, "count": self.count })
    }
}

fn answer_text(answer: &Value) -> String {
    match answer {
        Value::Array(a) if a.is_empty() => "no records".into(),
        Value::Array(a) => a
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" "),
        other => other.as_str().unwrap_or_default().to_string(),
    }
}

struct FlowEntry {
    proto: &'static str,
    to: IpAddr,
    port: Option<u16>,
    names: Vec<String>,
    /// The rule's action, or none when no rule matched.
    rule: Option<FlowAction>,
    outcome: &'static str,
    count: u64,
}

impl FlowEntry {
    fn line(&self) -> String {
        let to = match (self.port, self.to) {
            (Some(p), IpAddr::V6(a)) => format!("[{a}]:{p}"),
            (Some(p), a) => format!("{a}:{p}"),
            (None, a) => a.to_string(),
        };
        let names = if self.names.is_empty() {
            String::new()
        } else {
            format!(" ({})", self.names.join(", "))
        };
        format!("{} {to}{names} {}", self.proto, self.outcome)
    }

    fn json(&self) -> Value {
        let mut v = json!({ "proto": self.proto, "to": self.to, "outcome": self.outcome, "count": self.count });
        if let Some(p) = self.port {
            v["port"] = json!(p);
        }
        if !self.names.is_empty() {
            v["names"] = json!(self.names);
        }
        v["rule"] = json!(self.rule);
        v
    }
}

#[derive(Default)]
struct Traffic {
    frames_from_host: u64,
    bytes_from_host: u64,
    frames_to_host: u64,
    bytes_to_host: u64,
    /// Lost to `loss=`.
    lost: u64,
    /// Sent while the cable was pulled, or in flight when it was.
    dropped_link_down: u64,
    /// Past a full queue.
    overflowed: u64,
}

/// What became of a new flow.
enum Outcome {
    Answered,
    /// A TCP connection the far side took.
    Connected,
    Refused,
    Dropped,
    Unreachable,
    /// A connection `reset-after` broke.
    Reset,
    /// A UDP datagram sent out through the NAT.
    Relayed,
    /// A connection out through the NAT that nothing answered.
    TimedOut,
}

impl Outcome {
    fn name(&self) -> &'static str {
        match self {
            Outcome::Answered => "answered",
            Outcome::Connected => "connected",
            Outcome::Refused => "refused",
            Outcome::Dropped => "dropped",
            Outcome::Unreachable => "unreachable",
            Outcome::Reset => "reset",
            Outcome::Relayed => "relayed",
            Outcome::TimedOut => "timeout",
        }
    }
}

/// A TCP connection the far side took: what answers it, and how much the host has been sent,
/// for `reset-after`.
struct Conn {
    app: App,
    reset_after: Option<u64>,
    to_host: u64,
    /// When the host had acknowledged all `reset-after` let through.
    acked_at: Option<u64>,
    /// The host's FIN has been passed on to the uplink.
    shut: bool,
    /// The far end's FIN has been passed on to the host.
    ended: bool,
}

impl Conn {
    fn new(app: App, reset_after: Option<u64>) -> Conn {
        Conn {
            app,
            reset_after,
            to_host: 0,
            acked_at: None,
            shut: false,
            ended: false,
        }
    }
}

/// What answers a connection: the far side's own HTTP responder, or the internet through the
/// uplink, as its flow.
enum App {
    Responder(Box<Responder>),
    Uplink(u64),
    /// DNS over TCP to the gateway (RFC 7766), which a host uses for an answer that did not fit
    /// a datagram.
    Dns(DnsTcp),
}

/// Whether the NAT may take a flow to `dst` out. Not to this computer's own loopback, nor to
/// a link-local, multicast, broadcast or unspecified address: those mean the daemon's own
/// links, which a guest or app on the network must not reach through it (slirp's `restrict`
/// keeps them out too). The daemon computer's LAN is reachable, as through a home router.
fn goes_out(dst: IpAddr) -> bool {
    match dst {
        IpAddr::V4(a) => {
            !(a.is_loopback()
                || a.is_unspecified()
                || a.is_link_local()
                || a.is_multicast()
                || a.is_broadcast())
        }
        IpAddr::V6(a) => {
            let link_local = a.segments()[0] & 0xFFC0 == 0xFE80;
            let mapped = a
                .to_ipv4_mapped()
                .is_some_and(|v4| !goes_out(IpAddr::V4(v4)));
            !(a.is_loopback() || a.is_unspecified() || a.is_multicast() || link_local || mapped)
        }
    }
}

/// A DNS-over-TCP connection: each message has a two-byte length before it (RFC 1035 §4.2.2).
#[derive(Default)]
struct DnsTcp {
    /// What the host sent, not yet a whole message.
    inbox: Vec<u8>,
    /// Answers for the host, framed.
    out: VecDeque<u8>,
    /// Queries relayed through the uplink, not answered yet.
    waiting: usize,
}

/// Most bytes of DNS messages a TCP connection holds, either way: a message is at most 64 KiB.
const DNS_TCP_BUFFER: usize = 2 * (u16::MAX as usize + 2);

/// A TCP connection out through the uplink, waiting for it to connect. The host's SYN goes to
/// smoltcp only once it has, so the host sees the far end's own answer: a connection, a reset
/// or nothing. What refusing it sends is made now, from the SYN.
struct Connecting {
    id: u64,
    syn: Vec<u8>,
    mac: [u8; 6],
    rule: Option<FlowRule>,
    ethertype: u16,
    reset: Option<Vec<u8>>,
    unreachable: Vec<u8>,
}

/// A UDP flow's host address and port, and its far end's.
type UdpKey = ((IpAddr, u16), (IpAddr, u16));

/// A UDP flow out through the uplink.
struct UdpFlow {
    id: u64,
    mac: [u8; 6],
    last: u64,
}

/// How long a UDP flow lasts with nothing either way, as a home router's NAT keeps one.
const UDP_IDLE: u64 = 60_000_000;
/// UDP flows held at once through the uplink, each a socket of the daemon's. Past it the flow
/// idle longest gives way, as a home router's full NAT table does.
const MAX_UDP_FLOWS: usize = 256;

/// A query the uplink is asking this computer's DNS servers.
struct Resolving {
    mac: [u8; 6],
    host: Ip,
    port: u16,
    ours: Ip,
    query: dns::Query,
    started: u64,
    /// Asked over TCP, on this connection, rather than in a datagram.
    tcp: Option<Key>,
}

/// How long a relayed query waits for the uplink's answer before it gets SERVFAIL.
const RESOLVE_WAIT: u64 = 5_000_000;
/// Queries relayed at once.
const MAX_RESOLVING: usize = 256;

/// How long `reset-after` waits after the host acknowledged its bytes. An OS throws away what
/// an app has not read yet when a reset comes (Windows does), so without the wait an app sees
/// fewer bytes than the rule says.
const RESET_GRACE: u64 = 250_000;

struct HttpEntry {
    method: String,
    url: String,
    status: u16,
    route: Option<String>,
    count: u64,
}

impl HttpEntry {
    fn line(&self) -> String {
        format!("{} {} -> {}", self.method, self.url, self.status)
    }

    fn json(&self) -> Value {
        json!({ "method": self.method, "url": self.url, "status": self.status, "route": self.route, "count": self.count })
    }
}

pub struct Lan {
    gateway_mac: [u8; 6],
    gateway_ll: Ipv6Addr,
    gateway6: Ipv6Addr,
    state: NetworkState,
    leases: BTreeMap<[u8; 6], Lease>,
    last_lease: Option<[u8; 6]>,
    declined: BTreeSet<Ipv4Addr>,
    host_addresses: BTreeSet<IpAddr>,
    groups: BTreeSet<IpAddr>,
    inbound: Vec<Queued>,
    outbound: Vec<Queued>,
    /// When each direction's rate cap next lets a frame start: inbound, outbound.
    free: [u64; 2],
    rng: u64,
    seq: u64,
    dns_log: VecDeque<DnsEntry>,
    flow_log: VecDeque<FlowEntry>,
    /// What `expect` has not consumed yet, and how many events there have been.
    events: VecDeque<NetEvent>,
    events_seen: u64,
    traffic: Traffic,
    recorder: Option<Recorder>,
    tcp: Tcp,
    conns: BTreeMap<Key, Conn>,
    /// The host's MAC address, which the connections' segments go to.
    host_mac: Option<[u8; 6]>,
    http_log: VecDeque<HttpEntry>,
    /// The host pressed the portal page's Accept since the agent last set the portal.
    portal_accepted: bool,
    /// The way out, under `--internet nat`; the daemon gives it after the plug.
    uplink: Option<Box<dyn Uplink>>,
    /// The next uplink flow's number.
    next_flow: u64,
    connecting: BTreeMap<Key, Connecting>,
    udp: BTreeMap<UdpKey, UdpFlow>,
    resolving: BTreeMap<u64, Resolving>,
    /// When the frame being answered arrived.
    clock: u64,
}

impl Lan {
    pub fn new(spec: &NetworkSpec, serial: &str) -> Lan {
        let gateway_mac = Mac::of_gateway(&spec.subnet).0;
        let seed = spec
            .seed
            .unwrap_or_else(|| u64::from(super::fnv(serial.as_bytes())) << 32 | 0x9E37_79B9);
        let gateway_ll = wire::link_local(gateway_mac);
        let gateway6 = Ipv6Addr::from(u128::from(spec.prefix6) + 1);
        let v4 = spec
            .ip
            .v4()
            .then_some((spec.subnet.gateway(), spec.subnet.prefix));
        let v6: &[Ipv6Addr] = if spec.ip.v6() {
            &[gateway6, gateway_ll]
        } else {
            &[]
        };
        Lan {
            tcp: Tcp::new(v4, v6, seed, 0),
            conns: BTreeMap::new(),
            host_mac: None,
            http_log: VecDeque::new(),
            portal_accepted: false,
            uplink: None,
            next_flow: 1,
            connecting: BTreeMap::new(),
            udp: BTreeMap::new(),
            resolving: BTreeMap::new(),
            clock: 0,
            gateway_mac,
            gateway_ll,
            gateway6,
            state: NetworkState::new(spec),
            leases: BTreeMap::new(),
            last_lease: None,
            declined: BTreeSet::new(),
            host_addresses: BTreeSet::new(),
            groups: BTreeSet::new(),
            inbound: Vec::new(),
            outbound: Vec::new(),
            free: [0; 2],
            // xorshift's state must not be zero.
            rng: seed.max(1),
            seq: 0,
            dns_log: VecDeque::new(),
            flow_log: VecDeque::new(),
            events: VecDeque::new(),
            events_seen: 0,
            traffic: Traffic::default(),
            recorder: None,
        }
    }

    /// Take what the agent set. Pulling the cable loses the frames in flight.
    pub fn set(&mut self, state: &NetworkState) {
        if state.conditions.down && !self.state.conditions.down {
            self.traffic.dropped_link_down += (self.inbound.len() + self.outbound.len()) as u64;
            self.inbound.clear();
            self.outbound.clear();
        }
        if state.portal_set != self.state.portal_set {
            self.portal_accepted = false;
        }
        self.state = state.clone();
    }

    /// Give the far side its way out to the internet, for `--internet nat`.
    pub fn set_uplink(&mut self, uplink: Box<dyn Uplink>) {
        self.uplink = Some(uplink);
    }

    /// Whether flows to addresses that are not ours go out through the uplink.
    fn nat(&self) -> bool {
        self.state.internet == Internet::Nat && self.uplink.is_some()
    }

    fn flow_id(&mut self) -> u64 {
        self.next_flow += 1;
        self.next_flow
    }

    /// Whether the network has a portal, and it is open: by the agent, or by the host's Accept.
    fn portal_open(&self) -> Option<bool> {
        self.state
            .portal
            .map(|p| p == PortalState::Open || self.portal_accepted)
    }

    fn portal_closed(&self) -> bool {
        self.portal_open() == Some(false)
    }

    /// The portal's URL: by name where the host has this network's DNS.
    fn portal_url(&self) -> String {
        let gateway = if self.state.ip.v4() {
            IpAddr::V4(self.state.subnet.gateway())
        } else {
            IpAddr::V6(self.gateway6)
        };
        portal::url(
            self.state.route != RouteMode::Link,
            &self.state.domain,
            gateway,
        )
    }

    /// The portal's API URI (RFC 8908), which DHCP and the router advertisement offer.
    fn portal_api(&self) -> Option<String> {
        self.state
            .portal
            .map(|_| format!("{}api", self.portal_url()))
    }

    /// The far side's own addresses that hosts reach it at, of the versions it carries.
    fn gateways(&self) -> Vec<IpAddr> {
        let mut g = Vec::new();
        if self.state.ip.v4() {
            g.push(IpAddr::V4(self.state.subnet.gateway()));
        }
        if self.state.ip.v6() {
            g.push(IpAddr::V6(self.gateway6));
        }
        g
    }

    pub fn link_up(&self) -> bool {
        !self.state.conditions.down
    }

    /// The link speed the adapter reports: the rate cap, or a nominal gigabit.
    pub fn speed(&self) -> u64 {
        self.state.conditions.rate.unwrap_or(1_000_000_000)
    }

    /// A frame the host sent, at `now` microseconds.
    pub fn from_host(&mut self, now: u64, frame: &[u8]) {
        self.traffic.frames_from_host += 1;
        self.traffic.bytes_from_host += frame.len() as u64;
        if let Some(r) = &mut self.recorder {
            r.push(now, Direction::Outbound, frame);
        }
        if let Some(due) = self.schedule(0, now, frame.len()) {
            self.enqueue(false, due, frame.to_vec());
        }
    }

    /// Answer what has arrived by `now`, and return the frames that reach the host by then.
    pub fn poll(&mut self, now: u64) -> Vec<Vec<u8>> {
        while self.inbound.first().is_some_and(|q| q.due <= now) {
            let q = self.inbound.remove(0);
            self.clock = q.due;
            for reply in self.process(&q.frame) {
                if let Some(due) = self.schedule(1, q.due, reply.len()) {
                    self.enqueue(true, due, reply);
                }
            }
            self.pump(q.due);
        }
        self.pump(now);
        let ready = self.outbound.partition_point(|q| q.due <= now);
        let mut out = Vec::with_capacity(ready);
        for q in self.outbound.drain(..ready) {
            self.traffic.frames_to_host += 1;
            self.traffic.bytes_to_host += q.frame.len() as u64;
            if let Some(r) = &mut self.recorder {
                r.push(q.due, Direction::Inbound, &q.frame);
            }
            out.push(q.frame);
        }
        out
    }

    /// A packet the host sent over a layer-3 link (a tunnel), at `now`: IPv4 or IPv6, with no
    /// Ethernet header. The far side puts one on it, from the host's MAC address on such a link
    /// to the gateway's, and takes it as [`Lan::from_host`] takes a frame; a recording shows
    /// that header. Anything that is not an IP packet goes.
    pub fn from_host_packet(&mut self, now: u64, packet: &[u8]) {
        let ethertype = match packet.first().map(|b| b >> 4) {
            Some(4) => wire::ETHERTYPE_IPV4,
            Some(6) => wire::ETHERTYPE_IPV6,
            _ => return,
        };
        self.from_host(
            now,
            &wire::frame(self.gateway_mac, TUNNEL_HOST_MAC, ethertype, packet),
        );
    }

    /// The packets that reach a layer-3 link's host by `now`: [`Lan::poll`]'s IP frames
    /// without their Ethernet header. The host on such a link sends no ARP or neighbour
    /// solicitation, so the far side has nothing else for it.
    pub fn poll_packets(&mut self, now: u64) -> Vec<Vec<u8>> {
        let frames = self.poll(now);
        frames
            .iter()
            .filter_map(|f| wire::parse_frame(f))
            .filter(|f| matches!(f.ethertype, wire::ETHERTYPE_IPV4 | wire::ETHERTYPE_IPV6))
            .map(|f| f.payload.to_vec())
            .collect()
    }

    /// What a layer-3 link gives the host in place of DHCP and the router advertisement, per
    /// `--route`: the subnet and /64 only (`link`); those, and the DNS server for the
    /// network's domain (`domain`); or the default routes, and the DNS server for every name
    /// (`default`). As in the router advertisement, there is no IPv6 default route under NAT
    /// when the way out has no IPv6.
    pub fn tunnel_settings(&self) -> TunnelSettings {
        let route = self.state.route;
        let subnet = self.state.subnet;
        let ipv4 = self.state.ip.v4().then(|| TunnelV4 {
            address: subnet.at(FIRST_LEASE),
            mask: subnet.mask(),
            routes: match route {
                RouteMode::Default => vec![(Ipv4Addr::UNSPECIFIED, Ipv4Addr::UNSPECIFIED)],
                RouteMode::Link | RouteMode::Domain => vec![(subnet.base, subnet.mask())],
            },
        });
        let ipv6_out =
            self.state.internet != Internet::Nat || self.uplink.as_ref().is_none_or(|u| u.ipv6());
        let ipv6 = self.state.ip.v6().then(|| TunnelV6 {
            address: Ipv6Addr::from(u128::from(self.state.prefix6) + TUNNEL_HOST6),
            prefix: 64,
            routes: match route {
                RouteMode::Default if ipv6_out => vec![(Ipv6Addr::UNSPECIFIED, 0)],
                RouteMode::Default | RouteMode::Link | RouteMode::Domain => {
                    vec![(self.state.prefix6, 64)]
                }
            },
        });
        let dns = match route {
            RouteMode::Link => None,
            RouteMode::Domain | RouteMode::Default => Some(TunnelDns {
                servers: self.gateways(),
                match_domains: if route == RouteMode::Domain {
                    vec![self.state.domain.clone()]
                } else {
                    Vec::new()
                },
                search_domains: vec![self.state.domain.clone()],
            }),
        };
        TunnelSettings {
            mtu: MTU,
            ipv4,
            ipv6,
            dns,
        }
    }

    /// Start recording the cable; `wall` is the time of day at `now`, in microseconds since
    /// the Unix epoch, for the recording's timestamps. Replaces a running recording.
    pub fn start_recording(&mut self, now: u64, wall: u64) {
        self.recorder = Some(Recorder::new(now, wall));
    }

    pub fn stop_recording(&mut self, now: u64) -> Option<Capture> {
        self.recorder.take().map(|r| r.finish(now))
    }

    /// The events `expect` has not consumed, oldest first.
    pub fn events(&self, since: u64) -> Vec<NetEvent> {
        // In sequence order, so those from `since` on are a tail.
        let skip = self.events.partition_point(|e| e.seq < since);
        self.events.range(skip..).cloned().collect()
    }

    /// Consume the events up to and including `seq`.
    pub fn consume_events(&mut self, seq: u64) {
        while self.events.front().is_some_and(|e| e.seq <= seq) {
            self.events.pop_front();
        }
    }

    fn event(&mut self, kind: &str, line: String, mut json: Value) {
        json["kind"] = json!(kind);
        if let Some(o) = json.as_object_mut() {
            o.remove("count");
        }
        if self.events.len() == MAX_EVENTS {
            self.events.pop_front();
        }
        self.events.push_back(NetEvent {
            seq: self.events_seen,
            line: format!("{kind} {line}"),
            json,
        });
        self.events_seen += 1;
    }

    /// What the host did on the network, for `get`.
    pub fn observed(&self) -> Value {
        let lease = self
            .last_lease
            .and_then(|mac| self.leases.get(&mac).map(|l| (mac, l)))
            .map(|(mac, l)| {
                json!({
                    "mac": Mac(mac),
                    "ip": l.ip,
                    "state": l.state,
                    "host_name": l.host_name,
                    "vendor_class": l.vendor_class,
                    "client_id": l.client_id,
                    "parameters": l.parameters,
                })
            });
        json!({
            "link": if self.link_up() { "up" } else { "down" },
            "lease": lease,
            "addresses": self.host_addresses,
            "multicast": self.groups,
            "dns": {
                "last": self.dns_log.back().map(DnsEntry::line),
                "recent": self.dns_log.iter().map(DnsEntry::json).collect::<Vec<_>>(),
            },
            "flows": {
                "last": self.flow_log.back().map(FlowEntry::line),
                "recent": self.flow_log.iter().map(FlowEntry::json).collect::<Vec<_>>(),
            },
            "http": {
                "last": self.http_log.back().map(HttpEntry::line),
                "recent": self.http_log.iter().map(HttpEntry::json).collect::<Vec<_>>(),
            },
            "events": { "unread": self.events.len(), "total": self.events_seen },
            "connections": self.conns.len() + self.connecting.len(),
            "internet": self.state.internet.name(),
            "uplink": self.uplink.as_ref().map(|u| u.observed()),
            "portal": self.portal_open().map(|open| json!({
                "state": if open { "open" } else { "closed" },
                "accepted_by_host": self.portal_accepted,
                "url": self.portal_url(),
            })),
            "traffic": {
                "frames_from_host": self.traffic.frames_from_host,
                "bytes_from_host": self.traffic.bytes_from_host,
                "frames_to_host": self.traffic.frames_to_host,
                "bytes_to_host": self.traffic.bytes_to_host,
                "lost": self.traffic.lost,
                "dropped_link_down": self.traffic.dropped_link_down,
                "overflowed": self.traffic.overflowed,
            },
        })
    }

    /// When a frame of `len` bytes sent at `now` arrives, in direction 0 (from the host) or 1
    /// (to it); `None` if the link loses it.
    fn schedule(&mut self, direction: usize, now: u64, len: usize) -> Option<u64> {
        let c = self.state.conditions;
        if c.down {
            self.traffic.dropped_link_down += 1;
            return None;
        }
        if c.loss > 0.0 && self.random() * 100.0 < c.loss {
            self.traffic.lost += 1;
            return None;
        }
        // A frame the full queue will drop takes no time on the link: counting it would push
        // the link's free time on past every frame after a burst, pings and DHCP included.
        let queue = if direction == 1 {
            &self.outbound
        } else {
            &self.inbound
        };
        if queue.len() >= MAX_QUEUE {
            self.traffic.overflowed += 1;
            return None;
        }
        let mut at = now;
        if let Some(rate) = c.rate {
            let start = self.free[direction].max(now);
            self.free[direction] = start + (len as u64 * 8 * 1_000_000).div_ceil(rate);
            at = self.free[direction];
        }
        let mut delay = c.latency_ms as i64 * 1000;
        if c.jitter_ms > 0 {
            let spread = c.jitter_ms as f64 * 1000.0;
            delay += ((self.random() * 2.0 - 1.0) * spread) as i64;
        }
        Some(at + delay.max(0) as u64)
    }

    fn enqueue(&mut self, to_host: bool, due: u64, frame: Vec<u8>) {
        let queue = if to_host {
            &mut self.outbound
        } else {
            &mut self.inbound
        };
        if queue.len() >= MAX_QUEUE {
            self.traffic.overflowed += 1;
            return;
        }
        self.seq += 1;
        let seq = self.seq;
        let at = queue.partition_point(|q| (q.due, q.seq) <= (due, seq));
        queue.insert(at, Queued { due, seq, frame });
    }

    /// xorshift64* (Vigna 2016), as a fraction in [0, 1).
    fn random(&mut self) -> f64 {
        self.rng ^= self.rng >> 12;
        self.rng ^= self.rng << 25;
        self.rng ^= self.rng >> 27;
        (self.rng.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as f64 / (1u64 << 53) as f64
    }

    /// The far side's answers to one frame from the host.
    fn process(&mut self, frame: &[u8]) -> Vec<Vec<u8>> {
        let Some(f) = wire::parse_frame(frame) else {
            return Vec::new();
        };
        // A unicast frame for another address is not ours to answer.
        if !wire::is_group(&f.dst) && f.dst != self.gateway_mac {
            return Vec::new();
        }
        let replies = match f.ethertype {
            wire::ETHERTYPE_ARP if self.state.ip.v4() => self.arp(f.payload),
            wire::ETHERTYPE_IPV4 if self.state.ip.v4() => match wire::parse_ipv4(f.payload) {
                Some(p) => self.ip(&p, f.src),
                None => Vec::new(),
            },
            wire::ETHERTYPE_IPV6 if self.state.ip.v6() => match wire::parse_ipv6(f.payload) {
                Some(p) => self.ip(&p, f.src),
                None => Vec::new(),
            },
            _ => Vec::new(),
        };
        replies
            .into_iter()
            .map(|(dst, ethertype, payload)| {
                wire::frame(dst, self.gateway_mac, ethertype, &payload)
            })
            .collect()
    }

    fn saw(&mut self, ip: IpAddr) {
        if !ip.is_unspecified()
            && !ip.is_multicast()
            && ip != IpAddr::V4(Ipv4Addr::BROADCAST)
            && self.host_addresses.len() < MAX_SEEN
        {
            self.host_addresses.insert(ip);
        }
    }

    /// ARP (RFC 826): answer a request for one of our addresses. A probe (sender 0.0.0.0,
    /// RFC 5227) is a host checking an address is free, and goes unanswered unless it is ours.
    fn arp(&mut self, p: &[u8]) -> Vec<([u8; 6], u16, Vec<u8>)> {
        if p.len() < 28 || p[0..6] != [0, 1, 8, 0, 6, 4] {
            return Vec::new();
        }
        let op = u16::from_be_bytes([p[6], p[7]]);
        let sha: [u8; 6] = p[8..14].try_into().expect("six bytes");
        let spa = Ipv4Addr::new(p[14], p[15], p[16], p[17]);
        let tpa = Ipv4Addr::new(p[24], p[25], p[26], p[27]);
        self.saw(spa.into());
        if op != 1 || spa == tpa || !self.owns(IpAddr::V4(tpa)) {
            return Vec::new();
        }
        let mut reply = vec![0, 1, 8, 0, 6, 4, 0, 2];
        reply.extend_from_slice(&self.gateway_mac);
        reply.extend_from_slice(&tpa.octets());
        reply.extend_from_slice(&sha);
        reply.extend_from_slice(&spa.octets());
        vec![(sha, wire::ETHERTYPE_ARP, reply)]
    }

    /// Whether an address is one of the far side's: the gateway, or a fake host.
    fn owns(&self, ip: IpAddr) -> bool {
        let gateway = match ip {
            IpAddr::V4(a) => a == self.state.subnet.gateway(),
            IpAddr::V6(a) => a == self.gateway6 || a == self.gateway_ll,
        };
        gateway || self.state.hosts.values().flatten().any(|a| *a == ip)
    }

    /// The names the far side gave an address: fake hosts', and `dns` rules'.
    fn names_of(&self, ip: IpAddr) -> Vec<String> {
        let hosts = self
            .state
            .hosts
            .iter()
            .filter(|(_, a)| a.contains(&ip))
            .map(|(n, _)| n.clone());
        let rules = self.state.dns.iter().filter(|(_, a)| matches!(a, DnsAnswer::Records(list) if list.contains(&DnsRecord::Address(ip)))).map(|(n, _)| n.clone());
        let mut names: Vec<String> = hosts.chain(rules).collect();
        names.dedup();
        names
    }

    fn ip(&mut self, p: &Packet<'_>, src_mac: [u8; 6]) -> Vec<([u8; 6], u16, Vec<u8>)> {
        self.saw(p.src.into());
        let ethertype = match p.src {
            Ip::V4(_) => wire::ETHERTYPE_IPV4,
            Ip::V6(_) => wire::ETHERTYPE_IPV6,
        };
        let dst: IpAddr = p.dst.into();
        let to_group = dst.is_multicast()
            || dst == IpAddr::V4(Ipv4Addr::BROADCAST)
            || dst == IpAddr::V4(self.state.subnet.broadcast());
        let reply = |payload: Vec<u8>| vec![(src_mac, ethertype, payload)];
        match p.proto {
            wire::PROTO_UDP => {
                let Some(u) = wire::parse_udp(p.payload) else {
                    return Vec::new();
                };
                if u.dst_port == dhcp::SERVER_PORT && ethertype == wire::ETHERTYPE_IPV4 {
                    return match dhcp::parse(u.data) {
                        Some(m) => self.dhcp(&m),
                        None => Vec::new(),
                    };
                }
                if u.dst_port == dns::PORT && self.is_gateway(dst) {
                    let Some(q) = dns::parse(u.data) else {
                        return Vec::new();
                    };
                    if self.relays(&q) {
                        // Too many lookups out at once, or the uplink not attached yet (the host
                        // asks while it enumerates): no answer, which the host retries, not a
                        // "no such name" it would cache for a name that may well exist.
                        if self.resolving.len() >= MAX_RESOLVING || self.uplink.is_none() {
                            return Vec::new();
                        }
                        let id = self.flow_id();
                        if let Some(uplink) = self.uplink.as_mut() {
                            uplink.resolve(id, u.data, false);
                        }
                        self.resolving.insert(
                            id,
                            Resolving {
                                mac: src_mac,
                                host: p.src,
                                port: u.src_port,
                                ours: p.dst,
                                query: q,
                                started: self.clock,
                                tcp: None,
                            },
                        );
                        return Vec::new();
                    }
                    return self
                        .dns(&q)
                        .map(|answer| {
                            reply(wire::ip_packet(
                                p.dst,
                                p.src,
                                wire::PROTO_UDP,
                                &wire::udp(dns::PORT, u.src_port, &datagram(&q, answer, p.dst)),
                            ))
                        })
                        .unwrap_or_default();
                }
                if to_group {
                    return Vec::new();
                }
                self.flow(p, "udp", Some(u.dst_port), src_mac, None, None)
            }
            wire::PROTO_TCP if !to_group => {
                let Some(t) = wire::parse_tcp(p.payload) else {
                    return Vec::new();
                };
                let key = Key {
                    host: (p.src.into(), t.src_port),
                    far: (dst, t.dst_port),
                };
                if self.tcp.knows(&key) {
                    self.host_mac = Some(src_mac);
                    self.tcp.input(p.raw);
                    return Vec::new();
                }
                if self.connecting.contains_key(&key) {
                    // The host sent its SYN again while the far end is still being reached.
                    return Vec::new();
                }
                let new = t.flags & (wire::TCP_SYN | wire::TCP_ACK) == wire::TCP_SYN;
                let rst = wire::tcp_reset(&t);
                if !new {
                    // A segment of no connection we know: reset it, unless a rule drops it.
                    let dropped = self.rule_for(dst, Some(t.dst_port)) == Some(FlowAction::Drop);
                    return match (dropped, rst) {
                        (false, Some(rst)) => {
                            reply(wire::ip_packet(p.dst, p.src, wire::PROTO_TCP, &rst))
                        }
                        _ => Vec::new(),
                    };
                }
                self.flow(p, "tcp", Some(t.dst_port), src_mac, rst, Some(key))
            }
            wire::PROTO_ICMP => self.icmpv4(p, src_mac, to_group),
            wire::PROTO_IGMP => {
                self.igmp(p.payload);
                Vec::new()
            }
            wire::PROTO_ICMPV6 => self.icmpv6(p, src_mac, to_group),
            _ => Vec::new(),
        }
    }

    fn is_gateway(&self, ip: IpAddr) -> bool {
        match ip {
            IpAddr::V4(a) => a == self.state.subnet.gateway(),
            IpAddr::V6(a) => a == self.gateway6 || a == self.gateway_ll,
        }
    }

    /// The newest rule that matches, by the destination's address and names.
    fn rule(&self, dst: IpAddr, port: Option<u16>) -> Option<&FlowRule> {
        let names = self.names_of(dst);
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        self.state
            .flows
            .iter()
            .rev()
            .find(|r| r.target.matches(dst, &names) && (r.port.is_none() || r.port == port))
    }

    fn rule_for(&self, dst: IpAddr, port: Option<u16>) -> Option<FlowAction> {
        self.rule(dst, port).map(|r| r.action)
    }

    /// Decide a new flow, log it, and answer it: `refusal` is what refusing it sends (a TCP
    /// reset), or none for an ICMP port unreachable. `key` is a TCP connection's, which the far
    /// side takes when an HTTP route listens on its port.
    fn flow(
        &mut self,
        p: &Packet<'_>,
        proto: &'static str,
        port: Option<u16>,
        src_mac: [u8; 6],
        refusal: Option<Vec<u8>>,
        key: Option<Key>,
    ) -> Vec<([u8; 6], u16, Vec<u8>)> {
        let dst: IpAddr = p.dst.into();
        let rule = self.rule(dst, port).cloned();
        let lets_through = matches!(
            rule.as_ref().map(|r| r.action),
            None | Some(FlowAction::Allow | FlowAction::ResetAfter)
        );
        if lets_through
            && self.state.internet == Internet::Nat
            && !self.owns(dst)
            && !self.portal_closed()
            && goes_out(dst)
        {
            // Until the uplink is attached, just after the plug, a flow out goes unanswered, and
            // the host sends it again, rather than learning there is no route.
            if self.uplink.is_none() {
                return Vec::new();
            }
            return self.go_out(p, proto, port, src_mac, refusal, key, rule);
        }
        // A portal takes plain HTTP to its own address, and while closed to any address.
        let portal_takes = key.is_some()
            && port == Some(80)
            && self.state.portal.is_some()
            && (self.portal_closed() || self.is_gateway(dst));
        let dns_takes = key.is_some() && port == Some(dns::PORT) && self.is_gateway(dst);
        let listens = portal_takes
            || dns_takes
            || (key.is_some()
                && port.is_some_and(|port| {
                    responder::routes_at(&self.state, dst, port)
                        .next()
                        .is_some()
                }));
        // Too many connections at once: refused, as a server's full backlog is.
        let room = self.tcp.len() < MAX_CONNECTIONS;
        // With no rule, a port something listens on takes the connection, another port of a
        // far-side address refuses it, and any other address has no route. A closed portal
        // refuses every flow it does not take.
        let outcome = match (rule.as_ref().map(|r| r.action), self.owns(dst)) {
            (Some(FlowAction::Drop), _) => Outcome::Dropped,
            (Some(FlowAction::Refuse), _) => Outcome::Refused,
            _ if self.portal_closed() && !portal_takes && !dns_takes => Outcome::Refused,
            (Some(FlowAction::Allow | FlowAction::ResetAfter) | None, _) if listens && room => {
                Outcome::Connected
            }
            (Some(FlowAction::Allow | FlowAction::ResetAfter), _) | (None, true) => {
                Outcome::Refused
            }
            (None, false) => Outcome::Unreachable,
        };
        self.log_flow(proto, dst, port, rule.as_ref().map(|r| r.action), &outcome);
        if let (Outcome::Connected, Some(key)) = (&outcome, key) {
            self.host_mac = Some(src_mac);
            let reset_after = rule
                .filter(|r| r.action == FlowAction::ResetAfter)
                .and_then(|r| r.bytes);
            let app = if dns_takes && !portal_takes {
                App::Dns(DnsTcp::default())
            } else {
                App::Responder(Box::new(Responder::new()))
            };
            self.conns.insert(key, Conn::new(app, reset_after));
            self.tcp.accept(key, p.raw);
            return Vec::new();
        }
        let v6 = matches!(p.src, Ip::V6(_));
        let ethertype = if v6 {
            wire::ETHERTYPE_IPV6
        } else {
            wire::ETHERTYPE_IPV4
        };
        let packet = match outcome {
            Outcome::Dropped
            | Outcome::Answered
            | Outcome::Connected
            | Outcome::Reset
            | Outcome::Relayed
            | Outcome::TimedOut => return Vec::new(),
            Outcome::Refused => match refusal {
                Some(rst) => wire::ip_packet(p.dst, p.src, wire::PROTO_TCP, &rst),
                // Port unreachable: ICMP 3/3, ICMPv6 1/4.
                None => self.icmp_error(p, if v6 { (1, 4) } else { (3, 3) }),
            },
            // No route: ICMP 3/0 (net unreachable), ICMPv6 1/0.
            Outcome::Unreachable => self.icmp_error(p, if v6 { (1, 0) } else { (3, 0) }),
        };
        vec![(src_mac, ethertype, packet)]
    }

    /// An ICMP error about `p`, from the gateway, or from the far-side address it was sent to
    /// when that is ours (a closed port answers for itself).
    fn icmp_error(&self, p: &Packet<'_>, (kind, code): (u8, u8)) -> Vec<u8> {
        let dst: IpAddr = p.dst.into();
        match p.src {
            Ip::V4(_) => {
                let from = if self.owns(dst) {
                    p.dst
                } else {
                    Ip::V4(self.state.subnet.gateway())
                };
                wire::ip_packet(
                    from,
                    p.src,
                    wire::PROTO_ICMP,
                    &wire::icmpv4(kind, code, &wire::error_quote(p.raw, false)),
                )
            }
            Ip::V6(src) => {
                let gateway = if src.segments()[0] & 0xFFC0 == 0xFE80 {
                    self.gateway_ll
                } else {
                    self.gateway6
                };
                let from = if self.owns(dst) {
                    p.dst
                } else {
                    Ip::V6(gateway)
                };
                wire::ip_packet(
                    from,
                    p.src,
                    wire::PROTO_ICMPV6,
                    &wire::icmpv6(kind, code, &wire::error_quote(p.raw, true)),
                )
            }
        }
    }

    fn log_flow(
        &mut self,
        proto: &'static str,
        to: IpAddr,
        port: Option<u16>,
        rule: Option<FlowAction>,
        outcome: &Outcome,
    ) {
        let entry = FlowEntry {
            proto,
            to,
            port,
            names: self.names_of(to),
            rule,
            outcome: outcome.name(),
            count: 1,
        };
        self.event("flow", entry.line(), entry.json());
        // The same flow again (UDP retries, a ping each second) counts on its entry, which
        // moves to the end.
        if let Some(i) = self.flow_log.iter().position(|e| {
            e.proto == entry.proto
                && e.to == entry.to
                && e.port == entry.port
                && e.outcome == entry.outcome
        }) {
            let mut e = self.flow_log.remove(i).expect("index in range");
            e.count += 1;
            self.flow_log.push_back(e);
            return;
        }
        if self.flow_log.len() == LOG_LEN {
            self.flow_log.pop_front();
        }
        self.flow_log.push_back(entry);
    }

    /// Run the connections at `now`: smoltcp takes what came in, the responders answer, and
    /// the segments for the host go through the link's conditions.
    fn pump(&mut self, now: u64) {
        self.uplink_poll(now);
        if self.conns.is_empty() {
            return;
        }
        let mut packets = self.tcp.poll(now);
        self.serve(now);
        packets.extend(self.tcp.poll(now));
        for key in self.tcp.sweep() {
            if let (
                Some(Conn {
                    app: App::Uplink(id),
                    ..
                }),
                Some(uplink),
            ) = (self.conns.remove(&key), self.uplink.as_mut())
            {
                uplink.close(id);
            }
        }
        let Some(mac) = self.host_mac else { return };
        for packet in packets {
            let ethertype = match packet.first().map(|b| b >> 4) {
                Some(4) => wire::ETHERTYPE_IPV4,
                Some(6) => wire::ETHERTYPE_IPV6,
                _ => continue,
            };
            let frame = wire::frame(mac, self.gateway_mac, ethertype, &packet);
            if let Some(due) = self.schedule(1, now, frame.len()) {
                self.enqueue(true, due, frame);
            }
        }
    }

    /// Each connection reads what the host sent, sends what is due, and closes or resets as
    /// its responder, its far end and its rule say.
    fn serve(&mut self, now: u64) {
        let mut served: Vec<Served> = Vec::new();
        let mut queries: Vec<(Key, Vec<u8>)> = Vec::new();
        let mut resets = Vec::new();
        let portal = self.portal_open().map(|open| (open, self.portal_url()));
        let gateways = [
            IpAddr::V4(self.state.subnet.gateway()),
            IpAddr::V6(self.gateway6),
            IpAddr::V6(self.gateway_ll),
        ];
        for key in self.tcp.keys() {
            let (Some(conn), Some(socket)) = (self.conns.get_mut(&key), self.tcp.socket(&key))
            else {
                continue;
            };
            // The host has sent its FIN: before the far side's own (CLOSE-WAIT, LAST-ACK) or after
            // it (CLOSING, TIME-WAIT, when the far end closed first).
            use smoltcp::socket::tcp::State;
            let host_done = matches!(
                socket.state(),
                State::CloseWait | State::LastAck | State::Closing | State::TimeWait
            );
            match &mut conn.app {
                App::Responder(responder) => {
                    let mut data = Vec::new();
                    let mut buf = [0u8; 4096];
                    // One answer at a time: while one is still going out, the host's next
                    // requests wait in smoltcp, whose window then closes on the host, so
                    // pipelined requests to a host that reads nothing queue nothing here.
                    while socket.can_recv() && !responder.pending() {
                        match socket.recv_slice(&mut buf) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => data.extend_from_slice(&buf[..n]),
                        }
                    }
                    if !data.is_empty() {
                        let ctx = Context {
                            state: &self.state,
                            portal: portal.clone(),
                            to_gateway: gateways.contains(&key.far.0),
                        };
                        served.extend(responder.take(&ctx, key.far.0, key.far.1, &data, now));
                    }
                }
                App::Uplink(id) => {
                    let Some(uplink) = self.uplink.as_mut() else {
                        continue;
                    };
                    // The host's bytes go out as fast as the uplink takes them. The rest wait
                    // in smoltcp, whose window then closes on the host.
                    while socket.can_recv() {
                        let took = socket.recv(|buf| {
                            let n = uplink.write(*id, buf);
                            (n, n)
                        });
                        if took.unwrap_or(0) == 0 {
                            break;
                        }
                    }
                    if host_done && !socket.can_recv() && !conn.shut {
                        uplink.shutdown(*id);
                        conn.shut = true;
                    }
                }
                App::Dns(d) => {
                    // Read while the answers wait to go out are few; then smoltcp's window
                    // closes on the host.
                    while socket.can_recv()
                        && d.inbox.len() < DNS_TCP_BUFFER
                        && d.out.len() < DNS_TCP_BUFFER
                    {
                        let room = DNS_TCP_BUFFER - d.inbox.len();
                        let took = socket.recv(|buf| {
                            let n = buf.len().min(room);
                            d.inbox.extend_from_slice(&buf[..n]);
                            (n, n)
                        });
                        if took.unwrap_or(0) == 0 {
                            break;
                        }
                    }
                    while let Some(len) = d
                        .inbox
                        .get(..2)
                        .map(|l| u16::from_be_bytes([l[0], l[1]]) as usize)
                    {
                        if d.inbox.len() < 2 + len {
                            break;
                        }
                        queries.push((key, d.inbox[2..2 + len].to_vec()));
                        d.inbox.drain(..2 + len);
                    }
                }
            }
            let established = matches!(
                socket.state(),
                smoltcp::socket::tcp::State::Established | smoltcp::socket::tcp::State::CloseWait
            );
            if let Some(max) = conn.reset_after {
                // Reset once the host has acknowledged the bytes it was to get, and its app has
                // had a moment to read them.
                if established && conn.to_host >= max && socket.send_queue() == 0 {
                    let acked = *conn.acked_at.get_or_insert(now);
                    if now >= acked + RESET_GRACE {
                        socket.abort();
                        resets.push(key);
                    }
                    continue;
                }
            }
            let room = socket.send_capacity() - socket.send_queue();
            let limit = conn
                .reset_after
                .map_or(usize::MAX, |max| max.saturating_sub(conn.to_host) as usize);
            let room = if socket.can_send() {
                room.min(limit)
            } else {
                0
            };
            match &mut conn.app {
                App::Responder(responder) => {
                    if room > 0 {
                        let bytes = responder.due(now, room);
                        let sent = socket.send_slice(&bytes).unwrap_or(0);
                        responder.unsend(&bytes[sent..]);
                        conn.to_host += sent as u64;
                    }
                    // Close when the responder is done, or the host is (it sent its FIN) and
                    // nothing more is coming.
                    if responder.finished() || (host_done && !responder.pending()) {
                        socket.close();
                    }
                }
                App::Dns(d) => {
                    let n = room.min(d.out.len());
                    if n > 0 {
                        let bytes: Vec<u8> = d.out.drain(..n).collect();
                        let sent = socket.send_slice(&bytes).unwrap_or(0);
                        for b in bytes[sent..].iter().rev() {
                            d.out.push_front(*b);
                        }
                        conn.to_host += sent as u64;
                    }
                    if host_done && d.out.is_empty() && d.waiting == 0 {
                        socket.close();
                    }
                }
                App::Uplink(id) => {
                    let Some(uplink) = self.uplink.as_mut() else {
                        continue;
                    };
                    if room == 0 || conn.ended {
                        continue;
                    }
                    match uplink.read(*id, room) {
                        UplinkRead::Data(bytes) => {
                            let sent = socket.send_slice(&bytes).unwrap_or(0);
                            conn.to_host += sent as u64;
                        }
                        UplinkRead::Nothing => {}
                        // The far end's FIN follows what it sent; smoltcp sends it after the
                        // data still queued.
                        UplinkRead::End => {
                            socket.close();
                            conn.ended = true;
                        }
                        UplinkRead::Reset => socket.abort(),
                    }
                }
            }
        }
        for key in resets {
            self.log_flow(
                "tcp",
                key.far.0,
                Some(key.far.1),
                Some(FlowAction::ResetAfter),
                &Outcome::Reset,
            );
        }
        for (key, message) in queries {
            self.dns_over_tcp(key, &message);
        }
        for s in served {
            self.portal_accepted |= s.accepted;
            self.log_http(s);
        }
    }

    /// A query that came over TCP: answered here, or relayed as one over UDP is, its answer
    /// going back on the connection.
    fn dns_over_tcp(&mut self, key: Key, message: &[u8]) {
        let Some(q) = dns::parse(message) else { return };
        if self.relays(&q) {
            if self.resolving.len() >= MAX_RESOLVING || self.uplink.is_none() {
                return;
            }
            let id = self.flow_id();
            if let Some(uplink) = self.uplink.as_mut() {
                uplink.resolve(id, message, true);
            }
            let (mac, ours, host) = (
                self.host_mac.unwrap_or_default(),
                Ip::from(key.far.0),
                Ip::from(key.host.0),
            );
            self.resolving.insert(
                id,
                Resolving {
                    mac,
                    host,
                    port: key.host.1,
                    ours,
                    query: q,
                    started: self.clock,
                    tcp: Some(key),
                },
            );
            if let Some(Conn {
                app: App::Dns(d), ..
            }) = self.conns.get_mut(&key)
            {
                d.waiting += 1;
            }
            return;
        }
        if let Some(answer) = self.dns(&q) {
            // A message is at most 65,535 bytes over TCP, its length a u16 (RFC 1035 §4.2.2):
            // one longer, which only an agent's own rules can make, goes as truncated. A
            // relayed answer came framed, so it fits.
            let answer = if answer.len() > usize::from(u16::MAX) {
                dns::truncated(&q, &answer)
            } else {
                answer
            };
            self.answer_over_tcp(key, &answer, false);
        }
    }

    /// Put an answer on its DNS-over-TCP connection, framed, if that is still open.
    fn answer_over_tcp(&mut self, key: Key, answer: &[u8], relayed: bool) {
        let Some(Conn {
            app: App::Dns(d), ..
        }) = self.conns.get_mut(&key)
        else {
            return;
        };
        if relayed {
            d.waiting = d.waiting.saturating_sub(1);
        }
        d.out.extend((answer.len() as u16).to_be_bytes());
        d.out.extend(answer);
    }

    /// A flow to an address that is not ours, which the rules let through, going out through
    /// the uplink. A TCP connection waits for the uplink to connect; a UDP datagram goes at
    /// once, on its flow's socket.
    #[allow(clippy::too_many_arguments)]
    fn go_out(
        &mut self,
        p: &Packet<'_>,
        proto: &'static str,
        port: Option<u16>,
        src_mac: [u8; 6],
        refusal: Option<Vec<u8>>,
        key: Option<Key>,
        rule: Option<FlowRule>,
    ) -> Vec<([u8; 6], u16, Vec<u8>)> {
        let dst: IpAddr = p.dst.into();
        let v6 = matches!(p.src, Ip::V6(_));
        let ethertype = if v6 {
            wire::ETHERTYPE_IPV6
        } else {
            wire::ETHERTYPE_IPV4
        };
        let action = rule.as_ref().map(|r| r.action);
        if let Some(key) = key {
            let reset = refusal.map(|rst| wire::ip_packet(p.dst, p.src, wire::PROTO_TCP, &rst));
            // Too many connections at once: refused, as a server's full backlog is.
            if self.tcp.len() + self.connecting.len() >= MAX_CONNECTIONS {
                self.log_flow(proto, dst, port, action, &Outcome::Refused);
                return reset
                    .map(|r| vec![(src_mac, ethertype, r)])
                    .unwrap_or_default();
            }
            let id = self.flow_id();
            if let Some(uplink) = self.uplink.as_mut() {
                uplink.connect(id, SocketAddr::new(dst, key.far.1));
            }
            let unreachable = self.icmp_error(p, if v6 { (1, 0) } else { (3, 1) });
            self.connecting.insert(
                key,
                Connecting {
                    id,
                    syn: p.raw.to_vec(),
                    mac: src_mac,
                    rule,
                    ethertype,
                    reset,
                    unreachable,
                },
            );
            return Vec::new();
        }
        let Some(u) = wire::parse_udp(p.payload) else {
            return Vec::new();
        };
        let flow = ((IpAddr::from(p.src), u.src_port), (dst, u.dst_port));
        if !self.udp.contains_key(&flow) {
            if self.udp.len() >= MAX_UDP_FLOWS {
                let oldest = self
                    .udp
                    .iter()
                    .min_by_key(|(_, f)| f.last)
                    .map(|(k, f)| (*k, f.id));
                if let (Some((k, id)), Some(uplink)) = (oldest, self.uplink.as_mut()) {
                    uplink.close(id);
                    self.udp.remove(&k);
                }
            }
            let id = self.flow_id();
            self.udp.insert(
                flow,
                UdpFlow {
                    id,
                    mac: src_mac,
                    last: self.clock,
                },
            );
        }
        let f = self.udp.get_mut(&flow).expect("inserted");
        f.last = self.clock;
        f.mac = src_mac;
        if let Some(uplink) = self.uplink.as_mut() {
            uplink.send_to(f.id, SocketAddr::new(dst, u.dst_port), u.data);
        }
        self.log_flow(proto, dst, port, action, &Outcome::Relayed);
        Vec::new()
    }

    /// What the uplink did since the last poll: connections that connected or failed, UDP
    /// datagrams back, and DNS answers. Idle UDP flows end.
    fn uplink_poll(&mut self, now: u64) {
        let Some(uplink) = self.uplink.as_mut() else {
            return;
        };
        let mut replies: Vec<([u8; 6], u16, Vec<u8>)> = Vec::new();
        let mut flows: Vec<(IpAddr, u16, Option<FlowAction>, Outcome)> = Vec::new();
        let waiting: Vec<Key> = self.connecting.keys().copied().collect();
        for key in waiting {
            let status = uplink.status(self.connecting[&key].id);
            if status == UplinkStatus::Connecting {
                continue;
            }
            let c = self.connecting.remove(&key).expect("waiting");
            let action = c.rule.as_ref().map(|r| r.action);
            let outcome = match status {
                UplinkStatus::Connected => {
                    let reset_after = c
                        .rule
                        .filter(|r| r.action == FlowAction::ResetAfter)
                        .and_then(|r| r.bytes);
                    self.conns
                        .insert(key, Conn::new(App::Uplink(c.id), reset_after));
                    self.host_mac = Some(c.mac);
                    self.tcp.accept(key, &c.syn);
                    Outcome::Connected
                }
                UplinkStatus::Refused => {
                    uplink.close(c.id);
                    replies.extend(c.reset.map(|r| (c.mac, c.ethertype, r)));
                    Outcome::Refused
                }
                UplinkStatus::Unreachable => {
                    uplink.close(c.id);
                    replies.push((c.mac, c.ethertype, c.unreachable));
                    Outcome::Unreachable
                }
                UplinkStatus::TimedOut | UplinkStatus::Connecting => {
                    uplink.close(c.id);
                    Outcome::TimedOut
                }
            };
            flows.push((key.far.0, key.far.1, action, outcome));
        }
        let mut idle = Vec::new();
        for (&((host, host_port), (far, far_port)), f) in self.udp.iter_mut() {
            while let Some(data) = uplink.recv(f.id) {
                f.last = now;
                let (src, dst, ethertype, header) = match (far, host) {
                    (IpAddr::V4(a), IpAddr::V4(b)) => {
                        (Ip::V4(a), Ip::V4(b), wire::ETHERTYPE_IPV4, 28)
                    }
                    (IpAddr::V6(a), IpAddr::V6(b)) => {
                        (Ip::V6(a), Ip::V6(b), wire::ETHERTYPE_IPV6, 48)
                    }
                    _ => continue,
                };
                // A datagram that would need fragmenting is lost, as the far side does not
                // fragment.
                if data.len() + header > MTU as usize {
                    continue;
                }
                replies.push((
                    f.mac,
                    ethertype,
                    wire::ip_packet(
                        src,
                        dst,
                        wire::PROTO_UDP,
                        &wire::udp(far_port, host_port, &data),
                    ),
                ));
            }
            if now.saturating_sub(f.last) > UDP_IDLE {
                idle.push(((host, host_port), (far, far_port)));
            }
        }
        for flow in idle {
            if let Some(f) = self.udp.remove(&flow) {
                uplink.close(f.id);
            }
        }
        let mut tcp_answers = Vec::new();
        let mut answered = Vec::new();
        for (&id, r) in &self.resolving {
            let answer = match uplink.answer(id) {
                Some(answer) => answer,
                None if now.saturating_sub(r.started) > RESOLVE_WAIT => None,
                None => continue,
            };
            uplink.close(id);
            answered.push((id, answer));
        }
        for (id, answer) in answered {
            let r = self.resolving.remove(&id).expect("resolving");
            let (bytes, logged) = match answer
                .as_deref()
                .and_then(|a| dns::read_answer(a).map(|read| (a, read)))
            {
                Some((a, (rcode, addresses))) => (a.to_vec(), (rcode, addresses)),
                None => (
                    dns::answer(&r.query, dns::SERVFAIL, &[]),
                    (dns::SERVFAIL, Vec::new()),
                ),
            };
            let ethertype = if matches!(r.host, Ip::V6(_)) {
                wire::ETHERTYPE_IPV6
            } else {
                wire::ETHERTYPE_IPV4
            };
            match r.tcp {
                Some(key) => tcp_answers.push((key, bytes)),
                None => {
                    let bytes = datagram(&r.query, bytes, r.ours);
                    replies.push((
                        r.mac,
                        ethertype,
                        wire::ip_packet(
                            r.ours,
                            r.host,
                            wire::PROTO_UDP,
                            &wire::udp(dns::PORT, r.port, &bytes),
                        ),
                    ));
                }
            }
            let answer = match logged {
                (dns::NOERROR, addresses) => {
                    json!(addresses.iter().map(IpAddr::to_string).collect::<Vec<_>>())
                }
                (dns::NXDOMAIN, _) => json!("nxdomain"),
                (dns::SERVFAIL, _) => json!("servfail"),
                (dns::REFUSED, _) => json!("refused"),
                (rcode, _) => json!(format!("rcode {rcode}")),
            };
            self.log_dns(DnsEntry {
                name: r.query.name.clone(),
                qtype: dns::type_name(r.query.qtype),
                answer,
                from: "internet",
                count: 1,
            });
        }
        for (to, port, action, outcome) in flows {
            self.log_flow("tcp", to, Some(port), action, &outcome);
        }
        for (key, bytes) in tcp_answers {
            self.answer_over_tcp(key, &bytes, true);
        }
        for (mac, ethertype, packet) in replies {
            let frame = wire::frame(mac, self.gateway_mac, ethertype, &packet);
            if let Some(due) = self.schedule(1, now, frame.len()) {
                self.enqueue(true, due, frame);
            }
        }
    }

    fn log_http(&mut self, s: Served) {
        let entry = HttpEntry {
            method: s.method.clone(),
            url: s.url.clone(),
            status: s.status,
            route: s.route.clone(),
            count: 1,
        };
        self.event("http", entry.line(), entry.json());
        if let Some(i) = self
            .http_log
            .iter()
            .position(|e| e.method == s.method && e.url == s.url && e.status == s.status)
        {
            let mut e = self.http_log.remove(i).expect("index in range");
            e.count += 1;
            self.http_log.push_back(e);
            return;
        }
        if self.http_log.len() == LOG_LEN {
            self.http_log.pop_front();
        }
        self.http_log.push_back(HttpEntry {
            method: s.method,
            url: s.url,
            status: s.status,
            route: s.route,
            count: 1,
        });
    }

    fn icmpv4(
        &mut self,
        p: &Packet<'_>,
        src_mac: [u8; 6],
        to_group: bool,
    ) -> Vec<([u8; 6], u16, Vec<u8>)> {
        // An echo request (type 8) to one of ours is answered unless a rule says otherwise;
        // to anywhere else it is a flow with no route.
        if p.payload.len() < 8 || p.payload[0] != 8 || to_group {
            return Vec::new();
        }
        let reply = || {
            wire::ip_packet(
                p.dst,
                p.src,
                wire::PROTO_ICMP,
                &wire::icmpv4(0, 0, &p.payload[4..]),
            )
        };
        // Refused: communication administratively prohibited (3/13); no route: 3/0.
        match self.echo(p.dst.into()) {
            Outcome::Answered => vec![(src_mac, wire::ETHERTYPE_IPV4, reply())],
            Outcome::Refused => vec![(src_mac, wire::ETHERTYPE_IPV4, self.icmp_error(p, (3, 13)))],
            Outcome::Unreachable => {
                vec![(src_mac, wire::ETHERTYPE_IPV4, self.icmp_error(p, (3, 0)))]
            }
            Outcome::Dropped
            | Outcome::Connected
            | Outcome::Reset
            | Outcome::Relayed
            | Outcome::TimedOut => Vec::new(),
        }
    }

    /// What a ping to `dst` gets, logged: an answer from one of ours, or under NAT from anywhere
    /// (unprivileged ICMP sockets are not to be had everywhere, so the far side answers itself);
    /// otherwise no route. A rule's `drop` and `refuse` apply, `allow` and `reset-after` let it
    /// be, and a closed portal refuses it unless it is to the gateway.
    fn echo(&mut self, dst: IpAddr) -> Outcome {
        let action = self.rule_for(dst, None);
        let answers = self.owns(dst) || (self.nat() && goes_out(dst));
        let outcome = match action {
            Some(FlowAction::Drop) => Outcome::Dropped,
            Some(FlowAction::Refuse) => Outcome::Refused,
            Some(FlowAction::Allow | FlowAction::ResetAfter) | None => {
                if self.portal_closed() && !self.is_gateway(dst) {
                    Outcome::Refused
                } else if answers {
                    Outcome::Answered
                } else {
                    Outcome::Unreachable
                }
            }
        };
        self.log_flow("icmp", dst, None, action, &outcome);
        outcome
    }

    fn icmpv6(
        &mut self,
        p: &Packet<'_>,
        src_mac: [u8; 6],
        to_group: bool,
    ) -> Vec<([u8; 6], u16, Vec<u8>)> {
        let m = p.payload;
        if m.len() < 4 {
            return Vec::new();
        }
        let Ip::V6(src) = p.src else {
            return Vec::new();
        };
        let dst: IpAddr = p.dst.into();
        let to = |ip: Ipv6Addr| {
            if ip.is_unspecified() {
                (
                    wire::ipv6_multicast_mac("ff02::1".parse().expect("all nodes")),
                    "ff02::1".parse().expect("all nodes"),
                )
            } else {
                (src_mac, ip)
            }
        };
        match m[0] {
            // Router solicitation (RFC 4861 §6.2.6): answer with an advertisement.
            133 => {
                let (mac, ip) = to(src);
                vec![(
                    mac,
                    wire::ETHERTYPE_IPV6,
                    wire::ip_packet(
                        Ip::V6(self.gateway_ll),
                        Ip::V6(ip),
                        wire::PROTO_ICMPV6,
                        &self.router_advertisement(),
                    ),
                )]
            }
            // Neighbour solicitation (RFC 4861 §7.2.3).
            135 if m.len() >= 24 => {
                let target =
                    Ipv6Addr::from(<[u8; 16]>::try_from(&m[8..24]).expect("sixteen bytes"));
                if src.is_unspecified() {
                    // Duplicate address detection: the host is about to use `target`.
                    self.saw(target.into());
                    return Vec::new();
                }
                if !self.owns(target.into()) {
                    return Vec::new();
                }
                // Router, solicited, override; and our link-layer address.
                let mut rest = vec![0xE0, 0, 0, 0];
                rest.extend_from_slice(&target.octets());
                rest.extend_from_slice(&[2, 1]);
                rest.extend_from_slice(&self.gateway_mac);
                vec![(
                    src_mac,
                    wire::ETHERTYPE_IPV6,
                    wire::ip_packet(
                        Ip::V6(target),
                        Ip::V6(src),
                        wire::PROTO_ICMPV6,
                        &wire::icmpv6(136, 0, &rest),
                    ),
                )]
            }
            // Echo request.
            // Refused: administratively prohibited (1/1); no route (1/0).
            128 if !to_group => match self.echo(dst) {
                Outcome::Answered => vec![(
                    src_mac,
                    wire::ETHERTYPE_IPV6,
                    wire::ip_packet(
                        p.dst,
                        p.src,
                        wire::PROTO_ICMPV6,
                        &wire::icmpv6(129, 0, &m[4..]),
                    ),
                )],
                Outcome::Refused => {
                    vec![(src_mac, wire::ETHERTYPE_IPV6, self.icmp_error(p, (1, 1)))]
                }
                Outcome::Unreachable => {
                    vec![(src_mac, wire::ETHERTYPE_IPV6, self.icmp_error(p, (1, 0)))]
                }
                Outcome::Dropped
                | Outcome::Connected
                | Outcome::Reset
                | Outcome::Relayed
                | Outcome::TimedOut => Vec::new(),
            },
            // MLDv1 report and done (RFC 2710 §3), MLDv2 report (RFC 3810 §5.2).
            131 | 132 if m.len() >= 24 => {
                let group = IpAddr::V6(Ipv6Addr::from(
                    <[u8; 16]>::try_from(&m[8..24]).expect("sixteen bytes"),
                ));
                self.join(group, m[0] == 131);
                Vec::new()
            }
            143 => {
                self.group_records(&m[4..], 16);
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// IGMPv2 reports and leaves (RFC 2236 §2), IGMPv3 reports (RFC 3376 §4.2).
    fn igmp(&mut self, m: &[u8]) {
        if m.len() < 8 {
            return;
        }
        let group = IpAddr::V4(Ipv4Addr::new(m[4], m[5], m[6], m[7]));
        match m[0] {
            0x16 => self.join(group, true),
            0x17 => self.join(group, false),
            0x22 => self.group_records(&m[4..], 4),
            _ => {}
        }
    }

    /// The group records of an IGMPv3 or MLDv2 report, after its first four bytes: a count,
    /// then records of type, aux length, source count, group, sources and aux data. Modes 2
    /// and 4 (exclude: receive from all) join; mode 3 with no sources (include none) leaves.
    fn group_records(&mut self, m: &[u8], addr_len: usize) {
        let Some(count) = m.get(2..4).map(|c| u16::from_be_bytes([c[0], c[1]])) else {
            return;
        };
        let mut at = 4;
        for _ in 0..count {
            let Some(head) = m.get(at..at + 4) else {
                return;
            };
            let sources = u16::from_be_bytes([head[2], head[3]]) as usize;
            let Some(group) = m.get(at + 4..at + 4 + addr_len) else {
                return;
            };
            let group = match addr_len {
                4 => IpAddr::V4(Ipv4Addr::new(group[0], group[1], group[2], group[3])),
                _ => IpAddr::V6(Ipv6Addr::from(
                    <[u8; 16]>::try_from(group).expect("sixteen bytes"),
                )),
            };
            match head[0] {
                2 | 4 => self.join(group, true),
                3 if sources == 0 => self.join(group, false),
                _ => {}
            }
            at += 4 + addr_len + sources * addr_len + head[1] as usize * 4;
        }
    }

    fn join(&mut self, group: IpAddr, joined: bool) {
        if !joined {
            self.groups.remove(&group);
        } else if self.groups.len() < MAX_SEEN {
            self.groups.insert(group);
        }
    }

    /// The router advertisement (RFC 4861 §4.2): the /64 for SLAAC, and per `--route` a
    /// default router (lifetime) and the DNS server and domain (RFC 8106).
    /// Under NAT with no IPv6 way out, it is no default router: the host's IPv6 flows would
    /// only fail, and Windows waits out a TCP connection that ICMPv6 says is unreachable.
    fn router_advertisement(&self) -> Vec<u8> {
        let route = self.state.route;
        let ipv6_out =
            self.state.internet != Internet::Nat || self.uplink.as_ref().is_none_or(|u| u.ipv6());
        let lifetime = if route == RouteMode::Default && ipv6_out {
            ROUTER_LIFETIME
        } else {
            0
        };
        let mut rest = vec![64, 0];
        rest.extend_from_slice(&lifetime.to_be_bytes());
        rest.extend_from_slice(&[0; 8]);
        // Source link-layer address.
        rest.extend_from_slice(&[1, 1]);
        rest.extend_from_slice(&self.gateway_mac);
        rest.extend_from_slice(&[5, 1, 0, 0]);
        rest.extend_from_slice(&MTU.to_be_bytes());
        // Prefix information: on-link (L) and for address autoconfiguration (A).
        rest.extend_from_slice(&[3, 4, 64, 0xC0]);
        rest.extend_from_slice(&PREFIX_VALID.to_be_bytes());
        rest.extend_from_slice(&PREFIX_PREFERRED.to_be_bytes());
        rest.extend_from_slice(&[0; 4]);
        rest.extend_from_slice(&self.state.prefix6.octets());
        if route != RouteMode::Link {
            rest.extend_from_slice(&[25, 3, 0, 0]);
            rest.extend_from_slice(&DNS_LIFETIME.to_be_bytes());
            rest.extend_from_slice(&self.gateway6.octets());
            let mut names = dns::encode_name(&self.state.domain);
            names.resize(names.len().div_ceil(8) * 8, 0);
            rest.extend_from_slice(&[31, (1 + names.len() / 8) as u8, 0, 0]);
            rest.extend_from_slice(&DNS_LIFETIME.to_be_bytes());
            rest.extend_from_slice(&names);
        }
        if let Some(api) = self.portal_api() {
            // Captive-Portal (RFC 8910 §2.3): the URI, padded with NULs to 8-byte units.
            let mut option = vec![37, 0];
            option.extend_from_slice(api.as_bytes());
            option.resize(option.len().div_ceil(8) * 8, 0);
            option[1] = (option.len() / 8) as u8;
            rest.extend_from_slice(&option);
        }
        wire::icmpv6(134, 0, &rest)
    }

    fn dhcp(&mut self, m: &dhcp::Message) -> Vec<([u8; 6], u16, Vec<u8>)> {
        let server = self.state.subnet.gateway();
        let mac = m.chaddr;
        // Every address taken: no offer, and a request is refused, as a full pool does.
        let lease_ip = self.lease_for(mac);
        if lease_ip.is_none() && m.kind == dhcp::DISCOVER {
            return Vec::new();
        }
        let lease_ip = lease_ip.unwrap_or(Ipv4Addr::UNSPECIFIED);
        let (kind, yiaddr) = match m.kind {
            dhcp::DISCOVER => (dhcp::OFFER, lease_ip),
            dhcp::REQUEST => {
                // The client took another server's offer: forget ours.
                if m.server_id.is_some_and(|s| s != server) {
                    self.leases.remove(&mac);
                    return Vec::new();
                }
                let wanted = m
                    .requested
                    .or((!m.ciaddr.is_unspecified()).then_some(m.ciaddr));
                if wanted == Some(lease_ip) && !lease_ip.is_unspecified() {
                    (dhcp::ACK, lease_ip)
                } else {
                    (dhcp::NAK, Ipv4Addr::UNSPECIFIED)
                }
            }
            dhcp::DECLINE => {
                // Only an address of the pool: the set stays as small as the pool.
                if let Some(ip) = m.requested.filter(|ip| self.in_pool(*ip)) {
                    self.declined.insert(ip);
                }
                self.leases.remove(&mac);
                return Vec::new();
            }
            dhcp::RELEASE => {
                if let Some(l) = self.leases.get_mut(&mac) {
                    l.state = "released";
                }
                return Vec::new();
            }
            dhcp::INFORM => (dhcp::ACK, Ipv4Addr::UNSPECIFIED),
            _ => return Vec::new(),
        };
        if m.kind != dhcp::INFORM && !lease_ip.is_unspecified() {
            let state = match kind {
                dhcp::OFFER => "offered",
                dhcp::ACK => "bound",
                _ => "refused",
            };
            // An unbound holder of the same address gives it up, so the leases stay one per
            // address, and no more than the pool.
            self.leases.retain(|k, l| *k == mac || l.ip != lease_ip);
            self.leases.insert(
                mac,
                Lease {
                    ip: lease_ip,
                    state,
                    host_name: m.host_name.clone(),
                    vendor_class: m.vendor_class.clone(),
                    client_id: m
                        .client_id
                        .as_ref()
                        .map(|c| c.iter().map(|b| format!("{b:02x}")).collect()),
                    parameters: m.parameters.clone(),
                },
            );
            self.last_lease = Some(mac);
        }
        let route = self.state.route;
        let subnet = self.state.subnet;
        let api = self.portal_api();
        let offer = dhcp::Offer {
            server,
            mask: subnet.mask(),
            broadcast: subnet.broadcast(),
            router: (route == RouteMode::Default).then_some(server),
            dns: (route != RouteMode::Link).then_some(server),
            domain: (route != RouteMode::Link).then_some(self.state.domain.as_str()),
            captive_portal: api.as_deref(),
            metered: self.state.metered,
            lease_secs: LEASE_SECS,
        };
        let body = dhcp::reply(m, kind, yiaddr, &offer);
        // RFC 2131 §4.1: a NAK and a reply asked for by broadcast go to everyone; a client
        // with an address (renewing, or informing) gets it there; any other at its new
        // address and hardware address.
        let (dst_mac, dst_ip) = if kind == dhcp::NAK || m.wants_broadcast() {
            (wire::BROADCAST_MAC, Ipv4Addr::BROADCAST)
        } else if !m.ciaddr.is_unspecified() {
            (mac, m.ciaddr)
        } else {
            (mac, yiaddr)
        };
        let udp = wire::udp(dhcp::SERVER_PORT, dhcp::CLIENT_PORT, &body);
        vec![(
            dst_mac,
            wire::ETHERTYPE_IPV4,
            wire::ip_packet(Ip::V4(server), Ip::V4(dst_ip), wire::PROTO_UDP, &udp),
        )]
    }

    /// The address a client gets: the one it has, or the next free one. An address held by a
    /// client that has not bound it (offered, released, refused) is free again once the pool
    /// has no other. None when every address is bound or declined: two clients never share one.
    fn lease_for(&self, mac: [u8; 6]) -> Option<Ipv4Addr> {
        if let Some(l) = self.leases.get(&mac) {
            return Some(l.ip);
        }
        let pool = || {
            (FIRST_LEASE..=LAST_LEASE)
                .map(|n| self.state.subnet.at(n))
                .filter(|ip| !self.declined.contains(ip))
        };
        let held = |bound_only: bool| -> BTreeSet<Ipv4Addr> {
            self.leases
                .values()
                .filter(|l| !bound_only || l.state == "bound")
                .map(|l| l.ip)
                .collect()
        };
        let all = held(false);
        let bound = held(true);
        pool()
            .find(|ip| !all.contains(ip))
            .or_else(|| pool().find(|ip| !bound.contains(ip)))
    }

    fn in_pool(&self, ip: Ipv4Addr) -> bool {
        (FIRST_LEASE..=LAST_LEASE).any(|n| self.state.subnet.at(n) == ip)
    }

    /// Resolve a query: the agent's DNS rules first, then the fake hosts, by the name or by
    /// the name with this network's domain taken off. `None` for a timeout, which is no answer.
    ///
    /// A name that is none of those is absent (NXDOMAIN) under the network's own domain, or
    /// where the network is the host's whole DNS (`--route default`). Otherwise it is REFUSED:
    /// Windows asks every adapter's server for every name, and an authoritative "no such name"
    /// from this one is not the truth about the internet's names.
    /// Whether a name is under the network's own domain, and the names it may stand for: as
    /// asked, and without the domain.
    fn names_for<'a>(&self, name: &'a str) -> (bool, Vec<&'a str>) {
        let domain_suffix = format!(".{}", self.state.domain);
        let ours = name.eq_ignore_ascii_case(&self.state.domain)
            || name.to_ascii_lowercase().ends_with(&domain_suffix);
        (
            ours,
            [Some(name), name.strip_suffix(domain_suffix.as_str())]
                .into_iter()
                .flatten()
                .collect(),
        )
    }

    /// Whether a query goes out to this computer's DNS servers: under NAT, a name outside the
    /// network's domain that no rule, fake host or portal answers.
    fn relays(&self, q: &dns::Query) -> bool {
        let (ours, candidates) = self.names_for(&q.name);
        let answered = candidates
            .iter()
            .any(|n| self.state.dns.contains_key(*n) || self.state.hosts.contains_key(*n));
        let portal =
            self.state.portal.is_some() && portal::dns(&q.name, &self.state.domain, &[]).is_some();
        self.state.internet == Internet::Nat && !ours && !answered && !portal
    }

    /// A name's records from the agent's rules or its fake hosts, and which gave them; none
    /// for a name they do not give, or one a rule fails.
    fn records_of(&self, name: &str) -> Option<(Vec<DnsRecord>, &'static str)> {
        let (_, candidates) = self.names_for(name);
        if let Some(rule) = candidates.iter().find_map(|n| self.state.dns.get(*n)) {
            return match rule {
                DnsAnswer::Records(r) => Some((r.clone(), "rule")),
                DnsAnswer::Failure(_) => None,
            };
        }
        let host = candidates.iter().find_map(|n| self.state.hosts.get(*n))?;
        Some((
            host.iter().copied().map(DnsRecord::Address).collect(),
            "host",
        ))
    }

    fn dns(&mut self, q: &dns::Query) -> Option<Vec<u8>> {
        let (ours, candidates) = self.names_for(&q.name);
        let missing = if ours || self.state.route == RouteMode::Default {
            (dns::NXDOMAIN, "nxdomain")
        } else {
            (dns::REFUSED, "refused")
        };
        // The rule for the name as asked comes first, then the one without the domain, as in
        // `records_of`: `dns api servfail` does not beat `dns api.net1.test <address>`.
        let failure = match candidates.iter().find_map(|n| self.state.dns.get(*n)) {
            Some(DnsAnswer::Failure(f)) => Some(*f),
            Some(DnsAnswer::Records(_)) | None => None,
        };
        // A portal answers its own name and the OSes' connectivity checks, which a rule can
        // still override.
        let portal = self
            .state
            .portal
            .and_then(|_| portal::dns(&q.name, &self.state.domain, &self.gateways()));
        let rules_and_hosts = self.records_of(&q.name);
        let found = match (failure, rules_and_hosts, portal) {
            (Some(f), _, _) => Err(f),
            (None, Some((r, from)), _) if from == "rule" => Ok(Some((r, from))),
            (None, _, Some(a)) => Ok(Some((
                a.into_iter().map(DnsRecord::Address).collect(),
                "portal",
            ))),
            (None, found, None) => Ok(found),
        };
        let (rcode, records, from, answer) = match found {
            Err(f) => {
                let rcode = match f {
                    DnsFailure::NxDomain => Some(dns::NXDOMAIN),
                    DnsFailure::ServFail => Some(dns::SERVFAIL),
                    DnsFailure::Timeout => None,
                };
                (rcode, Vec::new(), "rule", json!(f.name()))
            }
            Ok(Some((records, from))) => (Some(dns::NOERROR), records, from, Value::Null),
            Ok(None) => (Some(missing.0), Vec::new(), "none", json!(missing.1)),
        };
        let mut sent: Vec<(Option<String>, DnsRecord)> = dns::select(&records, q.qtype)
            .into_iter()
            .map(|r| (None, r.clone()))
            .collect();
        // A CNAME to a name of this network's own comes with that name's records, as an
        // authoritative server gives what it holds (RFC 1034 §4.3.2); one hop, so two rules
        // that point at each other end.
        if let [(None, DnsRecord::Cname(target))] = sent.as_slice() {
            let target = target.clone();
            if q.qtype != dns::TYPE_CNAME {
                if let Some((more, _)) = self.records_of(&target) {
                    let chased: Vec<DnsRecord> = dns::select(&more, q.qtype)
                        .into_iter()
                        .filter(|r| !matches!(r, DnsRecord::Cname(_)))
                        .cloned()
                        .collect();
                    sent.extend(chased.into_iter().map(|r| (Some(target.clone()), r)));
                }
            }
        }
        let reply = rcode.map(|r| {
            dns::answer(
                q,
                r,
                &sent
                    .iter()
                    .map(|(owner, r)| (owner.as_deref(), r))
                    .collect::<Vec<_>>(),
            )
        });
        let answer = if answer.is_null() {
            json!(sent.iter().map(|(_, r)| r.text()).collect::<Vec<_>>())
        } else {
            answer
        };
        self.log_dns(DnsEntry {
            name: q.name.clone(),
            qtype: dns::type_name(q.qtype),
            answer,
            from,
            count: 1,
        });
        reply
    }

    /// Log a query; the same query with the same answer counts on its entry.
    fn log_dns(&mut self, entry: DnsEntry) {
        self.event("dns", entry.line(), entry.json());
        if let Some(i) = self.dns_log.iter().position(|e| {
            e.name == entry.name && e.qtype == entry.qtype && e.answer == entry.answer
        }) {
            let mut e = self.dns_log.remove(i).expect("index in range");
            e.count += 1;
            self.dns_log.push_back(e);
            return;
        }
        if self.dns_log.len() == LOG_LEN {
            self.dns_log.pop_front();
        }
        self.dns_log.push_back(entry);
    }
}

/// A DNS answer for a UDP datagram from `ours`: one larger than the host takes (512 bytes, or
/// what its EDNS0 record offers), or than fits the link unfragmented, is cut down, and the
/// host asks again over TCP (RFC 1035 §4.2.1).
fn datagram(query: &dns::Query, answer: Vec<u8>, ours: impl Into<Ip>) -> Vec<u8> {
    let header = match ours.into() {
        Ip::V4(_) => 28,
        Ip::V6(_) => 48,
    };
    let room = usize::from(query.udp_size).min(MTU as usize - header);
    if answer.len() > room {
        dns::truncated(query, &answer)
    } else {
        answer
    }
}

#[cfg(test)]
mod tests {
    use super::super::{dhcp::tests::discover, dns::tests::query, IpMode, Subnet};
    use super::*;

    const HOST: [u8; 6] = [0x02, 0x41, 0x48, 0xAA, 0xBB, 0xCC];

    fn spec(route: RouteMode) -> NetworkSpec {
        NetworkSpec {
            route,
            ip: IpMode::Dual,
            subnet: Subnet::parse("198.18.0.0/24").unwrap(),
            prefix6: "fd12:3456:789a::".parse().unwrap(),
            mac: None,
            seed: Some(7),
            domain: "net1.test".into(),
            portal: false,
            internet: Internet::Off,
            metered: false,
        }
    }

    fn lan(route: RouteMode) -> Lan {
        Lan::new(&spec(route), "AH00000000-net1")
    }

    fn ipv4_frame(
        dst_mac: [u8; 6],
        src: Ipv4Addr,
        dst: Ipv4Addr,
        proto: u8,
        payload: &[u8],
    ) -> Vec<u8> {
        wire::frame(
            dst_mac,
            HOST,
            wire::ETHERTYPE_IPV4,
            &wire::ip_packet(Ip::V4(src), Ip::V4(dst), proto, payload),
        )
    }

    fn host_ip() -> Ipv4Addr {
        Ipv4Addr::new(198, 18, 0, 100)
    }

    fn gateway_mac() -> [u8; 6] {
        Mac::of_gateway(&Subnet::parse("198.18.0.0/24").unwrap()).0
    }

    /// Send one frame and take every reply that is due at once.
    fn exchange(lan: &mut Lan, frame: &[u8]) -> Vec<Vec<u8>> {
        lan.from_host(0, frame);
        lan.poll(0)
    }

    fn udp_of(frame: &[u8]) -> (Ipv4Addr, Vec<u8>) {
        let f = wire::parse_frame(frame).unwrap();
        let p = wire::parse_ipv4(f.payload).unwrap();
        let Ip::V4(dst) = p.dst else { panic!() };
        (dst, wire::parse_udp(p.payload).unwrap().data.to_vec())
    }

    #[test]
    fn dhcp_offers_then_binds() {
        let mut lan = lan(RouteMode::Link);
        let d = ipv4_frame(
            wire::BROADCAST_MAC,
            Ipv4Addr::UNSPECIFIED,
            Ipv4Addr::BROADCAST,
            wire::PROTO_UDP,
            &wire::udp(68, 67, &discover(HOST)),
        );
        let replies = exchange(&mut lan, &d);
        assert_eq!(replies.len(), 1);
        let (dst, offer) = udp_of(&replies[0]);
        assert_eq!(
            dst,
            host_ip(),
            "unicast to the offered address: the broadcast flag was clear"
        );
        assert_eq!(&offer[16..20], &host_ip().octets());
        assert_eq!(lan.observed()["lease"]["state"], "offered");
        assert_eq!(lan.observed()["lease"]["host_name"], "box1");

        let mut request = discover(HOST);
        let end = request.len() - 1;
        request.truncate(end);
        request[242] = dhcp::REQUEST;
        request.extend_from_slice(&[50, 4, 198, 18, 0, 100, 54, 4, 198, 18, 0, 1, 255]);
        let r = ipv4_frame(
            wire::BROADCAST_MAC,
            Ipv4Addr::UNSPECIFIED,
            Ipv4Addr::BROADCAST,
            wire::PROTO_UDP,
            &wire::udp(68, 67, &request),
        );
        let replies = exchange(&mut lan, &r);
        let (_, ack) = udp_of(&replies[0]);
        assert_eq!(&ack[240..243], &[53, 1, dhcp::ACK]);
        assert_eq!(lan.observed()["lease"]["state"], "bound");
    }

    #[test]
    fn a_metered_network_says_so_in_dhcp() {
        let metered = NetworkSpec {
            metered: true,
            ..spec(RouteMode::Link)
        };
        let mut far = Lan::new(&metered, "AH00000000-net1");
        let d = ipv4_frame(
            wire::BROADCAST_MAC,
            Ipv4Addr::UNSPECIFIED,
            Ipv4Addr::BROADCAST,
            wire::PROTO_UDP,
            &wire::udp(68, 67, &discover(HOST)),
        );
        let (_, offer) = udp_of(&exchange(&mut far, &d)[0]);
        let option: &[u8] = &[
            43, 15, b'A', b'N', b'D', b'R', b'O', b'I', b'D', b'_', b'M', b'E', b'T', b'E', b'R',
            b'E', b'D',
        ];
        assert!(offer.windows(option.len()).any(|w| w == option));
        let (_, plain) = udp_of(&exchange(&mut lan(RouteMode::Link), &d)[0]);
        assert!(!plain.windows(15).any(|w| w == b"ANDROID_METERED"));
    }

    #[test]
    fn a_full_pool_offers_nothing_twice() {
        let mut lan = lan(RouteMode::Link);
        let discover_from = |n: u8| {
            let d = discover([2, 0, 0, 0, 1, n]);
            ipv4_frame(
                wire::BROADCAST_MAC,
                Ipv4Addr::UNSPECIFIED,
                Ipv4Addr::BROADCAST,
                wire::PROTO_UDP,
                &wire::udp(68, 67, &d),
            )
        };
        let pool = (LAST_LEASE - FIRST_LEASE + 1) as u8;
        let mut offered = BTreeSet::new();
        for n in 0..pool {
            let (_, offer) = udp_of(&exchange(&mut lan, &discover_from(n))[0]);
            offered.insert(offer[16..20].to_vec());
            // Bound, as a client that took it would be.
            let mac = [2, 0, 0, 0, 1, n];
            lan.leases.get_mut(&mac).unwrap().state = "bound";
        }
        assert_eq!(offered.len(), pool as usize, "each client its own address");
        assert!(
            exchange(&mut lan, &discover_from(pool)).is_empty(),
            "no address left: no offer"
        );
        assert_eq!(lan.leases.len(), pool as usize);
    }

    #[test]
    fn arp_answers_for_ours_only() {
        let mut lan = lan(RouteMode::Link);
        let arp = |target: [u8; 4]| {
            let mut p = vec![0, 1, 8, 0, 6, 4, 0, 1];
            p.extend_from_slice(&HOST);
            p.extend_from_slice(&host_ip().octets());
            p.extend_from_slice(&[0; 6]);
            p.extend_from_slice(&target);
            wire::frame(wire::BROADCAST_MAC, HOST, wire::ETHERTYPE_ARP, &p)
        };
        let replies = exchange(&mut lan, &arp([198, 18, 0, 1]));
        assert_eq!(replies.len(), 1);
        assert_eq!(&replies[0][22..28], &gateway_mac(), "the gateway's address");
        assert!(
            exchange(&mut lan, &arp([198, 18, 0, 50])).is_empty(),
            "nobody has .50"
        );
    }

    #[test]
    fn dns_answers_hosts_and_rules() {
        let mut lan = lan(RouteMode::Domain);
        let words = |t: &str| t.split_whitespace().map(String::from).collect::<Vec<_>>();
        let state = NetworkState::new(&spec(RouteMode::Domain))
            .with(&words("host api"))
            .unwrap()
            .with(&words("dns down.example.com servfail"))
            .unwrap();
        lan.set(&state);
        let ask = |lan: &mut Lan, name: &str| {
            let q = ipv4_frame(
                gateway_mac(),
                host_ip(),
                Ipv4Addr::new(198, 18, 0, 1),
                wire::PROTO_UDP,
                &wire::udp(5353, 53, &query(name, dns::TYPE_A)),
            );
            exchange(lan, &q).first().map(|f| udp_of(f).1)
        };
        // The host's resolver appends the search domain: api.net1.test is the host api.
        let a = ask(&mut lan, "api.net1.test").unwrap();
        assert_eq!(&a[a.len() - 4..], &[198, 18, 0, 10]);
        assert_eq!(
            ask(&mut lan, "down.example.com").unwrap()[3] & 0x0F,
            dns::SERVFAIL
        );
        // Outside the network's domain, a name nobody gave is not this server's to deny.
        assert_eq!(
            ask(&mut lan, "nowhere.example.com").unwrap()[3] & 0x0F,
            dns::REFUSED
        );
        assert_eq!(
            ask(&mut lan, "nowhere.net1.test").unwrap()[3] & 0x0F,
            dns::NXDOMAIN
        );
        let observed = lan.observed();
        assert_eq!(observed["dns"]["last"], "A nowhere.net1.test -> nxdomain");
        assert_eq!(observed["dns"]["recent"][0]["answer"][0], "198.18.0.10");

        // Each answer is an event for `expect`, a repeat too, until consumed.
        ask(&mut lan, "api.net1.test").unwrap();
        let events = lan.events(0);
        let lines: Vec<&str> = events.iter().map(|e| e.line.as_str()).collect();
        assert_eq!(lines[0], "dns A api.net1.test -> 198.18.0.10");
        assert_eq!(
            (lines.len(), lines[4], events[4].seq),
            (5, "dns A api.net1.test -> 198.18.0.10", 4)
        );
        assert_eq!(
            (
                events[2].json["kind"].as_str(),
                events[2].json["answer"].as_str(),
                events[2].json.get("count")
            ),
            (Some("dns"), Some("refused"), None)
        );
        lan.consume_events(2);
        assert_eq!(
            lan.events(0).iter().map(|e| e.seq).collect::<Vec<_>>(),
            [3, 4]
        );
        assert_eq!(
            lan.events(4).iter().map(|e| e.seq).collect::<Vec<_>>(),
            [4],
            "only from the one asked for"
        );
        assert!(lan.events(5).is_empty());
        assert_eq!(lan.observed()["events"], json!({ "unread": 2, "total": 5 }));
    }

    #[test]
    fn dns_rules_answer_every_kind_of_record() {
        let mut lan = lan(RouteMode::Domain);
        let words = |t: &str| t.split_whitespace().map(String::from).collect::<Vec<_>>();
        let mut state = NetworkState::new(&spec(RouteMode::Domain));
        for rule in [
            "host api",
            "dns www.example.com cname api.net1.test",
            "dns mail.example.com mx 10 mx1.example.com",
            "dns mail.example.com txt v=spf1",
        ] {
            state = state.with(&words(rule)).unwrap();
        }
        lan.set(&state);
        let ask = |lan: &mut Lan, name: &str, qtype: u16| {
            let q = ipv4_frame(
                gateway_mac(),
                host_ip(),
                Ipv4Addr::new(198, 18, 0, 1),
                wire::PROTO_UDP,
                &wire::udp(5353, 53, &query(name, qtype)),
            );
            udp_of(&exchange(lan, &q)[0]).1
        };
        // The CNAME, then api's own A record under api's name.
        let a = ask(&mut lan, "www.example.com", dns::TYPE_A);
        assert_eq!(u16::from_be_bytes([a[6], a[7]]), 2);
        assert_eq!(&a[a.len() - 4..], &[198, 18, 0, 10]);
        assert!(a.windows(4).any(|w| w == b"\x03api"), "the target is named");
        let mx = ask(&mut lan, "mail.example.com", 15);
        assert_eq!(u16::from_be_bytes([mx[6], mx[7]]), 1, "only the MX record");
        assert!(mx.ends_with(&[
            0, 10, 3, b'm', b'x', b'1', 7, b'e', b'x', b'a', b'm', b'p', b'l', b'e', 3, b'c', b'o',
            b'm', 0
        ]));
        let txt = ask(&mut lan, "mail.example.com", 16);
        assert!(
            txt.ends_with(&[0, 7, 6, b'v', b'=', b's', b'p', b'f', b'1']),
            "rdlength, then one character-string"
        );
        // A name with records but none of the type asked has no data, which is not NXDOMAIN.
        let aaaa = ask(&mut lan, "mail.example.com", dns::TYPE_AAAA);
        assert_eq!(
            (aaaa[3] & 0x0F, u16::from_be_bytes([aaaa[6], aaaa[7]])),
            (dns::NOERROR, 0)
        );
        let lines: Vec<String> = lan.events(0).into_iter().map(|e| e.line).collect();
        assert_eq!(
            lines[0],
            "dns A www.example.com -> cname api.net1.test 198.18.0.10"
        );
        assert_eq!(lines[1], "dns MX mail.example.com -> mx 10 mx1.example.com");
        assert_eq!(lines[3], "dns AAAA mail.example.com -> no records");
    }

    #[test]
    fn flows_follow_the_rules() {
        let mut lan = lan(RouteMode::Default);
        let words = |t: &str| t.split_whitespace().map(String::from).collect::<Vec<_>>();
        lan.set(
            &NetworkState::new(&spec(RouteMode::Default))
                .with(&words("host api"))
                .unwrap()
                .with(&words("flow api:443 drop"))
                .unwrap(),
        );
        let syn = |dst: Ipv4Addr, port: u16| {
            let mut t = vec![0x9C, 0x40];
            t.extend_from_slice(&port.to_be_bytes());
            t.extend_from_slice(&[
                0,
                0,
                0,
                1,
                0,
                0,
                0,
                0,
                0x50,
                wire::TCP_SYN,
                0xFF,
                0xFF,
                0,
                0,
                0,
                0,
            ]);
            ipv4_frame(gateway_mac(), host_ip(), dst, wire::PROTO_TCP, &t)
        };
        let api = Ipv4Addr::new(198, 18, 0, 10);
        assert!(exchange(&mut lan, &syn(api, 443)).is_empty(), "dropped");
        let rst = exchange(&mut lan, &syn(api, 80));
        let p = wire::parse_ipv4(&rst[0][14..]).unwrap();
        assert_eq!(
            (p.proto, p.payload[13]),
            (wire::PROTO_TCP, wire::TCP_RST | wire::TCP_ACK),
            "nothing listens on 80"
        );
        let far = exchange(&mut lan, &syn(Ipv4Addr::new(203, 0, 113, 5), 443));
        let p = wire::parse_ipv4(&far[0][14..]).unwrap();
        assert_eq!(
            (p.proto, p.payload[0], p.payload[1]),
            (wire::PROTO_ICMP, 3, 0),
            "no route off the network"
        );
        let flows = &lan.observed()["flows"]["recent"];
        assert_eq!(flows[0]["outcome"], "dropped");
        assert_eq!(flows[0]["names"][0], "api");
        assert_eq!(flows[2]["outcome"], "unreachable");
    }

    /// The host's end of one TCP connection, written by hand: it sends segments and reads
    /// back the far side's.
    struct Client {
        src_port: u16,
        dst: Ipv4Addr,
        port: u16,
        seq: u32,
        ack: u32,
        received: Vec<u8>,
        flags_seen: u8,
    }

    impl Client {
        /// Each client takes a port of its own, as a host's connections do.
        fn new(dst: Ipv4Addr, port: u16) -> Client {
            static NEXT: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(49152);
            let src_port = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Client {
                src_port,
                dst,
                port,
                seq: 1000,
                ack: 0,
                received: Vec::new(),
                flags_seen: 0,
            }
        }

        fn send(&mut self, lan: &mut Lan, now: u64, flags: u8, data: &[u8]) {
            let mut t = self.src_port.to_be_bytes().to_vec();
            t.extend_from_slice(&self.port.to_be_bytes());
            t.extend_from_slice(&self.seq.to_be_bytes());
            t.extend_from_slice(&self.ack.to_be_bytes());
            t.extend_from_slice(&[0x50, flags, 0xFF, 0xFF, 0, 0, 0, 0]);
            t.extend_from_slice(data);
            self.seq = self.seq.wrapping_add(
                data.len() as u32 + (flags & (wire::TCP_SYN | wire::TCP_FIN) != 0) as u32,
            );
            lan.from_host(
                now,
                &ipv4_frame(gateway_mac(), host_ip(), self.dst, wire::PROTO_TCP, &t),
            );
            self.read(lan, now);
        }

        /// Take the far side's segments due by `now`: their data in order, and their flags.
        fn read(&mut self, lan: &mut Lan, now: u64) {
            for frame in lan.poll(now) {
                let p = wire::parse_ipv4(&frame[14..]).unwrap();
                assert_eq!(p.proto, wire::PROTO_TCP);
                let t = wire::parse_tcp(p.payload).unwrap();
                self.flags_seen |= t.flags;
                let offset = (p.payload[12] >> 4) as usize * 4;
                if t.flags & wire::TCP_SYN != 0 {
                    self.ack = t.seq.wrapping_add(1);
                } else if t.seq == self.ack {
                    self.received.extend_from_slice(&p.payload[offset..]);
                    self.ack = self
                        .ack
                        .wrapping_add(t.len as u32 + (t.flags & wire::TCP_FIN != 0) as u32);
                }
            }
        }

        fn open(lan: &mut Lan, dst: Ipv4Addr, port: u16) -> Client {
            let mut c = Client::new(dst, port);
            c.send(lan, 0, wire::TCP_SYN, &[]);
            assert_ne!(c.flags_seen & wire::TCP_SYN, 0, "a SYN-ACK");
            c.send(lan, 0, wire::TCP_ACK, &[]);
            c
        }
    }

    fn with(state: NetworkState, rules: &[&str]) -> NetworkState {
        rules.iter().fold(state, |s, r| {
            s.with(&r.split_whitespace().map(String::from).collect::<Vec<_>>())
                .unwrap()
        })
    }

    #[test]
    fn a_host_that_vanishes_frees_its_connection() {
        let mut lan = lan(RouteMode::Domain);
        lan.set(&with(
            NetworkState::new(&spec(RouteMode::Domain)),
            &["host api", "http http://api/ --body hi"],
        ));
        let api = Ipv4Addr::new(198, 18, 0, 10);
        // A SYN and nothing after it: the far side's SYN-ACK goes unanswered.
        Client::new(api, 80).send(&mut lan, 0, wire::TCP_SYN, &[]);
        Client::open(&mut lan, api, 80);
        assert_eq!(lan.observed()["connections"], 2);
        for second in 1..=200 {
            lan.poll(second * 1_000_000);
        }
        assert_eq!(lan.observed()["connections"], 0, "both given up on");
    }

    #[test]
    fn dns_answers_over_tcp_and_truncates_what_does_not_fit() {
        let nat = NetworkSpec {
            internet: Internet::Nat,
            ..spec(RouteMode::Default)
        };
        let mut lan = Lan::new(&nat, "AH00000000-net1");
        lan.set(&with(NetworkState::new(&nat), &["host api"]));
        lan.set_uplink(Box::new(Echo::default()));
        let gateway = Ipv4Addr::new(198, 18, 0, 1);
        // Over UDP, the relayed answer that would need fragmenting comes back cut down, TC set.
        let ask = ipv4_frame(
            gateway_mac(),
            host_ip(),
            gateway,
            wire::PROTO_UDP,
            &wire::udp(5353, 53, &query("big.example", dns::TYPE_A)),
        );
        lan.from_host(0, &ask);
        let mut replies = lan.poll(0);
        replies.extend(lan.poll(1));
        let (_, cut) = udp_of(&replies[0]);
        assert_ne!(cut[2] & 0x02, 0, "TC");
        assert_eq!(&cut[6..8], &[0, 0], "no records");
        // So the host asks over TCP: a fake host's name answered here, and the big one relayed.
        let mut c = Client::open(&mut lan, gateway, 53);
        for name in ["api.net1.test", "big.example"] {
            let q = query(name, dns::TYPE_A);
            let mut framed = (q.len() as u16).to_be_bytes().to_vec();
            framed.extend_from_slice(&q);
            c.send(&mut lan, 0, wire::TCP_ACK | 0x08, &framed);
            for t in 1..5 {
                c.read(&mut lan, t);
            }
        }
        let first = u16::from_be_bytes([c.received[0], c.received[1]]) as usize;
        assert_eq!(
            dns::read_answer(&c.received[2..2 + first]).unwrap().1,
            vec![IpAddr::V4(Ipv4Addr::new(198, 18, 0, 10))]
        );
        let rest = &c.received[2 + first..];
        let second = u16::from_be_bytes([rest[0], rest[1]]) as usize;
        assert_eq!(dns::read_answer(&rest[2..2 + second]).unwrap().1.len(), 120);
    }

    #[test]
    fn the_full_names_rule_comes_first_and_a_datagram_keeps_to_what_the_host_takes() {
        let mut lan = lan(RouteMode::Domain);
        let long = "x".repeat(200);
        let txt = format!("dns notes.net1.test txt {long} {long} {long}");
        lan.set(&with(
            NetworkState::new(&spec(RouteMode::Domain)),
            &["dns api servfail", "dns api.net1.test 198.18.0.50", &txt],
        ));
        let gateway = Ipv4Addr::new(198, 18, 0, 1);
        let ask = |lan: &mut Lan, q: Vec<u8>| {
            lan.from_host(
                0,
                &ipv4_frame(
                    gateway_mac(),
                    host_ip(),
                    gateway,
                    wire::PROTO_UDP,
                    &wire::udp(5353, 53, &q),
                ),
            );
            udp_of(&lan.poll(0)[0]).1.to_vec()
        };
        let a = ask(&mut lan, query("api.net1.test", dns::TYPE_A));
        assert_eq!(
            dns::read_answer(&a),
            Some((
                dns::NOERROR,
                vec![IpAddr::V4(Ipv4Addr::new(198, 18, 0, 50))]
            )),
            "not the short name's servfail"
        );
        // TXT, 16 (RFC 1035 §3.2.2).
        let plain = ask(&mut lan, query("notes.net1.test", 16));
        assert!(
            plain.len() <= 512 && plain[2] & 0x02 != 0,
            "cut down to 512 bytes, TC set: {} bytes",
            plain.len()
        );
        let edns = ask(
            &mut lan,
            dns::tests::query_edns("notes.net1.test", 16, 1232),
        );
        assert!(
            edns.len() > 600 && edns[2] & 0x02 == 0,
            "whole, as the host offers 1232 bytes: {} bytes",
            edns.len()
        );
    }

    #[test]
    fn fake_hosts_answer_http() {
        let mut lan = lan(RouteMode::Domain);
        let state = with(
            NetworkState::new(&spec(RouteMode::Domain)),
            &[
                "host api",
                "http http://api/hello --body hi --header X-Test:1",
                "http http://api/slow --status 503 --delay 300",
            ],
        );
        lan.set(&state);
        let api = Ipv4Addr::new(198, 18, 0, 10);
        let mut c = Client::open(&mut lan, api, 80);
        c.send(
            &mut lan,
            0,
            wire::TCP_ACK | 0x08,
            b"GET /hello?x=1 HTTP/1.1\r\nHost: api.net1.test\r\n\r\n",
        );
        let text = String::from_utf8_lossy(&c.received).into_owned();
        assert!(text.starts_with("HTTP/1.1 200 OK\r\n"), "{text}");
        assert!(
            text.contains("X-Test: 1\r\n") && text.ends_with("\r\n\r\nhi"),
            "{text}"
        );
        // A delayed answer waits for its delay; a path with no route is 404.
        c.received.clear();
        c.send(&mut lan, 1_000, wire::TCP_ACK | 0x08, b"GET /slow HTTP/1.1\r\nHost: api\r\n\r\nGET /nope HTTP/1.1\r\nHost: api\r\nConnection: close\r\n\r\n");
        assert!(c.received.is_empty(), "held for 300 ms");
        c.read(&mut lan, 301_000);
        let text = String::from_utf8_lossy(&c.received).into_owned();
        assert!(
            text.starts_with("HTTP/1.1 503 Service Unavailable\r\n"),
            "{text}"
        );
        assert!(
            text.contains("HTTP/1.1 404 Not Found\r\n"),
            "in order, after the 503: {text}"
        );
        assert_ne!(c.flags_seen & wire::TCP_FIN, 0, "closed as asked");
        let http = &lan.observed()["http"];
        assert_eq!(http["recent"][0]["url"], "http://api/hello?x=1");
        assert_eq!(http["recent"][0]["route"], "http://api/hello");
        assert_eq!(http["last"], "GET http://api/nope -> 404");
        assert_eq!(lan.observed()["flows"]["recent"][0]["outcome"], "connected");
        // A port no route listens on is still refused.
        let mut other = Client::new(api, 81);
        other.send(&mut lan, 400_000, wire::TCP_SYN, &[]);
        assert_ne!(other.flags_seen & wire::TCP_RST, 0);
    }

    /// An uplink whose far end is scripted: 203.0.113.9 accepts and answers what it is sent
    /// with "echo:" and the bytes, any other address refuses; datagrams come back as sent; DNS
    /// answers 192.0.2.1 for every name.
    #[derive(Default)]
    struct Echo {
        no_ipv6: bool,
        status: BTreeMap<u64, UplinkStatus>,
        inbox: BTreeMap<u64, VecDeque<Vec<u8>>>,
        shut: BTreeSet<u64>,
        answers: BTreeMap<u64, Vec<u8>>,
    }

    impl Uplink for Echo {
        fn ipv6(&self) -> bool {
            !self.no_ipv6
        }
        fn connect(&mut self, id: u64, to: SocketAddr) {
            let status = if to.ip() == IpAddr::V4(Ipv4Addr::new(203, 0, 113, 9)) {
                UplinkStatus::Connected
            } else {
                UplinkStatus::Refused
            };
            self.status.insert(id, status);
        }
        fn status(&mut self, id: u64) -> UplinkStatus {
            self.status[&id]
        }
        fn write(&mut self, id: u64, data: &[u8]) -> usize {
            let mut echo = b"echo:".to_vec();
            echo.extend_from_slice(data);
            self.inbox.entry(id).or_default().push_back(echo);
            data.len()
        }
        fn read(&mut self, id: u64, max: usize) -> UplinkRead {
            let Some(next) = self.inbox.get_mut(&id).and_then(VecDeque::pop_front) else {
                return if self.shut.contains(&id) {
                    UplinkRead::End
                } else {
                    UplinkRead::Nothing
                };
            };
            assert!(next.len() <= max);
            UplinkRead::Data(next)
        }
        fn shutdown(&mut self, id: u64) {
            self.shut.insert(id);
        }
        fn send_to(&mut self, id: u64, _to: SocketAddr, data: &[u8]) {
            self.inbox.entry(id).or_default().push_back(data.to_vec());
        }
        fn recv(&mut self, id: u64) -> Option<Vec<u8>> {
            self.inbox.get_mut(&id)?.pop_front()
        }
        fn resolve(&mut self, id: u64, query: &[u8], _tcp: bool) {
            let q = dns::parse(query).unwrap();
            // big.example's answer is too large for a datagram on the link.
            let addresses: Vec<IpAddr> = if q.name == "big.example" {
                (0..120)
                    .map(|i| IpAddr::V4(Ipv4Addr::new(192, 0, 2, i)))
                    .collect()
            } else {
                vec!["192.0.2.1".parse().unwrap()]
            };
            let records: Vec<DnsRecord> = addresses
                .into_iter()
                .map(DnsRecord::Address)
                .filter(|r| r.qtype() == q.qtype)
                .collect();
            self.answers.insert(
                id,
                dns::answer(
                    &q,
                    dns::NOERROR,
                    &records.iter().map(|r| (None, r)).collect::<Vec<_>>(),
                ),
            );
        }
        fn answer(&mut self, id: u64) -> Option<Option<Vec<u8>>> {
            self.answers.remove(&id).map(Some)
        }
        fn close(&mut self, id: u64) {
            self.inbox.remove(&id);
        }
        fn observed(&self) -> Value {
            json!({ "pinned_to": "test" })
        }
    }

    #[test]
    fn nat_takes_flows_out_through_the_uplink() {
        let nat = NetworkSpec {
            internet: Internet::Nat,
            ..spec(RouteMode::Default)
        };
        let mut lan = Lan::new(&nat, "AH00000000-net1");
        lan.set(&NetworkState::new(&nat));
        lan.set_uplink(Box::new(Echo::default()));
        let far = Ipv4Addr::new(203, 0, 113, 9);
        // TCP: the SYN waits for the uplink to connect, then the bytes go both ways, and the
        // host's FIN brings the far end's.
        let mut c = Client::open(&mut lan, far, 443);
        c.send(&mut lan, 0, wire::TCP_ACK | 0x08, b"hello");
        assert_eq!(c.received, b"echo:hello");
        c.send(&mut lan, 1_000, wire::TCP_ACK | wire::TCP_FIN, &[]);
        c.read(&mut lan, 2_000);
        assert_ne!(c.flags_seen & wire::TCP_FIN, 0, "the far end closed too");
        // A refused connection gets the far end's reset.
        let mut refused = Client::new(Ipv4Addr::new(203, 0, 113, 10), 443);
        refused.send(&mut lan, 3_000, wire::TCP_SYN, &[]);
        assert_ne!(refused.flags_seen & wire::TCP_RST, 0);
        let flows = &lan.observed()["flows"]["recent"];
        assert_eq!(flows[0]["outcome"], "connected");
        assert_eq!(flows[1]["outcome"], "refused");
        // UDP goes out on its flow's socket, and what comes back reaches the host.
        let datagram = ipv4_frame(
            gateway_mac(),
            host_ip(),
            far,
            wire::PROTO_UDP,
            &wire::udp(5000, 7, b"ping"),
        );
        let back = exchange(&mut lan, &datagram);
        assert_eq!(udp_of(&back[0]), (host_ip(), b"ping".to_vec()));
        assert_eq!(lan.observed()["flows"]["last"], "udp 203.0.113.9:7 relayed");
        // A name outside the network goes to this computer's DNS servers; its own do not.
        let ask = |lan: &mut Lan, name: &str| {
            let q = ipv4_frame(
                gateway_mac(),
                host_ip(),
                Ipv4Addr::new(198, 18, 0, 1),
                wire::PROTO_UDP,
                &wire::udp(5353, 53, &query(name, dns::TYPE_A)),
            );
            udp_of(&exchange(lan, &q)[0]).1
        };
        let a = ask(&mut lan, "example.com");
        assert_eq!(&a[a.len() - 4..], &[192, 0, 2, 1]);
        ask(&mut lan, "example.com");
        assert_eq!(ask(&mut lan, "nowhere.net1.test")[3] & 0x0F, dns::NXDOMAIN);
        let dns_log = &lan.observed()["dns"]["recent"];
        assert_eq!(
            dns_log[0],
            json!({ "name": "example.com", "type": "A", "answer": ["192.0.2.1"], "from": "internet", "count": 2 })
        );
        // A ping to anywhere is answered by the far side.
        let ping = ipv4_frame(
            gateway_mac(),
            host_ip(),
            Ipv4Addr::new(8, 8, 8, 8),
            wire::PROTO_ICMP,
            &wire::icmpv4(8, 0, &[0, 1, 0, 1]),
        );
        let pong = exchange(&mut lan, &ping);
        assert_eq!(
            wire::parse_ipv4(&pong[0][14..]).unwrap().payload[0],
            0,
            "echo reply"
        );
        assert_eq!(lan.observed()["uplink"]["pinned_to"], "test");
        // The rules still decide: a dropped connection never reaches the uplink.
        lan.set(&with(NetworkState::new(&nat), &["flow any:443 drop"]));
        let mut dropped = Client::new(far, 443);
        dropped.send(&mut lan, 4_000, wire::TCP_SYN, &[]);
        assert_eq!(dropped.flags_seen, 0, "no answer");
        assert_eq!(lan.observed()["flows"]["recent"][4]["rule"], "drop");
        // This computer's own loopback and link-local addresses are not out there.
        for inside in [Ipv4Addr::LOCALHOST, Ipv4Addr::new(169, 254, 1, 1)] {
            let syn = [
                0xC0,
                0x00,
                0,
                22,
                0,
                0,
                0,
                1,
                0,
                0,
                0,
                0,
                0x50,
                wire::TCP_SYN,
                0xFF,
                0xFF,
                0,
                0,
                0,
                0,
            ];
            let replies = exchange(
                &mut lan,
                &ipv4_frame(gateway_mac(), host_ip(), inside, wire::PROTO_TCP, &syn),
            );
            assert_eq!(
                wire::parse_ipv4(&replies[0][14..]).unwrap().proto,
                wire::PROTO_ICMP,
                "{inside}: no route"
            );
            assert_eq!(
                lan.observed()["flows"]["recent"]
                    .as_array()
                    .unwrap()
                    .last()
                    .unwrap()["outcome"],
                "unreachable"
            );
        }
    }

    #[test]
    fn a_closed_portal_redirects_until_accepted() {
        let with_portal = NetworkSpec {
            portal: true,
            ..spec(RouteMode::Default)
        };
        let mut lan = Lan::new(&with_portal, "AH00000000-net1");
        let state = NetworkState::new(&with_portal);
        lan.set(&state);
        // The checks' names resolve to the gateway, where the portal is.
        let q = ipv4_frame(
            gateway_mac(),
            host_ip(),
            Ipv4Addr::new(198, 18, 0, 1),
            wire::PROTO_UDP,
            &wire::udp(5353, 53, &query("www.msftconnecttest.com", dns::TYPE_A)),
        );
        let a = udp_of(&exchange(&mut lan, &q)[0]).1;
        assert_eq!(&a[a.len() - 4..], &[198, 18, 0, 1]);
        assert_eq!(
            lan.observed()["dns"]["last"],
            "A www.msftconnecttest.com -> 198.18.0.1"
        );
        let gateway = Ipv4Addr::new(198, 18, 0, 1);
        let get = |lan: &mut Lan, dst: Ipv4Addr, request: &[u8]| {
            let mut c = Client::open(lan, dst, 80);
            c.send(lan, 0, wire::TCP_ACK | 0x08, request);
            String::from_utf8_lossy(&c.received).into_owned()
        };
        let check = b"GET /connecttest.txt HTTP/1.1\r\nHost: www.msftconnecttest.com\r\n\r\n";
        let text = get(&mut lan, gateway, check);
        assert!(
            text.starts_with("HTTP/1.1 302 Found\r\n")
                && text.contains("Location: http://portal.net1.test/\r\n"),
            "{text}"
        );
        // Plain HTTP anywhere is redirected; any other flow is refused.
        let far = Ipv4Addr::new(203, 0, 113, 9);
        assert!(get(
            &mut lan,
            far,
            b"GET / HTTP/1.1\r\nHost: example.com\r\n\r\n"
        )
        .starts_with("HTTP/1.1 302"));
        let mut tls = Client::new(far, 443);
        tls.send(&mut lan, 0, wire::TCP_SYN, &[]);
        assert_ne!(tls.flags_seen & wire::TCP_RST, 0, "refused");
        // The page's Accept opens it, and the check gets what Windows expects.
        assert!(get(
            &mut lan,
            gateway,
            b"GET / HTTP/1.1\r\nHost: portal.net1.test\r\n\r\n"
        )
        .contains("action=\"/accept\""));
        assert!(get(
            &mut lan,
            gateway,
            b"POST /accept HTTP/1.1\r\nHost: portal.net1.test\r\nContent-Length: 0\r\n\r\n"
        )
        .starts_with("HTTP/1.1 303"));
        assert_eq!(
            lan.observed()["portal"],
            json!({ "state": "open", "accepted_by_host": true, "url": "http://portal.net1.test/" })
        );
        assert!(get(&mut lan, gateway, check).ends_with("\r\n\r\nMicrosoft Connect Test"));
        let api = get(
            &mut lan,
            gateway,
            b"GET /api HTTP/1.1\r\nHost: portal.net1.test\r\n\r\n",
        );
        assert!(
            api.contains("application/captive+json") && api.contains("\"captive\": false"),
            "{api}"
        );
        // Closing it again forgets the host's acceptance.
        let closed = state.with(&["portal".into(), "closed".into()]).unwrap();
        lan.set(&closed);
        assert!(get(&mut lan, gateway, check).starts_with("HTTP/1.1 302"));
        assert!(
            NetworkState::new(&spec(RouteMode::Link))
                .with(&["portal".into(), "open".into()])
                .is_err(),
            "no portal"
        );
    }

    #[test]
    fn reset_after_breaks_a_connection_partway() {
        let mut lan = lan(RouteMode::Domain);
        let body = "x".repeat(5000);
        let state = with(
            NetworkState::new(&spec(RouteMode::Domain)),
            &[
                "host api",
                &format!("http http://api/big --body {body}"),
                "flow api:80 reset-after=2000",
            ],
        );
        lan.set(&state);
        let mut c = Client::open(&mut lan, Ipv4Addr::new(198, 18, 0, 10), 80);
        c.send(
            &mut lan,
            0,
            wire::TCP_ACK | 0x08,
            b"GET /big HTTP/1.1\r\nHost: api\r\n\r\n",
        );
        // Acknowledge what came until the far side resets.
        for t in 1..20u64 {
            if c.flags_seen & wire::TCP_RST != 0 {
                break;
            }
            c.send(&mut lan, t * 1000, wire::TCP_ACK, &[]);
        }
        assert_eq!(c.flags_seen & wire::TCP_RST, 0, "not before the grace");
        c.read(&mut lan, 20_000 + RESET_GRACE);
        assert_ne!(c.flags_seen & wire::TCP_RST, 0, "reset");
        assert_eq!(c.received.len(), 2000, "exactly the rule's bytes first");
        assert_eq!(
            lan.observed()["flows"]["last"],
            "tcp 198.18.0.10:80 (api) reset"
        );
    }

    #[test]
    fn ping_answers_the_gateway() {
        let mut lan = lan(RouteMode::Link);
        let echo = wire::icmpv4(8, 0, &[0, 1, 0, 1, b'h', b'i']);
        let replies = exchange(
            &mut lan,
            &ipv4_frame(
                gateway_mac(),
                host_ip(),
                Ipv4Addr::new(198, 18, 0, 1),
                wire::PROTO_ICMP,
                &echo,
            ),
        );
        let p = wire::parse_ipv4(&replies[0][14..]).unwrap();
        assert_eq!(&p.payload[..2], &[0, 0]);
        assert_eq!(wire::checksum(0, p.payload), 0);
        assert_eq!(&p.payload[4..], &[0, 1, 0, 1, b'h', b'i']);
    }

    // A link-only advertisement gives the prefix but no default router and no DNS.
    #[test]
    fn router_advertisement_follows_the_route() {
        let rs = |lan: &mut Lan| {
            let src: Ipv6Addr = "fe80::41:48ff:feaa:bbcc".parse().unwrap();
            let p = wire::ip_packet(
                Ip::V6(src),
                Ip::V6("ff02::2".parse().unwrap()),
                wire::PROTO_ICMPV6,
                &wire::icmpv6(133, 0, &[0; 4]),
            );
            let replies = exchange(
                lan,
                &wire::frame([0x33, 0x33, 0, 0, 0, 2], HOST, wire::ETHERTYPE_IPV6, &p),
            );
            wire::parse_ipv6(&replies[0][14..])
                .unwrap()
                .payload
                .to_vec()
        };
        let link = rs(&mut lan(RouteMode::Link));
        assert_eq!(link[0], 134);
        assert_eq!(
            &link[6..8],
            &[0, 0],
            "router lifetime 0: not a default router"
        );
        assert!(!link.windows(2).any(|w| w == [25, 3]), "no RDNSS");
        let default = rs(&mut lan(RouteMode::Default));
        assert_eq!(
            u16::from_be_bytes([default[6], default[7]]),
            ROUTER_LIFETIME
        );
        assert!(default.len() > link.len(), "RDNSS and DNSSL");
        let nat = NetworkSpec {
            internet: Internet::Nat,
            ..spec(RouteMode::Default)
        };
        let mut v4_only = Lan::new(&nat, "AH00000000-net1");
        v4_only.set_uplink(Box::new(Echo {
            no_ipv6: true,
            ..Echo::default()
        }));
        let v4_only = rs(&mut v4_only);
        assert_eq!(
            &v4_only[6..8],
            &[0, 0],
            "no IPv6 way out: not a default router for IPv6"
        );
        assert!(
            v4_only.windows(2).any(|w| w == [25, 3]),
            "still the DNS server"
        );
    }

    #[test]
    fn conditions_delay_lose_and_cut() {
        let mut lan = lan(RouteMode::Link);
        let words = |t: &str| t.split_whitespace().map(String::from).collect::<Vec<_>>();
        let base = NetworkState::new(&spec(RouteMode::Link));
        lan.set(&base.with(&words("latency=100")).unwrap());
        let echo = ipv4_frame(
            gateway_mac(),
            host_ip(),
            Ipv4Addr::new(198, 18, 0, 1),
            wire::PROTO_ICMP,
            &wire::icmpv4(8, 0, &[0; 4]),
        );
        lan.from_host(0, &echo);
        assert!(lan.poll(199_999).is_empty(), "100 ms each way");
        assert_eq!(lan.poll(200_000).len(), 1);

        // Half lost each way: about a quarter of the pings come back, the same every run.
        lan.set(&base.with(&words("loss=50")).unwrap());
        let mut back = 0;
        for t in 0..1000 {
            lan.from_host(t, &echo);
            back += lan.poll(t).len();
        }
        assert!((200..300).contains(&back), "{back}");

        lan.set(&base.with(&words("latency=100")).unwrap());
        lan.from_host(0, &echo);
        lan.set(&base.with(&words("down")).unwrap());
        assert!(lan.poll(1_000_000).is_empty(), "lost with the cable");
        assert_eq!(lan.observed()["link"], "down");
    }

    #[test]
    fn a_rate_cap_spaces_frames() {
        let mut lan = lan(RouteMode::Link);
        let words = |t: &str| t.split_whitespace().map(String::from).collect::<Vec<_>>();
        lan.set(
            &NetworkState::new(&spec(RouteMode::Link))
                .with(&words("rate=8kbit"))
                .unwrap(),
        );
        let echo = ipv4_frame(
            gateway_mac(),
            host_ip(),
            Ipv4Addr::new(198, 18, 0, 1),
            wire::PROTO_ICMP,
            &wire::icmpv4(8, 0, &[0; 62]),
        );
        // 100 bytes at 8 kbit/s take 100 ms to send, each way.
        assert_eq!(echo.len(), 100);
        lan.from_host(0, &echo);
        assert!(lan.poll(199_999).is_empty());
        assert_eq!(lan.poll(200_000).len(), 1);
        // A burst past the queue: what it drops takes no link time, so the link is free again
        // once the queue has drained, not hours later.
        for _ in 0..MAX_QUEUE + 1000 {
            lan.from_host(300_000, &echo);
        }
        assert!(lan.observed()["traffic"]["overflowed"].as_u64().unwrap() >= 1000);
        let drained = 300_000 + MAX_QUEUE as u64 * 100_000;
        lan.poll(drained + 200_000);
        lan.from_host(drained + 200_000, &echo);
        assert!(
            lan.poll(drained + 600_000).len() == 1,
            "the next ping waits for the link, not for the dropped frames"
        );
    }

    #[test]
    fn recordings_have_both_directions() {
        let mut lan = lan(RouteMode::Link);
        lan.start_recording(0, 1_700_000_000_000_000);
        let echo = ipv4_frame(
            gateway_mac(),
            host_ip(),
            Ipv4Addr::new(198, 18, 0, 1),
            wire::PROTO_ICMP,
            &wire::icmpv4(8, 0, &[0; 4]),
        );
        exchange(&mut lan, &echo);
        let capture = lan.stop_recording(10).unwrap();
        assert_eq!(capture.frames, 2);
        assert!(lan.stop_recording(10).is_none());
    }

    // A tunnel carries bare IP packets: the far side answers them as it answers frames, and
    // gives back packets with no Ethernet header.
    #[test]
    fn a_tunnel_carries_bare_packets() {
        let mut lan = lan(RouteMode::Domain);
        let words = |t: &str| t.split_whitespace().map(String::from).collect::<Vec<_>>();
        lan.set(
            &NetworkState::new(&spec(RouteMode::Domain))
                .with(&words("host api"))
                .unwrap(),
        );
        let echo = wire::ip_packet(
            Ip::V4(host_ip()),
            Ip::V4(Ipv4Addr::new(198, 18, 0, 1)),
            wire::PROTO_ICMP,
            &wire::icmpv4(8, 0, &[0, 1, 0, 1]),
        );
        lan.from_host_packet(0, &echo);
        let replies = lan.poll_packets(0);
        assert_eq!(replies.len(), 1);
        let p = wire::parse_ipv4(&replies[0]).expect("an IPv4 packet, with no header before it");
        assert_eq!(p.dst, Ip::V4(host_ip()));
        assert_eq!(&p.payload[..2], &[0, 0], "an echo reply");

        let host6 = lan.tunnel_settings().ipv6.unwrap().address;
        let ask = wire::ip_packet(
            Ip::V6(host6),
            Ip::V6("fd12:3456:789a::1".parse().unwrap()),
            wire::PROTO_UDP,
            &wire::udp(5353, 53, &query("api.net1.test", dns::TYPE_A)),
        );
        lan.from_host_packet(0, &ask);
        let replies = lan.poll_packets(0);
        let p = wire::parse_ipv6(&replies[0]).unwrap();
        let answer = wire::parse_udp(p.payload).unwrap().data.to_vec();
        assert_eq!(&answer[answer.len() - 4..], &[198, 18, 0, 10]);

        lan.from_host_packet(0, &[0x12, 0x34]);
        assert!(
            lan.poll_packets(0).is_empty(),
            "not an IP packet: nothing to answer"
        );
        assert_eq!(lan.observed()["traffic"]["frames_from_host"], 2);
    }

    #[test]
    fn tunnel_settings_follow_the_route() {
        let link = lan(RouteMode::Link).tunnel_settings();
        let v4 = link.ipv4.unwrap();
        assert_eq!(
            (v4.address, v4.mask),
            (host_ip(), Ipv4Addr::new(255, 255, 255, 0))
        );
        assert_eq!(
            v4.routes,
            [(
                Ipv4Addr::new(198, 18, 0, 0),
                Ipv4Addr::new(255, 255, 255, 0)
            )]
        );
        let v6 = link.ipv6.unwrap();
        assert_eq!(
            (v6.address, v6.prefix),
            ("fd12:3456:789a::100".parse().unwrap(), 64)
        );
        assert_eq!(v6.routes, [("fd12:3456:789a::".parse().unwrap(), 64)]);
        assert_eq!(link.dns, None, "link: the host's DNS stays where it was");

        let domain = lan(RouteMode::Domain).tunnel_settings().dns.unwrap();
        assert_eq!(
            domain.servers,
            [
                IpAddr::V4(Ipv4Addr::new(198, 18, 0, 1)),
                IpAddr::V6("fd12:3456:789a::1".parse().unwrap())
            ]
        );
        assert_eq!(domain.match_domains, ["net1.test"]);

        let default = lan(RouteMode::Default).tunnel_settings();
        assert_eq!(
            default.ipv4.unwrap().routes,
            [(Ipv4Addr::UNSPECIFIED, Ipv4Addr::UNSPECIFIED)]
        );
        assert_eq!(default.ipv6.unwrap().routes, [(Ipv6Addr::UNSPECIFIED, 0)]);
        assert!(default.dns.unwrap().match_domains.is_empty(), "every name");

        let v6_only = Lan::new(
            &NetworkSpec {
                ip: IpMode::V6,
                ..spec(RouteMode::Link)
            },
            "AH00000000-net1",
        )
        .tunnel_settings();
        assert!(v6_only.ipv4.is_none() && v6_only.ipv6.is_some());
    }
}
