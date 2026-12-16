//! `--internet nat`: the far side's way out to the internet, through the daemon's own sockets,
//! as slirp and passt do. Core's `Lan` decides each flow and ends the host's TCP itself; this
//! carries what it lets through. Each TCP connection and UDP flow is a socket of its own, run
//! by tokio tasks, and `Lan` reads and writes it through buffers without waiting.
//!
//! On the host with `--route default`, the adapter takes this computer's default route, so a
//! socket left to the route table would go out through the adapter and back into the far side.
//! Every socket is pinned to the interface that held the default route before the plug:
//! SO_BINDTODEVICE on Linux, IP_UNICAST_IF on Windows, IP_BOUND_IF on macOS. A connection
//! whose own address is still on the adapter's network has looped all the same: it is closed,
//! and counted. DNS goes as it came, a DNS message, to the servers this computer used before
//! the plug, so the daemon's own lookups cannot ask the far side back.

use agent_hardware_core::{Subnet, Uplink, UplinkRead, UplinkStatus};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::runtime::Handle;
use tokio::sync::Notify;
use tokio::task::AbortHandle;

/// What each direction of a connection buffers: past it, the socket stops reading, or `Lan`
/// stops taking the host's bytes and the host's window closes.
const BUFFER: usize = 256 * 1024;
/// How long a connection may take, about what an OS gives its own SYNs.
const CONNECT_WAIT: Duration = Duration::from_secs(20);
/// How long each DNS server gets to answer.
const DNS_WAIT: Duration = Duration::from_secs(2);
/// How long a connection the host closed keeps sending what the host wrote before it.
const LINGER: Duration = Duration::from_secs(30);
/// Datagrams a UDP flow keeps for the host.
const MAX_DATAGRAMS: usize = 64;

/// Where the NAT's sockets go out, noted before the plug.
#[derive(Debug, Clone, Default)]
pub struct WayOut {
    /// The interface sockets are pinned to, under `--route default` on the host.
    pub pin: Option<Pin>,
    /// The DNS servers this computer used, port 53 but in tests.
    pub dns_servers: Vec<SocketAddr>,
}

/// The interface: Linux pins by its name, Windows and macOS by its index for each IP version.
/// An IP version with no index has no way out there: its sockets are not left unpinned, since
/// the adapter's own default route would take them back into it.
#[derive(Debug, Clone)]
pub struct Pin {
    pub name: String,
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    pub index4: Option<u32>,
    pub index6: Option<u32>,
}

impl WayOut {
    /// This computer's way out as it is now: before the adapter is plugged, so its default
    /// route is still the old one. `pin` says whether sockets are pinned to it.
    pub fn of_host(pin: bool) -> WayOut {
        let dns_servers = dns_servers()
            .into_iter()
            .map(|ip| SocketAddr::new(ip, 53))
            .collect();
        WayOut {
            pin: if pin { default_pin() } else { None },
            dns_servers,
        }
    }
}

#[cfg(target_os = "linux")]
fn default_pin() -> Option<Pin> {
    // SO_BINDTODEVICE takes the name.
    agent_hardware_linux::default_interface().map(|name| Pin {
        name,
        index4: None,
        index6: None,
    })
}

#[cfg(windows)]
fn default_pin() -> Option<Pin> {
    agent_hardware_windows::way_out().map(|w| Pin {
        name: w.alias,
        index4: w.index4,
        index6: w.index6,
    })
}

#[cfg(target_os = "macos")]
fn default_pin() -> Option<Pin> {
    let name = agent_hardware_macos::default_interface()?;
    let c = std::ffi::CString::new(name.clone()).ok()?;
    // SAFETY: a NUL-terminated name.
    let index = unsafe { libc::if_nametoindex(c.as_ptr()) };
    (index != 0).then_some(Pin {
        name,
        index4: Some(index),
        index6: Some(index),
    })
}

#[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
fn default_pin() -> Option<Pin> {
    None
}

#[cfg(windows)]
fn dns_servers() -> Vec<IpAddr> {
    agent_hardware_windows::way_out()
        .map(|w| w.dns_servers)
        .unwrap_or_default()
}

/// The servers in resolv.conf. On Linux, systemd-resolved's own list comes first: the one in
/// /etc/resolv.conf is its stub at 127.0.0.53, which would ask the adapter too.
#[cfg(unix)]
fn dns_servers() -> Vec<IpAddr> {
    let files = ["/run/systemd/resolve/resolv.conf", "/etc/resolv.conf"];
    let conf = files
        .iter()
        .find_map(|f| std::fs::read_to_string(f).ok())
        .unwrap_or_default();
    nameservers(&conf)
}

#[cfg(any(unix, test))]
fn nameservers(conf: &str) -> Vec<IpAddr> {
    conf.lines()
        .filter_map(|l| l.trim().strip_prefix("nameserver"))
        // A link-local server carries its scope (fe80::1%eth0), which IpAddr does not.
        .filter_map(|v| v.trim().split('%').next()?.parse().ok())
        .collect()
}

/// A TCP connection's two buffers and where it stands.
#[derive(Default)]
struct Conn {
    status: Option<UplinkStatus>,
    /// From the far end, for the host.
    inbound: VecDeque<u8>,
    /// The far end's FIN or reset, once read past.
    end: Option<UplinkRead>,
    /// From the host, for the far end.
    outbound: VecDeque<u8>,
    shutdown: bool,
    /// Wakes the writer: bytes or a shutdown for it.
    to_write: Arc<Notify>,
    /// Wakes the reader: room in `inbound`.
    room: Arc<Notify>,
    /// The far side let go of it after the host's FIN: the writer sends what is left, then the
    /// flow goes.
    closing: bool,
    /// The writer has sent everything and the FIN: nothing is left to linger for.
    written: bool,
}

struct Udp {
    socket: Arc<tokio::net::UdpSocket>,
    inbound: VecDeque<Vec<u8>>,
}

#[derive(Default)]
struct Flows {
    tcp: HashMap<u64, Conn>,
    udp: HashMap<u64, Udp>,
    /// Answers to relayed queries; none when no server answered.
    dns: HashMap<u64, Option<Vec<u8>>>,
    tasks: HashMap<u64, Vec<AbortHandle>>,
}

pub struct Nat {
    rt: Handle,
    way: Arc<WayOut>,
    flows: Arc<Mutex<Flows>>,
    /// The adapter's own network: a socket with an address there went through the adapter.
    subnet: Subnet,
    prefix6: Ipv6Addr,
    looped: Arc<AtomicU64>,
}

fn lock(flows: &Mutex<Flows>) -> MutexGuard<'_, Flows> {
    flows.lock().unwrap_or_else(|e| e.into_inner())
}

impl Nat {
    pub fn new(rt: Handle, way: WayOut, subnet: Subnet, prefix6: Ipv6Addr) -> Nat {
        Nat {
            rt,
            way: Arc::new(way),
            flows: Arc::default(),
            subnet,
            prefix6,
            looped: Arc::default(),
        }
    }

    fn task(&self, id: u64, work: impl std::future::Future<Output = ()> + Send + 'static) {
        let handle = self.rt.spawn(work).abort_handle();
        lock(&self.flows).tasks.entry(id).or_default().push(handle);
    }

    fn looped_back(&self, local: Option<SocketAddr>) -> bool {
        on_adapter(local, self.subnet, self.prefix6)
    }
}

/// One DNS query over TCP to `to` (RFC 1035 §4.2.2: a two-byte length before each message), on
/// a pinned socket unless the server is on this computer.
async fn over_tcp(to: SocketAddr, way: &WayOut, query: &[u8]) -> Option<Vec<u8>> {
    let socket = if to.is_ipv6() {
        tokio::net::TcpSocket::new_v6()
    } else {
        tokio::net::TcpSocket::new_v4()
    }
    .ok()?;
    if !to.ip().is_loopback() {
        pin(&socket, way, to.is_ipv6()).ok()?;
    }
    let exchange = async {
        let mut stream = socket.connect(to).await.ok()?;
        let mut framed = (query.len() as u16).to_be_bytes().to_vec();
        framed.extend_from_slice(query);
        stream.write_all(&framed).await.ok()?;
        let mut len = [0u8; 2];
        stream.read_exact(&mut len).await.ok()?;
        let mut answer = vec![0u8; u16::from_be_bytes(len) as usize];
        stream.read_exact(&mut answer).await.ok()?;
        Some(answer)
    };
    tokio::time::timeout(DNS_WAIT, exchange)
        .await
        .ok()
        .flatten()
}

/// Unplugging drops the uplink: every flow's task goes, and with it its socket.
impl Drop for Nat {
    fn drop(&mut self) {
        let mut f = lock(&self.flows);
        for task in f.tasks.drain().flat_map(|(_, tasks)| tasks) {
            task.abort();
        }
        f.tcp.clear();
        f.udp.clear();
    }
}

fn on_adapter(local: Option<SocketAddr>, subnet: Subnet, prefix6: Ipv6Addr) -> bool {
    match local.map(|a| a.ip()) {
        Some(IpAddr::V4(a)) => subnet.contains(a),
        Some(IpAddr::V6(a)) => a.segments()[..4] == prefix6.segments()[..4],
        None => false,
    }
}

impl Uplink for Nat {
    fn connect(&mut self, id: u64, to: SocketAddr) {
        lock(&self.flows).tcp.insert(id, Conn::default());
        let flows = self.flows.clone();
        let way = self.way.clone();
        let (subnet, prefix6, looped) = (self.subnet, self.prefix6, self.looped.clone());
        self.task(id, async move {
            let set = |status: UplinkStatus| {
                if let Some(c) = lock(&flows).tcp.get_mut(&id) {
                    c.status = Some(status);
                }
            };
            let socket = match to {
                SocketAddr::V4(_) => tokio::net::TcpSocket::new_v4(),
                SocketAddr::V6(_) => tokio::net::TcpSocket::new_v6(),
            };
            let Ok(socket) = socket.and_then(|s| pin(&s, &way, to.is_ipv6()).map(|()| s)) else {
                return set(UplinkStatus::Unreachable);
            };
            let stream = match tokio::time::timeout(CONNECT_WAIT, socket.connect(to)).await {
                Err(_) => return set(UplinkStatus::TimedOut),
                Ok(Err(e)) => {
                    return set(match e.kind() {
                        std::io::ErrorKind::ConnectionRefused => UplinkStatus::Refused,
                        std::io::ErrorKind::TimedOut => UplinkStatus::TimedOut,
                        _ => UplinkStatus::Unreachable,
                    })
                }
                Ok(Ok(stream)) => stream,
            };
            if on_adapter(stream.local_addr().ok(), subnet, prefix6) {
                looped.fetch_add(1, Ordering::Relaxed);
                return set(UplinkStatus::Unreachable);
            }
            let _ = stream.set_nodelay(true);
            let (to_write, room) = {
                let mut f = lock(&flows);
                let Some(c) = f.tcp.get_mut(&id) else { return };
                c.status = Some(UplinkStatus::Connected);
                (c.to_write.clone(), c.room.clone())
            };
            let (mut reader, mut writer) = stream.into_split();
            let reading = {
                let flows = flows.clone();
                async move {
                    let mut buf = vec![0u8; 16 * 1024];
                    loop {
                        let full = lock(&flows)
                            .tcp
                            .get(&id)
                            .is_none_or(|c| c.inbound.len() >= BUFFER);
                        if full {
                            room.notified().await;
                            continue;
                        }
                        let read = reader.read(&mut buf).await;
                        let mut f = lock(&flows);
                        let Some(c) = f.tcp.get_mut(&id) else { return };
                        match read {
                            Ok(0) => return c.end = Some(UplinkRead::End),
                            Ok(n) => c.inbound.extend(&buf[..n]),
                            Err(_) => return c.end = Some(UplinkRead::Reset),
                        }
                    }
                }
            };
            let writing = async move {
                loop {
                    let (chunk, shutdown) = {
                        let mut f = lock(&flows);
                        let Some(c) = f.tcp.get_mut(&id) else { return };
                        let n = c.outbound.len().min(16 * 1024);
                        (c.outbound.drain(..n).collect::<Vec<u8>>(), c.shutdown)
                    };
                    if chunk.is_empty() {
                        if shutdown {
                            let _ = writer.shutdown().await;
                            let mut f = lock(&flows);
                            if let Some(c) = f.tcp.get_mut(&id) {
                                c.written = true;
                            }
                            if f.tcp.get(&id).is_some_and(|c| c.closing) {
                                f.tcp.remove(&id);
                                for task in f.tasks.remove(&id).unwrap_or_default() {
                                    task.abort();
                                }
                            }
                            return;
                        }
                        to_write.notified().await;
                        continue;
                    }
                    if writer.write_all(&chunk).await.is_err() {
                        if let Some(c) = lock(&flows).tcp.get_mut(&id) {
                            c.end = Some(UplinkRead::Reset);
                        }
                        return;
                    }
                }
            };
            tokio::join!(reading, writing);
        });
    }

    fn status(&mut self, id: u64) -> UplinkStatus {
        lock(&self.flows)
            .tcp
            .get(&id)
            .map_or(UplinkStatus::Unreachable, |c| {
                c.status.unwrap_or(UplinkStatus::Connecting)
            })
    }

    fn write(&mut self, id: u64, data: &[u8]) -> usize {
        let mut f = lock(&self.flows);
        let Some(c) = f.tcp.get_mut(&id) else {
            return 0;
        };
        // After the far end's FIN the host may still send (a half-close); only a reset, or the
        // host's own FIN, ends what it writes.
        if c.status != Some(UplinkStatus::Connected)
            || matches!(c.end, Some(UplinkRead::Reset))
            || c.shutdown
        {
            return 0;
        }
        let n = data.len().min(BUFFER.saturating_sub(c.outbound.len()));
        c.outbound.extend(&data[..n]);
        c.to_write.notify_one();
        n
    }

    fn read(&mut self, id: u64, max: usize) -> UplinkRead {
        let mut f = lock(&self.flows);
        let Some(c) = f.tcp.get_mut(&id) else {
            return UplinkRead::Reset;
        };
        if !c.inbound.is_empty() {
            let n = c.inbound.len().min(max);
            c.room.notify_one();
            return UplinkRead::Data(c.inbound.drain(..n).collect());
        }
        match &c.end {
            Some(UplinkRead::End) => UplinkRead::End,
            Some(_) => UplinkRead::Reset,
            None => UplinkRead::Nothing,
        }
    }

    fn shutdown(&mut self, id: u64) {
        if let Some(c) = lock(&self.flows).tcp.get_mut(&id) {
            c.shutdown = true;
            c.to_write.notify_one();
        }
    }

    fn send_to(&mut self, id: u64, to: SocketAddr, data: &[u8]) {
        let existing = lock(&self.flows).udp.get(&id).map(|u| u.socket.clone());
        let (socket, sent) = match existing {
            Some(socket) => (socket, false),
            None => {
                // Connected, so the OS picks its source address now (which says whether it
                // looped) and passes up only what `to` sends back.
                let bind: SocketAddr = if to.is_ipv6() {
                    (Ipv6Addr::UNSPECIFIED, 0).into()
                } else {
                    ([0, 0, 0, 0], 0).into()
                };
                let made = std::net::UdpSocket::bind(bind).and_then(|s| {
                    pin(&s, &self.way, to.is_ipv6())?;
                    s.connect(to)?;
                    s.set_nonblocking(true)?;
                    Ok(s)
                });
                let Ok(std_socket) = made else { return };
                if self.looped_back(std_socket.local_addr().ok()) {
                    self.looped.fetch_add(1, Ordering::Relaxed);
                    return;
                }
                // The first datagram goes before tokio has the socket: a socket it has just
                // registered says WouldBlock until the reactor has seen it writable.
                let _ = std_socket.send(data);
                let first = true;
                let _guard = self.rt.enter();
                let Ok(socket) = tokio::net::UdpSocket::from_std(std_socket).map(Arc::new) else {
                    return;
                };
                lock(&self.flows).udp.insert(
                    id,
                    Udp {
                        socket: socket.clone(),
                        inbound: VecDeque::new(),
                    },
                );
                let flows = self.flows.clone();
                let receiving = socket.clone();
                self.task(id, async move {
                    let mut buf = vec![0u8; 65536];
                    loop {
                        let n = match receiving.recv(&mut buf).await {
                            Ok(n) => n,
                            // An ICMP error the far end sent back for an earlier datagram, which
                            // the OS reports on the next receive: the flow goes on.
                            Err(e)
                                if matches!(
                                    e.kind(),
                                    std::io::ErrorKind::ConnectionRefused
                                        | std::io::ErrorKind::ConnectionReset
                                ) =>
                            {
                                continue
                            }
                            Err(_) => return,
                        };
                        let mut f = lock(&flows);
                        let Some(u) = f.udp.get_mut(&id) else { return };
                        if u.inbound.len() < MAX_DATAGRAMS {
                            u.inbound.push_back(buf[..n].to_vec());
                        }
                    }
                });
                (socket, first)
            }
        };
        // A full send buffer drops the datagram, as a congested link would.
        if !sent {
            let _ = socket.try_send(data);
        }
    }

    fn recv(&mut self, id: u64) -> Option<Vec<u8>> {
        lock(&self.flows).udp.get_mut(&id)?.inbound.pop_front()
    }

    fn resolve(&mut self, id: u64, query: &[u8], tcp: bool) {
        let flows = self.flows.clone();
        let way = self.way.clone();
        let query = query.to_vec();
        self.task(id, async move {
            let mut answer = None;
            for &to in &way.dns_servers {
                if tcp {
                    if let Some(whole) = over_tcp(to, &way, &query).await {
                        answer = Some(whole);
                        break;
                    }
                    continue;
                }
                let bind: SocketAddr = if to.is_ipv6() {
                    (Ipv6Addr::UNSPECIFIED, 0).into()
                } else {
                    ([0, 0, 0, 0], 0).into()
                };
                let made = std::net::UdpSocket::bind(bind).and_then(|s| {
                    // A server on this computer is reached over loopback, which a pin would
                    // shut off.
                    if !to.ip().is_loopback() {
                        pin(&s, &way, to.is_ipv6())?;
                    }
                    s.connect(to)?;
                    s.set_nonblocking(true)?;
                    Ok(s)
                });
                let Ok(socket) = made.and_then(tokio::net::UdpSocket::from_std) else {
                    continue;
                };
                if socket.send(&query).await.is_err() {
                    continue;
                }
                let mut buf = vec![0u8; 65535];
                // The answer has the query's ID (RFC 1035 §4.1.1).
                let waited = tokio::time::timeout(DNS_WAIT, async {
                    loop {
                        match socket.recv(&mut buf).await {
                            Ok(n) if n >= 2 && buf[..2] == query[..2] => {
                                return Some(buf[..n].to_vec())
                            }
                            Ok(_) => continue,
                            Err(_) => return None,
                        }
                    }
                })
                .await;
                if let Ok(Some(reply)) = waited {
                    // Truncated (TC): the whole answer comes over TCP from the same server, as a
                    // stub resolver asks again (RFC 7766 §5). Failing that, the cut answer stands.
                    let whole = if reply.get(2).is_some_and(|f| f & 0x02 != 0) {
                        over_tcp(to, &way, &query).await
                    } else {
                        None
                    };
                    answer = Some(whole.unwrap_or(reply));
                    break;
                }
            }
            lock(&flows).dns.insert(id, answer);
        });
    }

    fn answer(&mut self, id: u64) -> Option<Option<Vec<u8>>> {
        lock(&self.flows).dns.remove(&id)
    }

    fn close(&mut self, id: u64) {
        let mut f = lock(&self.flows);
        // A connection the host closed gently keeps its writer until what the host sent has
        // gone, for at most `LINGER`, as an OS lingers on a closed socket.
        if let Some(c) = f
            .tcp
            .get_mut(&id)
            .filter(|c| c.shutdown && !c.written && c.status == Some(UplinkStatus::Connected))
        {
            c.closing = true;
            c.inbound.clear();
            c.room.notify_one();
            let flows = self.flows.clone();
            drop(f);
            self.rt.spawn(async move {
                tokio::time::sleep(LINGER).await;
                let mut f = lock(&flows);
                if f.tcp.get(&id).is_some_and(|c| c.closing) {
                    f.tcp.remove(&id);
                    for task in f.tasks.remove(&id).unwrap_or_default() {
                        task.abort();
                    }
                }
            });
            return;
        }
        f.tcp.remove(&id);
        f.udp.remove(&id);
        f.dns.remove(&id);
        for task in f.tasks.remove(&id).unwrap_or_default() {
            task.abort();
        }
    }

    fn ipv6(&self) -> bool {
        // Linux pins by name, and a device with no IPv6 route fails each connection by itself.
        self.way
            .pin
            .as_ref()
            .is_none_or(|p| cfg!(target_os = "linux") || p.index6.is_some())
    }

    fn observed(&self) -> Value {
        let f = lock(&self.flows);
        json!({
            "pinned_to": self.way.pin.as_ref().map(|p| p.name.clone()),
            "dns_servers": self.way.dns_servers.iter().map(|s| s.ip().to_string()).collect::<Vec<_>>(),
            "tcp": f.tcp.len(),
            "udp": f.udp.len(),
            // Connections and flows that went into the adapter in spite of the pin.
            "looped": self.looped.load(Ordering::Relaxed),
        })
    }
}

/// Pin a socket to the way out's interface, if it has one.
#[cfg(target_os = "linux")]
fn pin(socket: &impl std::os::fd::AsRawFd, way: &WayOut, _v6: bool) -> std::io::Result<()> {
    let Some(pin) = &way.pin else { return Ok(()) };
    // SO_BINDTODEVICE (socket(7)), which needs no privilege since Linux 5.7.
    // SAFETY: the name's bytes, for its length.
    let r = unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_BINDTODEVICE,
            pin.name.as_ptr().cast(),
            pin.name.len() as libc::socklen_t,
        )
    };
    if r == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(target_os = "macos")]
fn pin(socket: &impl std::os::fd::AsRawFd, way: &WayOut, v6: bool) -> std::io::Result<()> {
    let Some(pin) = &way.pin else { return Ok(()) };
    let (level, option, index) = if v6 {
        (libc::IPPROTO_IPV6, libc::IPV6_BOUND_IF, pin.index6)
    } else {
        (libc::IPPROTO_IP, libc::IP_BOUND_IF, pin.index4)
    };
    let index = index.ok_or_else(no_way_out)?;
    // IP_BOUND_IF and IPV6_BOUND_IF take the interface's index (netinet/in.h).
    // SAFETY: a u32, for its size.
    let r = unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            level,
            option,
            (&index as *const u32).cast(),
            4,
        )
    };
    if r == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(windows)]
fn pin(
    socket: &impl std::os::windows::io::AsRawSocket,
    way: &WayOut,
    v6: bool,
) -> std::io::Result<()> {
    use windows::Win32::Networking::WinSock::{
        setsockopt, IPPROTO_IP, IPPROTO_IPV6, IPV6_UNICAST_IF, IP_UNICAST_IF, SOCKET,
    };
    let Some(pin) = &way.pin else { return Ok(()) };
    // IP_UNICAST_IF takes the index in network byte order, IPV6_UNICAST_IF in host order
    // (Microsoft's IPPROTO_IP and IPPROTO_IPV6 socket options).
    let (level, option, value) = match (v6, pin.index4, pin.index6) {
        (false, Some(i), _) => (IPPROTO_IP.0, IP_UNICAST_IF, i.to_be()),
        (true, _, Some(i)) => (IPPROTO_IPV6.0, IPV6_UNICAST_IF, i),
        (false, None, _) | (true, _, None) => return Err(no_way_out()),
    };
    // SAFETY: a socket this process owns, and a u32 for its size.
    let r = unsafe {
        setsockopt(
            SOCKET(socket.as_raw_socket() as usize),
            level,
            option,
            Some(&value.to_ne_bytes()),
        )
    };
    if r == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// The pinned interface has no route for this IP version (Linux finds this itself: a socket
/// bound to a device with no such route fails to connect with ENETUNREACH).
#[cfg(any(target_os = "macos", windows))]
fn no_way_out() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::NetworkUnreachable,
        "the interface the NAT is pinned to has no route for this IP version",
    )
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn pin<S>(_socket: &S, way: &WayOut, _v6: bool) -> std::io::Result<()> {
    match way.pin {
        Some(_) => Err(std::io::Error::other(
            "pinning a socket to an interface is not supported here",
        )),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_nameservers() {
        let conf = "# generated\nnameserver 192.168.1.1\nnameserver fe80::1%eth0\nsearch lan\nnameserver  2001:db8::53\n";
        let servers: Vec<String> = nameservers(conf).iter().map(IpAddr::to_string).collect();
        assert_eq!(servers, ["192.168.1.1", "fe80::1", "2001:db8::53"]);
    }

    /// Poll `f` until it gives something, for up to five seconds.
    async fn until<T>(mut f: impl FnMut() -> Option<T>) -> T {
        for _ in 0..500 {
            if let Some(v) = f() {
                return v;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("timed out");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn carries_tcp_udp_and_dns() {
        // A server that answers "hello" with "world" and closes; a UDP echo; a DNS server
        // that sends the query back as its answer.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let tcp_at = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut got = Vec::new();
            s.read_to_end(&mut got).await.unwrap();
            assert_eq!(got, b"hello");
            s.write_all(b"world").await.unwrap();
        });
        let echo = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let udp_at = echo.local_addr().unwrap();
        tokio::spawn(async move {
            let mut buf = [0u8; 64];
            let (n, from) = echo.recv_from(&mut buf).await.unwrap();
            echo.send_to(&buf[..n], from).await.unwrap();
        });
        let dns = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let dns_at = dns.local_addr().unwrap();
        tokio::spawn(async move {
            let mut buf = [0u8; 512];
            let (n, from) = dns.recv_from(&mut buf).await.unwrap();
            buf[2] |= 0x80;
            dns.send_to(&buf[..n], from).await.unwrap();
        });
        let way = WayOut {
            pin: None,
            dns_servers: vec![dns_at],
        };
        let mut nat = Nat::new(
            Handle::current(),
            way,
            Subnet::parse("198.18.0.0/24").unwrap(),
            "fd12:3456:789a::".parse().unwrap(),
        );
        nat.connect(1, tcp_at);
        until(|| (nat.status(1) == UplinkStatus::Connected).then_some(())).await;
        assert_eq!(nat.write(1, b"hello"), 5);
        nat.shutdown(1);
        let mut got = Vec::new();
        until(|| match nat.read(1, 1024) {
            UplinkRead::Data(d) => {
                got.extend(d);
                None
            }
            UplinkRead::Nothing => None,
            UplinkRead::End => Some(()),
            UplinkRead::Reset => panic!("reset"),
        })
        .await;
        assert_eq!(got, b"world");
        nat.send_to(2, udp_at, b"ping");
        assert_eq!(until(|| nat.recv(2)).await, b"ping");
        let query = [0xAB, 0xCD, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        nat.resolve(3, &query, false);
        let answer = until(|| nat.answer(3)).await.expect("answered");
        assert_eq!((answer[0], answer[1], answer[2] & 0x80), (0xAB, 0xCD, 0x80));
        // Nothing listens here: refused.
        let closed = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        nat.connect(4, closed);
        assert_eq!(
            until(|| Some(nat.status(4)).filter(|s| *s != UplinkStatus::Connecting)).await,
            UplinkStatus::Refused
        );
        for id in 1..=4 {
            nat.close(id);
        }
        assert_eq!(nat.observed()["tcp"], 0);
    }

    #[test]
    fn knows_a_socket_on_the_adapter() {
        let subnet = Subnet::parse("198.18.3.0/24").unwrap();
        let prefix6: Ipv6Addr = "fd12:3456:789a::".parse().unwrap();
        assert!(on_adapter(
            Some("198.18.3.100:5000".parse().unwrap()),
            subnet,
            prefix6
        ));
        assert!(on_adapter(
            Some("[fd12:3456:789a:0:1::2]:5000".parse().unwrap()),
            subnet,
            prefix6
        ));
        assert!(!on_adapter(
            Some("192.168.1.20:5000".parse().unwrap()),
            subnet,
            prefix6
        ));
    }
}
