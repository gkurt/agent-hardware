//! The input vocabulary: names agents type on the command line, parsed into enums each backend
//! maps exhaustively to its own codes (HID usages, evdev codes, ...).

use crate::{Error, Result};
use serde::{Deserialize, Serialize};

pub(crate) fn normalize(name: &str) -> String {
    name.trim()
        .chars()
        .filter(|c| *c != '-' && *c != '_')
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// Declares a name-addressable enum: canonical name first, then accepted aliases.
macro_rules! named_enum {
    ($(#[$meta:meta])* $ty:ident, $what:literal { $($variant:ident => $name:literal $(| $alias:literal)*),* $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum $ty { $($variant),* }

        impl $ty {
            pub const ALL: &'static [$ty] = &[$($ty::$variant),*];

            pub fn name(self) -> &'static str {
                match self { $($ty::$variant => $name),* }
            }

            /// Case-insensitive, ignoring `-` and `_` (`page_up`, `PageUp`, `dpad-up`, `dpadup`).
            pub fn from_name(input: &str) -> Option<Self> {
                const NAMES: &[(&str, $ty)] = &[$(($name, $ty::$variant), $(($alias, $ty::$variant),)*)*];
                let wanted = $crate::input::normalize(input);
                NAMES.iter().find(|(name, _)| $crate::input::normalize(name) == wanted).map(|&(_, v)| v)
            }

            pub fn parse(input: &str) -> $crate::Result<Self> {
                Self::from_name(input).ok_or_else(|| {
                    $crate::Error::invalid(format!("unknown {} '{}'", $what, input)).with_details(serde_json::json!({
                        "valid": Self::ALL.iter().map(|v| v.name()).collect::<Vec<_>>()
                    }))
                })
            }
        }

        impl std::fmt::Display for $ty {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(self.name()) }
        }

        impl ::serde::Serialize for $ty {
            fn serialize<S: ::serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
                s.serialize_str(self.name())
            }
        }

        impl<'de> ::serde::Deserialize<'de> for $ty {
            fn deserialize<D: ::serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
                let s = <String as ::serde::Deserialize>::deserialize(d)?;
                $ty::from_name(&s).ok_or_else(|| ::serde::de::Error::custom(format!("unknown {} '{}'", $what, s)))
            }
        }
    };
}

named_enum!(
    /// A key, named for what it types on a US-layout keyboard.
    Key, "key" {
    A => "a", B => "b", C => "c", D => "d", E => "e", F => "f", G => "g", H => "h", I => "i",
    J => "j", K => "k", L => "l", M => "m", N => "n", O => "o", P => "p", Q => "q", R => "r",
    S => "s", T => "t", U => "u", V => "v", W => "w", X => "x", Y => "y", Z => "z",
    D1 => "1", D2 => "2", D3 => "3", D4 => "4", D5 => "5", D6 => "6", D7 => "7", D8 => "8",
    D9 => "9", D0 => "0",
    Enter => "enter" | "return",
    Escape => "escape" | "esc",
    Backspace => "backspace",
    Tab => "tab",
    Space => "space",
    Minus => "minus",
    Equal => "equal",
    LeftBracket => "leftbracket",
    RightBracket => "rightbracket",
    Backslash => "backslash",
    Semicolon => "semicolon",
    Apostrophe => "apostrophe" | "quote",
    Grave => "grave" | "backtick",
    Comma => "comma",
    Period => "period" | "dot",
    Slash => "slash",
    // The key beside the left Shift on ISO keyboards (`<>` on most European ones; HID 0x64).
    Iso102 => "iso102" | "102nd" | "intlbackslash" | "lessgreater",
    CapsLock => "capslock",
    F1 => "f1", F2 => "f2", F3 => "f3", F4 => "f4", F5 => "f5", F6 => "f6",
    F7 => "f7", F8 => "f8", F9 => "f9", F10 => "f10", F11 => "f11", F12 => "f12",
    // On no ordinary keyboard, so pressing one disturbs nothing: test keys, and what macro
    // pads and global shortcuts bind.
    F13 => "f13", F14 => "f14", F15 => "f15", F16 => "f16", F17 => "f17", F18 => "f18",
    F19 => "f19", F20 => "f20", F21 => "f21", F22 => "f22", F23 => "f23", F24 => "f24",
    PrintScreen => "printscreen",
    ScrollLock => "scrolllock",
    Pause => "pause",
    Insert => "insert",
    Home => "home",
    PageUp => "pageup",
    Delete => "delete" | "del",
    End => "end",
    PageDown => "pagedown",
    Right => "right",
    Left => "left",
    Down => "down",
    Up => "up",
    NumLock => "numlock",
    Menu => "menu",
    LeftCtrl => "ctrl" | "control" | "lctrl",
    LeftShift => "shift" | "lshift",
    LeftAlt => "alt" | "lalt" | "option",
    LeftMeta => "meta" | "super" | "win" | "cmd" | "lmeta",
    RightCtrl => "rctrl",
    RightShift => "rshift",
    RightAlt => "ralt" | "altgr",
    RightMeta => "rmeta",
});

impl Key {
    pub fn is_modifier(self) -> bool {
        matches!(
            self,
            Key::LeftCtrl
                | Key::LeftShift
                | Key::LeftAlt
                | Key::LeftMeta
                | Key::RightCtrl
                | Key::RightShift
                | Key::RightAlt
                | Key::RightMeta
        )
    }
}

/// Parse `ctrl+shift+t` into its keys, in order. Modifiers are held while the last key is tapped.
pub fn parse_combo(input: &str) -> Result<Vec<Key>> {
    if input.trim().is_empty() {
        return Err(Error::invalid("empty key combination"));
    }
    input.split('+').map(Key::parse).collect()
}

named_enum!(MouseButton, "mouse button" {
    Left => "left",
    Right => "right",
    Middle => "middle",
    Back => "back" | "side",
    Forward => "forward" | "extra",
});

named_enum!(
    /// Gamepad buttons, named by position on an Xbox-style layout (A = bottom face button),
    /// whatever the pad prints on them: on a PlayStation pad A is Cross and Back is
    /// Create/Share; on a Switch Pro Controller A is the bottom button (labelled B), as
    /// hid-nintendo maps it. Which buttons a pad has depends on its [`GamepadModel`].
    GamepadButton, "gamepad button" {
    A => "a" | "south" | "cross",
    B => "b" | "east" | "circle",
    X => "x" | "west" | "square",
    Y => "y" | "north" | "triangle",
    LeftBumper => "lb" | "l1" | "l",
    RightBumper => "rb" | "r1" | "r",
    Back => "back" | "select" | "view" | "create" | "minus",
    Start => "start" | "menu" | "options" | "plus",
    Guide => "guide" | "home" | "mode" | "ps",
    LeftStick => "ls" | "l3",
    RightStick => "rs" | "r3",
    DpadUp => "up" | "dpad-up",
    DpadDown => "down" | "dpad-down",
    DpadLeft => "left" | "dpad-left",
    DpadRight => "right" | "dpad-right",
    // The Xbox Series share button, the Switch's capture button.
    Share => "share" | "capture" | "record",
    // The DualSense's microphone button.
    MicMute => "mic" | "mute" | "mic-mute",
    // A PlayStation pad's touchpad, pressed down.
    Touchpad => "touchpad" | "touchpad-click" | "pad-click",
    // The buttons at the back, as Microsoft numbers the Xbox Elite's paddles: P1 upper right,
    // P2 lower right, P3 upper left, P4 lower left. A pad with one on each side (DualSense
    // Edge, Switch 2 Pro) has P1 and P3. The aliases are what the other pads print on them.
    Paddle1 => "p1" | "paddle1" | "gr" | "r4",
    Paddle2 => "p2" | "paddle2" | "r5",
    Paddle3 => "p3" | "paddle3" | "gl" | "l4",
    Paddle4 => "p4" | "paddle4" | "l5",
    // The DualSense Edge's function buttons, under the left and the right stick.
    Fn1 => "fn1" | "fn-left",
    Fn2 => "fn2" | "fn-right",
    // The Switch 2 Pro Controller's C (GameChat) button.
    C => "c" | "gamechat",
    // The Steam Controller's quick access button, and its two trackpads pressed down.
    QuickAccess => "quick-access" | "qam",
    LeftPad => "left-pad",
    RightPad => "right-pad",
});

named_enum!(
    /// A headset's call controls (HID Usage Tables 1.5: Telephony page 0x0B, Consumer page
    /// 0x0C). `hook` is the hook switch, a level: held, the headset is off hook (a call is
    /// answered or started); released, it is on hook (the call hangs up).
    HeadsetButton, "headset button" {
    Hook => "hook" | "hook-switch" | "call",
    Mute => "mute" | "phone-mute" | "mic-mute",
    Flash => "flash",
    VolumeUp => "volume-up" | "vol-up" | "volup",
    VolumeDown => "volume-down" | "vol-down" | "voldown",
    PlayPause => "play-pause" | "play" | "pause",
});

named_enum!(
    /// Which controller a gamepad is. The generic one is agent-hardware's own HID gamepad;
    /// the others are a real controller's protocol, so the driver written for it binds:
    /// Linux's xpad, hid-playstation, hid-nintendo and hid-steam, and on Windows XInput or a
    /// game's own code. Those drivers match the controller's vendor and product ids, so a model brings
    /// them (see [`GamepadModel::ids`]).
    GamepadModel, "gamepad model" {
    Generic => "generic" | "hid",
    Xbox360 => "xbox360" | "xinput" | "x360",
    XboxSeries => "xbox-series" | "xboxone" | "xbox-one" | "series",
    XboxElite2 => "xbox-elite2" | "elite2" | "elite",
    DualSense => "dualsense" | "ps5",
    DualSenseEdge => "dualsense-edge" | "ds-edge" | "ps5-edge",
    DualShock4 => "dualshock4" | "ds4" | "ps4",
    SwitchPro => "switch-pro" | "procon" | "switch",
    Switch2Pro => "switch2-pro" | "procon2" | "switch2",
    // The 2026 one, with two sticks; not the 2015 one.
    SteamController => "steam-controller" | "steam",
});

/// How a gamepad model lets the host know its charge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PadBattery {
    /// In its own input reports, always: the real controller has a battery.
    Native,
    /// Only when plugged `--battery`: the HID Battery Strength report agent-hardware adds.
    Optional,
    /// Not at all over USB; the reason says why.
    None(&'static str),
}

impl GamepadModel {
    pub fn is_generic(&self) -> bool {
        *self == GamepadModel::Generic
    }

    /// The vendor and product ids the model's driver matches, or `None` for the generic pad's,
    /// which are the kind's.
    pub fn ids(self) -> Option<(u16, u16)> {
        match self {
            GamepadModel::Generic => None,
            // agent-hardware's own: xpad and Windows bind the controller by its class and
            // compatible id, and xpad lists pid.codes' 0x1209 for that class. The product id
            // must not be the generic pad's. Windows keeps what it knows of a device per id,
            // and browsers did not see the controller where a generic pad had been before.
            GamepadModel::Xbox360 => Some((0x1209, 0x0017)),
            // xpad.c's device table: "Xbox Series S|X Controller" and "Xbox Elite Series 2".
            GamepadModel::XboxSeries => Some((0x045e, 0x0b12)),
            GamepadModel::XboxElite2 => Some((0x045e, 0x0b00)),
            // hid-ids.h: USB_DEVICE_ID_SONY_PS5_CONTROLLER, PS5_CONTROLLER_2 and PS4_CONTROLLER_2.
            GamepadModel::DualSense => Some((0x054c, 0x0ce6)),
            GamepadModel::DualSenseEdge => Some((0x054c, 0x0df2)),
            GamepadModel::DualShock4 => Some((0x054c, 0x09cc)),
            // hid-ids.h: USB_DEVICE_ID_NINTENDO_PROCON.
            GamepadModel::SwitchPro => Some((0x057e, 0x2009)),
            // hid-ids.h: USB_DEVICE_ID_NINTENDO_NS2_PROCON.
            GamepadModel::Switch2Pro => Some((0x057e, 0x2069)),
            // hid-ids.h: USB_DEVICE_ID_STEAM_CONTROLLER_IBEX, the controller on its cable.
            GamepadModel::SteamController => Some((0x28de, 0x1302)),
        }
    }

    /// The product name the OS shows.
    pub fn default_name(self) -> &'static str {
        match self {
            GamepadModel::Generic => "agent-hardware Gamepad",
            GamepadModel::Xbox360 => "agent-hardware Xbox 360 Controller",
            GamepadModel::XboxSeries => "agent-hardware Xbox Series Controller",
            GamepadModel::XboxElite2 => "agent-hardware Xbox Elite Series 2 Controller",
            GamepadModel::DualSense => "agent-hardware DualSense Wireless Controller",
            GamepadModel::DualSenseEdge => "agent-hardware DualSense Edge Wireless Controller",
            GamepadModel::DualShock4 => "agent-hardware DualShock 4 Wireless Controller",
            GamepadModel::SwitchPro => "agent-hardware Pro Controller",
            GamepadModel::Switch2Pro => "agent-hardware Switch 2 Pro Controller",
            GamepadModel::SteamController => "agent-hardware Steam Controller",
        }
    }

    /// Whether the model has `button`.
    pub fn has(self, button: GamepadButton) -> bool {
        use GamepadButton as B;
        let extra = match button {
            B::A
            | B::B
            | B::X
            | B::Y
            | B::LeftBumper
            | B::RightBumper
            | B::Back
            | B::Start
            | B::Guide
            | B::LeftStick
            | B::RightStick
            | B::DpadUp
            | B::DpadDown
            | B::DpadLeft
            | B::DpadRight => return true,
            B::Share
            | B::MicMute
            | B::Touchpad
            | B::Paddle1
            | B::Paddle2
            | B::Paddle3
            | B::Paddle4
            | B::Fn1
            | B::Fn2
            | B::C
            | B::QuickAccess
            | B::LeftPad
            | B::RightPad => button,
        };
        match self {
            // Not the buttons that only one later model has: its report has no bits for them.
            GamepadModel::Generic => matches!(
                extra,
                B::Share
                    | B::MicMute
                    | B::Touchpad
                    | B::Paddle1
                    | B::Paddle2
                    | B::Paddle3
                    | B::Paddle4
            ),
            GamepadModel::Xbox360 => false,
            GamepadModel::XboxSeries | GamepadModel::SwitchPro => extra == B::Share,
            GamepadModel::Switch2Pro => matches!(extra, B::Share | B::C | B::Paddle1 | B::Paddle3),
            GamepadModel::SteamController => matches!(
                extra,
                B::QuickAccess
                    | B::LeftPad
                    | B::RightPad
                    | B::Paddle1
                    | B::Paddle2
                    | B::Paddle3
                    | B::Paddle4
            ),
            GamepadModel::XboxElite2 => {
                matches!(extra, B::Paddle1 | B::Paddle2 | B::Paddle3 | B::Paddle4)
            }
            GamepadModel::DualSense => matches!(extra, B::MicMute | B::Touchpad),
            GamepadModel::DualSenseEdge => matches!(
                extra,
                B::MicMute | B::Touchpad | B::Fn1 | B::Fn2 | B::Paddle1 | B::Paddle3
            ),
            GamepadModel::DualShock4 => extra == B::Touchpad,
        }
    }

    /// The button `button` names on this model. A PlayStation pad's Share (DualShock 4) or
    /// Create (DualSense) button is its select button, which hid-playstation reports as
    /// BTN_SELECT, as it does `back`.
    pub fn resolve(self, button: GamepadButton) -> GamepadButton {
        match (self, button) {
            (
                GamepadModel::DualSense | GamepadModel::DualSenseEdge | GamepadModel::DualShock4,
                GamepadButton::Share,
            ) => GamepadButton::Back,
            _ => button,
        }
    }

    /// Whether the model has an accelerometer and a gyroscope.
    pub fn has_motion(self) -> bool {
        match self {
            GamepadModel::DualSense
            | GamepadModel::DualSenseEdge
            | GamepadModel::DualShock4
            | GamepadModel::SwitchPro
            | GamepadModel::Switch2Pro
            | GamepadModel::SteamController => true,
            GamepadModel::Generic
            | GamepadModel::Xbox360
            | GamepadModel::XboxSeries
            | GamepadModel::XboxElite2 => false,
        }
    }

    /// Whether the model tracks two fingers: on a PlayStation pad's touchpad, or one on each of
    /// the Steam Controller's trackpads (finger 0 on the left one, 1 on the right one).
    pub fn has_touchpad(self) -> bool {
        match self {
            GamepadModel::DualSense
            | GamepadModel::DualSenseEdge
            | GamepadModel::DualShock4
            | GamepadModel::SteamController => true,
            GamepadModel::Generic
            | GamepadModel::Xbox360
            | GamepadModel::XboxSeries
            | GamepadModel::XboxElite2
            | GamepadModel::SwitchPro
            | GamepadModel::Switch2Pro => false,
        }
    }

    pub fn battery(self) -> PadBattery {
        match self {
            GamepadModel::DualSense
            | GamepadModel::DualSenseEdge
            | GamepadModel::DualShock4
            | GamepadModel::SwitchPro
            | GamepadModel::Switch2Pro
            | GamepadModel::SteamController => PadBattery::Native,
            GamepadModel::Generic => PadBattery::Optional,
            // The wired 360 protocol has no battery field: only the wireless receiver's does.
            GamepadModel::Xbox360 => {
                PadBattery::None("an Xbox 360 controller reports no battery over USB")
            }
            // GIP has a battery message, but xpad reads none from a wired controller, and a
            // wired one is powered by the cable.
            GamepadModel::XboxSeries | GamepadModel::XboxElite2 => PadBattery::None(
                "a wired Xbox Series or Elite controller reports no battery over USB",
            ),
        }
    }

    /// The names of the models `wanted` picks, for an error that says which would do.
    pub fn names_of(wanted: impl Fn(GamepadModel) -> bool) -> String {
        GamepadModel::ALL
            .iter()
            .filter(|m| wanted(**m))
            .map(|m| m.name())
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// A USB device whatever the backend: only the generic gamepad can be a uinput one.
    pub fn usb_only(self) -> bool {
        !self.is_generic()
    }

    /// Whether the controller has a HID form, which a backend that makes only HID devices
    /// (macOS's `iohid`) can make: its USB one, or the Xbox Series and Elite 2's Bluetooth
    /// one. The Xbox 360 pad's protocol was never HID, and the Switch 2 pad's driver needs a
    /// second interface.
    pub fn has_hid_form(self) -> bool {
        match self {
            GamepadModel::Xbox360 | GamepadModel::Switch2Pro => false,
            GamepadModel::Generic
            | GamepadModel::XboxSeries
            | GamepadModel::XboxElite2
            | GamepadModel::DualSense
            | GamepadModel::DualSenseEdge
            | GamepadModel::DualShock4
            | GamepadModel::SwitchPro
            | GamepadModel::SteamController => true,
        }
    }
}

/// The most fingers a gamepad's touchpad tracks at once.
pub const PAD_TOUCHES: usize = 2;

/// A pad's motion sensors. Axes and units are the sensor hub's ([`crate::Readings`]): x
/// to the pad's right, y toward its far edge (the triggers), z out of its face; m/s² and
/// degrees a second. The accelerometer reports the pull of gravity, so a pad lying face up
/// reads z = -1 g. Each backend turns these into the controller's own axes.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Motion {
    #[serde(serialize_with = "serialize_vec3")]
    pub accel: [f32; 3],
    #[serde(serialize_with = "serialize_vec3")]
    pub gyro: [f32; 3],
}

impl Default for Motion {
    /// Lying still, face up.
    fn default() -> Self {
        Motion {
            accel: [0.0, 0.0, -crate::G],
            gyro: [0.0; 3],
        }
    }
}

pub(crate) fn serialize_vec3<S: serde::Serializer>(
    v: &[f32; 3],
    s: S,
) -> std::result::Result<S::Ok, S::Error> {
    [rounded(v[0]), rounded(v[1]), rounded(v[2])].serialize(s)
}

named_enum!(Stick, "stick" { Left => "left" | "l", Right => "right" | "r" });

named_enum!(Trigger, "trigger" { Left => "left" | "lt" | "l2", Right => "right" | "rt" | "r2" });

/// The most fingers a touchscreen tracks at once, as on a common ten-point panel.
pub const MAX_TOUCHES: usize = 10;

/// A point on the screen: x to the right and y down, each 0..1 of the screen's width and
/// height, so (0, 0) is the top-left corner whatever the resolution. A touchscreen or pen
/// covers the whole screen, as the OS maps a built-in one.
pub type Point = [f32; 2];

/// Parse `x,y` (each 0..1) into a [`Point`].
pub fn parse_point(input: &str) -> Result<Point> {
    let bad = || {
        Error::invalid(format!(
            "'{input}' is not a point: x,y, each 0..1 of the screen (0,0 top left)"
        ))
    };
    let (x, y) = input.split_once(',').ok_or_else(bad)?;
    let p = [
        x.trim().parse::<f32>().map_err(|_| bad())?,
        y.trim().parse::<f32>().map_err(|_| bad())?,
    ];
    if p.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)) {
        Ok(p)
    } else {
        Err(bad())
    }
}

/// An `f32` as JSON shows it: to four places, so 0.3 reads 0.3 and not 0.30000001192092896.
pub fn rounded(v: f32) -> f64 {
    (v as f64 * 1e4).round() / 1e4
}

pub(crate) fn serialize_point<S: serde::Serializer>(
    p: &Point,
    s: S,
) -> std::result::Result<S::Ok, S::Error> {
    [rounded(p[0]), rounded(p[1])].serialize(s)
}

pub(crate) fn serialize_at<S: serde::Serializer>(
    at: &Option<Point>,
    s: S,
) -> std::result::Result<S::Ok, S::Error> {
    at.map(|p| [rounded(p[0]), rounded(p[1])]).serialize(s)
}

pub(crate) fn serialize_f32<S: serde::Serializer>(
    v: &f32,
    s: S,
) -> std::result::Result<S::Ok, S::Error> {
    rounded(*v).serialize(s)
}

/// Everything about a pen at one moment.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct PenState {
    /// Where the pen is while the screen senses it (touching or hovering just above);
    /// `None` when it is out of range.
    #[serde(serialize_with = "serialize_at")]
    pub at: Option<Point>,
    pub touching: bool,
    /// Tip pressure 0..1; 0 unless touching.
    #[serde(serialize_with = "serialize_f32")]
    pub pressure: f32,
    /// Degrees from upright, -90..90: +x leans the pen's top right, +y toward the user.
    #[serde(serialize_with = "serialize_point")]
    pub tilt: [f32; 2],
    /// The side (barrel) button.
    pub barrel: bool,
    /// The pen is turned to its eraser end.
    pub eraser: bool,
}

/// One change to a device. Analog values are normalized: sticks -1..1 with +y = up,
/// triggers 0..1, screen points 0..1 with +y = down. Mouse motion and wheel are relative and
/// leave no state behind, except an absolute mouse's move to a point; a touch or pen event is
/// the device's whole new state.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InputEvent {
    Key {
        key: Key,
        down: bool,
    },
    MouseButton {
        button: MouseButton,
        down: bool,
    },
    MouseMove {
        dx: i32,
        dy: i32,
    },
    /// An absolute mouse's move to a point of the screen.
    MouseMoveTo {
        #[serde(serialize_with = "serialize_point")]
        at: Point,
    },
    MouseWheel {
        dx: i32,
        dy: i32,
    },
    PadButton {
        button: GamepadButton,
        down: bool,
    },
    Stick {
        stick: Stick,
        x: f32,
        y: f32,
    },
    Trigger {
        trigger: Trigger,
        value: f32,
    },
    HeadsetButton {
        button: HeadsetButton,
        down: bool,
    },
    /// Where each finger is touching (`None`: lifted). Fingers that move together are one
    /// event, so the OS sees them move in the same frame.
    Touch {
        points: [Option<Point>; MAX_TOUCHES],
    },
    Pen(PenState),
    /// A pad's motion sensors, both at once: what they read now.
    Motion(Motion),
}

impl InputEvent {
    /// Whether it lets a key or button go.
    pub fn releases(&self) -> bool {
        match self {
            InputEvent::Key { down, .. }
            | InputEvent::MouseButton { down, .. }
            | InputEvent::PadButton { down, .. }
            | InputEvent::HeadsetButton { down, .. } => !down,
            InputEvent::MouseMove { .. }
            | InputEvent::MouseMoveTo { .. }
            | InputEvent::MouseWheel { .. }
            | InputEvent::Stick { .. }
            | InputEvent::Trigger { .. }
            | InputEvent::Touch { .. }
            | InputEvent::Pen(_)
            | InputEvent::Motion(_) => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip() {
        for key in Key::ALL {
            assert_eq!(Key::from_name(key.name()), Some(*key));
        }
        for b in GamepadButton::ALL {
            assert_eq!(GamepadButton::from_name(b.name()), Some(*b));
        }
        for b in HeadsetButton::ALL {
            assert_eq!(HeadsetButton::from_name(b.name()), Some(*b));
        }
        for m in GamepadModel::ALL {
            assert_eq!(GamepadModel::from_name(m.name()), Some(*m));
        }
    }

    #[test]
    fn combos() {
        assert_eq!(
            parse_combo("Ctrl+Shift+T").unwrap(),
            vec![Key::LeftCtrl, Key::LeftShift, Key::T]
        );
        assert_eq!(parse_combo("page_up").unwrap(), vec![Key::PageUp]);
        assert!(parse_combo("ctrl+nope").is_err());
    }
}
