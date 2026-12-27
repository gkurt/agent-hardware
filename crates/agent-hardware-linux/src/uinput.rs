//! Input devices through `/dev/uinput`. They report `BUS_VIRTUAL`, so they are honest about
//! being virtual; use the `usb` backend when an application must not be able to tell.

use crate::sys::{self, FIX, UINPUT};
use agent_hardware_core::{
    Backend, BackendStatus, Device, DeviceKind, Error, ErrorCode, GamepadButton, InputEvent, Key,
    MouseButton, PenState, PlugSpec, Point, Result, State, Stick, Trigger, Via, MAX_TOUCHES,
};
use evdev::uinput::VirtualDevice;
use evdev::{
    AbsInfo, AbsoluteAxisCode, AttributeSet, BusType, EventType, InputEvent as EvEvent, InputId,
    KeyCode, PropType, RelativeAxisCode, UinputAbsSetup,
};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

const AXIS_MAX: i32 = 32767;
const TRIGGER_MAX: i32 = 1023;
/// Touch and pen coordinates, as the USB digitizers report them.
const COORD_MAX: i32 = 32767;
const PRESSURE_MAX: i32 = 4095;
/// Resolution in units per millimeter (Documentation/input/event-codes.rst), for the same
/// 344 x 194 mm surface the USB digitizers describe: libinput uses it for sizes and speeds.
const RES_X: i32 = COORD_MAX / 344;
const RES_Y: i32 = COORD_MAX / 194;
/// ABS_TILT_* resolution is in units per radian; ours are degrees.
const RES_TILT: i32 = 57;

pub struct UinputBackend;

impl Backend for UinputBackend {
    fn via(&self) -> Via {
        Via::Uinput
    }

    fn kinds(&self) -> &'static [DeviceKind] {
        DeviceKind::INPUT
    }

    fn status(&self) -> BackendStatus {
        let path = Path::new(UINPUT);
        let (reason, fix) = if !path.exists() {
            let (reason, fix) = sys::module_missing("uinput");
            (Some(reason), Some(fix))
        } else if !sys::writable(path) {
            (Some(format!("no permission to write {UINPUT}")), Some(FIX))
        } else {
            (None, None)
        };
        BackendStatus {
            via: Via::Uinput,
            available: reason.is_none(),
            kinds: self.kinds().to_vec(),
            fix: fix.map(str::to_string),
            reason,
        }
    }

    fn plug(&self, spec: &PlugSpec) -> Result<Box<dyn Device>> {
        let status = self.status();
        if !status.available {
            return Err(Error::new(
                ErrorCode::BackendUnavailable,
                status.reason.unwrap_or_default(),
            )
            .with_fix(status.fix.unwrap_or_default()));
        }
        if spec.model.usb_only() {
            // A controller's own protocol (XInput's, a DualSense's) is spoken over USB to its
            // driver; uinput makes evdev devices only.
            return Err(Error::new(
                ErrorCode::BackendUnavailable,
                format!("a {} gamepad is a USB device", spec.model.name()),
            )
            .with_fix("plug it --via usb"));
        }
        if spec.battery {
            // evdev has no battery events, and a uinput device no HID reports to carry
            // Battery Strength: the kernel would never register a power_supply for it.
            return Err(Error::new(
                ErrorCode::Unsupported,
                "a uinput device cannot carry a battery: evdev has no battery events",
            )
            .with_fix("plug it --via usb"));
        }
        let io = |e: std::io::Error| Error::from_io("creating uinput device", &e).with_fix(FIX);
        let id = InputId::new(BusType::BUS_VIRTUAL, spec.vendor_id, spec.product_id, 1);
        let builder = VirtualDevice::builder()
            .map_err(io)?
            .name(&spec.name)
            .input_id(id);
        let mut dev = match spec.kind {
            DeviceKind::Keyboard => {
                let keys: AttributeSet<KeyCode> = Key::ALL.iter().map(|&k| key_code(k)).collect();
                builder.with_keys(&keys).map_err(io)?.build().map_err(io)?
            }
            DeviceKind::Mouse => {
                let buttons: AttributeSet<KeyCode> =
                    MouseButton::ALL.iter().map(|&b| mouse_code(b)).collect();
                let motion = if spec.absolute {
                    vec![]
                } else {
                    vec![RelativeAxisCode::REL_X, RelativeAxisCode::REL_Y]
                };
                let axes: AttributeSet<RelativeAxisCode> = motion
                    .into_iter()
                    .chain([RelativeAxisCode::REL_WHEEL, RelativeAxisCode::REL_HWHEEL])
                    .collect();
                let mut b = builder
                    .with_keys(&buttons)
                    .map_err(io)?
                    .with_relative_axes(&axes)
                    .map_err(io)?;
                // An absolute mouse, as hid-input makes of a USB tablet: ABS_X/ABS_Y with mouse
                // buttons and no BTN_TOUCH, which udev and libinput take for a pointer that
                // maps onto the screen.
                if spec.absolute {
                    for (axis, info) in [
                        (
                            AbsoluteAxisCode::ABS_X,
                            AbsInfo::new(0, 0, COORD_MAX, 0, 0, 0),
                        ),
                        (
                            AbsoluteAxisCode::ABS_Y,
                            AbsInfo::new(0, 0, COORD_MAX, 0, 0, 0),
                        ),
                    ] {
                        b = b
                            .with_absolute_axis(&UinputAbsSetup::new(axis, info))
                            .map_err(io)?;
                    }
                }
                b.build().map_err(io)?
            }
            DeviceKind::Gamepad => {
                let buttons: AttributeSet<KeyCode> = GamepadButton::ALL
                    .iter()
                    .filter_map(|&b| pad_code(b))
                    .collect();
                let mut b = builder.with_keys(&buttons).map_err(io)?;
                let stick = AbsInfo::new(0, -AXIS_MAX, AXIS_MAX, 16, 128, 0);
                let trigger = AbsInfo::new(0, 0, TRIGGER_MAX, 0, 0, 0);
                let hat = AbsInfo::new(0, -1, 1, 0, 0, 0);
                for (axis, info) in [
                    (AbsoluteAxisCode::ABS_X, stick),
                    (AbsoluteAxisCode::ABS_Y, stick),
                    (AbsoluteAxisCode::ABS_RX, stick),
                    (AbsoluteAxisCode::ABS_RY, stick),
                    (AbsoluteAxisCode::ABS_Z, trigger),
                    (AbsoluteAxisCode::ABS_RZ, trigger),
                    (AbsoluteAxisCode::ABS_HAT0X, hat),
                    (AbsoluteAxisCode::ABS_HAT0Y, hat),
                ] {
                    b = b
                        .with_absolute_axis(&UinputAbsSetup::new(axis, info))
                        .map_err(io)?;
                }
                b.build().map_err(io)?
            }
            // A direct (on-screen) multi-touch device, protocol B (Documentation/input/
            // multi-touch-protocol.rst): ten slots, plus ABS_X/Y and BTN_TOUCH for the first
            // finger, as hid-multitouch makes for a touchscreen.
            DeviceKind::Touchscreen => {
                let keys: AttributeSet<KeyCode> = [KeyCode::BTN_TOUCH].into_iter().collect();
                let direct: AttributeSet<PropType> = [PropType::DIRECT].into_iter().collect();
                let mut b = builder
                    .with_keys(&keys)
                    .map_err(io)?
                    .with_properties(&direct)
                    .map_err(io)?;
                let x = AbsInfo::new(0, 0, COORD_MAX, 0, 0, RES_X);
                let y = AbsInfo::new(0, 0, COORD_MAX, 0, 0, RES_Y);
                for (axis, info) in [
                    (AbsoluteAxisCode::ABS_X, x),
                    (AbsoluteAxisCode::ABS_Y, y),
                    (
                        AbsoluteAxisCode::ABS_MT_SLOT,
                        AbsInfo::new(0, 0, MAX_TOUCHES as i32 - 1, 0, 0, 0),
                    ),
                    (
                        AbsoluteAxisCode::ABS_MT_TRACKING_ID,
                        AbsInfo::new(0, 0, 65535, 0, 0, 0),
                    ),
                    (AbsoluteAxisCode::ABS_MT_POSITION_X, x),
                    (AbsoluteAxisCode::ABS_MT_POSITION_Y, y),
                ] {
                    b = b
                        .with_absolute_axis(&UinputAbsSetup::new(axis, info))
                        .map_err(io)?;
                }
                b.build().map_err(io)?
            }
            // A direct pen, as hid-input makes for a HID Pen: pen and eraser tools, tip and
            // barrel, position, pressure and tilt.
            DeviceKind::Pen => {
                let keys: AttributeSet<KeyCode> = [
                    KeyCode::BTN_TOOL_PEN,
                    KeyCode::BTN_TOOL_RUBBER,
                    KeyCode::BTN_TOUCH,
                    KeyCode::BTN_STYLUS,
                ]
                .into_iter()
                .collect();
                let direct: AttributeSet<PropType> = [PropType::DIRECT].into_iter().collect();
                let mut b = builder
                    .with_keys(&keys)
                    .map_err(io)?
                    .with_properties(&direct)
                    .map_err(io)?;
                let tilt = AbsInfo::new(0, -90, 90, 0, 0, RES_TILT);
                for (axis, info) in [
                    (
                        AbsoluteAxisCode::ABS_X,
                        AbsInfo::new(0, 0, COORD_MAX, 0, 0, RES_X),
                    ),
                    (
                        AbsoluteAxisCode::ABS_Y,
                        AbsInfo::new(0, 0, COORD_MAX, 0, 0, RES_Y),
                    ),
                    (
                        AbsoluteAxisCode::ABS_PRESSURE,
                        AbsInfo::new(0, 0, PRESSURE_MAX, 0, 0, 0),
                    ),
                    (AbsoluteAxisCode::ABS_TILT_X, tilt),
                    (AbsoluteAxisCode::ABS_TILT_Y, tilt),
                ] {
                    b = b
                        .with_absolute_axis(&UinputAbsSetup::new(axis, info))
                        .map_err(io)?;
                }
                b.build().map_err(io)?
            }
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
            | DeviceKind::Midi
            | DeviceKind::Scanner
            | DeviceKind::Printer3d
            | DeviceKind::Network
            | DeviceKind::Bluetooth
            | DeviceKind::Ble => {
                return Err(Error::new(
                    ErrorCode::Unsupported,
                    format!(
                        "uinput creates input devices only; plug a {} --via usb",
                        spec.kind.name()
                    ),
                ));
            }
        };
        let events = sys::wait_for(Duration::from_secs(2), || {
            let nodes: Vec<PathBuf> = dev
                .enumerate_dev_nodes_blocking()
                .ok()?
                .filter_map(|p| p.ok())
                .collect();
            (!nodes.is_empty()).then_some(nodes)
        })
        .unwrap_or_default();
        let sysfs = dev.get_syspath().ok();
        Ok(Box::new(UinputDevice {
            dev: Mutex::new(Some(dev)),
            events,
            sysfs,
            slots: Mutex::new(Slots::default()),
        }))
    }
}

struct UinputDevice {
    dev: Mutex<Option<VirtualDevice>>,
    events: Vec<PathBuf>,
    sysfs: Option<PathBuf>,
    slots: Mutex<Slots>,
}

/// A touchscreen's multi-touch slots: the tracking ID of the contact in each, and the next ID.
/// Each new touch gets a new ID, which is how a reader tells a new contact from a moved one.
#[derive(Default)]
struct Slots {
    ids: [Option<i32>; MAX_TOUCHES],
    next: i32,
}

fn coord(v: f32) -> i32 {
    (v * COORD_MAX as f32).round() as i32
}

/// One frame of protocol B for the fingers now down.
fn touch_frame(slots: &mut Slots, points: &[Option<Point>; MAX_TOUCHES]) -> Vec<EvEvent> {
    let abs = |code: AbsoluteAxisCode, v: i32| ev(EventType::ABSOLUTE, code.0, v);
    let mut out = Vec::new();
    for (slot, at) in points.iter().enumerate() {
        match (at, slots.ids[slot]) {
            (Some(at), id) => {
                out.push(abs(AbsoluteAxisCode::ABS_MT_SLOT, slot as i32));
                if id.is_none() {
                    let id = slots.next;
                    slots.next = (slots.next + 1) % 65536;
                    slots.ids[slot] = Some(id);
                    out.push(abs(AbsoluteAxisCode::ABS_MT_TRACKING_ID, id));
                }
                out.push(abs(AbsoluteAxisCode::ABS_MT_POSITION_X, coord(at[0])));
                out.push(abs(AbsoluteAxisCode::ABS_MT_POSITION_Y, coord(at[1])));
            }
            (None, Some(_)) => {
                slots.ids[slot] = None;
                out.push(abs(AbsoluteAxisCode::ABS_MT_SLOT, slot as i32));
                out.push(abs(AbsoluteAxisCode::ABS_MT_TRACKING_ID, -1));
            }
            (None, None) => {}
        }
    }
    // Single-touch emulation follows the first finger down, as input_mt_report_pointer_emulation does.
    let first = points.iter().flatten().next();
    out.push(ev(
        EventType::KEY,
        KeyCode::BTN_TOUCH.0,
        first.is_some() as i32,
    ));
    if let Some(at) = first {
        out.push(abs(AbsoluteAxisCode::ABS_X, coord(at[0])));
        out.push(abs(AbsoluteAxisCode::ABS_Y, coord(at[1])));
    }
    out
}

/// A pen's whole state as one frame; the kernel passes on only what changed.
fn pen_frame(pen: &PenState) -> Vec<EvEvent> {
    let key = |code: KeyCode, on: bool| ev(EventType::KEY, code.0, on as i32);
    let abs = |code: AbsoluteAxisCode, v: i32| ev(EventType::ABSOLUTE, code.0, v);
    let near = pen.at.is_some();
    let mut out = Vec::new();
    if let Some(at) = pen.at {
        out.push(abs(AbsoluteAxisCode::ABS_X, coord(at[0])));
        out.push(abs(AbsoluteAxisCode::ABS_Y, coord(at[1])));
    }
    out.extend([
        abs(
            AbsoluteAxisCode::ABS_PRESSURE,
            (pen.pressure * PRESSURE_MAX as f32).round() as i32,
        ),
        abs(AbsoluteAxisCode::ABS_TILT_X, pen.tilt[0].round() as i32),
        abs(AbsoluteAxisCode::ABS_TILT_Y, pen.tilt[1].round() as i32),
        // Leaving one tool before entering the other, so a reader never sees both.
        key(
            if pen.eraser {
                KeyCode::BTN_TOOL_PEN
            } else {
                KeyCode::BTN_TOOL_RUBBER
            },
            false,
        ),
        key(
            if pen.eraser {
                KeyCode::BTN_TOOL_RUBBER
            } else {
                KeyCode::BTN_TOOL_PEN
            },
            near,
        ),
        key(KeyCode::BTN_TOUCH, pen.touching),
        key(KeyCode::BTN_STYLUS, near && pen.barrel),
    ]);
    out
}

fn ev(kind: EventType, code: u16, value: i32) -> EvEvent {
    EvEvent::new(kind.0, code, value)
}

fn axis(value: f32, max: i32) -> i32 {
    (value * max as f32).round() as i32
}

impl Device for UinputDevice {
    fn send(&self, event: &InputEvent, state: &State) -> Result<()> {
        let batch: Vec<EvEvent> = match *event {
            InputEvent::Key { key, down } => vec![ev(EventType::KEY, key_code(key).0, down as i32)],
            InputEvent::MouseButton { button, down } => {
                vec![ev(EventType::KEY, mouse_code(button).0, down as i32)]
            }
            InputEvent::MouseMoveTo { at } => vec![
                ev(EventType::ABSOLUTE, AbsoluteAxisCode::ABS_X.0, coord(at[0])),
                ev(EventType::ABSOLUTE, AbsoluteAxisCode::ABS_Y.0, coord(at[1])),
            ],
            InputEvent::MouseMove { dx, dy } => vec![
                ev(EventType::RELATIVE, RelativeAxisCode::REL_X.0, dx),
                ev(EventType::RELATIVE, RelativeAxisCode::REL_Y.0, dy),
            ],
            // REL_WHEEL +1 scrolls up; agents say +dy = down.
            InputEvent::MouseWheel { dx, dy } => vec![
                ev(EventType::RELATIVE, RelativeAxisCode::REL_WHEEL.0, -dy),
                ev(EventType::RELATIVE, RelativeAxisCode::REL_HWHEEL.0, dx),
            ],
            InputEvent::PadButton { button, down } => match pad_code(button) {
                Some(code) => vec![ev(EventType::KEY, code.0, down as i32)],
                None => {
                    let State::Gamepad { held, .. } = state else {
                        unreachable!("state matches the event")
                    };
                    let x = held.contains(&GamepadButton::DpadRight) as i32
                        - held.contains(&GamepadButton::DpadLeft) as i32;
                    let y = held.contains(&GamepadButton::DpadDown) as i32
                        - held.contains(&GamepadButton::DpadUp) as i32;
                    vec![
                        ev(EventType::ABSOLUTE, AbsoluteAxisCode::ABS_HAT0X.0, x),
                        ev(EventType::ABSOLUTE, AbsoluteAxisCode::ABS_HAT0Y.0, y),
                    ]
                }
            },
            InputEvent::Stick { stick, x, y } => {
                let (ax, ay) = match stick {
                    Stick::Left => (AbsoluteAxisCode::ABS_X, AbsoluteAxisCode::ABS_Y),
                    Stick::Right => (AbsoluteAxisCode::ABS_RX, AbsoluteAxisCode::ABS_RY),
                };
                // evdev's Y grows downward; ours grows upward.
                vec![
                    ev(EventType::ABSOLUTE, ax.0, axis(x, AXIS_MAX)),
                    ev(EventType::ABSOLUTE, ay.0, axis(-y, AXIS_MAX)),
                ]
            }
            InputEvent::Trigger { trigger, value } => {
                let code = match trigger {
                    Trigger::Left => AbsoluteAxisCode::ABS_Z,
                    Trigger::Right => AbsoluteAxisCode::ABS_RZ,
                };
                vec![ev(EventType::ABSOLUTE, code.0, axis(value, TRIGGER_MAX))]
            }
            InputEvent::Touch { points } => touch_frame(
                &mut self.slots.lock().unwrap_or_else(|e| e.into_inner()),
                &points,
            ),
            InputEvent::Pen(pen) => pen_frame(&pen),
            // plug refuses a headset: it is a USB audio device.
            InputEvent::HeadsetButton { .. } => {
                return Err(Error::new(
                    ErrorCode::WrongKind,
                    "a uinput device is not a headset",
                ))
            }
            // Only a controller model has motion sensors, and those are USB devices.
            InputEvent::Motion(_) => {
                return Err(Error::new(
                    ErrorCode::WrongKind,
                    "a uinput gamepad has no motion sensors",
                ))
            }
        };
        let mut guard = self.dev.lock().unwrap_or_else(|e| e.into_inner());
        let dev = guard
            .as_mut()
            .ok_or_else(|| Error::new(ErrorCode::DeviceGone, "device was unplugged"))?;
        dev.emit(&batch)
            .map_err(|e| Error::from_io("writing to uinput", &e))
    }

    fn details(&self) -> Value {
        json!({ "event_nodes": self.events, "sysfs": self.sysfs })
    }

    fn unplug(&self) -> Result<()> {
        // Closing the uinput file descriptor destroys the device.
        self.dev.lock().unwrap_or_else(|e| e.into_inner()).take();
        Ok(())
    }
}

fn key_code(key: Key) -> KeyCode {
    use Key::*;
    match key {
        A => KeyCode::KEY_A,
        B => KeyCode::KEY_B,
        C => KeyCode::KEY_C,
        D => KeyCode::KEY_D,
        E => KeyCode::KEY_E,
        F => KeyCode::KEY_F,
        G => KeyCode::KEY_G,
        H => KeyCode::KEY_H,
        I => KeyCode::KEY_I,
        J => KeyCode::KEY_J,
        K => KeyCode::KEY_K,
        L => KeyCode::KEY_L,
        M => KeyCode::KEY_M,
        N => KeyCode::KEY_N,
        O => KeyCode::KEY_O,
        P => KeyCode::KEY_P,
        Q => KeyCode::KEY_Q,
        R => KeyCode::KEY_R,
        S => KeyCode::KEY_S,
        T => KeyCode::KEY_T,
        U => KeyCode::KEY_U,
        V => KeyCode::KEY_V,
        W => KeyCode::KEY_W,
        X => KeyCode::KEY_X,
        Y => KeyCode::KEY_Y,
        Z => KeyCode::KEY_Z,
        D1 => KeyCode::KEY_1,
        D2 => KeyCode::KEY_2,
        D3 => KeyCode::KEY_3,
        D4 => KeyCode::KEY_4,
        D5 => KeyCode::KEY_5,
        D6 => KeyCode::KEY_6,
        D7 => KeyCode::KEY_7,
        D8 => KeyCode::KEY_8,
        D9 => KeyCode::KEY_9,
        D0 => KeyCode::KEY_0,
        Enter => KeyCode::KEY_ENTER,
        Escape => KeyCode::KEY_ESC,
        Backspace => KeyCode::KEY_BACKSPACE,
        Tab => KeyCode::KEY_TAB,
        Space => KeyCode::KEY_SPACE,
        Minus => KeyCode::KEY_MINUS,
        Equal => KeyCode::KEY_EQUAL,
        LeftBracket => KeyCode::KEY_LEFTBRACE,
        RightBracket => KeyCode::KEY_RIGHTBRACE,
        Backslash => KeyCode::KEY_BACKSLASH,
        Semicolon => KeyCode::KEY_SEMICOLON,
        Apostrophe => KeyCode::KEY_APOSTROPHE,
        Grave => KeyCode::KEY_GRAVE,
        Comma => KeyCode::KEY_COMMA,
        Period => KeyCode::KEY_DOT,
        Slash => KeyCode::KEY_SLASH,
        CapsLock => KeyCode::KEY_CAPSLOCK,
        F1 => KeyCode::KEY_F1,
        F2 => KeyCode::KEY_F2,
        F3 => KeyCode::KEY_F3,
        F4 => KeyCode::KEY_F4,
        F5 => KeyCode::KEY_F5,
        F6 => KeyCode::KEY_F6,
        F7 => KeyCode::KEY_F7,
        F8 => KeyCode::KEY_F8,
        F9 => KeyCode::KEY_F9,
        F10 => KeyCode::KEY_F10,
        F11 => KeyCode::KEY_F11,
        F12 => KeyCode::KEY_F12,
        F13 => KeyCode::KEY_F13,
        F14 => KeyCode::KEY_F14,
        F15 => KeyCode::KEY_F15,
        F16 => KeyCode::KEY_F16,
        F17 => KeyCode::KEY_F17,
        F18 => KeyCode::KEY_F18,
        F19 => KeyCode::KEY_F19,
        F20 => KeyCode::KEY_F20,
        F21 => KeyCode::KEY_F21,
        F22 => KeyCode::KEY_F22,
        F23 => KeyCode::KEY_F23,
        F24 => KeyCode::KEY_F24,
        PrintScreen => KeyCode::KEY_SYSRQ,
        ScrollLock => KeyCode::KEY_SCROLLLOCK,
        Pause => KeyCode::KEY_PAUSE,
        Insert => KeyCode::KEY_INSERT,
        Home => KeyCode::KEY_HOME,
        PageUp => KeyCode::KEY_PAGEUP,
        Delete => KeyCode::KEY_DELETE,
        End => KeyCode::KEY_END,
        PageDown => KeyCode::KEY_PAGEDOWN,
        Right => KeyCode::KEY_RIGHT,
        Left => KeyCode::KEY_LEFT,
        Down => KeyCode::KEY_DOWN,
        Up => KeyCode::KEY_UP,
        NumLock => KeyCode::KEY_NUMLOCK,
        Menu => KeyCode::KEY_COMPOSE,
        LeftCtrl => KeyCode::KEY_LEFTCTRL,
        LeftShift => KeyCode::KEY_LEFTSHIFT,
        LeftAlt => KeyCode::KEY_LEFTALT,
        LeftMeta => KeyCode::KEY_LEFTMETA,
        RightCtrl => KeyCode::KEY_RIGHTCTRL,
        RightShift => KeyCode::KEY_RIGHTSHIFT,
        RightAlt => KeyCode::KEY_RIGHTALT,
        RightMeta => KeyCode::KEY_RIGHTMETA,
        Iso102 => KeyCode::KEY_102ND,
    }
}

fn mouse_code(b: MouseButton) -> KeyCode {
    match b {
        MouseButton::Left => KeyCode::BTN_LEFT,
        MouseButton::Right => KeyCode::BTN_RIGHT,
        MouseButton::Middle => KeyCode::BTN_MIDDLE,
        MouseButton::Back => KeyCode::BTN_SIDE,
        MouseButton::Forward => KeyCode::BTN_EXTRA,
    }
}

/// The d-pad has no button code: it travels on the hat axes, as on xpad and hid-generic.
fn pad_code(b: GamepadButton) -> Option<KeyCode> {
    use GamepadButton::*;
    Some(match b {
        A => KeyCode::BTN_SOUTH,
        B => KeyCode::BTN_EAST,
        // Positional, per Documentation/input/gamepad.rst: Xbox X is the west button, Y the north.
        X => KeyCode::BTN_WEST,
        Y => KeyCode::BTN_NORTH,
        LeftBumper => KeyCode::BTN_TL,
        RightBumper => KeyCode::BTN_TR,
        Back => KeyCode::BTN_SELECT,
        Start => KeyCode::BTN_START,
        Guide => KeyCode::BTN_MODE,
        LeftStick => KeyCode::BTN_THUMBL,
        RightStick => KeyCode::BTN_THUMBR,
        // As the USB HID gamepad's buttons 17 on map (hid.rs, `gamepad_button_number`).
        Share => KeyCode::BTN_TRIGGER_HAPPY1,
        MicMute => KeyCode::BTN_TRIGGER_HAPPY2,
        Touchpad => KeyCode::BTN_TRIGGER_HAPPY3,
        // P1 to P4 as xpad reports an Elite pad's paddles (`xpad_btn_paddles`).
        Paddle1 => KeyCode::BTN_TRIGGER_HAPPY5,
        Paddle2 => KeyCode::BTN_TRIGGER_HAPPY6,
        Paddle3 => KeyCode::BTN_TRIGGER_HAPPY7,
        Paddle4 => KeyCode::BTN_TRIGGER_HAPPY8,
        DpadUp | DpadDown | DpadLeft | DpadRight => return None,
        // Not on the generic gamepad, the only one uinput makes.
        Fn1 | Fn2 | C | QuickAccess | LeftPad | RightPad => return None,
    })
}
