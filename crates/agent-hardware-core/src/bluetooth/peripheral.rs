//! A BLE peripheral as the air carries it: its address and what it advertises (Core 5.4,
//! Vol 6 Part B §2.3.1, and the Core Specification Supplement, Part A, for the data's
//! structures), with its GATT server and Security Manager.

use super::att::Database;
use super::gatt::{GattSpec, Security, Uuid};
use super::hog::HidReports;
use super::smp::{Io, PairingConfig, Smp};
use super::{address_text, bluetooth_address};
use crate::{Error, Result};
use serde_json::{json, Value};

/// Legacy advertising and scan response data hold 31 octets each (Vol 6 Part B §2.3.1.1).
const MAX_DATA: usize = 31;
/// How often it advertises: 100 ms, as a device that wants to be found quickly does.
pub const ADVERTISING_INTERVAL_US: u64 = 100_000;
/// The signal strength a scan reports for it, in dBm: a device a metre or two away.
pub const DEFAULT_RSSI: i8 = -50;

// AD types (Assigned Numbers §2.3).
const AD_FLAGS: u8 = 0x01;
const AD_UUID16_COMPLETE: u8 = 0x03;
const AD_UUID128_COMPLETE: u8 = 0x07;
const AD_NAME_SHORT: u8 = 0x08;
const AD_NAME_COMPLETE: u8 = 0x09;
const AD_APPEARANCE: u8 = 0x19;
const AD_MANUFACTURER: u8 = 0xFF;
/// LE General Discoverable Mode, BR/EDR Not Supported (Supplement Part A §1.3).
const FLAGS: u8 = 0x06;

/// A peripheral in range of an adapter.
#[derive(Debug, Clone)]
pub struct Peripheral {
    address: [u8; 6],
    advertising_data: Vec<u8>,
    scan_response: Vec<u8>,
    rssi: i8,
    gatt: Database,
    smp: Smp,
    /// Its HID reports, if it is a HID peripheral.
    hid: Option<HidReports>,
}

impl Peripheral {
    /// The peripheral `spec` describes, called `name`, its address made from its `serial`.
    /// Refused when what it advertises does not fit.
    pub fn new(spec: &GattSpec, name: &str, serial: &str, pairing: PairingConfig) -> Result<Self> {
        let mut address = bluetooth_address(serial);
        // A static random address: its two most significant bits are 1 (Vol 6 Part B
        // §1.3.2.1). The rest come from the serial, so it is the same each plug.
        address[0] |= 0xC0;
        let advertising_data = advertising_data(spec)?;
        // Just Works gives no protection against a man in the middle, and it is all a device
        // with no input or output can pair by (Vol 3 Part H §2.3.5.1).
        let authenticated = spec
            .services
            .iter()
            .flat_map(|s| &s.characteristics)
            .find(|c| c.security == Security::Authentication);
        if let (Io::NoInputNoOutput, Some(c)) = (pairing.io, authenticated) {
            return Err(Error::invalid(format!(
                "{}: characteristic {} asks for authentication, which a peripheral with no input or output cannot give, as it pairs by Just Works: plug it with --io display, yes-no, keyboard or keyboard-display",
                spec.source, c.uuid
            )));
        }
        let gatt = Database::new(spec, name);
        Ok(Peripheral {
            address,
            advertising_data,
            scan_response: scan_response(name),
            rssi: DEFAULT_RSSI,
            hid: HidReports::of(&gatt),
            gatt,
            smp: Smp::new(pairing),
        })
    }

    /// Its address, most significant octet first. It is a static random address.
    pub fn address(&self) -> [u8; 6] {
        self.address
    }

    pub fn advertising_data(&self) -> &[u8] {
        &self.advertising_data
    }

    pub fn scan_response(&self) -> &[u8] {
        &self.scan_response
    }

    pub fn rssi(&self) -> i8 {
        self.rssi
    }

    pub fn set_rssi(&mut self, dbm: i8) {
        self.rssi = dbm;
    }

    /// Its GATT server, which a connected host reads and writes.
    pub fn gatt(&mut self) -> &mut Database {
        &mut self.gatt
    }

    /// Its Security Manager, which pairs with a host and keeps the bond.
    pub fn smp(&mut self) -> &mut Smp {
        &mut self.smp
    }

    /// Both, for a frame that may go to either.
    pub fn servers(&mut self) -> (&mut Database, &mut Smp) {
        (&mut self.gatt, &mut self.smp)
    }

    /// A HID peripheral's input report, as a notification for the host, as
    /// [`Database::notify`] makes it. `mtu` is `None` with no host connected.
    pub fn input_report(
        &mut self,
        report: &[u8],
        mtu: Option<u16>,
    ) -> Result<std::result::Result<(&'static str, Vec<u8>), String>> {
        let Some(hid) = self.hid else {
            return Err(Error::internal("this peripheral has no HID service"));
        };
        self.gatt.notify(hid.input, Some(report), mtu)
    }

    /// A HID keyboard's output report, as the host last wrote it: its LEDs.
    pub fn output_report(&self) -> Option<&[u8]> {
        Some(self.gatt.value(self.hid?.output?))
    }

    /// How it pairs, and its bond, for `get`.
    pub fn pairing_observed(&self) -> Value {
        self.smp.observed()
    }

    /// What the host has done with its GATT server.
    pub fn gatt_observed(&self) -> Value {
        self.gatt.observed()
    }

    /// Fixed at plug, for `get`.
    pub fn details(&self) -> Value {
        json!({
            "address": address_text(&self.address),
            "address_type": "random static",
            "advertising_data": hex(&self.advertising_data),
            "scan_response": hex(&self.scan_response),
            "services": self.gatt.layout(),
            "io": self.smp.config().io.name(),
            "secure_connections": self.smp.config().secure_connections,
        })
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn structure(out: &mut Vec<u8>, kind: u8, data: &[u8]) {
    out.push(1 + data.len() as u8);
    out.push(kind);
    out.extend_from_slice(data);
}

/// Flags, the service UUIDs, the appearance and the manufacturer's data.
fn advertising_data(spec: &GattSpec) -> Result<Vec<u8>> {
    let mut d = Vec::new();
    structure(&mut d, AD_FLAGS, &[FLAGS]);
    let short: Vec<u8> = spec
        .advertised
        .iter()
        .filter_map(|u| u.short())
        .flat_map(u16::to_le_bytes)
        .collect();
    if !short.is_empty() {
        structure(&mut d, AD_UUID16_COMPLETE, &short);
    }
    let long: Vec<u8> = spec
        .advertised
        .iter()
        .filter(|u| u.short().is_none())
        .flat_map(|u| Uuid::le_bytes(*u))
        .collect();
    if !long.is_empty() {
        structure(&mut d, AD_UUID128_COMPLETE, &long);
    }
    if spec.appearance != 0 {
        structure(&mut d, AD_APPEARANCE, &spec.appearance.to_le_bytes());
    }
    let (company, data) = &spec.manufacturer;
    structure(
        &mut d,
        AD_MANUFACTURER,
        &[&company.to_le_bytes()[..], data].concat(),
    );
    if d.len() > MAX_DATA {
        return Err(Error::invalid(format!(
            "{}: what it advertises (flags, service UUIDs, appearance, manufacturer data) is {} bytes, and advertising holds {MAX_DATA}: list fewer services in advertise.services, or shorten the manufacturer data",
            spec.source,
            d.len()
        ))
        .with_details(json!({ "advertising_data": hex(&d) })));
    }
    Ok(d)
}

/// Its name, in the scan response: complete if it fits, else as much as fits, marked short
/// (Supplement Part A §1.2).
fn scan_response(name: &str) -> Vec<u8> {
    let room = MAX_DATA - 2;
    let mut d = Vec::new();
    if name.len() <= room {
        structure(&mut d, AD_NAME_COMPLETE, name.as_bytes());
        return d;
    }
    let cut = (0..=room)
        .rev()
        .find(|&i| name.is_char_boundary(i))
        .unwrap_or(0);
    structure(&mut d, AD_NAME_SHORT, &name.as_bytes()[..cut]);
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_heart_rate_sensor_advertises_its_service() {
        let spec = GattSpec::preset("heart-rate").unwrap();
        let p = Peripheral::new(
            &spec,
            "agent-hardware Heart Rate",
            "AH0001-ble1",
            PairingConfig::default(),
        )
        .unwrap();
        // Flags; 180d; appearance 0x0340; company ffff, "AH".
        assert_eq!(
            p.advertising_data(),
            [
                2, 0x01, 0x06, 3, 0x03, 0x0D, 0x18, 3, 0x19, 0x40, 0x03, 5, 0xFF, 0xFF, 0xFF, b'A',
                b'H'
            ]
        );
        assert_eq!(&p.scan_response()[..2], &[26, AD_NAME_COMPLETE]);
        assert_eq!(&p.scan_response()[2..], b"agent-hardware Heart Rate");
        assert_eq!(p.address()[0] & 0xC0, 0xC0, "static random");
    }

    #[test]
    fn authentication_needs_a_way_to_pair_with_it() {
        let json = r#"{ "services": [ { "uuid": "aaaa", "characteristics": [ { "uuid": "cccc", "properties": ["read"], "security": "authentication" } ] } ] }"#;
        let spec = GattSpec::parse(json, "auth.json").unwrap();
        let e = Peripheral::new(&spec, "x", "s", PairingConfig::default()).unwrap_err();
        assert!(e.message.contains("--io display"), "{}", e.message);
        Peripheral::new(
            &spec,
            "x",
            "s",
            PairingConfig {
                io: Io::DisplayOnly,
                secure_connections: true,
            },
        )
        .unwrap();
    }

    #[test]
    fn a_long_name_is_shortened() {
        let spec = GattSpec::preset("battery").unwrap();
        let p = Peripheral::new(
            &spec,
            "agent-hardware Battery With A Very Long Name",
            "s",
            PairingConfig::default(),
        )
        .unwrap();
        assert_eq!(p.scan_response().len(), MAX_DATA);
        assert_eq!(p.scan_response()[1], AD_NAME_SHORT);
    }

    #[test]
    fn too_much_to_advertise_is_refused() {
        let json = r#"{ "services": [
            { "uuid": "12345678-1234-5678-9abc-def012345678" },
            { "uuid": "12345678-1234-5678-9abc-def012345679" }
        ] }"#;
        let spec = GattSpec::parse(json, "big.json").unwrap();
        let e = Peripheral::new(&spec, "x", "s", PairingConfig::default()).unwrap_err();
        assert!(e.message.contains("advertising holds 31"), "{}", e.message);
    }
}
