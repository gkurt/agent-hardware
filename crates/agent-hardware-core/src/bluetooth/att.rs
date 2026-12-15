//! A peripheral's GATT server: its attribute database (Core 5.4, Vol 3 Part G §3) and the
//! attribute protocol a connected host reads and writes it with (Vol 3 Part F).
//!
//! The database is built once, from the peripheral's [`GattSpec`]: Generic Access first, then
//! Generic Attribute, Device Information unless the spec has its own, then the spec's services
//! in order. Handles start at 1 and have no gaps, so the same spec always gets the same
//! handles. A host that remembers them finds them unchanged.

use super::gatt::{GattSpec, Property, Uuid};
use crate::VERSION;
use serde_json::{json, Map, Value};

/// The largest ATT_MTU the server takes (Vol 3 Part F §3.2.8): a PDU of 247 bytes and its
/// 4-byte L2CAP header fill one 251-byte LE data packet.
pub const SERVER_MTU: u16 = 247;
/// ATT_MTU before an Exchange MTU (Vol 3 Part F §3.2.8).
pub const DEFAULT_MTU: u16 = 23;

// Attribute types (Assigned Numbers §3.5, §3.7).
const PRIMARY_SERVICE: u16 = 0x2800;
const SECONDARY_SERVICE: u16 = 0x2801;
const CHARACTERISTIC: u16 = 0x2803;
const CLIENT_CONFIGURATION: u16 = 0x2902;
// Services and characteristics every peripheral has (Assigned Numbers §3.4, §3.8).
const GENERIC_ACCESS: u16 = 0x1800;
const DEVICE_NAME: u16 = 0x2A00;
const APPEARANCE: u16 = 0x2A01;
const GENERIC_ATTRIBUTE: u16 = 0x1801;
const SERVICE_CHANGED: u16 = 0x2A05;
const DEVICE_INFORMATION: u16 = 0x180A;
const MANUFACTURER_NAME: u16 = 0x2A29;
const FIRMWARE_REVISION: u16 = 0x2A26;

// ATT opcodes (Vol 3 Part F §3.4.8).
const ERROR_RSP: u8 = 0x01;
const EXCHANGE_MTU_REQ: u8 = 0x02;
const EXCHANGE_MTU_RSP: u8 = 0x03;
const FIND_INFORMATION_REQ: u8 = 0x04;
const FIND_INFORMATION_RSP: u8 = 0x05;
const FIND_BY_TYPE_VALUE_REQ: u8 = 0x06;
const FIND_BY_TYPE_VALUE_RSP: u8 = 0x07;
const READ_BY_TYPE_REQ: u8 = 0x08;
const READ_BY_TYPE_RSP: u8 = 0x09;
const READ_REQ: u8 = 0x0A;
const READ_RSP: u8 = 0x0B;
const READ_BLOB_REQ: u8 = 0x0C;
const READ_BLOB_RSP: u8 = 0x0D;
const READ_BY_GROUP_TYPE_REQ: u8 = 0x10;
const READ_BY_GROUP_TYPE_RSP: u8 = 0x11;
const WRITE_REQ: u8 = 0x12;
const WRITE_RSP: u8 = 0x13;
const WRITE_CMD: u8 = 0x52;
/// Bit 6 of an opcode marks a command, which gets no response, not even an error (§3.3.1).
const COMMAND_FLAG: u8 = 0x40;

// ATT error codes (Vol 3 Part F §3.4.1.1).
const INVALID_HANDLE: u8 = 0x01;
const READ_NOT_PERMITTED: u8 = 0x02;
const WRITE_NOT_PERMITTED: u8 = 0x03;
const INVALID_PDU: u8 = 0x04;
const REQUEST_NOT_SUPPORTED: u8 = 0x06;
const INVALID_OFFSET: u8 = 0x07;
const ATTRIBUTE_NOT_FOUND: u8 = 0x0A;
const INVALID_VALUE_LENGTH: u8 = 0x0D;
const UNSUPPORTED_GROUP_TYPE: u8 = 0x10;

/// The longest attribute value (Vol 3 Part F §3.2.9).
const MAX_VALUE: usize = 512;

#[derive(Debug, Clone, PartialEq)]
struct Attribute {
    kind: Uuid,
    value: Vec<u8>,
    read: bool,
    write: bool,
    write_command: bool,
    /// A service declaration's last handle, which Read By Group Type and Find By Type Value
    /// report.
    group_end: Option<u16>,
}

/// A characteristic, as `get` shows it and as writes and subscriptions are noted by.
#[derive(Debug, Clone, PartialEq)]
struct Characteristic {
    service: Uuid,
    uuid: Uuid,
    properties: Vec<Property>,
    value_handle: u16,
    /// Its Client Characteristic Configuration descriptor, if it notifies or indicates.
    configuration: Option<u16>,
    /// Whether the host has written its value since it was plugged.
    written: bool,
}

/// The attribute database.
#[derive(Debug, Clone, PartialEq)]
pub struct Database {
    /// Handle n is index n - 1.
    attributes: Vec<Attribute>,
    characteristics: Vec<Characteristic>,
}

/// Properties as the characteristic declaration carries them (Vol 3 Part G §3.3.1.1).
fn property_bits(properties: &[Property]) -> u8 {
    properties.iter().fold(0, |bits, p| {
        bits | match p {
            Property::Read => 0x02,
            Property::WriteWithoutResponse => 0x04,
            Property::Write => 0x08,
            Property::Notify => 0x10,
            Property::Indicate => 0x20,
        }
    })
}

impl Database {
    /// The database of a peripheral called `name`, made from `spec`.
    pub fn new(spec: &GattSpec, name: &str) -> Self {
        let mut db = Database { attributes: Vec::new(), characteristics: Vec::new() };
        let read = [Property::Read];
        db.service(Uuid::from_u16(GENERIC_ACCESS), &[
            (Uuid::from_u16(DEVICE_NAME), &read, name.as_bytes().to_vec()),
            (Uuid::from_u16(APPEARANCE), &read, spec.appearance.to_le_bytes().to_vec()),
        ]);
        // Service Changed: the whole range, though it never changes while plugged (Vol 3 Part
        // G §7.1). A host that subscribes knows to keep its cache.
        db.service(Uuid::from_u16(GENERIC_ATTRIBUTE), &[(Uuid::from_u16(SERVICE_CHANGED), &[Property::Indicate], vec![0x01, 0x00, 0xFF, 0xFF])]);
        if !spec.services.iter().any(|s| s.uuid == Uuid::from_u16(DEVICE_INFORMATION)) {
            db.service(Uuid::from_u16(DEVICE_INFORMATION), &[
                (Uuid::from_u16(MANUFACTURER_NAME), &read, b"agent-hardware".to_vec()),
                (Uuid::from_u16(FIRMWARE_REVISION), &read, VERSION.as_bytes().to_vec()),
            ]);
        }
        for s in &spec.services {
            let characteristics: Vec<(Uuid, &[Property], Vec<u8>)> = s.characteristics.iter().map(|c| (c.uuid, c.properties.as_slice(), c.value.clone())).collect();
            db.service(s.uuid, &characteristics);
        }
        db
    }

    fn push(&mut self, kind: Uuid, value: Vec<u8>, read: bool, write: bool, write_command: bool) -> u16 {
        self.attributes.push(Attribute { kind, value, read, write, write_command, group_end: None });
        self.attributes.len() as u16
    }

    /// A primary service and its characteristics (Vol 3 Part G §3.1, §3.3).
    fn service(&mut self, uuid: Uuid, characteristics: &[(Uuid, &[Property], Vec<u8>)]) {
        let start = self.push(Uuid::from_u16(PRIMARY_SERVICE), uuid.att_bytes(), true, false, false);
        for (c, properties, value) in characteristics {
            let has = |p: Property| properties.contains(&p);
            let value_handle = self.attributes.len() as u16 + 2;
            let mut declaration = vec![property_bits(properties)];
            declaration.extend_from_slice(&value_handle.to_le_bytes());
            declaration.extend(c.att_bytes());
            self.push(Uuid::from_u16(CHARACTERISTIC), declaration, true, false, false);
            self.push(*c, value.clone(), has(Property::Read), has(Property::Write), has(Property::WriteWithoutResponse));
            let configuration = (has(Property::Notify) || has(Property::Indicate))
                .then(|| self.push(Uuid::from_u16(CLIENT_CONFIGURATION), vec![0, 0], true, true, false));
            self.characteristics.push(Characteristic { service: uuid, uuid: *c, properties: properties.to_vec(), value_handle, configuration, written: false });
        }
        let end = self.attributes.len() as u16;
        self.attributes[start as usize - 1].group_end = Some(end);
    }

    fn get(&self, handle: u16) -> Option<&Attribute> {
        self.attributes.get((handle as usize).checked_sub(1)?)
    }

    /// The handles of `start..=end` that exist, with their attributes.
    fn range(&self, start: u16, end: u16) -> impl Iterator<Item = (u16, &Attribute)> {
        let last = end.min(self.attributes.len() as u16);
        (start..=last).filter_map(|h| self.get(h).map(|a| (h, a)))
    }

    /// A new connection starts with no subscriptions: the peripheral does not bond, so it
    /// keeps no host's configuration (Vol 3 Part G §3.3.3.3).
    pub fn disconnected(&mut self) {
        for c in &self.characteristics {
            if let Some(h) = c.configuration {
                self.attributes[h as usize - 1].value = vec![0, 0];
            }
        }
    }

    /// The services and characteristics with their handles, for `get`.
    pub fn layout(&self) -> Value {
        let mut services: Vec<Value> = Vec::new();
        for (h, a) in self.attributes.iter().enumerate() {
            let Some(end) = a.group_end else { continue };
            let start = h as u16 + 1;
            let uuid = Uuid::from_att(&a.value).map(|u| u.to_string()).unwrap_or_default();
            let characteristics: Vec<Value> = self
                .characteristics
                .iter()
                .filter(|c| (start..=end).contains(&c.value_handle))
                .map(|c| json!({ "uuid": c.uuid.to_string(), "handle": c.value_handle, "properties": c.properties.iter().map(|p| p.name()).collect::<Vec<_>>() }))
                .collect();
            services.push(json!({ "uuid": uuid, "handles": [start, end], "characteristics": characteristics }));
        }
        Value::Array(services)
    }

    /// What the host has done with it: the characteristics it subscribed to, and the values
    /// it wrote, by UUID.
    pub fn observed(&self) -> Value {
        let mut subscribed = Map::new();
        let mut written = Map::new();
        for c in &self.characteristics {
            if let Some(h) = c.configuration {
                let bits = self.attributes[h as usize - 1].value.first().copied().unwrap_or(0);
                let how = match (bits & 1 != 0, bits & 2 != 0) {
                    (true, true) => Some("notify+indicate"),
                    (true, false) => Some("notify"),
                    (false, true) => Some("indicate"),
                    (false, false) => None,
                };
                if let Some(how) = how {
                    subscribed.insert(c.uuid.to_string(), json!(how));
                }
            }
            if c.written {
                let value = &self.attributes[c.value_handle as usize - 1].value;
                written.insert(c.uuid.to_string(), json!(value.iter().map(|b| format!("{b:02x}")).collect::<String>()));
            }
        }
        json!({ "subscribed": subscribed, "written": written })
    }

    /// Answer one ATT PDU from the host, over a link whose ATT_MTU is `mtu`. Returns the
    /// response, if the PDU is a request.
    pub fn request(&mut self, pdu: &[u8], mtu: &mut u16) -> Option<Vec<u8>> {
        let (&op, p) = pdu.split_first()?;
        let error = |handle: u16, code: u8| {
            let mut e = vec![ERROR_RSP, op];
            e.extend_from_slice(&handle.to_le_bytes());
            e.push(code);
            Some(e)
        };
        let u16_at = |i: usize| u16::from_le_bytes([p[i], p[i + 1]]);
        let room = *mtu as usize;
        // The start and end of a handle range (§3.4.3.1): a start of 0, or past the end, is an
        // invalid handle.
        let range = |start: u16, end: u16| start != 0 && start <= end;
        match op {
            EXCHANGE_MTU_REQ if p.len() == 2 => {
                *mtu = u16_at(0).clamp(DEFAULT_MTU, SERVER_MTU);
                let mut r = vec![EXCHANGE_MTU_RSP];
                r.extend_from_slice(&SERVER_MTU.to_le_bytes());
                Some(r)
            }
            FIND_INFORMATION_REQ if p.len() == 4 => {
                let (start, end) = (u16_at(0), u16_at(2));
                if !range(start, end) {
                    return error(start, INVALID_HANDLE);
                }
                // Every entry has the first one's format: 16-bit UUIDs (1) or 128-bit (2).
                let mut r = vec![FIND_INFORMATION_RSP, 0];
                for (h, a) in self.range(start, end) {
                    let uuid = a.kind.att_bytes();
                    let format = if uuid.len() == 2 { 1 } else { 2 };
                    if r[1] == 0 {
                        r[1] = format;
                    }
                    if r[1] != format || r.len() + 2 + uuid.len() > room {
                        break;
                    }
                    r.extend_from_slice(&h.to_le_bytes());
                    r.extend(uuid);
                }
                if r[1] == 0 {
                    return error(start, ATTRIBUTE_NOT_FOUND);
                }
                Some(r)
            }
            FIND_BY_TYPE_VALUE_REQ if p.len() >= 6 => {
                let (start, end) = (u16_at(0), u16_at(2));
                if !range(start, end) {
                    return error(start, INVALID_HANDLE);
                }
                let (kind, value) = (Uuid::from_u16(u16_at(4)), &p[6..]);
                let mut r = vec![FIND_BY_TYPE_VALUE_RSP];
                for (h, a) in self.range(start, end).filter(|(_, a)| a.kind == kind && a.value == value) {
                    if r.len() + 4 > room {
                        break;
                    }
                    r.extend_from_slice(&h.to_le_bytes());
                    r.extend_from_slice(&a.group_end.unwrap_or(h).to_le_bytes());
                }
                if r.len() == 1 {
                    return error(start, ATTRIBUTE_NOT_FOUND);
                }
                Some(r)
            }
            READ_BY_TYPE_REQ if p.len() == 6 || p.len() == 20 => {
                let (start, end) = (u16_at(0), u16_at(2));
                if !range(start, end) {
                    return error(start, INVALID_HANDLE);
                }
                let kind = Uuid::from_att(&p[4..])?;
                // Every entry is as long as the first: a handle and the value, cut to what fits
                // (§3.4.4.2).
                let mut r = vec![READ_BY_TYPE_RSP, 0];
                for (h, a) in self.range(start, end).filter(|(_, a)| a.kind == kind) {
                    if !a.read {
                        if r[1] == 0 {
                            return error(h, READ_NOT_PERMITTED);
                        }
                        break;
                    }
                    let len = a.value.len().min(room - 4).min(253);
                    if r[1] == 0 {
                        r[1] = (2 + len) as u8;
                    }
                    if r[1] as usize != 2 + len || r.len() + 2 + len > room {
                        break;
                    }
                    r.extend_from_slice(&h.to_le_bytes());
                    r.extend_from_slice(&a.value[..len]);
                }
                if r[1] == 0 {
                    return error(start, ATTRIBUTE_NOT_FOUND);
                }
                Some(r)
            }
            READ_REQ if p.len() == 2 => {
                let handle = u16_at(0);
                let Some(a) = self.get(handle) else { return error(handle, INVALID_HANDLE) };
                if !a.read {
                    return error(handle, READ_NOT_PERMITTED);
                }
                let mut r = vec![READ_RSP];
                r.extend_from_slice(&a.value[..a.value.len().min(room - 1)]);
                Some(r)
            }
            READ_BLOB_REQ if p.len() == 4 => {
                let (handle, offset) = (u16_at(0), u16_at(2) as usize);
                let Some(a) = self.get(handle) else { return error(handle, INVALID_HANDLE) };
                if !a.read {
                    return error(handle, READ_NOT_PERMITTED);
                }
                if offset > a.value.len() {
                    return error(handle, INVALID_OFFSET);
                }
                let mut r = vec![READ_BLOB_RSP];
                let rest = &a.value[offset..];
                r.extend_from_slice(&rest[..rest.len().min(room - 1)]);
                Some(r)
            }
            READ_BY_GROUP_TYPE_REQ if p.len() == 6 || p.len() == 20 => {
                let (start, end) = (u16_at(0), u16_at(2));
                if !range(start, end) {
                    return error(start, INVALID_HANDLE);
                }
                let kind = Uuid::from_att(&p[4..])?;
                // Services are the only groups (Vol 3 Part G §2.5.3); every one is primary.
                if kind != Uuid::from_u16(PRIMARY_SERVICE) && kind != Uuid::from_u16(SECONDARY_SERVICE) {
                    return error(start, UNSUPPORTED_GROUP_TYPE);
                }
                let mut r = vec![READ_BY_GROUP_TYPE_RSP, 0];
                for (h, a) in self.range(start, end).filter(|(_, a)| a.kind == kind) {
                    let len = a.value.len().min(room - 6).min(251);
                    if r[1] == 0 {
                        r[1] = (4 + len) as u8;
                    }
                    if r[1] as usize != 4 + len || r.len() + 4 + len > room {
                        break;
                    }
                    r.extend_from_slice(&h.to_le_bytes());
                    r.extend_from_slice(&a.group_end.unwrap_or(h).to_le_bytes());
                    r.extend_from_slice(&a.value[..len]);
                }
                if r[1] == 0 {
                    return error(start, ATTRIBUTE_NOT_FOUND);
                }
                Some(r)
            }
            WRITE_REQ | WRITE_CMD if p.len() >= 2 => {
                let handle = u16_at(0);
                let outcome = self.write(handle, &p[2..], op == WRITE_CMD);
                match (op, outcome) {
                    (WRITE_CMD, _) => None,
                    (_, Ok(())) => Some(vec![WRITE_RSP]),
                    (_, Err(code)) => error(handle, code),
                }
            }
            // A command the server does not know gets nothing (§3.3.1), nor does a response
            // or a confirmation: the server sends no requests, so none is expected.
            _ if op & COMMAND_FLAG != 0 => None,
            EXCHANGE_MTU_RSP | FIND_INFORMATION_RSP | FIND_BY_TYPE_VALUE_RSP | READ_BY_TYPE_RSP | READ_RSP | READ_BLOB_RSP | READ_BY_GROUP_TYPE_RSP | WRITE_RSP | ERROR_RSP => None,
            // Handle Value Confirmation: no indication is sent yet.
            0x1E => None,
            EXCHANGE_MTU_REQ | FIND_INFORMATION_REQ | FIND_BY_TYPE_VALUE_REQ | READ_BY_TYPE_REQ | READ_REQ | READ_BLOB_REQ | READ_BY_GROUP_TYPE_REQ | WRITE_REQ => error(0, INVALID_PDU),
            // Read Multiple, Prepare and Execute Write and the rest.
            _ => error(0, REQUEST_NOT_SUPPORTED),
        }
    }

    /// A host's write of `value` to `handle`, with or without a response.
    fn write(&mut self, handle: u16, value: &[u8], command: bool) -> Result<(), u8> {
        let Some(a) = self.get(handle) else { return Err(INVALID_HANDLE) };
        let allowed = if command { a.write_command } else { a.write };
        if !allowed {
            return Err(WRITE_NOT_PERMITTED);
        }
        // A configuration is two octets (Vol 3 Part G §3.3.3.3).
        let configuration = a.kind == Uuid::from_u16(CLIENT_CONFIGURATION);
        if (configuration && value.len() != 2) || value.len() > MAX_VALUE {
            return Err(INVALID_VALUE_LENGTH);
        }
        self.attributes[handle as usize - 1].value = value.to_vec();
        if let Some(c) = self.characteristics.iter_mut().find(|c| c.value_handle == handle) {
            c.written = true;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn heart_rate() -> Database {
        Database::new(&GattSpec::preset("heart-rate").unwrap(), "agent-hardware Heart Rate")
    }

    fn ask(db: &mut Database, pdu: &[u8]) -> Vec<u8> {
        let mut mtu = DEFAULT_MTU;
        db.request(pdu, &mut mtu).expect("a response")
    }

    #[test]
    fn the_layout_is_fixed_by_the_spec() {
        let db = heart_rate();
        // GAP 1-5, GATT 6-9, Device Information 10-14, Heart Rate 15-20.
        let layout = db.layout();
        let handles: Vec<_> = layout.as_array().unwrap().iter().map(|s| (s["uuid"].as_str().unwrap().to_string(), s["handles"].clone())).collect();
        assert_eq!(handles, [
            ("1800".to_string(), json!([1, 5])),
            ("1801".to_string(), json!([6, 9])),
            ("180a".to_string(), json!([10, 14])),
            ("180d".to_string(), json!([15, 20])),
        ]);
        assert_eq!(layout[3]["characteristics"][0], json!({ "uuid": "2a37", "handle": 17, "properties": ["notify"] }));
    }

    #[test]
    fn mtu_is_exchanged() {
        let mut db = heart_rate();
        let mut mtu = DEFAULT_MTU;
        assert_eq!(db.request(&[EXCHANGE_MTU_REQ, 0x00, 0x02], &mut mtu).unwrap(), [EXCHANGE_MTU_RSP, 247, 0]);
        assert_eq!(mtu, SERVER_MTU);
        db.request(&[EXCHANGE_MTU_REQ, 100, 0], &mut mtu);
        assert_eq!(mtu, 100);
    }

    #[test]
    fn primary_services_are_discovered_in_turn() {
        let mut db = heart_rate();
        // 23 bytes hold three 6-byte entries of 16-bit services.
        assert_eq!(ask(&mut db, &[READ_BY_GROUP_TYPE_REQ, 1, 0, 0xFF, 0xFF, 0x00, 0x28]), [
            READ_BY_GROUP_TYPE_RSP, 6, 1, 0, 5, 0, 0x00, 0x18, 6, 0, 9, 0, 0x01, 0x18, 10, 0, 14, 0, 0x0A, 0x18
        ]);
        assert_eq!(ask(&mut db, &[READ_BY_GROUP_TYPE_REQ, 15, 0, 0xFF, 0xFF, 0x00, 0x28]), [READ_BY_GROUP_TYPE_RSP, 6, 15, 0, 20, 0, 0x0D, 0x18]);
        assert_eq!(ask(&mut db, &[READ_BY_GROUP_TYPE_REQ, 21, 0, 0xFF, 0xFF, 0x00, 0x28]), [ERROR_RSP, READ_BY_GROUP_TYPE_REQ, 21, 0, ATTRIBUTE_NOT_FOUND]);
        assert_eq!(ask(&mut db, &[READ_BY_GROUP_TYPE_REQ, 1, 0, 0xFF, 0xFF, 0x03, 0x28])[4], UNSUPPORTED_GROUP_TYPE);
    }

    #[test]
    fn a_service_is_found_by_its_uuid() {
        let mut db = heart_rate();
        assert_eq!(ask(&mut db, &[FIND_BY_TYPE_VALUE_REQ, 1, 0, 0xFF, 0xFF, 0x00, 0x28, 0x0D, 0x18]), [FIND_BY_TYPE_VALUE_RSP, 15, 0, 20, 0]);
    }

    #[test]
    fn characteristics_and_descriptors_are_discovered() {
        let mut db = heart_rate();
        // Heart Rate Measurement: notify, value handle 17, 2a37; then Body Sensor Location.
        assert_eq!(ask(&mut db, &[READ_BY_TYPE_REQ, 15, 0, 20, 0, 0x03, 0x28]), [
            READ_BY_TYPE_RSP, 7, 16, 0, 0x10, 17, 0, 0x37, 0x2A, 19, 0, 0x02, 20, 0, 0x38, 0x2A
        ]);
        assert_eq!(ask(&mut db, &[FIND_INFORMATION_REQ, 18, 0, 18, 0]), [FIND_INFORMATION_RSP, 1, 18, 0, 0x02, 0x29]);
        assert_eq!(ask(&mut db, &[FIND_INFORMATION_REQ, 0, 0, 1, 0]), [ERROR_RSP, FIND_INFORMATION_REQ, 0, 0, INVALID_HANDLE]);
    }

    #[test]
    fn values_are_read_as_permitted() {
        let mut db = heart_rate();
        assert_eq!(ask(&mut db, &[READ_REQ, 3, 0]), [&[READ_RSP][..], b"agent-hardware Heart Rate"[..22].as_ref()].concat(), "cut to ATT_MTU - 1");
        assert_eq!(ask(&mut db, &[READ_BLOB_REQ, 3, 0, 22, 0]), [&[READ_BLOB_RSP][..], b"ate"].concat());
        assert_eq!(ask(&mut db, &[READ_REQ, 20, 0]), [READ_RSP, 0x01]);
        assert_eq!(ask(&mut db, &[READ_REQ, 17, 0]), [ERROR_RSP, READ_REQ, 17, 0, READ_NOT_PERMITTED]);
        assert_eq!(ask(&mut db, &[READ_REQ, 99, 0]), [ERROR_RSP, READ_REQ, 99, 0, INVALID_HANDLE]);
        assert_eq!(ask(&mut db, &[READ_BLOB_REQ, 20, 0, 5, 0])[4], INVALID_OFFSET);
    }

    #[test]
    fn writes_and_subscriptions_are_observed() {
        let mut db = heart_rate();
        assert_eq!(ask(&mut db, &[WRITE_REQ, 18, 0, 0x01, 0x00]), [WRITE_RSP]);
        assert_eq!(db.observed()["subscribed"], json!({ "2a37": "notify" }));
        assert_eq!(ask(&mut db, &[WRITE_REQ, 18, 0, 0x01]), [ERROR_RSP, WRITE_REQ, 18, 0, INVALID_VALUE_LENGTH]);
        assert_eq!(ask(&mut db, &[WRITE_REQ, 20, 0, 0x02]), [ERROR_RSP, WRITE_REQ, 20, 0, WRITE_NOT_PERMITTED]);
        db.disconnected();
        assert_eq!(db.observed()["subscribed"], json!({}));
    }

    #[test]
    fn a_written_value_is_kept_and_read_back() {
        let spec = GattSpec::parse(r#"{ "services": [{ "uuid": "ffe0", "characteristics": [{ "uuid": "ffe1", "properties": ["read", "write", "write-without-response"], "value": "00" }] }] }"#, "f").unwrap();
        let mut db = Database::new(&spec, "x");
        let handle = db.layout()[3]["characteristics"][0]["handle"].as_u64().unwrap() as u8;
        assert_eq!(ask(&mut db, &[WRITE_REQ, handle, 0, 0xAB, 0xCD]), [WRITE_RSP]);
        let mut mtu = DEFAULT_MTU;
        assert_eq!(db.request(&[WRITE_CMD, handle, 0, 0xEF], &mut mtu), None);
        assert_eq!(ask(&mut db, &[READ_REQ, handle, 0]), [READ_RSP, 0xEF]);
        assert_eq!(db.observed()["written"], json!({ "ffe1": "ef" }));
    }

    #[test]
    fn unsupported_requests_are_refused_and_commands_ignored() {
        let mut db = heart_rate();
        assert_eq!(ask(&mut db, &[0x16, 3, 0, 0, 0, 1]), [ERROR_RSP, 0x16, 0, 0, REQUEST_NOT_SUPPORTED]);
        assert_eq!(ask(&mut db, &[READ_REQ, 3]), [ERROR_RSP, READ_REQ, 0, 0, INVALID_PDU]);
        let mut mtu = DEFAULT_MTU;
        assert_eq!(db.request(&[0xD2, 3, 0], &mut mtu), None);
    }
}
