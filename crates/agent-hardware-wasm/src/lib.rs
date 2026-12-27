//! agent-hardware's devices in a web page, for [unkernel](https://github.com/pithings/unkernel):
//! a Linux kernel compiled to WebAssembly.
//!
//! unkernel's guest has a USB host controller (kwusb) whose devices are JavaScript objects,
//! and paravirtual devices for what its kernel has no USB class driver for: input (kwinput,
//! evdev), a camera (kwcam, V4L2), sound (kwsnd, ALSA) and serial ports (kwserial). The page
//! plugs each device into both where it can:
//!
//! - [`Device`] is the device's own USB class function from `agent-hardware-usb`, the same
//!   descriptors and reports `plug` serves over USB/IP, driven through kwusb's transfers. The
//!   guest enumerates it (`lsusb`, sysfs, usbfs).
//! - [`Device::input`] applies an event to the device's core [`State`] as the daemon does,
//!   sends its HID reports, and returns what kwinput should deliver, so programs reading
//!   `/dev/input` see the keys and pointer motion.
//! - [`camera_frame`], [`Microphone`] and [`Device::nmea`] are the camera's patterns, the
//!   microphone's sounds and the GPS receiver's sentences, for kwcam, kwsnd and kwserial; a
//!   storage device's medium is also the page's kwblk disk ([`Device::read_medium`]).

use agent_hardware_core::{
    parse_combo, CardSpec, DeviceKind, DisplayMode, Error, ErrorCode, Fix, GamepadButton,
    GamepadModel, GpsState, HeadsetButton, InputEvent, Key, KeySpec, Keymap, Layout, MouseButton,
    Pattern, Player, PlugSpec, Sensor, Sound, State, VideoFormat, SAMPLE_RATE, VERSION,
};
use agent_hardware_usb::msc::BLOCK_SIZE;
use agent_hardware_usb::{
    gps, identity, BlockStore, Function, MemStore, MscDevice, Setup, Speed, UsbFunction,
};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use wasm_bindgen::prelude::*;
use web_time::{SystemTime, UNIX_EPOCH};

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = console, js_name = error)]
    fn console_error(message: &str);
}

/// A panic aborts the module with a bare `unreachable`; say what it was first.
#[wasm_bindgen(start)]
fn start() {
    std::panic::set_hook(Box::new(|info| {
        console_error(&format!("agent-hardware: {info}"))
    }));
}

/// Errors cross to JavaScript as core's `Error`, JSON in the message, so the page's envelopes
/// carry the same codes as the CLI's.
fn js_error(e: Error) -> JsError {
    JsError::new(&serde_json::to_string(&e).unwrap_or(e.message))
}

/// The agent-hardware version, for envelopes.
#[wasm_bindgen]
pub fn version() -> String {
    VERSION.into()
}

/// The prefix of `kind`'s device ids (`kbd` for kbd1).
#[wasm_bindgen(js_name = idPrefix)]
pub fn id_prefix(kind: &str) -> Result<String, JsError> {
    Ok(DeviceKind::parse(kind)
        .map_err(js_error)?
        .id_prefix()
        .into())
}

/// One plugged device: its USB function and its state.
#[wasm_bindgen]
pub struct Device {
    usb: UsbFunction,
    /// A storage device's medium, which the page also serves as a kwblk disk.
    medium: Option<Arc<MemStore>>,
    function: Arc<dyn Function>,
    state: State,
    spec: PlugSpec,
    speed: Speed,
}

#[wasm_bindgen]
impl Device {
    /// A device of `kind` (as `plug` names it) with id `id`. A storage device's medium is
    /// `storage_mib` MiB of memory.
    #[wasm_bindgen(constructor)]
    pub fn new(kind: &str, id: &str, storage_mib: u32) -> Result<Device, JsError> {
        let kind = DeviceKind::parse(kind).map_err(js_error)?;
        let (vendor_id, product_id) = kind.default_usb_ids(false);
        let spec = PlugSpec {
            id: id.into(),
            kind,
            name: kind.default_name(GamepadModel::Generic, false).into(),
            vendor_id,
            product_id,
            serial: format!("unkernel-{id}"),
            video: VideoFormat::default(),
            disk: None,
            key: KeySpec::default(),
            card: CardSpec::default(),
            display: DisplayMode::default(),
            model: GamepadModel::Generic,
            absolute: false,
            battery: false,
            ports: 1,
            scanner: false,
            network: agent_hardware_core::NetworkSpec::default(),
        };
        let mut medium = None;
        let (usb, speed) = match kind {
            // A page has no files: the stick's medium is memory, 512-byte blocks.
            DeviceKind::Storage => {
                let store = Arc::new(MemStore::new(storage_mib.max(1) as usize * 2048));
                medium = Some(store.clone());
                (
                    UsbFunction::Msc(MscDevice::new(
                        identity(&spec),
                        Box::new(Shared(store)),
                        false,
                    )),
                    Speed::High,
                )
            }
            DeviceKind::Keyboard
            | DeviceKind::Mouse
            | DeviceKind::Gamepad
            | DeviceKind::Camera
            | DeviceKind::Microphone
            | DeviceKind::Speaker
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
            | DeviceKind::Ble => UsbFunction::new(&spec).map_err(js_error)?,
        };
        let function = usb.function();
        Ok(Device {
            usb,
            medium,
            function,
            state: State::new(kind),
            spec,
            speed,
        })
    }

    #[wasm_bindgen(getter)]
    pub fn kind(&self) -> String {
        self.spec.kind.name().into()
    }

    #[wasm_bindgen(getter)]
    pub fn name(&self) -> String {
        self.spec.name.clone()
    }

    #[wasm_bindgen(getter, js_name = vendorId)]
    pub fn vendor_id(&self) -> u16 {
        self.spec.vendor_id
    }

    #[wasm_bindgen(getter, js_name = productId)]
    pub fn product_id(&self) -> u16 {
        self.spec.product_id
    }

    #[wasm_bindgen(getter, js_name = serialNumber)]
    pub fn serial_number(&self) -> String {
        self.spec.serial.clone()
    }

    /// USB 2.0 high speed (480 Mbit/s), else full speed (12 Mbit/s).
    #[wasm_bindgen(getter, js_name = highSpeed)]
    pub fn high_speed(&self) -> bool {
        self.speed == Speed::High
    }

    /// Whether the host has selected the device's configuration.
    #[wasm_bindgen(getter)]
    pub fn configured(&self) -> bool {
        self.usb.configured()
    }

    /// A control transfer that reads: up to `length` bytes, or `undefined` for a stall.
    #[wasm_bindgen(js_name = controlIn)]
    pub fn control_in(&self, setup: &[u8], length: usize) -> Option<Vec<u8>> {
        let mut data = match self.function.control(parse_setup(setup)?, &[]) {
            agent_hardware_usb::ControlReply::Data(d) => d,
            agent_hardware_usb::ControlReply::Ack => Vec::new(),
            agent_hardware_usb::ControlReply::Stall => return None,
        };
        data.truncate(length);
        Some(data)
    }

    /// A control transfer that writes `data`; `false` is a stall.
    #[wasm_bindgen(js_name = controlOut)]
    pub fn control_out(&self, setup: &[u8], data: &[u8]) -> bool {
        let Some(setup) = parse_setup(setup) else {
            return false;
        };
        !matches!(
            self.function.control(setup, data),
            agent_hardware_usb::ControlReply::Stall
        )
    }

    /// Whether `ep` (its number, without the direction bit) is one of the device's IN endpoints.
    #[wasm_bindgen(js_name = hasIn)]
    pub fn has_in(&self, ep: u32) -> bool {
        self.function.has_in(ep)
    }

    /// A bulk or interrupt IN transfer on endpoint `ep`: the device's data, or `undefined`
    /// while it has none (a real device NAKs; the caller asks again).
    #[wasm_bindgen(js_name = transferIn)]
    pub fn transfer_in(&self, ep: u32, length: usize) -> Option<Vec<u8>> {
        self.function.poll_in(ep, length)
    }

    /// A bulk or interrupt OUT transfer on endpoint `ep`; `false` stalls it.
    #[wasm_bindgen(js_name = transferOut)]
    pub fn transfer_out(&self, ep: u32, data: &[u8]) -> bool {
        self.function.has_out(ep) && self.function.bulk_out(ep, data)
    }

    /// Apply `event` (an `InputEvent` as JSON, as the daemon's protocol has it) to the
    /// device's state, send its HID reports, and return what kwinput delivers for it: a JSON
    /// array of `{ "op": "key" | "button" | "move" | "wheel" | "moveTo" | "tabletButton", ... }`.
    pub fn input(&mut self, event: &str) -> Result<String, JsError> {
        let event: InputEvent = serde_json::from_str(event)
            .map_err(|e| js_error(Error::invalid(format!("not an input event: {e}"))))?;
        Ok(Value::Array(self.apply(event)?).to_string())
    }

    /// Press `what`, as `press`, `hold` and `release` do: a key combo on a keyboard
    /// (`ctrl+s`: down in order, up in reverse), a button on a mouse or gamepad. `phase` is
    /// `press` (down and up), `hold` (down) or `release` (up). Returns kwinput's ops.
    pub fn press(&mut self, what: &str, phase: &str) -> Result<String, JsError> {
        let (down, up) = match phase {
            "press" => (true, true),
            "hold" => (true, false),
            "release" => (false, true),
            _ => return Err(js_error(Error::internal(format!("no phase '{phase}'")))),
        };
        let events: Vec<(InputEvent, InputEvent)> = match self.spec.kind {
            DeviceKind::Keyboard => parse_combo(what)
                .map_err(js_error)?
                .into_iter()
                .map(|key| {
                    (
                        InputEvent::Key { key, down: true },
                        InputEvent::Key { key, down: false },
                    )
                })
                .collect(),
            DeviceKind::Mouse => {
                let button = MouseButton::parse(what).map_err(js_error)?;
                vec![(
                    InputEvent::MouseButton { button, down: true },
                    InputEvent::MouseButton {
                        button,
                        down: false,
                    },
                )]
            }
            DeviceKind::Gamepad => {
                let button = GamepadButton::parse(what).map_err(js_error)?;
                vec![(
                    InputEvent::PadButton { button, down: true },
                    InputEvent::PadButton {
                        button,
                        down: false,
                    },
                )]
            }
            DeviceKind::Headset => {
                let button = HeadsetButton::parse(what).map_err(js_error)?;
                vec![(
                    InputEvent::HeadsetButton { button, down: true },
                    InputEvent::HeadsetButton {
                        button,
                        down: false,
                    },
                )]
            }
            DeviceKind::Camera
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
            | DeviceKind::Printer
            | DeviceKind::Midi
            | DeviceKind::Scanner
            | DeviceKind::Printer3d
            | DeviceKind::Network
            | DeviceKind::Bluetooth
            | DeviceKind::Ble => {
                return Err(js_error(Error::new(
                    ErrorCode::WrongKind,
                    format!("a {} has no keys or buttons", self.spec.kind.name()),
                )))
            }
        };
        let mut ops = Vec::new();
        if down {
            for (d, _) in &events {
                ops.extend(self.apply(*d)?);
            }
        }
        if up {
            for (_, u) in events.iter().rev() {
                ops.extend(self.apply(*u)?);
            }
        }
        Ok(Value::Array(ops).to_string())
    }

    /// Type `text` on a US layout, as `agent-hardware type` does: each character's strokes,
    /// with Shift and AltGr held around the keys that need them. Returns kwinput's ops.
    #[wasm_bindgen(js_name = typeText)]
    pub fn type_text(&mut self, text: &str) -> Result<String, JsError> {
        let strokes = Keymap::new(Layout::default())
            .text(text)
            .map_err(js_error)?;
        let mut ops = Vec::new();
        for stroke in strokes {
            let held = |state: &State, keys: &[Key]| matches!(state, State::Keyboard { held } if keys.iter().any(|k| held.contains(k)));
            // AltGr is the right Alt key on every layout here; either Shift does.
            let add_shift = stroke.shift && !held(&self.state, &[Key::LeftShift, Key::RightShift]);
            let add_altgr = stroke.altgr && !held(&self.state, &[Key::RightAlt]);
            for (add, key) in [(add_shift, Key::LeftShift), (add_altgr, Key::RightAlt)] {
                if add {
                    ops.extend(self.apply(InputEvent::Key { key, down: true })?);
                }
            }
            ops.extend(self.apply(InputEvent::Key {
                key: stroke.key,
                down: true,
            })?);
            ops.extend(self.apply(InputEvent::Key {
                key: stroke.key,
                down: false,
            })?);
            for (add, key) in [(add_altgr, Key::RightAlt), (add_shift, Key::LeftShift)] {
                if add {
                    ops.extend(self.apply(InputEvent::Key { key, down: false })?);
                }
            }
        }
        Ok(Value::Array(ops).to_string())
    }

    /// Put a GPS receiver at `points` (flat: lat, lon, lat, lon, ...), following the rest as
    /// a route at `speed` m/s (NaN: walking pace for a route, still for a place), as `position`
    /// does; no points is `--lost`.
    pub fn position(&mut self, points: &[f64], speed: f64) -> Result<(), JsError> {
        let State::Gps(now) = &self.state else {
            return Err(js_error(Error::new(
                ErrorCode::WrongKind,
                "position takes a GPS receiver",
            )));
        };
        let coords: Vec<[f64; 2]> = points.chunks_exact(2).map(|c| [c[0], c[1]]).collect();
        let next = match coords.first() {
            None => GpsState {
                fix: None,
                route: Vec::new(),
            },
            Some(&first) => {
                // A new place keeps the receiver's altitude and signal.
                let base = now.fix.unwrap_or_else(|| Fix::at(first));
                let speed = if speed.is_nan() {
                    if coords.len() > 1 {
                        1.4
                    } else {
                        0.0
                    }
                } else {
                    speed
                };
                let fix = Fix {
                    lat: first[0],
                    lon: first[1],
                    speed,
                    heading: None,
                    ..base
                };
                GpsState {
                    fix: Some(fix),
                    route: coords[1..].to_vec(),
                }
            }
        };
        next.validate().map_err(js_error)?;
        self.report(State::Gps(next))
    }

    /// The GPS receiver's sentences for this second (RMC, GGA, GSA, GSV, VTG), where it is
    /// along its route now; `undefined` for other kinds.
    pub fn nmea(&self) -> Option<String> {
        let UsbFunction::Gps(gps) = &self.usb else {
            return None;
        };
        Some(gps::sentences(gps.now().0.as_ref(), SystemTime::now()))
    }

    /// Set one sensor of a sensor hub (`accel`, `gyro`, `magnet`, `light`), as `sensor` does.
    pub fn sensor(&mut self, sensor: &str, values: Vec<String>) -> Result<(), JsError> {
        let State::Sensors(mut readings) = self.state else {
            return Err(js_error(Error::new(
                ErrorCode::WrongKind,
                "sensor takes a sensor hub",
            )));
        };
        readings
            .set(Sensor::parse(sensor).map_err(js_error)?, &values)
            .map_err(js_error)?;
        self.report(State::Sensors(readings))
    }

    /// Set a battery's charge and charger, as `battery` does.
    pub fn battery(&mut self, level: Option<f32>, plugged: Option<bool>) -> Result<(), JsError> {
        let State::Battery(now) = self.state else {
            return Err(js_error(Error::new(
                ErrorCode::WrongKind,
                "battery takes a battery",
            )));
        };
        self.report(State::Battery(
            now.with(level, plugged, None, None).map_err(js_error)?,
        ))
    }

    /// Bytes `offset..offset + length` of a storage device's medium (whole 512-byte blocks).
    #[wasm_bindgen(js_name = readMedium)]
    pub fn read_medium(&self, offset: f64, length: usize) -> Result<Vec<u8>, JsError> {
        let medium = self.medium.as_ref().ok_or_else(|| {
            js_error(Error::new(
                ErrorCode::WrongKind,
                "only storage has a medium",
            ))
        })?;
        let mut buf = vec![0; length];
        medium
            .read(offset as u64 / BLOCK_SIZE as u64, &mut buf)
            .map_err(|e| js_error(Error::from_io("the medium", &e)))?;
        Ok(buf)
    }

    /// Write `data` (whole 512-byte blocks) at `offset` of a storage device's medium.
    #[wasm_bindgen(js_name = writeMedium)]
    pub fn write_medium(&self, offset: f64, data: &[u8]) -> Result<(), JsError> {
        let medium = self.medium.as_ref().ok_or_else(|| {
            js_error(Error::new(
                ErrorCode::WrongKind,
                "only storage has a medium",
            ))
        })?;
        medium
            .write(offset as u64 / BLOCK_SIZE as u64, data)
            .map_err(|e| js_error(Error::from_io("the medium", &e)))
    }

    /// The medium's size in bytes; 0 for other kinds.
    #[wasm_bindgen(getter, js_name = mediumSize)]
    pub fn medium_size(&self) -> f64 {
        self.medium
            .as_ref()
            .map_or(0.0, |m| (m.block_count() * BLOCK_SIZE as u64) as f64)
    }

    /// What a device with its own clock does when it is due (a page has no threads): a GPS
    /// receiver writes its epoch, a sensor hub reports the sensors due, a printer ends a raw
    /// job whose bytes stopped, a 3D printer prints on and answers, a Bluetooth adapter ends an
    /// inquiry. Returns the
    /// milliseconds until it is due again, or `undefined` for a device without a clock.
    pub fn tick(&self) -> Option<u32> {
        match &self.usb {
            UsbFunction::Gps(gps) => {
                let now = SystemTime::now();
                gps.epoch(now);
                // Epochs come at the top of each second.
                let into = Duration::from_millis(
                    now.duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .subsec_millis()
                        .into(),
                );
                Some(gps::EPOCH.saturating_sub(into).as_millis() as u32)
            }
            UsbFunction::Sensors(hub) => Some(hub.tick().as_millis() as u32),
            // A raw job ends when its bytes stop coming; the printer looks four times a second.
            UsbFunction::Printer(printer) => {
                agent_hardware_usb::Function::tick(printer.as_ref());
                Some(250)
            }
            UsbFunction::Hid(_)
            | UsbFunction::Uvc(_)
            | UsbFunction::Uac(_)
            | UsbFunction::Speaker(_)
            | UsbFunction::Msc(_)
            | UsbFunction::Serial(_)
            | UsbFunction::Fido(_)
            | UsbFunction::Battery(_)
            | UsbFunction::Smartcard(_)
            | UsbFunction::Display(_)
            | UsbFunction::Pad(_)
            | UsbFunction::Headset(_)
            | UsbFunction::Midi(_) => None,
            // The guest has no cdc_ncm, so no frames cross the cable to come due later.
            UsbFunction::Network(_) => None,
            UsbFunction::Printer3d(printer) => {
                printer.tick();
                Some(10)
            }
            // An inquiry ends when its time is up.
            UsbFunction::Bluetooth(adapter) => {
                agent_hardware_usb::Function::tick(adapter.as_ref());
                Some(10)
            }
        }
    }

    /// The device as `get` shows it: its state and the USB function's details, as JSON.
    pub fn describe(&self) -> String {
        json!({
            "id": self.spec.id,
            "kind": self.spec.kind.name(),
            "name": self.spec.name,
            "state": self.state,
            "usb": self.usb.details(),
            "observed": self.usb.observed(),
        })
        .to_string()
    }
}

impl Device {
    /// Give the USB function the state the agent set, then keep it.
    fn report(&mut self, next: State) -> Result<(), JsError> {
        self.usb.report(&next).map_err(js_error)?;
        self.state = next;
        Ok(())
    }

    fn apply(&mut self, event: InputEvent) -> Result<Vec<Value>, JsError> {
        if !self.state.apply(&event).map_err(js_error)? {
            return Ok(Vec::new());
        }
        self.usb.send(&event, &self.state).map_err(js_error)?;
        Ok(kwinput(&event))
    }
}

/// A medium both the USB stick and the page's kwblk disk read and write.
struct Shared(Arc<MemStore>);

impl BlockStore for Shared {
    fn block_count(&self) -> u64 {
        self.0.block_count()
    }

    fn read(&self, lba: u64, buf: &mut [u8]) -> std::io::Result<()> {
        self.0.read(lba, buf)
    }

    fn write(&self, lba: u64, data: &[u8]) -> std::io::Result<()> {
        self.0.write(lba, data)
    }
}

fn parse_setup(b: &[u8]) -> Option<Setup> {
    Some(Setup::parse(b.try_into().ok()?))
}

/// What kwinput delivers for `event`. Its keyboard takes Linux key codes and its mouse
/// relative motion and a wheel; its tablet (absolute pointer, 0..1 of the screen) stands in
/// for touch and pen, as one contact with BTN_LEFT down while it touches. It has no gamepad.
fn kwinput(event: &InputEvent) -> Vec<Value> {
    match *event {
        InputEvent::Key { key, down } => {
            vec![json!({ "op": "key", "code": key_code(key), "down": down })]
        }
        InputEvent::MouseButton { button, down } => {
            vec![json!({ "op": "button", "code": button_code(button), "down": down })]
        }
        InputEvent::MouseMove { dx, dy } => vec![json!({ "op": "move", "dx": dx, "dy": dy })],
        InputEvent::MouseMoveTo { at } => vec![json!({ "op": "moveTo", "x": at[0], "y": at[1] })],
        // REL_WHEEL +1 is away from the user (up); agents say +dy = down. kwinput has no
        // horizontal wheel, so dx goes nowhere.
        InputEvent::MouseWheel { dy, .. } => {
            if dy == 0 {
                return Vec::new();
            }
            vec![json!({ "op": "wheel", "clicks": -dy })]
        }
        InputEvent::Touch { points } => match points.iter().flatten().next() {
            Some(p) => vec![
                json!({ "op": "moveTo", "x": p[0], "y": p[1] }),
                json!({ "op": "tabletButton", "code": BTN_LEFT, "down": true }),
            ],
            None => vec![json!({ "op": "tabletButton", "code": BTN_LEFT, "down": false })],
        },
        InputEvent::Pen(pen) => match pen.at {
            Some(p) => vec![
                json!({ "op": "moveTo", "x": p[0], "y": p[1] }),
                json!({ "op": "tabletButton", "code": BTN_LEFT, "down": pen.touching }),
            ],
            None => vec![json!({ "op": "tabletButton", "code": BTN_LEFT, "down": false })],
        },
        // kwinput has no gamepad, and no telephony keys for a headset.
        InputEvent::PadButton { .. }
        | InputEvent::Stick { .. }
        | InputEvent::Trigger { .. }
        | InputEvent::Motion(_)
        | InputEvent::HeadsetButton { .. } => Vec::new(),
    }
}

/// linux/input-event-codes.h.
const BTN_LEFT: u16 = 0x110;

fn button_code(b: MouseButton) -> u16 {
    match b {
        MouseButton::Left => BTN_LEFT,
        MouseButton::Right => 0x111,
        MouseButton::Middle => 0x112,
        MouseButton::Back => 0x113,
        MouseButton::Forward => 0x114,
    }
}

/// The Linux key code (linux/input-event-codes.h) of `key`, as the uinput backend maps it.
fn key_code(key: Key) -> u16 {
    use Key::*;
    match key {
        Escape => 1,
        D1 => 2,
        D2 => 3,
        D3 => 4,
        D4 => 5,
        D5 => 6,
        D6 => 7,
        D7 => 8,
        D8 => 9,
        D9 => 10,
        D0 => 11,
        Minus => 12,
        Equal => 13,
        Backspace => 14,
        Tab => 15,
        Q => 16,
        W => 17,
        E => 18,
        R => 19,
        T => 20,
        Y => 21,
        U => 22,
        I => 23,
        O => 24,
        P => 25,
        LeftBracket => 26,
        RightBracket => 27,
        Enter => 28,
        LeftCtrl => 29,
        A => 30,
        S => 31,
        D => 32,
        F => 33,
        G => 34,
        H => 35,
        J => 36,
        K => 37,
        L => 38,
        Semicolon => 39,
        Apostrophe => 40,
        Grave => 41,
        LeftShift => 42,
        Backslash => 43,
        Z => 44,
        X => 45,
        C => 46,
        V => 47,
        B => 48,
        N => 49,
        M => 50,
        Comma => 51,
        Period => 52,
        Slash => 53,
        RightShift => 54,
        LeftAlt => 56,
        Space => 57,
        CapsLock => 58,
        F1 => 59,
        F2 => 60,
        F3 => 61,
        F4 => 62,
        F5 => 63,
        F6 => 64,
        F7 => 65,
        F8 => 66,
        F9 => 67,
        F10 => 68,
        NumLock => 69,
        ScrollLock => 70,
        Iso102 => 86,
        F11 => 87,
        F12 => 88,
        RightCtrl => 97,
        PrintScreen => 99,
        RightAlt => 100,
        Home => 102,
        Up => 103,
        PageUp => 104,
        Left => 105,
        Right => 106,
        End => 107,
        Down => 108,
        PageDown => 109,
        Insert => 110,
        Delete => 111,
        Pause => 119,
        LeftMeta => 125,
        RightMeta => 126,
        Menu => 127,
        F13 => 183,
        F14 => 184,
        F15 => 185,
        F16 => 186,
        F17 => 187,
        F18 => 188,
        F19 => 189,
        F20 => 190,
        F21 => 191,
        F22 => 192,
        F23 => 193,
        F24 => 194,
    }
}

/// Frame `n` of the camera source `source` (`bars`, `color:<css color>`), YUYV 4:2:2,
/// `width` by `height`, as the camera streams it.
#[wasm_bindgen(js_name = cameraFrame)]
pub fn camera_frame(source: &str, width: u16, height: u16, n: u32) -> Result<Vec<u8>, JsError> {
    let pattern = Pattern::parse(source)
        .ok_or_else(|| {
            js_error(Error::invalid(format!(
                "'{source}' is not a built-in pattern (bars, color:<color>)"
            )))
        })?
        .map_err(js_error)?;
    let format = VideoFormat {
        width,
        height,
        ..VideoFormat::default()
    };
    Ok(pattern.render(format, n.into()))
}

/// What the microphone hears: one of the built-in sounds (`silence`, `tone`, `tone:<hz>`,
/// `noise`).
#[wasm_bindgen]
pub struct Microphone(Player);

#[wasm_bindgen]
impl Microphone {
    #[wasm_bindgen(constructor)]
    pub fn new(sound: &str) -> Result<Microphone, JsError> {
        let mut player = Player::default();
        player.play(parse_sound(sound)?);
        Ok(Microphone(player))
    }

    pub fn play(&mut self, sound: &str) -> Result<(), JsError> {
        self.0.play(parse_sound(sound)?);
        Ok(())
    }

    #[wasm_bindgen(getter)]
    pub fn sound(&self) -> String {
        self.0.sound().name()
    }

    /// Fill `out` with mono samples in -1..1 at `rate` Hz. The sounds are made at 48 kHz; a
    /// host asking another rate gets them resampled to the nearest sample.
    pub fn fill(&mut self, out: &mut [f32], rate: u32) {
        let made = (out.len() as u64 * u64::from(SAMPLE_RATE) / u64::from(rate.max(1))) as usize;
        let mut samples = vec![0i16; made.max(1)];
        self.0.fill(&mut samples);
        let len = out.len().max(1);
        for (i, s) in out.iter_mut().enumerate() {
            let at = (i * samples.len() / len).min(samples.len() - 1);
            *s = f32::from(samples[at]) / 32768.0;
        }
    }
}

fn parse_sound(sound: &str) -> Result<Sound, JsError> {
    Sound::parse(sound)
        .ok_or_else(|| {
            js_error(Error::invalid(format!(
                "'{sound}' is not a built-in sound (silence, tone, tone:<hz>, noise)"
            )))
        })?
        .map_err(js_error)
}
