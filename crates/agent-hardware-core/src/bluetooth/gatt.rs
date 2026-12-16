//! What a BLE peripheral is: its GATT services and what it advertises, from a preset or the
//! agent's JSON file (`plug ble --gatt`).
//!
//! A file names its services, each with its characteristics, their properties and starting
//! values in hex. The Generic Access and Generic Attribute services every peripheral has are
//! added for it (Core 5.4, Vol 3 Part C §12 and Part G §7), so a file may not name them.

use crate::{parse_hex, Error, Result};
use serde::Deserialize;
use serde_json::Value;
use std::fmt;

/// The Bluetooth Base UUID (Core 5.4, Vol 3 Part B §2.5.1): a 16-bit or 32-bit UUID is this
/// with its value in the top 32 bits.
const BASE: u128 = 0x0000_0000_0000_1000_8000_0080_5F9B_34FB;
/// The longest attribute value (Vol 3 Part F §3.2.9).
const MAX_VALUE: usize = 512;
/// Services a peripheral always has, so a file may not name them: Generic Access and Generic
/// Attribute (Assigned Numbers §3.4.2).
const BUILT_IN: [u16; 2] = [0x1800, 0x1801];
/// The Client Characteristic Configuration descriptor (Vol 3 Part G §3.3.3.3).
const CLIENT_CONFIGURATION: u16 = 0x2902;
/// Company identifier for testing (Assigned Numbers §7), the default manufacturer data's.
pub const COMPANY_TESTING: u16 = 0xFFFF;

/// A UUID, 16-bit or 128-bit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Uuid(u128);

impl Uuid {
    pub const fn from_u16(v: u16) -> Self {
        Uuid(BASE | (v as u128) << 96)
    }

    /// From its octets, most significant first, as SDP carries it.
    pub const fn from_be_bytes(b: [u8; 16]) -> Self {
        Uuid(u128::from_be_bytes(b))
    }

    /// `180d`, `0x180d`, a 32-bit `0000180d`, or a full `0000180d-0000-1000-8000-00805f9b34fb`.
    pub fn parse(text: &str) -> Result<Self> {
        let t = text.trim();
        let hex = t
            .strip_prefix("0x")
            .or_else(|| t.strip_prefix("0X"))
            .unwrap_or(t);
        let bad = || {
            Error::invalid(format!(
                "'{text}' is not a UUID: give 4 hex digits (180d), 8, or a full 128-bit UUID"
            ))
        };
        match hex.len() {
            4 | 8 => u32::from_str_radix(hex, 16)
                .map(|v| Uuid(BASE | (v as u128) << 96))
                .map_err(|_| bad()),
            36 => {
                let dashes: Vec<usize> = hex.match_indices('-').map(|(i, _)| i).collect();
                if dashes != [8, 13, 18, 23] {
                    return Err(bad());
                }
                u128::from_str_radix(&hex.replace('-', ""), 16)
                    .map(Uuid)
                    .map_err(|_| bad())
            }
            _ => Err(bad()),
        }
    }

    /// The 16-bit form, when it has one.
    pub fn short(self) -> Option<u16> {
        let rest = self.0 & !(0xFFFF_FFFFu128 << 96);
        let top = (self.0 >> 96) as u32;
        (rest == BASE && top <= 0xFFFF).then_some(top as u16)
    }

    /// As it goes on the air and in ATT: least significant octet first.
    pub fn le_bytes(self) -> [u8; 16] {
        self.0.to_le_bytes()
    }

    /// As ATT carries it (Vol 3 Part F §3.2.1): 2 octets when it has a 16-bit form, else 16.
    pub fn att_bytes(self) -> Vec<u8> {
        match self.short() {
            Some(v) => v.to_le_bytes().to_vec(),
            None => self.le_bytes().to_vec(),
        }
    }

    /// From ATT's 2 or 16 octets, least significant first.
    pub fn from_att(bytes: &[u8]) -> Option<Self> {
        match bytes.len() {
            2 => Some(Uuid::from_u16(u16::from_le_bytes([bytes[0], bytes[1]]))),
            16 => Some(Uuid(u128::from_le_bytes(bytes.try_into().ok()?))),
            _ => None,
        }
    }
}

impl fmt::Display for Uuid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(v) = self.short() {
            return write!(f, "{v:04x}");
        }
        let h = format!("{:032x}", self.0);
        write!(
            f,
            "{}-{}-{}-{}-{}",
            &h[..8],
            &h[8..12],
            &h[12..16],
            &h[16..20],
            &h[20..]
        )
    }
}

/// What a host may do with a characteristic (Vol 3 Part G §3.3.1.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Property {
    Read,
    WriteWithoutResponse,
    Write,
    Notify,
    Indicate,
}

impl Property {
    fn parse(text: &str) -> Result<Self> {
        Ok(match text.trim().to_ascii_lowercase().as_str() {
            "read" => Property::Read,
            "write-without-response" | "write-command" => Property::WriteWithoutResponse,
            "write" => Property::Write,
            "notify" => Property::Notify,
            "indicate" => Property::Indicate,
            other => return Err(Error::invalid(format!("unknown characteristic property '{other}': read, write, write-without-response, notify, indicate"))),
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Property::Read => "read",
            Property::WriteWithoutResponse => "write-without-response",
            Property::Write => "write",
            Property::Notify => "notify",
            Property::Indicate => "indicate",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Characteristic {
    pub uuid: Uuid,
    pub properties: Vec<Property>,
    pub value: Vec<u8>,
    /// What the link must be for its value and configuration to be read or written.
    pub security: Security,
    /// Its descriptors other than the Client Characteristic Configuration, which a
    /// characteristic that notifies or indicates gets on its own.
    pub descriptors: Vec<Descriptor>,
}

/// A read-only descriptor of a characteristic (Vol 3 Part G §3.3.3), such as a Characteristic
/// User Description (`2901`) or a HID Report Reference (`2908`).
#[derive(Debug, Clone, PartialEq)]
pub struct Descriptor {
    pub uuid: Uuid,
    pub value: Vec<u8>,
}

/// The security a characteristic asks of the link (Vol 3 Part C §10.3): none, an encrypted
/// link, or one encrypted with a key had by a method that protects against a man in the
/// middle (passkey or numeric comparison, not Just Works).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Security {
    #[default]
    None,
    Encryption,
    Authentication,
}

impl Security {
    pub fn parse(s: &str) -> Result<Self> {
        Ok(match s {
            "none" => Security::None,
            "encryption" => Security::Encryption,
            "authentication" => Security::Authentication,
            _ => {
                return Err(Error::invalid(format!(
                    "'{s}' is not a security requirement: none, encryption or authentication"
                )))
            }
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Security::None => "none",
            Security::Encryption => "encryption",
            Security::Authentication => "authentication",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Service {
    pub uuid: Uuid,
    pub characteristics: Vec<Characteristic>,
}

/// A peripheral's GATT services and advertising, as the agent gave them.
#[derive(Debug, Clone, PartialEq)]
pub struct GattSpec {
    /// The preset's name, or the file it came from.
    pub source: String,
    /// The name it gives itself, if the file or preset has one.
    pub name: Option<String>,
    /// Its GAP appearance (Assigned Numbers §2.6); 0 is unknown.
    pub appearance: u16,
    /// The service UUIDs it advertises.
    pub advertised: Vec<Uuid>,
    /// Its manufacturer-specific data: a company identifier and the data after it.
    pub manufacturer: (u16, Vec<u8>),
    pub services: Vec<Service>,
}

/// The presets `--gatt` takes by name.
pub const PRESETS: &[&str] = &["heart-rate", "battery", "thermometer", "uart"];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSpec {
    name: Option<String>,
    appearance: Option<Value>,
    advertise: Option<RawAdvertise>,
    #[serde(default)]
    services: Vec<RawService>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAdvertise {
    services: Option<Vec<String>>,
    manufacturer: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawService {
    uuid: String,
    #[serde(default)]
    characteristics: Vec<RawCharacteristic>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCharacteristic {
    uuid: String,
    properties: Vec<String>,
    #[serde(default)]
    value: String,
    security: Option<String>,
    #[serde(default)]
    descriptors: Vec<RawDescriptor>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDescriptor {
    uuid: String,
    #[serde(default)]
    value: String,
}

impl GattSpec {
    /// A preset by name, or `None` if there is none of that name.
    pub fn preset(name: &str) -> Option<Self> {
        let c = |uuid: u16, properties: &[Property], value: &[u8]| Characteristic {
            uuid: Uuid::from_u16(uuid),
            properties: properties.to_vec(),
            value: value.to_vec(),
            security: Security::None,
            descriptors: Vec::new(),
        };
        let sig = |uuid: u16, characteristics| (Uuid::from_u16(uuid), characteristics);
        let (title, appearance, services) = match name {
            // Heart Rate Service 1.0: Heart Rate Measurement (flags 0: an 8-bit rate, 72 bpm)
            // and Body Sensor Location (1, chest).
            "heart-rate" => (
                "Heart Rate",
                0x0340,
                vec![sig(
                    0x180D,
                    vec![
                        c(0x2A37, &[Property::Notify], &[0x00, 72]),
                        c(0x2A38, &[Property::Read], &[0x01]),
                    ],
                )],
            ),
            // Battery Service 1.0: Battery Level, 100%.
            "battery" => (
                "Battery",
                0x0000,
                vec![sig(
                    0x180F,
                    vec![c(0x2A19, &[Property::Read, Property::Notify], &[100])],
                )],
            ),
            // Health Thermometer Service 1.0: Temperature Measurement (flags 0, Celsius, as an
            // IEEE 11073 FLOAT: 36.6 is 366 at exponent -1) and Temperature Type (2, body).
            "thermometer" => (
                "Thermometer",
                0x0300,
                vec![sig(
                    0x1809,
                    vec![
                        c(
                            0x2A1C,
                            &[Property::Indicate],
                            &[0x00, 0x6E, 0x01, 0x00, 0xFF],
                        ),
                        c(0x2A1D, &[Property::Read], &[0x02]),
                    ],
                )],
            ),
            // Nordic's UART Service, the vendor service many devices carry serial data over:
            // the host writes to RX (with or without a response) and is notified on TX.
            "uart" => {
                let nus = |n: u128| Uuid(0x6E40_0000_B5A3_F393_E0A9_E50E_24DC_CA9E | n << 96);
                let characteristic = |uuid, properties: &[Property]| Characteristic {
                    uuid,
                    properties: properties.to_vec(),
                    value: Vec::new(),
                    security: Security::None,
                    descriptors: Vec::new(),
                };
                let rx = characteristic(nus(2), &[Property::Write, Property::WriteWithoutResponse]);
                let tx = characteristic(nus(3), &[Property::Notify]);
                ("UART", 0x0000, vec![(nus(1), vec![rx, tx])])
            }
            _ => return None,
        };
        let services: Vec<Service> = services
            .into_iter()
            .map(|(uuid, characteristics)| Service {
                uuid,
                characteristics,
            })
            .collect();
        Some(GattSpec {
            source: name.to_string(),
            name: Some(format!("agent-hardware {title}")),
            appearance,
            advertised: services.iter().map(|s| s.uuid).collect(),
            manufacturer: (COMPANY_TESTING, b"AH".to_vec()),
            services,
        })
    }

    /// A file's JSON. `source` is where it came from, for `get` and for messages.
    pub fn parse(json: &str, source: &str) -> Result<Self> {
        let raw: RawSpec =
            serde_json::from_str(json).map_err(|e| Error::invalid(format!("{source}: {e}")))?;
        let at = |what: String| Error::invalid(format!("{source}: {what}"));
        let mut services = Vec::new();
        for s in raw.services {
            let uuid = Uuid::parse(&s.uuid).map_err(|e| at(e.message))?;
            if uuid.short().is_some_and(|v| BUILT_IN.contains(&v)) {
                return Err(at(format!(
                    "service {uuid} is one every peripheral has, and is added for it: leave it out"
                )));
            }
            let mut characteristics = Vec::new();
            for ch in s.characteristics {
                let uuid = Uuid::parse(&ch.uuid).map_err(|e| at(e.message))?;
                if ch.properties.is_empty() {
                    return Err(at(format!("characteristic {uuid} has no properties")));
                }
                let properties = ch
                    .properties
                    .iter()
                    .map(|p| Property::parse(p))
                    .collect::<Result<Vec<_>>>()
                    .map_err(|e| at(e.message))?;
                let value = parse_hex(&ch.value)
                    .map_err(|e| at(format!("characteristic {uuid}: {}", e.message)))?;
                if value.len() > MAX_VALUE {
                    return Err(at(format!(
                        "characteristic {uuid}'s value is {} bytes; at most {MAX_VALUE}",
                        value.len()
                    )));
                }
                let security = ch
                    .security
                    .as_deref()
                    .map_or(Ok(Security::None), Security::parse)
                    .map_err(|e| at(format!("characteristic {uuid}: {}", e.message)))?;
                let mut descriptors = Vec::new();
                for d in ch.descriptors {
                    let at_descriptor = |what: String| {
                        at(format!(
                            "characteristic {uuid}'s descriptor {}: {what}",
                            d.uuid
                        ))
                    };
                    let duuid = Uuid::parse(&d.uuid).map_err(|e| at_descriptor(e.message))?;
                    if duuid == Uuid::from_u16(CLIENT_CONFIGURATION) {
                        return Err(at_descriptor("a characteristic that notifies or indicates gets its Client Characteristic Configuration on its own: leave it out".into()));
                    }
                    let value = parse_hex(&d.value).map_err(|e| at_descriptor(e.message))?;
                    if value.len() > MAX_VALUE {
                        return Err(at_descriptor(format!(
                            "its value is {} bytes; at most {MAX_VALUE}",
                            value.len()
                        )));
                    }
                    descriptors.push(Descriptor { uuid: duuid, value });
                }
                characteristics.push(Characteristic {
                    uuid,
                    properties,
                    value,
                    security,
                    descriptors,
                });
            }
            services.push(Service {
                uuid,
                characteristics,
            });
        }
        let appearance = match raw.appearance {
            None => 0,
            Some(Value::Number(n)) => n
                .as_u64()
                .and_then(|v| u16::try_from(v).ok())
                .ok_or_else(|| at(format!("appearance {n} is not 0 to 65535")))?,
            Some(Value::String(s)) => {
                let hex = s.trim().strip_prefix("0x").unwrap_or(s.trim());
                u16::from_str_radix(hex, 16)
                    .map_err(|_| at(format!("appearance '{s}' is not a 16-bit number")))?
            }
            Some(other) => return Err(at(format!("appearance {other} is not a number"))),
        };
        let advertise = raw.advertise.unwrap_or(RawAdvertise {
            services: None,
            manufacturer: None,
        });
        let advertised = match advertise.services {
            Some(list) => list
                .iter()
                .map(|u| Uuid::parse(u))
                .collect::<Result<Vec<_>>>()
                .map_err(|e| at(e.message))?,
            None => services.iter().map(|s| s.uuid).collect(),
        };
        let manufacturer = match advertise.manufacturer {
            None => (COMPANY_TESTING, b"AH".to_vec()),
            Some(m) => {
                let (company, data) = m.split_once(':').unwrap_or((&m, ""));
                let company = u16::from_str_radix(company.trim().trim_start_matches("0x"), 16)
                    .map_err(|_| {
                        at(format!(
                            "manufacturer '{m}' is <company id in hex>:<data in hex>, as ffff:0102"
                        ))
                    })?;
                (company, parse_hex(data).map_err(|e| at(e.message))?)
            }
        };
        Ok(GattSpec {
            source: source.to_string(),
            name: raw.name,
            appearance,
            advertised,
            manufacturer,
            services,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uuids_parse_and_print_short_when_they_can() {
        assert_eq!(Uuid::parse("180d").unwrap(), Uuid::from_u16(0x180D));
        assert_eq!(Uuid::parse("0x180D").unwrap().short(), Some(0x180D));
        assert_eq!(
            Uuid::parse("0000180d-0000-1000-8000-00805f9b34fb").unwrap(),
            Uuid::from_u16(0x180D)
        );
        let long = Uuid::parse("12345678-1234-5678-9abc-def012345678").unwrap();
        assert_eq!(long.short(), None);
        assert_eq!(long.to_string(), "12345678-1234-5678-9abc-def012345678");
        assert_eq!(Uuid::from_u16(0x2A37).to_string(), "2a37");
        assert!(Uuid::parse("18d").is_err());
        assert!(Uuid::parse("12345678123456789abcdef012345678zzzz").is_err());
    }

    #[test]
    fn a_uuid_goes_on_the_air_least_significant_first() {
        let b = Uuid::from_u16(0x180D).le_bytes();
        assert_eq!(&b[..4], &[0xFB, 0x34, 0x9B, 0x5F]);
        assert_eq!(&b[12..], &[0x0D, 0x18, 0x00, 0x00]);
    }

    #[test]
    fn presets_advertise_their_services() {
        for name in PRESETS {
            let spec = GattSpec::preset(name).expect("a preset");
            assert_eq!(
                spec.advertised,
                spec.services.iter().map(|s| s.uuid).collect::<Vec<_>>()
            );
            assert_eq!(spec.manufacturer.0, COMPANY_TESTING);
        }
        assert!(GattSpec::preset("toaster").is_none());
    }

    #[test]
    fn the_uart_preset_is_nordics() {
        let spec = GattSpec::preset("uart").unwrap();
        assert_eq!(
            spec.services[0].uuid.to_string(),
            "6e400001-b5a3-f393-e0a9-e50e24dcca9e"
        );
        let [rx, tx] = &spec.services[0].characteristics[..] else {
            panic!("two characteristics")
        };
        assert_eq!(rx.uuid.to_string(), "6e400002-b5a3-f393-e0a9-e50e24dcca9e");
        assert_eq!(tx.uuid.to_string(), "6e400003-b5a3-f393-e0a9-e50e24dcca9e");
        // Its 128-bit service UUID fits in the advertising.
        super::super::Peripheral::new(&spec, "agent-hardware UART", "s", Default::default())
            .unwrap();
    }

    #[test]
    fn a_file_parses() {
        let spec = GattSpec::parse(
            r#"{
                "name": "Thermo",
                "appearance": "0x0300",
                "advertise": { "services": ["1809"], "manufacturer": "ffff:0102" },
                "services": [
                    { "uuid": "1809", "characteristics": [
                        { "uuid": "2a1c", "properties": ["indicate"], "value": "00a00100ff" },
                        { "uuid": "12345678-1234-5678-9abc-def012345678", "properties": ["read", "write"] }
                    ]}
                ]
            }"#,
            "thermo.json",
        )
        .unwrap();
        assert_eq!(spec.name.as_deref(), Some("Thermo"));
        assert_eq!(spec.appearance, 0x0300);
        assert_eq!(spec.manufacturer, (0xFFFF, vec![0x01, 0x02]));
        assert_eq!(
            spec.services[0].characteristics[0].value,
            [0x00, 0xA0, 0x01, 0x00, 0xFF]
        );
        assert_eq!(
            spec.services[0].characteristics[1].properties,
            [Property::Read, Property::Write]
        );
        assert!(spec.services[0].characteristics[1].value.is_empty());
    }

    #[test]
    fn a_file_is_refused_with_where_it_went_wrong() {
        let refused = |json: &str| GattSpec::parse(json, "f.json").unwrap_err().message;
        assert!(refused(r#"{ "services": [{ "uuid": "1800" }] }"#).contains("added for it"));
        assert!(refused(r#"{ "services": [{ "uuid": "180d", "characteristics": [{ "uuid": "2a37", "properties": [] }] }] }"#).contains("no properties"));
        assert!(refused(r#"{ "services": [{ "uuid": "180d", "characteristics": [{ "uuid": "2a37", "properties": ["fly"] }] }] }"#).contains("unknown characteristic property"));
        assert!(refused(r#"{ "services": [{ "uuid": "180d", "characteristics": [{ "uuid": "2a37", "properties": ["read"], "value": "abc" }] }] }"#).contains("hex"));
        assert!(refused(r#"{ "sevrices": [] }"#).starts_with("f.json: unknown field"));
    }
}
