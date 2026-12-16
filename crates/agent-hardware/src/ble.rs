//! A BLE peripheral: no backend makes it, because it is not attached to the computer. It is on
//! the air, in range of one of the session's Bluetooth adapters, whose controller reports it to
//! the host's scans. Unplugging it takes it out of range. A keyboard or mouse plugged `--via
//! bluetooth` is one with the HID service, whose input reports are the USB device's.

use agent_hardware_core::{
    AudioSink, BleCommand, ClassicPeripheral, Device, DeviceKind, EarbudsSpec, Error, ErrorCode,
    GattSpec, HidProfile, HidRole, Inbox, InputEvent, LineEvent, ModemLines, Peripheral, Player,
    PlugSpec, Radio, Recording, Result, SerialPort, Sound, State, Tape, PRESETS, SPEAKER_CHANNELS,
};
use agent_hardware_usb::hid;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex, MutexGuard};

/// The preset a peripheral gets without `--gatt`.
pub const DEFAULT_GATT: &str = "heart-rate";

pub struct BleDevice {
    id: String,
    /// `Ble`, or the keyboard or mouse it is.
    kind: DeviceKind,
    radio: Arc<dyn Radio>,
    details: Value,
}

impl BleDevice {
    /// Put `peripheral` in range of `radio`, the radio of adapter `adapter`.
    pub fn plug(
        id: &str,
        kind: DeviceKind,
        adapter: &str,
        radio: Arc<dyn Radio>,
        peripheral: Peripheral,
    ) -> Result<Self> {
        let mut details = peripheral.details();
        details["adapter"] = json!(adapter);
        radio.add(id, peripheral)?;
        Ok(BleDevice {
            id: id.to_string(),
            kind,
            radio,
            details,
        })
    }
}

/// The HID peripheral a keyboard or mouse plugged `--via bluetooth` is: the USB device's report
/// map, idle report and ids, in the HID service.
pub fn hid(spec: &PlugSpec) -> GattSpec {
    let (role, report_map) = match spec.kind {
        DeviceKind::Mouse if spec.absolute => {
            (HidRole::Mouse, hid::ABSOLUTE_MOUSE_REPORT_DESCRIPTOR)
        }
        DeviceKind::Mouse => (HidRole::Mouse, hid::MOUSE_REPORT_DESCRIPTOR),
        _ => (HidRole::Keyboard, hid::KEYBOARD_REPORT_DESCRIPTOR),
    };
    let idle = State::plugged(spec.kind, false)
        .map(|s| hid::report(&s))
        .unwrap_or_default();
    let profile = HidProfile {
        role,
        report_map: report_map.to_vec(),
        idle_report: idle,
        vendor_id: spec.vendor_id,
        product_id: spec.product_id,
        version: 0x0100,
    };
    GattSpec::hid(&profile, &spec.name)
}

impl Device for BleDevice {
    fn send(&self, event: &InputEvent, state: &State) -> Result<()> {
        if self.kind == DeviceKind::Ble {
            return Err(Error::internal("a BLE peripheral takes no input events"));
        }
        for report in hid::event_reports(event, state)? {
            let result = self.radio.input_report(&self.id, &report)?;
            if result["sent"].is_null() {
                let why = result["why"].as_str().unwrap_or("the host did not take it");
                return Err(Error::new(ErrorCode::NotConnected, format!("{} sent nothing: {why}", self.id))
                    .with_fix(format!("have the host connect and pair, as bluetoothctl's pair {} does, then wait for observed.subscribed", self.details["address"].as_str().unwrap_or("<address>"))));
            }
        }
        Ok(())
    }

    fn details(&self) -> Value {
        self.details.clone()
    }

    fn observed(&self) -> Value {
        let mut o = self.radio.observed(&self.id).unwrap_or(Value::Null);
        // A keyboard's LEDs, as a USB keyboard's observed has them. The report is one byte, but
        // BlueZ writes what the kernel gives it, and a write to the hidraw node of a keyboard
        // without report IDs keeps its leading ID byte 0: the LEDs are the last byte either way.
        let leds = o["output_report"]
            .as_str()
            .and_then(|h| u8::from_str_radix(h.get(h.len().checked_sub(2)?..)?, 16).ok());
        if let (DeviceKind::Keyboard, Some(leds)) = (self.kind, leds) {
            o["leds"] = hid::keyboard_leds(leds);
        }
        o
    }

    fn ble(&self, command: &BleCommand) -> Result<Value> {
        self.radio.command(&self.id, command)
    }

    fn unplug(&self) -> Result<()> {
        self.radio.remove(&self.id);
        Ok(())
    }
}

/// A serial port plugged `--via bluetooth`: a Classic peripheral with the Serial Port Profile.
/// The host's data lands in its inbox, which the peripheral fills under the adapter's lock.
pub struct ClassicSerial {
    id: String,
    radio: Arc<dyn Radio>,
    inbox: Arc<Mutex<Inbox>>,
    details: Value,
}

impl ClassicSerial {
    /// Put a serial port named `name` in range of `radio`, the radio of adapter `adapter`.
    pub fn plug(
        id: &str,
        name: &str,
        serial: &str,
        io: agent_hardware_core::Io,
        adapter: &str,
        radio: Arc<dyn Radio>,
    ) -> Result<Self> {
        let inbox = Arc::new(Mutex::new(Inbox::default()));
        let peripheral = ClassicPeripheral::serial_port(name, serial, io, inbox.clone());
        let mut details = peripheral.details();
        details["adapter"] = json!(adapter);
        radio.add_classic(id, peripheral)?;
        Ok(ClassicSerial {
            id: id.to_string(),
            radio,
            inbox,
            details,
        })
    }
}

impl Device for ClassicSerial {
    fn send(&self, _event: &InputEvent, _state: &State) -> Result<()> {
        Err(Error::internal("a serial port takes no input events"))
    }

    fn details(&self) -> Value {
        self.details.clone()
    }

    fn observed(&self) -> Value {
        let mut o = self.radio.observed(&self.id).unwrap_or(Value::Null);
        let inbox = self.inbox();
        o["received"] = json!(inbox.received());
        o["unread"] = json!(inbox.len());
        o
    }

    fn serial(&self) -> Option<&dyn SerialPort> {
        Some(self)
    }

    fn ble(&self, command: &BleCommand) -> Result<Value> {
        self.radio.command(&self.id, command)
    }

    fn unplug(&self) -> Result<()> {
        self.radio.remove(&self.id);
        Ok(())
    }
}

impl SerialPort for ClassicSerial {
    fn send(&self, data: &[u8]) {
        self.radio.serial_send(&self.id, data);
    }

    fn inbox(&self) -> MutexGuard<'_, Inbox> {
        self.inbox.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn signal(&self, lines: ModemLines, events: &[LineEvent]) -> Result<()> {
        self.radio.serial_signal(&self.id, lines, events);
        Ok(())
    }
}

/// A headset plugged `--via bluetooth`: Classic earbuds, an A2DP sink with AVRCP and a
/// hands-free unit. What the host plays, and a call's voice, go onto the tape, and a call
/// hears the microphone's sound, both under the adapter's lock.
pub struct Earbuds {
    id: String,
    radio: Arc<dyn Radio>,
    tape: Arc<Mutex<Tape>>,
    microphone: Arc<Mutex<Player>>,
    /// The battery and wear the peripheral last had.
    told: Mutex<EarbudsSpec>,
    details: Value,
}

impl Earbuds {
    /// Put earbuds named `name` in range of `radio`, the radio of adapter `adapter`, with
    /// what `spec` gives them.
    pub fn plug(
        id: &str,
        name: &str,
        serial: &str,
        io: agent_hardware_core::Io,
        spec: EarbudsSpec,
        adapter: &str,
        radio: Arc<dyn Radio>,
    ) -> Result<Self> {
        let tape = Arc::new(Mutex::new(Tape::default()));
        let microphone = Arc::new(Mutex::new(Player::default()));
        let peripheral =
            ClassicPeripheral::earbuds(name, serial, io, tape.clone(), microphone.clone(), spec);
        let mut details = peripheral.details();
        details["adapter"] = json!(adapter);
        radio.add_classic(id, peripheral)?;
        Ok(Earbuds {
            id: id.to_string(),
            radio,
            tape,
            microphone,
            told: Mutex::new(spec),
            details,
        })
    }

    fn tape(&self) -> MutexGuard<'_, Tape> {
        self.tape.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Device for Earbuds {
    fn send(&self, event: &InputEvent, _state: &State) -> Result<()> {
        let InputEvent::HeadsetButton { button, down } = event else {
            return Err(Error::new(
                ErrorCode::WrongKind,
                "earbuds take headset buttons",
            ));
        };
        self.radio
            .headset_button(&self.id, *button, *down)
            .map(|_| ())
    }

    fn details(&self) -> Value {
        self.details.clone()
    }

    fn observed(&self) -> Value {
        let mut o = self.radio.observed(&self.id).unwrap_or(Value::Null);
        o["recording"] = json!(self.tape().recording().is_some());
        o
    }

    fn recorder(&self) -> Option<&dyn agent_hardware_core::Recorder> {
        Some(self)
    }

    fn audio(&self) -> Option<&dyn AudioSink> {
        Some(self)
    }

    /// The battery changed, or the earbuds moved: they tell the host what is new to it.
    fn report(&self, state: &State) -> Result<()> {
        let mut told = self.told.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(battery) = state.battery().filter(|b| told.battery != Some(*b)) {
            self.radio.headset_battery(&self.id, battery)?;
            told.battery = Some(battery);
        }
        if let Some(wear) = state.wear().filter(|w| told.wear != Some(*w)) {
            self.radio.headset_wear(&self.id, wear)?;
            told.wear = Some(wear);
        }
        Ok(())
    }

    fn ble(&self, command: &BleCommand) -> Result<Value> {
        self.radio.command(&self.id, command)
    }

    fn unplug(&self) -> Result<()> {
        self.radio.remove(&self.id);
        Ok(())
    }
}

/// The microphone a call hears.
impl AudioSink for Earbuds {
    fn play(&self, sound: Sound) {
        self.microphone
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .play(sound);
    }
}

impl agent_hardware_core::Recorder for Earbuds {
    fn start(&self) {
        self.tape().start(SPEAKER_CHANNELS);
    }

    fn stop(&self) -> Option<Recording> {
        self.tape().stop()
    }
}

/// The GATT definition `--gatt` names: a preset, or an absolute path to a JSON file.
pub async fn gatt(choice: Option<String>) -> Result<GattSpec> {
    let choice = choice.unwrap_or_else(|| DEFAULT_GATT.to_string());
    if let Some(spec) = GattSpec::preset(&choice) {
        return Ok(spec);
    }
    let path = std::path::PathBuf::from(&choice);
    if !path.is_absolute() {
        return Err(Error::invalid(format!(
            "'{choice}' is not a preset ({}) or a path to a JSON file",
            PRESETS.join(", ")
        )));
    }
    if !path.is_file() {
        return Err(Error::invalid(format!("no file at {}", path.display())));
    }
    let read = path.clone();
    let text = tokio::task::spawn_blocking(move || std::fs::read_to_string(&read))
        .await
        .map_err(|e| Error::internal(format!("read task failed: {e}")))?
        .map_err(|e| Error::from_io(&format!("reading {}", path.display()), &e))?;
    GattSpec::parse(&text, &path.display().to_string())
}
