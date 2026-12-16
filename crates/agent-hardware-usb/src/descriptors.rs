//! Byte-exact USB descriptors (USB 2.0 spec, chapter 9; HID 1.11, section 6.2).

pub const DT_DEVICE: u8 = 0x01;
pub const DT_CONFIGURATION: u8 = 0x02;
pub const DT_STRING: u8 = 0x03;
pub const DT_INTERFACE: u8 = 0x04;
pub const DT_ENDPOINT: u8 = 0x05;
pub const DT_HID: u8 = 0x21;
pub const DT_HID_REPORT: u8 = 0x22;

pub const STRING_MANUFACTURER: u8 = 1;
pub const STRING_PRODUCT: u8 = 2;
pub const STRING_SERIAL: u8 = 3;

/// Identity strings and ids shared by every descriptor of one device.
#[derive(Debug, Clone)]
pub struct Identity {
    pub vendor_id: u16,
    pub product_id: u16,
    /// Device release number, BCD.
    pub bcd_device: u16,
    pub manufacturer: String,
    pub product: String,
    pub serial: String,
}

/// An 18-byte USB 2.0 device descriptor. Class 0 declares the class per interface; a
/// composite device with an interface association uses 0xEF/0x02/0x01. `bcdUSB` 0x0200 keeps
/// hosts from asking for a BOS descriptor.
pub fn device(
    id: &Identity,
    max_packet_size0: u8,
    class: u8,
    subclass: u8,
    protocol: u8,
) -> Vec<u8> {
    let mut d = vec![18, DT_DEVICE];
    d.extend_from_slice(&0x0200u16.to_le_bytes());
    d.extend_from_slice(&[class, subclass, protocol, max_packet_size0]);
    d.extend_from_slice(&id.vendor_id.to_le_bytes());
    d.extend_from_slice(&id.product_id.to_le_bytes());
    d.extend_from_slice(&id.bcd_device.to_le_bytes());
    d.extend_from_slice(&[STRING_MANUFACTURER, STRING_PRODUCT, STRING_SERIAL, 1]);
    d
}

#[derive(Debug, Clone, Copy)]
pub struct HidInterface {
    pub subclass: u8,
    pub protocol: u8,
    pub report_descriptor_len: u16,
    /// Interrupt IN endpoint number (without the direction bit).
    pub endpoint: u8,
    pub max_packet: u16,
    /// Polling interval in frames (milliseconds at full speed).
    pub interval: u8,
    /// An interrupt OUT endpoint number, for a device whose host sends output reports on
    /// one (HID 1.11 §4.4: optional; without it they go by SET_REPORT). A game controller's
    /// driver sends rumble and lights there.
    pub out_endpoint: Option<u8>,
}

/// Configuration 1: one HID interface with an interrupt IN endpoint, and an interrupt OUT one
/// where it has one; bus powered, 100 mA.
pub fn hid_configuration(hid: &HidInterface) -> Vec<u8> {
    let mut body = Vec::with_capacity(32);
    // Interface 0, alt 0, its endpoints, class HID.
    let endpoints = 1 + hid.out_endpoint.is_some() as u8;
    body.extend_from_slice(&[
        9,
        DT_INTERFACE,
        0,
        0,
        endpoints,
        0x03,
        hid.subclass,
        hid.protocol,
        0,
    ]);
    body.extend_from_slice(&hid_descriptor(hid.report_descriptor_len));
    body.extend_from_slice(&[7, DT_ENDPOINT, 0x80 | hid.endpoint, 0x03]);
    body.extend_from_slice(&hid.max_packet.to_le_bytes());
    body.push(hid.interval);
    if let Some(out) = hid.out_endpoint {
        body.extend_from_slice(&[7, DT_ENDPOINT, out, 0x03]);
        body.extend_from_slice(&hid.max_packet.to_le_bytes());
        body.push(hid.interval);
    }

    let total = (9 + body.len()) as u16;
    let mut d = vec![9, DT_CONFIGURATION];
    d.extend_from_slice(&total.to_le_bytes());
    d.extend_from_slice(&[1, 1, 0, 0x80, 50]);
    d.extend_from_slice(&body);
    d
}

/// The 9-byte HID class descriptor naming one report descriptor.
pub fn hid_descriptor(report_descriptor_len: u16) -> [u8; 9] {
    let len = report_descriptor_len.to_le_bytes();
    [
        9,
        DT_HID,
        0x11,
        0x01,
        0x00,
        1,
        DT_HID_REPORT,
        len[0],
        len[1],
    ]
}

/// String descriptor `index`: 0 is the language list (US English), the rest UTF-16LE text.
pub fn string(id: &Identity, index: u8) -> Option<Vec<u8>> {
    let text = match index {
        0 => return Some(vec![4, DT_STRING, 0x09, 0x04]),
        STRING_MANUFACTURER => &id.manufacturer,
        STRING_PRODUCT => &id.product,
        STRING_SERIAL => &id.serial,
        _ => return None,
    };
    Some(text_string(text))
}

/// A string descriptor holding `text` as UTF-16LE, for a device's strings past the three of
/// its [`Identity`].
pub fn text_string(text: &str) -> Vec<u8> {
    let units: Vec<u16> = text.encode_utf16().take(126).collect();
    let mut d = vec![(2 + units.len() * 2) as u8, DT_STRING];
    for unit in units {
        d.extend_from_slice(&unit.to_le_bytes());
    }
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity() -> Identity {
        Identity {
            vendor_id: 0x1209,
            product_id: 0x0001,
            bcd_device: 0x0100,
            manufacturer: "agent-hardware".into(),
            product: "agent-hardware Keyboard".into(),
            serial: "AH-kbd1".into(),
        }
    }

    #[test]
    fn device_descriptor_layout() {
        let d = device(&identity(), 64, 0, 0, 0);
        assert_eq!(d.len(), 18);
        assert_eq!(&d[8..12], &[0x09, 0x12, 0x01, 0x00]);
        assert_eq!(d[7], 64);
    }

    #[test]
    fn configuration_total_length() {
        let c = hid_configuration(&HidInterface {
            subclass: 1,
            protocol: 1,
            report_descriptor_len: 63,
            endpoint: 1,
            max_packet: 8,
            interval: 1,
            out_endpoint: None,
        });
        assert_eq!(c.len(), 34);
        assert_eq!(u16::from_le_bytes([c[2], c[3]]), 34);
        assert_eq!(c[18 + 7], 63); // wDescriptorLength low byte inside the HID descriptor
    }

    #[test]
    fn strings() {
        let s = string(&identity(), STRING_SERIAL).unwrap();
        assert_eq!(s[0] as usize, s.len());
        assert_eq!(&s[2..4], &[b'A', 0]);
        assert!(string(&identity(), 9).is_none());
    }
}
