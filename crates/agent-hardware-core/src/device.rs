use crate::{
    BatteryState, Capture, CardSpec, DiskSpec, DisplayMode, EarSide, EarState, Error, ErrorCode,
    Frame, GamepadButton, GamepadModel, GpsState, HeadsetButton, Inbox, InputEvent, Key, LineEvent,
    MidiPort, MidiState, ModemLines, Monitor, Motion, MouseButton, NetworkSpec, NetworkState,
    PadBattery, Pattern, PenState, PeripheralBattery, Point, Printer, Printer3d, Printer3dState,
    PrinterState, Readings, Recording, Result, Scanner, ScannerState, Sound, Stick, Trigger,
    VideoFormat, Wear, MAX_TOUCHES, PAD_TOUCHES,
};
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
    Touchscreen,
    Pen,
    #[serde(rename = "security-key")]
    SecurityKey,
    Gps,
    Sensors,
    Battery,
    Smartcard,
    Display,
    Headset,
    Printer,
    Midi,
    Scanner,
    Network,
    Bluetooth,
    Ble,
    /// A filament 3D printer.
    Printer3d,
}

impl DeviceKind {
    pub const ALL: &'static [DeviceKind] = &[
        DeviceKind::Keyboard,
        DeviceKind::Mouse,
        DeviceKind::Gamepad,
        DeviceKind::Camera,
        DeviceKind::Microphone,
        DeviceKind::Speaker,
        DeviceKind::Storage,
        DeviceKind::Serial,
        DeviceKind::Touchscreen,
        DeviceKind::Pen,
        DeviceKind::SecurityKey,
        DeviceKind::Gps,
        DeviceKind::Sensors,
        DeviceKind::Battery,
        DeviceKind::Smartcard,
        DeviceKind::Display,
        DeviceKind::Headset,
        DeviceKind::Printer,
        DeviceKind::Midi,
        DeviceKind::Scanner,
        DeviceKind::Network,
        DeviceKind::Bluetooth,
        DeviceKind::Ble,
        DeviceKind::Printer3d,
    ];
    /// The product name the OS shows when the agent gives none: each gamepad model and an
    /// absolute mouse have their own.
    pub fn default_name(self, model: GamepadModel, absolute: bool) -> &'static str {
        match self {
            DeviceKind::Mouse if absolute => "agent-hardware Absolute Mouse",
            DeviceKind::Keyboard => "agent-hardware Keyboard",
            DeviceKind::Mouse => "agent-hardware Mouse",
            DeviceKind::Gamepad => model.default_name(),
            DeviceKind::Camera => "agent-hardware Camera",
            DeviceKind::Microphone => "agent-hardware Microphone",
            DeviceKind::Speaker => "agent-hardware Speaker",
            DeviceKind::Storage => "agent-hardware Storage",
            DeviceKind::Serial => "agent-hardware Serial",
            DeviceKind::Touchscreen => "agent-hardware Touchscreen",
            DeviceKind::Pen => "agent-hardware Pen",
            DeviceKind::SecurityKey => "agent-hardware Security Key",
            DeviceKind::Gps => "agent-hardware GPS",
            DeviceKind::Sensors => "agent-hardware Sensors",
            DeviceKind::Battery => "agent-hardware Battery",
            DeviceKind::Smartcard => "agent-hardware Smart Card Reader",
            DeviceKind::Display => "agent-hardware Display",
            // "Headset" in the name is what Linux's udev rules read to give the sound card
            // the headset form factor (78-sound-card.rules, SOUND_FORM_FACTOR).
            DeviceKind::Headset => "agent-hardware Headset",
            DeviceKind::Printer => "agent-hardware Printer",
            DeviceKind::Midi => "agent-hardware MIDI",
            DeviceKind::Scanner => "agent-hardware Scanner",
            DeviceKind::Network => "agent-hardware Ethernet",
            DeviceKind::Bluetooth => "agent-hardware Bluetooth",
            DeviceKind::Ble => "agent-hardware BLE",
            DeviceKind::Printer3d => "agent-hardware 3D Printer",
        }
    }

    /// The USB vendor and product id when the agent gives none: pid.codes' open-source vendor
    /// id 0x1209, whose product ids 0x0001-0x000F are for testing (a released build should use
    /// one allocated to the project). A display takes the id the Linux gud driver binds in
    /// every kernel since 5.13 (gud_drv.c's id table, OpenMoko's 1d50:614d, the protocol's
    /// reference device): it matches by id, not by interface class alone. Ids past 0x000F
    /// continue the project's own run, as the absolute mouse's does.
    pub fn default_usb_ids(self, absolute: bool) -> (u16, u16) {
        const PID_CODES: u16 = 0x1209;
        let product = match self {
            DeviceKind::Display => return (0x1d50, 0x614d),
            DeviceKind::Keyboard => 0x0001,
            // An absolute mouse has another report descriptor, so another id: hosts keep
            // quirks and settings per id.
            DeviceKind::Mouse if absolute => 0x0010,
            DeviceKind::Mouse => 0x0002,
            // The HID pad's; each other model has ids of its own (`GamepadModel::ids`).
            DeviceKind::Gamepad => 0x0003,
            DeviceKind::Camera => 0x0004,
            DeviceKind::Microphone => 0x0005,
            DeviceKind::Speaker => 0x0006,
            DeviceKind::Storage => 0x0007,
            DeviceKind::Serial => 0x0008,
            DeviceKind::Touchscreen => 0x0009,
            DeviceKind::Pen => 0x000A,
            DeviceKind::SecurityKey => 0x000B,
            DeviceKind::Gps => 0x000C,
            DeviceKind::Sensors => 0x000D,
            DeviceKind::Battery => 0x000E,
            DeviceKind::Smartcard => 0x000F,
            DeviceKind::Printer => 0x0011,
            DeviceKind::Headset => 0x0012,
            DeviceKind::Midi => 0x0014,
            DeviceKind::Scanner => 0x0013,
            DeviceKind::Network => 0x0015,
            DeviceKind::Bluetooth => 0x0016,
            // 0x0017 is the Xbox 360 controller's (`GamepadModel::ids`).
            DeviceKind::Printer3d => 0x0018,
            // Not a USB device: it is on the air, in range of an adapter, and has no USB ids.
            DeviceKind::Ble => 0x0000,
        };
        (PID_CODES, product)
    }

    /// Whether a device of this kind can run on a battery of its own (`plug <kind>
    /// --battery`): a HID kind whose backend can add the battery's report. A kind opts in by
    /// listing itself here and carrying a `battery` in its [`State`].
    pub fn carries_battery(self) -> bool {
        match self {
            // A wireless headset runs on its own battery; over USB it reports the charge as
            // a wireless controller does.
            DeviceKind::Gamepad | DeviceKind::Headset => true,
            DeviceKind::Keyboard
            | DeviceKind::Mouse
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
            | DeviceKind::Printer
            | DeviceKind::Midi
            | DeviceKind::Scanner
            | DeviceKind::Printer3d
            | DeviceKind::Network
            | DeviceKind::Bluetooth
            | DeviceKind::Ble => false,
        }
    }

    /// Kinds driven by input events.
    pub const INPUT: &'static [DeviceKind] = &[
        DeviceKind::Keyboard,
        DeviceKind::Mouse,
        DeviceKind::Gamepad,
        DeviceKind::Touchscreen,
        DeviceKind::Pen,
    ];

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
            DeviceKind::Touchscreen => "touchscreen",
            DeviceKind::Pen => "pen",
            DeviceKind::SecurityKey => "security-key",
            DeviceKind::Gps => "gps",
            DeviceKind::Sensors => "sensors",
            DeviceKind::Battery => "battery",
            DeviceKind::Smartcard => "smartcard",
            DeviceKind::Display => "display",
            DeviceKind::Headset => "headset",
            DeviceKind::Printer => "printer",
            DeviceKind::Midi => "midi",
            DeviceKind::Scanner => "scanner",
            DeviceKind::Network => "network",
            DeviceKind::Bluetooth => "bluetooth",
            DeviceKind::Ble => "ble",
            DeviceKind::Printer3d => "printer3d",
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
            DeviceKind::Touchscreen => "touch",
            DeviceKind::Pen => "pen",
            DeviceKind::SecurityKey => "key",
            DeviceKind::Gps => "gps",
            DeviceKind::Sensors => "sensors",
            DeviceKind::Battery => "bat",
            DeviceKind::Smartcard => "card",
            DeviceKind::Display => "display",
            DeviceKind::Headset => "hs",
            DeviceKind::Printer => "prn",
            DeviceKind::Midi => "midi",
            DeviceKind::Scanner => "scan",
            DeviceKind::Network => "net",
            DeviceKind::Bluetooth => "bt",
            DeviceKind::Ble => "ble",
            DeviceKind::Printer3d => "p3d",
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
            "touchscreen" | "touch" | "multitouch" | "touchpanel" => Ok(DeviceKind::Touchscreen),
            "pen" | "stylus" => Ok(DeviceKind::Pen),
            "security-key" | "securitykey" | "key" | "fido" | "fido2" | "u2f" | "webauthn" | "passkey" => Ok(DeviceKind::SecurityKey),
            "gps" | "gnss" | "location" => Ok(DeviceKind::Gps),
            "sensors" | "sensor" | "sensor-hub" | "accelerometer" | "imu" | "motion" => Ok(DeviceKind::Sensors),
            "battery" | "ups" | "bat" => Ok(DeviceKind::Battery),
            "smartcard" | "smart-card" | "card" | "piv" | "ccid" | "card-reader" => Ok(DeviceKind::Smartcard),
            "display" | "monitor" | "screen" | "gud" => Ok(DeviceKind::Display),
            "headset" | "hs" | "earset" => Ok(DeviceKind::Headset),
            "printer" | "prn" | "lp" | "ipp" => Ok(DeviceKind::Printer),
            "midi" | "synth" | "synthesizer" | "instrument" | "midi-keyboard" => Ok(DeviceKind::Midi),
            "scanner" | "scan" | "escl" | "airscan" => Ok(DeviceKind::Scanner),
            "network" | "net" | "nic" | "ethernet" | "eth" | "network-adapter" => Ok(DeviceKind::Network),
            "bluetooth" | "bt" | "bluetooth-adapter" | "hci" => Ok(DeviceKind::Bluetooth),
            "ble" | "ble-peripheral" | "peripheral" | "gatt" => Ok(DeviceKind::Ble),
            "printer3d" | "3d-printer" | "3dprinter" | "printer-3d" | "p3d" | "marlin" => Ok(DeviceKind::Printer3d),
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
    /// A pseudo-terminal: a serial port with no USB device behind it, as socat makes.
    Pty,
    /// A virtual source or sink in the desktop's sound server (PipeWire's pulse server, or
    /// PulseAudio), over the PulseAudio protocol both speak: a microphone or speaker with no
    /// sound card behind it.
    Pulse,
    /// Windows: a DirectShow capture source registered for this user, which apps that list
    /// cameras through DirectShow (browsers, Zoom, Teams, OBS, ffmpeg) load and pull frames
    /// from. No driver; Media Foundation-only apps (the Camera app) do not see it.
    Dshow,
    /// Windows 11: a Media Foundation virtual camera (`MFCreateVirtualCamera`), which the
    /// Frame Server offers to every app, the Camera app and Store apps included.
    Mf,
    /// Windows: a virtual audio cable (VB-CABLE, Virtual Audio Cable) the user installed: a
    /// render endpoint wired to a capture endpoint, which the daemon plays into (a microphone)
    /// or records from (a speaker).
    Cable,
    /// Windows: one end of a com0com null-modem pair, whose other end apps open as a COM port.
    Com0com,
    /// Windows: a monitor on an Indirect Display (IddCx) driver.
    Idd,
    /// Windows: keyboard and mouse input injected with `SendInput`. Apps get the input, but no
    /// device appears, and Windows marks the input as injected.
    SendInput,
    /// Windows 10 1809 and later: a touchscreen or pen made with
    /// `CreateSyntheticPointerDevice` and driven with `InjectSyntheticPointerInput`. Apps get
    /// touch and pen pointer input, but no HID device appears.
    Pointer,
    /// macOS: a disk image attached as a removable disk (DiskImages), which the OS mounts as
    /// it mounts a USB stick.
    DiskImage,
    /// macOS: a display made with CoreGraphics' `CGVirtualDisplay`, which the WindowServer
    /// extends the desktop onto.
    CgVirtual,
    /// macOS: a microphone or speaker vended by agent-hardware's Audio Server Plug-in, which
    /// coreaudiod loads from /Library/Audio/Plug-Ins/HAL.
    Hal,
    /// macOS: keyboard and mouse input posted into the WindowServer's HID event stream
    /// (`CGEventPost`). Apps get the input, but no device appears.
    CgEvent,
    /// macOS: a smart card in a reader of agent-hardware's reader driver (an IFD handler),
    /// which macOS's reader service loads for the readers /etc/reader.conf lists.
    Ifd,
    /// macOS: a HID device made with `IOHIDUserDevice`, which IOKit lists as any other HID
    /// device. Needs the `com.apple.developer.hid.virtual.device` entitlement, which Apple
    /// grants per app.
    IoHid,
    /// macOS: a camera of agent-hardware's camera extension (a CoreMediaIO camera extension),
    /// fed through the extension's sink stream. The extension is a system extension, activated
    /// from an app signed with a provisioning profile that grants them.
    Cmio,
    /// macOS: a MIDI device as CoreMIDI virtual endpoints, a source and a destination per
    /// port, which every CoreMIDI app (and Web MIDI) lists as it lists an instrument's ports.
    CoreMidi,
    /// macOS: a printer or scanner as a network one on a localhost port, announced with
    /// Bonjour on this Mac only, which macOS prints to and scans from driverless (IPP
    /// Everywhere and AirPrint; eSCL, which ImageCaptureCore calls AirScan). Every OS: a 3D
    /// printer as a print server on a localhost port, with OctoPrint's REST API.
    Network,
    /// macOS: a network adapter as a packet tunnel (a VPN, `utunN`) of agent-hardware's
    /// NetworkExtension system extension, activated from an app signed with a provisioning
    /// profile that grants it. Layer 3: the host sends IP packets, with no Ethernet.
    Tunnel,
    /// macOS: a network adapter as an Ethernet interface (`enN`) of agent-hardware's DriverKit
    /// driver, an IOUserNetworkEthernet, activated from an app signed with a provisioning
    /// profile that grants DriverKit networking. Layer 2, as the USB adapter elsewhere is.
    Dext,
    /// A BLE peripheral on the air, in range of one of the session's Bluetooth adapters.
    Bluetooth,
}

impl Via {
    pub fn name(self) -> &'static str {
        match self {
            Via::Uinput => "uinput",
            Via::Usb => "usb",
            Via::Vm => "vm",
            Via::Pty => "pty",
            Via::Pulse => "pulse",
            Via::Dshow => "dshow",
            Via::Mf => "mf",
            Via::Cable => "cable",
            Via::Com0com => "com0com",
            Via::Idd => "idd",
            Via::SendInput => "sendinput",
            Via::Pointer => "pointer",
            Via::DiskImage => "diskimage",
            Via::CgVirtual => "cgvirtual",
            Via::Hal => "hal",
            Via::CgEvent => "cgevent",
            Via::Ifd => "ifd",
            Via::IoHid => "iohid",
            Via::Cmio => "cmio",
            Via::CoreMidi => "coremidi",
            Via::Network => "network",
            Via::Tunnel => "tunnel",
            Via::Dext => "dext",
            Via::Bluetooth => "bluetooth",
        }
    }

    /// `auto` is `None`.
    pub fn parse_choice(input: &str) -> Result<Option<Self>> {
        match input.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(None),
            "uinput" => Ok(Some(Via::Uinput)),
            "usb" | "usbip" => Ok(Some(Via::Usb)),
            "vm" => Ok(Some(Via::Vm)),
            "pty" | "pts" => Ok(Some(Via::Pty)),
            "pulse" | "pulseaudio" | "pipewire" => Ok(Some(Via::Pulse)),
            "dshow" | "directshow" => Ok(Some(Via::Dshow)),
            "mf" | "mediafoundation" | "media-foundation" => Ok(Some(Via::Mf)),
            "cable" | "vb-cable" | "vbcable" => Ok(Some(Via::Cable)),
            "com0com" => Ok(Some(Via::Com0com)),
            "idd" | "iddcx" => Ok(Some(Via::Idd)),
            "sendinput" | "send-input" => Ok(Some(Via::SendInput)),
            "pointer" | "synthetic-pointer" => Ok(Some(Via::Pointer)),
            "diskimage" | "disk-image" | "dmg" | "hdiutil" => Ok(Some(Via::DiskImage)),
            "cgvirtual" | "cgvirtualdisplay" => Ok(Some(Via::CgVirtual)),
            "hal" | "coreaudio" => Ok(Some(Via::Hal)),
            "cgevent" | "cgeventpost" => Ok(Some(Via::CgEvent)),
            "ifd" | "ifdhandler" | "reader-driver" => Ok(Some(Via::Ifd)),
            "iohid" | "iohiduserdevice" | "hid" => Ok(Some(Via::IoHid)),
            "cmio" | "camera-extension" | "coremediaio" => Ok(Some(Via::Cmio)),
            "coremidi" | "core-midi" => Ok(Some(Via::CoreMidi)),
            "network" | "ipp" | "bonjour" | "airprint" => Ok(Some(Via::Network)),
            "tunnel" | "utun" | "packet-tunnel" => Ok(Some(Via::Tunnel)),
            "dext" | "driverkit" => Ok(Some(Via::Dext)),
            "bluetooth" | "ble" | "air" => Ok(Some(Via::Bluetooth)),
            other => Err(Error::invalid(format!(
                "unknown backend '{other}' (expected auto, usb, uinput, pty, pulse, dshow, mf, cable, com0com, idd, sendinput, pointer, diskimage, cgvirtual, hal, cgevent, ifd, iohid, cmio, coremidi, network, tunnel, dext, bluetooth or vm)"
            ))),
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
    /// How a security key is touched, and its PIN. Ignored by other kinds.
    pub key: KeySpec,
    /// A smart card's PIN and identity. Ignored by other kinds.
    pub card: CardSpec,
    /// A display's native mode. Ignored by other kinds.
    pub display: DisplayMode,
    /// Which controller a gamepad is (`plug gamepad --model`): agent-hardware's own HID
    /// gamepad, or a real controller's protocol. Ignored by other kinds.
    pub model: GamepadModel,
    /// A mouse that reports absolute positions (a USB tablet, as QEMU calls it) instead of
    /// relative motion. Ignored by other kinds.
    pub absolute: bool,
    /// A device with a battery of its own, whose charge the host sees (`plug gamepad
    /// --battery`). Only for kinds that [`DeviceKind::carries_battery`], on a backend whose
    /// [`Backend::battery`] says it can.
    pub battery: bool,
    /// How many MIDI ports (USB-MIDI cables) a MIDI device has, 1 to [`crate::MAX_PORTS`].
    /// Ignored by other kinds.
    pub ports: u8,
    /// A printer that scans too (`plug printer --scanner`), as a multifunction printer does.
    /// Ignored by other kinds: a scanner always scans.
    pub scanner: bool,
    /// A network adapter's subnet, routing mode and addresses. Ignored by other kinds.
    pub network: NetworkSpec,
}

/// Who touches a security key when a site asks for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PresenceMode {
    /// Every request is touched at once, as if a finger rested on the key.
    #[default]
    Auto,
    /// Each request waits for the agent's `approve` (or `approve --deny`).
    Manual,
}

impl PresenceMode {
    pub fn parse(input: &str) -> Result<Self> {
        match input.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(PresenceMode::Auto),
            "manual" => Ok(PresenceMode::Manual),
            other => Err(Error::invalid(format!(
                "unknown presence '{other}' (expected auto or manual)"
            ))),
        }
    }
}

/// A security key's settings at plug time.
#[derive(Debug, Clone, Default)]
pub struct KeySpec {
    pub presence: PresenceMode,
    /// A PIN already set, as on a key someone has used before.
    pub pin: Option<String>,
}

/// A security key: the agent's finger on it.
pub trait SecurityKey: Send + Sync {
    fn presence(&self) -> PresenceMode;
    /// The request waiting for a touch, if one is (`--presence manual`).
    fn waiting(&self) -> Option<Value>;
    /// Touch the key for the waiting request, or refuse it; returns the request, or `None`
    /// if none was waiting.
    fn answer(&self, approve: bool) -> Option<Value>;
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

/// A network adapter: its recording of everything that crosses its cable, both ways, and its
/// way out to the internet.
pub trait NetworkPort: Send + Sync {
    /// Start a new recording, discarding any running one.
    fn start_recording(&self);
    /// End the recording; `None` if none was running.
    fn stop_recording(&self) -> Option<Capture>;
    /// Give the far side its way out to the internet, for `--internet nat`.
    fn set_uplink(&self, uplink: Box<dyn crate::Uplink>);
    /// The events `expect` has not consumed from `since` (a sequence number) on, oldest first:
    /// only those a wait has not seen yet, so a poll copies nothing it copied before.
    fn events(&self, since: u64) -> Vec<crate::NetEvent>;
    /// Consume the events up to and including `seq`.
    fn consume_events(&self, seq: u64);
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
    /// Set the status lines, then report each event once, as the device's UART would. A port
    /// that cannot drive one of them refuses with `UNSUPPORTED` and changes nothing.
    fn signal(&self, lines: ModemLines, events: &[LineEvent]) -> Result<()>;
    /// Whether a program has the port open, where the port can tell.
    fn open(&self) -> Option<bool> {
        None
    }
    /// Whether the port has status lines to set. A pseudo-terminal has none.
    fn has_lines(&self) -> bool {
        true
    }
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

    /// The device's authenticator, if it is a security key.
    fn security_key(&self) -> Option<&dyn SecurityKey> {
        None
    }

    /// The device's screen, if it is a display.
    fn monitor(&self) -> Option<&dyn Monitor> {
        None
    }

    /// The jobs the host printed, if it is a printer.
    fn printer(&self) -> Option<&dyn Printer> {
        None
    }

    /// What the host printed, if it is a 3D printer.
    fn printer3d(&self) -> Option<&dyn Printer3d> {
        None
    }

    /// The device's ports, if it is a MIDI device.
    fn midi(&self) -> Option<&dyn MidiPort> {
        None
    }

    /// The paper it holds and the scans the host made, if it is a scanner (or a printer
    /// plugged with `--scanner`).
    fn scanner(&self) -> Option<&dyn Scanner> {
        None
    }

    /// The recording of its cable, if it is a network adapter.
    fn network(&self) -> Option<&dyn NetworkPort> {
        None
    }

    /// Its radio, if it is a Bluetooth adapter: what a BLE peripheral plugged onto it is put
    /// in range of.
    fn radio(&self) -> Option<std::sync::Arc<dyn crate::Radio>> {
        None
    }

    /// The OS's id for the sound endpoint a microphone or speaker is, when the backend made
    /// that endpoint itself (a PulseAudio node, a cable's endpoint). A USB device's endpoint
    /// is the OS's to name; [`crate::HostSettings::endpoint_of_usb`] finds it.
    fn audio_endpoint(&self) -> Option<String> {
        None
    }

    /// The OS's id for the display a monitor is, when the backend made the display itself
    /// (a CGVirtualDisplay's CGDirectDisplayID), by which host settings place it.
    fn display_id(&self) -> Option<String> {
        None
    }

    /// Report `state` from now on: a GPS fix and route, sensor readings, a battery's charge,
    /// whether a card is in the reader, a printer's or a scanner's conditions. Kinds the daemon sets as a whole
    /// rather than by events.
    fn report(&self, state: &State) -> Result<()> {
        Err(Error::new(
            ErrorCode::WrongKind,
            format!("a {} has no state to report", state.kind().name()),
        ))
    }

    /// What `ble <id> <words>` asks of a BLE peripheral. Returns what came of it.
    fn ble(&self, _command: &crate::BleCommand) -> Result<Value> {
        Err(Error::new(
            ErrorCode::WrongKind,
            "ble takes a BLE peripheral",
        ))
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
    /// Why this backend would serve `kind` poorly on this machine (the OS lacks the driver
    /// that understands it), if it would. `auto` passes over such a backend when another can
    /// plug the kind; chosen with `--via`, the device is plugged and the caveat is reported.
    fn caveat(&self, _kind: DeviceKind) -> Option<String> {
        None
    }
    /// Whether this backend can give a `kind` device a battery of its own that the host
    /// reads (`plug --battery`). A backend without HID reports (uinput) cannot.
    fn battery(&self, _kind: DeviceKind) -> bool {
        false
    }
}

/// The logical state of a device: what is held down and where the analog controls sit.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum State {
    Keyboard {
        held: BTreeSet<Key>,
    },
    /// An `absolute` mouse (`plug mouse --absolute`, a USB tablet as QEMU calls it) moves to
    /// points, and `at` is where it last put the pointer; a relative one moves by counts.
    Mouse {
        held: BTreeSet<MouseButton>,
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        absolute: bool,
        #[serde(
            skip_serializing_if = "Option::is_none",
            serialize_with = "crate::input::serialize_at"
        )]
        at: Option<Point>,
    },
    Gamepad {
        /// Which controller it is; left out for the generic HID gamepad.
        #[serde(skip_serializing_if = "GamepadModel::is_generic")]
        model: GamepadModel,
        held: BTreeSet<GamepadButton>,
        #[serde(serialize_with = "crate::input::serialize_point")]
        left_stick: [f32; 2],
        #[serde(serialize_with = "crate::input::serialize_point")]
        right_stick: [f32; 2],
        #[serde(serialize_with = "crate::input::serialize_f32")]
        left_trigger: f32,
        #[serde(serialize_with = "crate::input::serialize_f32")]
        right_trigger: f32,
        /// What its motion sensors read, on a model that has them.
        #[serde(skip_serializing_if = "Option::is_none")]
        motion: Option<Motion>,
        /// The fingers on its touchpad, on a model that has one: 0..1 of the pad's width and
        /// height from its top left, as a touchscreen's.
        #[serde(
            skip_serializing_if = "Option::is_none",
            serialize_with = "pad_fingers"
        )]
        touchpad: Option<[Option<Point>; PAD_TOUCHES]>,
        /// Its own battery, when plugged with one (`--battery`).
        #[serde(skip_serializing_if = "Option::is_none")]
        battery: Option<PeripheralBattery>,
    },
    /// `source` is what the camera shows: a pattern name or the fed file.
    Camera {
        source: String,
    },
    /// `source` is what the microphone hears: a sound name or the fed file.
    Microphone {
        source: String,
    },
    /// Whether a `record` is running.
    Speaker {
        recording: bool,
    },
    /// `source` is what the disk started with: `blank`, the `--from` directory or the
    /// `--image` file.
    Storage {
        source: String,
        read_only: bool,
    },
    /// The status lines the port drives (`signal`); what the host did is in `observed`.
    Serial(ModemLines),
    /// The fingers on the screen, by finger number.
    Touchscreen {
        #[serde(serialize_with = "touching")]
        contacts: [Option<Point>; MAX_TOUCHES],
    },
    Pen(PenState),
    /// Who touches the key; its credentials and requests are in `observed`.
    #[serde(rename = "security-key")]
    SecurityKey {
        presence: PresenceMode,
    },
    /// Where the receiver was put and the route it follows; where it is now is in `observed`.
    Gps(GpsState),
    Sensors(Readings),
    Battery(BatteryState),
    /// Whether the card is in the reader; what the host did with it is in `observed`.
    Smartcard {
        inserted: bool,
    },
    /// The monitor's native mode, and whether `record` is filming it; the mode the OS drives
    /// and what it shows are in `observed`.
    Display {
        native: DisplayMode,
        #[serde(default)]
        recording: bool,
    },
    /// The call controls held (`hook` held is off hook: in a call), what the microphone
    /// hears, and whether a `record` of what the host plays is running. The LEDs the host
    /// lights and its volume and mute settings are in `observed`.
    Headset {
        held: BTreeSet<HeadsetButton>,
        source: String,
        recording: bool,
        /// Its own battery, when plugged with one (`--battery`).
        #[serde(skip_serializing_if = "Option::is_none")]
        battery: Option<PeripheralBattery>,
        /// Where each earbud is, when plugged to know it (`--ear-detection`).
        #[serde(skip_serializing_if = "Option::is_none")]
        wear: Option<Wear>,
    },
    /// The conditions the agent put the printer in; the jobs the host sent are in `observed`,
    /// and `jobs` lists them.
    Printer(PrinterState),
    /// Its ports, and the notes the agent holds down on them; what the host played is in
    /// `observed`, and `read` takes it.
    Midi(MidiState),
    /// The conditions the agent put the scanner in; the paper it holds and the scans the host
    /// made are in `observed`, and `scans` lists the scans.
    Scanner(ScannerState),
    /// The link's conditions, its routing, the fake hosts and the DNS and flow rules; what the
    /// host did on the network is in `observed`.
    Network(NetworkState),
    /// A Bluetooth adapter. What the host set its controller to is in `observed`.
    Bluetooth {},
    /// A BLE peripheral: `gatt` is the preset or file it was plugged with. What the host's
    /// scans had of it is in `observed`.
    Ble {
        gatt: String,
    },
    /// The conditions the agent put the 3D printer in, and how fast it runs; its temperatures
    /// and prints are in `observed`, and `jobs` lists the prints.
    Printer3d(Printer3dState),
}

/// Contacts as `{"0": [x, y], ...}`: only the fingers that are down.
fn touching<S: serde::Serializer>(
    contacts: &[Option<Point>; MAX_TOUCHES],
    s: S,
) -> std::result::Result<S::Ok, S::Error> {
    use serde::ser::SerializeMap;
    let mut map = s.serialize_map(None)?;
    for (finger, at) in contacts.iter().enumerate() {
        if let Some(at) = at {
            map.serialize_entry(
                &finger.to_string(),
                &[crate::rounded(at[0]), crate::rounded(at[1])],
            )?;
        }
    }
    map.end()
}

/// A touchpad's fingers as `{"0": [x, y], ...}`, like a touchscreen's.
fn pad_fingers<S: serde::Serializer>(
    contacts: &Option<[Option<Point>; PAD_TOUCHES]>,
    s: S,
) -> std::result::Result<S::Ok, S::Error> {
    let mut all = [None; MAX_TOUCHES];
    all[..PAD_TOUCHES].copy_from_slice(&contacts.unwrap_or_default());
    touching(&all, s)
}

/// A USB HID boot keyboard reports at most six non-modifier keys at once.
pub const MAX_HELD_KEYS: usize = 6;

impl State {
    pub fn new(kind: DeviceKind) -> Self {
        match kind {
            DeviceKind::Keyboard => State::Keyboard {
                held: BTreeSet::new(),
            },
            DeviceKind::Mouse => State::Mouse {
                held: BTreeSet::new(),
                absolute: false,
                at: None,
            },
            DeviceKind::Gamepad => State::Gamepad {
                model: GamepadModel::Generic,
                held: BTreeSet::new(),
                left_stick: [0.0; 2],
                right_stick: [0.0; 2],
                left_trigger: 0.0,
                right_trigger: 0.0,
                motion: None,
                touchpad: None,
                battery: None,
            },
            DeviceKind::Camera => State::Camera {
                source: Pattern::Bars.name(),
            },
            DeviceKind::Microphone => State::Microphone {
                source: Sound::Silence.name(),
            },
            DeviceKind::Speaker => State::Speaker { recording: false },
            DeviceKind::Storage => State::Storage {
                source: "blank".into(),
                read_only: false,
            },
            DeviceKind::Serial => State::Serial(ModemLines::default()),
            DeviceKind::Touchscreen => State::Touchscreen {
                contacts: [None; MAX_TOUCHES],
            },
            DeviceKind::Pen => State::Pen(PenState::default()),
            DeviceKind::SecurityKey => State::SecurityKey {
                presence: PresenceMode::Auto,
            },
            // No fix until the agent says where the receiver is: a receiver indoors.
            DeviceKind::Gps => State::Gps(GpsState {
                fix: None,
                route: Vec::new(),
            }),
            DeviceKind::Sensors => State::Sensors(Readings::default()),
            DeviceKind::Battery => State::Battery(BatteryState::default()),
            DeviceKind::Smartcard => State::Smartcard { inserted: true },
            DeviceKind::Display => State::Display {
                native: DisplayMode::default(),
                recording: false,
            },
            DeviceKind::Headset => State::Headset {
                held: BTreeSet::new(),
                source: Sound::Silence.name(),
                recording: false,
                battery: None,
                wear: None,
            },
            DeviceKind::Printer => State::Printer(PrinterState::default()),
            DeviceKind::Midi => State::Midi(MidiState::default()),
            DeviceKind::Scanner => State::Scanner(ScannerState::default()),
            // The daemon makes it from the plug's own NetworkSpec, which knows the subnet.
            DeviceKind::Network => State::Network(NetworkState::new(&NetworkSpec::default())),
            DeviceKind::Bluetooth => State::Bluetooth {},
            DeviceKind::Ble => State::Ble {
                gatt: String::new(),
            },
            DeviceKind::Printer3d => State::Printer3d(Printer3dState::default()),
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
            State::Serial(_) => DeviceKind::Serial,
            State::Touchscreen { .. } => DeviceKind::Touchscreen,
            State::Pen(_) => DeviceKind::Pen,
            State::SecurityKey { .. } => DeviceKind::SecurityKey,
            State::Gps(_) => DeviceKind::Gps,
            State::Sensors(_) => DeviceKind::Sensors,
            State::Battery(_) => DeviceKind::Battery,
            State::Smartcard { .. } => DeviceKind::Smartcard,
            State::Display { .. } => DeviceKind::Display,
            State::Headset { .. } => DeviceKind::Headset,
            State::Printer(_) => DeviceKind::Printer,
            State::Midi(_) => DeviceKind::Midi,
            State::Scanner(_) => DeviceKind::Scanner,
            State::Network(_) => DeviceKind::Network,
            State::Bluetooth { .. } => DeviceKind::Bluetooth,
            State::Ble { .. } => DeviceKind::Ble,
            State::Printer3d(_) => DeviceKind::Printer3d,
        }
    }

    /// A device of `kind` at rest, with a full battery of its own when `battery`: what a
    /// device is when plugged.
    pub fn plugged(kind: DeviceKind, battery: bool) -> Result<Self> {
        let mut state = State::new(kind);
        if battery {
            match state.battery_slot() {
                Some(slot) => *slot = Some(PeripheralBattery::default()),
                None => {
                    return Err(Error::invalid(format!(
                        "a {} has no battery of its own; --battery is for {}",
                        kind.name(),
                        battery_kinds()
                    )))
                }
            }
        }
        Ok(state)
    }

    /// A gamepad of `model` at rest, as plugged: with its motion sensors and touchpad where
    /// it has them, and a full battery where it has one of its own or was plugged `battery`.
    pub fn gamepad(model: GamepadModel, battery: bool) -> Result<Self> {
        let battery = match (model.battery(), battery) {
            (PadBattery::Native, _) | (PadBattery::Optional, true) => {
                Some(PeripheralBattery::default())
            }
            (PadBattery::Optional, false) | (PadBattery::None(_), false) => None,
            (PadBattery::None(why), true) => {
                return Err(Error::new(
                    ErrorCode::Unsupported,
                    format!(
                        "{why}: plug the generic gamepad --battery, or a model with a battery ({})",
                        GamepadModel::names_of(|m| m.battery() == PadBattery::Native)
                    ),
                ))
            }
        };
        Ok(State::Gamepad {
            model,
            held: BTreeSet::new(),
            left_stick: [0.0; 2],
            right_stick: [0.0; 2],
            left_trigger: 0.0,
            right_trigger: 0.0,
            motion: model.has_motion().then(Motion::default),
            touchpad: model.has_touchpad().then_some([None; PAD_TOUCHES]),
            battery,
        })
    }

    /// The device's own battery, if it was plugged with one.
    pub fn battery(&self) -> Option<PeripheralBattery> {
        match self {
            State::Gamepad { battery, .. } | State::Headset { battery, .. } => *battery,
            State::Keyboard { .. }
            | State::Mouse { .. }
            | State::Camera { .. }
            | State::Microphone { .. }
            | State::Speaker { .. }
            | State::Storage { .. }
            | State::Serial(_)
            | State::Touchscreen { .. }
            | State::Pen(_)
            | State::SecurityKey { .. }
            | State::Gps(_)
            | State::Sensors(_)
            | State::Battery(_)
            | State::Smartcard { .. }
            | State::Display { .. }
            | State::Printer(_)
            | State::Midi(_)
            | State::Scanner(_)
            | State::Printer3d(_)
            | State::Network(_)
            | State::Bluetooth { .. }
            | State::Ble { .. } => None,
        }
    }

    /// Set the device's own battery. Refused for a device plugged without one, which the host
    /// would never hear about.
    pub fn set_battery(&mut self, next: PeripheralBattery) -> Result<()> {
        let kind = self.kind();
        // A model that has no way to report a battery says why, since --battery can't help.
        let no_battery = match self {
            State::Gamepad { model, .. } => match model.battery() {
                PadBattery::None(why) => Some(why),
                PadBattery::Native | PadBattery::Optional => None,
            },
            _ => None,
        };
        match self.battery_slot() {
            Some(Some(b)) => {
                *b = next;
                Ok(())
            }
            Some(None) => Err(match no_battery {
                Some(why) => Error::new(
                    ErrorCode::Unsupported,
                    format!("{why}, so it has no battery to set"),
                ),
                None => Error::invalid(format!(
                    "this {} was plugged without a battery: plug {} --battery",
                    kind.name(),
                    kind.name()
                )),
            }),
            None => Err(Error::new(
                ErrorCode::WrongKind,
                format!(
                    "a {} has no battery; battery takes a battery, or a device plugged --battery",
                    kind.name()
                ),
            )),
        }
    }

    /// Where a pair of earbuds is, if it was plugged to know it.
    pub fn wear(&self) -> Option<Wear> {
        if let State::Headset { wear, .. } = self {
            *wear
        } else {
            None
        }
    }

    /// Move one earbud, or both. Refused for a device that has no way to tell the host.
    pub fn set_wear(&mut self, side: Option<EarSide>, to: EarState) -> Result<()> {
        let kind = self.kind();
        let State::Headset { wear, .. } = self else {
            return Err(Error::new(
                ErrorCode::WrongKind,
                format!("a {} is not worn; wear takes earbuds", kind.name()),
            ));
        };
        let Some(w) = wear else {
            return Err(Error::invalid("this headset was plugged without ear detection: plug headset --via bluetooth --ear-detection"));
        };
        *w = w.with(side, to);
        Ok(())
    }

    /// Where a kind that can carry a battery keeps it.
    fn battery_slot(&mut self) -> Option<&mut Option<PeripheralBattery>> {
        match self {
            State::Gamepad { battery, .. } | State::Headset { battery, .. } => Some(battery),
            State::Keyboard { .. }
            | State::Mouse { .. }
            | State::Camera { .. }
            | State::Microphone { .. }
            | State::Speaker { .. }
            | State::Storage { .. }
            | State::Serial(_)
            | State::Touchscreen { .. }
            | State::Pen(_)
            | State::SecurityKey { .. }
            | State::Gps(_)
            | State::Sensors(_)
            | State::Battery(_)
            | State::Smartcard { .. }
            | State::Display { .. }
            | State::Printer(_)
            | State::Midi(_)
            | State::Scanner(_)
            | State::Printer3d(_)
            | State::Network(_)
            | State::Bluetooth { .. }
            | State::Ble { .. } => None,
        }
    }

    /// Validate and apply `event`. Returns whether anything changed; an event that changes
    /// nothing (releasing a key that isn't held) is not sent to the backend.
    pub fn apply(&mut self, event: &InputEvent) -> Result<bool> {
        let kind = self.kind();
        let wrong = || {
            Error::new(
                ErrorCode::WrongKind,
                format!(
                    "a {} cannot take a {} event",
                    kind.name(),
                    event_name(event)
                ),
            )
        };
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
            // An absolute mouse reports where it is with every button and wheel report, so it
            // must have been put somewhere first.
            (State::Mouse { absolute: true, at: None, .. }, InputEvent::MouseButton { .. } | InputEvent::MouseWheel { .. }) => {
                Err(Error::invalid("an absolute mouse has no position yet: move it --to x,y first"))
            }
            (State::Mouse { held, .. }, InputEvent::MouseButton { button, down }) => Ok(toggle(held, *button, *down)),
            (State::Mouse { absolute: true, .. }, InputEvent::MouseMove { .. }) => {
                Err(Error::new(ErrorCode::WrongKind, "an absolute mouse moves to a point (move <id> --to x,y), not by counts"))
            }
            (State::Mouse { absolute: false, .. }, InputEvent::MouseMoveTo { .. }) => Err(Error::new(
                ErrorCode::WrongKind,
                "a mouse moves by counts, as a real one does; plug one --absolute (a USB tablet) to move it to a point",
            )),
            (State::Mouse { at, .. }, InputEvent::MouseMoveTo { at: to }) => {
                let to = point(*to)?;
                let changed = *at != Some(to);
                *at = Some(to);
                Ok(changed)
            }
            (State::Mouse { .. }, InputEvent::MouseMove { dx, dy } | InputEvent::MouseWheel { dx, dy }) => {
                Ok(*dx != 0 || *dy != 0)
            }
            (State::Gamepad { model, held, .. }, InputEvent::PadButton { button, down }) => {
                let button = &model.resolve(*button);
                if !model.has(*button) {
                    let valid: Vec<_> = GamepadButton::ALL.iter().filter(|b| model.has(**b)).map(|b| b.name()).collect();
                    return Err(Error::invalid(format!("a {} gamepad has no {} button", model.name(), button.name())).with_details(json!({ "valid": valid })));
                }
                Ok(toggle(held, *button, *down))
            }
            (State::Gamepad { model, motion, .. }, InputEvent::Motion(next)) => {
                let Some(motion) = motion else {
                    return Err(Error::new(ErrorCode::WrongKind, format!("a {} gamepad has no motion sensors; these do: {}", model.name(), GamepadModel::names_of(GamepadModel::has_motion))));
                };
                for (values, sensor) in [(&next.accel, crate::Sensor::Accel), (&next.gyro, crate::Sensor::Gyro)] {
                    if values.iter().any(|v| !v.is_finite() || v.abs() > sensor.limit()) {
                        return Err(Error::invalid(format!("{} readings are within ±{}", sensor.name(), sensor.limit())));
                    }
                }
                let changed = motion != next;
                *motion = *next;
                Ok(changed)
            }
            (State::Gamepad { model, touchpad, .. }, InputEvent::Touch { points }) => {
                let Some(touchpad) = touchpad else {
                    return Err(Error::new(ErrorCode::WrongKind, format!("a {} gamepad has no touchpad; these do: {}", model.name(), GamepadModel::names_of(GamepadModel::has_touchpad))));
                };
                if points[PAD_TOUCHES..].iter().any(Option::is_some) {
                    return Err(Error::invalid(format!("a gamepad's touchpad tracks {PAD_TOUCHES} fingers, 0 and 1")));
                }
                for p in points.iter().flatten() {
                    point(*p)?;
                }
                let next: [Option<Point>; PAD_TOUCHES] = std::array::from_fn(|i| points[i]);
                let changed = *touchpad != next;
                *touchpad = next;
                Ok(changed)
            }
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
            (State::Headset { held, .. }, InputEvent::HeadsetButton { button, down }) => Ok(toggle(held, *button, *down)),
            (State::Touchscreen { contacts }, InputEvent::Touch { points }) => {
                for p in points.iter().flatten() {
                    point(*p)?;
                }
                let changed = contacts != points;
                *contacts = *points;
                Ok(changed)
            }
            (State::Pen(pen), InputEvent::Pen(next)) => {
                let next = valid_pen(*next)?;
                let changed = *pen != next;
                *pen = next;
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
                keys.into_iter()
                    .map(|key| InputEvent::Key { key, down: false })
                    .collect()
            }
            State::Mouse { held, .. } => held
                .iter()
                .map(|&button| InputEvent::MouseButton {
                    button,
                    down: false,
                })
                .collect(),
            // Hanging up last, as a person lets go of the volume button before ending the call.
            State::Headset { held, .. } => {
                let mut buttons: Vec<_> = held.iter().copied().collect();
                buttons.sort_by_key(|b| *b == HeadsetButton::Hook);
                buttons
                    .into_iter()
                    .map(|button| InputEvent::HeadsetButton {
                        button,
                        down: false,
                    })
                    .collect()
            }
            State::Gamepad {
                held,
                left_stick,
                right_stick,
                left_trigger,
                right_trigger,
                touchpad,
                ..
            } => {
                let mut events: Vec<_> = held
                    .iter()
                    .map(|&button| InputEvent::PadButton {
                        button,
                        down: false,
                    })
                    .collect();
                // Fingers lift; the motion sensors keep reading how the pad lies, as a sensor
                // hub's do.
                if touchpad.is_some_and(|t| t.iter().any(Option::is_some)) {
                    events.push(InputEvent::Touch {
                        points: [None; MAX_TOUCHES],
                    });
                }
                for (stick, at) in [(Stick::Left, left_stick), (Stick::Right, right_stick)] {
                    if *at != [0.0, 0.0] {
                        events.push(InputEvent::Stick {
                            stick,
                            x: 0.0,
                            y: 0.0,
                        });
                    }
                }
                for (trigger, at) in [
                    (Trigger::Left, left_trigger),
                    (Trigger::Right, right_trigger),
                ] {
                    if *at != 0.0 {
                        events.push(InputEvent::Trigger {
                            trigger,
                            value: 0.0,
                        });
                    }
                }
                events
            }
            State::Touchscreen { contacts } => {
                if contacts.iter().any(Option::is_some) {
                    vec![InputEvent::Touch {
                        points: [None; MAX_TOUCHES],
                    }]
                } else {
                    Vec::new()
                }
            }
            // Lift, then take the pen away, as a hand does.
            State::Pen(pen) => {
                let mut events = Vec::new();
                if pen.touching {
                    events.push(InputEvent::Pen(PenState {
                        touching: false,
                        pressure: 0.0,
                        ..*pen
                    }));
                }
                if *pen != PenState::default() {
                    events.push(InputEvent::Pen(PenState::default()));
                }
                events
            }
            State::Camera { .. }
            | State::Microphone { .. }
            | State::Speaker { .. }
            | State::Storage { .. }
            | State::Serial(_)
            | State::SecurityKey { .. }
            | State::Gps(_)
            | State::Sensors(_)
            | State::Battery(_)
            | State::Smartcard { .. }
            | State::Display { .. }
            | State::Printer(_)
            | State::Midi(_)
            | State::Scanner(_)
            | State::Printer3d(_)
            | State::Network(_)
            | State::Bluetooth { .. }
            | State::Ble { .. } => Vec::new(),
        }
    }
}

/// The kinds that take `--battery`, for messages.
pub fn battery_kinds() -> String {
    DeviceKind::ALL
        .iter()
        .filter(|k| k.carries_battery())
        .map(|k| k.name())
        .collect::<Vec<_>>()
        .join(", ")
}

/// A screen point, checked to be on the screen.
pub fn point(p: Point) -> Result<Point> {
    if p.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)) {
        Ok(p)
    } else {
        Err(Error::invalid(format!(
            "{},{} is off the screen: x and y are 0..1 of its width and height",
            p[0], p[1]
        )))
    }
}

/// A pen state, checked: on the screen, pressure 0..1 and only while touching, tilt within ±90°.
fn valid_pen(pen: PenState) -> Result<PenState> {
    match pen.at {
        Some(at) => {
            point(at)?;
        }
        None if pen.touching => {
            return Err(Error::invalid(
                "a pen touching the screen must be somewhere on it",
            ))
        }
        None => {}
    }
    unit(pen.pressure, 0.0)?;
    // Rejected rather than zeroed: backends report the event as given, so it must already be
    // the state the device is in.
    if !pen.touching && pen.pressure != 0.0 {
        return Err(Error::invalid("a pen off the screen has no pressure"));
    }
    if pen.tilt.iter().any(|t| !t.is_finite() || t.abs() > 90.0) {
        return Err(Error::invalid(format!(
            "tilt {},{} is outside -90..90 degrees",
            pen.tilt[0], pen.tilt[1]
        )));
    }
    Ok(pen)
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
        InputEvent::MouseMoveTo { .. } => "mouse move to a point",
        InputEvent::MouseWheel { .. } => "scroll",
        InputEvent::PadButton { .. } => "gamepad button",
        InputEvent::Stick { .. } => "stick",
        InputEvent::Trigger { .. } => "trigger",
        InputEvent::HeadsetButton { .. } => "headset button",
        InputEvent::Touch { .. } => "touch",
        InputEvent::Pen(_) => "pen",
        InputEvent::Motion(_) => "motion",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absolute_and_relative_mice_move_their_own_way() {
        let mut rel = State::new(DeviceKind::Mouse);
        assert!(rel.apply(&InputEvent::MouseMove { dx: 3, dy: 0 }).unwrap());
        assert_eq!(
            rel.apply(&InputEvent::MouseMoveTo { at: [0.5, 0.5] })
                .unwrap_err()
                .code,
            ErrorCode::WrongKind
        );
        assert_eq!(
            serde_json::to_value(&rel).unwrap(),
            json!({ "kind": "mouse", "held": [] })
        );

        let mut abs = State::Mouse {
            held: BTreeSet::new(),
            absolute: true,
            at: None,
        };
        let click = InputEvent::MouseButton {
            button: MouseButton::Left,
            down: true,
        };
        assert_eq!(abs.apply(&click).unwrap_err().code, ErrorCode::InvalidArgs);
        assert_eq!(
            abs.apply(&InputEvent::MouseMove { dx: 3, dy: 0 })
                .unwrap_err()
                .code,
            ErrorCode::WrongKind
        );
        assert!(abs
            .apply(&InputEvent::MouseMoveTo { at: [1.5, 0.5] })
            .is_err());
        assert!(abs
            .apply(&InputEvent::MouseMoveTo { at: [0.25, 0.75] })
            .unwrap());
        assert!(!abs
            .apply(&InputEvent::MouseMoveTo { at: [0.25, 0.75] })
            .unwrap());
        assert!(abs.apply(&click).unwrap());
        assert_eq!(
            serde_json::to_value(&abs).unwrap(),
            json!({ "kind": "mouse", "held": ["left"], "absolute": true, "at": [0.25, 0.75] })
        );
    }

    #[test]
    fn rollover_limit() {
        let mut s = State::new(DeviceKind::Keyboard);
        for key in [Key::A, Key::B, Key::C, Key::D, Key::E, Key::F] {
            assert!(s.apply(&InputEvent::Key { key, down: true }).unwrap());
        }
        assert!(s
            .apply(&InputEvent::Key {
                key: Key::LeftShift,
                down: true
            })
            .unwrap());
        assert!(s
            .apply(&InputEvent::Key {
                key: Key::G,
                down: true
            })
            .is_err());
    }

    #[test]
    fn wrong_kind() {
        let mut s = State::new(DeviceKind::Mouse);
        let err = s
            .apply(&InputEvent::Key {
                key: Key::A,
                down: true,
            })
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::WrongKind);
    }

    #[test]
    fn touches_and_pens() {
        let mut s = State::new(DeviceKind::Touchscreen);
        let mut points = [None; MAX_TOUCHES];
        points[0] = Some([0.25, 0.5]);
        points[3] = Some([1.0, 0.0]);
        assert!(s.apply(&InputEvent::Touch { points }).unwrap());
        assert!(
            !s.apply(&InputEvent::Touch { points }).unwrap(),
            "the same frame changes nothing"
        );
        assert_eq!(
            serde_json::to_value(&s).unwrap(),
            json!({ "kind": "touchscreen", "contacts": { "0": [0.25, 0.5], "3": [1.0, 0.0] } })
        );
        points[1] = Some([1.5, 0.0]);
        assert!(
            s.apply(&InputEvent::Touch { points }).is_err(),
            "off the screen"
        );
        for e in s.release_all() {
            s.apply(&e).unwrap();
        }
        assert_eq!(s, State::new(DeviceKind::Touchscreen));

        let mut p = State::new(DeviceKind::Pen);
        let down = PenState {
            at: Some([0.5, 0.5]),
            touching: true,
            pressure: 0.7,
            tilt: [10.0, -5.0],
            barrel: true,
            eraser: false,
        };
        assert!(p.apply(&InputEvent::Pen(down)).unwrap());
        assert!(
            p.apply(&InputEvent::Pen(PenState { at: None, ..down }))
                .is_err(),
            "touching nowhere"
        );
        assert!(p
            .apply(&InputEvent::Pen(PenState {
                tilt: [91.0, 0.0],
                ..down
            }))
            .is_err());
        assert!(p
            .apply(&InputEvent::Pen(PenState {
                pressure: 1.5,
                ..down
            }))
            .is_err());
        assert!(
            p.apply(&InputEvent::Pen(PenState {
                touching: false,
                ..down
            }))
            .is_err(),
            "pressure off the screen"
        );
        p.apply(&InputEvent::Pen(down)).unwrap();
        let events = p.release_all();
        assert_eq!(events.len(), 2, "lift, then away: {events:?}");
        for e in events {
            p.apply(&e).unwrap();
        }
        assert_eq!(p, State::new(DeviceKind::Pen));
    }

    #[test]
    fn release_all_centers_gamepad() {
        let mut s = State::new(DeviceKind::Gamepad);
        s.apply(&InputEvent::Stick {
            stick: Stick::Left,
            x: 0.5,
            y: 1.0,
        })
        .unwrap();
        s.apply(&InputEvent::PadButton {
            button: GamepadButton::A,
            down: true,
        })
        .unwrap();
        let events = s.release_all();
        for e in &events {
            s.apply(e).unwrap();
        }
        assert_eq!(s, State::new(DeviceKind::Gamepad));
    }

    #[test]
    fn a_battery_is_set_only_on_a_device_plugged_with_one() {
        for &kind in DeviceKind::ALL {
            assert_eq!(
                State::plugged(kind, true).is_ok(),
                kind.carries_battery(),
                "{kind:?}"
            );
            assert_eq!(State::plugged(kind, false).unwrap(), State::new(kind));
        }
        let low = PeripheralBattery {
            level: 15,
            plugged: false,
            charging: false,
        };
        let mut pad = State::plugged(DeviceKind::Gamepad, true).unwrap();
        assert_eq!(pad.battery(), Some(PeripheralBattery::default()));
        pad.set_battery(low).unwrap();
        assert_eq!(pad.battery(), Some(low));
        assert_eq!(serde_json::to_value(&pad).unwrap()["battery"]["level"], 15);
        let mut plain = State::new(DeviceKind::Gamepad);
        assert_eq!(
            plain.set_battery(low).unwrap_err().code,
            ErrorCode::InvalidArgs
        );
        assert!(
            serde_json::to_value(&plain)
                .unwrap()
                .get("battery")
                .is_none(),
            "no battery, no field"
        );
        assert_eq!(
            State::new(DeviceKind::Mouse)
                .set_battery(low)
                .unwrap_err()
                .code,
            ErrorCode::WrongKind
        );
        let mut headset = State::plugged(DeviceKind::Headset, true).unwrap();
        headset.set_battery(low).unwrap();
        assert_eq!(headset.battery(), Some(low));
    }

    #[test]
    fn a_headset_holds_its_hook_until_released_last() {
        let mut s = State::new(DeviceKind::Headset);
        assert!(s
            .apply(&InputEvent::HeadsetButton {
                button: HeadsetButton::Hook,
                down: true
            })
            .unwrap());
        assert!(s
            .apply(&InputEvent::HeadsetButton {
                button: HeadsetButton::VolumeUp,
                down: true
            })
            .unwrap());
        assert!(!s
            .apply(&InputEvent::HeadsetButton {
                button: HeadsetButton::Hook,
                down: true
            })
            .unwrap());
        assert_eq!(
            serde_json::to_value(&s).unwrap(),
            json!({ "kind": "headset", "held": ["hook", "volume-up"], "source": "silence", "recording": false })
        );
        assert_eq!(
            s.apply(&InputEvent::Key {
                key: Key::A,
                down: true
            })
            .unwrap_err()
            .code,
            ErrorCode::WrongKind
        );
        let events = s.release_all();
        assert_eq!(
            events.last(),
            Some(&InputEvent::HeadsetButton {
                button: HeadsetButton::Hook,
                down: false
            }),
            "{events:?}"
        );
        for e in events {
            s.apply(&e).unwrap();
        }
        assert_eq!(s, State::new(DeviceKind::Headset));
    }

    #[test]
    fn each_gamepad_model_has_its_own_buttons_motion_touchpad_and_battery() {
        let mut ds = State::gamepad(GamepadModel::DualSense, false).unwrap();
        assert_eq!(
            ds.battery(),
            Some(PeripheralBattery::default()),
            "a DualSense always has its battery"
        );
        assert!(ds
            .apply(&InputEvent::PadButton {
                button: GamepadButton::MicMute,
                down: true
            })
            .unwrap());
        ds.apply(&InputEvent::PadButton {
            button: GamepadButton::Share,
            down: true,
        })
        .unwrap();
        assert!(
            matches!(&ds, State::Gamepad { held, .. } if held.contains(&GamepadButton::Back)),
            "a PlayStation pad's share is its select button"
        );
        assert_eq!(
            ds.apply(&InputEvent::PadButton {
                button: GamepadButton::Paddle1,
                down: true
            })
            .unwrap_err()
            .code,
            ErrorCode::InvalidArgs
        );
        let mut points = [None; MAX_TOUCHES];
        points[1] = Some([0.25, 0.5]);
        assert!(ds.apply(&InputEvent::Touch { points }).unwrap());
        points[2] = Some([0.5, 0.5]);
        assert_eq!(
            ds.apply(&InputEvent::Touch { points }).unwrap_err().code,
            ErrorCode::InvalidArgs,
            "two fingers at most"
        );
        let tilted = Motion {
            accel: [0.0, -crate::G, 0.0],
            gyro: [0.0, 0.0, 90.0],
        };
        assert!(ds.apply(&InputEvent::Motion(tilted)).unwrap());
        let v = serde_json::to_value(&ds).unwrap();
        assert_eq!(
            (v["model"].as_str(), &v["touchpad"], &v["motion"]["gyro"]),
            (
                Some("dualsense"),
                &json!({ "1": [0.25, 0.5] }),
                &json!([0.0, 0.0, 90.0])
            )
        );
        let rest = ds.release_all();
        assert!(rest.contains(&InputEvent::Touch {
            points: [None; MAX_TOUCHES]
        }));
        assert!(
            !rest.iter().any(|e| matches!(e, InputEvent::Motion(_))),
            "motion is how the pad lies, not something held"
        );

        let valid = |model: GamepadModel| {
            let extra = |b: &&GamepadButton| model.has(**b) && !GamepadModel::Xbox360.has(**b);
            GamepadButton::ALL
                .iter()
                .filter(extra)
                .map(|b| b.name())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            valid(GamepadModel::Generic),
            ["share", "mic", "touchpad", "p1", "p2", "p3", "p4"],
            "the generic pad's report has no more"
        );
        assert_eq!(
            valid(GamepadModel::DualSenseEdge),
            ["mic", "touchpad", "p1", "p3", "fn1", "fn2"]
        );
        assert_eq!(valid(GamepadModel::Switch2Pro), ["share", "p1", "p3", "c"]);
        assert_eq!(
            valid(GamepadModel::SteamController),
            [
                "p1",
                "p2",
                "p3",
                "p4",
                "quick-access",
                "left-pad",
                "right-pad"
            ]
        );
        assert_eq!(
            GamepadModel::names_of(GamepadModel::has_touchpad),
            "dualsense, dualsense-edge, dualshock4, steam-controller"
        );

        let mut x = State::gamepad(GamepadModel::Xbox360, false).unwrap();
        assert_eq!(
            x.apply(&InputEvent::Motion(Motion::default()))
                .unwrap_err()
                .code,
            ErrorCode::WrongKind
        );
        assert_eq!(
            x.apply(&InputEvent::PadButton {
                button: GamepadButton::Share,
                down: true
            })
            .unwrap_err()
            .code,
            ErrorCode::InvalidArgs
        );
        assert_eq!(
            State::gamepad(GamepadModel::XboxSeries, true)
                .unwrap_err()
                .code,
            ErrorCode::Unsupported
        );
        let err = x.set_battery(PeripheralBattery::default()).unwrap_err();
        assert_eq!(err.code, ErrorCode::Unsupported);
        assert!(
            !err.message.contains("--battery"),
            "the Xbox models refuse --battery, so the error says why instead: {}",
            err.message
        );
        assert_eq!(
            State::gamepad(GamepadModel::Generic, false).unwrap(),
            State::new(DeviceKind::Gamepad)
        );
        assert!(serde_json::to_value(State::new(DeviceKind::Gamepad))
            .unwrap()
            .get("model")
            .is_none());
    }
}
