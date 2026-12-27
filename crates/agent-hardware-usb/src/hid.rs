//! HID class functions: report descriptors, and the reports that render a [`State`].
//!
//! The descriptors are written so the host's generic HID driver maps them the way it maps
//! physical devices: the keyboard is a boot keyboard; the gamepad is a Generic Desktop
//! *Gamepad* collection, which Linux's hid-input turns into `BTN_SOUTH`..., `ABS_X/Y/RX/RY`,
//! `ABS_Z/RZ` triggers and an `ABS_HAT0` d-pad — the same layout `xpad` gives an Xbox pad.

//!
//! The touchscreen and pen are digitizers (HID Usage Tables 1.5 §16), laid out as Microsoft's
//! touchscreen and pen requirements ask, which is also what Linux's hid-multitouch and
//! hid-input expect: a *Touch Screen* collection of ten *Finger* contacts with a contact count
//! and a Contact Count Maximum feature, and a *Pen* collection whose *Stylus* has tip, barrel,
//! invert, eraser and in-range switches, pressure and tilt. Both cover the screen at 0..32767
//! on each axis, with the physical size of a 15.6" 16:9 panel.

use crate::descriptors::HidInterface;
use crate::hid_reports::{Items, CONST_VAR, DATA_VAR};
use agent_hardware_core::{
    DeviceKind, Error, ErrorCode, GamepadButton, InputEvent, Key, MouseButton, PenState,
    PeripheralBattery, Point, Result, State, MAX_TOUCHES,
};
use std::sync::LazyLock;

/// Logical maximum of a touch or pen coordinate: the screen's far edge.
pub const COORD_MAX: f32 = 32767.0;
/// Physical size of the touch surface, in 0.1 mm: 344 x 194 mm.
const WIDTH: u16 = 3440;
const HEIGHT: u16 = 1940;
/// Tip pressure's logical maximum: 12 bits, as most pens report.
pub const PRESSURE_MAX: f32 = 4095.0;

pub const TOUCH_REPORT_ID: u8 = 1;
pub const CONTACT_MAX_REPORT_ID: u8 = 2;
pub const INPUT_MODE_REPORT_ID: u8 = 3;
/// Report ID, ten six-byte contacts, scan time, contact count: one full-speed packet.
pub const TOUCH_REPORT_LEN: usize = 1 + MAX_TOUCHES * 6 + 2 + 1;
pub const PEN_REPORT_LEN: usize = 9;

/// X and Y on the Generic Desktop page with the surface's physical size, inside Push/Pop so
/// the unit and page do not leak into the items after them.
fn xy(out: &mut Vec<u8>) {
    let [w0, w1] = WIDTH.to_le_bytes();
    let [h0, h1] = HEIGHT.to_le_bytes();
    out.extend_from_slice(&[
        0xA4, // Push
        0x05, 0x01, 0x15, 0x00, 0x26, 0xFF, 0x7F, // Generic Desktop, logical 0..32767
        0x55, 0x0E, 0x65, 0x11, // unit exponent -2, centimeters (SI linear length)
        0x35, 0x00, 0x46, w0, w1, 0x75, 0x10, 0x95, 0x01, 0x09, 0x30, 0x81, 0x02, // X
        0x46, h0, h1, 0x09, 0x31, 0x81, 0x02, // Y
        0xB4, // Pop
    ]);
}

/// Ten-finger touchscreen: report 1 carries every contact at once ("parallel mode").
pub static TOUCHSCREEN_REPORT_DESCRIPTOR: LazyLock<Vec<u8>> = LazyLock::new(|| {
    let mut d = vec![0x05, 0x0D, 0x09, 0x04, 0xA1, 0x01, 0x85, TOUCH_REPORT_ID]; // Digitizer, Touch Screen, Application
    for _ in 0..MAX_TOUCHES {
        d.extend_from_slice(&[
            0x09, 0x22, 0xA1, 0x02, // Finger, Logical
            0x09, 0x42, 0x09, 0x47, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x02, 0x81,
            0x02, // Tip Switch, Confidence
            0x95, 0x06, 0x81, 0x03, // padding
            0x09, 0x51, 0x25, 0x7F, 0x75, 0x08, 0x95, 0x01, 0x81, 0x02, // Contact Identifier
        ]);
        xy(&mut d);
        d.push(0xC0);
    }
    d.extend_from_slice(&[
        0xA4,
        0x55,
        0x0C,
        0x66,
        0x01,
        0x10, // Push; unit exponent -4, seconds: 100 µs ticks
        0x15,
        0x00,
        0x27,
        0xFF,
        0xFF,
        0x00,
        0x00,
        0x35,
        0x00,
        0x47,
        0xFF,
        0xFF,
        0x00,
        0x00,
        0x75,
        0x10,
        0x95,
        0x01,
        0x09,
        0x56,
        0x81,
        0x02,
        0xB4, // Scan Time; Pop
        0x09,
        0x54,
        0x25,
        0x7F,
        0x75,
        0x08,
        0x95,
        0x01,
        0x81,
        0x02, // Contact Count
        0x85,
        CONTACT_MAX_REPORT_ID,
        0x09,
        0x55,
        0x25,
        MAX_TOUCHES as u8,
        0xB1,
        0x02, // Contact Count Maximum
        0xC0,
        // Device Configuration: the Input Mode the host sets (Windows and hid-multitouch set 2,
        // multi-input) and the Device Index.
        0x05,
        0x0D,
        0x09,
        0x0E,
        0xA1,
        0x01,
        0x85,
        INPUT_MODE_REPORT_ID,
        0x09,
        0x23,
        0xA1,
        0x02,
        0x09,
        0x52,
        0x09,
        0x53,
        0x15,
        0x00,
        0x25,
        0x0A,
        0x75,
        0x08,
        0x95,
        0x02,
        0xB1,
        0x02,
        0xC0,
        0xC0,
    ]);
    d
});

/// A screen pen: tip, barrel, invert, eraser and in-range switches, X, Y, 12-bit pressure, and
/// tilt in degrees. The *Pen* application (not *Digitizer*) makes it a direct input device,
/// drawn where it touches, as hid-input marks it (`INPUT_PROP_DIRECT`).
pub static PEN_REPORT_DESCRIPTOR: LazyLock<Vec<u8>> = LazyLock::new(|| {
    let mut d = vec![
        0x05, 0x0D, 0x09, 0x02, 0xA1, 0x01, // Digitizer, Pen, Application
        0x09, 0x20, 0xA1, 0x00, // Stylus, Physical
        0x09, 0x42, 0x09, 0x44, 0x09, 0x3C, 0x09, 0x45, 0x09,
        0x32, // Tip, Barrel, Invert, Eraser, In Range
        0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x05, 0x81, 0x02, 0x95, 0x03, 0x81,
        0x03, // padding
    ];
    xy(&mut d);
    d.extend_from_slice(&[
        0x09, 0x30, 0x15, 0x00, 0x26, 0xFF, 0x0F, 0x75, 0x10, 0x95, 0x01, 0x81,
        0x02, // Tip Pressure 0..4095
        0xA4, 0x15, 0xA6, 0x25, 0x5A, 0x35, 0xA6, 0x45, 0x5A, 0x65,
        0x14, // Push; -90..90, degrees
        0x75, 0x08, 0x95, 0x02, 0x09, 0x3D, 0x09, 0x3E, 0x81, 0x02,
        0xB4, // X Tilt, Y Tilt; Pop
        0xC0, 0xC0,
    ]);
    d
});

/// Boot keyboard (HID 1.11 appendix B.1): modifiers, reserved, six keys; five LED outputs.
pub const KEYBOARD_REPORT_DESCRIPTOR: &[u8] = &[
    0x05, 0x01, 0x09, 0x06, 0xA1, 0x01, // Generic Desktop, Keyboard, Application
    0x05, 0x07, 0x19, 0xE0, 0x29, 0xE7, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x08, 0x81,
    0x02, // modifiers
    0x95, 0x01, 0x75, 0x08, 0x81, 0x01, // reserved byte
    0x95, 0x05, 0x75, 0x01, 0x05, 0x08, 0x19, 0x01, 0x29, 0x05, 0x91, 0x02, // LEDs
    0x95, 0x01, 0x75, 0x03, 0x91, 0x01, // LED padding
    0x95, 0x06, 0x75, 0x08, 0x15, 0x00, 0x25, 0x73, 0x05, 0x07, 0x19, 0x00, 0x29, 0x73, 0x81,
    0x00, // keys, up to F24 (0x73)
    0xC0,
];

/// Five buttons, 16-bit relative X/Y, 8-bit vertical wheel and horizontal pan (AC Pan).
pub const MOUSE_REPORT_DESCRIPTOR: &[u8] = &[
    0x05, 0x01, 0x09, 0x02, 0xA1, 0x01, // Generic Desktop, Mouse, Application
    0x09, 0x01, 0xA1, 0x00, // Pointer, Physical
    0x05, 0x09, 0x19, 0x01, 0x29, 0x05, 0x15, 0x00, 0x25, 0x01, 0x95, 0x05, 0x75, 0x01, 0x81,
    0x02, // buttons
    0x95, 0x01, 0x75, 0x03, 0x81, 0x01, // padding
    0x05, 0x01, 0x09, 0x30, 0x09, 0x31, 0x16, 0x01, 0x80, 0x26, 0xFF, 0x7F, 0x75, 0x10, 0x95, 0x02,
    0x81, 0x06, // X, Y
    0x09, 0x38, 0x15, 0x81, 0x25, 0x7F, 0x75, 0x08, 0x95, 0x01, 0x81, 0x06, // wheel
    0x05, 0x0C, 0x0A, 0x38, 0x02, 0x15, 0x81, 0x25, 0x7F, 0x75, 0x08, 0x95, 0x01, 0x81,
    0x06, // AC Pan
    0xC0, 0xC0,
];

/// The same mouse with absolute X/Y, 0..32767 across the screen, as a USB tablet (QEMU's
/// usb-tablet) reports them: Generic Desktop X and Y as Data,Var,Abs (HID 1.11 §6.2.2.5).
/// Windows' mouhid takes them as MOUSE_MOVE_ABSOLUTE and Linux's hid-input as ABS_X/ABS_Y;
/// the wheel and pan stay relative. The report is the mouse's seven bytes.
pub const ABSOLUTE_MOUSE_REPORT_DESCRIPTOR: &[u8] = &[
    0x05, 0x01, 0x09, 0x02, 0xA1, 0x01, // Generic Desktop, Mouse, Application
    0x09, 0x01, 0xA1, 0x00, // Pointer, Physical
    0x05, 0x09, 0x19, 0x01, 0x29, 0x05, 0x15, 0x00, 0x25, 0x01, 0x95, 0x05, 0x75, 0x01, 0x81,
    0x02, // buttons
    0x95, 0x01, 0x75, 0x03, 0x81, 0x01, // padding
    0x05, 0x01, 0x09, 0x30, 0x09, 0x31, 0x15, 0x00, 0x26, 0xFF, 0x7F, 0x75, 0x10, 0x95, 0x02, 0x81,
    0x02, // X, Y absolute
    0x09, 0x38, 0x15, 0x81, 0x25, 0x7F, 0x75, 0x08, 0x95, 0x01, 0x81, 0x06, // wheel
    0x05, 0x0C, 0x0A, 0x38, 0x02, 0x15, 0x81, 0x25, 0x7F, 0x75, 0x08, 0x95, 0x01, 0x81,
    0x06, // AC Pan
    0xC0, 0xC0,
];

/// Twenty-four buttons, a hat switch, four 16-bit stick axes and two 10-bit triggers.
pub const GAMEPAD_REPORT_DESCRIPTOR: &[u8] = &[
    0x05, 0x01, 0x09, 0x05, 0xA1, 0x01, // Generic Desktop, Gamepad, Application
    0x05, 0x09, 0x19, 0x01, 0x29, 0x18, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x18, 0x81,
    0x02, // buttons 1-24
    0x05, 0x01, 0x09, 0x39, 0x15, 0x00, 0x25, 0x07, 0x35, 0x00, 0x46, 0x3B, 0x01, 0x65,
    0x14, // hat: 0-7, 0-315 degrees
    0x75, 0x04, 0x95, 0x01, 0x81, 0x42, // ... 4 bits, null state
    0x65, 0x00, 0x35, 0x00, 0x45, 0x00, 0x75, 0x04, 0x95, 0x01, 0x81,
    0x01, // padding; reset unit and physical range
    0x09, 0x30, 0x09, 0x31, 0x09, 0x33, 0x09, 0x34, // X, Y, Rx, Ry
    0x16, 0x01, 0x80, 0x26, 0xFF, 0x7F, 0x75, 0x10, 0x95, 0x04, 0x81, 0x02, 0x09, 0x32, 0x09, 0x35,
    0x15, 0x00, 0x26, 0xFF, 0x03, 0x75, 0x10, 0x95, 0x02, 0x81, 0x02, // Z, Rz triggers
    0xC0,
];

pub const KEYBOARD_REPORT_LEN: usize = 8;
pub const MOUSE_REPORT_LEN: usize = 7;
pub const GAMEPAD_REPORT_LEN: usize = 16;

/// The report ID a device's own input report takes once a battery numbers its reports (HID
/// 1.11 §6.2.2.7: when one report has an ID, every report has one).
pub const MAIN_REPORT_ID: u8 = 1;
/// The report ID of a peripheral battery's input report. Apart from the IDs any kind's
/// descriptor already uses, so a kind keeps its own numbering.
pub const BATTERY_REPORT_ID: u8 = 0x0B;
/// A battery report's length: its ID, the charge and the charging flag.
pub const BATTERY_REPORT_LEN: usize = 3;

/// `descriptor` (an unnumbered one) with a battery of the device's own: the device's reports
/// become report [`MAIN_REPORT_ID`], and the application collection gains report
/// [`BATTERY_REPORT_ID`]. That report holds Battery Strength (HID Usage Tables 1.5, Generic
/// Device Controls 0x06:0x20, 0..100 percent) and Charging (Battery System 0x85:0x44, one
/// bit), as input items. Linux's hid-input maps both to `EV_PWR` and registers a
/// `power_supply` of scope Device (`hidinput_setup_battery`). Before the first input report
/// it reads the charge with GET_REPORT, taking the byte after the report ID
/// (`hidinput_query_battery_capacity`), which is why the battery has a report of its own with
/// the charge first. The battery goes in the descriptor's first application collection.
pub fn with_battery(descriptor: &[u8]) -> Vec<u8> {
    const REPORT_ID: u8 = 0x84;
    const COLLECTION: u8 = 0xA0;
    const END_COLLECTION: u8 = 0xC0;
    // Item offsets, walked as a host's parser does (HID 1.11 §6.2.2.2: the low two bits of
    // a short item's prefix give its data size, 3 meaning four bytes).
    let mut items = Vec::new();
    let mut i = 0;
    while i < descriptor.len() {
        let size = match descriptor[i] & 0b11 {
            3 => 4,
            n => n as usize,
        };
        items.push((i, descriptor[i] & 0xFC, descriptor.get(i + 1).copied()));
        i += 1 + size;
    }
    assert!(
        items.iter().all(|&(_, tag, _)| tag != REPORT_ID),
        "a battery numbers an unnumbered descriptor"
    );
    let (open, _, _) = *items
        .iter()
        .find(|&&(_, tag, data)| tag == COLLECTION && data == Some(super::hid_reports::APPLICATION))
        .expect("an application collection");
    // The End Collection that closes it: the first one back at depth zero.
    let mut depth = 0;
    let close = items
        .iter()
        .filter(|&&(at, _, _)| at > open)
        .find_map(|&(at, tag, _)| {
            match tag {
                COLLECTION => depth += 1,
                END_COLLECTION if depth == 0 => return Some(at),
                END_COLLECTION => depth -= 1,
                _ => {}
            }
            None
        })
        .expect("the application collection is closed");
    let mut battery = Items::default();
    battery_items(&mut battery);
    let after_open = open + 2;
    let mut out = Vec::with_capacity(descriptor.len() + 2 + battery.0.len());
    out.extend_from_slice(&descriptor[..after_open]);
    out.extend_from_slice(&[REPORT_ID | 1, MAIN_REPORT_ID]);
    out.extend_from_slice(&descriptor[after_open..close]);
    out.extend_from_slice(&battery.0);
    out.extend_from_slice(&descriptor[close..]);
    out
}

/// Report [`BATTERY_REPORT_ID`]: Battery Strength and Charging, as [`with_battery`] adds them
/// to a descriptor. A composite device whose descriptor is numbered already (the headset's)
/// puts these items in its own application collection.
pub fn battery_items(items: &mut Items) -> &mut Items {
    items
        .report_id(BATTERY_REPORT_ID)
        .usage_page(0x06)
        .usage(0x20)
        .logical(0, 100)
        .fields(8, 1)
        .input(DATA_VAR)
        .usage_page(0x85)
        .usage(0x44)
        .logical(0, 1)
        .fields(1, 1)
        .input(DATA_VAR)
        .fields(7, 1)
        .input(CONST_VAR)
}

/// The battery's input report, as [`with_battery`] lays it out.
pub fn battery_report(battery: &PeripheralBattery) -> Vec<u8> {
    vec![
        BATTERY_REPORT_ID,
        battery.level.min(100),
        battery.charging as u8,
    ]
}

/// The report descriptor for a HID kind; `None` for kinds that are not HID (cameras).
pub fn report_descriptor(kind: DeviceKind) -> Option<&'static [u8]> {
    match kind {
        DeviceKind::Keyboard => Some(KEYBOARD_REPORT_DESCRIPTOR),
        DeviceKind::Mouse => Some(MOUSE_REPORT_DESCRIPTOR),
        DeviceKind::Gamepad => Some(GAMEPAD_REPORT_DESCRIPTOR),
        DeviceKind::Touchscreen => Some(&TOUCHSCREEN_REPORT_DESCRIPTOR),
        DeviceKind::Pen => Some(&PEN_REPORT_DESCRIPTOR),
        DeviceKind::Camera
        | DeviceKind::Microphone
        | DeviceKind::Speaker
        | DeviceKind::Storage
        | DeviceKind::Serial => None,
        // A security key is HID too, but its reports are CTAPHID messages: see `fido`.
        DeviceKind::SecurityKey
        | DeviceKind::Gps
        | DeviceKind::Sensors
        | DeviceKind::Battery
        | DeviceKind::Smartcard
        | DeviceKind::Display
        | DeviceKind::Printer
        | DeviceKind::Scanner
        | DeviceKind::Printer3d
        | DeviceKind::Midi
        | DeviceKind::Network
        | DeviceKind::Bluetooth
        | DeviceKind::Ble => None,
        // A headset's HID interface is one interface of a composite device: see `headset`.
        DeviceKind::Headset => None,
    }
}

/// A feature report the host reads (GET_REPORT), by report ID: the touchscreen's contact
/// count maximum and its input mode. `None` for any other.
pub fn feature_report(kind: DeviceKind, id: u8, input_mode: Option<u8>) -> Option<Vec<u8>> {
    match (kind, id) {
        (DeviceKind::Touchscreen, CONTACT_MAX_REPORT_ID) => {
            Some(vec![CONTACT_MAX_REPORT_ID, MAX_TOUCHES as u8])
        }
        (DeviceKind::Touchscreen, INPUT_MODE_REPORT_ID) => {
            Some(vec![INPUT_MODE_REPORT_ID, input_mode.unwrap_or(0), 0])
        }
        _ => None,
    }
}

fn coord(v: f32) -> [u8; 2] {
    ((v.clamp(0.0, 1.0) * COORD_MAX).round() as u16).to_le_bytes()
}

/// A touch report: every finger down now, and once more with its tip switch off, each finger
/// that just lifted (at its last position), as a contact's end is reported. `scan_time` is the
/// device's clock, in 100 µs ticks.
pub fn touch_report(
    before: &[Option<Point>; MAX_TOUCHES],
    now: &[Option<Point>; MAX_TOUCHES],
    scan_time: u16,
) -> Vec<u8> {
    let mut r = vec![0u8; TOUCH_REPORT_LEN];
    r[0] = TOUCH_REPORT_ID;
    let mut count = 0;
    for finger in 0..MAX_TOUCHES {
        let (tip, at) = match (now[finger], before[finger]) {
            (Some(at), _) => (1, at),
            (None, Some(at)) => (0, at),
            (None, None) => continue,
        };
        let c = 1 + count * 6;
        r[c] = tip | 0b10; // tip switch, confidence: a deliberate touch, not a palm
        r[c + 1] = finger as u8;
        r[c + 2..c + 4].copy_from_slice(&coord(at[0]));
        r[c + 4..c + 6].copy_from_slice(&coord(at[1]));
        count += 1;
    }
    r[TOUCH_REPORT_LEN - 3..TOUCH_REPORT_LEN - 1].copy_from_slice(&scan_time.to_le_bytes());
    r[TOUCH_REPORT_LEN - 1] = count as u8;
    r
}

/// A pen report. With the eraser end, Invert says it is near and Eraser that it touches, in
/// place of the tip switch (Microsoft's pen requirements).
pub fn pen_report(pen: &PenState) -> Vec<u8> {
    let near = pen.at.is_some();
    let mut bits = 0u8;
    if near {
        if pen.eraser {
            bits |= 0b0100 | (pen.touching as u8) << 3; // invert, eraser
        } else {
            bits |= pen.touching as u8; // tip
        }
        bits |= (pen.barrel as u8) << 1 | 1 << 4; // barrel, in range
    }
    let at = pen.at.unwrap_or([0.0, 0.0]);
    let mut r = vec![bits];
    r.extend_from_slice(&coord(at[0]));
    r.extend_from_slice(&coord(at[1]));
    r.extend_from_slice(
        &((pen.pressure.clamp(0.0, 1.0) * PRESSURE_MAX).round() as u16).to_le_bytes(),
    );
    r.push(pen.tilt[0].round() as i8 as u8);
    r.push(pen.tilt[1].round() as i8 as u8);
    r
}

/// A pen report for a host that decides the tip touches from its pressure rather than its
/// tip switch: macOS's HID event driver takes a stylus as touching only at `threshold` of its
/// pressure's range or more (its `DigitizerTipThreshold`, 75 (%), seen on macOS 27) and
/// ignores the tip and eraser switches. While touching, pressure is moved into
/// `threshold..=max`, keeping its order; out of contact it stays below `threshold`.
pub fn pen_report_tip_by_pressure(report: &mut [u8], threshold: f32) {
    if report.len() < PEN_REPORT_LEN {
        return;
    }
    let touching = report[0] & 0b1001 != 0; // tip, or the eraser touching
    let p = f32::from(u16::from_le_bytes([report[5], report[6]])) / PRESSURE_MAX;
    let bottom = (threshold * PRESSURE_MAX).ceil();
    let raw = if touching {
        bottom + p * (PRESSURE_MAX - bottom)
    } else {
        p.min(threshold) * PRESSURE_MAX
    }
    .round();
    let raw = if touching {
        raw.max(bottom)
    } else {
        raw.min(bottom - 1.0)
    };
    report[5..7].copy_from_slice(&(raw as u16).to_le_bytes());
}

/// A pen report for a host that passes a pen report on only when its position changes:
/// macOS's HID event driver drops a touching-down report at the place the pen hovered (seen
/// on macOS 27). When the touch changed and the position did not since `last`, X moves by
/// one unit of 32767, far below a pixel.
pub fn pen_report_nudge_if_still(report: &mut [u8], last: Option<&[u8]>) {
    let Some(last) = last.filter(|l| l.len() >= PEN_REPORT_LEN) else {
        return;
    };
    if report.len() < PEN_REPORT_LEN
        || report[1..5] != last[1..5]
        || (report[0] & 0b1001 != 0) == (last[0] & 0b1001 != 0)
    {
        return;
    }
    let x = u16::from_le_bytes([report[1], report[2]]);
    let x = if x >= COORD_MAX as u16 { x - 1 } else { x + 1 };
    report[1..3].copy_from_slice(&x.to_le_bytes());
}

pub fn interface(kind: DeviceKind) -> Option<HidInterface> {
    let (subclass, protocol, max_packet, interval) = match kind {
        DeviceKind::Keyboard => (1, 1, 8, 1), // boot interface, keyboard
        DeviceKind::Mouse => (0, 0, 8, 1), // report protocol only: the boot mouse format is 8-bit
        DeviceKind::Gamepad => (0, 0, 16, 4),
        // A 64-byte touch report every 4 ms, a 9-byte pen report every 4 ms: 250 Hz, a
        // little above a typical panel's scan rate.
        DeviceKind::Touchscreen => (0, 0, TOUCH_REPORT_LEN as u16, 4),
        DeviceKind::Pen => (0, 0, 16, 4),
        DeviceKind::Camera
        | DeviceKind::Microphone
        | DeviceKind::Speaker
        | DeviceKind::Storage
        | DeviceKind::Serial
        | DeviceKind::SecurityKey
        | DeviceKind::Gps
        | DeviceKind::Sensors
        | DeviceKind::Battery
        | DeviceKind::Smartcard
        | DeviceKind::Display
        | DeviceKind::Headset
        | DeviceKind::Printer
        | DeviceKind::Scanner
        | DeviceKind::Printer3d
        | DeviceKind::Midi
        | DeviceKind::Network
        | DeviceKind::Bluetooth
        | DeviceKind::Ble => return None,
    };
    Some(HidInterface {
        subclass,
        protocol,
        report_descriptor_len: report_descriptor(kind)?.len() as u16,
        endpoint: 1,
        max_packet,
        interval,
        out_endpoint: None,
    })
}

/// HID Keyboard/Keypad page usage for `key`.
pub fn key_usage(key: Key) -> u8 {
    use Key::*;
    match key {
        A => 0x04,
        B => 0x05,
        C => 0x06,
        D => 0x07,
        E => 0x08,
        F => 0x09,
        G => 0x0A,
        H => 0x0B,
        I => 0x0C,
        J => 0x0D,
        K => 0x0E,
        L => 0x0F,
        M => 0x10,
        N => 0x11,
        O => 0x12,
        P => 0x13,
        Q => 0x14,
        R => 0x15,
        S => 0x16,
        T => 0x17,
        U => 0x18,
        V => 0x19,
        W => 0x1A,
        X => 0x1B,
        Y => 0x1C,
        Z => 0x1D,
        D1 => 0x1E,
        D2 => 0x1F,
        D3 => 0x20,
        D4 => 0x21,
        D5 => 0x22,
        D6 => 0x23,
        D7 => 0x24,
        D8 => 0x25,
        D9 => 0x26,
        D0 => 0x27,
        Enter => 0x28,
        Escape => 0x29,
        Backspace => 0x2A,
        Tab => 0x2B,
        Space => 0x2C,
        Minus => 0x2D,
        Equal => 0x2E,
        LeftBracket => 0x2F,
        RightBracket => 0x30,
        Backslash => 0x31,
        Semicolon => 0x33,
        Apostrophe => 0x34,
        Grave => 0x35,
        Comma => 0x36,
        Period => 0x37,
        Slash => 0x38,
        CapsLock => 0x39,
        F1 => 0x3A,
        F2 => 0x3B,
        F3 => 0x3C,
        F4 => 0x3D,
        F5 => 0x3E,
        F6 => 0x3F,
        F7 => 0x40,
        F8 => 0x41,
        F9 => 0x42,
        F10 => 0x43,
        F11 => 0x44,
        F12 => 0x45,
        F13 => 0x68,
        F14 => 0x69,
        F15 => 0x6A,
        F16 => 0x6B,
        F17 => 0x6C,
        F18 => 0x6D,
        F19 => 0x6E,
        F20 => 0x6F,
        F21 => 0x70,
        F22 => 0x71,
        F23 => 0x72,
        F24 => 0x73,
        PrintScreen => 0x46,
        ScrollLock => 0x47,
        Pause => 0x48,
        Insert => 0x49,
        Home => 0x4A,
        PageUp => 0x4B,
        Delete => 0x4C,
        End => 0x4D,
        PageDown => 0x4E,
        Right => 0x4F,
        Left => 0x50,
        Down => 0x51,
        Up => 0x52,
        NumLock => 0x53,
        Menu => 0x65,
        LeftCtrl => 0xE0,
        LeftShift => 0xE1,
        LeftAlt => 0xE2,
        LeftMeta => 0xE3,
        RightCtrl => 0xE4,
        RightShift => 0xE5,
        RightAlt => 0xE6,
        RightMeta => 0xE7,
        Iso102 => 0x64,
    }
}

/// The input report that describes `state` (for the mouse, with no motion).
pub fn report(state: &State) -> Vec<u8> {
    match state {
        State::Keyboard { held } => {
            let mut r = vec![0u8; KEYBOARD_REPORT_LEN];
            let mut slot = 2;
            for &key in held {
                let usage = key_usage(key);
                if key.is_modifier() {
                    r[0] |= 1 << (usage - 0xE0);
                } else if slot < KEYBOARD_REPORT_LEN {
                    r[slot] = usage;
                    slot += 1;
                }
            }
            r
        }
        State::Mouse { .. } => mouse_report(state, 0, 0, 0, 0),
        State::Gamepad {
            held,
            left_stick,
            right_stick,
            left_trigger,
            right_trigger,
            ..
        } => {
            let mut r = vec![0u8; GAMEPAD_REPORT_LEN];
            let mut buttons = 0u32;
            for &b in held {
                if let Some(n) = gamepad_button_number(b) {
                    buttons |= 1 << (n - 1);
                }
            }
            r[0..3].copy_from_slice(&buttons.to_le_bytes()[..3]);
            r[3] = hat(held);
            let axes = [
                left_stick[0],
                -left_stick[1],
                right_stick[0],
                -right_stick[1],
            ];
            for (i, v) in axes.iter().enumerate() {
                let raw = (v * 32767.0).round() as i16;
                r[4 + i * 2..6 + i * 2].copy_from_slice(&raw.to_le_bytes());
            }
            for (i, v) in [left_trigger, right_trigger].iter().enumerate() {
                let raw = (*v * 1023.0).round() as u16;
                r[12 + i * 2..14 + i * 2].copy_from_slice(&raw.to_le_bytes());
            }
            r
        }
        State::Touchscreen { contacts } => touch_report(&[None; MAX_TOUCHES], contacts, 0),
        State::Pen(pen) => pen_report(pen),
        State::Camera { .. }
        | State::Microphone { .. }
        | State::Speaker { .. }
        | State::Storage { .. }
        | State::Serial(_)
        | State::SecurityKey { .. }
        | State::Gps(_)
        | State::Sensors(_)
        | State::Battery(_)
        | State::Smartcard { .. }
        | State::Display { .. }
        | State::Printer(_)
        | State::Scanner(_)
        | State::Printer3d(_)
        | State::Midi(_)
        | State::Network(_)
        | State::Bluetooth { .. }
        | State::Ble { .. } => Vec::new(),
        // Two reports, telephony and consumer: `headset::reports`.
        State::Headset { .. } => Vec::new(),
    }
}

/// A mouse report: held buttons from `state`, plus one step of relative motion; an absolute
/// mouse's X/Y are where `state` says it is instead, and `dx`/`dy` are not used.
pub fn mouse_report(state: &State, dx: i16, dy: i16, wheel: i8, pan: i8) -> Vec<u8> {
    let mut buttons = 0u8;
    let (mut x, mut y) = (dx.to_le_bytes(), dy.to_le_bytes());
    if let State::Mouse { held, absolute, at } = state {
        if *absolute {
            let at = at.unwrap_or_default();
            (x, y) = (coord(at[0]), coord(at[1]));
        }
        for b in held {
            buttons |= match b {
                MouseButton::Left => 1,
                MouseButton::Right => 2,
                MouseButton::Middle => 4,
                MouseButton::Back => 8,
                MouseButton::Forward => 16,
            };
        }
    }
    let mut r = vec![buttons];
    r.extend_from_slice(&x);
    r.extend_from_slice(&y);
    r.push(wheel as u8);
    r.push(pan as u8);
    r
}

/// The input reports one event makes on a keyboard, mouse, gamepad or pen, whose state
/// already includes it: a large movement or scroll takes several. A touchscreen's reports
/// carry the fingers that just lifted, which only the device remembers, and only a controller
/// model has motion sensors, so both are refused here.
pub fn event_reports(event: &InputEvent, state: &State) -> Result<Vec<Vec<u8>>> {
    Ok(match *event {
        InputEvent::MouseMove { dx, dy } => {
            let (xs, ys) = (steps(dx, i16::MAX as i32), steps(dy, i16::MAX as i32));
            (0..xs.len().max(ys.len()))
                .map(|i| {
                    mouse_report(
                        state,
                        xs.get(i).copied().unwrap_or(0) as i16,
                        ys.get(i).copied().unwrap_or(0) as i16,
                        0,
                        0,
                    )
                })
                .collect()
        }
        InputEvent::MouseWheel { dx, dy } => {
            // HID wheel +1 is away from the user (scroll up); agents say +dy = down.
            let (xs, ys) = (steps(dx, i8::MAX as i32), steps(-dy, i8::MAX as i32));
            (0..xs.len().max(ys.len()))
                .map(|i| {
                    mouse_report(
                        state,
                        0,
                        0,
                        ys.get(i).copied().unwrap_or(0) as i8,
                        xs.get(i).copied().unwrap_or(0) as i8,
                    )
                })
                .collect()
        }
        InputEvent::Touch { .. } => {
            return Err(Error::internal(
                "a touch report comes from the touchscreen's own state",
            ))
        }
        InputEvent::Motion(_) => {
            return Err(Error::new(
                ErrorCode::WrongKind,
                "a HID gamepad has no motion sensors",
            ))
        }
        InputEvent::Key { .. }
        | InputEvent::MouseButton { .. }
        | InputEvent::MouseMoveTo { .. }
        | InputEvent::PadButton { .. }
        | InputEvent::Stick { .. }
        | InputEvent::Trigger { .. }
        | InputEvent::HeadsetButton { .. }
        | InputEvent::Pen(_) => vec![report(state)],
    })
}

/// A keyboard's LEDs, from its output report (HID Usage Tables, LED page: Num Lock 1, Caps
/// Lock 2, Scroll Lock 3, as the boot keyboard's bits 0 to 2).
pub fn keyboard_leds(output_report: u8) -> serde_json::Value {
    serde_json::json!({ "num_lock": output_report & 1 != 0, "caps_lock": output_report & 2 != 0, "scroll_lock": output_report & 4 != 0 })
}

/// Split a large relative movement into steps each report can carry.
pub fn steps(total: i32, max: i32) -> Vec<i32> {
    let mut left = total;
    let mut out = Vec::new();
    while left != 0 {
        let step = left.clamp(-max, max);
        out.push(step);
        left -= step;
    }
    out
}

/// Button number on the Button page. hid-input maps button *n* of a Gamepad collection to
/// `BTN_GAMEPAD + n - 1`: 1 SOUTH, 2 EAST, 3 C, 4 NORTH, 5 WEST, 6 Z, 7 TL, 8 TR,
/// 9 TL2, 10 TR2, 11 SELECT, 12 START, 13 MODE, 14 THUMBL, 15 THUMBR. Face buttons are
/// positional (Documentation/input/gamepad.rst): Xbox Y is north, X is west. Buttons past 16
/// become `BTN_TRIGGER_HAPPY1` onward (hid-input.c, `HID_UP_BUTTON` in a gamepad): Share,
/// Mic and the touchpad click are 1 to 3, and the paddles 5 to 8 in the order xpad gives an
/// Elite's (P1, P3, P2, P4: the order of their bits in its report). The d-pad travels on the hat switch instead.
fn gamepad_button_number(b: GamepadButton) -> Option<u16> {
    use GamepadButton::*;
    Some(match b {
        A => 1,
        B => 2,
        Y => 4,
        X => 5,
        LeftBumper => 7,
        RightBumper => 8,
        Back => 11,
        Start => 12,
        Guide => 13,
        LeftStick => 14,
        RightStick => 15,
        Share => 17,
        MicMute => 18,
        Touchpad => 19,
        Paddle1 => 21,
        Paddle2 => 22,
        Paddle3 => 23,
        Paddle4 => 24,
        DpadUp | DpadDown | DpadLeft | DpadRight => return None,
        // Not on the generic gamepad: core refuses them for it.
        Fn1 | Fn2 | C | QuickAccess | LeftPad | RightPad => return None,
    })
}

/// Hat switch value: 0 = up, clockwise in 45° steps, 8 (out of range) = centered.
pub(crate) fn hat(held: &std::collections::BTreeSet<GamepadButton>) -> u8 {
    let x = held.contains(&GamepadButton::DpadRight) as i8
        - held.contains(&GamepadButton::DpadLeft) as i8;
    let y =
        held.contains(&GamepadButton::DpadDown) as i8 - held.contains(&GamepadButton::DpadUp) as i8;
    match (x, y) {
        (0, -1) => 0,
        (1, -1) => 1,
        (1, 0) => 2,
        (1, 1) => 3,
        (0, 1) => 4,
        (-1, 1) => 5,
        (-1, 0) => 6,
        (-1, -1) => 7,
        _ => 8,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use agent_hardware_core::InputEvent;

    #[test]
    fn a_touching_pen_reports_pressure_above_the_threshold_in_order() {
        let pressure = |r: &[u8]| u16::from_le_bytes([r[5], r[6]]);
        let mut pen = PenState {
            at: Some([0.5, 0.5]),
            ..PenState::default()
        };
        let mut hover = pen_report(&pen);
        pen_report_tip_by_pressure(&mut hover, 0.75);
        assert_eq!(pressure(&hover), 0, "hovering stays at 0");
        pen.touching = true;
        let at = |p: f32| {
            let mut r = pen_report(&PenState { pressure: p, ..pen });
            pen_report_tip_by_pressure(&mut r, 0.75);
            pressure(&r)
        };
        assert_eq!(
            at(0.0),
            3072,
            "a touch with no pressure is at the threshold"
        );
        assert!(at(0.3) > at(0.0) && at(0.7) > at(0.3));
        assert_eq!(at(1.0), 4095);
    }

    #[test]
    fn a_touch_without_moving_nudges_x_by_one_unit() {
        let hover = pen_report(&PenState {
            at: Some([0.5, 0.5]),
            ..PenState::default()
        });
        let mut down = pen_report(&PenState {
            at: Some([0.5, 0.5]),
            touching: true,
            pressure: 0.5,
            ..PenState::default()
        });
        let x = |r: &[u8]| u16::from_le_bytes([r[1], r[2]]);
        let before = x(&down);
        pen_report_nudge_if_still(&mut down, Some(&hover));
        assert_eq!(x(&down), before + 1);
        let mut moved = pen_report(&PenState {
            at: Some([0.6, 0.5]),
            touching: true,
            ..PenState::default()
        });
        let unchanged = moved.clone();
        pen_report_nudge_if_still(&mut moved, Some(&down));
        assert_eq!(moved, unchanged, "a report that moves is left alone");
        let mut edge = pen_report(&PenState {
            at: Some([1.0, 0.5]),
            touching: true,
            ..PenState::default()
        });
        pen_report_nudge_if_still(
            &mut edge,
            Some(&pen_report(&PenState {
                at: Some([1.0, 0.5]),
                ..PenState::default()
            })),
        );
        assert_eq!(x(&edge), 32766, "at the far edge it moves back");
    }

    #[test]
    fn keyboard_report_packs_modifiers_and_keys() {
        let mut s = State::new(DeviceKind::Keyboard);
        for key in [Key::LeftCtrl, Key::LeftShift, Key::T] {
            s.apply(&InputEvent::Key { key, down: true }).unwrap();
        }
        assert_eq!(report(&s), vec![0b11, 0, 0x17, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn gamepad_report() {
        let mut s = State::new(DeviceKind::Gamepad);
        assert_eq!(report(&s)[3], 8, "hat centered");
        s.apply(&InputEvent::PadButton {
            button: GamepadButton::A,
            down: true,
        })
        .unwrap();
        s.apply(&InputEvent::PadButton {
            button: GamepadButton::Paddle4,
            down: true,
        })
        .unwrap();
        s.apply(&InputEvent::PadButton {
            button: GamepadButton::DpadUp,
            down: true,
        })
        .unwrap();
        s.apply(&InputEvent::Stick {
            stick: agent_hardware_core::Stick::Left,
            x: 1.0,
            y: 1.0,
        })
        .unwrap();
        s.apply(&InputEvent::Trigger {
            trigger: agent_hardware_core::Trigger::Right,
            value: 1.0,
        })
        .unwrap();
        let r = report(&s);
        assert_eq!(r.len(), GAMEPAD_REPORT_LEN);
        assert_eq!(
            &r[0..4],
            &[1, 0, 0x80, 0],
            "A is button 1, the last paddle button 24, the hat up"
        );
        assert_eq!(i16::from_le_bytes([r[4], r[5]]), 32767);
        assert_eq!(
            i16::from_le_bytes([r[6], r[7]]),
            -32767,
            "stick up is HID -Y"
        );
        assert_eq!(u16::from_le_bytes([r[14], r[15]]), 1023);
    }

    #[test]
    fn steps_split() {
        assert_eq!(steps(300, 127), vec![127, 127, 46]);
        assert_eq!(steps(-5, 127), vec![-5]);
        assert!(steps(0, 127).is_empty());
    }

    /// Bits each report ID's input, output or feature items add up to, walking the descriptor as a
    /// host's parser does (HID 1.11 §6.2.2): Report Size, Report Count and Report ID are global
    /// and saved by Push, restored by Pop.
    pub(crate) fn report_bits(d: &[u8]) -> std::collections::BTreeMap<(u8, u8), u32> {
        let (mut size, mut count, mut id) = (0u32, 0u32, 0u8);
        let mut stack = Vec::new();
        let mut bits = std::collections::BTreeMap::new();
        let (mut depth, mut i) = (0i32, 0);
        while i < d.len() {
            let prefix = d[i];
            let len = match prefix & 0b11 {
                3 => 4,
                n => n as usize,
            };
            let value = d[i + 1..i + 1 + len]
                .iter()
                .rev()
                .fold(0u32, |v, b| v << 8 | *b as u32);
            match prefix & 0xFC {
                0x74 => size = value,
                0x94 => count = value,
                0x84 => id = value as u8,
                0xA4 => stack.push((size, count, id)),
                0xB4 => (size, count, id) = stack.pop().expect("Pop without Push"),
                0x80 | 0x90 | 0xB0 => *bits.entry((prefix & 0xFC, id)).or_insert(0) += size * count,
                0xA0 => depth += 1,
                0xC0 => depth -= 1,
                _ => {}
            }
            i += 1 + len;
        }
        assert_eq!(i, d.len(), "items end on the last byte");
        assert_eq!(
            (depth, stack.len()),
            (0, 0),
            "every collection and push is closed"
        );
        bits
    }

    #[test]
    fn a_battery_numbers_the_reports_and_adds_its_own() {
        let d = with_battery(GAMEPAD_REPORT_DESCRIPTOR);
        let bits = report_bits(&d);
        assert_eq!(
            bits[&(0x80, MAIN_REPORT_ID)],
            GAMEPAD_REPORT_LEN as u32 * 8,
            "the pad's report, unchanged"
        );
        assert_eq!(
            bits[&(0x80, BATTERY_REPORT_ID)],
            (BATTERY_REPORT_LEN as u32 - 1) * 8
        );
        assert!(!bits.contains_key(&(0x80, 0)), "every report is numbered");
        // The ID leads the collection's items, and the battery closes it.
        assert_eq!(
            &d[..8],
            &[0x05, 0x01, 0x09, 0x05, 0xA1, 0x01, 0x85, MAIN_REPORT_ID]
        );
        assert_eq!(*d.last().unwrap(), 0xC0);
        let charging = PeripheralBattery {
            level: 40,
            plugged: true,
            charging: true,
        };
        assert_eq!(battery_report(&charging), vec![BATTERY_REPORT_ID, 40, 1]);
        // Any unnumbered kind can take one.
        for d in [
            KEYBOARD_REPORT_DESCRIPTOR,
            MOUSE_REPORT_DESCRIPTOR,
            ABSOLUTE_MOUSE_REPORT_DESCRIPTOR,
            &PEN_REPORT_DESCRIPTOR,
        ] {
            let bits = report_bits(&with_battery(d));
            assert_eq!(bits[&(0x80, BATTERY_REPORT_ID)], 16);
            assert_eq!(bits[&(0x80, MAIN_REPORT_ID)], report_bits(d)[&(0x80, 0)]);
        }
    }

    #[test]
    fn descriptors_match_reports() {
        assert_eq!(KEYBOARD_REPORT_DESCRIPTOR.len(), 63);
        for (d, input) in [
            (KEYBOARD_REPORT_DESCRIPTOR, KEYBOARD_REPORT_LEN),
            (MOUSE_REPORT_DESCRIPTOR, MOUSE_REPORT_LEN),
            (ABSOLUTE_MOUSE_REPORT_DESCRIPTOR, MOUSE_REPORT_LEN),
            (GAMEPAD_REPORT_DESCRIPTOR, GAMEPAD_REPORT_LEN),
            (&PEN_REPORT_DESCRIPTOR, PEN_REPORT_LEN),
        ] {
            assert_eq!(report_bits(d)[&(0x80, 0)], input as u32 * 8);
        }
        // The touchscreen numbers its reports; each is its ID byte plus what the items add up to.
        let bits = report_bits(&TOUCHSCREEN_REPORT_DESCRIPTOR);
        assert_eq!(
            bits[&(0x80, TOUCH_REPORT_ID)],
            (TOUCH_REPORT_LEN as u32 - 1) * 8
        );
        assert_eq!(bits[&(0xB0, CONTACT_MAX_REPORT_ID)], 8);
        assert_eq!(bits[&(0xB0, INPUT_MODE_REPORT_ID)], 16);
        assert_eq!(TOUCH_REPORT_LEN, 64, "one full-speed packet");
        for id in [CONTACT_MAX_REPORT_ID, INPUT_MODE_REPORT_ID] {
            let len = feature_report(DeviceKind::Touchscreen, id, None)
                .unwrap()
                .len() as u32;
            assert_eq!((len - 1) * 8, bits[&(0xB0, id)]);
        }
    }

    #[test]
    fn an_absolute_mouse_reports_where_it_is_with_every_report() {
        let mut state = State::Mouse {
            held: Default::default(),
            absolute: true,
            at: None,
        };
        state
            .apply(&InputEvent::MouseMoveTo { at: [1.0, 0.5] })
            .unwrap();
        let moved = report(&state);
        assert_eq!(
            &moved[1..5],
            &[0xFF, 0x7F, 0x00, 0x40],
            "32767 and 16384, little-endian"
        );
        state
            .apply(&InputEvent::MouseButton {
                button: MouseButton::Left,
                down: true,
            })
            .unwrap();
        let click = report(&state);
        assert_eq!(
            (click[0], &click[1..5]),
            (1, &moved[1..5]),
            "a click stays where the mouse is"
        );
        // The wheel too: the counts a relative mouse would move by are not used.
        let wheel = mouse_report(&state, 5, 5, -1, 0);
        assert_eq!((&wheel[1..5], wheel[5]), (&moved[1..5], 0xFF));
        // X and Y are absolute items (Input Data,Var,Abs: 0x81 0x02) in the absolute mouse.
        let xy = |d: &[u8]| {
            d.windows(2).position(|w| w == [0x09, 0x30]).map(|i| {
                d[i..]
                    .windows(2)
                    .position(|w| w[0] == 0x81)
                    .map(|j| d[i + j + 1])
            })
        };
        assert_eq!(xy(ABSOLUTE_MOUSE_REPORT_DESCRIPTOR), Some(Some(0x02)));
        assert_eq!(xy(MOUSE_REPORT_DESCRIPTOR), Some(Some(0x06)));
    }

    #[test]
    fn touch_reports_end_contacts() {
        let mut before = [None; MAX_TOUCHES];
        let mut now = [None; MAX_TOUCHES];
        now[2] = Some([0.5, 1.0]);
        let r = touch_report(&before, &now, 0x1234);
        assert_eq!(
            &r[..7],
            &[TOUCH_REPORT_ID, 0b11, 2, 0x00, 0x40, 0xFF, 0x7F],
            "finger 2 down at the middle of the bottom edge"
        );
        assert_eq!((&r[61..63], r[63]), (&[0x34, 0x12][..], 1));
        // Finger 2 lifts while finger 0 lands: both in the report, finger 2 with its tip off.
        before = now;
        now = [None; MAX_TOUCHES];
        now[0] = Some([0.0, 0.0]);
        let r = touch_report(&before, &now, 0);
        assert_eq!(&r[1..3], &[0b11, 0]);
        assert_eq!(&r[7..13], &[0b10, 2, 0x00, 0x40, 0xFF, 0x7F]);
        assert_eq!(r[63], 2);
        // Nothing before or now: an empty report.
        assert_eq!(
            touch_report(&[None; MAX_TOUCHES], &[None; MAX_TOUCHES], 0)[63],
            0
        );
    }

    #[test]
    fn pen_reports() {
        let pen = PenState {
            at: Some([1.0, 0.0]),
            touching: true,
            pressure: 1.0,
            tilt: [-90.0, 45.0],
            barrel: true,
            eraser: false,
        };
        assert_eq!(
            pen_report(&pen),
            vec![0b10011, 0xFF, 0x7F, 0, 0, 0xFF, 0x0F, 0xA6, 45]
        );
        let erasing = PenState {
            eraser: true,
            barrel: false,
            ..pen
        };
        assert_eq!(
            pen_report(&erasing)[0],
            0b11100,
            "invert, eraser, in range; no tip"
        );
        let hovering = PenState {
            touching: false,
            pressure: 0.0,
            ..erasing
        };
        assert_eq!(pen_report(&hovering)[0], 0b10100);
        assert_eq!(pen_report(&PenState::default())[0], 0, "out of range");
    }
}
