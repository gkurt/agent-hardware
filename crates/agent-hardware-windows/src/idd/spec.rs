//! What the daemon tells the driver about a monitor, through the software device's properties:
//! its EDID, its modes and where to put the frames. Pure functions, so they are tested here
//! byte for byte; `drivers/idd/src/driver.h` is the other side of every format in this file.

use agent_hardware_core::DisplayMode;
use agent_hardware_usb::gud::{self, Timing};

/// The property set the driver reads (`DEVPKEY_AgentHardwareIdd_*` in `driver.h`).
pub const PROPERTY_SET: u128 = 0x6f1c_2a9e_3b7d_4e58_a2c4_9d0e_7b51_f3a6;
/// DEVPROP_TYPE_BINARY: the EDID.
pub const PID_EDID: u32 = 2;
/// DEVPROP_TYPE_BINARY: the modes, 24-byte timings, the native one first.
pub const PID_MODES: u32 = 3;
/// DEVPROP_TYPE_STRING: the frame section's name.
pub const PID_SECTION: u32 = 4;
/// DEVPROP_TYPE_STRING: the SID the section's DACL lets read it.
pub const PID_READER: u32 = 5;

/// Every frame section's name starts with this; the driver refuses any other.
pub const SECTION_PREFIX: &str = r"Global\agent-hardware-idd-";

/// The monitor's EDID: the same one the USB (GUD) display gives, so a display looks alike to
/// Windows and to Linux: manufacturer "AHW", the name "agent-hw" (the descriptor holds 13
/// characters, so "agent-hardware" does not fit), the native mode as the preferred detailed
/// timing, a size at 96 dpi so Windows picks no scaling, and the serial, as text and hashed into
/// the serial number, which is what Windows keys a monitor's saved arrangement on.
pub fn edid(native: DisplayMode, serial: &str) -> Vec<u8> {
    gud::edid(native, serial)
}

/// The modes the monitor offers: the GUD display's list (the native mode, then standard smaller
/// sizes), with each pixel clock rounded *up* to CVT's 0.25 MHz step instead of down. CVT rounds
/// down so a real source never outruns its link; there is no link here, and rounding down puts
/// every rate a hair under the one asked for (59.93 Hz for 1920x1080 at 60), which Windows
/// truncates when it reports the mode: a 60 Hz display would read 59 Hz in Settings and in
/// QueryDisplayConfig. Measured with an IddCx test driver.
pub fn modes(native: DisplayMode) -> Vec<Timing> {
    gud::modes(native)
        .into_iter()
        .map(|t| {
            let nominal = t.refresh().round();
            let clock_khz =
                (nominal * t.htotal as f64 * t.vtotal as f64 / 1000.0 / 250.0).ceil() as u32 * 250;
            Timing { clock_khz, ..t }
        })
        .collect()
}

/// Timings as the driver reads them: gud_display_mode_req (include/drm/gud.h), 24 bytes each,
/// little-endian: the pixel clock in kHz, the eight horizontal and vertical counts, the flags.
pub fn encode_modes(modes: &[Timing]) -> Vec<u8> {
    let mut out = Vec::with_capacity(modes.len() * 24);
    for t in modes {
        out.extend_from_slice(&t.clock_khz.to_le_bytes());
        for v in [
            t.hdisplay,
            t.hsync_start,
            t.hsync_end,
            t.htotal,
            t.vdisplay,
            t.vsync_start,
            t.vsync_end,
            t.vtotal,
        ] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&t.flags.to_le_bytes());
    }
    out
}

/// The frame section's name for a device: the serial, kept to the letters, digits and '-' the
/// driver accepts, then a nonce, so a display plugged again never meets the section of one the
/// driver has not finished tearing down (the driver refuses a name that already exists).
pub fn section_name(serial: &str, nonce: u64) -> String {
    let serial: String = serial
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .take(64)
        .collect();
    format!("{SECTION_PREFIX}{serial}-{nonce:x}")
}

/// The software device's instance id under its enumerator: the serial, which is unique per
/// device and stable, so the same display plugged again is the same device node (and Windows
/// keeps its arrangement).
pub fn instance_id(serial: &str) -> String {
    let id: String = serial
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .take(64)
        .collect();
    if id.is_empty() {
        "display".into()
    } else {
        id
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edid_is_a_valid_edid_1_4_block() {
        let native = DisplayMode {
            width: 2560,
            height: 1440,
            refresh: 60,
        };
        let e = edid(native, "AH2412768-display3");
        assert_eq!(e.len(), 128);
        // E-EDID 1.4 section 3.1: the fixed header; 3.11: the bytes sum to zero mod 256.
        assert_eq!(&e[..8], &[0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0]);
        assert_eq!(e.iter().fold(0u8, |a, b| a.wrapping_add(*b)), 0);
        assert_eq!((e[18], e[19]), (1, 4), "version 1.4");
        // The preferred detailed timing (section 3.10.2) is the native mode.
        let h = e[56] as u16 | ((e[58] as u16 >> 4) << 8);
        let v = e[59] as u16 | ((e[61] as u16 >> 4) << 8);
        assert_eq!((h, v), (2560, 1440));
        assert_eq!(
            e[24] & 0x02,
            0x02,
            "the first detailed timing is the preferred mode"
        );
        // Display product name (tag FC) and serial (tag FF) descriptors, section 3.10.3.
        assert_eq!(&e[72..77], &[0, 0, 0, 0xFC, 0]);
        assert!(e[77..90].starts_with(b"agent-hw"));
        assert_eq!(&e[90..95], &[0, 0, 0, 0xFF, 0]);
        assert_eq!(&e[95..108], b"2768-display3");
        assert_eq!(e[126], 0, "no extension blocks");
    }

    #[test]
    fn modes_round_the_clock_up_so_windows_reads_the_asked_refresh() {
        let list = modes(DisplayMode {
            width: 1920,
            height: 1080,
            refresh: 60,
        });
        assert_eq!(
            (list[0].hdisplay, list[0].vdisplay),
            (1920, 1080),
            "native first"
        );
        assert_ne!(list[0].flags & (1 << 10), 0, "native preferred");
        for t in &list {
            assert_eq!(t.clock_khz % 250, 0, "CVT's 0.25 MHz step");
            let r = t.refresh();
            assert!(
                (60.0..60.25).contains(&r),
                "{}x{} at {r}",
                t.hdisplay,
                t.vdisplay
            );
        }
        let sizes: Vec<_> = list.iter().map(|t| (t.hdisplay, t.vdisplay)).collect();
        assert_eq!(
            sizes,
            [
                (1920, 1080),
                (1680, 1050),
                (1600, 900),
                (1280, 1024),
                (1280, 800),
                (1280, 720),
                (1024, 768)
            ]
        );
        // 75 Hz native: the native keeps 75, the smaller sizes stay at 60 as gud offers them.
        let fast = modes(DisplayMode {
            width: 1280,
            height: 800,
            refresh: 75,
        });
        assert_eq!(fast[0].refresh().floor(), 75.0);
        assert_eq!(fast[1].refresh().floor(), 60.0);
    }

    #[test]
    fn modes_encode_as_gud_display_mode_req() {
        let t = Timing::cvt_rb(1920, 1080, 60);
        let b = encode_modes(&[t, t]);
        assert_eq!(b.len(), 48);
        assert_eq!(u32::from_le_bytes(b[0..4].try_into().unwrap()), 138_500);
        let word = |at: usize| u16::from_le_bytes([b[at], b[at + 1]]);
        assert_eq!(
            [word(4), word(6), word(8), word(10)],
            [1920, 1968, 2000, 2080]
        );
        assert_eq!(
            [word(12), word(14), word(16), word(18)],
            [1080, 1083, 1088, 1111]
        );
        assert_eq!(u32::from_le_bytes(b[20..24].try_into().unwrap()), t.flags);
        assert_eq!(&b[24..48], &b[0..24]);
    }

    #[test]
    fn names_are_what_the_driver_accepts() {
        let name = section_name("AH2412768-display1", 0x1f);
        assert_eq!(name, r"Global\agent-hardware-idd-AH2412768-display1-1f");
        let odd = section_name(r"a\b c;d", 2);
        assert!(
            odd[SECTION_PREFIX.len()..]
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-'),
            "{odd}"
        );
        assert!(
            section_name(&"x".repeat(500), u64::MAX).len() < 128,
            "fits the driver's buffer"
        );
        assert_eq!(instance_id("AH1-display1"), "AH1-display1");
        assert_eq!(instance_id(r"\\"), "display");
    }
}
