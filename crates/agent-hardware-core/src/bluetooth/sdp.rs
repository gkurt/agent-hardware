//! A Classic peripheral's SDP server (Bluetooth Core 5.4, Vol 3 Part B): its service records,
//! and the three searches a client makes of them. A host learns from it which profiles the
//! device has and on which RFCOMM channel or L2CAP PSM to reach each.
//!
//! SDP is big-endian, unlike the rest of Bluetooth (§4.1).

use super::gatt::Uuid;

/// The Bluetooth Base UUID's last 96 bits (§2.5.1): a 16-bit UUID `xxxx` is
/// `0000xxxx-0000-1000-8000-00805F9B34FB`.
const BASE_UUID: [u8; 12] = [
    0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0x80, 0x5F, 0x9B, 0x34, 0xFB,
];

/// PDU IDs (§4.2).
const ERROR_RESPONSE: u8 = 0x01;
const SERVICE_SEARCH_REQUEST: u8 = 0x02;
const SERVICE_SEARCH_RESPONSE: u8 = 0x03;
const SERVICE_ATTRIBUTE_REQUEST: u8 = 0x04;
const SERVICE_ATTRIBUTE_RESPONSE: u8 = 0x05;
const SERVICE_SEARCH_ATTRIBUTE_REQUEST: u8 = 0x06;
const SERVICE_SEARCH_ATTRIBUTE_RESPONSE: u8 = 0x07;

/// Error codes (§4.4.1).
const INVALID_RECORD_HANDLE: u16 = 0x0002;
const INVALID_SYNTAX: u16 = 0x0003;
const INVALID_CONTINUATION: u16 = 0x0005;

/// Universal attribute IDs (§5.1).
pub const RECORD_HANDLE: u16 = 0x0000;
pub const SERVICE_CLASSES: u16 = 0x0001;
pub const PROTOCOLS: u16 = 0x0004;
pub const BROWSE_GROUPS: u16 = 0x0005;
pub const LANGUAGES: u16 = 0x0006;
pub const PROFILES: u16 = 0x0009;
/// A profile's supported features, as its record gives them (A2DP §5.3, AVRCP §8).
pub const SUPPORTED_FEATURES: u16 = 0x0311;
/// The service name, at the primary language's base 0x0100 (§5.1.16).
pub const SERVICE_NAME: u16 = 0x0100;

/// Protocol and class UUIDs (Assigned Numbers §3.1, §3.3).
pub const L2CAP_UUID: u16 = 0x0100;
pub const RFCOMM_UUID: u16 = 0x0003;
pub const PUBLIC_BROWSE_ROOT: u16 = 0x1002;
pub const SERIAL_PORT: u16 = 0x1101;
pub const AVCTP_UUID: u16 = 0x0017;
pub const AVDTP_UUID: u16 = 0x0019;
pub const AV_REMOTE_TARGET: u16 = 0x110C;
pub const AUDIO_SINK: u16 = 0x110B;
pub const ADVANCED_AUDIO: u16 = 0x110D;
pub const AV_REMOTE: u16 = 0x110E;
pub const AV_REMOTE_CONTROLLER: u16 = 0x110F;
pub const HANDSFREE: u16 = 0x111E;
pub const GENERIC_AUDIO: u16 = 0x1203;
/// The PSMs these protocols are reached at (Assigned Numbers §2.4).
const PSM_AVCTP: u16 = 0x0017;
const PSM_AVDTP: u16 = 0x0019;

/// The first record handle a server gives out; 0 is the SDP server's own (§5.2).
const FIRST_HANDLE: u32 = 0x0001_0000;

/// The most continuation state a server may send, and what this one sends: the offset into the
/// response, two octets (§4.3).
const MAX_CONTINUATION: usize = 16;

/// A data element (§3): a value with its type and size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Element {
    U8(u8),
    U16(u16),
    U32(u32),
    Uuid16(u16),
    Uuid128([u8; 16]),
    Text(String),
    Sequence(Vec<Element>),
}

impl Element {
    /// Its encoding: a header octet, the type in its top five bits and the size index in the
    /// bottom three (§3.2, §3.3), then a length where the size index asks for one, then the data.
    pub fn encode(&self, out: &mut Vec<u8>) {
        match self {
            Element::U8(v) => out.extend([1 << 3, *v]),
            Element::U16(v) => {
                out.push(1 << 3 | 1);
                out.extend(v.to_be_bytes());
            }
            Element::U32(v) => {
                out.push(1 << 3 | 2);
                out.extend(v.to_be_bytes());
            }
            Element::Uuid16(v) => {
                out.push(3 << 3 | 1);
                out.extend(v.to_be_bytes());
            }
            Element::Uuid128(v) => {
                out.push(3 << 3 | 4);
                out.extend(v);
            }
            Element::Text(s) => sized(4, s.as_bytes(), out),
            Element::Sequence(items) => {
                let mut inner = Vec::new();
                for item in items {
                    item.encode(&mut inner);
                }
                sized(6, &inner, out);
            }
        }
    }

    /// Every UUID it holds, as 128-bit ones: a service search matches a record that holds the
    /// UUID anywhere in its attribute values (§2.5.2).
    fn uuids(&self, out: &mut Vec<[u8; 16]>) {
        match self {
            Element::Uuid16(v) => out.push(uuid128(u32::from(*v))),
            Element::Uuid128(v) => out.push(*v),
            Element::Sequence(items) => items.iter().for_each(|i| i.uuids(out)),
            Element::U8(_) | Element::U16(_) | Element::U32(_) | Element::Text(_) => {}
        }
    }
}

/// A text or sequence element: its type, a one, two or four octet length, and the data.
fn sized(kind: u8, data: &[u8], out: &mut Vec<u8>) {
    match data.len() {
        n if n <= 0xFF => out.extend([kind << 3 | 5, n as u8]),
        n if n <= 0xFFFF => {
            out.push(kind << 3 | 6);
            out.extend((n as u16).to_be_bytes());
        }
        n => {
            out.push(kind << 3 | 7);
            out.extend((n as u32).to_be_bytes());
        }
    }
    out.extend_from_slice(data);
}

/// A 16- or 32-bit UUID as its 128-bit form.
fn uuid128(short: u32) -> [u8; 16] {
    let mut u = [0; 16];
    u[..4].copy_from_slice(&short.to_be_bytes());
    u[4..].copy_from_slice(&BASE_UUID);
    u
}

/// One element decoded from the front of `data`: its type, its value's bytes, and what follows
/// it. `None` if it is cut short.
fn decode(data: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&head, rest) = data.split_first()?;
    let (kind, index) = (head >> 3, head & 7);
    let (len, rest) = match index {
        // Nil has no data, whatever its size index (§3.3).
        _ if kind == 0 => (0, rest),
        0..=4 => (1usize << index, rest),
        5 => (usize::from(*rest.first()?), &rest[1..]),
        6 => (
            usize::from(u16::from_be_bytes(rest.get(..2)?.try_into().ok()?)),
            &rest[2..],
        ),
        _ => (
            u32::from_be_bytes(rest.get(..4)?.try_into().ok()?) as usize,
            &rest[4..],
        ),
    };
    (rest.len() >= len).then(|| (kind, &rest[..len], &rest[len..]))
}

/// What a decoder found, and the bytes after it.
type Parsed<'a, T> = Option<(T, &'a [u8])>;

/// The elements of a sequence, each as its type and value's bytes.
fn sequence(data: &[u8]) -> Parsed<'_, Vec<(u8, &[u8])>> {
    let (kind, mut inner, rest) = decode(data)?;
    if kind != 6 {
        return None;
    }
    let mut items = Vec::new();
    while !inner.is_empty() {
        let (k, value, next) = decode(inner)?;
        items.push((k, value));
        inner = next;
    }
    Some((items, rest))
}

/// A service search pattern: a sequence of 1 to 12 UUIDs (§4.5.1).
fn pattern(data: &[u8]) -> Parsed<'_, Vec<[u8; 16]>> {
    let (items, rest) = sequence(data)?;
    if items.is_empty() || items.len() > 12 {
        return None;
    }
    let uuids = items
        .into_iter()
        .map(|(kind, v)| match (kind, v.len()) {
            (3, 2) => Some(uuid128(u32::from(u16::from_be_bytes([v[0], v[1]])))),
            (3, 4) => Some(uuid128(u32::from_be_bytes(v.try_into().ok()?))),
            (3, 16) => v.try_into().ok(),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    Some((uuids, rest))
}

/// An attribute ID list: a sequence of IDs (16-bit) and ranges (32-bit, the first ID in the top
/// half), in ascending order (§4.6.1). As inclusive ranges.
fn attribute_ids(data: &[u8]) -> Parsed<'_, Vec<(u16, u16)>> {
    let (items, rest) = sequence(data)?;
    if items.is_empty() {
        return None;
    }
    let ranges = items
        .into_iter()
        .map(|(kind, v)| match (kind, v.len()) {
            (1, 2) => {
                let id = u16::from_be_bytes([v[0], v[1]]);
                Some((id, id))
            }
            (1, 4) => Some((
                u16::from_be_bytes([v[0], v[1]]),
                u16::from_be_bytes([v[2], v[3]]),
            )),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    Some((ranges, rest))
}

/// A service record: its attributes, in ascending ID order.
#[derive(Debug, Clone)]
pub struct Record {
    attributes: Vec<(u16, Element)>,
}

impl Record {
    /// A record of these attributes, but for its handle, which the server gives it.
    pub fn new(mut attributes: Vec<(u16, Element)>) -> Self {
        attributes.retain(|(id, _)| *id != RECORD_HANDLE);
        attributes.sort_by_key(|(id, _)| *id);
        Record { attributes }
    }

    /// The Serial Port Profile's record (SPP 1.2 §6.1): reached over RFCOMM `channel`.
    pub fn serial_port(channel: u8, name: &str) -> Self {
        use Element::*;
        Record::new(vec![
            (SERVICE_CLASSES, Sequence(vec![Uuid16(SERIAL_PORT)])),
            (
                PROTOCOLS,
                Sequence(vec![
                    Sequence(vec![Uuid16(L2CAP_UUID)]),
                    Sequence(vec![Uuid16(RFCOMM_UUID), U8(channel)]),
                ]),
            ),
            (BROWSE_GROUPS, Sequence(vec![Uuid16(PUBLIC_BROWSE_ROOT)])),
            // English, UTF-8 (MIBenum 106), attributes from 0x0100 (§5.1.8).
            (
                LANGUAGES,
                Sequence(vec![U16(0x656E), U16(0x006A), U16(0x0100)]),
            ),
            (
                PROFILES,
                Sequence(vec![Sequence(vec![Uuid16(SERIAL_PORT), U16(0x0102)])]),
            ),
            (SERVICE_NAME, Text(name.to_string())),
        ])
    }

    /// The A2DP sink's record (A2DP 1.4 §5.3): AVDTP 1.3 over L2CAP, as headphones (feature
    /// bit 0).
    pub fn audio_sink(name: &str) -> Self {
        use Element::*;
        Record::new(vec![
            (SERVICE_CLASSES, Sequence(vec![Uuid16(AUDIO_SINK)])),
            (
                PROTOCOLS,
                Sequence(vec![
                    Sequence(vec![Uuid16(L2CAP_UUID), U16(PSM_AVDTP)]),
                    Sequence(vec![Uuid16(AVDTP_UUID), U16(0x0103)]),
                ]),
            ),
            (BROWSE_GROUPS, Sequence(vec![Uuid16(PUBLIC_BROWSE_ROOT)])),
            (
                PROFILES,
                Sequence(vec![Sequence(vec![Uuid16(ADVANCED_AUDIO), U16(0x0104)])]),
            ),
            (SERVICE_NAME, Text(name.to_string())),
            (SUPPORTED_FEATURES, U16(0x0001)),
        ])
    }

    /// AVRCP's records (AVRCP 1.6 §8): the controller, which sends the earbuds' buttons
    /// (category 1, feature bit 0), and the target, which keeps their volume (category 2,
    /// bit 1). Both over AVCTP 1.4, AVRCP 1.5: absolute volume, no browsing.
    pub fn av_remote(target: bool) -> Self {
        use Element::*;
        let (classes, features) = if target {
            (vec![Uuid16(AV_REMOTE_TARGET)], 0x0002)
        } else {
            (
                vec![Uuid16(AV_REMOTE), Uuid16(AV_REMOTE_CONTROLLER)],
                0x0001,
            )
        };
        Record::new(vec![
            (SERVICE_CLASSES, Sequence(classes)),
            (
                PROTOCOLS,
                Sequence(vec![
                    Sequence(vec![Uuid16(L2CAP_UUID), U16(PSM_AVCTP)]),
                    Sequence(vec![Uuid16(AVCTP_UUID), U16(0x0104)]),
                ]),
            ),
            (BROWSE_GROUPS, Sequence(vec![Uuid16(PUBLIC_BROWSE_ROOT)])),
            (
                PROFILES,
                Sequence(vec![Sequence(vec![Uuid16(AV_REMOTE), U16(0x0105)])]),
            ),
            (SUPPORTED_FEATURES, U16(features)),
        ])
    }

    /// The Hands-Free unit's record (HFP 1.8 §6.3.2): reached over RFCOMM `channel`, HFP 1.8,
    /// with these features.
    pub fn handsfree(channel: u8, features: u16) -> Self {
        use Element::*;
        Record::new(vec![
            (
                SERVICE_CLASSES,
                Sequence(vec![Uuid16(HANDSFREE), Uuid16(GENERIC_AUDIO)]),
            ),
            (
                PROTOCOLS,
                Sequence(vec![
                    Sequence(vec![Uuid16(L2CAP_UUID)]),
                    Sequence(vec![Uuid16(RFCOMM_UUID), U8(channel)]),
                ]),
            ),
            (BROWSE_GROUPS, Sequence(vec![Uuid16(PUBLIC_BROWSE_ROOT)])),
            (
                PROFILES,
                Sequence(vec![Sequence(vec![Uuid16(HANDSFREE), U16(0x0108)])]),
            ),
            (SERVICE_NAME, Text("Hands-Free unit".to_string())),
            (SUPPORTED_FEATURES, U16(features)),
        ])
    }

    /// A vendor's service, of this class, reached over L2CAP at `psm`.
    pub fn vendor(class: [u8; 16], psm: u16) -> Self {
        use Element::*;
        Record::new(vec![
            (SERVICE_CLASSES, Sequence(vec![Uuid128(class)])),
            (
                PROTOCOLS,
                Sequence(vec![Sequence(vec![Uuid16(L2CAP_UUID), U16(psm)])]),
            ),
            (BROWSE_GROUPS, Sequence(vec![Uuid16(PUBLIC_BROWSE_ROOT)])),
        ])
    }

    /// A vendor's service class, if it is one.
    pub fn vendor_class(&self) -> Option<Uuid> {
        let Some((_, Element::Sequence(items))) = self
            .attributes
            .iter()
            .find(|(id, _)| *id == SERVICE_CLASSES)
        else {
            return None;
        };
        items.iter().find_map(|e| {
            if let Element::Uuid128(u) = e {
                Some(Uuid::from_be_bytes(*u))
            } else {
                None
            }
        })
    }

    /// The 16-bit service class UUIDs it lists, for a device's EIR.
    pub fn classes(&self) -> Vec<u16> {
        let Some((_, Element::Sequence(items))) = self
            .attributes
            .iter()
            .find(|(id, _)| *id == SERVICE_CLASSES)
        else {
            return Vec::new();
        };
        items
            .iter()
            .filter_map(|e| {
                if let Element::Uuid16(u) = e {
                    Some(*u)
                } else {
                    None
                }
            })
            .collect()
    }
}

/// The server: its records, and what clients have searched for.
#[derive(Debug, Clone)]
pub struct SdpServer {
    records: Vec<Record>,
    /// Requests answered, for `observed`.
    pub requests: u32,
}

impl SdpServer {
    pub fn new(records: Vec<Record>) -> Self {
        SdpServer {
            records,
            requests: 0,
        }
    }

    pub fn records(&self) -> &[Record] {
        &self.records
    }

    /// One request PDU from a client, at most `mtu` octets of answer: its response PDU.
    pub fn receive(&mut self, pdu: &[u8], mtu: u16) -> Vec<u8> {
        self.requests += 1;
        let Some(&[id, t0, t1, l0, l1]) = pdu.first_chunk::<5>() else {
            return error([0, 0], INVALID_SYNTAX);
        };
        let transaction = [t0, t1];
        let params = &pdu[5..];
        if params.len() != usize::from(u16::from_be_bytes([l0, l1])) {
            return error(transaction, INVALID_SYNTAX);
        }
        let answer = match id {
            SERVICE_SEARCH_REQUEST => self.service_search(params, mtu),
            SERVICE_ATTRIBUTE_REQUEST => self.service_attribute(params, mtu),
            SERVICE_SEARCH_ATTRIBUTE_REQUEST => self.service_search_attribute(params, mtu),
            _ => Err(INVALID_SYNTAX),
        };
        match answer {
            Ok((response, body)) => pdu_of(response, transaction, &body),
            Err(code) => error(transaction, code),
        }
    }

    /// The handles of the records that hold every UUID of `pattern`.
    fn matching(&self, pattern: &[[u8; 16]]) -> Vec<u32> {
        (FIRST_HANDLE..)
            .zip(&self.records)
            .filter(|(_, r)| {
                let mut held = Vec::new();
                r.attributes.iter().for_each(|(_, e)| e.uuids(&mut held));
                pattern.iter().all(|u| held.contains(u))
            })
            .map(|(h, _)| h)
            .collect()
    }

    /// ServiceSearchRequest (§4.5): the matching records' handles, at most the count asked
    /// for. Continuation counts handles already sent.
    fn service_search(&self, p: &[u8], mtu: u16) -> Result<(u8, Vec<u8>), u16> {
        let (uuids, rest) = pattern(p).ok_or(INVALID_SYNTAX)?;
        let (&[m0, m1], rest) = rest.split_first_chunk::<2>().ok_or(INVALID_SYNTAX)?;
        let mut handles = self.matching(&uuids);
        handles.truncate(usize::from(u16::from_be_bytes([m0, m1])));
        let from = continuation(rest)?;
        if from > handles.len() {
            return Err(INVALID_CONTINUATION);
        }
        // Header 5, counts 4, continuation 3 at most.
        let room = (usize::from(mtu).saturating_sub(12) / 4).max(1);
        let part = &handles[from..handles.len().min(from + room)];
        let mut body = (handles.len() as u16).to_be_bytes().to_vec();
        body.extend((part.len() as u16).to_be_bytes());
        part.iter().for_each(|h| body.extend(h.to_be_bytes()));
        push_continuation(&mut body, from + part.len(), handles.len());
        Ok((SERVICE_SEARCH_RESPONSE, body))
    }

    /// ServiceAttributeRequest (§4.6): one record's attributes, as an attribute list.
    fn service_attribute(&self, p: &[u8], mtu: u16) -> Result<(u8, Vec<u8>), u16> {
        let (&[h0, h1, h2, h3, m0, m1], rest) = p.split_first_chunk::<6>().ok_or(INVALID_SYNTAX)?;
        let handle = u32::from_be_bytes([h0, h1, h2, h3]);
        let index = handle
            .checked_sub(FIRST_HANDLE)
            .map(|i| i as usize)
            .filter(|&i| i < self.records.len())
            .ok_or(INVALID_RECORD_HANDLE)?;
        let (ranges, rest) = attribute_ids(rest).ok_or(INVALID_SYNTAX)?;
        let mut list = Vec::new();
        self.attribute_list(index, &ranges).encode(&mut list);
        partial(
            SERVICE_ATTRIBUTE_RESPONSE,
            &list,
            u16::from_be_bytes([m0, m1]),
            mtu,
            rest,
        )
    }

    /// ServiceSearchAttributeRequest (§4.7): the attributes of every matching record, as a
    /// sequence of attribute lists.
    fn service_search_attribute(&self, p: &[u8], mtu: u16) -> Result<(u8, Vec<u8>), u16> {
        let (uuids, rest) = pattern(p).ok_or(INVALID_SYNTAX)?;
        let (&[m0, m1], rest) = rest.split_first_chunk::<2>().ok_or(INVALID_SYNTAX)?;
        let (ranges, rest) = attribute_ids(rest).ok_or(INVALID_SYNTAX)?;
        let lists = self
            .matching(&uuids)
            .into_iter()
            .map(|h| self.attribute_list((h - FIRST_HANDLE) as usize, &ranges))
            .collect();
        let mut out = Vec::new();
        Element::Sequence(lists).encode(&mut out);
        partial(
            SERVICE_SEARCH_ATTRIBUTE_RESPONSE,
            &out,
            u16::from_be_bytes([m0, m1]),
            mtu,
            rest,
        )
    }

    /// A record's attributes in `ranges`, as an attribute list: a sequence of ID and value
    /// pairs, in ascending ID order (§4.6.2). The handle is attribute 0.
    fn attribute_list(&self, index: usize, ranges: &[(u16, u16)]) -> Element {
        let wanted = |id: u16| ranges.iter().any(|&(lo, hi)| (lo..=hi).contains(&id));
        let handle = (RECORD_HANDLE, Element::U32(FIRST_HANDLE + index as u32));
        let items = std::iter::once(&handle)
            .chain(&self.records[index].attributes)
            .filter(|(id, _)| wanted(*id))
            .flat_map(|(id, e)| [Element::U16(*id), e.clone()])
            .collect();
        Element::Sequence(items)
    }
}

/// A response whose attribute data may take several PDUs: the part from the continuation's
/// offset, at most `max` octets and what fits `mtu`, then its byte count and the next
/// continuation (§4.6.2).
fn partial(
    response: u8,
    data: &[u8],
    max: u16,
    mtu: u16,
    rest: &[u8],
) -> Result<(u8, Vec<u8>), u16> {
    if max < 7 {
        return Err(INVALID_SYNTAX);
    }
    let from = continuation(rest)?;
    if from > data.len() {
        return Err(INVALID_CONTINUATION);
    }
    // Header 5, byte count 2, continuation 3 at most.
    let room = usize::from(max)
        .min(usize::from(mtu).saturating_sub(10))
        .max(1);
    let part = &data[from..data.len().min(from + room)];
    let mut body = (part.len() as u16).to_be_bytes().to_vec();
    body.extend_from_slice(part);
    push_continuation(&mut body, from + part.len(), data.len());
    Ok((response, body))
}

/// The offset a request's continuation state carries: none is 0, and this server's is two
/// octets (§4.3).
fn continuation(rest: &[u8]) -> Result<usize, u16> {
    match rest {
        [0] => Ok(0),
        [2, a, b] => Ok(usize::from(u16::from_be_bytes([*a, *b]))),
        [n, ..] if usize::from(*n) <= MAX_CONTINUATION => Err(INVALID_CONTINUATION),
        _ => Err(INVALID_SYNTAX),
    }
}

/// Continuation state for what is left after `sent` of `total`: none, or the offset.
fn push_continuation(body: &mut Vec<u8>, sent: usize, total: usize) {
    if sent >= total {
        body.push(0);
    } else {
        body.push(2);
        body.extend((sent as u16).to_be_bytes());
    }
}

fn pdu_of(id: u8, transaction: [u8; 2], body: &[u8]) -> Vec<u8> {
    let mut out = vec![id, transaction[0], transaction[1]];
    out.extend((body.len() as u16).to_be_bytes());
    out.extend_from_slice(body);
    out
}

fn error(transaction: [u8; 2], code: u16) -> Vec<u8> {
    pdu_of(ERROR_RESPONSE, transaction, &code.to_be_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server() -> SdpServer {
        SdpServer::new(vec![Record::serial_port(1, "Serial Port")])
    }

    fn request(id: u8, body: &[u8]) -> Vec<u8> {
        pdu_of(id, [0x12, 0x34], body)
    }

    #[test]
    fn elements_encode_as_the_spec_shows() {
        let mut out = Vec::new();
        Element::Sequence(vec![Element::Uuid16(0x1101), Element::U8(1)]).encode(&mut out);
        assert_eq!(out, [0x35, 0x05, 0x19, 0x11, 0x01, 0x08, 0x01]);
    }

    #[test]
    fn a_search_finds_the_serial_port_by_its_class_or_its_protocol() {
        let mut s = server();
        // Pattern {0x1101}, at most 10 records, no continuation.
        let r = s.receive(
            &request(
                SERVICE_SEARCH_REQUEST,
                &[0x35, 0x03, 0x19, 0x11, 0x01, 0x00, 0x0A, 0x00],
            ),
            672,
        );
        assert_eq!(
            r,
            [
                SERVICE_SEARCH_RESPONSE,
                0x12,
                0x34,
                0x00,
                0x09,
                0x00,
                0x01,
                0x00,
                0x01,
                0x00,
                0x01,
                0x00,
                0x00,
                0x00
            ]
        );
        // L2CAP is in its protocol list; A2DP's class is not anywhere.
        let r = s.receive(
            &request(
                SERVICE_SEARCH_REQUEST,
                &[0x35, 0x03, 0x19, 0x01, 0x00, 0x00, 0x0A, 0x00],
            ),
            672,
        );
        assert_eq!(&r[5..9], [0, 1, 0, 1]);
        let r = s.receive(
            &request(
                SERVICE_SEARCH_REQUEST,
                &[0x35, 0x03, 0x19, 0x11, 0x0B, 0x00, 0x0A, 0x00],
            ),
            672,
        );
        assert_eq!(&r[5..9], [0, 0, 0, 0]);
    }

    #[test]
    fn a_search_attribute_request_gives_the_protocol_list() {
        let mut s = server();
        // Pattern {RFCOMM}, 0xFFFF octets, the whole ID range.
        let r = s.receive(
            &request(
                SERVICE_SEARCH_ATTRIBUTE_REQUEST,
                &[
                    0x35, 0x03, 0x19, 0x00, 0x03, 0xFF, 0xFF, 0x35, 0x05, 0x0A, 0x00, 0x00, 0xFF,
                    0xFF, 0x00,
                ],
            ),
            672,
        );
        assert_eq!(r[0], SERVICE_SEARCH_ATTRIBUTE_RESPONSE);
        let count = usize::from(u16::from_be_bytes([r[5], r[6]]));
        let lists = &r[7..7 + count];
        assert_eq!(r[7 + count], 0, "no continuation");
        // ProtocolDescriptorList: {{L2CAP}, {RFCOMM, 1}}.
        let protocols = [
            0x09, 0x00, 0x04, 0x35, 0x0C, 0x35, 0x03, 0x19, 0x01, 0x00, 0x35, 0x05, 0x19, 0x00,
            0x03, 0x08, 0x01,
        ];
        assert!(lists.windows(protocols.len()).any(|w| w == protocols));
        assert!(lists.windows(11).any(|w| w == b"Serial Port"));
    }

    #[test]
    fn a_long_answer_continues_across_requests() {
        let mut s = server();
        let ask = |cont: &[u8]| {
            let mut body = vec![
                0x35, 0x03, 0x19, 0x11, 0x01, 0x00, 0x10, 0x35, 0x05, 0x0A, 0x00, 0x00, 0xFF, 0xFF,
            ];
            body.extend_from_slice(cont);
            request(SERVICE_SEARCH_ATTRIBUTE_REQUEST, &body)
        };
        let mut whole = Vec::new();
        let mut cont = vec![0];
        loop {
            let r = s.receive(&ask(&cont), 672);
            let count = usize::from(u16::from_be_bytes([r[5], r[6]]));
            assert!(count <= 16);
            whole.extend_from_slice(&r[7..7 + count]);
            cont = r[7 + count..].to_vec();
            if cont == [0] {
                break;
            }
        }
        let mut once = Vec::new();
        Element::Sequence(vec![s.attribute_list(0, &[(0, 0xFFFF)])]).encode(&mut once);
        assert_eq!(whole, once);
    }

    #[test]
    fn a_bad_handle_or_syntax_is_an_error_response() {
        let mut s = server();
        let r = s.receive(
            &request(
                SERVICE_ATTRIBUTE_REQUEST,
                &[0, 0, 0, 9, 0xFF, 0xFF, 0x35, 0x03, 0x09, 0x00, 0x01, 0x00],
            ),
            672,
        );
        assert_eq!(r, [ERROR_RESPONSE, 0x12, 0x34, 0, 2, 0, 2]);
        let r = s.receive(
            &request(
                SERVICE_SEARCH_REQUEST,
                &[0x19, 0x11, 0x01, 0x00, 0x0A, 0x00],
            ),
            672,
        );
        assert_eq!(&r[5..], [0, 3]);
    }
}
