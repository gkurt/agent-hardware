//! The way out to the internet for `--internet nat`: the daemon's own sockets, behind a trait,
//! since core has no sockets (it builds for wasm) and cannot wait. Every call returns at once,
//! and what the far end does shows in later calls, which `Lan` makes each time it is polled.
//!
//! Flow control is a pull, both ways: `write` takes only what the socket's buffer has room
//! for, so the host's TCP window closes when the far end is slow, and `read` gives only what
//! the host's window has room for, so the socket stops reading.

use serde_json::Value;
use std::net::SocketAddr;

/// Where an outbound TCP connection stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UplinkStatus {
    Connecting,
    Connected,
    /// The far end answered with a reset.
    Refused,
    /// No route to it, from this computer.
    Unreachable,
    /// Nothing answered in time.
    TimedOut,
}

/// What reading a TCP connection gave.
#[derive(Debug, PartialEq, Eq)]
pub enum UplinkRead {
    Data(Vec<u8>),
    /// Nothing yet.
    Nothing,
    /// The far end finished sending (its FIN).
    End,
    /// The far end reset the connection, or it failed.
    Reset,
}

pub trait Uplink: Send {
    /// Open a TCP connection to `to`, as flow `id`.
    fn connect(&mut self, id: u64, to: SocketAddr);
    fn status(&mut self, id: u64) -> UplinkStatus;
    /// Send bytes on connection `id`: as many as fit, returning how many it took.
    fn write(&mut self, id: u64, data: &[u8]) -> usize;
    /// Bytes from the far end of connection `id`, at most `max`.
    fn read(&mut self, id: u64, max: usize) -> UplinkRead;
    /// The host finished sending: once what was written has gone, send a FIN.
    fn shutdown(&mut self, id: u64);
    /// Send a UDP datagram to `to` from flow `id`'s socket, which is opened on first use.
    fn send_to(&mut self, id: u64, to: SocketAddr, data: &[u8]);
    /// A datagram `to` sent back to flow `id`.
    fn recv(&mut self, id: u64) -> Option<Vec<u8>>;
    /// Ask this computer's DNS servers `query`, a DNS message, as flow `id`: over TCP when the
    /// host asked over TCP (it wants the whole answer), else over UDP.
    fn resolve(&mut self, id: u64, query: &[u8], tcp: bool);
    /// The answer to `resolve`: none while waiting, `Some(None)` when no server answered.
    fn answer(&mut self, id: u64) -> Option<Option<Vec<u8>>>;
    /// Forget flow `id`, and close its socket.
    fn close(&mut self, id: u64);
    /// Whether it reaches IPv6 addresses. When it does not, the network offers no default
    /// router for IPv6, as a router whose own internet is IPv4 only does not.
    fn ipv6(&self) -> bool;
    /// What `get` shows of it: the interface it is pinned to, the DNS servers, and flows that
    /// looped back into the adapter.
    fn observed(&self) -> Value;
}
