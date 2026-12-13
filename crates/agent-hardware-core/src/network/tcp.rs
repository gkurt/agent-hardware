//! The far side's end of the TCP connections it takes: smoltcp terminates them, so what the
//! host sees is a real TCP peer, with retransmission, windows and an orderly close, whatever
//! the link's conditions do to the segments.
//!
//! smoltcp runs on the IP medium: [`super::lan::Lan`] keeps the Ethernet, ARP and neighbour
//! discovery it answers itself, and hands this the IP packets of the connections it decided to
//! take. The interface accepts packets for any address (AnyIP), since a connection can be to a
//! fake host or, through the NAT, to anywhere; a connection is taken by putting a socket in
//! listen on its far end just before its SYN goes in, so each connection has a socket of its
//! own.

use smoltcp::iface::{Config, Interface, SocketHandle, SocketSet};
use smoltcp::phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::socket::tcp;
use smoltcp::time::Instant;
use smoltcp::wire::{HardwareAddress, IpAddress, IpCidr, IpListenEndpoint};
use std::collections::{BTreeMap, VecDeque};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// Each connection's receive and send buffers. 64 KiB, a common default window.
const BUFFER: usize = 64 * 1024;
/// Connections held at once, past which a new one is refused: a host opening connections in a
/// loop must not grow the daemon without bound.
pub const MAX_CONNECTIONS: usize = 256;

/// A TCP connection by its two ends: the host's address and port, and the far side's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Key {
    pub host: (IpAddr, u16),
    pub far: (IpAddr, u16),
}

/// The packets between `Lan` and smoltcp: what the host sent, waiting for the interface, and
/// what the interface sent, waiting for `Lan`.
#[derive(Default)]
struct Packets {
    rx: VecDeque<Vec<u8>>,
    tx: Vec<Vec<u8>>,
}

struct Rx(Vec<u8>);

impl RxToken for Rx {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        f(&self.0)
    }
}

struct Tx<'a>(&'a mut Vec<Vec<u8>>);

impl TxToken for Tx<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let mut packet = vec![0; len];
        let r = f(&mut packet);
        self.0.push(packet);
        r
    }
}

impl Device for Packets {
    type RxToken<'a> = Rx;
    type TxToken<'a> = Tx<'a>;

    fn receive(&mut self, _now: Instant) -> Option<(Rx, Tx<'_>)> {
        let packet = self.rx.pop_front()?;
        Some((Rx(packet), Tx(&mut self.tx)))
    }

    fn transmit(&mut self, _now: Instant) -> Option<Tx<'_>> {
        Some(Tx(&mut self.tx))
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ip;
        caps.max_transmission_unit = super::lan::MTU as usize;
        caps
    }
}

pub struct Tcp {
    iface: Interface,
    sockets: SocketSet<'static>,
    packets: Packets,
    handles: BTreeMap<Key, SocketHandle>,
}

fn instant(now: u64) -> Instant {
    Instant::from_micros(now as i64)
}

impl Tcp {
    /// The far side's own addresses, which the interface routes the host's subnet and prefix
    /// by: the IPv4 gateway with the subnet's prefix, and the IPv6 gateway and link-local
    /// address with /64. `seed` picks initial sequence numbers.
    pub fn new(v4: Option<(Ipv4Addr, u8)>, v6: &[Ipv6Addr], seed: u64, now: u64) -> Tcp {
        let mut packets = Packets::default();
        let mut config = Config::new(HardwareAddress::Ip);
        config.random_seed = seed;
        let mut iface = Interface::new(config, &mut packets, instant(now));
        iface.set_any_ip(true);
        iface.update_ip_addrs(|addrs| {
            if let Some((ip, prefix)) = v4 {
                addrs.push(IpCidr::new(IpAddress::Ipv4(ip), prefix)).expect("room for the gateway");
            }
            for ip in v6 {
                addrs.push(IpCidr::new(IpAddress::Ipv6(*ip), 64)).expect("room for the gateway");
            }
        });
        Tcp { iface, sockets: SocketSet::new(Vec::new()), packets, handles: BTreeMap::new() }
    }

    pub fn knows(&self, key: &Key) -> bool {
        self.handles.contains_key(key)
    }

    pub fn len(&self) -> usize {
        self.handles.len()
    }

    /// Take a new connection: a socket listens on its far end, and its SYN goes in.
    pub fn accept(&mut self, key: Key, syn: &[u8]) {
        let mut socket = tcp::Socket::new(tcp::SocketBuffer::new(vec![0; BUFFER]), tcp::SocketBuffer::new(vec![0; BUFFER]));
        // Answers go out as soon as they are written: a responder's few segments are the
        // whole of what the host waits for.
        socket.set_ack_delay(None);
        socket.set_nagle_enabled(false);
        let endpoint = IpListenEndpoint { addr: Some(key.far.0.into()), port: key.far.1 };
        socket.listen(endpoint).expect("a port that is not zero");
        let handle = self.sockets.add(socket);
        self.handles.insert(key, handle);
        self.input(syn);
    }

    /// A packet of a connection this has taken.
    pub fn input(&mut self, packet: &[u8]) {
        self.packets.rx.push_back(packet.to_vec());
    }

    /// Run the interface at `now`: take what came in, send what the sockets have, and return
    /// the IP packets for the host.
    pub fn poll(&mut self, now: u64) -> Vec<Vec<u8>> {
        self.iface.poll(instant(now), &mut self.packets, &mut self.sockets);
        std::mem::take(&mut self.packets.tx)
    }

    pub fn keys(&self) -> Vec<Key> {
        self.handles.keys().copied().collect()
    }

    pub fn socket(&mut self, key: &Key) -> Option<&mut tcp::Socket<'static>> {
        let handle = *self.handles.get(key)?;
        Some(self.sockets.get_mut::<tcp::Socket>(handle))
    }

    /// Forget connections that are over: closed, waiting out TIME-WAIT, or back in listen,
    /// which smoltcp does when the host resets a connection it had not finished opening.
    /// Returns their keys.
    pub fn sweep(&mut self) -> Vec<Key> {
        let mut gone = Vec::new();
        for (key, handle) in &self.handles {
            let state = self.sockets.get::<tcp::Socket>(*handle).state();
            if matches!(state, tcp::State::Closed | tcp::State::TimeWait | tcp::State::Listen) {
                gone.push(*key);
            }
        }
        for key in &gone {
            let handle = self.handles.remove(key).expect("a key just listed");
            self.sockets.remove(handle);
        }
        gone
    }
}
