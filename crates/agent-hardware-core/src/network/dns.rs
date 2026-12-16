//! DNS (RFC 1035): a query's question, read, and the far side's answer, built. The far side
//! is an authoritative server for its own names and refuses recursion it cannot do, so its
//! answers are short: the question, then the records of the type asked, or a CNAME.

use super::DnsRecord;
use std::net::IpAddr;

pub const PORT: u16 = 53;

pub const TYPE_A: u16 = 1;
pub const TYPE_CNAME: u16 = 5;
pub const TYPE_AAAA: u16 = 28;
pub const TYPE_ANY: u16 = 255;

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
    /// The largest UDP answer the host takes: the size its EDNS0 OPT record offers (RFC 6891
    /// §6.2.3), and 512 bytes without one (RFC 1035 §4.2.1).
    pub udp_size: u16,
}

/// The largest UDP answer for a query that offers no larger one (RFC 1035 §4.2.1).
pub const UDP_SIZE: u16 = 512;
/// The OPT pseudo-record's type (RFC 6891 §6.1.2).
const OPT: u16 = 41;

/// The name of a record type, for the agent to read.
pub fn type_name(qtype: u16) -> String {
    match qtype {
        TYPE_A => "A".into(),
        2 => "NS".into(),
        TYPE_CNAME => "CNAME".into(),
        6 => "SOA".into(),
        12 => "PTR".into(),
        15 => "MX".into(),
        16 => "TXT".into(),
        TYPE_AAAA => "AAAA".into(),
        33 => "SRV".into(),
        65 => "HTTPS".into(),
        TYPE_ANY => "ANY".into(),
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
    // A query's OPT record is its only additional one, right after the question, with the
    // root's empty name and the size it takes as its class; a size under 512 means 512.
    let counts = |i: usize| u16::from_be_bytes([data[i], data[i + 1]]);
    let opt = (counts(6) == 0 && counts(8) == 0 && counts(10) == 1)
        .then(|| data.get(at + 4..at + 9))
        .flatten()
        .filter(|rr| rr[0] == 0 && u16::from_be_bytes([rr[1], rr[2]]) == OPT)
        .map(|rr| u16::from_be_bytes([rr[3], rr[4]]).max(UDP_SIZE));
    Some(Query {
        id: u16::from_be_bytes([data[0], data[1]]),
        flags,
        name: labels.join("."),
        qtype: u16::from_be_bytes([fixed[0], fixed[1]]),
        qclass: u16::from_be_bytes([fixed[2], fixed[3]]),
        question: data[12..at + 4].to_vec(),
        udp_size: opt.unwrap_or(UDP_SIZE),
    })
}

/// A name in DNS wire form: length-prefixed labels and the root's empty one.
pub fn encode_name(name: &str) -> Vec<u8> {
    let mut d = Vec::with_capacity(name.len() + 2);
    for label in name
        .trim_end_matches('.')
        .split('.')
        .filter(|l| !l.is_empty())
    {
        d.push(label.len().min(63) as u8);
        d.extend_from_slice(&label.as_bytes()[..label.len().min(63)]);
    }
    d.push(0);
    d
}

/// Which of a name's records answer a query of type `qtype`: those of its type (all of them
/// for ANY), or the name's CNAME, which answers every type (RFC 1034 §3.6.2).
pub fn select(records: &[DnsRecord], qtype: u16) -> Vec<&DnsRecord> {
    if let Some(cname) = records.iter().find(|r| matches!(r, DnsRecord::Cname(_))) {
        return vec![cname];
    }
    records
        .iter()
        .filter(|r| qtype == TYPE_ANY || r.qtype() == qtype)
        .collect()
}

/// The answer to `query`: `rcode`, and `records` as given, each owned by the question's name
/// or by the name beside it (a CNAME's target). Authoritative (AA) unless refused, recursion
/// available (RA) as a home router's forwarder says, and the client's recursion-desired bit
/// echoed (RFC 1035 §4.1.1).
pub fn answer(query: &Query, rcode: u8, records: &[(Option<&str>, &DnsRecord)]) -> Vec<u8> {
    let authoritative = if rcode == REFUSED { 0 } else { 0x0400 };
    let flags = 0x8000 | authoritative | (query.flags & 0x0100) | 0x0080 | rcode as u16;
    let mut d = Vec::with_capacity(12 + query.question.len() + records.len() * 28);
    d.extend_from_slice(&query.id.to_be_bytes());
    d.extend_from_slice(&flags.to_be_bytes());
    d.extend_from_slice(&1u16.to_be_bytes());
    d.extend_from_slice(&(records.len() as u16).to_be_bytes());
    d.extend_from_slice(&[0, 0, 0, 0]);
    d.extend_from_slice(&query.question);
    for (owner, record) in records {
        match owner {
            Some(name) => d.extend_from_slice(&encode_name(name)),
            // A pointer to the question's name, at offset 12 (RFC 1035 §4.1.4).
            None => d.extend_from_slice(&[0xC0, 12]),
        }
        let data = rdata(record);
        d.extend_from_slice(&record.qtype().to_be_bytes());
        d.extend_from_slice(&1u16.to_be_bytes());
        d.extend_from_slice(&TTL.to_be_bytes());
        d.extend_from_slice(&(data.len() as u16).to_be_bytes());
        d.extend_from_slice(&data);
    }
    d
}

/// A record's data (RFC 1035 §3.3 and §3.4.1, RFC 3596 for AAAA, RFC 2782 for SRV). Names
/// in it are not compressed: SRV's must not be, and the others' need not be.
fn rdata(record: &DnsRecord) -> Vec<u8> {
    match record {
        DnsRecord::Address(IpAddr::V4(a)) => a.octets().to_vec(),
        DnsRecord::Address(IpAddr::V6(a)) => a.octets().to_vec(),
        DnsRecord::Cname(target) => encode_name(target),
        // Character-strings of at most 255 bytes each, one after another.
        DnsRecord::Txt(text) if text.is_empty() => vec![0],
        DnsRecord::Txt(text) => text
            .as_bytes()
            .chunks(255)
            .flat_map(|c| std::iter::once(c.len() as u8).chain(c.iter().copied()))
            .collect(),
        DnsRecord::Mx {
            preference,
            exchange,
        } => [preference.to_be_bytes().as_slice(), &encode_name(exchange)].concat(),
        DnsRecord::Srv {
            priority,
            weight,
            port,
            target,
        } => [
            priority.to_be_bytes().as_slice(),
            &weight.to_be_bytes(),
            &port.to_be_bytes(),
            &encode_name(target),
        ]
        .concat(),
    }
}

/// An answer too large for a UDP datagram on the link, cut down as RFC 1035 §4.2.1 says: its
/// header with TC set, the question, and no records, so the host asks again over TCP.
pub fn truncated(query: &Query, answer: &[u8]) -> Vec<u8> {
    let flags = answer
        .get(2..4)
        .map_or(0x8000, |f| u16::from_be_bytes([f[0], f[1]]))
        | 0x0200;
    let mut d = Vec::with_capacity(12 + query.question.len());
    d.extend_from_slice(&query.id.to_be_bytes());
    d.extend_from_slice(&flags.to_be_bytes());
    d.extend_from_slice(&[0, 1, 0, 0, 0, 0, 0, 0]);
    d.extend_from_slice(&query.question);
    d
}

/// What a relayed answer says, for the query log: its rcode and the addresses of its A and
/// AAAA records. None for a message that is not an answer.
pub fn read_answer(data: &[u8]) -> Option<(u8, Vec<IpAddr>)> {
    if data.len() < 12 || data[2] & 0x80 == 0 {
        return None;
    }
    let rcode = data[3] & 0x0F;
    let questions = u16::from_be_bytes([data[4], data[5]]);
    let answers = u16::from_be_bytes([data[6], data[7]]);
    // A name: labels ending in the root's, or in a pointer (RFC 1035 §4.1.4).
    let skip_name = |mut at: usize| -> Option<usize> {
        loop {
            let len = *data.get(at)? as usize;
            if len & 0xC0 == 0xC0 {
                return Some(at + 2);
            }
            at += 1 + len;
            if len == 0 {
                return Some(at);
            }
        }
    };
    let mut at = 12;
    for _ in 0..questions {
        at = skip_name(at)? + 4;
    }
    let mut addresses = Vec::new();
    for _ in 0..answers {
        at = skip_name(at)?;
        let fixed = data.get(at..at + 10)?;
        let kind = u16::from_be_bytes([fixed[0], fixed[1]]);
        let len = u16::from_be_bytes([fixed[8], fixed[9]]) as usize;
        let rdata = data.get(at + 10..at + 10 + len)?;
        match (kind, rdata.len()) {
            (TYPE_A, 4) => addresses.push(IpAddr::from(
                <[u8; 4]>::try_from(rdata).expect("four bytes"),
            )),
            (TYPE_AAAA, 16) => addresses.push(IpAddr::from(
                <[u8; 16]>::try_from(rdata).expect("sixteen bytes"),
            )),
            _ => {}
        }
        at += 10 + len;
    }
    Some((rcode, addresses))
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

    /// `query` with an EDNS0 OPT record offering `size` bytes (RFC 6891 §6.1.2).
    pub(crate) fn query_edns(name: &str, qtype: u16, size: u16) -> Vec<u8> {
        let mut d = query(name, qtype);
        d[11] = 1;
        d.extend_from_slice(&[0, 0, 41]);
        d.extend_from_slice(&size.to_be_bytes());
        d.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
        d
    }

    #[test]
    fn a_query_says_how_large_an_answer_it_takes() {
        assert_eq!(parse(&query("example.com", TYPE_A)).unwrap().udp_size, 512);
        assert_eq!(
            parse(&query_edns("example.com", TYPE_A, 1232))
                .unwrap()
                .udp_size,
            1232
        );
        assert_eq!(
            parse(&query_edns("example.com", TYPE_A, 100))
                .unwrap()
                .udp_size,
            512,
            "under 512 means 512"
        );
    }

    #[test]
    fn reads_a_relayed_answer() {
        let q = parse(&query("example.com", TYPE_A)).unwrap();
        let a = DnsRecord::Address("93.184.215.14".parse().unwrap());
        let aaaa = DnsRecord::Address("2606:2800::1".parse().unwrap());
        let a = answer(&q, NOERROR, &[(None, &a), (None, &aaaa)]);
        assert_eq!(
            read_answer(&a),
            Some((
                NOERROR,
                vec![
                    "93.184.215.14".parse().unwrap(),
                    "2606:2800::1".parse().unwrap()
                ]
            ))
        );
        assert_eq!(
            read_answer(&answer(&q, NXDOMAIN, &[])),
            Some((NXDOMAIN, vec![]))
        );
        assert_eq!(read_answer(&query("example.com", TYPE_A)), None, "a query");
    }

    #[test]
    fn answers_only_the_type_asked() {
        let q = parse(&query("API.example.com", TYPE_A)).unwrap();
        assert_eq!(q.name, "api.example.com");
        let records = [
            DnsRecord::Address("198.18.0.10".parse().unwrap()),
            DnsRecord::Address("fd00::10".parse().unwrap()),
        ];
        let picked = select(&records, q.qtype);
        let a = answer(
            &q,
            NOERROR,
            &picked.iter().map(|r| (None, *r)).collect::<Vec<_>>(),
        );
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
