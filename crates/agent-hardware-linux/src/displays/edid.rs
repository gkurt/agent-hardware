//! Telling our displays from the user's by the serial in their EDID (principle 10): the `usb`
//! backend's GUD display writes the device's serial into its EDID
//! ([`agent_hardware_usb::gud::edid`]), and every compositor reports it back, as the raw EDID
//! (RandR's `EDID` output property, KWin's `edid` event) or as the serial string it took from
//! it (Mutter's monitor spec, wlr-output-management's `serial_number`, KWin's `serial_number`).

use agent_hardware_core::DisplayMode;

/// What a display's EDID says about which monitor it is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Identity {
    /// The monitor's name (display descriptor 0xFC).
    pub name: Option<String>,
    /// The serial number as text (display descriptor 0xFF), or as a compositor reports it.
    pub serial: Option<String>,
    /// The 32-bit serial number (bytes 12-15), when the whole EDID was there to read.
    pub number: Option<u32>,
}

impl Identity {
    /// From a compositor that reports the serial string, not the EDID.
    pub fn serial(serial: &str) -> Self {
        let serial = serial.trim();
        Identity {
            serial: (!serial.is_empty()).then(|| serial.to_string()),
            ..Default::default()
        }
    }
}

/// Read an EDID's base block (VESA E-EDID 1.4): the header, the numeric serial at bytes
/// 12-15, and the four 18-byte descriptors at 54, 72, 90 and 108, of which a display
/// descriptor starts with three zero bytes and has its tag at byte 3, then 13 bytes of text
/// ended by a newline and padded with spaces (section 3.10.3).
pub(crate) fn parse(edid: &[u8]) -> Option<Identity> {
    if edid.len() < 128 || edid[..8] != [0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00] {
        return None;
    }
    let mut id = Identity {
        number: Some(u32::from_le_bytes([edid[12], edid[13], edid[14], edid[15]])),
        ..Default::default()
    };
    for at in [54, 72, 90, 108] {
        let d = &edid[at..at + 18];
        if d[..3] != [0, 0, 0] {
            continue; // a detailed timing
        }
        let text = String::from_utf8_lossy(&d[5..18]);
        let text = text
            .split('\n')
            .next()
            .unwrap_or_default()
            .trim_end()
            .to_string();
        match d[3] {
            0xFC if !text.is_empty() => id.name = Some(text),
            0xFF if !text.is_empty() => id.serial = Some(text),
            _ => {}
        }
    }
    Some(id)
}

/// Whether a display is the GUD display of the USB device with this serial: its EDID was made
/// from it. The text field holds only the serial's last 13 characters, so where the whole EDID
/// was read the numeric serial (a hash of the whole serial) must match too. A compositor that
/// finds no text serial reports the number as `0x%08X` (wlroots, Mutter), so that counts too.
pub(crate) fn is_ours(serial: &str, found: &Identity) -> bool {
    let Some(want) = parse(&agent_hardware_usb::gud::edid(
        DisplayMode::default(),
        serial,
    )) else {
        return false;
    };
    let number = want.number.unwrap_or_default();
    if found.number.is_some_and(|n| n != number) {
        return false;
    }
    match &found.serial {
        Some(text) => {
            want.serial.as_deref() == Some(text.as_str())
                || text.eq_ignore_ascii_case(&format!("0x{number:08x}"))
        }
        None => found.number.is_some(),
    }
}

/// Decode standard base64 (RFC 4648 section 4), as KWin sends an EDID; `None` if it is not.
pub(crate) fn base64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in text.bytes().filter(|c| !c.is_ascii_whitespace()) {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => return None,
        };
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ours(serial: &str) -> Vec<u8> {
        agent_hardware_usb::gud::edid(
            DisplayMode {
                width: 1280,
                height: 720,
                refresh: 60,
            },
            serial,
        )
    }

    #[test]
    fn reads_the_name_and_serial_of_a_gud_display() {
        let id = parse(&ours("AH2412768-display1")).unwrap();
        assert_eq!(id.name.as_deref(), Some("agent-hw"));
        assert_eq!(id.serial.as_deref(), Some("2768-display1"));
        assert!(parse(&[0; 128]).is_none());
    }

    #[test]
    fn finds_ours_by_the_serial_whatever_the_compositor_reports() {
        let edid = parse(&ours("AH2412768-display1")).unwrap();
        assert!(
            is_ours("AH2412768-display1", &edid),
            "the whole EDID, as RandR and KWin give it"
        );
        assert!(
            is_ours("AH2412768-display1", &Identity::serial("2768-display1")),
            "the text, as Mutter and wlroots give it"
        );
        // Another daemon whose serial ends the same: the text matches, the number does not.
        assert!(!is_ours("AH9992768-display1", &edid));
        assert!(!is_ours(
            "AH2412768-display2",
            &Identity::serial("2768-display1")
        ));
        assert!(!is_ours("AH2412768-display1", &Identity::default()));
        let number = edid.number.unwrap();
        assert!(is_ours(
            "AH2412768-display1",
            &Identity::serial(&format!("0x{number:08X}"))
        ));
    }

    #[test]
    fn decodes_base64() {
        assert_eq!(base64("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(base64("aGVsbG8h").unwrap(), b"hello!");
        assert_eq!(base64("").unwrap(), b"");
        assert!(base64("a*b").is_none());
        let edid = ours("AH1-display1");
        let encoded: String = {
            const ABC: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            edid.chunks(3)
                .flat_map(|c| {
                    let n = (c[0] as u32) << 16
                        | (*c.get(1).unwrap_or(&0) as u32) << 8
                        | *c.get(2).unwrap_or(&0) as u32;
                    (0..4).map(move |i| {
                        if i <= c.len() {
                            ABC[(n >> (18 - 6 * i) & 63) as usize] as char
                        } else {
                            '='
                        }
                    })
                })
                .collect()
        };
        assert_eq!(base64(&encoded).unwrap(), edid);
    }
}
