//! The packet formats the far side reads and writes: Ethernet II, ARP (RFC 826), IPv4
//! (RFC 791), IPv6 (RFC 8200), UDP (RFC 768), TCP's reset (RFC 9293 §3.10.7.1), ICMP (RFC
//! 792) and ICMPv6 (RFC 4443). Only what a host on a small, closed network sends is parsed;
//! anything else is left alone, as a router with nothing to say about it would.

use std::net::{Ipv4Addr, Ipv6Addr};

pub const ETHERTYPE_IPV4: u16 = 0x0800;
pub const ETHERTYPE_ARP: u16 = 0x0806;
pub const ETHERTYPE_IPV6: u16 = 0x86DD;

pub const PROTO_ICMP: u8 = 1;
pub const PROTO_IGMP: u8 = 2;
pub const PROTO_TCP: u8 = 6;
pub const PROTO_UDP: u8 = 17;
pub const PROTO_ICMPV6: u8 = 58;

pub const BROADCAST_MAC: [u8; 6] = [0xFF; 6];

/// An Ethernet II frame's header and payload. Frames arrive without their FCS, as USB
/// network classes carry them (NCM 1.0 §3.1).
pub struct Frame<'a> {
    pub dst: [u8; 6],
    pub src: [u8; 6],
    pub ethertype: u16,
    pub payload: &'a [u8],
}

pub fn parse_frame(frame: &[u8]) -> Option<Frame<'_>> {
    if frame.len() < 14 {
        return None;
    }
    Some(Frame {
        dst: frame[0..6].try_into().ok()?,
        src: frame[6..12].try_into().ok()?,
        ethertype: u16::from_be_bytes([frame[12], frame[13]]),
        payload: &frame[14..],
    })
}

pub fn frame(dst: [u8; 6], src: [u8; 6], ethertype: u16, payload: &[u8]) -> Vec<u8> {
    let mut f = Vec::with_capacity(14 + payload.len());
    f.extend_from_slice(&dst);
    f.extend_from_slice(&src);
    f.extend_from_slice(&ethertype.to_be_bytes());
    f.extend_from_slice(payload);
    f
}

/// Multicast and broadcast MAC addresses have the group bit set (IEEE 802-2014 §8.2).
pub fn is_group(mac: &[u8; 6]) -> bool {
    mac[0] & 1 != 0
}

/// The Ethernet address IPv6 multicast to `ip` goes to: 33:33 and its last four bytes (RFC
/// 2464 §7).
pub fn ipv6_multicast_mac(ip: Ipv6Addr) -> [u8; 6] {
    let o = ip.octets();
    [0x33, 0x33, o[12], o[13], o[14], o[15]]
}

/// The Internet checksum (RFC 1071): the ones' complement of the ones' complement sum of
/// 16-bit words, with `initial` already summed in (a pseudo-header).
pub fn checksum(initial: u32, data: &[u8]) -> u16 {
    let mut sum = initial;
    let mut chunks = data.chunks_exact(2);
    for pair in &mut chunks {
        sum += u16::from_be_bytes([pair[0], pair[1]]) as u32;
    }
    if let [last] = chunks.remainder() {
        sum += (*last as u32) << 8;
    }
    while sum > 0xFFFF {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

fn sum_words(data: &[u8]) -> u32 {
    data.chunks(2)
        .map(|c| u16::from_be_bytes([c[0], *c.get(1).unwrap_or(&0)]) as u32)
        .sum()
}

/// The pseudo-header sum of TCP, UDP and ICMPv6 over IPv4 (RFC 768) or IPv6 (RFC 8200 §8.1).
pub fn pseudo_sum(src: &Ip, dst: &Ip, proto: u8, len: usize) -> u32 {
    let addresses = match (src, dst) {
        (Ip::V4(s), Ip::V4(d)) => sum_words(&s.octets()) + sum_words(&d.octets()),
        (Ip::V6(s), Ip::V6(d)) => sum_words(&s.octets()) + sum_words(&d.octets()),
        _ => 0,
    };
    addresses + proto as u32 + (len as u32 & 0xFFFF) + (len as u32 >> 16)
}

/// An address of either family, as packets carry it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Ip {
    V4(Ipv4Addr),
    V6(Ipv6Addr),
}

impl From<std::net::IpAddr> for Ip {
    fn from(ip: std::net::IpAddr) -> Ip {
        match ip {
            std::net::IpAddr::V4(a) => Ip::V4(a),
            std::net::IpAddr::V6(a) => Ip::V6(a),
        }
    }
}

impl From<Ip> for std::net::IpAddr {
    fn from(ip: Ip) -> Self {
        match ip {
            Ip::V4(a) => a.into(),
            Ip::V6(a) => a.into(),
        }
    }
}

/// A parsed IP packet: either family, with extension headers already walked.
pub struct Packet<'a> {
    pub src: Ip,
    pub dst: Ip,
    pub proto: u8,
    /// The upper-layer payload.
    pub payload: &'a [u8],
    /// The whole IP packet, for the quote an ICMP error carries.
    pub raw: &'a [u8],
}

pub fn parse_ipv4(data: &[u8]) -> Option<Packet<'_>> {
    if data.len() < 20 || data[0] >> 4 != 4 {
        return None;
    }
    let ihl = (data[0] & 0x0F) as usize * 4;
    let total = u16::from_be_bytes([data[2], data[3]]) as usize;
    if ihl < 20 || total < ihl || total > data.len() {
        return None;
    }
    // A fragment past the first carries no upper-layer header to read.
    let fragment_offset = u16::from_be_bytes([data[6], data[7]]) & 0x1FFF;
    if fragment_offset != 0 {
        return None;
    }
    Some(Packet {
        src: Ip::V4(Ipv4Addr::new(data[12], data[13], data[14], data[15])),
        dst: Ip::V4(Ipv4Addr::new(data[16], data[17], data[18], data[19])),
        proto: data[9],
        payload: &data[ihl..total],
        raw: &data[..total],
    })
}

pub fn parse_ipv6(data: &[u8]) -> Option<Packet<'_>> {
    if data.len() < 40 || data[0] >> 4 != 6 {
        return None;
    }
    let len = u16::from_be_bytes([data[4], data[5]]) as usize;
    if 40 + len > data.len() {
        return None;
    }
    let raw = &data[..40 + len];
    let mut next = data[6];
    let mut at = 40;
    // Hop-by-hop (MLD reports carry one), routing and destination options share a layout:
    // next header, then the length in 8-byte units past the first 8 (RFC 8200 §4).
    while matches!(next, 0 | 43 | 60) {
        let header = raw.get(at..at + 2)?;
        next = header[0];
        at += (header[1] as usize + 1) * 8;
    }
    Some(Packet {
        src: Ip::V6(Ipv6Addr::from(<[u8; 16]>::try_from(&data[8..24]).ok()?)),
        dst: Ip::V6(Ipv6Addr::from(<[u8; 16]>::try_from(&data[24..40]).ok()?)),
        proto: next,
        payload: raw.get(at..)?,
        raw,
    })
}

/// An IP packet around `payload`, with its upper-layer checksum filled in where the protocol
/// has one at a known place: UDP at 6, TCP at 16, ICMPv6 at 2 (ICMPv4's covers only its own
/// bytes, so the caller fills that).
pub fn ip_packet(src: Ip, dst: Ip, proto: u8, payload: &[u8]) -> Vec<u8> {
    let mut payload = payload.to_vec();
    let at = match proto {
        PROTO_UDP => Some(6),
        PROTO_TCP => Some(16),
        PROTO_ICMPV6 => Some(2),
        _ => None,
    };
    if let Some(at) = at {
        payload[at..at + 2].fill(0);
        let mut sum = checksum(pseudo_sum(&src, &dst, proto, payload.len()), &payload);
        // UDP sends a computed zero as all ones (RFC 768).
        if proto == PROTO_UDP && sum == 0 {
            sum = 0xFFFF;
        }
        payload[at..at + 2].copy_from_slice(&sum.to_be_bytes());
    }
    match (src, dst) {
        (Ip::V4(s), Ip::V4(d)) => {
            let total = (20 + payload.len()) as u16;
            let mut p = vec![0x45, 0];
            p.extend_from_slice(&total.to_be_bytes());
            // Identification 0 with don't-fragment set (RFC 6864 §4.1 allows it for atomic
            // datagrams).
            p.extend_from_slice(&[0, 0, 0x40, 0, 64, proto, 0, 0]);
            p.extend_from_slice(&s.octets());
            p.extend_from_slice(&d.octets());
            let sum = checksum(0, &p);
            p[10..12].copy_from_slice(&sum.to_be_bytes());
            p.extend_from_slice(&payload);
            p
        }
        (Ip::V6(s), Ip::V6(d)) => {
            // Neighbour discovery must arrive with a hop limit of 255 (RFC 4861 §6.1.1).
            let hop_limit = if proto == PROTO_ICMPV6 { 255 } else { 64 };
            let mut p = vec![0x60, 0, 0, 0];
            p.extend_from_slice(&(payload.len() as u16).to_be_bytes());
            p.extend_from_slice(&[proto, hop_limit]);
            p.extend_from_slice(&s.octets());
            p.extend_from_slice(&d.octets());
            p.extend_from_slice(&payload);
            p
        }
        _ => unreachable!("one packet has one address family"),
    }
}

pub fn udp(src_port: u16, dst_port: u16, data: &[u8]) -> Vec<u8> {
    let mut u = Vec::with_capacity(8 + data.len());
    u.extend_from_slice(&src_port.to_be_bytes());
    u.extend_from_slice(&dst_port.to_be_bytes());
    u.extend_from_slice(&((8 + data.len()) as u16).to_be_bytes());
    u.extend_from_slice(&[0, 0]);
    u.extend_from_slice(data);
    u
}

/// A UDP datagram's ports and data.
pub struct Udp<'a> {
    pub src_port: u16,
    pub dst_port: u16,
    pub data: &'a [u8],
}

pub fn parse_udp(data: &[u8]) -> Option<Udp<'_>> {
    if data.len() < 8 {
        return None;
    }
    let len = u16::from_be_bytes([data[4], data[5]]) as usize;
    Some(Udp {
        src_port: u16::from_be_bytes([data[0], data[1]]),
        dst_port: u16::from_be_bytes([data[2], data[3]]),
        data: data.get(8..len.max(8))?,
    })
}

pub const TCP_FIN: u8 = 0x01;
pub const TCP_SYN: u8 = 0x02;
pub const TCP_RST: u8 = 0x04;
pub const TCP_ACK: u8 = 0x10;

/// What the reset answering a TCP segment needs to know of it.
pub struct Tcp {
    pub src_port: u16,
    pub dst_port: u16,
    pub seq: u32,
    pub ack: u32,
    pub flags: u8,
    /// Bytes of data past the header.
    pub len: usize,
}

pub fn parse_tcp(data: &[u8]) -> Option<Tcp> {
    if data.len() < 20 {
        return None;
    }
    let offset = (data[12] >> 4) as usize * 4;
    Some(Tcp {
        src_port: u16::from_be_bytes([data[0], data[1]]),
        dst_port: u16::from_be_bytes([data[2], data[3]]),
        seq: u32::from_be_bytes([data[4], data[5], data[6], data[7]]),
        ack: u32::from_be_bytes([data[8], data[9], data[10], data[11]]),
        flags: data[13],
        len: data.len().saturating_sub(offset),
    })
}

/// The reset that refuses `seg` (RFC 9293 §3.10.7.1): one that acknowledged something
/// gets a reset at its acknowledgment number; one that did not gets a reset acknowledging
/// all it sent, a SYN and FIN each counting one. `None` for a reset, which is never answered.
pub fn tcp_reset(seg: &Tcp) -> Option<Vec<u8>> {
    if seg.flags & TCP_RST != 0 {
        return None;
    }
    let (seq, ack, flags) = if seg.flags & TCP_ACK != 0 {
        (seg.ack, 0, TCP_RST)
    } else {
        let counted =
            seg.len as u32 + (seg.flags & TCP_SYN != 0) as u32 + (seg.flags & TCP_FIN != 0) as u32;
        (0, seg.seq.wrapping_add(counted), TCP_RST | TCP_ACK)
    };
    let mut t = Vec::with_capacity(20);
    t.extend_from_slice(&seg.dst_port.to_be_bytes());
    t.extend_from_slice(&seg.src_port.to_be_bytes());
    t.extend_from_slice(&seq.to_be_bytes());
    t.extend_from_slice(&ack.to_be_bytes());
    t.extend_from_slice(&[5 << 4, flags, 0, 0, 0, 0, 0, 0]);
    Some(t)
}

/// An ICMPv4 message with its checksum, which covers only the message (RFC 792).
pub fn icmpv4(kind: u8, code: u8, rest: &[u8]) -> Vec<u8> {
    let mut m = vec![kind, code, 0, 0];
    m.extend_from_slice(rest);
    let sum = checksum(0, &m);
    m[2..4].copy_from_slice(&sum.to_be_bytes());
    m
}

/// An ICMPv6 message; `ip_packet` fills its checksum.
pub fn icmpv6(kind: u8, code: u8, rest: &[u8]) -> Vec<u8> {
    let mut m = vec![kind, code, 0, 0];
    m.extend_from_slice(rest);
    m
}

/// An ICMP error's body: four unused bytes, then as much of the offending packet as the
/// version wants. IPv4 quotes its header and 8 bytes (RFC 792); IPv6 as much as keeps the
/// error within the minimum MTU of 1280 (RFC 4443 §2.4 c).
pub fn error_quote(raw: &[u8], v6: bool) -> Vec<u8> {
    let keep = if v6 {
        raw.len().min(1280 - 40 - 8)
    } else {
        let ihl = (raw[0] & 0x0F) as usize * 4;
        raw.len().min(ihl + 8)
    };
    let mut body = vec![0; 4];
    body.extend_from_slice(&raw[..keep]);
    body
}

/// The modified EUI-64 link-local address of `mac` (RFC 4291 appendix A).
pub fn link_local(mac: [u8; 6]) -> Ipv6Addr {
    Ipv6Addr::from([
        0xFE,
        0x80,
        0,
        0,
        0,
        0,
        0,
        0,
        mac[0] ^ 0x02,
        mac[1],
        mac[2],
        0xFF,
        0xFE,
        mac[3],
        mac[4],
        mac[5],
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    // RFC 1071 §3's example: the words 0001 f203 f4f5 f6f7 sum to ddf2, so the checksum is
    // its complement.
    #[test]
    fn checksum_matches_rfc_1071() {
        assert_eq!(
            checksum(0, &[0x00, 0x01, 0xF2, 0x03, 0xF4, 0xF5, 0xF6, 0xF7]),
            !0xDDF2
        );
    }

    // A packet with its checksum in place sums to zero.
    #[test]
    fn built_packets_check() {
        let src = Ip::V4(Ipv4Addr::new(198, 18, 0, 1));
        let dst = Ip::V4(Ipv4Addr::new(198, 18, 0, 100));
        let p = ip_packet(src, dst, PROTO_UDP, &udp(53, 40000, b"answer"));
        assert_eq!(checksum(0, &p[..20]), 0);
        let parsed = parse_ipv4(&p).unwrap();
        assert_eq!(
            checksum(
                pseudo_sum(&src, &dst, PROTO_UDP, parsed.payload.len()),
                parsed.payload
            ),
            0
        );

        let src = Ip::V6(link_local([2, 0x41, 0x48, 0x12, 0, 1]));
        let dst = Ip::V6("ff02::1".parse().unwrap());
        let p = ip_packet(
            src,
            dst,
            PROTO_ICMPV6,
            &icmpv6(134, 0, &[64, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
        );
        let parsed = parse_ipv6(&p).unwrap();
        assert_eq!(
            checksum(
                pseudo_sum(&src, &dst, PROTO_ICMPV6, parsed.payload.len()),
                parsed.payload
            ),
            0
        );
        assert_eq!(p[7], 255, "neighbour discovery needs hop limit 255");
    }

    #[test]
    fn resets_follow_rfc_9293() {
        let syn = Tcp {
            src_port: 40000,
            dst_port: 443,
            seq: 1000,
            ack: 0,
            flags: TCP_SYN,
            len: 0,
        };
        let rst = tcp_reset(&syn).unwrap();
        assert_eq!(&rst[0..4], &[0x01, 0xBB, 0x9C, 0x40], "ports swapped");
        assert_eq!(
            u32::from_be_bytes(rst[8..12].try_into().unwrap()),
            1001,
            "acknowledges the SYN"
        );
        assert_eq!(rst[13], TCP_RST | TCP_ACK);
        let ack = Tcp {
            flags: TCP_ACK,
            ack: 77,
            ..syn
        };
        let rst = tcp_reset(&ack).unwrap();
        assert_eq!(u32::from_be_bytes(rst[4..8].try_into().unwrap()), 77);
        assert_eq!(rst[13], TCP_RST);
        assert!(tcp_reset(&Tcp {
            flags: TCP_RST,
            ..ack
        })
        .is_none());
    }

    #[test]
    fn link_local_is_eui_64() {
        assert_eq!(
            link_local([0x02, 0x41, 0x48, 0x12, 0x00, 0x01]),
            "fe80::41:48ff:fe12:1".parse::<Ipv6Addr>().unwrap()
        );
    }

    // The hop-by-hop header an MLD report carries is walked to reach ICMPv6.
    #[test]
    fn extension_headers_are_walked() {
        let mut p = vec![0x60, 0, 0, 0, 0, 16, 0, 1];
        p.extend_from_slice(&[0; 32]);
        p.extend_from_slice(&[PROTO_ICMPV6, 0, 5, 2, 0, 0, 1, 0]);
        p.extend_from_slice(&[143, 0, 0, 0, 0, 0, 0, 0]);
        let parsed = parse_ipv6(&p).unwrap();
        assert_eq!(parsed.proto, PROTO_ICMPV6);
        assert_eq!(parsed.payload[0], 143);
    }
}
