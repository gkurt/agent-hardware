//! HID class functions: report descriptors, and the reports that render a [`State`].
//!
//! The descriptors are written so the host's generic HID driver maps them the way it maps
//! physical devices: the keyboard is a boot keyboard; the gamepad is a Generic Desktop
//! *Gamepad* collection, which Linux's hid-input turns into `BTN_SOUTH`..., `ABS_X/Y/RX/RY`,
//! `ABS_Z/RZ` triggers and an `ABS_HAT0` d-pad — the same layout `xpad` gives an Xbox pad.

use crate::descriptors::HidInterface;
use agent_hardware_core::{DeviceKind, GamepadButton, Key, MouseButton, State};

/// Boot keyboard (HID 1.11 appendix B.1): modifiers, reserved, six keys; five LED outputs.
pub const KEYBOARD_REPORT_DESCRIPTOR: &[u8] = &[
    0x05, 0x01, 0x09, 0x06, 0xA1, 0x01, // Generic Desktop, Keyboard, Application
    0x05, 0x07, 0x19, 0xE0, 0x29, 0xE7, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x08, 0x81, 0x02, // modifiers
    0x95, 0x01, 0x75, 0x08, 0x81, 0x01, // reserved byte
    0x95, 0x05, 0x75, 0x01, 0x05, 0x08, 0x19, 0x01, 0x29, 0x05, 0x91, 0x02, // LEDs
    0x95, 0x01, 0x75, 0x03, 0x91, 0x01, // LED padding
    0x95, 0x06, 0x75, 0x08, 0x15, 0x00, 0x25, 0x65, 0x05, 0x07, 0x19, 0x00, 0x29, 0x65, 0x81, 0x00, // keys
    0xC0,
];

/// Five buttons, 16-bit relative X/Y, 8-bit vertical wheel and horizontal pan (AC Pan).
pub const MOUSE_REPORT_DESCRIPTOR: &[u8] = &[
    0x05, 0x01, 0x09, 0x02, 0xA1, 0x01, // Generic Desktop, Mouse, Application
    0x09, 0x01, 0xA1, 0x00, // Pointer, Physical
    0x05, 0x09, 0x19, 0x01, 0x29, 0x05, 0x15, 0x00, 0x25, 0x01, 0x95, 0x05, 0x75, 0x01, 0x81, 0x02, // buttons
    0x95, 0x01, 0x75, 0x03, 0x81, 0x01, // padding
    0x05, 0x01, 0x09, 0x30, 0x09, 0x31, 0x16, 0x01, 0x80, 0x26, 0xFF, 0x7F, 0x75, 0x10, 0x95, 0x02, 0x81, 0x06, // X, Y
    0x09, 0x38, 0x15, 0x81, 0x25, 0x7F, 0x75, 0x08, 0x95, 0x01, 0x81, 0x06, // wheel
    0x05, 0x0C, 0x0A, 0x38, 0x02, 0x15, 0x81, 0x25, 0x7F, 0x75, 0x08, 0x95, 0x01, 0x81, 0x06, // AC Pan
    0xC0, 0xC0,
];

/// Sixteen buttons, a hat switch, four 16-bit stick axes and two 10-bit triggers.
pub const GAMEPAD_REPORT_DESCRIPTOR: &[u8] = &[
    0x05, 0x01, 0x09, 0x05, 0xA1, 0x01, // Generic Desktop, Gamepad, Application
    0x05, 0x09, 0x19, 0x01, 0x29, 0x10, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x10, 0x81, 0x02, // buttons 1-16
    0x05, 0x01, 0x09, 0x39, 0x15, 0x00, 0x25, 0x07, 0x35, 0x00, 0x46, 0x3B, 0x01, 0x65, 0x14, // hat: 0-7, 0-315 degrees
    0x75, 0x04, 0x95, 0x01, 0x81, 0x42, // ... 4 bits, null state
    0x65, 0x00, 0x35, 0x00, 0x45, 0x00, 0x75, 0x04, 0x95, 0x01, 0x81, 0x01, // padding; reset unit and physical range
    0x09, 0x30, 0x09, 0x31, 0x09, 0x33, 0x09, 0x34, // X, Y, Rx, Ry
    0x16, 0x01, 0x80, 0x26, 0xFF, 0x7F, 0x75, 0x10, 0x95, 0x04, 0x81, 0x02,
    0x09, 0x32, 0x09, 0x35, 0x15, 0x00, 0x26, 0xFF, 0x03, 0x75, 0x10, 0x95, 0x02, 0x81, 0x02, // Z, Rz triggers
    0xC0,
];

pub const KEYBOARD_REPORT_LEN: usize = 8;
pub const MOUSE_REPORT_LEN: usize = 7;
pub const GAMEPAD_REPORT_LEN: usize = 15;

/// The report descriptor for a HID kind; `None` for kinds that are not HID (cameras).
pub fn report_descriptor(kind: DeviceKind) -> Option<&'static [u8]> {
    match kind {
        DeviceKind::Keyboard => Some(KEYBOARD_REPORT_DESCRIPTOR),
        DeviceKind::Mouse => Some(MOUSE_REPORT_DESCRIPTOR),
        DeviceKind::Gamepad => Some(GAMEPAD_REPORT_DESCRIPTOR),
        DeviceKind::Camera | DeviceKind::Microphone | DeviceKind::Speaker | DeviceKind::Storage | DeviceKind::Serial => None,
    }
}

pub fn interface(kind: DeviceKind) -> Option<HidInterface> {
    let (subclass, protocol, max_packet, interval) = match kind {
        DeviceKind::Keyboard => (1, 1, 8, 1), // boot interface, keyboard
        DeviceKind::Mouse => (0, 0, 8, 1),    // report protocol only: the boot mouse format is 8-bit
        DeviceKind::Gamepad => (0, 0, 16, 4),
        DeviceKind::Camera | DeviceKind::Microphone | DeviceKind::Speaker | DeviceKind::Storage | DeviceKind::Serial => return None,
    };
    Some(HidInterface {
        subclass,
        protocol,
        report_descriptor_len: report_descriptor(kind)?.len() as u16,
        endpoint: 1,
        max_packet,
        interval,
    })
}

/// HID Keyboard/Keypad page usage for `key`.
pub fn key_usage(key: Key) -> u8 {
    use Key::*;
    match key {
        A => 0x04, B => 0x05, C => 0x06, D => 0x07, E => 0x08, F => 0x09, G => 0x0A, H => 0x0B,
        I => 0x0C, J => 0x0D, K => 0x0E, L => 0x0F, M => 0x10, N => 0x11, O => 0x12, P => 0x13,
        Q => 0x14, R => 0x15, S => 0x16, T => 0x17, U => 0x18, V => 0x19, W => 0x1A, X => 0x1B,
        Y => 0x1C, Z => 0x1D,
        D1 => 0x1E, D2 => 0x1F, D3 => 0x20, D4 => 0x21, D5 => 0x22, D6 => 0x23, D7 => 0x24,
        D8 => 0x25, D9 => 0x26, D0 => 0x27,
        Enter => 0x28, Escape => 0x29, Backspace => 0x2A, Tab => 0x2B, Space => 0x2C,
        Minus => 0x2D, Equal => 0x2E, LeftBracket => 0x2F, RightBracket => 0x30, Backslash => 0x31,
        Semicolon => 0x33, Apostrophe => 0x34, Grave => 0x35, Comma => 0x36, Period => 0x37,
        Slash => 0x38, CapsLock => 0x39,
        F1 => 0x3A, F2 => 0x3B, F3 => 0x3C, F4 => 0x3D, F5 => 0x3E, F6 => 0x3F,
        F7 => 0x40, F8 => 0x41, F9 => 0x42, F10 => 0x43, F11 => 0x44, F12 => 0x45,
        PrintScreen => 0x46, ScrollLock => 0x47, Pause => 0x48, Insert => 0x49, Home => 0x4A,
        PageUp => 0x4B, Delete => 0x4C, End => 0x4D, PageDown => 0x4E, Right => 0x4F,
        Left => 0x50, Down => 0x51, Up => 0x52, NumLock => 0x53, Menu => 0x65,
        LeftCtrl => 0xE0, LeftShift => 0xE1, LeftAlt => 0xE2, LeftMeta => 0xE3,
        RightCtrl => 0xE4, RightShift => 0xE5, RightAlt => 0xE6, RightMeta => 0xE7,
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
        State::Gamepad { held, left_stick, right_stick, left_trigger, right_trigger } => {
            let mut r = vec![0u8; GAMEPAD_REPORT_LEN];
            let mut buttons = 0u16;
            for &b in held {
                if let Some(n) = gamepad_button_number(b) {
                    buttons |= 1 << (n - 1);
                }
            }
            r[0..2].copy_from_slice(&buttons.to_le_bytes());
            r[2] = hat(held);
            let axes = [left_stick[0], -left_stick[1], right_stick[0], -right_stick[1]];
            for (i, v) in axes.iter().enumerate() {
                let raw = (v * 32767.0).round() as i16;
                r[3 + i * 2..5 + i * 2].copy_from_slice(&raw.to_le_bytes());
            }
            for (i, v) in [left_trigger, right_trigger].iter().enumerate() {
                let raw = (*v * 1023.0).round() as u16;
                r[11 + i * 2..13 + i * 2].copy_from_slice(&raw.to_le_bytes());
            }
            r
        }
        State::Camera { .. } | State::Microphone { .. } | State::Speaker { .. } | State::Storage { .. } | State::Serial => Vec::new(),
    }
}

/// A mouse report: held buttons from `state`, plus one step of relative motion.
pub fn mouse_report(state: &State, dx: i16, dy: i16, wheel: i8, pan: i8) -> Vec<u8> {
    let mut buttons = 0u8;
    if let State::Mouse { held } = state {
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
    r.extend_from_slice(&dx.to_le_bytes());
    r.extend_from_slice(&dy.to_le_bytes());
    r.push(wheel as u8);
    r.push(pan as u8);
    r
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
/// positional (Documentation/input/gamepad.rst): Xbox Y is north, X is west.
/// The d-pad travels on the hat switch instead.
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
        DpadUp | DpadDown | DpadLeft | DpadRight => return None,
    })
}

/// Hat switch value: 0 = up, clockwise in 45° steps, 8 (out of range) = centered.
fn hat(held: &std::collections::BTreeSet<GamepadButton>) -> u8 {
    let x = held.contains(&GamepadButton::DpadRight) as i8 - held.contains(&GamepadButton::DpadLeft) as i8;
    let y = held.contains(&GamepadButton::DpadDown) as i8 - held.contains(&GamepadButton::DpadUp) as i8;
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
mod tests {
    use super::*;
    use agent_hardware_core::InputEvent;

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
        assert_eq!(report(&s)[2], 8, "hat centered");
        s.apply(&InputEvent::PadButton { button: GamepadButton::A, down: true }).unwrap();
        s.apply(&InputEvent::PadButton { button: GamepadButton::DpadUp, down: true }).unwrap();
        s.apply(&InputEvent::Stick { stick: agent_hardware_core::Stick::Left, x: 1.0, y: 1.0 }).unwrap();
        s.apply(&InputEvent::Trigger { trigger: agent_hardware_core::Trigger::Right, value: 1.0 }).unwrap();
        let r = report(&s);
        assert_eq!(r.len(), GAMEPAD_REPORT_LEN);
        assert_eq!(&r[0..3], &[1, 0, 0]);
        assert_eq!(i16::from_le_bytes([r[3], r[4]]), 32767);
        assert_eq!(i16::from_le_bytes([r[5], r[6]]), -32767, "stick up is HID -Y");
        assert_eq!(u16::from_le_bytes([r[13], r[14]]), 1023);
    }

    #[test]
    fn steps_split() {
        assert_eq!(steps(300, 127), vec![127, 127, 46]);
        assert_eq!(steps(-5, 127), vec![-5]);
        assert!(steps(0, 127).is_empty());
    }

    #[test]
    fn descriptor_lengths() {
        assert_eq!(KEYBOARD_REPORT_DESCRIPTOR.len(), 63);
        // Every descriptor closes as many collections as it opens.
        for d in [KEYBOARD_REPORT_DESCRIPTOR, MOUSE_REPORT_DESCRIPTOR, GAMEPAD_REPORT_DESCRIPTOR] {
            let mut depth = 0i32;
            let mut i = 0;
            while i < d.len() {
                let prefix = d[i];
                let size = match prefix & 0b11 { 3 => 4, n => n as usize };
                if prefix & 0xFC == 0xA0 { depth += 1; }
                if prefix == 0xC0 { depth -= 1; }
                i += 1 + size;
            }
            assert_eq!(i, d.len(), "items end on the last byte");
            assert_eq!(depth, 0);
        }
    }
}
