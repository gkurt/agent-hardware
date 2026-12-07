use crate::{DiskSpec, Error, Inbox, ErrorCode, Frame, Recording, Sound, GamepadButton, InputEvent, Key, MouseButton, Pattern, Result, Stick, Trigger, VideoFormat};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;

/// What kind of peripheral a device is. New kinds (camera, microphone, storage, serial, ...)
/// are added here first; a backend declares which kinds it can plug.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DeviceKind {
    Keyboard,
    Mouse,
    Gamepad,
    Camera,
    Microphone,
    Speaker,
    Storage,
    Serial,
}

impl DeviceKind {
    pub const ALL: &'static [DeviceKind] = &[DeviceKind::Keyboard, DeviceKind::Mouse, DeviceKind::Gamepad, DeviceKind::Camera, DeviceKind::Microphone, DeviceKind::Speaker, DeviceKind::Storage, DeviceKind::Serial];
    /// Kinds driven by input events.
    pub const INPUT: &'static [DeviceKind] = &[DeviceKind::Keyboard, DeviceKind::Mouse, DeviceKind::Gamepad];

    pub fn name(self) -> &'static str {
        match self {
            DeviceKind::Keyboard => "keyboard",
            DeviceKind::Mouse => "mouse",
            DeviceKind::Gamepad => "gamepad",
            DeviceKind::Camera => "camera",
            DeviceKind::Microphone => "microphone",
            DeviceKind::Speaker => "speaker",
            DeviceKind::Storage => "storage",
            DeviceKind::Serial => "serial",
        }
    }

    /// The prefix of generated ids: `kbd1`, `mouse1`, `pad1`.
    pub fn id_prefix(self) -> &'static str {
        match self {
            DeviceKind::Keyboard => "kbd",
            DeviceKind::Mouse => "mouse",
            DeviceKind::Gamepad => "pad",
            DeviceKind::Camera => "cam",
            DeviceKind::Microphone => "mic",
            DeviceKind::Speaker => "spk",
            DeviceKind::Storage => "disk",
            DeviceKind::Serial => "serial",
        }
    }

    pub fn parse(input: &str) -> Result<Self> {
        match input.trim().to_ascii_lowercase().as_str() {
            "keyboard" | "kbd" => Ok(DeviceKind::Keyboard),
            "mouse" => Ok(DeviceKind::Mouse),
            "gamepad" | "pad" | "joystick" | "controller" => Ok(DeviceKind::Gamepad),
            "camera" | "cam" | "webcam" => Ok(DeviceKind::Camera),
            "microphone" | "mic" => Ok(DeviceKind::Microphone),
            "speaker" | "speakers" | "spk" | "headphones" => Ok(DeviceKind::Speaker),
            "storage" | "disk" | "drive" | "usb-stick" | "stick" | "flash" => Ok(DeviceKind::Storage),
            "serial" | "tty" | "uart" | "com" | "acm" => Ok(DeviceKind::Serial),
            other => Err(Error::invalid(format!("unknown device kind '{other}'"))
                .with_details(json!({ "valid": DeviceKind::ALL.iter().map(|k| k.name()).collect::<Vec<_>>() }))),
        }
    }
}

/// How a device reaches the OS. Fidelity rises down the list: `uinput` is an input device
/// the kernel was asked to create; `usb` is a USB device the kernel enumerated and bound its
/// own class driver to, indistinguishable from hardware above the host controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Via {
    /// Linux uinput (`/dev/uinput`).
    Uinput,
    /// An emulated standard USB device attached to a virtual host controller (USB/IP).
    Usb,
    /// The same USB device, plugged into a QEMU guest's USB controller (usbredir).
    Vm,
}

impl Via {
    pub fn name(self) -> &'static str {
        match self {
            Via::Uinput => "uinput",
            Via::Usb => "usb",
            Via::Vm => "vm",
        }
    }

    /// `auto` is `None`.
    pub fn parse_choice(input: &str) -> Result<Option<Self>> {
        match input.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(None),
            "uinput" => Ok(Some(Via::Uinput)),
            "usb" | "usbip" => Ok(Some(Via::Usb)),
            "vm" => Ok(Some(Via::Vm)),
            other => Err(Error::invalid(format!("unknown backend '{other}' (expected auto, usb, uinput or vm)"))),
        }
    }
}

/// Everything a backend needs to create a device.
#[derive(Debug, Clone)]
pub struct PlugSpec {
    pub id: String,
    pub kind: DeviceKind,
    /// Product name the OS shows. Always begins with "agent-hardware" unless overridden.
    pub name: String,
    pub vendor_id: u16,
    pub product_id: u16,
    /// Unique per device; also how a backend finds its device again in sysfs.
    pub serial: String,
    /// What a camera streams. Ignored by other kinds.
    pub video: VideoFormat,
    /// A storage device's medium. Required for storage, ignored by other kinds.
    pub disk: Option<DiskSpec>,
}

/// A device that streams video to the OS: a camera. The daemon decides what to show; the
/// backend shows the newest frame at the camera's own frame rate, and repeats it until told
/// otherwise, as a camera pointed at a still scene does.
pub trait VideoSink: Send + Sync {
    fn format(&self) -> VideoFormat;
    /// Generate frames from a built-in pattern.
    fn show_pattern(&self, pattern: Pattern);
    /// Show this frame (exactly `format().frame_len()` bytes of YUYV) until the next one.
    fn show_frame(&self, frame: Frame);
}

/// A device that streams audio to the OS: a microphone. It plays the sound to whatever reads it,
/// at its own sample clock.
pub trait AudioSink: Send + Sync {
    fn play(&self, sound: Sound);
}

/// A device the OS plays audio to: a speaker. It records what it plays between `start` and
/// `stop`.
pub trait Recorder: Send + Sync {
    /// Start a new recording, discarding any running one.
    fn start(&self);
    /// End the recording; `None` if none was running.
    fn stop(&self) -> Option<Recording>;
}

/// A serial port: the agent's end of it.
pub trait SerialPort: Send + Sync {
    /// Queue bytes for the host to read. They wait in the device until the host's driver
    /// reads them, as a device's transmit buffer does.
    fn send(&self, data: &[u8]);
    /// What the host wrote and the agent has not read.
    fn inbox(&self) -> std::sync::MutexGuard<'_, Inbox>;
}

/// A plugged device, as a backend owns it. Methods are called with the daemon's per-device
/// lock held, so implementations need not serialize their own calls.
pub trait Device: Send + Sync {
    /// Render one event. `state` already includes it.
    fn send(&self, event: &InputEvent, state: &State) -> Result<()>;

    /// Where the OS put the device (sysfs path, event nodes, USB port, ...).
    fn details(&self) -> Value;

    /// What the OS has told the device since it was plugged (keyboard LEDs, rumble, ...).
    fn observed(&self) -> Value {
        Value::Null
    }

    /// The device's video input, if it is a camera.
    fn video(&self) -> Option<&dyn VideoSink> {
        None
    }

    /// The device's audio input, if it is a microphone.
    fn audio(&self) -> Option<&dyn AudioSink> {
        None
    }

    /// The device's recorder, if it is a speaker.
    fn recorder(&self) -> Option<&dyn Recorder> {
        None
    }

    /// The device's port, if it is a serial port.
    fn serial(&self) -> Option<&dyn SerialPort> {
        None
    }

    /// Remove the device from the OS. Called once.
    fn unplug(&self) -> Result<()>;
}

#[derive(Debug, Clone, Serialize)]
pub struct BackendStatus {
    pub via: Via,
    pub available: bool,
    pub kinds: Vec<DeviceKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
}

/// One way of creating devices on this OS. Backends are probed on every `status` and `plug`,
/// so a module loaded after the daemon started is picked up without a restart.
pub trait Backend: Send + Sync {
    fn via(&self) -> Via;
    fn kinds(&self) -> &'static [DeviceKind];
    fn status(&self) -> BackendStatus;
    fn plug(&self, spec: &PlugSpec) -> Result<Box<dyn Device>>;
}

/// The logical state of a device: what is held down and where the analog controls sit.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum State {
    Keyboard { held: BTreeSet<Key> },
    Mouse { held: BTreeSet<MouseButton> },
    Gamepad { held: BTreeSet<GamepadButton>, left_stick: [f32; 2], right_stick: [f32; 2], left_trigger: f32, right_trigger: f32 },
    /// `source` is what the camera shows: a pattern name or the fed file.
    Camera { source: String },
    /// `source` is what the microphone hears: a sound name or the fed file.
    Microphone { source: String },
    /// Whether a `record` is running.
    Speaker { recording: bool },
    /// `source` is what the disk started with: `blank`, the `--from` directory or the
    /// `--image` file.
    Storage { source: String, read_only: bool },
    /// Everything about a serial port is what the host did: see `observed`.
    Serial,
}

/// A USB HID boot keyboard reports at most six non-modifier keys at once.
pub const MAX_HELD_KEYS: usize = 6;

impl State {
    pub fn new(kind: DeviceKind) -> Self {
        match kind {
            DeviceKind::Keyboard => State::Keyboard { held: BTreeSet::new() },
            DeviceKind::Mouse => State::Mouse { held: BTreeSet::new() },
            DeviceKind::Gamepad => State::Gamepad {
                held: BTreeSet::new(),
                left_stick: [0.0; 2],
                right_stick: [0.0; 2],
                left_trigger: 0.0,
                right_trigger: 0.0,
            },
            DeviceKind::Camera => State::Camera { source: Pattern::Bars.name() },
            DeviceKind::Microphone => State::Microphone { source: Sound::Silence.name() },
            DeviceKind::Speaker => State::Speaker { recording: false },
            DeviceKind::Storage => State::Storage { source: "blank".into(), read_only: false },
            DeviceKind::Serial => State::Serial,
        }
    }

    pub fn kind(&self) -> DeviceKind {
        match self {
            State::Keyboard { .. } => DeviceKind::Keyboard,
            State::Mouse { .. } => DeviceKind::Mouse,
            State::Gamepad { .. } => DeviceKind::Gamepad,
            State::Camera { .. } => DeviceKind::Camera,
            State::Microphone { .. } => DeviceKind::Microphone,
            State::Speaker { .. } => DeviceKind::Speaker,
            State::Storage { .. } => DeviceKind::Storage,
            State::Serial => DeviceKind::Serial,
        }
    }

    /// Validate and apply `event`. Returns whether anything changed; an event that changes
    /// nothing (releasing a key that isn't held) is not sent to the backend.
    pub fn apply(&mut self, event: &InputEvent) -> Result<bool> {
        let kind = self.kind();
        let wrong = || Error::new(ErrorCode::WrongKind, format!("a {} cannot take a {} event", kind.name(), event_name(event)));
        match (self, event) {
            (State::Keyboard { held }, InputEvent::Key { key, down }) => {
                if *down && !key.is_modifier() && !held.contains(key) {
                    let plain = held.iter().filter(|k| !k.is_modifier()).count();
                    if plain >= MAX_HELD_KEYS {
                        return Err(Error::invalid(format!("at most {MAX_HELD_KEYS} non-modifier keys can be held at once")));
                    }
                }
                Ok(toggle(held, *key, *down))
            }
            (State::Mouse { held }, InputEvent::MouseButton { button, down }) => Ok(toggle(held, *button, *down)),
            (State::Mouse { .. }, InputEvent::MouseMove { dx, dy } | InputEvent::MouseWheel { dx, dy }) => {
                Ok(*dx != 0 || *dy != 0)
            }
            (State::Gamepad { held, .. }, InputEvent::PadButton { button, down }) => Ok(toggle(held, *button, *down)),
            (State::Gamepad { left_stick, right_stick, .. }, InputEvent::Stick { stick, x, y }) => {
                let value = [unit(*x, -1.0)?, unit(*y, -1.0)?];
                let slot = match stick {
                    Stick::Left => left_stick,
                    Stick::Right => right_stick,
                };
                let changed = *slot != value;
                *slot = value;
                Ok(changed)
            }
            (State::Gamepad { left_trigger, right_trigger, .. }, InputEvent::Trigger { trigger, value }) => {
                let value = unit(*value, 0.0)?;
                let slot = match trigger {
                    Trigger::Left => left_trigger,
                    Trigger::Right => right_trigger,
                };
                let changed = *slot != value;
                *slot = value;
                Ok(changed)
            }
            _ => Err(wrong()),
        }
    }

    /// Events that return the device to rest (everything released, sticks centered).
    pub fn release_all(&self) -> Vec<InputEvent> {
        match self {
            State::Keyboard { held } => {
                // Plain keys first, then modifiers, as a person lets go.
                let mut keys: Vec<_> = held.iter().copied().collect();
                keys.sort_by_key(|k| k.is_modifier());
                keys.into_iter().map(|key| InputEvent::Key { key, down: false }).collect()
            }
            State::Mouse { held } => held.iter().map(|&button| InputEvent::MouseButton { button, down: false }).collect(),
            State::Gamepad { held, left_stick, right_stick, left_trigger, right_trigger } => {
                let mut events: Vec<_> =
                    held.iter().map(|&button| InputEvent::PadButton { button, down: false }).collect();
                for (stick, at) in [(Stick::Left, left_stick), (Stick::Right, right_stick)] {
                    if *at != [0.0, 0.0] {
                        events.push(InputEvent::Stick { stick, x: 0.0, y: 0.0 });
                    }
                }
                for (trigger, at) in [(Trigger::Left, left_trigger), (Trigger::Right, right_trigger)] {
                    if *at != 0.0 {
                        events.push(InputEvent::Trigger { trigger, value: 0.0 });
                    }
                }
                events
            }
            State::Camera { .. } | State::Microphone { .. } | State::Speaker { .. } | State::Storage { .. } | State::Serial => Vec::new(),
        }
    }
}

fn toggle<T: Ord>(set: &mut BTreeSet<T>, item: T, down: bool) -> bool {
    if down {
        set.insert(item)
    } else {
        set.remove(&item)
    }
}

fn unit(value: f32, min: f32) -> Result<f32> {
    if !value.is_finite() || value < min || value > 1.0 {
        return Err(Error::invalid(format!("{value} is outside {min}..1")));
    }
    Ok(value)
}

fn event_name(event: &InputEvent) -> &'static str {
    match event {
        InputEvent::Key { .. } => "key",
        InputEvent::MouseButton { .. } => "mouse button",
        InputEvent::MouseMove { .. } => "mouse move",
        InputEvent::MouseWheel { .. } => "scroll",
        InputEvent::PadButton { .. } => "gamepad button",
        InputEvent::Stick { .. } => "stick",
        InputEvent::Trigger { .. } => "trigger",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rollover_limit() {
        let mut s = State::new(DeviceKind::Keyboard);
        for key in [Key::A, Key::B, Key::C, Key::D, Key::E, Key::F] {
            assert!(s.apply(&InputEvent::Key { key, down: true }).unwrap());
        }
        assert!(s.apply(&InputEvent::Key { key: Key::LeftShift, down: true }).unwrap());
        assert!(s.apply(&InputEvent::Key { key: Key::G, down: true }).is_err());
    }

    #[test]
    fn wrong_kind() {
        let mut s = State::new(DeviceKind::Mouse);
        let err = s.apply(&InputEvent::Key { key: Key::A, down: true }).unwrap_err();
        assert_eq!(err.code, ErrorCode::WrongKind);
    }

    #[test]
    fn release_all_centers_gamepad() {
        let mut s = State::new(DeviceKind::Gamepad);
        s.apply(&InputEvent::Stick { stick: Stick::Left, x: 0.5, y: 1.0 }).unwrap();
        s.apply(&InputEvent::PadButton { button: GamepadButton::A, down: true }).unwrap();
        let events = s.release_all();
        for e in &events {
            s.apply(e).unwrap();
        }
        assert_eq!(s, State::new(DeviceKind::Gamepad));
    }
}
