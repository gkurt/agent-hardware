//! Microsoft OS 1.0 descriptors ("Microsoft OS Descriptors", OS_Desc_Intro, OS_Desc_CompatID
//! and OS_Desc_Ext_Prop): how a device tells Windows which of its own drivers to bind to a
//! vendor-specific interface. The string at index 0xEE names the vendor request that returns
//! the rest.

use crate::descriptors;
use crate::server::{ControlReply, Setup};

const STRING_INDEX: u8 = 0xEE;
const VENDOR_CODE: u8 = 0x90;
const EXTENDED_COMPAT_ID: u16 = 0x0004;
const EXTENDED_PROPERTIES: u16 = 0x0005;

/// The driver Windows is asked for, and the interface it is for.
#[derive(Debug, Clone, Copy)]
pub struct MsOs {
    pub interface: u8,
    /// The compatible id, padded with zeros.
    pub compatible_id: &'static [u8; 8],
    /// The device interface class programs find the interface by, which WinUSB registers; the
    /// other drivers have their own.
    pub interface_guid: Option<&'static str>,
}

impl MsOs {
    /// The answer to `setup` if it asks for one of these descriptors.
    pub fn control(&self, setup: Setup) -> Option<ControlReply> {
        const GET_DESCRIPTOR: u8 = 0x06;
        match (setup.kind(), setup.recipient(), setup.request) {
            (0, 0, GET_DESCRIPTOR)
                if setup.value
                    == (u16::from(descriptors::DT_STRING) << 8) | u16::from(STRING_INDEX) =>
            {
                Some(ControlReply::Data(string()))
            }
            // Asked of the device or of the interface, as hosts differ.
            (2, 0 | 1, VENDOR_CODE) => match (setup.index, self.interface_guid) {
                (EXTENDED_COMPAT_ID, _) => Some(ControlReply::Data(self.compat_id())),
                // The interface is the low byte of wValue.
                (EXTENDED_PROPERTIES, Some(guid))
                    if setup.value.to_le_bytes()[0] == self.interface =>
                {
                    Some(ControlReply::Data(properties(guid)))
                }
                _ => Some(ControlReply::Stall),
            },
            _ => None,
        }
    }

    /// The extended compat id descriptor: a 16-byte header and one function section.
    fn compat_id(&self) -> Vec<u8> {
        let mut d = Vec::with_capacity(40);
        d.extend_from_slice(&40u32.to_le_bytes());
        d.extend_from_slice(&0x0100u16.to_le_bytes());
        d.extend_from_slice(&EXTENDED_COMPAT_ID.to_le_bytes());
        d.push(1);
        d.extend_from_slice(&[0; 7]);
        d.extend_from_slice(&[self.interface, 1]);
        d.extend_from_slice(self.compatible_id);
        d.extend_from_slice(&[0; 8]);
        d.extend_from_slice(&[0; 6]);
        d
    }
}

/// String 0xEE: "MSFT100", then the vendor request code for the OS feature descriptors.
fn string() -> Vec<u8> {
    let mut d = vec![18, descriptors::DT_STRING];
    d.extend(utf16("MSFT100"));
    d.extend_from_slice(&[VENDOR_CODE, 0]);
    d
}

/// The extended properties descriptor: a 10-byte header and one property, the registry value
/// `DeviceInterfaceGUIDs` (type 7, REG_MULTI_SZ).
fn properties(guid: &str) -> Vec<u8> {
    let name: Vec<u8> = utf16("DeviceInterfaceGUIDs\0").collect();
    let data: Vec<u8> = utf16(guid).chain(utf16("\0\0")).collect();
    let mut property = Vec::new();
    property.extend_from_slice(&7u32.to_le_bytes());
    property.extend_from_slice(&(name.len() as u16).to_le_bytes());
    property.extend_from_slice(&name);
    property.extend_from_slice(&(data.len() as u32).to_le_bytes());
    property.extend_from_slice(&data);
    let size = property.len() as u32 + 4;
    let mut d = (10 + size).to_le_bytes().to_vec();
    d.extend_from_slice(&0x0100u16.to_le_bytes());
    d.extend_from_slice(&EXTENDED_PROPERTIES.to_le_bytes());
    d.extend_from_slice(&1u16.to_le_bytes());
    d.extend_from_slice(&size.to_le_bytes());
    d.extend_from_slice(&property);
    d
}

fn utf16(text: &str) -> impl Iterator<Item = u8> + '_ {
    text.encode_utf16().flat_map(u16::to_le_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINUSB: MsOs = MsOs {
        interface: 1,
        compatible_id: b"WINUSB\0\0",
        interface_guid: Some("{0}"),
    };

    fn ask(request_type: u8, request: u8, value: u16, index: u16) -> Option<ControlReply> {
        WINUSB.control(Setup {
            request_type,
            request,
            value,
            index,
            length: 4096,
        })
    }

    #[test]
    fn windows_is_told_the_driver_and_the_interface_class() {
        let Some(ControlReply::Data(s)) = ask(0x80, 0x06, 0x03EE, 0) else {
            panic!("no OS string")
        };
        assert_eq!((s.len(), s[16]), (18, VENDOR_CODE));
        let Some(ControlReply::Data(c)) = ask(0xC0, VENDOR_CODE, 0, EXTENDED_COMPAT_ID) else {
            panic!("no compat id")
        };
        assert_eq!((c.len(), c[16], &c[18..24]), (40, 1, &b"WINUSB"[..]));
        let Some(ControlReply::Data(p)) = ask(0xC1, VENDOR_CODE, 1, EXTENDED_PROPERTIES) else {
            panic!("no properties")
        };
        assert_eq!(
            u32::from_le_bytes([p[0], p[1], p[2], p[3]]) as usize,
            p.len()
        );
        // The property's own size, its type, then its name with the terminator.
        assert_eq!(
            u32::from_le_bytes([p[10], p[11], p[12], p[13]]) as usize,
            p.len() - 10
        );
        assert_eq!((p[14], u16::from_le_bytes([p[18], p[19]])), (7, 42));
        assert_eq!(&p[p.len() - 10..], [b'{', 0, b'0', 0, b'}', 0, 0, 0, 0, 0]);
        assert_eq!(
            ask(0xC1, VENDOR_CODE, 0, EXTENDED_PROPERTIES),
            Some(ControlReply::Stall),
            "another interface"
        );
        assert_eq!(
            ask(0x80, 0x06, 0x0100, 0),
            None,
            "any other request is the device's"
        );
    }
}
