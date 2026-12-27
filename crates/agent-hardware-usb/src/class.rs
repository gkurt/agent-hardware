//! One USB class function per device kind, whatever carries it to a host: the kernel's USB/IP
//! client (vhci-hcd) or a VM's USB redirection. Both transports serve the same
//! [`UsbFunction`], so a device behaves the same on the host and in a guest.

use crate::descriptors::Identity;
use crate::{
    hid, BatteryDevice, CardReader, CdcAcm, Controller, FidoKey, FileStore, Function, GipPad,
    GpsDevice, GudDisplay, HidDevice, MscDevice, PlayStationPad, SensorHub, Sony, Speed,
    SteamController, Switch2Pro, SwitchPro, UacDevice, UacHeadset, UacSpeaker, UsbBluetooth,
    UsbMidi, UsbNcm, UsbPrinter, UsbPrinter3d, UvcDevice, XboxBluetoothPad, XboxPad,
};
use agent_hardware_core::{
    AudioSink, DeviceKind, Error, ErrorCode, GamepadModel, InputEvent, MidiPort, Monitor,
    NetworkPort, PadBattery, PlugSpec, Printer, Printer3d, Radio, Recorder, Result, Scanner,
    SecurityKey, SerialPort, State, VideoSink,
};
use serde_json::{json, Value};
use std::sync::Arc;

/// The class function behind a device.
#[derive(Clone)]
pub enum UsbFunction {
    Hid(Arc<HidDevice>),
    Uvc(Arc<UvcDevice>),
    Uac(Arc<UacDevice>),
    Speaker(Arc<UacSpeaker>),
    Msc(Arc<MscDevice>),
    Serial(Arc<CdcAcm>),
    Fido(Arc<FidoKey>),
    Gps(Arc<GpsDevice>),
    Sensors(Arc<SensorHub>),
    Battery(Arc<BatteryDevice>),
    Smartcard(Arc<CardReader>),
    Display(Arc<GudDisplay>),
    /// A game controller speaking its own protocol (`plug gamepad --model`): an Xbox pad,
    /// a PlayStation pad or a Switch Pro Controller.
    Pad(Arc<dyn Controller>),
    Printer(Arc<UsbPrinter>),
    Headset(Arc<UacHeadset>),
    Midi(Arc<UsbMidi>),
    Network(Arc<UsbNcm>),
    Bluetooth(Arc<UsbBluetooth>),
    Printer3d(Arc<UsbPrinter3d>),
}

/// The iProduct string. Linux names a HID device "<iManufacturer> <iProduct>", so a HID
/// device's product drops the "agent-hardware " the manufacturer already says. Video and
/// audio devices are named from iProduct alone, by Windows (the camera's and the audio
/// endpoint's names) and by Linux (uvcvideo, snd-usb-audio), so theirs keeps it: without
/// it Chrome lists a plain "Camera (1209:0004)" and "Microphone (Microphone)".
fn product_string(spec: &PlugSpec) -> String {
    let short = || {
        spec.name
            .strip_prefix("agent-hardware ")
            .unwrap_or(&spec.name)
            .to_string()
    };
    match spec.kind {
        // snd-usb-audio names a MIDI device's card and ports, and Windows its MIDI ports, from
        // iProduct alone too.
        DeviceKind::Camera | DeviceKind::Microphone | DeviceKind::Speaker | DeviceKind::Headset | DeviceKind::Midi => spec.name.clone(),
        DeviceKind::Keyboard
        | DeviceKind::Mouse
        | DeviceKind::Gamepad
        | DeviceKind::Touchscreen
        | DeviceKind::Pen
        | DeviceKind::SecurityKey
        | DeviceKind::Sensors
        | DeviceKind::Battery
        | DeviceKind::Storage
        | DeviceKind::Serial
        | DeviceKind::Gps
        | DeviceKind::Smartcard
        | DeviceKind::Display
        | DeviceKind::Printer
        | DeviceKind::Scanner
        | DeviceKind::Printer3d
        // Windows describes a network adapter as "<iManufacturer> <iProduct>" too.
        | DeviceKind::Network
        | DeviceKind::Bluetooth
        | DeviceKind::Ble => short(),
    }
}

/// The ids and strings `spec`'s device reports in its descriptors.
pub fn identity(spec: &PlugSpec) -> Identity {
    Identity {
        vendor_id: spec.vendor_id,
        product_id: spec.product_id,
        bcd_device: 0x0100,
        manufacturer: "agent-hardware".into(),
        product: product_string(spec),
        serial: spec.serial.clone(),
    }
}

impl UsbFunction {
    /// The function for `spec`, and the bus speed it needs.
    pub fn new(spec: &PlugSpec) -> Result<(UsbFunction, Speed)> {
        let identity = identity(spec);
        if spec.battery && !spec.kind.carries_battery() {
            return Err(Error::invalid(format!(
                "a {} has no battery of its own",
                spec.kind.name()
            )));
        }
        // A pad at rest as plugged, which refuses a battery its model has no way to report.
        let pad = State::gamepad(spec.model, spec.battery)?;
        let battery = match spec.model.battery() {
            PadBattery::Optional => pad.battery(),
            PadBattery::Native | PadBattery::None(_) => None,
        };
        Ok(match spec.kind {
            // Full speed, as each controller is: a report each 4 to 8 ms poll.
            DeviceKind::Gamepad if !spec.model.is_generic() => {
                let pad: Arc<dyn Controller> = match spec.model {
                    GamepadModel::Xbox360 => XboxPad::new(identity),
                    GamepadModel::XboxSeries | GamepadModel::XboxElite2 => {
                        GipPad::new(spec.model, identity, &pad)
                    }
                    GamepadModel::DualSense => PlayStationPad::new(Sony::DualSense, identity, &pad),
                    GamepadModel::DualSenseEdge => {
                        PlayStationPad::new(Sony::DualSenseEdge, identity, &pad)
                    }
                    GamepadModel::DualShock4 => {
                        PlayStationPad::new(Sony::DualShock4, identity, &pad)
                    }
                    GamepadModel::SwitchPro => SwitchPro::new(identity, &pad),
                    GamepadModel::Switch2Pro => Switch2Pro::new(identity, &pad),
                    GamepadModel::SteamController => SteamController::new(identity, &pad),
                    GamepadModel::Generic => {
                        return Err(Error::internal("the generic gamepad is HID"))
                    }
                };
                (UsbFunction::Pad(pad), Speed::Full)
            }
            DeviceKind::Mouse if spec.absolute => (
                UsbFunction::Hid(HidDevice::absolute_mouse(identity)),
                Speed::Full,
            ),
            DeviceKind::Keyboard
            | DeviceKind::Mouse
            | DeviceKind::Gamepad
            | DeviceKind::Touchscreen
            | DeviceKind::Pen => {
                let hid = HidDevice::new(spec.kind, identity, battery)
                    .ok_or_else(|| Error::internal("not a HID kind"))?;
                (UsbFunction::Hid(hid), Speed::Full)
            }
            // Uncompressed video needs USB 2.0 high speed: 640x480 YUY2 at 30 fps is 18 MB/s.
            DeviceKind::Camera => (
                UsbFunction::Uvc(UvcDevice::new(identity, spec.video)),
                Speed::High,
            ),
            // 48 kHz mono 16-bit is 96 bytes a millisecond: full speed, one packet a frame.
            DeviceKind::Microphone => (UsbFunction::Uac(UacDevice::new(identity)), Speed::Full),
            // 48 kHz stereo 16-bit is 192 bytes a millisecond: full speed too.
            DeviceKind::Speaker => (UsbFunction::Speaker(UacSpeaker::new(identity)), Speed::Full),
            // High speed: 512-byte bulk packets, and a stick's usual 30+ MB/s.
            DeviceKind::Storage => {
                let disk = spec
                    .disk
                    .as_ref()
                    .ok_or_else(|| Error::internal("a storage device needs a disk image"))?;
                let store = FileStore::open(&disk.path, disk.read_only)
                    .map_err(|e| Error::from_io(&format!("opening {}", disk.path.display()), &e))?;
                (
                    UsbFunction::Msc(MscDevice::new(identity, Box::new(store), disk.read_only)),
                    Speed::High,
                )
            }
            // Full speed: 64-byte packets carry about 1 MB/s, far past any baud rate.
            DeviceKind::Serial => (UsbFunction::Serial(CdcAcm::new(identity)), Speed::Full),
            // Security keys are full speed: 64-byte reports, a few a second.
            DeviceKind::SecurityKey => (
                UsbFunction::Fido(FidoKey::new(
                    identity,
                    spec.key.presence,
                    spec.key.pin.as_deref(),
                )),
                Speed::Full,
            ),
            // A receiver's few hundred bytes a second, and a few reports a second from the
            // sensors and the battery: full speed, like the parts they stand in for.
            DeviceKind::Gps => (UsbFunction::Gps(GpsDevice::new(identity)), Speed::Full),
            DeviceKind::Sensors => (UsbFunction::Sensors(SensorHub::new(identity)), Speed::Full),
            DeviceKind::Battery => (
                UsbFunction::Battery(BatteryDevice::new(identity)),
                Speed::Full,
            ),
            DeviceKind::Smartcard => (
                UsbFunction::Smartcard(CardReader::new(identity, &spec.card)?),
                Speed::Full,
            ),
            // High speed: a full 1920x1080 XRGB8888 frame is 8 MB, which 480 Mbit/s moves in
            // about a fifth of a second, and compositors send only what changed.
            DeviceKind::Display => (
                UsbFunction::Display(GudDisplay::new(identity, spec.display)),
                Speed::High,
            ),
            // Both streams and the call controls are about 300 bytes a millisecond: full
            // speed, as USB headsets are.
            DeviceKind::Headset => (
                UsbFunction::Headset(UacHeadset::new(identity, battery)),
                Speed::Full,
            ),
            // High speed: 512-byte bulk packets, so a raster page of a few megabytes moves in
            // a moment, and a scanned one back.
            DeviceKind::Printer => (
                UsbFunction::Printer(UsbPrinter::new(identity, spec.scanner)),
                Speed::High,
            ),
            // A scanner is the same Printer Class device with eSCL alone on its IPP-USB
            // interfaces, as IPP-USB scanners are.
            DeviceKind::Scanner => (
                UsbFunction::Printer(UsbPrinter::scanner(identity)),
                Speed::High,
            ),
            // Full speed, as USB MIDI devices are: 64-byte packets of 16 events each
            // millisecond is far past MIDI's 3125 bytes a second.
            DeviceKind::Midi => (
                UsbFunction::Midi(UsbMidi::new(identity, spec.ports)?),
                Speed::Full,
            ),
            // High speed: 512-byte bulk packets, as USB 2.0 Ethernet adapters are.
            DeviceKind::Network => (
                UsbFunction::Network(UsbNcm::new(identity, &spec.network, &spec.serial)),
                Speed::High,
            ),
            // Full speed, as USB Bluetooth adapters are: their radio is slower than the bus.
            DeviceKind::Bluetooth => (
                UsbFunction::Bluetooth(UsbBluetooth::new(identity, &spec.name)),
                Speed::Full,
            ),
            // Full speed, as the microcontrollers on printers' boards are.
            DeviceKind::Printer3d => (
                UsbFunction::Printer3d(UsbPrinter3d::new(identity, &spec.name)?),
                Speed::Full,
            ),
            DeviceKind::Ble => {
                return Err(Error::internal(
                    "a BLE peripheral is on the air, in range of an adapter, not a USB device",
                ))
            }
        })
    }

    /// The function for `spec` as one HID interface and nothing else, for a transport that
    /// carries only that (macOS's IOHIDUserDevice). The Xbox Series and Elite 2 pads are their
    /// Bluetooth HID form ([`crate::xbox_bluetooth`]), with its ids unless `spec` names others;
    /// the pads with no HID form are refused.
    pub fn hid_only(spec: &PlugSpec) -> Result<UsbFunction> {
        if spec.kind != DeviceKind::Gamepad {
            return Ok(Self::new(spec)?.0);
        }
        match spec.model {
            GamepadModel::XboxSeries | GamepadModel::XboxElite2 => {
                let mut identity = identity(spec);
                if spec.model.ids() == Some((spec.vendor_id, spec.product_id)) {
                    (identity.vendor_id, identity.product_id) = crate::xbox_bluetooth::ids(spec.model).ok_or_else(|| Error::internal("no Bluetooth ids"))?;
                }
                let rest = State::gamepad(spec.model, spec.battery)?;
                let pad = XboxBluetoothPad::new(spec.model, identity, &rest).ok_or_else(|| Error::internal("no Bluetooth HID form"))?;
                Ok(UsbFunction::Pad(pad))
            }
            // XInput's protocol has no HID form: the 360 pad was never a Bluetooth one.
            GamepadModel::Xbox360 => Err(Error::new(
                ErrorCode::Unsupported,
                "an xbox360 controller is no HID device, wired or not, and this backend makes only HID ones: plug it into a VM",
            )),
            GamepadModel::Switch2Pro => Err(Error::new(
                ErrorCode::Unsupported,
                "a Switch 2 Pro Controller takes its driver's commands on a second USB interface, and this backend makes only the HID one: plug it into a VM",
            )),
            GamepadModel::Generic | GamepadModel::DualSense | GamepadModel::DualSenseEdge | GamepadModel::DualShock4 | GamepadModel::SwitchPro | GamepadModel::SteamController => Ok(Self::new(spec)?.0),
        }
    }

    /// Whether the host has selected the device's configuration.
    pub fn configured(&self) -> bool {
        match self {
            UsbFunction::Hid(h) => h.host_view().configured,
            UsbFunction::Uvc(u) => u.view().configured,
            UsbFunction::Uac(a) => a.view().configured,
            UsbFunction::Speaker(s) => s.view().configured,
            UsbFunction::Msc(m) => m.view().configured,
            UsbFunction::Serial(s) => s.view().configured,
            UsbFunction::Fido(k) => k.configured(),
            UsbFunction::Gps(g) => g.port().view().configured,
            UsbFunction::Sensors(s) => s.configured(),
            UsbFunction::Battery(b) => b.configured(),
            UsbFunction::Smartcard(c) => c.configured(),
            UsbFunction::Display(d) => d.configured(),
            UsbFunction::Pad(p) => p.configured(),
            UsbFunction::Printer(p) => p.configured(),
            UsbFunction::Headset(h) => h.view().configured,
            UsbFunction::Midi(m) => m.view().configured,
            UsbFunction::Network(n) => n.configured(),
            UsbFunction::Bluetooth(b) => b.configured(),
            UsbFunction::Printer3d(p) => p.port().view().configured,
        }
    }

    pub fn identity(&self) -> &Identity {
        match self {
            UsbFunction::Hid(h) => h.identity(),
            UsbFunction::Uvc(u) => u.identity(),
            UsbFunction::Uac(a) => a.identity(),
            UsbFunction::Speaker(s) => s.identity(),
            UsbFunction::Msc(m) => m.identity(),
            UsbFunction::Serial(s) => s.identity(),
            UsbFunction::Fido(k) => k.identity(),
            UsbFunction::Gps(g) => g.identity(),
            UsbFunction::Sensors(s) => s.identity(),
            UsbFunction::Battery(b) => b.identity(),
            UsbFunction::Smartcard(c) => c.identity(),
            UsbFunction::Display(d) => d.identity(),
            UsbFunction::Pad(p) => p.identity(),
            UsbFunction::Printer(p) => p.identity(),
            UsbFunction::Headset(h) => h.identity(),
            UsbFunction::Midi(m) => m.identity(),
            UsbFunction::Network(n) => n.identity(),
            UsbFunction::Bluetooth(b) => b.identity(),
            UsbFunction::Printer3d(p) => p.identity(),
        }
    }

    /// The function as a transport serves it.
    pub fn function(&self) -> Arc<dyn Function> {
        match self {
            UsbFunction::Hid(h) => h.clone(),
            UsbFunction::Uvc(u) => u.clone(),
            UsbFunction::Uac(a) => a.clone(),
            UsbFunction::Speaker(s) => s.clone(),
            UsbFunction::Msc(m) => m.clone(),
            UsbFunction::Serial(s) => s.clone(),
            UsbFunction::Fido(k) => k.clone(),
            UsbFunction::Gps(g) => g.port().clone(),
            UsbFunction::Sensors(s) => s.clone(),
            UsbFunction::Battery(b) => b.clone(),
            UsbFunction::Smartcard(c) => c.clone(),
            UsbFunction::Display(d) => d.clone(),
            UsbFunction::Pad(p) => p.clone().function(),
            UsbFunction::Printer(p) => p.clone(),
            UsbFunction::Headset(h) => h.clone(),
            UsbFunction::Midi(m) => m.clone(),
            UsbFunction::Network(n) => n.clone(),
            UsbFunction::Bluetooth(b) => b.clone(),
            UsbFunction::Printer3d(p) => p.port().clone(),
        }
    }

    /// Render one input event as HID reports. `state` already includes it.
    pub fn send(&self, event: &InputEvent, state: &State) -> Result<()> {
        if let UsbFunction::Pad(pad) = self {
            // One report carries the whole pad, so every event sends the state it led to.
            pad.push(state);
            return Ok(());
        }
        if let UsbFunction::Headset(headset) = self {
            let (InputEvent::HeadsetButton { button, down }, State::Headset { held, .. }) =
                (event, state)
            else {
                return Err(Error::new(
                    ErrorCode::WrongKind,
                    "a headset takes headset buttons",
                ));
            };
            headset.push_button(*button, *down, held);
            return Ok(());
        }
        let UsbFunction::Hid(hid) = self else {
            return Err(Error::new(
                ErrorCode::WrongKind,
                "this device takes no input events",
            ));
        };
        if let InputEvent::Touch { points } = event {
            hid.push_touches(points);
            return Ok(());
        }
        for report in hid::event_reports(event, state)? {
            hid.push_report(report);
        }
        Ok(())
    }

    /// The ids, and anything else fixed at plug time, for `get`.
    pub fn details(&self) -> Value {
        let id = self.identity();
        let mut d = json!({
            "vendor_id": format!("{:04x}", id.vendor_id),
            "product_id": format!("{:04x}", id.product_id),
            "serial": id.serial,
        });
        if let UsbFunction::Uvc(u) = self {
            d["format"] = json!(u.format());
        }
        if let UsbFunction::Display(m) = self {
            d["native"] = json!(m.native().name());
        }
        if let UsbFunction::Pad(pad) = self {
            d["protocol"] = json!(pad.protocol());
        }
        if let UsbFunction::Midi(m) = self {
            d["ports"] = json!(m.ports());
            d["protocol"] = json!("USB MIDI 1.0");
        }
        if let UsbFunction::Network(n) = self {
            d["mac"] = json!(n.mac());
            d["protocol"] = json!("CDC NCM 1.0 (NTB16)");
        }
        if let UsbFunction::Bluetooth(b) = self {
            d["address"] = json!(b.address());
            d["protocol"] = json!("HCI over USB, Bluetooth 4.2");
        }
        if matches!(self, UsbFunction::Hid(h) if h.has_battery())
            || matches!(self, UsbFunction::Headset(h) if h.has_battery())
        {
            // How the host hears the charge: the report `hid::battery_items` lays out.
            d["battery"] = json!({ "report": "HID Battery Strength and Charging", "report_id": hid::BATTERY_REPORT_ID });
        }
        d
    }

    /// What the host has told the device since it was plugged.
    pub fn observed(&self) -> Value {
        match self {
            UsbFunction::Hid(hid) => {
                let host = hid.host_view();
                let mut o = json!({ "configured": host.configured, "reports_delivered": host.reports_delivered });
                if hid.kind() == DeviceKind::Keyboard {
                    o["leds"] = hid::keyboard_leds(host.output_report.unwrap_or(0));
                }
                if hid.kind() == DeviceKind::Touchscreen {
                    // Input Mode values from Microsoft's touch requirements. A host that never
                    // sets it (hid-generic) leaves the panel reporting as it would anyway.
                    o["input_mode"] = json!(match host.input_mode {
                        None => "unset",
                        Some(0) => "mouse",
                        Some(1) => "single-touch",
                        Some(2) => "multi-touch",
                        Some(_) => "other",
                    });
                }
                o
            }
            UsbFunction::Uvc(u) => {
                let v = u.view();
                json!({ "configured": v.configured, "streaming": v.streaming, "frames_sent": v.frames_sent })
            }
            UsbFunction::Uac(a) => microphone_json(&a.view()),
            UsbFunction::Msc(m) => {
                let v = m.view();
                json!({
                    "configured": v.configured,
                    "capacity": v.capacity,
                    "read_only": v.read_only,
                    "locked": v.locked,
                    "ejected": v.ejected,
                    "bytes_read": v.bytes_read,
                    "bytes_written": v.bytes_written,
                })
            }
            UsbFunction::Serial(s) => {
                let v = s.view();
                json!({
                    "configured": v.configured,
                    "open": v.dtr,
                    "line": v.line.summary(),
                    "line_coding": v.line,
                    "dtr": v.dtr,
                    "rts": v.rts,
                    "breaks": v.breaks,
                    "received": v.received,
                    "unread": v.unread,
                    "dropped": v.dropped,
                    "delivered": v.delivered,
                    "pending": v.pending,
                    "notices_pending": v.notices_pending,
                })
            }
            UsbFunction::Fido(k) => k.view(),
            UsbFunction::Gps(g) => g.view(),
            UsbFunction::Sensors(s) => s.view(),
            UsbFunction::Battery(b) => b.view(),
            UsbFunction::Smartcard(c) => c.view(),
            UsbFunction::Display(d) => d.view(),
            UsbFunction::Printer(p) => p.view(),
            UsbFunction::Pad(p) => p.observed(),
            UsbFunction::Speaker(s) => speaker_json(&s.view()),
            UsbFunction::Headset(h) => {
                let v = h.view();
                let mut speaker = speaker_json(&v.speaker);
                let mut microphone = microphone_json(&v.microphone);
                for o in [&mut speaker, &mut microphone] {
                    o.as_object_mut().expect("an object").remove("configured");
                }
                json!({
                    "configured": v.configured,
                    "speaker": speaker,
                    "microphone": microphone,
                    // Until the host sends one (Teams and Zoom do when they take the headset).
                    "leds": v.leds.map(|l| json!({ "off_hook": l.off_hook, "ring": l.ring, "mute": l.mute, "hold": l.hold })),
                    "reports_delivered": v.reports_delivered,
                })
            }
            UsbFunction::Midi(m) => {
                let v = m.view();
                json!({
                    "configured": v.configured,
                    // What the host played last, as `read` would give it: the timeline logs
                    // each change of it.
                    "last": v.recent.last().map(|e| e.line()),
                    "received": v.received,
                    "unread": v.unread,
                    "dropped": v.dropped,
                    "delivered": v.delivered,
                    "pending": v.pending,
                    "lost": v.lost,
                    "recent": v.recent.iter().map(|e| e.json()).collect::<Vec<_>>(),
                })
            }
            UsbFunction::Network(n) => n.observed(),
            UsbFunction::Bluetooth(b) => b.observed(),
            UsbFunction::Printer3d(p) => p.view(),
        }
    }

    pub fn video(&self) -> Option<&dyn VideoSink> {
        match self {
            UsbFunction::Uvc(u) => Some(u.as_ref()),
            UsbFunction::Hid(_)
            | UsbFunction::Uac(_)
            | UsbFunction::Speaker(_)
            | UsbFunction::Msc(_)
            | UsbFunction::Serial(_)
            | UsbFunction::Fido(_)
            | UsbFunction::Gps(_)
            | UsbFunction::Sensors(_)
            | UsbFunction::Battery(_)
            | UsbFunction::Smartcard(_)
            | UsbFunction::Display(_)
            | UsbFunction::Pad(_)
            | UsbFunction::Printer(_)
            | UsbFunction::Headset(_)
            | UsbFunction::Midi(_)
            | UsbFunction::Network(_)
            | UsbFunction::Bluetooth(_)
            | UsbFunction::Printer3d(_) => None,
        }
    }

    pub fn audio(&self) -> Option<&dyn AudioSink> {
        match self {
            UsbFunction::Uac(a) => Some(a.as_ref()),
            UsbFunction::Headset(h) => Some(h.as_ref()),
            UsbFunction::Hid(_)
            | UsbFunction::Uvc(_)
            | UsbFunction::Speaker(_)
            | UsbFunction::Msc(_)
            | UsbFunction::Serial(_)
            | UsbFunction::Fido(_)
            | UsbFunction::Gps(_)
            | UsbFunction::Sensors(_)
            | UsbFunction::Battery(_)
            | UsbFunction::Smartcard(_)
            | UsbFunction::Display(_)
            | UsbFunction::Pad(_)
            | UsbFunction::Printer(_)
            | UsbFunction::Midi(_)
            | UsbFunction::Network(_)
            | UsbFunction::Bluetooth(_)
            | UsbFunction::Printer3d(_) => None,
        }
    }

    pub fn recorder(&self) -> Option<&dyn Recorder> {
        match self {
            UsbFunction::Speaker(s) => Some(s.as_ref()),
            UsbFunction::Headset(h) => Some(h.as_ref()),
            UsbFunction::Hid(_)
            | UsbFunction::Uvc(_)
            | UsbFunction::Uac(_)
            | UsbFunction::Msc(_)
            | UsbFunction::Serial(_)
            | UsbFunction::Fido(_)
            | UsbFunction::Gps(_)
            | UsbFunction::Sensors(_)
            | UsbFunction::Battery(_)
            | UsbFunction::Smartcard(_)
            | UsbFunction::Display(_)
            | UsbFunction::Pad(_)
            | UsbFunction::Printer(_)
            | UsbFunction::Midi(_)
            | UsbFunction::Network(_)
            | UsbFunction::Bluetooth(_)
            | UsbFunction::Printer3d(_) => None,
        }
    }

    pub fn serial(&self) -> Option<&dyn SerialPort> {
        match self {
            UsbFunction::Serial(s) => Some(s.as_ref()),
            UsbFunction::Hid(_)
            | UsbFunction::Uvc(_)
            | UsbFunction::Uac(_)
            | UsbFunction::Speaker(_)
            | UsbFunction::Msc(_)
            | UsbFunction::Fido(_)
            | UsbFunction::Gps(_)
            | UsbFunction::Sensors(_)
            | UsbFunction::Battery(_)
            | UsbFunction::Smartcard(_)
            | UsbFunction::Display(_)
            | UsbFunction::Pad(_)
            | UsbFunction::Printer(_)
            | UsbFunction::Headset(_)
            | UsbFunction::Midi(_)
            | UsbFunction::Network(_)
            | UsbFunction::Bluetooth(_)
            | UsbFunction::Printer3d(_) => None,
        }
    }

    /// Report a state the daemon set as a whole: a GPS fix, sensor readings, a battery, a card,
    /// a printer's conditions.
    pub fn report(&self, state: &State) -> Result<()> {
        match (self, state) {
            (UsbFunction::Gps(g), State::Gps(gps)) => g.follow(gps),
            (UsbFunction::Sensors(s), State::Sensors(readings)) => s.set(readings),
            (UsbFunction::Battery(b), State::Battery(battery)) => b.set(battery),
            (UsbFunction::Smartcard(c), State::Smartcard { inserted }) => c.insert(*inserted),
            (UsbFunction::Printer(p), State::Printer(state)) => p.services().set_state(*state),
            (UsbFunction::Printer(p), State::Scanner(state)) => {
                p.services().set_scanner_state(*state)
            }
            (UsbFunction::Printer3d(p), state @ State::Printer3d(_)) => {
                p.printer().report(state)?
            }
            (UsbFunction::Network(n), state @ State::Network(_)) => n.report(state)?,
            // A controller's battery is in its input report, with the rest of the pad.
            (UsbFunction::Pad(p), state) if state.battery().is_some() => p.push(state),
            // A device's own battery: the rest of its state goes by input events.
            (UsbFunction::Hid(h), state) if h.has_battery() => {
                let battery = state.battery().ok_or_else(|| {
                    Error::internal("the device has a battery and its state none")
                })?;
                h.push_battery(&battery);
            }
            (
                UsbFunction::Headset(h),
                State::Headset {
                    battery: Some(battery),
                    ..
                },
            ) if h.has_battery() => {
                h.push_battery(battery);
            }
            _ => {
                return Err(Error::new(
                    ErrorCode::WrongKind,
                    format!("this device cannot report a {}", state.kind().name()),
                ))
            }
        }
        Ok(())
    }

    pub fn security_key(&self) -> Option<&dyn SecurityKey> {
        match self {
            UsbFunction::Fido(k) => Some(k.as_ref()),
            UsbFunction::Hid(_)
            | UsbFunction::Uvc(_)
            | UsbFunction::Uac(_)
            | UsbFunction::Speaker(_)
            | UsbFunction::Msc(_)
            | UsbFunction::Serial(_)
            | UsbFunction::Gps(_)
            | UsbFunction::Sensors(_)
            | UsbFunction::Battery(_)
            | UsbFunction::Smartcard(_)
            | UsbFunction::Display(_)
            | UsbFunction::Pad(_)
            | UsbFunction::Printer(_)
            | UsbFunction::Headset(_)
            | UsbFunction::Midi(_)
            | UsbFunction::Network(_)
            | UsbFunction::Bluetooth(_)
            | UsbFunction::Printer3d(_) => None,
        }
    }

    pub fn monitor(&self) -> Option<&dyn Monitor> {
        match self {
            UsbFunction::Display(d) => Some(d.as_ref()),
            UsbFunction::Hid(_)
            | UsbFunction::Uvc(_)
            | UsbFunction::Uac(_)
            | UsbFunction::Speaker(_)
            | UsbFunction::Msc(_)
            | UsbFunction::Serial(_)
            | UsbFunction::Fido(_)
            | UsbFunction::Gps(_)
            | UsbFunction::Sensors(_)
            | UsbFunction::Battery(_)
            | UsbFunction::Smartcard(_)
            | UsbFunction::Pad(_)
            | UsbFunction::Printer(_)
            | UsbFunction::Headset(_)
            | UsbFunction::Midi(_)
            | UsbFunction::Network(_)
            | UsbFunction::Bluetooth(_)
            | UsbFunction::Printer3d(_) => None,
        }
    }

    pub fn midi(&self) -> Option<&dyn MidiPort> {
        match self {
            UsbFunction::Midi(m) => Some(m.as_ref()),
            UsbFunction::Hid(_)
            | UsbFunction::Uvc(_)
            | UsbFunction::Uac(_)
            | UsbFunction::Speaker(_)
            | UsbFunction::Msc(_)
            | UsbFunction::Serial(_)
            | UsbFunction::Fido(_)
            | UsbFunction::Gps(_)
            | UsbFunction::Sensors(_)
            | UsbFunction::Battery(_)
            | UsbFunction::Smartcard(_)
            | UsbFunction::Display(_)
            | UsbFunction::Pad(_)
            | UsbFunction::Printer(_)
            | UsbFunction::Headset(_)
            | UsbFunction::Network(_)
            | UsbFunction::Bluetooth(_)
            | UsbFunction::Printer3d(_) => None,
        }
    }

    pub fn printer(&self) -> Option<&dyn Printer> {
        match self {
            UsbFunction::Printer(p) => p.services().service().map(|s| s as &dyn Printer),
            UsbFunction::Hid(_)
            | UsbFunction::Uvc(_)
            | UsbFunction::Uac(_)
            | UsbFunction::Speaker(_)
            | UsbFunction::Msc(_)
            | UsbFunction::Serial(_)
            | UsbFunction::Fido(_)
            | UsbFunction::Gps(_)
            | UsbFunction::Sensors(_)
            | UsbFunction::Battery(_)
            | UsbFunction::Smartcard(_)
            | UsbFunction::Display(_)
            | UsbFunction::Pad(_)
            | UsbFunction::Headset(_)
            | UsbFunction::Midi(_)
            | UsbFunction::Network(_)
            | UsbFunction::Bluetooth(_)
            | UsbFunction::Printer3d(_) => None,
        }
    }

    pub fn printer3d(&self) -> Option<&dyn Printer3d> {
        match self {
            UsbFunction::Printer3d(p) => Some(p.printer().as_ref()),
            UsbFunction::Hid(_)
            | UsbFunction::Uvc(_)
            | UsbFunction::Uac(_)
            | UsbFunction::Speaker(_)
            | UsbFunction::Msc(_)
            | UsbFunction::Serial(_)
            | UsbFunction::Fido(_)
            | UsbFunction::Gps(_)
            | UsbFunction::Sensors(_)
            | UsbFunction::Battery(_)
            | UsbFunction::Smartcard(_)
            | UsbFunction::Display(_)
            | UsbFunction::Pad(_)
            | UsbFunction::Printer(_)
            | UsbFunction::Headset(_)
            | UsbFunction::Midi(_)
            | UsbFunction::Network(_)
            | UsbFunction::Bluetooth(_) => None,
        }
    }

    pub fn network(&self) -> Option<&dyn NetworkPort> {
        match self {
            UsbFunction::Network(n) => Some(n.as_ref()),
            UsbFunction::Hid(_)
            | UsbFunction::Uvc(_)
            | UsbFunction::Uac(_)
            | UsbFunction::Speaker(_)
            | UsbFunction::Msc(_)
            | UsbFunction::Serial(_)
            | UsbFunction::Fido(_)
            | UsbFunction::Gps(_)
            | UsbFunction::Sensors(_)
            | UsbFunction::Battery(_)
            | UsbFunction::Smartcard(_)
            | UsbFunction::Display(_)
            | UsbFunction::Pad(_)
            | UsbFunction::Printer(_)
            | UsbFunction::Headset(_)
            | UsbFunction::Midi(_)
            | UsbFunction::Bluetooth(_)
            | UsbFunction::Printer3d(_) => None,
        }
    }

    /// The radio, if it is a Bluetooth adapter.
    pub fn radio(&self) -> Option<Arc<dyn Radio>> {
        match self {
            UsbFunction::Bluetooth(b) => Some(b.clone()),
            UsbFunction::Hid(_)
            | UsbFunction::Uvc(_)
            | UsbFunction::Uac(_)
            | UsbFunction::Speaker(_)
            | UsbFunction::Msc(_)
            | UsbFunction::Serial(_)
            | UsbFunction::Fido(_)
            | UsbFunction::Gps(_)
            | UsbFunction::Sensors(_)
            | UsbFunction::Battery(_)
            | UsbFunction::Smartcard(_)
            | UsbFunction::Display(_)
            | UsbFunction::Pad(_)
            | UsbFunction::Printer(_)
            | UsbFunction::Headset(_)
            | UsbFunction::Midi(_)
            | UsbFunction::Network(_)
            | UsbFunction::Printer3d(_) => None,
        }
    }

    /// The scanner: a scanner's, or a multifunction printer's.
    pub fn scanner(&self) -> Option<&dyn Scanner> {
        match self {
            UsbFunction::Printer(p) => p.services().scan_service().map(|s| s as &dyn Scanner),
            UsbFunction::Hid(_)
            | UsbFunction::Uvc(_)
            | UsbFunction::Uac(_)
            | UsbFunction::Speaker(_)
            | UsbFunction::Msc(_)
            | UsbFunction::Serial(_)
            | UsbFunction::Fido(_)
            | UsbFunction::Gps(_)
            | UsbFunction::Sensors(_)
            | UsbFunction::Battery(_)
            | UsbFunction::Smartcard(_)
            | UsbFunction::Display(_)
            | UsbFunction::Pad(_)
            | UsbFunction::Headset(_)
            | UsbFunction::Midi(_)
            | UsbFunction::Network(_)
            | UsbFunction::Bluetooth(_)
            | UsbFunction::Printer3d(_) => None,
        }
    }
}

/// A microphone's stream, for `get`.
fn microphone_json(v: &crate::MicrophoneView) -> Value {
    let mut o = json!({
        "configured": v.configured,
        "streaming": v.streaming,
        "muted": v.muted,
        "volume_db": v.volume_db,
        "ms_sent": v.ms_sent,
    });
    if let Some(clip) = v.clip {
        o["clip"] = json!(clip);
    }
    o
}

/// A speaker's stream, for `get`.
fn speaker_json(v: &crate::SpeakerView) -> Value {
    let mut o = json!({
        "configured": v.configured,
        "streaming": v.streaming,
        "muted": v.muted,
        "volume_db": v.volume_db,
        "ms_received": v.ms_received,
        "level_dbfs": v.level_dbfs,
    });
    if let Some(ms) = v.recording_ms {
        o["recording"] = json!({ "ms": ms, "truncated": v.recording_truncated });
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pad(model: GamepadModel, ids: Option<(u16, u16)>) -> PlugSpec {
        let (vendor_id, product_id) = ids.or(model.ids()).unwrap_or((0x1209, 0x0003));
        PlugSpec {
            id: "pad1".into(),
            kind: DeviceKind::Gamepad,
            name: model.default_name().into(),
            vendor_id,
            product_id,
            serial: "AHTEST".into(),
            video: Default::default(),
            disk: None,
            key: Default::default(),
            card: Default::default(),
            display: Default::default(),
            model,
            absolute: false,
            battery: false,
            ports: 1,
            scanner: false,
            network: Default::default(),
        }
    }

    #[test]
    fn hid_only_xbox_pads_take_their_bluetooth_ids_unless_given_others() {
        let f = UsbFunction::hid_only(&pad(GamepadModel::XboxSeries, None)).unwrap();
        assert_eq!(
            (f.identity().vendor_id, f.identity().product_id),
            (0x045e, 0x0b13)
        );
        assert_eq!(f.details()["protocol"], "xbox-bluetooth-hid");
        let f = UsbFunction::hid_only(&pad(GamepadModel::XboxElite2, None)).unwrap();
        assert_eq!(f.identity().product_id, 0x0b05);
        let f =
            UsbFunction::hid_only(&pad(GamepadModel::XboxElite2, Some((0x1209, 0x7777)))).unwrap();
        assert_eq!(
            (f.identity().vendor_id, f.identity().product_id),
            (0x1209, 0x7777)
        );
        // On USB the pad stays the wired one.
        assert_eq!(
            UsbFunction::new(&pad(GamepadModel::XboxSeries, None))
                .unwrap()
                .0
                .details()["protocol"],
            "gip"
        );
    }

    #[test]
    fn hid_only_refuses_the_pads_with_no_hid_form() {
        // The daemon asks GamepadModel which models have one, to send the others to usb.
        for &model in GamepadModel::ALL {
            let made = UsbFunction::hid_only(&pad(model, None));
            assert_eq!(made.is_ok(), model.has_hid_form(), "{model:?}");
            if let Err(e) = made {
                assert_eq!(e.code, ErrorCode::Unsupported, "{model:?}");
            }
        }
    }
}
