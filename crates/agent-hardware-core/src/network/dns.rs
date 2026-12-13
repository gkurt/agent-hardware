//! DNS over UDP (RFC 1035): a query's question, read, and the far side's answer, built. The
//! far side is an authoritative server for its own names and refuses recursion it cannot do,
//! so its answers are short: the question, then A or AAAA records.

use std::net::IpAddr;

pub const PORT: u16 = 53;

pub const TYPE_A: u16 = 1;
pub const TYPE_AAAA: u16 = 28;

pub const NOERROR: u8 = 0;
pub const SERVFAIL: u8 = 2;
pub const NXDOMAIN: u8 = 3;
/// Not this server's to answer (RFC 1035 §4.1.1): what a name outside the network gets where
/// the network is not the host's only DNS, so no host takes it as the name's absence.
pub const REFUSED: u8 = 5;

/// How long a host may keep an answer. Short, so a rule the agent changes takes effect soon.
const TTL: u32 = 5;

/// A query's one question.
#[derive(Debug, Clone, PartialEq)]
pub struct Query {
    pub id: u16,
    pub flags: u16,
    /// Lower case, without the root's trailing dot.
    pub name: String,
    pub qtype: u16,
    pub qclass: u16,
    /// The question's bytes as they came, which the answer repeats.
    pub question: Vec<u8>,
}

/// The name of a record type, for the agent to read.
pub fn type_name(qtype: u16) -> String {
    match qtype {
        TYPE_A => "A".into(),
        2 => "NS".into(),
        5 => "CNAME".into(),
        6 => "SOA".into(),
        12 => "PTR".into(),
        15 => "MX".into(),
        16 => "TXT".into(),
        TYPE_AAAA => "AAAA".into(),
        33 => "SRV".into(),
        65 => "HTTPS".into(),
        255 => "ANY".into(),
        other => format!("TYPE{other}"),
    }
}

pub fn parse(data: &[u8]) -> Option<Query> {
    if data.len() < 12 {
        return None;
    }
    let flags = u16::from_be_bytes([data[2], data[3]]);
    // A response (QR set) is not a query; and a query has exactly one question in practice.
    if flags & 0x8000 != 0 || u16::from_be_bytes([data[4], data[5]]) != 1 {
        return None;
    }
    let mut labels = Vec::new();
    let mut at = 12;
    loop {
        let len = *data.get(at)? as usize;
        at += 1;
        if len == 0 {
            break;
        }
        // A question's name is never compressed: nothing comes before it to point at.
        if len > 63 {
            return None;
        }
        labels.push(String::from_utf8_lossy(data.get(at..at + len)?).to_ascii_lowercase());
        at += len;
    }
    let fixed = data.get(at..at + 4)?;
    Some(Query {
        id: u16::from_be_bytes([data[0], data[1]]),
        flags,
        name: labels.join("."),
        qtype: u16::from_be_bytes([fixed[0], fixed[1]]),
        qclass: u16::from_be_bytes([fixed[2], fixed[3]]),
        question: data[12..at + 4].to_vec(),
    })
}

/// A name in DNS wire form: length-prefixed labels and the root's empty one.
pub fn encode_name(name: &str) -> Vec<u8> {
    let mut d = Vec::with_capacity(name.len() + 2);
    for label in name.trim_end_matches('.').split('.').filter(|l| !l.is_empty()) {
        d.push(label.len().min(63) as u8);
        d.extend_from_slice(&label.as_bytes()[..label.len().min(63)]);
    }
    d.push(0);
    d
}

/// The answer to `query`: `rcode`, and a record for each address of the type it asked for.
/// Authoritative (AA) unless refused, recursion available (RA) as a home router's forwarder
/// says, and the client's recursion-desired bit echoed (RFC 1035 §4.1.1).
pub fn answer(query: &Query, rcode: u8, addresses: &[IpAddr]) -> Vec<u8> {
    let records: Vec<&IpAddr> = addresses
        .iter()
        .filter(|a| matches!((a, query.qtype), (IpAddr::V4(_), TYPE_A | 255) | (IpAddr::V6(_), TYPE_AAAA | 255)))
        .collect();
    let authoritative = if rcode == REFUSED { 0 } else { 0x0400 };
    let flags = 0x8000 | authoritative | (query.flags & 0x0100) | 0x0080 | rcode as u16;
    let mut d = Vec::with_capacity(12 + query.question.len() + records.len() * 28);
    d.extend_from_slice(&query.id.to_be_bytes());
    d.extend_from_slice(&flags.to_be_bytes());
    d.extend_from_slice(&1u16.to_be_bytes());
    d.extend_from_slice(&(records.len() as u16).to_be_bytes());
    d.extend_from_slice(&[0, 0, 0, 0]);
    d.extend_from_slice(&query.question);
    for address in records {
        // The name is a pointer to the question's, at offset 12 (RFC 1035 §4.1.4).
        d.extend_from_slice(&[0xC0, 12]);
        let (kind, data) = match address {
            IpAddr::V4(a) => (TYPE_A, a.octets().to_vec()),
            IpAddr::V6(a) => (TYPE_AAAA, a.octets().to_vec()),
        };
        d.extend_from_slice(&kind.to_be_bytes());
        d.extend_from_slice(&1u16.to_be_bytes());
        d.extend_from_slice(&TTL.to_be_bytes());
        d.extend_from_slice(&(data.len() as u16).to_be_bytes());
        d.extend_from_slice(&data);
    }
    d
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn query(name: &str, qtype: u16) -> Vec<u8> {
        let mut d = vec![0xAB, 0xCD, 0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0];
        d.extend_from_slice(&encode_name(name));
        d.extend_from_slice(&qtype.to_be_bytes());
        d.extend_from_slice(&1u16.to_be_bytes());
        d
    }

    #[test]
    fn answers_only_the_type_asked() {
        let q = parse(&query("API.example.com", TYPE_A)).unwrap();
        assert_eq!(q.name, "api.example.com");
        let a = answer(&q, NOERROR, &["198.18.0.10".parse().unwrap(), "fd00::10".parse().unwrap()]);
        assert_eq!(&a[0..2], &[0xAB, 0xCD]);
        assert_eq!(u16::from_be_bytes([a[2], a[3]]) & 0x000F, 0);
        assert_eq!(u16::from_be_bytes([a[6], a[7]]), 1, "one A record, no AAAA");
        assert_eq!(&a[a.len() - 4..], &[198, 18, 0, 10]);
    }

    #[test]
    fn names_encode_as_labels() {
        assert_eq!(encode_name("net1.test"), b"\x04net1\x04test\x00");
        assert_eq!(encode_name("net1.test."), b"\x04net1\x04test\x00");
    }
}
