//! Bluetooth: an adapter whose radio the daemon runs. [`HciController`] is the adapter's
//! controller as its host sees it over HCI, whatever carries the HCI packets to the host (a USB
//! Bluetooth function, a VM's USB redirection). The host's own Bluetooth stack (BlueZ, Windows'
//! stack) runs above it, unchanged. A [`Peripheral`], made from a [`GattSpec`], is a device in
//! range of it.
//!
//! Nothing here keeps time by itself: the caller passes the time in microseconds, so the code
//! builds for wasm.

mod aap;
mod att;
mod avdtp;
mod avrcp;
mod classic;
mod command;
pub mod crypto;
mod earbuds;
mod gatt;
mod hci;
mod hfp;
mod hog;
mod l2cap;
mod peripheral;
mod resample;
mod rfcomm;
mod sbc;
mod sdp;
mod smp;

pub use classic::ClassicPeripheral;
pub use command::{att_error_name, BleCommand, CharacteristicName, ATT_ERRORS};
pub use earbuds::EarbudsSpec;
pub use gatt::{Characteristic, Descriptor, GattSpec, Property, Security, Service, Uuid, PRESETS};
pub use hci::HciController;
pub use hog::{HidProfile, HidReports, HidRole};
pub use peripheral::Peripheral;
pub use smp::{Io, PairingConfig};

use crate::Result;
use serde_json::Value;

/// An adapter's radio, as a peripheral plugged onto it reaches it.
pub trait Radio: Send + Sync {
    /// Put a peripheral in range, under its device id.
    fn add(&self, id: &str, peripheral: Peripheral) -> Result<()>;
    /// Take it out of range.
    fn remove(&self, id: &str);
    /// What the host has had of it, for its `get`; `None` once it is out of range.
    fn observed(&self, id: &str) -> Option<Value>;
    /// What `ble <id> <words>` asks of it. Returns what came of it.
    fn command(&self, id: &str, command: &BleCommand) -> Result<Value>;
    /// Send a HID peripheral's input report to the host, as a notification. Returns what
    /// came of it, as `notify` does.
    fn input_report(&self, id: &str, report: &[u8]) -> Result<Value>;
    /// Put a Classic peripheral in range, under its device id.
    fn add_classic(&self, id: &str, peripheral: ClassicPeripheral) -> Result<()>;
    /// Bytes for the host's end of a Classic serial port, sent as the host's credits allow.
    fn serial_send(&self, id: &str, data: &[u8]);
    /// A Classic serial port's modem lines and line events, for the host.
    fn serial_signal(&self, id: &str, lines: crate::ModemLines, events: &[crate::LineEvent]);
    /// A button pressed or released on Classic earbuds: what it sent the host.
    fn headset_button(&self, id: &str, button: crate::HeadsetButton, down: bool) -> Result<Value>;
    /// Classic earbuds' battery changed: they tell a connected host.
    fn headset_battery(&self, id: &str, battery: crate::PeripheralBattery) -> Result<()>;
    /// Classic earbuds moved in or out of the ears: they tell a connected host.
    fn headset_wear(&self, id: &str, wear: crate::Wear) -> Result<()>;
}

/// A Bluetooth address made from a device's serial: the same device gets the same address each
/// time, and two devices different ones. A host keeps what it learned about an address (a
/// pairing, an adapter's settings, a pad's driver state), so a new address every plug would
/// leave it more of those each time, and drivers refuse a second pad with an address they
/// already have (hid-playstation's `ps_devices_list_add`). Byte 0 is the first octet printed;
/// it is locally administered and unicast (IEEE 802 §8.2.2: bit 1 set, bit 0 clear).
pub fn bluetooth_address(serial: &str) -> [u8; 6] {
    let b = fnv1a(serial).to_be_bytes();
    [(b[0] & 0xFC) | 0x02, b[1], b[2], b[3], b[4], b[5]]
}

/// FNV-1a, 64-bit: stable across builds and platforms, unlike std's hasher.
fn fnv1a(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// An address as it is printed: `02:1A:...`, most significant octet first.
pub fn address_text(address: &[u8; 6]) -> String {
    address
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

/// RFCOMM's frame check, for the controller's tests.
#[cfg(test)]
pub(crate) fn rfcomm_check(data: &[u8]) -> u8 {
    rfcomm::check(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn address_is_stable_and_local() {
        let a = bluetooth_address("AH0001-pad1");
        assert_eq!(a, bluetooth_address("AH0001-pad1"));
        assert_ne!(a, bluetooth_address("AH0001-pad2"));
        assert_eq!(a[0] & 0x03, 0x02, "locally administered and unicast");
    }

    #[test]
    fn address_prints_first_octet_first() {
        assert_eq!(
            address_text(&[0x02, 0x1a, 0x00, 0xff, 0x10, 0x01]),
            "02:1A:00:FF:10:01"
        );
    }
}
