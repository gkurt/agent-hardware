//! The input vocabulary: names agents type on the command line, parsed into enums each backend
//! maps exhaustively to its own codes (HID usages, evdev codes, ...).

use crate::{Error, Result};
use serde::{Deserialize, Serialize};

pub(crate) fn normalize(name: &str) -> String {
    name.trim().chars().filter(|c| *c != '-' && *c != '_').map(|c| c.to_ascii_lowercase()).collect()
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
    /// Gamepad buttons, named by position on an Xbox-style layout (A = bottom face button).
    GamepadButton, "gamepad button" {
    A => "a" | "south",
    B => "b" | "east",
    X => "x" | "west",
    Y => "y" | "north",
    LeftBumper => "lb" | "l1",
    RightBumper => "rb" | "r1",
    Back => "back" | "select" | "view",
    Start => "start" | "menu",
    Guide => "guide" | "home" | "mode",
    LeftStick => "ls" | "l3",
    RightStick => "rs" | "r3",
    DpadUp => "up" | "dpad-up",
    DpadDown => "down" | "dpad-down",
    DpadLeft => "left" | "dpad-left",
    DpadRight => "right" | "dpad-right",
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
    let bad = || Error::invalid(format!("'{input}' is not a point: x,y, each 0..1 of the screen (0,0 top left)"));
    let (x, y) = input.split_once(',').ok_or_else(bad)?;
    let p = [x.trim().parse::<f32>().map_err(|_| bad())?, y.trim().parse::<f32>().map_err(|_| bad())?];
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

pub(crate) fn serialize_point<S: serde::Serializer>(p: &Point, s: S) -> std::result::Result<S::Ok, S::Error> {
    [rounded(p[0]), rounded(p[1])].serialize(s)
}

pub(crate) fn serialize_at<S: serde::Serializer>(at: &Option<Point>, s: S) -> std::result::Result<S::Ok, S::Error> {
    at.map(|p| [rounded(p[0]), rounded(p[1])]).serialize(s)
}

pub(crate) fn serialize_f32<S: serde::Serializer>(v: &f32, s: S) -> std::result::Result<S::Ok, S::Error> {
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
    Key { key: Key, down: bool },
    MouseButton { button: MouseButton, down: bool },
    MouseMove { dx: i32, dy: i32 },
    /// An absolute mouse's move to a point of the screen.
    MouseMoveTo { #[serde(serialize_with = "serialize_point")] at: Point },
    MouseWheel { dx: i32, dy: i32 },
    PadButton { button: GamepadButton, down: bool },
    Stick { stick: Stick, x: f32, y: f32 },
    Trigger { trigger: Trigger, value: f32 },
    HeadsetButton { button: HeadsetButton, down: bool },
    /// Where each finger is touching (`None`: lifted). Fingers that move together are one
    /// event, so the OS sees them move in the same frame.
    Touch { points: [Option<Point>; MAX_TOUCHES] },
    Pen(PenState),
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
    }

    #[test]
    fn combos() {
        assert_eq!(parse_combo("Ctrl+Shift+T").unwrap(), vec![Key::LeftCtrl, Key::LeftShift, Key::T]);
        assert_eq!(parse_combo("page_up").unwrap(), vec![Key::PageUp]);
        assert!(parse_combo("ctrl+nope").is_err());
    }

}
