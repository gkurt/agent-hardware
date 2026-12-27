//! `--via sendinput`: a keyboard or mouse as input injected with `SendInput`, which enters
//! Windows' raw input thread where a real device's does: the foreground window gets the keys,
//! the window under the cursor the clicks, and the user's own keyboard and mouse keep working
//! alongside.
//!
//! What it is not is a device. Nothing appears in Device Manager or among the HID devices;
//! Raw Input reports the input with no device handle (`hDevice` NULL); low-level hooks see
//! `LLKHF_INJECTED` / `LLMHF_INJECTED`; and several plugged keyboards or mice are one input
//! stream, so one's held Shift is every one's. Windows also keeps injected input from windows
//! of a higher integrity level (UIPI: an elevated app, when the daemon is not), and from the
//! secure desktop and a locked session. So the backend's caveat says this on every plug, as
//! `uinput`'s "reports itself as virtual" does on Linux, and `usb` comes first where usbip-win2
//! is installed.
//!
//! Keys go as scan codes (`KEYEVENTF_SCANCODE`), not virtual keys: Windows turns them into
//! virtual keys and characters through the foreground window's keyboard layout, as it does a
//! real keyboard's, so `type` (which maps text to keys through the host's layout) and AltGr
//! (the right Alt, from which Windows makes the left Ctrl of AltGr layouts) work as on a USB
//! keyboard.

use crate::sys;
use agent_hardware_core::{
    Backend, BackendStatus, Device, DeviceKind, Error, ErrorCode, InputEvent, Key, MouseButton,
    PlugSpec, Result, State, Via,
};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::sync::Mutex;
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
    KEYBD_EVENT_FLAGS, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE,
    MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
    MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT,
    MOUSE_EVENT_FLAGS, VIRTUAL_KEY, VK_CAPITAL, VK_NUMLOCK, VK_PAUSE, VK_SCROLL,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetPhysicalCursorPos, WHEEL_DELTA, XBUTTON1, XBUTTON2,
};

/// Pause's scan code: E1 1D 45 on the wire, which `MapVirtualKeyEx(VK_PAUSE,
/// MAPVK_VK_TO_VSC_EX)` gives as 0xE11D. `SendInput` has no flag for the E1 prefix, so Pause
/// goes as its virtual key.
const PAUSE: u16 = 0xE11D;

pub struct SendInputBackend;

impl Backend for SendInputBackend {
    fn via(&self) -> Via {
        Via::SendInput
    }

    fn kinds(&self) -> &'static [DeviceKind] {
        &[DeviceKind::Keyboard, DeviceKind::Mouse]
    }

    fn status(&self) -> BackendStatus {
        let reason = sys::input_desktop_blocked();
        BackendStatus {
            via: Via::SendInput,
            available: reason.is_none(),
            kinds: self.kinds().to_vec(),
            fix: reason.is_some().then(|| "unlock the session, and run agent-hardware in the signed-in user's desktop session".into()),
            reason,
        }
    }

    fn caveat(&self, kind: DeviceKind) -> Option<String> {
        Some(format!(
            "this {} is input injected with SendInput, not a device: apps get its {}, but it is not among the computer's devices, Windows marks the input as injected (games and apps that read devices through Raw Input see no device behind it), windows of elevated apps ignore it unless agent-hardware runs elevated, and several plugged keyboards or mice are one stream of input; plug it --via usb for a real USB device",
            kind.name(),
            if kind == DeviceKind::Keyboard { "keys" } else { "motion, clicks and wheel" },
        ))
    }

    fn plug(&self, spec: &PlugSpec) -> Result<Box<dyn Device>> {
        match spec.kind {
            DeviceKind::Keyboard | DeviceKind::Mouse => {}
            DeviceKind::Gamepad
            | DeviceKind::Camera
            | DeviceKind::Microphone
            | DeviceKind::Speaker
            | DeviceKind::Storage
            | DeviceKind::Serial
            | DeviceKind::Touchscreen
            | DeviceKind::Pen
            | DeviceKind::SecurityKey
            | DeviceKind::Gps
            | DeviceKind::Sensors
            | DeviceKind::Battery
            | DeviceKind::Smartcard
            | DeviceKind::Display
            | DeviceKind::Headset
            | DeviceKind::Printer
            | DeviceKind::Midi
            | DeviceKind::Scanner
            | DeviceKind::Printer3d
            | DeviceKind::Network
            | DeviceKind::Bluetooth
            | DeviceKind::Ble => {
                return Err(Error::new(
                    ErrorCode::Unsupported,
                    format!(
                        "SendInput injects keys and mouse input only; plug a {} --via usb",
                        spec.kind.name()
                    ),
                ))
            }
        }
        if let Some(reason) = sys::input_desktop_blocked() {
            return Err(Error::new(ErrorCode::BackendUnavailable, reason)
                .with_fix(self.status().fix.unwrap_or_default()));
        }
        Ok(Box::new(SendInputDevice {
            kind: spec.kind,
            inner: Mutex::new(Inner::default()),
        }))
    }
}

#[derive(Default)]
struct Inner {
    keys: BTreeSet<Key>,
    buttons: BTreeSet<MouseButton>,
    injected: u64,
}

pub struct SendInputDevice {
    kind: DeviceKind,
    inner: Mutex<Inner>,
}

/// The set 1 scan code Windows gives a key (as `MapVirtualKeyEx(..., MAPVK_VK_TO_VSC_EX)`
/// does): 0xE0xx for the keys a PC keyboard sends with the E0 prefix, which `SendInput` marks
/// `KEYEVENTF_EXTENDEDKEY`. USB HID keyboards reach Windows as these too: kbdhid translates
/// usages to scan codes ("Keyboard Scan Code Specification", Microsoft, rev. 1.3a, annex).
fn scan_code(key: Key) -> u16 {
    use Key::*;
    match key {
        Escape => 0x01,
        D1 => 0x02,
        D2 => 0x03,
        D3 => 0x04,
        D4 => 0x05,
        D5 => 0x06,
        D6 => 0x07,
        D7 => 0x08,
        D8 => 0x09,
        D9 => 0x0A,
        D0 => 0x0B,
        Minus => 0x0C,
        Equal => 0x0D,
        Backspace => 0x0E,
        Tab => 0x0F,
        Q => 0x10,
        W => 0x11,
        E => 0x12,
        R => 0x13,
        T => 0x14,
        Y => 0x15,
        U => 0x16,
        I => 0x17,
        O => 0x18,
        P => 0x19,
        LeftBracket => 0x1A,
        RightBracket => 0x1B,
        Enter => 0x1C,
        LeftCtrl => 0x1D,
        A => 0x1E,
        S => 0x1F,
        D => 0x20,
        F => 0x21,
        G => 0x22,
        H => 0x23,
        J => 0x24,
        K => 0x25,
        L => 0x26,
        Semicolon => 0x27,
        Apostrophe => 0x28,
        Grave => 0x29,
        LeftShift => 0x2A,
        Backslash => 0x2B,
        Z => 0x2C,
        X => 0x2D,
        C => 0x2E,
        V => 0x2F,
        B => 0x30,
        N => 0x31,
        M => 0x32,
        Comma => 0x33,
        Period => 0x34,
        Slash => 0x35,
        RightShift => 0x36,
        LeftAlt => 0x38,
        Space => 0x39,
        CapsLock => 0x3A,
        F1 => 0x3B,
        F2 => 0x3C,
        F3 => 0x3D,
        F4 => 0x3E,
        F5 => 0x3F,
        F6 => 0x40,
        F7 => 0x41,
        F8 => 0x42,
        F9 => 0x43,
        F10 => 0x44,
        // A plain 45, though Windows flags Num Lock's messages extended (its layouts mark
        // it KBDEXT); Pause is the 45 after E1 1D.
        NumLock => 0x45,
        ScrollLock => 0x46,
        Iso102 => 0x56,
        F11 => 0x57,
        F12 => 0x58,
        // Set 1's codes for the keys Windows' HID keyboard driver maps usages 0x68-0x73 to.
        F13 => 0x64,
        F14 => 0x65,
        F15 => 0x66,
        F16 => 0x67,
        F17 => 0x68,
        F18 => 0x69,
        F19 => 0x6A,
        F20 => 0x6B,
        F21 => 0x6C,
        F22 => 0x6D,
        F23 => 0x6E,
        F24 => 0x76,
        RightCtrl => 0xE01D,
        PrintScreen => 0xE037,
        RightAlt => 0xE038,
        Pause => PAUSE,
        Home => 0xE047,
        Up => 0xE048,
        PageUp => 0xE049,
        Left => 0xE04B,
        Right => 0xE04D,
        End => 0xE04F,
        Down => 0xE050,
        PageDown => 0xE051,
        Insert => 0xE052,
        Delete => 0xE053,
        LeftMeta => 0xE05B,
        RightMeta => 0xE05C,
        Menu => 0xE05D,
    }
}

fn key_input(key: Key, down: bool) -> INPUT {
    let code = scan_code(key);
    let up = if down {
        KEYBD_EVENT_FLAGS(0)
    } else {
        KEYEVENTF_KEYUP
    };
    let ki = if code == PAUSE {
        KEYBDINPUT {
            wVk: VK_PAUSE,
            wScan: 0x45,
            dwFlags: up,
            ..Default::default()
        }
    } else {
        let extended = if code & 0xFF00 == 0xE000 {
            KEYEVENTF_EXTENDEDKEY
        } else {
            KEYBD_EVENT_FLAGS(0)
        };
        KEYBDINPUT {
            wVk: VIRTUAL_KEY(0),
            wScan: code & 0xFF,
            dwFlags: KEYEVENTF_SCANCODE | extended | up,
            ..Default::default()
        }
    };
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki },
    }
}

fn mouse_input(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32, data: i32) -> INPUT {
    let mi = MOUSEINPUT {
        dx,
        dy,
        mouseData: data as u32,
        dwFlags: flags,
        ..Default::default()
    };
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 { mi },
    }
}

fn button_input(button: MouseButton, down: bool) -> INPUT {
    let (flags, data) = match (button, down) {
        (MouseButton::Left, true) => (MOUSEEVENTF_LEFTDOWN, 0),
        (MouseButton::Left, false) => (MOUSEEVENTF_LEFTUP, 0),
        (MouseButton::Right, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
        (MouseButton::Right, false) => (MOUSEEVENTF_RIGHTUP, 0),
        (MouseButton::Middle, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
        (MouseButton::Middle, false) => (MOUSEEVENTF_MIDDLEUP, 0),
        (MouseButton::Back, true) => (MOUSEEVENTF_XDOWN, XBUTTON1),
        (MouseButton::Back, false) => (MOUSEEVENTF_XUP, XBUTTON1),
        (MouseButton::Forward, true) => (MOUSEEVENTF_XDOWN, XBUTTON2),
        (MouseButton::Forward, false) => (MOUSEEVENTF_XUP, XBUTTON2),
    };
    mouse_input(flags, 0, 0, data as i32)
}

/// Where an absolute move lands: 0..65535 across the primary display, which is what
/// `MOUSEEVENTF_ABSOLUTE` without `MOUSEEVENTF_VIRTUALDESK` spans, and what Windows makes of
/// a USB absolute mouse's report too.
fn normalized(v: f32) -> i32 {
    (v.clamp(0.0, 1.0) * 65535.0).round() as i32
}

/// What one event injects. Relative motion is a mouse's: Windows applies the user's pointer
/// speed and acceleration to it, and Raw Input readers (pointer lock) get the counts. An
/// absolute mouse's move goes straight to its point.
fn inputs(event: &InputEvent) -> Option<Vec<INPUT>> {
    let wheel = WHEEL_DELTA as i32;
    Some(match *event {
        InputEvent::Key { key, down } => vec![key_input(key, down)],
        InputEvent::MouseButton { button, down } => vec![button_input(button, down)],
        InputEvent::MouseMove { dx, dy } => vec![mouse_input(MOUSEEVENTF_MOVE, dx, dy, 0)],
        InputEvent::MouseMoveTo { at } => vec![mouse_input(
            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE,
            normalized(at[0]),
            normalized(at[1]),
            0,
        )],
        // A positive WHEEL turns the wheel away from the user (scrolls up) and a positive
        // HWHEEL tilts it right; agents' +dy is down and +dx right.
        InputEvent::MouseWheel { dx, dy } => {
            let mut v = Vec::new();
            if dy != 0 {
                v.push(mouse_input(MOUSEEVENTF_WHEEL, 0, 0, -dy * wheel));
            }
            if dx != 0 {
                v.push(mouse_input(MOUSEEVENTF_HWHEEL, 0, 0, dx * wheel));
            }
            v
        }
        InputEvent::PadButton { .. }
        | InputEvent::Stick { .. }
        | InputEvent::Trigger { .. }
        | InputEvent::HeadsetButton { .. }
        | InputEvent::Touch { .. }
        | InputEvent::Pen(_)
        | InputEvent::Motion(_) => return None,
    })
}

impl SendInputDevice {
    fn inject(&self, batch: &[INPUT], inner: &mut Inner) -> Result<()> {
        if batch.is_empty() {
            return Ok(());
        }
        // SAFETY: a slice of initialized INPUTs and their size.
        let sent = unsafe { SendInput(batch, std::mem::size_of::<INPUT>() as i32) };
        if sent as usize != batch.len() {
            let err = windows::core::Error::from_win32();
            // SendInput fails (ERROR_ACCESS_DENIED) when the input desktop is not this
            // process's: a locked session or the secure desktop.
            let reason = sys::input_desktop_blocked().unwrap_or_else(|| {
                format!(
                    "SendInput injected {sent} of {} inputs: {}",
                    batch.len(),
                    err.message()
                )
            });
            return Err(Error::new(ErrorCode::PermissionDenied, reason));
        }
        inner.injected += batch.len() as u64;
        Ok(())
    }
}

/// Whether a toggle key's light would be on: Windows keeps one state for every keyboard.
fn toggled(vk: VIRTUAL_KEY) -> bool {
    // SAFETY: no preconditions.
    unsafe { GetKeyState(vk.0 as i32) & 1 != 0 }
}

impl Device for SendInputDevice {
    fn send(&self, event: &InputEvent, state: &State) -> Result<()> {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let Some(batch) = inputs(event) else {
            return Err(Error::new(
                ErrorCode::WrongKind,
                format!("a {} cannot send that", self.kind.name()),
            ));
        };
        self.inject(&batch, &mut inner)?;
        match state {
            State::Keyboard { held } => inner.keys = held.clone(),
            State::Mouse { held, .. } => inner.buttons = held.clone(),
            _ => {}
        }
        Ok(())
    }

    fn details(&self) -> Value {
        json!({ "injected_by": "SendInput", "elevated": sys::elevated() })
    }

    fn observed(&self) -> Value {
        let inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        match self.kind {
            DeviceKind::Mouse => {
                let mut at = POINT::default();
                // SAFETY: writes one POINT.
                let cursor = unsafe { GetPhysicalCursorPos(&mut at) }
                    .ok()
                    .map(|_| [at.x, at.y]);
                json!({ "injected": inner.injected, "cursor": cursor })
            }
            _ => json!({
                "injected": inner.injected,
                // The system's lock states, which every keyboard's lights show.
                "leds": { "caps_lock": toggled(VK_CAPITAL), "num_lock": toggled(VK_NUMLOCK), "scroll_lock": toggled(VK_SCROLL) },
            }),
        }
    }

    fn unplug(&self) -> Result<()> {
        // A real device that goes away releases what it held; injected input has no such
        // end, so let go of it here, or Windows would think a key or button stays down.
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let mut batch: Vec<INPUT> = std::mem::take(&mut inner.keys)
            .into_iter()
            .rev()
            .map(|k| key_input(k, false))
            .collect();
        batch.extend(
            std::mem::take(&mut inner.buttons)
                .into_iter()
                .map(|b| button_input(b, false)),
        );
        let _ = self.inject(&batch, &mut inner);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyboardLayout, MapVirtualKeyExW, MAPVK_VSC_TO_VK_EX, VK_APPS, VK_BACK, VK_DELETE,
        VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_F10, VK_F11, VK_F12, VK_F13, VK_F16, VK_F20, VK_F24,
        VK_HOME, VK_INSERT, VK_LCONTROL, VK_LEFT, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_NEXT, VK_PRIOR,
        VK_RCONTROL, VK_RETURN, VK_RIGHT, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SNAPSHOT, VK_SPACE,
        VK_TAB, VK_UP,
    };

    #[test]
    fn every_key_has_its_own_scan_code() {
        let mut seen = std::collections::HashMap::new();
        for key in Key::ALL {
            let code = scan_code(*key);
            assert!(code & 0xFF != 0, "{key} has no scan code");
            assert!(
                matches!(code >> 8, 0 | 0xE0 | 0xE1),
                "{key}: {code:#x} has no set 1 prefix"
            );
            if let Some(other) = seen.insert(code, *key) {
                panic!("{key} and {other} share scan code {code:#x}");
            }
        }
    }

    /// The keys whose virtual key no layout changes: Windows itself turns our scan codes
    /// into them, through the layout this thread has.
    #[test]
    fn windows_reads_the_layout_independent_keys_back() {
        let keys = [
            (Key::Escape, VK_ESCAPE),
            (Key::Enter, VK_RETURN),
            (Key::Backspace, VK_BACK),
            (Key::Tab, VK_TAB),
            (Key::Space, VK_SPACE),
            (Key::CapsLock, VK_CAPITAL),
            (Key::F1, VK_F1),
            (Key::F10, VK_F10),
            (Key::F11, VK_F11),
            (Key::F12, VK_F12),
            (Key::F13, VK_F13),
            (Key::F16, VK_F16),
            (Key::F20, VK_F20),
            (Key::F24, VK_F24),
            (Key::PrintScreen, VK_SNAPSHOT),
            (Key::ScrollLock, VK_SCROLL),
            (Key::Pause, VK_PAUSE),
            (Key::NumLock, VK_NUMLOCK),
            (Key::Insert, VK_INSERT),
            (Key::Home, VK_HOME),
            (Key::PageUp, VK_PRIOR),
            (Key::Delete, VK_DELETE),
            (Key::End, VK_END),
            (Key::PageDown, VK_NEXT),
            (Key::Right, VK_RIGHT),
            (Key::Left, VK_LEFT),
            (Key::Down, VK_DOWN),
            (Key::Up, VK_UP),
            (Key::Menu, VK_APPS),
            (Key::LeftCtrl, VK_LCONTROL),
            (Key::LeftShift, VK_LSHIFT),
            (Key::LeftAlt, VK_LMENU),
            (Key::LeftMeta, VK_LWIN),
            (Key::RightCtrl, VK_RCONTROL),
            (Key::RightShift, VK_RSHIFT),
            (Key::RightAlt, VK_RMENU),
            (Key::RightMeta, VK_RWIN),
        ];
        // SAFETY: no preconditions; reads this thread's layout.
        let layout = unsafe { GetKeyboardLayout(0) };
        for (key, vk) in keys {
            // SAFETY: a lookup in a loaded layout.
            let got =
                unsafe { MapVirtualKeyExW(scan_code(key) as u32, MAPVK_VSC_TO_VK_EX, layout) };
            assert_eq!(got, vk.0 as u32, "{key} ({:#x})", scan_code(key));
        }
    }

    #[test]
    fn keys_go_as_scan_codes_and_pause_as_its_virtual_key() {
        let ki = |i: INPUT| unsafe { i.Anonymous.ki };
        let up = ki(key_input(Key::RightAlt, false));
        assert_eq!((up.wVk, up.wScan), (VIRTUAL_KEY(0), 0x38));
        assert_eq!(
            up.dwFlags,
            KEYEVENTF_SCANCODE | KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP
        );
        let a = ki(key_input(Key::A, true));
        assert_eq!((a.wScan, a.dwFlags), (0x1E, KEYEVENTF_SCANCODE));
        let pause = ki(key_input(Key::Pause, true));
        assert_eq!((pause.wVk, pause.dwFlags), (VK_PAUSE, KEYBD_EVENT_FLAGS(0)));
    }

    #[test]
    fn mouse_events_map_to_mouse_input() {
        let mi = |e: InputEvent| {
            inputs(&e)
                .unwrap()
                .into_iter()
                .map(|i| unsafe { i.Anonymous.mi })
                .collect::<Vec<_>>()
        };
        let motion = mi(InputEvent::MouseMove { dx: 120, dy: -40 });
        assert_eq!(
            (motion[0].dx, motion[0].dy, motion[0].dwFlags),
            (120, -40, MOUSEEVENTF_MOVE)
        );
        // Agents' +dy scrolls down: a negative WHEEL.
        let down = mi(InputEvent::MouseWheel { dx: 0, dy: 3 });
        assert_eq!(down.len(), 1);
        assert_eq!(
            (down[0].dwFlags, down[0].mouseData as i32),
            (MOUSEEVENTF_WHEEL, -360)
        );
        let left = mi(InputEvent::MouseWheel { dx: -2, dy: 0 });
        assert_eq!(
            (left[0].dwFlags, left[0].mouseData as i32),
            (MOUSEEVENTF_HWHEEL, -240)
        );
        let to = mi(InputEvent::MouseMoveTo { at: [0.0, 1.0] });
        assert_eq!(
            (to[0].dx, to[0].dy, to[0].dwFlags),
            (0, 65535, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE)
        );
        let back = mi(InputEvent::MouseButton {
            button: MouseButton::Back,
            down: true,
        });
        assert_eq!(
            (back[0].dwFlags, back[0].mouseData),
            (MOUSEEVENTF_XDOWN, XBUTTON1 as u32)
        );
        assert!(inputs(&InputEvent::Touch {
            points: [None; agent_hardware_core::MAX_TOUCHES]
        })
        .is_none());
    }
}
