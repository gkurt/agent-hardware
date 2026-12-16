//! A peripheral's GATT server: its attribute database (Core 5.4, Vol 3 Part G §3) and the
//! attribute protocol a connected host reads and writes it with (Vol 3 Part F).
//!
//! The database is built once, from the peripheral's [`GattSpec`]: Generic Access first, then
//! Generic Attribute, Device Information unless the spec has its own, then the spec's services
//! in order. Handles start at 1 and have no gaps, so the same spec always gets the same
//! handles. A host that remembers them finds them unchanged.

use super::command::{att_error_name, CharacteristicName};
use super::gatt::{self, GattSpec, Property, Security, Uuid};
use crate::{Error, Result, VERSION};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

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
const PREPARE_WRITE_REQ: u8 = 0x16;
const PREPARE_WRITE_RSP: u8 = 0x17;
const EXECUTE_WRITE_REQ: u8 = 0x18;
const EXECUTE_WRITE_RSP: u8 = 0x19;
const WRITE_CMD: u8 = 0x52;
const HANDLE_VALUE_NOTIFICATION: u8 = 0x1B;
const HANDLE_VALUE_INDICATION: u8 = 0x1D;
const HANDLE_VALUE_CONFIRMATION: u8 = 0x1E;
/// Bit 6 of an opcode marks a command, which gets no response, not even an error (§3.3.1).
const COMMAND_FLAG: u8 = 0x40;

// ATT error codes (Vol 3 Part F §3.4.1.1).
const INVALID_HANDLE: u8 = 0x01;
const READ_NOT_PERMITTED: u8 = 0x02;
const WRITE_NOT_PERMITTED: u8 = 0x03;
const INVALID_PDU: u8 = 0x04;
const INSUFFICIENT_AUTHENTICATION: u8 = 0x05;
const REQUEST_NOT_SUPPORTED: u8 = 0x06;
const INVALID_OFFSET: u8 = 0x07;
const PREPARE_QUEUE_FULL: u8 = 0x09;
const ATTRIBUTE_NOT_FOUND: u8 = 0x0A;
const INSUFFICIENT_ENCRYPTION: u8 = 0x0F;
const INVALID_VALUE_LENGTH: u8 = 0x0D;
const UNSUPPORTED_GROUP_TYPE: u8 = 0x10;

/// The longest attribute value (Vol 3 Part F §3.2.9).
const MAX_VALUE: usize = 512;
/// Parts of long writes the server keeps until they are executed: two values of 512 octets in
/// the 18-octet parts of the smallest MTU.
const MAX_PREPARED: usize = 58;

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
    /// What the link must be for it to be read or written.
    security: Security,
}

/// What the link to the host is now: whether it is encrypted, with a key had against a man in
/// the middle, and whether the peripheral holds a bond with the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LinkSecurity {
    pub encrypted: bool,
    pub authenticated: bool,
    pub bonded: bool,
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
    /// Its other descriptors, by UUID and handle.
    descriptors: Vec<(Uuid, u16)>,
    /// Whether the host has written its value since it was plugged.
    written: bool,
}

/// The attribute database.
#[derive(Debug, Clone, PartialEq)]
pub struct Database {
    /// Handle n is index n - 1.
    attributes: Vec<Attribute>,
    characteristics: Vec<Characteristic>,
    /// Value handles whose reads and writes get an ATT error, with the error.
    failing: BTreeMap<u16, u8>,
    /// An indication is out, and the host has not confirmed it: a server sends one at a time
    /// (Vol 3 Part F §3.4.7.2).
    awaiting_confirmation: bool,
    /// Parts of long writes, not executed yet: a handle, an offset and the octets.
    prepared: Vec<(u16, usize, Vec<u8>)>,
    notifications: u64,
    confirmations: u64,
    link: LinkSecurity,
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
        let mut db = Database {
            attributes: Vec::new(),
            characteristics: Vec::new(),
            failing: BTreeMap::new(),
            awaiting_confirmation: false,
            prepared: Vec::new(),
            notifications: 0,
            confirmations: 0,
            link: LinkSecurity::default(),
        };
        let plain = |uuid: u16, properties: &[Property], value: Vec<u8>| gatt::Characteristic {
            uuid: Uuid::from_u16(uuid),
            properties: properties.to_vec(),
            value,
            security: Security::None,
            descriptors: Vec::new(),
        };
        let read = [Property::Read];
        db.service(
            Uuid::from_u16(GENERIC_ACCESS),
            &[
                plain(DEVICE_NAME, &read, name.as_bytes().to_vec()),
                plain(APPEARANCE, &read, spec.appearance.to_le_bytes().to_vec()),
            ],
        );
        // Service Changed: the whole range, though it never changes while plugged (Vol 3 Part
        // G §7.1). A host that subscribes knows to keep its cache.
        db.service(
            Uuid::from_u16(GENERIC_ATTRIBUTE),
            &[plain(
                SERVICE_CHANGED,
                &[Property::Indicate],
                vec![0x01, 0x00, 0xFF, 0xFF],
            )],
        );
        if !spec
            .services
            .iter()
            .any(|s| s.uuid == Uuid::from_u16(DEVICE_INFORMATION))
        {
            db.service(
                Uuid::from_u16(DEVICE_INFORMATION),
                &[
                    plain(MANUFACTURER_NAME, &read, b"agent-hardware".to_vec()),
                    plain(FIRMWARE_REVISION, &read, VERSION.as_bytes().to_vec()),
                ],
            );
        }
        for s in &spec.services {
            db.service(s.uuid, &s.characteristics);
        }
        db
    }

    fn push(
        &mut self,
        kind: Uuid,
        value: Vec<u8>,
        read: bool,
        write: bool,
        write_command: bool,
    ) -> u16 {
        self.attributes.push(Attribute {
            kind,
            value,
            read,
            write,
            write_command,
            group_end: None,
            security: Security::None,
        });
        self.attributes.len() as u16
    }

    /// A primary service and its characteristics (Vol 3 Part G §3.1, §3.3).
    fn service(&mut self, uuid: Uuid, characteristics: &[gatt::Characteristic]) {
        let start = self.push(
            Uuid::from_u16(PRIMARY_SERVICE),
            uuid.att_bytes(),
            true,
            false,
            false,
        );
        for c in characteristics {
            let has = |p: Property| c.properties.contains(&p);
            let value_handle = self.attributes.len() as u16 + 2;
            let mut declaration = vec![property_bits(&c.properties)];
            declaration.extend_from_slice(&value_handle.to_le_bytes());
            declaration.extend(c.uuid.att_bytes());
            self.push(
                Uuid::from_u16(CHARACTERISTIC),
                declaration,
                true,
                false,
                false,
            );
            self.push(
                c.uuid,
                c.value.clone(),
                has(Property::Read),
                has(Property::Write),
                has(Property::WriteWithoutResponse),
            );
            // The declaration is anyone's to read; the value and its configuration are as
            // secure as the characteristic asks.
            self.attributes[value_handle as usize - 1].security = c.security;
            let configuration = (has(Property::Notify) || has(Property::Indicate)).then(|| {
                let h = self.push(
                    Uuid::from_u16(CLIENT_CONFIGURATION),
                    vec![0, 0],
                    true,
                    true,
                    false,
                );
                self.attributes[h as usize - 1].security = c.security;
                h
            });
            let descriptors = c
                .descriptors
                .iter()
                .map(|d| {
                    (
                        d.uuid,
                        self.push(d.uuid, d.value.clone(), true, false, false),
                    )
                })
                .collect();
            self.characteristics.push(Characteristic {
                service: uuid,
                uuid: c.uuid,
                properties: c.properties.clone(),
                value_handle,
                configuration,
                descriptors,
                written: false,
            });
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

    /// The connection ended. A bonded host's subscriptions are kept for its next connection;
    /// anyone else's are not (Vol 3 Part G §3.3.3.3).
    pub fn disconnected(&mut self, bonded: bool) {
        self.awaiting_confirmation = false;
        self.prepared.clear();
        self.link = LinkSecurity::default();
        if bonded {
            return;
        }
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
            let uuid = Uuid::from_att(&a.value)
                .map(|u| u.to_string())
                .unwrap_or_default();
            let characteristics: Vec<Value> = self
                .characteristics
                .iter()
                .filter(|c| (start..=end).contains(&c.value_handle))
                .map(|c| {
                    let mut o = json!({ "uuid": c.uuid.to_string(), "handle": c.value_handle, "properties": c.properties.iter().map(|p| p.name()).collect::<Vec<_>>() });
                    let security = self.attributes[c.value_handle as usize - 1].security;
                    if security != Security::None {
                        o["security"] = json!(security.name());
                    }
                    o
                })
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
                let bits = self.attributes[h as usize - 1]
                    .value
                    .first()
                    .copied()
                    .unwrap_or(0);
                let how = match (bits & 1 != 0, bits & 2 != 0) {
                    (true, true) => Some("notify+indicate"),
                    (true, false) => Some("notify"),
                    (false, true) => Some("indicate"),
                    (false, false) => None,
                };
                if let Some(how) = how {
                    subscribed.insert(self.key(c), json!(how));
                }
            }
            if c.written {
                let value = &self.attributes[c.value_handle as usize - 1].value;
                written.insert(
                    self.key(c),
                    json!(value.iter().map(|b| format!("{b:02x}")).collect::<String>()),
                );
            }
        }
        let failing: Map<String, Value> = self
            .characteristics
            .iter()
            .filter_map(|c| {
                self.failing
                    .get(&c.value_handle)
                    .map(|code| (self.key(c), json!(att_error_name(*code))))
            })
            .collect();
        json!({
            "subscribed": subscribed,
            "written": written,
            "failing": failing,
            "notifications_sent": self.notifications,
            "indications_confirmed": self.confirmations,
        })
    }

    /// The link is now as `link` says.
    pub fn set_link(&mut self, link: LinkSecurity) {
        self.link = link;
    }

    /// The ATT error a read or write of `handle` gets, if it is failing on purpose or the link
    /// is not as secure as it asks (Vol 3 Part C §10.3.1): unencrypted, a host with no bond
    /// must pair (Insufficient Authentication), and a bonded one encrypt (Insufficient
    /// Encryption); encrypted without protection against a man in the middle, it must pair
    /// again with it.
    fn refusal(&self, handle: u16) -> Option<u8> {
        self.failing
            .get(&handle)
            .copied()
            .or_else(|| self.security_refusal(handle))
    }

    fn security_refusal(&self, handle: u16) -> Option<u8> {
        let link = self.link;
        match self.get(handle)?.security {
            Security::None => None,
            _ if !link.encrypted => Some(if link.bonded {
                INSUFFICIENT_ENCRYPTION
            } else {
                INSUFFICIENT_AUTHENTICATION
            }),
            Security::Authentication if !link.authenticated => Some(INSUFFICIENT_AUTHENTICATION),
            Security::Encryption | Security::Authentication => None,
        }
    }

    /// How `observed` and the commands name a characteristic: its UUID, with its service's
    /// in front where another service has a characteristic of the same UUID, and `#<n>` after
    /// where its own service has several.
    fn key(&self, c: &Characteristic) -> String {
        let repeated = self
            .characteristics
            .iter()
            .filter(|o| o.uuid == c.uuid)
            .count()
            > 1;
        let siblings: Vec<&Characteristic> = self
            .characteristics
            .iter()
            .filter(|o| o.uuid == c.uuid && o.service == c.service)
            .collect();
        let index = (siblings.len() > 1).then(|| {
            siblings
                .iter()
                .position(|o| o.value_handle == c.value_handle)
                .expect("itself") as u8
                + 1
        });
        CharacteristicName {
            service: repeated.then_some(c.service),
            uuid: c.uuid,
            index,
        }
        .to_string()
    }

    /// The characteristic a command names: refused when there is none, or more than one.
    fn characteristic(&self, name: CharacteristicName) -> Result<usize> {
        let found: Vec<usize> = (0..self.characteristics.len())
            .filter(|&i| {
                self.characteristics[i].uuid == name.uuid
                    && name
                        .service
                        .is_none_or(|s| self.characteristics[i].service == s)
            })
            .collect();
        let names = || json!({ "characteristics": self.characteristics.iter().map(|c| self.key(c)).collect::<Vec<_>>() });
        let services = found
            .iter()
            .map(|&i| self.characteristics[i].service)
            .collect::<std::collections::BTreeSet<_>>()
            .len();
        match (found.as_slice(), name.index) {
            ([], _) => Err(Error::invalid(format!("no characteristic {name}")).with_details(names())),
            (_, _) if services > 1 => Err(Error::invalid(format!("{name} is the UUID of characteristics in {services} services: name one as <service>/{name}")).with_details(names())),
            ([one], None | Some(1)) => Ok(*one),
            (_, Some(n)) => found.get(n as usize - 1).copied().ok_or_else(|| Error::invalid(format!("no characteristic {name}: its service has {} of that UUID", found.len())).with_details(names())),
            (_, None) => Err(Error::invalid(format!("{name} is the UUID of {} characteristics of one service: name one as {name}#<n>", found.len())).with_details(names())),
        }
    }

    /// The characteristic of `uuid` that has a `descriptor` of this `value`: how the Report
    /// characteristics of a HID service are told apart, by their Report Reference (HIDS 1.0
    /// §3.6.1).
    pub fn find(&self, uuid: Uuid, descriptor: Uuid, value: &[u8]) -> Option<usize> {
        self.characteristics.iter().position(|c| {
            c.uuid == uuid
                && c.descriptors.iter().any(|&(d, h)| {
                    d == descriptor && self.attributes[h as usize - 1].value == value
                })
        })
    }

    /// The value of characteristic `index`, as `find` gives it.
    pub fn value(&self, index: usize) -> &[u8] {
        &self.attributes[self.characteristics[index].value_handle as usize - 1].value
    }

    /// Give a characteristic a new value.
    pub fn set(&mut self, name: CharacteristicName, value: &[u8]) -> Result<()> {
        let c = &self.characteristics[self.characteristic(name)?];
        self.attributes[c.value_handle as usize - 1].value = value.to_vec();
        Ok(())
    }

    /// Make a characteristic's reads and writes answer with an ATT error, or (`None`) not.
    pub fn fail(&mut self, name: CharacteristicName, error: Option<u8>) -> Result<()> {
        let handle = self.characteristics[self.characteristic(name)?].value_handle;
        match error {
            Some(code) => self.failing.insert(handle, code),
            None => self.failing.remove(&handle),
        };
        Ok(())
    }

    /// A characteristic's value as a Handle Value Notification or Indication (§3.4.7), as the
    /// host subscribed, cut to fit `mtu`, with `value` set first if given. `mtu` is `None`
    /// with no host connected. The inner error says why nothing can be sent now; the value is
    /// set all the same.
    pub fn notification(
        &mut self,
        name: CharacteristicName,
        value: Option<&[u8]>,
        mtu: Option<u16>,
    ) -> Result<std::result::Result<(&'static str, Vec<u8>), String>> {
        let index = self.characteristic(name)?;
        self.notify(index, value, mtu)
    }

    /// `notification`, of characteristic `index`.
    pub fn notify(
        &mut self,
        index: usize,
        value: Option<&[u8]>,
        mtu: Option<u16>,
    ) -> Result<std::result::Result<(&'static str, Vec<u8>), String>> {
        let c = &self.characteristics[index];
        let name = self.key(c);
        let (notify, indicate) = (
            c.properties.contains(&Property::Notify),
            c.properties.contains(&Property::Indicate),
        );
        let Some(configuration) = c.configuration else {
            return Err(Error::invalid(format!(
                "{name} neither notifies nor indicates: its properties are {}",
                c.properties
                    .iter()
                    .map(|p| p.name())
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        };
        if let Some(v) = value {
            self.attributes[c.value_handle as usize - 1].value = v.to_vec();
        }
        let Some(mtu) = mtu else {
            return Ok(Err("no host is connected".into()));
        };
        // A protected value goes only over a link as secure as it asks (Vol 3 Part C §10.3.1).
        if self.security_refusal(c.value_handle).is_some() {
            let security = self.attributes[c.value_handle as usize - 1].security.name();
            return Ok(Err(format!(
                "{name} asks for {security}, and the link has not got it"
            )));
        }
        let bits = self.attributes[configuration as usize - 1]
            .value
            .first()
            .copied()
            .unwrap_or(0);
        let (op, kind) = match (notify && bits & 1 != 0, indicate && bits & 2 != 0) {
            (true, _) => (HANDLE_VALUE_NOTIFICATION, "notification"),
            (false, true) if self.awaiting_confirmation => {
                return Ok(Err("the host has not confirmed the last indication".into()))
            }
            (false, true) => (HANDLE_VALUE_INDICATION, "indication"),
            (false, false) => return Ok(Err(format!("the host has not subscribed to {name}"))),
        };
        let handle = c.value_handle;
        let value = &self.attributes[handle as usize - 1].value;
        let mut pdu = vec![op];
        pdu.extend_from_slice(&handle.to_le_bytes());
        pdu.extend_from_slice(&value[..value.len().min(mtu as usize - 3)]);
        if op == HANDLE_VALUE_INDICATION {
            self.awaiting_confirmation = true;
        } else {
            self.notifications += 1;
        }
        Ok(Ok((kind, pdu)))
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
                for (h, a) in self
                    .range(start, end)
                    .filter(|(_, a)| a.kind == kind && a.value == value)
                {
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
                    let refused = if a.read {
                        self.refusal(h)
                    } else {
                        Some(READ_NOT_PERMITTED)
                    };
                    if let Some(code) = refused {
                        if r[1] == 0 {
                            return error(h, code);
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
                let Some(a) = self.get(handle) else {
                    return error(handle, INVALID_HANDLE);
                };
                if !a.read {
                    return error(handle, READ_NOT_PERMITTED);
                }
                if let Some(code) = self.refusal(handle) {
                    return error(handle, code);
                }
                let mut r = vec![READ_RSP];
                r.extend_from_slice(&a.value[..a.value.len().min(room - 1)]);
                Some(r)
            }
            READ_BLOB_REQ if p.len() == 4 => {
                let (handle, offset) = (u16_at(0), u16_at(2) as usize);
                let Some(a) = self.get(handle) else {
                    return error(handle, INVALID_HANDLE);
                };
                if !a.read {
                    return error(handle, READ_NOT_PERMITTED);
                }
                if let Some(code) = self.refusal(handle) {
                    return error(handle, code);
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
                if kind != Uuid::from_u16(PRIMARY_SERVICE)
                    && kind != Uuid::from_u16(SECONDARY_SERVICE)
                {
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
            // A part of a write too long for one packet: a handle, an offset and the octets, which
            // the answer repeats (§3.4.6.1). Only the permission is checked now.
            PREPARE_WRITE_REQ if p.len() >= 4 => {
                let handle = u16_at(0);
                if let Err(code) = self.writable(handle, false) {
                    return error(handle, code);
                }
                if self.prepared.len() >= MAX_PREPARED {
                    return error(handle, PREPARE_QUEUE_FULL);
                }
                self.prepared
                    .push((handle, usize::from(u16_at(2)), p[4..].to_vec()));
                Some([&[PREPARE_WRITE_RSP], p].concat())
            }
            // Write the parts (1), or drop them (0) (§3.4.6.3).
            EXECUTE_WRITE_REQ if p.len() == 1 && p[0] <= 1 => {
                let parts = std::mem::take(&mut self.prepared);
                if p[0] == 1 {
                    if let Err((handle, code)) = self.write_parts(parts) {
                        return error(handle, code);
                    }
                }
                Some(vec![EXECUTE_WRITE_RSP])
            }
            // A command the server does not know gets nothing (§3.3.1), nor does a response
            // or a confirmation: the server sends no requests, so none is expected.
            _ if op & COMMAND_FLAG != 0 => None,
            EXCHANGE_MTU_RSP
            | FIND_INFORMATION_RSP
            | FIND_BY_TYPE_VALUE_RSP
            | READ_BY_TYPE_RSP
            | READ_RSP
            | READ_BLOB_RSP
            | READ_BY_GROUP_TYPE_RSP
            | WRITE_RSP
            | PREPARE_WRITE_RSP
            | EXECUTE_WRITE_RSP
            | ERROR_RSP => None,
            HANDLE_VALUE_CONFIRMATION => {
                if std::mem::take(&mut self.awaiting_confirmation) {
                    self.confirmations += 1;
                }
                None
            }
            EXCHANGE_MTU_REQ
            | FIND_INFORMATION_REQ
            | FIND_BY_TYPE_VALUE_REQ
            | READ_BY_TYPE_REQ
            | READ_REQ
            | READ_BLOB_REQ
            | READ_BY_GROUP_TYPE_REQ
            | WRITE_REQ
            | PREPARE_WRITE_REQ
            | EXECUTE_WRITE_REQ => error(0, INVALID_PDU),
            // Read Multiple and the rest.
            _ => error(0, REQUEST_NOT_SUPPORTED),
        }
    }

    /// The whole values that parts of long writes make, each written once. They are checked
    /// before any is written: an error leaves every value as it was (§3.4.6.3).
    fn write_parts(
        &mut self,
        parts: Vec<(u16, usize, Vec<u8>)>,
    ) -> std::result::Result<(), (u16, u8)> {
        let mut values: Vec<(u16, Vec<u8>)> = Vec::new();
        for (handle, offset, part) in parts {
            let i = values
                .iter()
                .position(|(h, _)| *h == handle)
                .unwrap_or_else(|| {
                    values.push((
                        handle,
                        self.get(handle)
                            .map(|a| a.value.clone())
                            .unwrap_or_default(),
                    ));
                    values.len() - 1
                });
            let value = &mut values[i].1;
            if offset > value.len() {
                return Err((handle, INVALID_OFFSET));
            }
            // The value ends where the last part does.
            value.truncate(offset);
            value.extend(part);
        }
        for (handle, value) in &values {
            self.writable(*handle, false)
                .and_then(|_| self.fits(*handle, value))
                .map_err(|code| (*handle, code))?;
        }
        for (handle, value) in values {
            self.write(handle, &value, false)
                .map_err(|code| (handle, code))?;
        }
        Ok(())
    }

    /// Whether the host may write `handle` now, with or without a response.
    fn writable(&self, handle: u16, command: bool) -> std::result::Result<(), u8> {
        let Some(a) = self.get(handle) else {
            return Err(INVALID_HANDLE);
        };
        if !(if command { a.write_command } else { a.write }) {
            return Err(WRITE_NOT_PERMITTED);
        }
        self.refusal(handle).map_or(Ok(()), Err)
    }

    /// Whether `value` is a length that `handle` takes. A configuration is two octets (Vol 3
    /// Part G §3.3.3.3).
    fn fits(&self, handle: u16, value: &[u8]) -> std::result::Result<(), u8> {
        let configuration = self
            .get(handle)
            .is_some_and(|a| a.kind == Uuid::from_u16(CLIENT_CONFIGURATION));
        if (configuration && value.len() != 2) || value.len() > MAX_VALUE {
            Err(INVALID_VALUE_LENGTH)
        } else {
            Ok(())
        }
    }

    /// A host's write of `value` to `handle`, with or without a response.
    fn write(&mut self, handle: u16, value: &[u8], command: bool) -> std::result::Result<(), u8> {
        self.writable(handle, command)?;
        self.fits(handle, value)?;
        self.attributes[handle as usize - 1].value = value.to_vec();
        if let Some(c) = self
            .characteristics
            .iter_mut()
            .find(|c| c.value_handle == handle)
        {
            c.written = true;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn heart_rate() -> Database {
        Database::new(
            &GattSpec::preset("heart-rate").unwrap(),
            "agent-hardware Heart Rate",
        )
    }

    fn named(uuid: u16) -> CharacteristicName {
        CharacteristicName {
            service: None,
            uuid: Uuid::from_u16(uuid),
            index: None,
        }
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
        let handles: Vec<_> = layout
            .as_array()
            .unwrap()
            .iter()
            .map(|s| {
                (
                    s["uuid"].as_str().unwrap().to_string(),
                    s["handles"].clone(),
                )
            })
            .collect();
        assert_eq!(
            handles,
            [
                ("1800".to_string(), json!([1, 5])),
                ("1801".to_string(), json!([6, 9])),
                ("180a".to_string(), json!([10, 14])),
                ("180d".to_string(), json!([15, 20])),
            ]
        );
        assert_eq!(
            layout[3]["characteristics"][0],
            json!({ "uuid": "2a37", "handle": 17, "properties": ["notify"] })
        );
    }

    #[test]
    fn mtu_is_exchanged() {
        let mut db = heart_rate();
        let mut mtu = DEFAULT_MTU;
        assert_eq!(
            db.request(&[EXCHANGE_MTU_REQ, 0x00, 0x02], &mut mtu)
                .unwrap(),
            [EXCHANGE_MTU_RSP, 247, 0]
        );
        assert_eq!(mtu, SERVER_MTU);
        db.request(&[EXCHANGE_MTU_REQ, 100, 0], &mut mtu);
        assert_eq!(mtu, 100);
    }

    #[test]
    fn primary_services_are_discovered_in_turn() {
        let mut db = heart_rate();
        // 23 bytes hold three 6-byte entries of 16-bit services.
        assert_eq!(
            ask(
                &mut db,
                &[READ_BY_GROUP_TYPE_REQ, 1, 0, 0xFF, 0xFF, 0x00, 0x28]
            ),
            [
                READ_BY_GROUP_TYPE_RSP,
                6,
                1,
                0,
                5,
                0,
                0x00,
                0x18,
                6,
                0,
                9,
                0,
                0x01,
                0x18,
                10,
                0,
                14,
                0,
                0x0A,
                0x18
            ]
        );
        assert_eq!(
            ask(
                &mut db,
                &[READ_BY_GROUP_TYPE_REQ, 15, 0, 0xFF, 0xFF, 0x00, 0x28]
            ),
            [READ_BY_GROUP_TYPE_RSP, 6, 15, 0, 20, 0, 0x0D, 0x18]
        );
        assert_eq!(
            ask(
                &mut db,
                &[READ_BY_GROUP_TYPE_REQ, 21, 0, 0xFF, 0xFF, 0x00, 0x28]
            ),
            [
                ERROR_RSP,
                READ_BY_GROUP_TYPE_REQ,
                21,
                0,
                ATTRIBUTE_NOT_FOUND
            ]
        );
        assert_eq!(
            ask(
                &mut db,
                &[READ_BY_GROUP_TYPE_REQ, 1, 0, 0xFF, 0xFF, 0x03, 0x28]
            )[4],
            UNSUPPORTED_GROUP_TYPE
        );
    }

    #[test]
    fn a_service_is_found_by_its_uuid() {
        let mut db = heart_rate();
        assert_eq!(
            ask(
                &mut db,
                &[
                    FIND_BY_TYPE_VALUE_REQ,
                    1,
                    0,
                    0xFF,
                    0xFF,
                    0x00,
                    0x28,
                    0x0D,
                    0x18
                ]
            ),
            [FIND_BY_TYPE_VALUE_RSP, 15, 0, 20, 0]
        );
    }

    #[test]
    fn characteristics_and_descriptors_are_discovered() {
        let mut db = heart_rate();
        // Heart Rate Measurement: notify, value handle 17, 2a37; then Body Sensor Location.
        assert_eq!(
            ask(&mut db, &[READ_BY_TYPE_REQ, 15, 0, 20, 0, 0x03, 0x28]),
            [
                READ_BY_TYPE_RSP,
                7,
                16,
                0,
                0x10,
                17,
                0,
                0x37,
                0x2A,
                19,
                0,
                0x02,
                20,
                0,
                0x38,
                0x2A
            ]
        );
        assert_eq!(
            ask(&mut db, &[FIND_INFORMATION_REQ, 18, 0, 18, 0]),
            [FIND_INFORMATION_RSP, 1, 18, 0, 0x02, 0x29]
        );
        assert_eq!(
            ask(&mut db, &[FIND_INFORMATION_REQ, 0, 0, 1, 0]),
            [ERROR_RSP, FIND_INFORMATION_REQ, 0, 0, INVALID_HANDLE]
        );
    }

    #[test]
    fn values_are_read_as_permitted() {
        let mut db = heart_rate();
        assert_eq!(
            ask(&mut db, &[READ_REQ, 3, 0]),
            [&[READ_RSP][..], b"agent-hardware Heart Rate"[..22].as_ref()].concat(),
            "cut to ATT_MTU - 1"
        );
        assert_eq!(
            ask(&mut db, &[READ_BLOB_REQ, 3, 0, 22, 0]),
            [&[READ_BLOB_RSP][..], b"ate"].concat()
        );
        assert_eq!(ask(&mut db, &[READ_REQ, 20, 0]), [READ_RSP, 0x01]);
        assert_eq!(
            ask(&mut db, &[READ_REQ, 17, 0]),
            [ERROR_RSP, READ_REQ, 17, 0, READ_NOT_PERMITTED]
        );
        assert_eq!(
            ask(&mut db, &[READ_REQ, 99, 0]),
            [ERROR_RSP, READ_REQ, 99, 0, INVALID_HANDLE]
        );
        assert_eq!(
            ask(&mut db, &[READ_BLOB_REQ, 20, 0, 5, 0])[4],
            INVALID_OFFSET
        );
    }

    #[test]
    fn writes_and_subscriptions_are_observed() {
        let mut db = heart_rate();
        assert_eq!(ask(&mut db, &[WRITE_REQ, 18, 0, 0x01, 0x00]), [WRITE_RSP]);
        assert_eq!(db.observed()["subscribed"], json!({ "2a37": "notify" }));
        assert_eq!(
            ask(&mut db, &[WRITE_REQ, 18, 0, 0x01]),
            [ERROR_RSP, WRITE_REQ, 18, 0, INVALID_VALUE_LENGTH]
        );
        assert_eq!(
            ask(&mut db, &[WRITE_REQ, 20, 0, 0x02]),
            [ERROR_RSP, WRITE_REQ, 20, 0, WRITE_NOT_PERMITTED]
        );
        db.disconnected(false);
        assert_eq!(db.observed()["subscribed"], json!({}));
    }

    #[test]
    fn a_written_value_is_kept_and_read_back() {
        let spec = GattSpec::parse(r#"{ "services": [{ "uuid": "ffe0", "characteristics": [{ "uuid": "ffe1", "properties": ["read", "write", "write-without-response"], "value": "00" }] }] }"#, "f").unwrap();
        let mut db = Database::new(&spec, "x");
        let handle = db.layout()[3]["characteristics"][0]["handle"]
            .as_u64()
            .unwrap() as u8;
        assert_eq!(
            ask(&mut db, &[WRITE_REQ, handle, 0, 0xAB, 0xCD]),
            [WRITE_RSP]
        );
        let mut mtu = DEFAULT_MTU;
        assert_eq!(db.request(&[WRITE_CMD, handle, 0, 0xEF], &mut mtu), None);
        assert_eq!(ask(&mut db, &[READ_REQ, handle, 0]), [READ_RSP, 0xEF]);
        assert_eq!(db.observed()["written"], json!({ "ffe1": "ef" }));
    }

    #[test]
    fn a_long_write_comes_in_parts() {
        let spec = GattSpec::parse(r#"{ "services": [{ "uuid": "ffe0", "characteristics": [{ "uuid": "ffe1", "properties": ["read", "write"], "value": "00" }, { "uuid": "ffe2", "properties": ["read"], "value": "00" }] }] }"#, "f").unwrap();
        let mut db = Database::new(&spec, "x");
        let handle = |db: &Database, i: usize| {
            db.layout()[3]["characteristics"][i]["handle"]
                .as_u64()
                .unwrap() as u8
        };
        let (h, fixed) = (handle(&db, 0), handle(&db, 1));
        let value: Vec<u8> = (0..=255).chain(0..=255).collect();
        let prepare = |h: u8, at: usize, part: &[u8]| {
            [
                &[PREPARE_WRITE_REQ, h, 0, at as u8, (at >> 8) as u8][..],
                part,
            ]
            .concat()
        };
        for (n, part) in value.chunks(18).enumerate() {
            let mut echo = prepare(h, n * 18, part);
            let answer = ask(&mut db, &echo);
            echo[0] = PREPARE_WRITE_RSP;
            assert_eq!(answer, echo);
        }
        assert_eq!(
            ask(&mut db, &[READ_REQ, h, 0]),
            [READ_RSP, 0],
            "not written yet"
        );
        assert_eq!(ask(&mut db, &[EXECUTE_WRITE_REQ, 1]), [EXECUTE_WRITE_RSP]);
        assert_eq!(db.attributes[h as usize - 1].value, value);
        // Past 512 octets, and with a gap: refused, and nothing changes.
        ask(&mut db, &prepare(h, 512, &[1]));
        assert_eq!(
            ask(&mut db, &[EXECUTE_WRITE_REQ, 1]),
            [ERROR_RSP, EXECUTE_WRITE_REQ, h, 0, INVALID_VALUE_LENGTH]
        );
        ask(&mut db, &prepare(h, 0, &[1]));
        ask(&mut db, &prepare(h, 5, &[1]));
        assert_eq!(
            ask(&mut db, &[EXECUTE_WRITE_REQ, 1]),
            [ERROR_RSP, EXECUTE_WRITE_REQ, h, 0, INVALID_OFFSET]
        );
        // Dropped, by the host or by the connection's end.
        ask(&mut db, &prepare(h, 0, &[1]));
        assert_eq!(ask(&mut db, &[EXECUTE_WRITE_REQ, 0]), [EXECUTE_WRITE_RSP]);
        ask(&mut db, &prepare(h, 0, &[1]));
        db.disconnected(true);
        assert_eq!(ask(&mut db, &[EXECUTE_WRITE_REQ, 1]), [EXECUTE_WRITE_RSP]);
        assert_eq!(db.attributes[h as usize - 1].value, value);
        assert_eq!(
            ask(&mut db, &prepare(fixed, 0, &[1])),
            [ERROR_RSP, PREPARE_WRITE_REQ, fixed, 0, WRITE_NOT_PERMITTED]
        );
        for _ in 0..MAX_PREPARED {
            ask(&mut db, &prepare(h, 0, &[1]));
        }
        assert_eq!(ask(&mut db, &prepare(h, 0, &[1]))[4], PREPARE_QUEUE_FULL);
    }

    #[test]
    fn a_failing_characteristic_answers_with_its_error() {
        let mut db = heart_rate();
        db.fail(named(0x2A38), Some(0x05)).unwrap();
        assert_eq!(
            ask(&mut db, &[READ_REQ, 20, 0]),
            [ERROR_RSP, READ_REQ, 20, 0, 0x05]
        );
        assert_eq!(
            ask(&mut db, &[READ_BY_TYPE_REQ, 20, 0, 20, 0, 0x38, 0x2A]),
            [ERROR_RSP, READ_BY_TYPE_REQ, 20, 0, 0x05]
        );
        assert_eq!(
            db.observed()["failing"],
            json!({ "2a38": "insufficient-authentication" })
        );
        db.fail(named(0x2A38), None).unwrap();
        assert_eq!(ask(&mut db, &[READ_REQ, 20, 0]), [READ_RSP, 0x01]);
        assert!(db.fail(named(0x2A99), None).is_err());
    }

    #[test]
    fn a_value_goes_out_as_the_host_subscribed() {
        let mut db = heart_rate();
        let hr = named(0x2A37);
        assert!(
            db.notification(hr, None, Some(23)).unwrap().is_err(),
            "not subscribed"
        );
        assert!(
            db.notification(hr, None, None).unwrap().is_err(),
            "not connected"
        );
        assert!(
            db.notification(named(0x2A38), None, Some(23)).is_err(),
            "Body Sensor Location does not notify"
        );
        ask(&mut db, &[WRITE_REQ, 18, 0, 0x01, 0x00]);
        assert_eq!(
            db.notification(hr, Some(&[0x00, 0x50]), Some(23))
                .unwrap()
                .unwrap(),
            (
                "notification",
                vec![HANDLE_VALUE_NOTIFICATION, 17, 0, 0x00, 0x50]
            )
        );
        assert_eq!(db.observed()["notifications_sent"], 1);
    }

    #[test]
    fn a_repeated_uuid_is_named_with_its_service() {
        // Two batteries: two Battery services, each with a Battery Level.
        let spec = GattSpec::parse(
            r#"{ "services": [
                { "uuid": "180f", "characteristics": [{ "uuid": "2a19", "properties": ["read"], "value": "64" }] },
                { "uuid": "aaaa", "characteristics": [{ "uuid": "2a19", "properties": ["read"], "value": "32" }] }
            ] }"#,
            "two.json",
        )
        .unwrap();
        let mut db = Database::new(&spec, "two");
        assert!(db
            .set(named(0x2A19), &[1])
            .unwrap_err()
            .message
            .contains("<service>/2a19"));
        let second = CharacteristicName {
            service: Some(Uuid::from_u16(0xAAAA)),
            uuid: Uuid::from_u16(0x2A19),
            index: None,
        };
        db.fail(second, Some(0x02)).unwrap();
        assert_eq!(
            db.observed()["failing"],
            json!({ "aaaa/2a19": "read-not-permitted" })
        );
        let none = CharacteristicName {
            service: Some(Uuid::from_u16(0x180D)),
            uuid: Uuid::from_u16(0x2A19),
            index: None,
        };
        assert!(db.set(none, &[1]).is_err());
    }

    #[test]
    fn one_indication_at_a_time() {
        let mut db = heart_rate();
        let changed = named(0x2A05);
        ask(&mut db, &[WRITE_REQ, 9, 0, 0x02, 0x00]);
        assert_eq!(
            db.notification(changed, None, Some(23)).unwrap().unwrap().1[0],
            HANDLE_VALUE_INDICATION
        );
        assert!(
            db.notification(changed, None, Some(23)).unwrap().is_err(),
            "waiting for the confirmation"
        );
        let mut mtu = DEFAULT_MTU;
        assert_eq!(db.request(&[HANDLE_VALUE_CONFIRMATION], &mut mtu), None);
        assert_eq!(db.observed()["indications_confirmed"], 1);
        assert!(db.notification(changed, None, Some(23)).unwrap().is_ok());
    }

    #[test]
    fn unsupported_requests_are_refused_and_commands_ignored() {
        let mut db = heart_rate();
        assert_eq!(
            ask(&mut db, &[0x0E, 3, 0, 5, 0]),
            [ERROR_RSP, 0x0E, 0, 0, REQUEST_NOT_SUPPORTED]
        );
        assert_eq!(
            ask(&mut db, &[READ_REQ, 3]),
            [ERROR_RSP, READ_REQ, 0, 0, INVALID_PDU]
        );
        let mut mtu = DEFAULT_MTU;
        assert_eq!(db.request(&[0xD2, 3, 0], &mut mtu), None);
    }

    #[test]
    fn a_protected_characteristic_asks_for_a_secure_link() {
        let json = r#"{ "services": [ { "uuid": "aaaa", "characteristics": [
            { "uuid": "bbbb", "properties": ["read", "notify"], "value": "01", "security": "encryption" },
            { "uuid": "cccc", "properties": ["read"], "value": "02", "security": "authentication" }
        ] } ] }"#;
        let mut db = Database::new(&GattSpec::parse(json, "secure.json").unwrap(), "s");
        let service = &db.layout()[3]["characteristics"];
        assert_eq!(service[0]["security"], "encryption");
        let (enc, auth) = (
            service[0]["handle"].as_u64().unwrap() as u8,
            service[1]["handle"].as_u64().unwrap() as u8,
        );
        let read = |db: &mut Database, h: u8| ask(db, &[READ_REQ, h, 0]);
        let refused = |h: u8, code: u8| vec![ERROR_RSP, READ_REQ, h, 0, code];
        // Unencrypted, with no bond: pair.
        assert_eq!(
            read(&mut db, enc),
            refused(enc, INSUFFICIENT_AUTHENTICATION)
        );
        // Unencrypted, with a bond: encrypt with it.
        db.set_link(LinkSecurity {
            encrypted: false,
            authenticated: false,
            bonded: true,
        });
        assert_eq!(read(&mut db, enc), refused(enc, INSUFFICIENT_ENCRYPTION));
        // Its configuration is as protected as its value.
        assert_eq!(
            ask(&mut db, &[WRITE_REQ, enc + 1, 0, 1, 0]),
            [ERROR_RSP, WRITE_REQ, enc + 1, 0, INSUFFICIENT_ENCRYPTION]
        );
        assert!(db
            .notification(named(0xBBBB), None, Some(DEFAULT_MTU))
            .unwrap()
            .unwrap_err()
            .contains("asks for encryption"));
        // Encrypted by Just Works: enough for one, not the other.
        db.set_link(LinkSecurity {
            encrypted: true,
            authenticated: false,
            bonded: true,
        });
        assert_eq!(read(&mut db, enc), [READ_RSP, 1]);
        assert_eq!(
            read(&mut db, auth),
            refused(auth, INSUFFICIENT_AUTHENTICATION)
        );
        db.set_link(LinkSecurity {
            encrypted: true,
            authenticated: true,
            bonded: true,
        });
        assert_eq!(read(&mut db, auth), [READ_RSP, 2]);
        // A new connection starts unencrypted.
        db.disconnected(true);
        assert_eq!(
            read(&mut db, auth),
            refused(auth, INSUFFICIENT_AUTHENTICATION)
        );
    }
}
