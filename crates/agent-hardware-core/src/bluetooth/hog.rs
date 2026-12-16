//! HID over GATT (HOGP 1.0, with the HID Service 1.0, HIDS): a keyboard or a mouse as a BLE
//! peripheral. Its HID Service carries the report map a USB keyboard or mouse has, and each
//! input report goes to the host as a notification of its input Report characteristic. A host
//! that writes the output report (a keyboard's LEDs) writes its output Report characteristic.
//! HOGP 1.0 §5 also asks for a Battery Service and a Device Information Service with a PnP ID.

use super::att::Database;
use super::gatt::{
    Characteristic, Descriptor, GattSpec, Property, Security, Service, Uuid, COMPANY_TESTING,
};

// Services and characteristics (Assigned Numbers §3.4, §3.8), and descriptors (§3.7).
const HID_SERVICE: u16 = 0x1812;
const BATTERY_SERVICE: u16 = 0x180F;
const DEVICE_INFORMATION: u16 = 0x180A;
const BATTERY_LEVEL: u16 = 0x2A19;
const MANUFACTURER_NAME: u16 = 0x2A29;
const PNP_ID: u16 = 0x2A50;
const HID_INFORMATION: u16 = 0x2A4A;
const REPORT_MAP: u16 = 0x2A4B;
const HID_CONTROL_POINT: u16 = 0x2A4C;
const REPORT: u16 = 0x2A4D;
const EXTERNAL_REPORT_REFERENCE: u16 = 0x2907;
const REPORT_REFERENCE: u16 = 0x2908;
// Report types in a Report Reference (HIDS 1.0 §3.6.1).
const INPUT_REPORT: u8 = 1;
const OUTPUT_REPORT: u8 = 2;
/// The ID of the input and the output report, in the report map and each Report Reference. One
/// report of each type needs no ID, but BlueZ 5.72 takes the first octet of an output report
/// for its ID even when the map has none. It then drops every LED report but 0, which matches
/// the ID 0 of a map without IDs. The values on the air carry no ID.
const REPORT_ID: u8 = 1;
/// The PnP ID's Vendor ID Source: the USB Implementers Forum (DIS 1.1 §3.9.1.1).
const USB_VENDOR_IDS: u8 = 0x02;

/// What the HID peripheral is, which decides its appearance and its reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HidRole {
    Keyboard,
    Mouse,
}

/// A HID peripheral's report map and ids, as its USB form has them.
#[derive(Debug, Clone, PartialEq)]
pub struct HidProfile {
    pub role: HidRole,
    /// The HID report descriptor (HID 1.11 §6.2.2), with no report IDs: the BLE form adds one.
    pub report_map: Vec<u8>,
    /// The input report with nothing pressed, which a host that reads it before any
    /// notification gets.
    pub idle_report: Vec<u8>,
    pub vendor_id: u16,
    pub product_id: u16,
    pub version: u16,
}

/// A USB report map with its reports numbered [`REPORT_ID`]: a Report ID item (HID 1.11
/// §6.2.2.7) right after the Application collection opens. It is a global item, so it holds
/// for the whole map.
fn numbered(map: &[u8]) -> Vec<u8> {
    const APPLICATION_COLLECTION: [u8; 2] = [0xA1, 0x01];
    let opened = map
        .windows(2)
        .position(|w| w == APPLICATION_COLLECTION)
        .expect("a report map has an Application collection")
        + 2;
    [&map[..opened], &[0x85, REPORT_ID], &map[opened..]].concat()
}

impl GattSpec {
    /// The GATT services of a HID peripheral, called `name`. Its HID Service asks for an
    /// encrypted link, as HOGP 1.0 §6.1 has a HID device do, so a host pairs before it uses it.
    pub fn hid(profile: &HidProfile, name: &str) -> GattSpec {
        let characteristic =
            |uuid: u16,
             properties: &[Property],
             value: Vec<u8>,
             security,
             descriptors: Vec<Descriptor>| Characteristic {
                uuid: Uuid::from_u16(uuid),
                properties: properties.to_vec(),
                value,
                security,
                descriptors,
            };
        let reference = |kind: u8| {
            vec![Descriptor {
                uuid: Uuid::from_u16(REPORT_REFERENCE),
                value: vec![REPORT_ID, kind],
            }]
        };
        let encrypted = Security::Encryption;
        let mut hid = vec![
            // The Battery Level belongs with the HID device: the report map says so with an
            // External Report Reference to it (HIDS 1.0 §3.5.1).
            characteristic(
                REPORT_MAP,
                &[Property::Read],
                numbered(&profile.report_map),
                encrypted,
                vec![Descriptor {
                    uuid: Uuid::from_u16(EXTERNAL_REPORT_REFERENCE),
                    value: BATTERY_LEVEL.to_le_bytes().to_vec(),
                }],
            ),
            // bcdHID 1.11, no country, and normally connectable (HIDS 1.0 §3.7).
            characteristic(
                HID_INFORMATION,
                &[Property::Read],
                vec![0x11, 0x01, 0x00, 0x02],
                encrypted,
                Vec::new(),
            ),
            // Suspend and Exit Suspend, which the host writes (HIDS 1.0 §3.8).
            characteristic(
                HID_CONTROL_POINT,
                &[Property::WriteWithoutResponse],
                vec![0],
                encrypted,
                Vec::new(),
            ),
            characteristic(
                REPORT,
                &[Property::Read, Property::Notify],
                profile.idle_report.clone(),
                encrypted,
                reference(INPUT_REPORT),
            ),
        ];
        let appearance = match profile.role {
            // The keyboard's LEDs: its output report, which the host reads and writes.
            HidRole::Keyboard => {
                hid.push(characteristic(
                    REPORT,
                    &[
                        Property::Read,
                        Property::Write,
                        Property::WriteWithoutResponse,
                    ],
                    vec![0],
                    encrypted,
                    reference(OUTPUT_REPORT),
                ));
                0x03C1
            }
            HidRole::Mouse => 0x03C2,
        };
        let mut pnp = vec![USB_VENDOR_IDS];
        for v in [profile.vendor_id, profile.product_id, profile.version] {
            pnp.extend_from_slice(&v.to_le_bytes());
        }
        let services = vec![
            Service {
                uuid: Uuid::from_u16(HID_SERVICE),
                characteristics: hid,
            },
            Service {
                uuid: Uuid::from_u16(BATTERY_SERVICE),
                characteristics: vec![characteristic(
                    BATTERY_LEVEL,
                    &[Property::Read, Property::Notify],
                    vec![100],
                    Security::None,
                    Vec::new(),
                )],
            },
            Service {
                uuid: Uuid::from_u16(DEVICE_INFORMATION),
                characteristics: vec![
                    characteristic(
                        MANUFACTURER_NAME,
                        &[Property::Read],
                        b"agent-hardware".to_vec(),
                        Security::None,
                        Vec::new(),
                    ),
                    characteristic(PNP_ID, &[Property::Read], pnp, Security::None, Vec::new()),
                ],
            },
        ];
        GattSpec {
            source: match profile.role {
                HidRole::Keyboard => "keyboard".into(),
                HidRole::Mouse => "mouse".into(),
            },
            name: Some(name.to_string()),
            appearance,
            advertised: vec![Uuid::from_u16(HID_SERVICE)],
            manufacturer: (COMPANY_TESTING, b"AH".to_vec()),
            services,
        }
    }
}

/// Where a HID peripheral's reports are in its GATT database.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HidReports {
    /// The input Report characteristic.
    pub input: usize,
    /// The output Report characteristic, if it has one (a keyboard).
    pub output: Option<usize>,
}

impl HidReports {
    /// The reports of a database built by [`GattSpec::hid`]; `None` for any other.
    pub fn of(db: &Database) -> Option<Self> {
        let find = |kind: u8| {
            db.find(
                Uuid::from_u16(REPORT),
                Uuid::from_u16(REPORT_REFERENCE),
                &[REPORT_ID, kind],
            )
        };
        Some(HidReports {
            input: find(INPUT_REPORT)?,
            output: find(OUTPUT_REPORT),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bluetooth::att::DEFAULT_MTU;

    fn keyboard() -> HidProfile {
        HidProfile {
            role: HidRole::Keyboard,
            report_map: vec![0x05, 0x01, 0x09, 0x06, 0xA1, 0x01, 0xC0],
            idle_report: vec![0; 8],
            vendor_id: 0x1209,
            product_id: 0x0001,
            version: 0x0100,
        }
    }

    #[test]
    fn a_keyboard_has_the_hid_battery_and_device_information_services() {
        let spec = GattSpec::hid(&keyboard(), "agent-hardware Keyboard");
        assert_eq!(spec.appearance, 0x03C1);
        assert_eq!(spec.advertised, [Uuid::from_u16(0x1812)]);
        let db = Database::new(&spec, "agent-hardware Keyboard");
        let layout = db.layout();
        let uuids: Vec<&str> = layout
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["uuid"].as_str().unwrap())
            .collect();
        assert_eq!(
            uuids,
            ["1800", "1801", "1812", "180f", "180a"],
            "its own Device Information, with the PnP ID"
        );
        let reports = HidReports::of(&db).unwrap();
        assert_eq!(db.value(reports.input), [0; 8]);
        assert_eq!(db.value(reports.output.unwrap()), [0]);
        let o = db.observed();
        assert_eq!(o["subscribed"], serde_json::json!({}));
    }

    #[test]
    fn the_report_map_numbers_the_reports() {
        assert_eq!(
            numbered(&keyboard().report_map),
            [0x05, 0x01, 0x09, 0x06, 0xA1, 0x01, 0x85, 0x01, 0xC0]
        );
    }

    #[test]
    fn input_reports_are_notified_once_the_host_subscribes_over_an_encrypted_link() {
        let mut db = Database::new(&GattSpec::hid(&keyboard(), "k"), "k");
        let input = HidReports::of(&db).unwrap().input;
        assert!(db
            .notify(input, Some(&[0, 0, 4, 0, 0, 0, 0, 0]), Some(DEFAULT_MTU))
            .unwrap()
            .unwrap_err()
            .contains("asks for encryption"));
        db.set_link(crate::bluetooth::att::LinkSecurity {
            encrypted: true,
            authenticated: false,
            bonded: true,
        });
        assert!(db
            .notify(input, None, Some(DEFAULT_MTU))
            .unwrap()
            .unwrap_err()
            .contains("not subscribed"));
    }

    #[test]
    fn a_mouse_has_no_output_report() {
        let mouse = HidProfile {
            role: HidRole::Mouse,
            ..keyboard()
        };
        let db = Database::new(&GattSpec::hid(&mouse, "m"), "m");
        assert_eq!(HidReports::of(&db).unwrap().output, None);
        assert_eq!(GattSpec::hid(&mouse, "m").appearance, 0x03C2);
    }
}
