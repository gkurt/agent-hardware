//! What the CLI sends the daemon: one newline-terminated JSON [`Request`] per connection,
//! answered by one newline-terminated [`crate::Envelope`].
//!
//! Inputs whose meaning depends on the device kind (`press kbd1 ctrl+c` vs `press pad1 a`)
//! travel as strings and are parsed by the daemon, which knows the kind.

use crate::Point;
use serde::{Deserialize, Serialize};

// One request is parsed per connection and handled once, so `Plug`'s size costs nothing
// worth boxing it for.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "kebab-case")]
pub enum Request {
    Status,
    Plug {
        kind: String,
        /// `auto`, `usb` or `uinput`.
        via: String,
        id: Option<String>,
        name: Option<String>,
        vendor_id: Option<u16>,
        product_id: Option<u16>,
        /// Camera frame size, `WIDTHxHEIGHT`; storage capacity, `64M`.
        size: Option<String>,
        fps: Option<u16>,
        /// Storage: a directory whose files the new disk holds (absolute).
        #[serde(default)]
        from: Option<String>,
        /// Storage: an existing disk image to serve instead of a new one (absolute).
        #[serde(default)]
        image: Option<String>,
        /// Storage: refuse the host's writes.
        #[serde(default)]
        read_only: bool,
        /// Plug into this VM's guest instead of the host.
        #[serde(default)]
        vm: Option<String>,
        /// Security key: a PIN already set. Smart card: its PIN (default 123456).
        #[serde(default)]
        pin: Option<String>,
        /// Security key: `auto` touches every request, `manual` waits for `approve`.
        #[serde(default)]
        presence: Option<String>,
        /// Smart card: a certificate for its authentication slot (PEM or DER, absolute path).
        #[serde(default)]
        cert: Option<String>,
        /// Smart card: the certificate's private key, P-256 or RSA-2048 (PEM or DER, absolute
        /// path).
        #[serde(default)]
        key: Option<String>,
        /// Smart card: the key it makes, `p256` (default) or `rsa2048`.
        #[serde(default)]
        algorithm: Option<String>,
        /// Display: the native refresh rate, Hz.
        #[serde(default)]
        refresh: Option<u32>,
        /// Gamepad: an Xbox 360 controller, for XInput; the same as `model: "xbox360"`.
        #[serde(default)]
        xinput: bool,
        /// Gamepad: which controller it is (`GamepadModel`'s names): `generic` (default),
        /// `xbox360`, `xbox-series`, `xbox-elite2`, `dualsense`, `dualsense-edge`,
        /// `dualshock4`, `switch-pro`, `switch2-pro`, `steam-controller`.
        #[serde(default)]
        model: Option<String>,
        /// Mouse: absolute positions (a USB tablet) instead of relative motion.
        #[serde(default)]
        absolute: bool,
        /// Gamepad: a battery of its own, whose charge `battery` sets and the host reads.
        #[serde(default)]
        battery: bool,
        /// MIDI: how many ports, 1-16 (default 1).
        #[serde(default)]
        ports: Option<u8>,
        /// Printer: a scanner too, as a multifunction printer is (eSCL on the same IPP over
        /// USB interfaces).
        #[serde(default)]
        scanner: bool,
        /// Microphone or speaker: make it the OS's default once plugged (see `Configure`).
        #[serde(default)]
        default: bool,
        /// With `default`: `all` (or `None`), `console`, `multimedia`, `communications`,
        /// `alerts`.
        #[serde(default)]
        role: Option<String>,
        /// Display: where it goes, its mode, and whether it is the primary (see `Configure`).
        #[serde(default)]
        placement: crate::PlacementArgs,
        /// Network adapter: its routing, subnet, IP versions, MAC address and loss seed.
        #[serde(default)]
        network: crate::NetworkArgs,
        /// BLE peripheral: its GATT services, a preset (`heart-rate`, `battery`,
        /// `thermometer`, `uart`) or a JSON file (absolute path).
        #[serde(default)]
        gatt: Option<String>,
        /// BLE peripheral: the id of the Bluetooth adapter it is in range of. Without it, the
        /// session's only adapter.
        #[serde(default)]
        adapter: Option<String>,
        /// BLE peripheral: the input and output it pairs with (`none`, the default; `display`;
        /// `yes-no`; `keyboard`; `keyboard-display`).
        #[serde(default)]
        io: Option<String>,
        /// BLE peripheral: pair by legacy pairing only, without LE Secure Connections.
        #[serde(default)]
        legacy: bool,
        /// Bluetooth headset: earbuds that tell the host where each is, as AirPods do.
        #[serde(default)]
        ear_detection: bool,
    },
    Unplug {
        device: Option<String>,
        all: bool,
    },
    List,
    Get {
        device: String,
    },
    /// Tap: hold every target in order, then release in reverse.
    Press {
        device: String,
        target: String,
        hold_ms: u64,
        count: u32,
    },
    Hold {
        device: String,
        target: String,
    },
    /// `target: None` releases everything and centers analog controls.
    Release {
        device: String,
        target: Option<String>,
    },
    Type {
        device: String,
        text: String,
        delay_ms: u64,
        /// The layout the OS reads the keyboard through (default us).
        #[serde(default)]
        layout: Option<String>,
    },
    Move {
        device: String,
        dx: i32,
        dy: i32,
        /// An absolute mouse's point; `dx` and `dy` are 0 with it.
        #[serde(default)]
        to: Option<Point>,
    },
    Scroll {
        device: String,
        dx: i32,
        dy: i32,
    },
    Stick {
        device: String,
        stick: String,
        x: f32,
        y: f32,
    },
    Trigger {
        device: String,
        trigger: String,
        value: f32,
    },
    /// What a camera shows (`bars`, `color:<color>`, an image or a video) or a microphone hears
    /// (`silence`, `tone[:hz]`, `noise`, an audio file). Paths are absolute.
    Feed {
        device: String,
        source: String,
        /// Repeat an audio file instead of playing it once. Camera videos always loop.
        #[serde(default)]
        looped: bool,
    },
    /// Start recording what a speaker plays or a display shows (`stop: false`), or stop and
    /// report it, saving a WAV file (speaker) or a video (display) to `out` (absolute) if given.
    Record {
        device: String,
        #[serde(default)]
        stop: bool,
        #[serde(default)]
        out: Option<String>,
        /// A display's frames a second; `None` for the default.
        #[serde(default)]
        fps: Option<u32>,
    },
    /// The files on a storage device's disk, copied to `out` (absolute) if given.
    Files {
        device: String,
        #[serde(default)]
        out: Option<String>,
    },
    /// Bytes for the host to read from a serial port: text with C escapes, or hex.
    Send {
        device: String,
        data: String,
        #[serde(default)]
        hex: bool,
    },
    /// What the host wrote to a serial port since the last read, waiting up to `wait_ms` for
    /// the first byte; at most `max` bytes.
    Read {
        device: String,
        #[serde(default)]
        wait_ms: u64,
        #[serde(default)]
        max: Option<usize>,
    },
    /// Wait until what the host wrote contains `pattern` (text with C escapes, or a regex),
    /// and consume up to the end of the match. On a MIDI device or a network adapter, until a
    /// message's or event's line matches, consuming through it.
    Expect {
        device: String,
        pattern: String,
        #[serde(default)]
        regex: bool,
        timeout_ms: u64,
    },
    /// Save what a display shows as a PNG (absolute path), once the OS has set a mode and,
    /// with `settle_ms`, has sent no update for that long; waiting up to `timeout_ms`.
    Screenshot {
        device: String,
        out: String,
        #[serde(default)]
        settle_ms: u64,
        timeout_ms: u64,
    },
    /// Touch a security key for the request waiting on it (`--presence manual`), or refuse it,
    /// waiting up to `timeout_ms` for one to come.
    Approve {
        device: String,
        #[serde(default)]
        deny: bool,
        timeout_ms: u64,
    },
    /// Raise or drop a serial port's status lines (`dcd`, `dsr=off`, ...) and report one-off
    /// events (`break`, `framing`, `parity`, `overrun`).
    Signal {
        device: String,
        signals: Vec<String>,
    },
    /// Put a GPS receiver at the first point (`lat,lon`), travelling through the rest at
    /// `speed`; or take its fix away (`lost`). Values left out keep their current setting.
    Position {
        device: String,
        #[serde(default)]
        points: Vec<String>,
        #[serde(default)]
        alt: Option<f64>,
        /// Metres a second.
        #[serde(default)]
        speed: Option<f64>,
        /// Degrees clockwise from true north.
        #[serde(default)]
        heading: Option<f64>,
        #[serde(default)]
        satellites: Option<u8>,
        #[serde(default)]
        hdop: Option<f64>,
        #[serde(default)]
        lost: bool,
    },
    /// Set what one sensor of a sensor hub reads: `accel x y z` (m/s², or a pose), `gyro x y
    /// z` (°/s), `magnet x y z` (µT), `light lux`.
    Sensor {
        device: String,
        sensor: String,
        values: Vec<String>,
    },
    /// Set a battery's charge (percent), charger and time left; values left out keep their
    /// current setting, or follow from the rest.
    Battery {
        device: String,
        #[serde(default)]
        level: Option<f32>,
        #[serde(default)]
        plugged: Option<bool>,
        #[serde(default)]
        charging: Option<bool>,
        #[serde(default)]
        minutes: Option<u32>,
        /// Go ahead even though the host OS would take its critical battery action.
        #[serde(default)]
        allow_critical: bool,
    },
    /// Put earbuds in the ears, out of them or in the case: `to` is `in`, `out` or `case`, and
    /// `side` is `left` or `right`, or both without it.
    Wear {
        device: String,
        to: String,
        #[serde(default)]
        side: Option<String>,
    },
    /// Set a printer's conditions: `out-of-paper`, `jam`, `offline`, `toner-low`, each as a
    /// name or `name=off`, or `ready` to clear them all.
    Printer {
        device: String,
        conditions: Vec<String>,
    },
    /// Set a 3D printer's conditions, its speed or its volume, or press pause, resume or
    /// cancel on it (`Printer3dState::with`'s words).
    Printer3d {
        device: String,
        words: Vec<String>,
    },
    /// The jobs a printer received; with `out` (an absolute directory), each one's document,
    /// and a PNG of each raster page, saved there. `job` keeps to one job.
    Jobs {
        device: String,
        #[serde(default)]
        out: Option<String>,
        #[serde(default)]
        job: Option<u32>,
    },
    /// Send MIDI messages for the host to read, from words: `note-on C4 [velocity]`,
    /// `note-off C4`, `cc 7 100`, `program 5`, `bend 2000`, `aftertouch 64`, `sysex f0 .. f7`,
    /// `raw 90 3c 64`, `clock`, ... (`agent_hardware_core::parse_command`). `channel` is
    /// 1-16 and `port` 1-based; both default to 1.
    Midi {
        device: String,
        message: Vec<String>,
        #[serde(default)]
        channel: Option<u8>,
        #[serde(default)]
        velocity: Option<u8>,
        #[serde(default)]
        port: Option<u8>,
    },
    /// Play a score on a MIDI device: notes, chords and rests, each `ms` long unless it says
    /// otherwise (`agent_hardware_core::parse_score`).
    Play {
        device: String,
        score: String,
        ms: u64,
        #[serde(default)]
        channel: Option<u8>,
        #[serde(default)]
        velocity: Option<u8>,
        #[serde(default)]
        port: Option<u8>,
    },
    /// Set a scanner's conditions: `jam`, `cover-open`, `offline`, each as a name or
    /// `name=off`, or `ready` to clear them all. Also a printer plugged with `--scanner`.
    Scanner {
        device: String,
        conditions: Vec<String>,
    },
    /// Set a network adapter's link or rules, from words: conditions (`down`, `up`,
    /// `latency=200 loss=1`, `ready`), `host <name> [<address>...]`, `dns <name> <answer>`,
    /// `flow <target>[:port] <action>`, `http <url> [flags]`, `portal open|closed`, or
    /// `clear [hosts|dns|flows|http]` (`agent_hardware_core::NetworkState::with`).
    Network {
        device: String,
        words: Vec<String>,
    },
    /// Change a BLE peripheral while a host uses it: `BleCommand`'s words.
    Ble {
        device: String,
        words: Vec<String>,
    },
    /// Put paper in a scanner: `sources` on the glass (one) or, with `adf`, stacked in the
    /// feeder, replacing what was there. Each is an absolute path to a PNG, JPEG or PDF (every
    /// page of it), `test-page` or `blank`. None puts the test page on the glass, or empties
    /// the feeder.
    Load {
        device: String,
        #[serde(default)]
        sources: Vec<String>,
        #[serde(default)]
        adf: bool,
    },
    /// The scans a scanner made; with `out` (an absolute directory), each delivered page saved
    /// there as the host received it. `job` keeps to one scan.
    Scans {
        device: String,
        #[serde(default)]
        out: Option<String>,
        #[serde(default)]
        job: Option<u32>,
    },
    /// Put the card into a smart card reader, or take it out: `insert` or `remove`.
    Card {
        device: String,
        action: String,
    },
    /// Touch a touchscreen (or a pen's tip) at a point, hold, lift; `count` times.
    Tap {
        device: String,
        at: Point,
        hold_ms: u64,
        count: u32,
    },
    /// Drag along a path of points in `ms`: a touchscreen with `fingers` side by side,
    /// `spacing` apart across the screen; a pen at `pressure`.
    Swipe {
        device: String,
        points: Vec<Point>,
        ms: u64,
        fingers: u8,
        spacing: f32,
        pressure: f32,
    },
    /// Two fingers about `center`, `angle` degrees from horizontal, moving from `from` apart
    /// to `to` apart (fractions of the screen's width) in `ms`: below 1 a pinch, above a spread.
    Pinch {
        device: String,
        center: Point,
        from: f32,
        to: f32,
        ms: u64,
        angle: f32,
    },
    /// One finger of a touchscreen: `down` or `move` to a point, or `up`.
    Touch {
        device: String,
        action: String,
        at: Option<Point>,
        finger: u8,
    },
    /// A pen: `hover` or `down` at a point, `move` it, lift it `up`, or take it `away`. Options
    /// left out keep their current value.
    Pen {
        device: String,
        action: String,
        at: Option<Point>,
        pressure: Option<f32>,
        tilt: Option<[f32; 2]>,
        barrel: Option<bool>,
        eraser: Option<bool>,
    },
    /// Boot a QEMU guest from a disk image (absolute path).
    VmStart {
        name: Option<String>,
        image: String,
        /// `2G`, `4096M`.
        memory: Option<String>,
        cpus: Option<u32>,
        /// Write to the image; by default writes go to a throwaway overlay.
        #[serde(default)]
        persist: bool,
        /// The guest's OS, which decides its hardware and seed disk: `linux` (default) or
        /// `windows`.
        #[serde(default)]
        os: Option<String>,
        /// cloud-init user-data file, or a Windows answer file (absolute), for the seed disk.
        #[serde(default)]
        user_data: Option<String>,
        /// Windows: the QEMU guest agent's installer (absolute), for the seed disk.
        #[serde(default)]
        guest_agent: Option<String>,
        /// Attach no seed disk.
        #[serde(default)]
        no_seed: bool,
        /// An ISO for the guest's CD drive (absolute).
        #[serde(default)]
        cdrom: Option<String>,
        /// `auto`, `kvm` or `tcg`.
        accel: String,
    },
    /// Power a VM off (and unplug its devices), or all of them.
    VmStop {
        name: Option<String>,
        #[serde(default)]
        all: bool,
    },
    VmList,
    /// A VM, its console's last lines, and whether its guest agent answers.
    VmGet {
        name: String,
    },
    /// Wait until the VM's guest agent answers.
    VmWait {
        name: String,
        timeout_ms: u64,
    },
    /// Run a program in the guest through its guest agent.
    VmExec {
        name: String,
        /// The program, then its arguments.
        argv: Vec<String>,
        timeout_ms: u64,
    },
    /// Save the guest's screen as a PNG (absolute path).
    VmScreenshot {
        name: String,
        out: String,
    },
    /// Change a host setting about a device this daemon plugged: make a microphone or
    /// speaker the OS's default (`default`, for `role`), place a display (`placement`), or
    /// put back what this daemon changed about it (`reset`).
    Configure {
        device: String,
        #[serde(default)]
        default: bool,
        #[serde(default)]
        role: Option<String>,
        #[serde(default)]
        reset: bool,
        #[serde(default)]
        placement: crate::PlacementArgs,
    },
    /// The OS's sound devices and its defaults, ours and the user's. Changes nothing.
    HostAudio,
    /// The OS's displays, where they are and in which mode, ours and the user's. Changes
    /// nothing.
    HostDisplays,
    /// Unplug everything and exit the daemon.
    Stop,
    /// What the OS and the agent did, in order: entries after seq `since`, for one device or all.
    Timeline {
        #[serde(default)]
        device: Option<String>,
        #[serde(default)]
        since: Option<u64>,
    },
}

impl Request {
    /// The CLI command name this request answers to, as echoed in the envelope.
    pub fn command(&self) -> &'static str {
        match self {
            Request::Status => "status",
            Request::Plug { .. } => "plug",
            Request::Unplug { .. } => "unplug",
            Request::List => "list",
            Request::Get { .. } => "get",
            Request::Press { .. } => "press",
            Request::Hold { .. } => "hold",
            Request::Release { .. } => "release",
            Request::Type { .. } => "type",
            Request::Move { .. } => "move",
            Request::Scroll { .. } => "scroll",
            Request::Stick { .. } => "stick",
            Request::Trigger { .. } => "trigger",
            Request::Feed { .. } => "feed",
            Request::Record { .. } => "record",
            Request::Files { .. } => "files",
            Request::Send { .. } => "send",
            Request::Read { .. } => "read",
            Request::Expect { .. } => "expect",
            Request::Signal { .. } => "signal",
            Request::Approve { .. } => "approve",
            Request::Screenshot { .. } => "screenshot",
            Request::Tap { .. } => "tap",
            Request::Swipe { .. } => "swipe",
            Request::Pinch { .. } => "pinch",
            Request::Touch { .. } => "touch",
            Request::Pen { .. } => "pen",
            Request::Position { .. } => "position",
            Request::Sensor { .. } => "sensor",
            Request::Battery { .. } => "battery",
            Request::Wear { .. } => "wear",
            Request::Card { .. } => "card",
            Request::Midi { .. } => "midi",
            Request::Play { .. } => "play",
            Request::Printer { .. } => "printer",
            Request::Jobs { .. } => "jobs",
            Request::Printer3d { .. } => "printer3d",
            Request::Scanner { .. } => "scanner",
            Request::Network { .. } => "network",
            Request::Ble { .. } => "ble",
            Request::Load { .. } => "load",
            Request::Scans { .. } => "scans",
            Request::VmStart { .. } => "vm start",
            Request::VmStop { .. } => "vm stop",
            Request::VmList => "vm list",
            Request::VmGet { .. } => "vm get",
            Request::VmWait { .. } => "vm wait",
            Request::VmExec { .. } => "vm exec",
            Request::VmScreenshot { .. } => "vm screenshot",
            Request::Configure { .. } => "configure",
            Request::HostAudio => "host audio",
            Request::HostDisplays => "host displays",
            Request::Stop => "stop",
            Request::Timeline { .. } => "timeline",
        }
    }
}
