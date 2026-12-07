//! The input vocabulary: names agents type on the command line, parsed into enums each backend
//! maps exhaustively to its own codes (HID usages, evdev codes, ...).

use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::fmt;

fn normalize(name: &str) -> String {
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
                let wanted = normalize(input);
                NAMES.iter().find(|(name, _)| normalize(name) == wanted).map(|&(_, v)| v)
            }

            pub fn parse(input: &str) -> Result<Self> {
                Self::from_name(input).ok_or_else(|| {
                    Error::invalid(format!("unknown {} '{}'", $what, input)).with_details(serde_json::json!({
                        "valid": Self::ALL.iter().map(|v| v.name()).collect::<Vec<_>>()
                    }))
                })
            }
        }

        impl fmt::Display for $ty {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(self.name()) }
        }

        impl Serialize for $ty {
            fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
                s.serialize_str(self.name())
            }
        }

        impl<'de> Deserialize<'de> for $ty {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
                let s = String::deserialize(d)?;
                $ty::from_name(&s).ok_or_else(|| serde::de::Error::custom(format!("unknown {} '{}'", $what, s)))
            }
        }
    };
}

named_enum!(
    /// A key on a US-layout keyboard.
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
    CapsLock => "capslock",
    F1 => "f1", F2 => "f2", F3 => "f3", F4 => "f4", F5 => "f5", F6 => "f6",
    F7 => "f7", F8 => "f8", F9 => "f9", F10 => "f10", F11 => "f11", F12 => "f12",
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

    /// The key (and whether Shift is needed) that produces `c` on a US layout.
    pub fn for_char(c: char) -> Option<(Key, bool)> {
        use Key::*;
        if c.is_ascii_alphabetic() {
            let lower = c.to_ascii_lowercase().to_string();
            return Key::from_name(&lower).map(|k| (k, c.is_ascii_uppercase()));
        }
        Some(match c {
            '1' => (D1, false), '2' => (D2, false), '3' => (D3, false), '4' => (D4, false),
            '5' => (D5, false), '6' => (D6, false), '7' => (D7, false), '8' => (D8, false),
            '9' => (D9, false), '0' => (D0, false),
            '!' => (D1, true), '@' => (D2, true), '#' => (D3, true), '$' => (D4, true),
            '%' => (D5, true), '^' => (D6, true), '&' => (D7, true), '*' => (D8, true),
            '(' => (D9, true), ')' => (D0, true),
            ' ' => (Space, false), '\n' => (Enter, false), '\t' => (Tab, false),
            '-' => (Minus, false), '_' => (Minus, true),
            '=' => (Equal, false), '+' => (Equal, true),
            '[' => (LeftBracket, false), '{' => (LeftBracket, true),
            ']' => (RightBracket, false), '}' => (RightBracket, true),
            '\\' => (Backslash, false), '|' => (Backslash, true),
            ';' => (Semicolon, false), ':' => (Semicolon, true),
            '\'' => (Apostrophe, false), '"' => (Apostrophe, true),
            '`' => (Grave, false), '~' => (Grave, true),
            ',' => (Comma, false), '<' => (Comma, true),
            '.' => (Period, false), '>' => (Period, true),
            '/' => (Slash, false), '?' => (Slash, true),
            _ => return None,
        })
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

fn serialize_at<S: serde::Serializer>(at: &Option<Point>, s: S) -> std::result::Result<S::Ok, S::Error> {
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
/// leave no state behind; a touch or pen event is the device's whole new state.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InputEvent {
    Key { key: Key, down: bool },
    MouseButton { button: MouseButton, down: bool },
    MouseMove { dx: i32, dy: i32 },
    MouseWheel { dx: i32, dy: i32 },
    PadButton { button: GamepadButton, down: bool },
    Stick { stick: Stick, x: f32, y: f32 },
    Trigger { trigger: Trigger, value: f32 },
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
    }

    #[test]
    fn combos() {
        assert_eq!(parse_combo("Ctrl+Shift+T").unwrap(), vec![Key::LeftCtrl, Key::LeftShift, Key::T]);
        assert_eq!(parse_combo("page_up").unwrap(), vec![Key::PageUp]);
        assert!(parse_combo("ctrl+nope").is_err());
    }

    #[test]
    fn chars() {
        assert_eq!(Key::for_char('A'), Some((Key::A, true)));
        assert_eq!(Key::for_char('?'), Some((Key::Slash, true)));
        assert_eq!(Key::for_char('é'), None);
    }
}
