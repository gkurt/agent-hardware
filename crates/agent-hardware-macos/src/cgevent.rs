//! `--via cgevent`: a keyboard or mouse as input events posted into the WindowServer's HID
//! event stream (`CGEventPost` at `kCGHIDEventTap`), where they enter as a real device's
//! would: every app, the focused one or the one under the pointer, gets them.
//!
//! What it is not is a device: nothing appears among the Mac's USB or HID devices, and an
//! app that reads devices directly (IOHIDManager, GameController) sees nothing. That needs
//! `com.apple.developer.hid.virtual.device`, which the released app is signed with
//! ([`crate::iohid`], which `auto` prefers); this backend's
//! caveat says so on every plug, as `uinput`'s "reports itself as virtual" does on Linux.
//!
//! macOS drops posted events unless the process that is responsible for the daemon (the
//! terminal or app that started agent-hardware) has the Accessibility permission, so the
//! backend is unavailable until it has.

#![allow(non_upper_case_globals)]

use crate::cg::{self, CGPoint};
use agent_hardware_core::{
    Backend, BackendStatus, Device, DeviceKind, Error, ErrorCode, InputEvent, Key, MouseButton,
    PlugSpec, Result, State, Via,
};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::ffi::c_void;
use std::sync::Mutex;
use std::time::{Duration, Instant};

type CGEventRef = *mut c_void;
type CGEventSourceRef = *mut c_void;

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGEventSourceCreate(state: i32) -> CGEventSourceRef;
    fn CGEventSourceSetLocalEventsSuppressionInterval(source: CGEventSourceRef, seconds: f64);
    fn CGEventSourceFlagsState(state: i32) -> u64;
    fn CGEventCreate(source: CGEventSourceRef) -> CGEventRef;
    fn CGEventCreateKeyboardEvent(source: CGEventSourceRef, key: u16, down: bool) -> CGEventRef;
    fn CGEventCreateMouseEvent(
        source: CGEventSourceRef,
        kind: u32,
        at: CGPoint,
        button: u32,
    ) -> CGEventRef;
    fn CGEventCreateScrollWheelEvent2(
        source: CGEventSourceRef,
        units: u32,
        count: u32,
        wheel1: i32,
        wheel2: i32,
        wheel3: i32,
    ) -> CGEventRef;
    fn CGEventGetLocation(event: CGEventRef) -> CGPoint;
    fn CGEventSetType(event: CGEventRef, kind: u32);
    fn CGEventSetFlags(event: CGEventRef, flags: u64);
    fn CGEventSetIntegerValueField(event: CGEventRef, field: u32, value: i64);
    fn CGEventPost(tap: u32, event: CGEventRef);
}

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> bool;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRelease(cf: *const c_void);
}

// CGEventSourceStateID, CGEventTapLocation, CGEventType, CGEventField and CGEventFlags
// (<CoreGraphics/CGEventTypes.h>).
const kCGEventSourceStateHIDSystemState: i32 = 1;
const kCGHIDEventTap: u32 = 0;
const kCGEventLeftMouseDown: u32 = 1;
const kCGEventLeftMouseUp: u32 = 2;
const kCGEventRightMouseDown: u32 = 3;
const kCGEventRightMouseUp: u32 = 4;
const kCGEventMouseMoved: u32 = 5;
const kCGEventLeftMouseDragged: u32 = 6;
const kCGEventRightMouseDragged: u32 = 7;
const kCGEventFlagsChanged: u32 = 12;
const kCGEventOtherMouseDown: u32 = 25;
const kCGEventOtherMouseUp: u32 = 26;
const kCGEventOtherMouseDragged: u32 = 27;
const kCGScrollEventUnitLine: u32 = 1;
const kCGMouseEventClickState: u32 = 1;
const kCGMouseEventButtonNumber: u32 = 3;
const kCGMouseEventDeltaX: u32 = 4;
const kCGMouseEventDeltaY: u32 = 5;
const kCGEventFlagMaskAlphaShift: u64 = 0x0001_0000;
const kCGEventFlagMaskShift: u64 = 0x0002_0000;
const kCGEventFlagMaskControl: u64 = 0x0004_0000;
const kCGEventFlagMaskAlternate: u64 = 0x0008_0000;
const kCGEventFlagMaskCommand: u64 = 0x0010_0000;
const kCGEventFlagMaskNumericPad: u64 = 0x0020_0000;
const kCGEventFlagMaskSecondaryFn: u64 = 0x0080_0000;
// Which side a modifier is on (IOKit's NX_DEVICE*KEYMASK, <IOKit/hidsystem/IOLLEvent.h>):
// apps that tell left from right Shift read these, and a real keyboard sets them.
const NX_DEVICELCTLKEYMASK: u64 = 0x0000_0001;
const NX_DEVICELSHIFTKEYMASK: u64 = 0x0000_0002;
const NX_DEVICERSHIFTKEYMASK: u64 = 0x0000_0004;
const NX_DEVICELCMDKEYMASK: u64 = 0x0000_0008;
const NX_DEVICERCMDKEYMASK: u64 = 0x0000_0010;
const NX_DEVICELALTKEYMASK: u64 = 0x0000_0020;
const NX_DEVICERALTKEYMASK: u64 = 0x0000_0040;
const NX_DEVICERCTLKEYMASK: u64 = 0x0000_2000;

/// Two clicks of one button this close in time and place are a double click. macOS's own
/// default interval is 0.5 s.
const MULTI_CLICK: Duration = Duration::from_millis(500);
const MULTI_CLICK_DISTANCE: f64 = 4.0;

fn trusted() -> bool {
    // SAFETY: no arguments; asks TCC about this process.
    unsafe { AXIsProcessTrusted() }
}

pub struct CgEventBackend;

impl Backend for CgEventBackend {
    fn via(&self) -> Via {
        Via::CgEvent
    }

    fn kinds(&self) -> &'static [DeviceKind] {
        &[DeviceKind::Keyboard, DeviceKind::Mouse]
    }

    fn status(&self) -> BackendStatus {
        let ok = trusted();
        BackendStatus {
            via: Via::CgEvent,
            available: ok,
            kinds: self.kinds().to_vec(),
            reason: (!ok).then(|| "macOS drops posted input until the app that runs agent-hardware (your terminal) has the Accessibility permission".into()),
            fix: (!ok).then(|| "System Settings > Privacy & Security > Accessibility: allow the terminal or app that runs agent-hardware, then `agent-hardware stop`".into()),
        }
    }

    fn caveat(&self, kind: DeviceKind) -> Option<String> {
        Some(format!(
            "this {} is input posted into macOS's event stream, not a device: apps get its keys, motion and clicks, but it is not among the Mac's devices, and apps that read devices directly (games through GameController or IOHIDManager) do not see it",
            kind.name()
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
                    format!("posted events cannot make a {}", spec.kind.name()),
                ))
            }
        }
        if !trusted() {
            let s = self.status();
            return Err(
                Error::new(ErrorCode::PermissionDenied, s.reason.unwrap_or_default())
                    .with_fix(s.fix.unwrap_or_default()),
            );
        }
        // The HID system state source: its events carry the system's real keyboard type and
        // combine with what the user is pressing, as a second keyboard's would.
        // SAFETY: returns a +1 source or null.
        let source = unsafe { CGEventSourceCreate(kCGEventSourceStateHIDSystemState) };
        if source.is_null() {
            return Err(Error::internal("CGEventSourceCreate failed"));
        }
        // Without this the user's own mouse and keyboard are ignored for 0.25 s after every
        // posted event, which a second device would never do.
        // SAFETY: a live source.
        unsafe { CGEventSourceSetLocalEventsSuppressionInterval(source, 0.0) };
        Ok(Box::new(CgEventDevice {
            kind: spec.kind,
            source: Source(source),
            inner: Mutex::new(Inner::default()),
        }))
    }
}

struct Source(CGEventSourceRef);

// SAFETY: CGEventSource is usable from any thread; the daemon serializes calls per device.
unsafe impl Send for Source {}
unsafe impl Sync for Source {}

impl Drop for Source {
    fn drop(&mut self) {
        // SAFETY: the +1 reference CGEventSourceCreate returned.
        unsafe { CFRelease(self.0) }
    }
}

#[derive(Default)]
struct Inner {
    keys: BTreeSet<Key>,
    buttons: BTreeSet<MouseButton>,
    posted: u64,
    /// The last press, for click counts: button, when, where, and the count it had.
    last_press: Option<(MouseButton, Instant, CGPoint, i64)>,
}

pub struct CgEventDevice {
    kind: DeviceKind,
    source: Source,
    inner: Mutex<Inner>,
}

/// macOS's virtual key code for a key (`kVK_*`, <HIToolbox/Events.h>), and the flags a real
/// Apple keyboard puts on it: arrows are keypad keys, and the navigation and function keys
/// come through the Fn layer. `None` for F21 to F24, which macOS has no code for.
fn key_code(key: Key) -> Option<(u16, u64)> {
    let fnk = kCGEventFlagMaskSecondaryFn;
    let arrow = kCGEventFlagMaskSecondaryFn | kCGEventFlagMaskNumericPad;
    Some(match key {
        Key::A => (0x00, 0),
        Key::S => (0x01, 0),
        Key::D => (0x02, 0),
        Key::F => (0x03, 0),
        Key::H => (0x04, 0),
        Key::G => (0x05, 0),
        Key::Z => (0x06, 0),
        Key::X => (0x07, 0),
        Key::C => (0x08, 0),
        Key::V => (0x09, 0),
        Key::Iso102 => (0x0A, 0),
        Key::B => (0x0B, 0),
        Key::Q => (0x0C, 0),
        Key::W => (0x0D, 0),
        Key::E => (0x0E, 0),
        Key::R => (0x0F, 0),
        Key::Y => (0x10, 0),
        Key::T => (0x11, 0),
        Key::D1 => (0x12, 0),
        Key::D2 => (0x13, 0),
        Key::D3 => (0x14, 0),
        Key::D4 => (0x15, 0),
        Key::D6 => (0x16, 0),
        Key::D5 => (0x17, 0),
        Key::Equal => (0x18, 0),
        Key::D9 => (0x19, 0),
        Key::D7 => (0x1A, 0),
        Key::Minus => (0x1B, 0),
        Key::D8 => (0x1C, 0),
        Key::D0 => (0x1D, 0),
        Key::RightBracket => (0x1E, 0),
        Key::O => (0x1F, 0),
        Key::U => (0x20, 0),
        Key::LeftBracket => (0x21, 0),
        Key::I => (0x22, 0),
        Key::P => (0x23, 0),
        Key::Enter => (0x24, 0),
        Key::L => (0x25, 0),
        Key::J => (0x26, 0),
        Key::Apostrophe => (0x27, 0),
        Key::K => (0x28, 0),
        Key::Semicolon => (0x29, 0),
        Key::Backslash => (0x2A, 0),
        Key::Comma => (0x2B, 0),
        Key::Slash => (0x2C, 0),
        Key::N => (0x2D, 0),
        Key::M => (0x2E, 0),
        Key::Period => (0x2F, 0),
        Key::Tab => (0x30, 0),
        Key::Space => (0x31, 0),
        Key::Grave => (0x32, 0),
        Key::Backspace => (0x33, 0),
        Key::Escape => (0x35, 0),
        Key::RightMeta => (0x36, 0),
        Key::LeftMeta => (0x37, 0),
        Key::LeftShift => (0x38, 0),
        Key::CapsLock => (0x39, 0),
        Key::LeftAlt => (0x3A, 0),
        Key::LeftCtrl => (0x3B, 0),
        Key::RightShift => (0x3C, 0),
        Key::RightAlt => (0x3D, 0),
        Key::RightCtrl => (0x3E, 0),
        // A Mac keyboard's Clear, where a PC keyboard has Num Lock (Apple's HID mapping).
        Key::NumLock => (0x47, kCGEventFlagMaskNumericPad),
        Key::F5 => (0x60, fnk),
        Key::F6 => (0x61, fnk),
        Key::F7 => (0x62, fnk),
        Key::F3 => (0x63, fnk),
        Key::F8 => (0x64, fnk),
        Key::F9 => (0x65, fnk),
        Key::F11 => (0x67, fnk),
        // Print Screen, Scroll Lock and Pause are F13, F14 and F15 on a Mac, as Apple's
        // extended keyboard labels them.
        Key::PrintScreen => (0x69, fnk),
        Key::ScrollLock => (0x6B, fnk),
        Key::F10 => (0x6D, fnk),
        Key::Menu => (0x6E, 0),
        Key::F12 => (0x6F, fnk),
        Key::Pause => (0x71, fnk),
        // Insert is Help on a Mac keyboard.
        Key::Insert => (0x72, fnk),
        Key::Home => (0x73, fnk),
        Key::PageUp => (0x74, fnk),
        Key::Delete => (0x75, fnk),
        Key::F4 => (0x76, fnk),
        Key::End => (0x77, fnk),
        Key::F2 => (0x78, fnk),
        Key::PageDown => (0x79, fnk),
        Key::F1 => (0x7A, fnk),
        Key::Left => (0x7B, arrow),
        Key::Right => (0x7C, arrow),
        Key::Down => (0x7D, arrow),
        Key::Up => (0x7E, arrow),
        // F13 to F15 are the keys Print Screen, Scroll Lock and Pause already send.
        Key::F13 => (0x69, fnk),
        Key::F14 => (0x6B, fnk),
        Key::F15 => (0x71, fnk),
        Key::F16 => (0x6A, fnk),
        Key::F17 => (0x40, fnk),
        Key::F18 => (0x4F, fnk),
        Key::F19 => (0x50, fnk),
        Key::F20 => (0x5A, fnk),
        Key::F21 | Key::F22 | Key::F23 | Key::F24 => return None,
    })
}

/// The flags a held modifier sets, generic and side-specific; 0 for other keys.
fn modifier_flags(key: Key) -> u64 {
    match key {
        Key::LeftShift => kCGEventFlagMaskShift | NX_DEVICELSHIFTKEYMASK,
        Key::RightShift => kCGEventFlagMaskShift | NX_DEVICERSHIFTKEYMASK,
        Key::LeftCtrl => kCGEventFlagMaskControl | NX_DEVICELCTLKEYMASK,
        Key::RightCtrl => kCGEventFlagMaskControl | NX_DEVICERCTLKEYMASK,
        Key::LeftAlt => kCGEventFlagMaskAlternate | NX_DEVICELALTKEYMASK,
        Key::RightAlt => kCGEventFlagMaskAlternate | NX_DEVICERALTKEYMASK,
        Key::LeftMeta => kCGEventFlagMaskCommand | NX_DEVICELCMDKEYMASK,
        Key::RightMeta => kCGEventFlagMaskCommand | NX_DEVICERCMDKEYMASK,
        _ => 0,
    }
}

/// CoreGraphics' button number for a mouse button.
fn button_number(button: MouseButton) -> u32 {
    match button {
        MouseButton::Left => 0,
        MouseButton::Right => 1,
        MouseButton::Middle => 2,
        MouseButton::Back => 3,
        MouseButton::Forward => 4,
    }
}

impl CgEventDevice {
    fn post(&self, event: CGEventRef, inner: &mut Inner) -> Result<()> {
        if event.is_null() {
            return Err(Error::internal("CoreGraphics could not make the event"));
        }
        // SAFETY: a +1 event, posted then released.
        unsafe {
            CGEventPost(kCGHIDEventTap, event);
            CFRelease(event);
        }
        inner.posted += 1;
        Ok(())
    }

    fn cursor(&self) -> CGPoint {
        // SAFETY: an empty event carries the cursor's location; released after reading it.
        unsafe {
            let e = CGEventCreate(self.source.0);
            if e.is_null() {
                return CGPoint { x: 0.0, y: 0.0 };
            }
            let at = CGEventGetLocation(e);
            CFRelease(e);
            at
        }
    }

    fn key(&self, key: Key, down: bool, held: &BTreeSet<Key>, inner: &mut Inner) -> Result<()> {
        let (code, extra) = key_code(key)
            .ok_or_else(|| Error::new(ErrorCode::Unsupported, format!("macOS has no {key} key")))?;
        let mut flags = held
            .iter()
            .map(|k| modifier_flags(*k))
            .fold(0, |a, b| a | b);
        // Caps Lock is a toggle the system keeps; carry its current state.
        // SAFETY: no preconditions.
        flags |= unsafe { CGEventSourceFlagsState(kCGEventSourceStateHIDSystemState) }
            & kCGEventFlagMaskAlphaShift;
        // SAFETY: a live source; the event is posted by `post`.
        let event = unsafe { CGEventCreateKeyboardEvent(self.source.0, code, down) };
        if !event.is_null() {
            // SAFETY: a live event.
            unsafe {
                if key.is_modifier() || key == Key::CapsLock {
                    // A modifier changes flags; a real keyboard's comes as FlagsChanged, which is
                    // what apps watching modifiers (and the system's shortcuts) read.
                    CGEventSetType(event, kCGEventFlagsChanged);
                }
                CGEventSetFlags(event, flags | extra);
            }
        }
        self.post(event, inner)
    }

    fn button(&self, button: MouseButton, down: bool, inner: &mut Inner) -> Result<()> {
        let at = self.cursor();
        let kind = match (button, down) {
            (MouseButton::Left, true) => kCGEventLeftMouseDown,
            (MouseButton::Left, false) => kCGEventLeftMouseUp,
            (MouseButton::Right, true) => kCGEventRightMouseDown,
            (MouseButton::Right, false) => kCGEventRightMouseUp,
            (MouseButton::Middle | MouseButton::Back | MouseButton::Forward, true) => {
                kCGEventOtherMouseDown
            }
            (MouseButton::Middle | MouseButton::Back | MouseButton::Forward, false) => {
                kCGEventOtherMouseUp
            }
        };
        // Click counts are the poster's to set: the WindowServer takes them as given.
        let count = if down {
            let now = Instant::now();
            let count = match inner.last_press {
                Some((b, when, p, n))
                    if b == button
                        && now - when < MULTI_CLICK
                        && (p.x - at.x).abs() <= MULTI_CLICK_DISTANCE
                        && (p.y - at.y).abs() <= MULTI_CLICK_DISTANCE =>
                {
                    n + 1
                }
                _ => 1,
            };
            inner.last_press = Some((button, now, at, count));
            count
        } else {
            inner
                .last_press
                .filter(|(b, ..)| *b == button)
                .map_or(1, |(.., n)| n)
        };
        // SAFETY: a live source; the event is posted by `post`.
        let event =
            unsafe { CGEventCreateMouseEvent(self.source.0, kind, at, button_number(button)) };
        if !event.is_null() {
            // SAFETY: a live event.
            unsafe {
                CGEventSetIntegerValueField(event, kCGMouseEventClickState, count);
                CGEventSetIntegerValueField(
                    event,
                    kCGMouseEventButtonNumber,
                    button_number(button) as i64,
                );
            }
        }
        self.post(event, inner)
    }

    fn motion(&self, dx: i32, dy: i32, inner: &mut Inner) -> Result<()> {
        let from = self.cursor();
        // Kept on the desktop: the union of the displays' bounds.
        let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for id in cg::online() {
            let [x, y, w, h] = cg::bounds(id);
            (x0, y0, x1, y1) = (
                x0.min(x),
                y0.min(y),
                x1.max(x + w - 1.0),
                y1.max(y + h - 1.0),
            );
        }
        let to = if x0 <= x1 {
            CGPoint {
                x: (from.x + dx as f64).clamp(x0, x1),
                y: (from.y + dy as f64).clamp(y0, y1),
            }
        } else {
            CGPoint {
                x: from.x + dx as f64,
                y: from.y + dy as f64,
            }
        };
        self.post_motion(to, dx as i64, dy as i64, inner)
    }

    /// An absolute mouse's move: to the point of the main display (the one with the menu
    /// bar), where macOS maps a USB absolute mouse too.
    fn motion_to(&self, at: [f32; 2], inner: &mut Inner) -> Result<()> {
        let main = cg::online().into_iter().find(|id| cg::is_main(*id));
        let [x, y, w, h] = main.map_or([0.0, 0.0, 1.0, 1.0], cg::bounds);
        let to = CGPoint {
            x: x + at[0] as f64 * (w - 1.0).max(0.0),
            y: y + at[1] as f64 * (h - 1.0).max(0.0),
        };
        let from = self.cursor();
        self.post_motion(
            to,
            (to.x - from.x).round() as i64,
            (to.y - from.y).round() as i64,
            inner,
        )
    }

    fn post_motion(&self, to: CGPoint, dx: i64, dy: i64, inner: &mut Inner) -> Result<()> {
        // With a button held, motion is a drag, as the system reports a real mouse's.
        let (kind, button) = if inner.buttons.contains(&MouseButton::Left) {
            (kCGEventLeftMouseDragged, MouseButton::Left)
        } else if inner.buttons.contains(&MouseButton::Right) {
            (kCGEventRightMouseDragged, MouseButton::Right)
        } else if let Some(b) = inner.buttons.iter().next() {
            (kCGEventOtherMouseDragged, *b)
        } else {
            (kCGEventMouseMoved, MouseButton::Left)
        };
        // SAFETY: a live source; the event is posted by `post`.
        let event =
            unsafe { CGEventCreateMouseEvent(self.source.0, kind, to, button_number(button)) };
        if !event.is_null() {
            // The device's own counts: what an app that hid and locked the pointer (a game, a
            // browser's pointer lock) reads, whatever the clamp did to the location.
            // SAFETY: a live event.
            unsafe {
                CGEventSetIntegerValueField(event, kCGMouseEventDeltaX, dx);
                CGEventSetIntegerValueField(event, kCGMouseEventDeltaY, dy);
            }
        }
        self.post(event, inner)
    }

    fn wheel(&self, dx: i32, dy: i32, inner: &mut Inner) -> Result<()> {
        // Wheel 1 is vertical and wheel 2 horizontal; positive scrolls up and left (content
        // moves down and right), where agents' +dy is down and +dx right.
        // SAFETY: a live source; the event is posted by `post`.
        let event = unsafe {
            CGEventCreateScrollWheelEvent2(self.source.0, kCGScrollEventUnitLine, 2, -dy, -dx, 0)
        };
        self.post(event, inner)
    }
}

impl Device for CgEventDevice {
    fn send(&self, event: &InputEvent, state: &State) -> Result<()> {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        match (event, state) {
            (InputEvent::Key { key, down }, State::Keyboard { held }) => {
                self.key(*key, *down, held, &mut inner)?;
                inner.keys = held.clone();
                Ok(())
            }
            (InputEvent::MouseButton { button, down }, State::Mouse { held, .. }) => {
                inner.buttons = held.clone();
                self.button(*button, *down, &mut inner)
            }
            (InputEvent::MouseMove { dx, dy }, State::Mouse { .. }) => {
                self.motion(*dx, *dy, &mut inner)
            }
            (InputEvent::MouseMoveTo { at }, State::Mouse { .. }) => {
                self.motion_to(*at, &mut inner)
            }
            (InputEvent::MouseWheel { dx, dy }, State::Mouse { .. }) => {
                self.wheel(*dx, *dy, &mut inner)
            }
            _ => Err(Error::new(
                ErrorCode::WrongKind,
                format!("a {} cannot send that", self.kind.name()),
            )),
        }
    }

    fn details(&self) -> Value {
        json!({ "tap": "hid", "accessibility": trusted() })
    }

    fn observed(&self) -> Value {
        let inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        match self.kind {
            DeviceKind::Mouse => {
                let at = self.cursor();
                json!({ "posted": inner.posted, "cursor": [at.x, at.y] })
            }
            _ => {
                // SAFETY: no preconditions.
                let flags = unsafe { CGEventSourceFlagsState(kCGEventSourceStateHIDSystemState) };
                json!({ "posted": inner.posted, "caps_lock": flags & kCGEventFlagMaskAlphaShift != 0 })
            }
        }
    }

    fn unplug(&self) -> Result<()> {
        // A real device that goes away releases what it held; posted input has no such end,
        // so let go of it here, or the system would think a key or button stays down.
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let keys: Vec<Key> = inner.keys.iter().rev().copied().collect();
        for key in keys {
            inner.keys.remove(&key);
            let held = inner.keys.clone();
            let _ = self.key(key, false, &held, &mut inner);
        }
        let buttons: Vec<MouseButton> = std::mem::take(&mut inner.buttons).into_iter().collect();
        for b in buttons {
            let _ = self.button(b, false, &mut inner);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_key_has_its_own_code() {
        let mut seen = std::collections::HashMap::new();
        // A Mac keyboard's F13 to F15 are what a PC keyboard calls these.
        let same = [
            (Key::F13, Key::PrintScreen),
            (Key::F14, Key::ScrollLock),
            (Key::F15, Key::Pause),
        ];
        for key in Key::ALL {
            let Some((code, _)) = key_code(*key) else {
                assert!(
                    matches!(key, Key::F21 | Key::F22 | Key::F23 | Key::F24),
                    "{key} has no virtual key code"
                );
                continue;
            };
            assert!(code <= 0x7F, "{key} has no virtual key code");
            if let Some(other) = seen.insert(code, *key) {
                assert!(
                    same.contains(&(*key, other)) || same.contains(&(other, *key)),
                    "{key} and {other} share key code {code:#x}"
                );
            }
        }
    }

    #[test]
    fn modifiers_set_their_side() {
        assert_eq!(
            modifier_flags(Key::LeftShift) & kCGEventFlagMaskShift,
            kCGEventFlagMaskShift
        );
        assert_ne!(
            modifier_flags(Key::LeftShift),
            modifier_flags(Key::RightShift)
        );
        assert_eq!(modifier_flags(Key::A), 0);
        for key in Key::ALL {
            assert_eq!(key.is_modifier(), modifier_flags(*key) != 0, "{key}");
        }
    }
}
