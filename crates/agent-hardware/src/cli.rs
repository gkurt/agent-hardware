use agent_hardware_core::{NetworkArgs, PlacementArgs, Point, Request};
use clap::{Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(
    name = "agent-hardware",
    version,
    about = "Virtual hardware for AI agents: plug emulated keyboards, mice, gamepads, touchscreens, pens, cameras, microphones, speakers, headsets, USB sticks, serial ports, security keys, GPS receivers, motion and light sensors, batteries, smart cards, displays, printers and scanners into this computer or a QEMU guest and drive them.",
    after_help = "Every command prints one JSON envelope: {version, ok, command, data | error}.\n\
                  Start with `agent-hardware skills get` for the agent guide, or `agent-hardware status`."
)]
pub struct Cli {
    /// Devices belong to a session; each session has its own daemon.
    #[arg(
        long,
        global = true,
        env = "AGENT_HARDWARE_SESSION",
        default_value = "default"
    )]
    pub session: String,

    /// Pretty-print the envelope (the default when stdout is a terminal).
    #[arg(long, global = true)]
    pub pretty: bool,

    #[command(subcommand)]
    pub command: Command,
}

// One Command is parsed a run, so `plug`'s many options cost nothing worth boxing.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Platform, available backends (and how to enable the rest), and the session's devices.
    Status,

    /// Plug in a new virtual device: keyboard, mouse, gamepad, touchscreen, pen, camera,
    /// microphone, speaker, headset (earphones, a microphone and call controls), storage (a USB
    /// stick), serial (a USB serial port), security-key, gps, sensors, battery, smartcard (a
    /// reader with a PIV card), display (a monitor), printer, scanner or midi (a USB MIDI
    /// interface).
    Plug {
        /// keyboard | mouse | gamepad | touchscreen | pen | camera | microphone | speaker | headset | storage | serial | security-key | gps | sensors | battery | smartcard | display | printer | scanner | midi | network | bluetooth | ble | printer3d
        kind: String,
        /// auto | usb | uinput | pty | pulse | dshow | mf | cable | com0com | idd | sendinput |
        /// pointer | diskimage | cgvirtual | hal | cgevent | coremidi | dext | tunnel | vm. `usb` is an emulated USB device the OS's own driver binds to;
        /// Linux: `uinput` is a lighter, visibly virtual input device, `pty` a serial port as a
        /// pseudo-terminal, `pulse` a microphone or speaker in the sound server (PipeWire or
        /// PulseAudio); Windows: `dshow` a DirectShow camera, `mf` a Media Foundation virtual
        /// camera, `cable` a microphone or speaker on a virtual audio cable, `com0com` a serial
        /// port or GPS on a com0com pair, `idd` a monitor on agent-hardware's display driver,
        /// `sendinput` a keyboard or mouse as injected input and `pointer` a touchscreen or pen
        /// as injected pointer input (no device appears for either);
        /// macOS: `pty` a serial port or GPS, `diskimage` a USB stick as an attached disk
        /// image, `cgvirtual` a monitor as a CoreGraphics virtual display, `hal` a microphone
        /// or speaker from agent-hardware's audio plug-in, `cgevent` a keyboard or mouse as
        /// posted input (no device appears), `coremidi` a MIDI device as CoreMIDI virtual
        /// ports, `dext` a network adapter as an Ethernet interface (enN) of agent-hardware's
        /// driver, `tunnel` a network adapter as a packet tunnel (a VPN, utunN); `vm` (with --vm) is the usb device
        /// in a guest. `auto` prefers usb, or vm with --vm.
        #[arg(long, default_value = "auto")]
        via: String,
        /// Device id to use instead of a generated one (kbd1, mouse1, pad1, ...).
        #[arg(long)]
        id: Option<String>,
        /// Product name the OS shows.
        #[arg(long)]
        name: Option<String>,
        /// USB vendor id, hex (default 1209, the pid.codes open-source vendor id; a display's
        /// is 1d50:614d, the id the gud driver binds).
        #[arg(long, value_parser = parse_hex16)]
        vendor_id: Option<u16>,
        /// USB product id, hex.
        #[arg(long, value_parser = parse_hex16)]
        product_id: Option<u16>,
        /// Camera frame size (default 640x480), display native resolution (default 1920x1080),
        /// or storage capacity (default 64M, or what --from needs).
        #[arg(long)]
        size: Option<String>,
        /// Camera frame rate (default 30).
        #[arg(long)]
        fps: Option<u16>,
        /// Display native refresh rate in Hz (default 60).
        #[arg(long)]
        refresh: Option<u32>,
        /// Storage: put a copy of this directory's files on the new disk.
        #[arg(long, conflicts_with = "image")]
        from: Option<String>,
        /// Storage: serve this disk image file instead of a new disk. The host's writes change it.
        #[arg(long)]
        image: Option<String>,
        /// Storage: write-protect the disk.
        #[arg(long)]
        read_only: bool,
        /// Plug into this VM's guest (see `vm start`) instead of this computer.
        #[arg(long)]
        vm: Option<String>,
        /// Security key: a PIN it already has, as a key someone set up. Smart card: its PIN,
        /// 6 to 8 digits (default 123456). A test PIN: other programs on this computer can see
        /// it while plug runs.
        #[arg(long)]
        pin: Option<String>,
        /// Security key: `auto` touches the key for every request; `manual` holds each
        /// request until `approve`.
        #[arg(long)]
        presence: Option<String>,
        /// Smart card: a certificate (PEM or DER) for its authentication slot, instead of a new
        /// self-signed one. Goes with --key.
        #[arg(long, requires = "key")]
        cert: Option<String>,
        /// Smart card: the certificate's private key, P-256 or RSA-2048 (PEM or DER: PKCS #8,
        /// SEC1 or PKCS #1).
        #[arg(long, requires = "cert")]
        key: Option<String>,
        /// Smart card: the key it makes, `p256` (default) or `rsa2048`. Windows' built-in PIV
        /// driver uses only RSA keys, so CNG, certutil and Windows logins need rsa2048.
        #[arg(long, conflicts_with = "key")]
        algorithm: Option<String>,
        /// Gamepad: an Xbox 360 controller instead of a HID gamepad, the same as `--model
        /// xbox360`. Most Windows games read gamepads through XInput, which takes only this
        /// kind; Linux drives it with xpad.
        #[arg(long)]
        xinput: bool,
        /// Gamepad: which controller it is: generic (default, agent-hardware's own HID
        /// gamepad), xbox360, xbox-series, xbox-elite2, dualsense, dualsense-edge, dualshock4,
        /// switch-pro, switch2-pro or steam-controller (the 2026 one).
        /// A model speaks the real controller's USB protocol, with its buttons, motion
        /// sensors, touchpad and battery, so its own driver binds (xpad, hid-playstation,
        /// hid-nintendo, hid-steam); those drivers match the controller's vendor and product
        /// ids, so a model uses them. A device, not uinput: --via usb, --vm, or on macOS
        /// --via iohid, where the Xbox Series and Elite 2 are what they are over Bluetooth
        /// and xbox360 and switch2-pro are refused.
        #[arg(long)]
        model: Option<String>,
        /// Mouse: one that reports absolute positions (a USB tablet, as QEMU calls it), so
        /// `move --to x,y` puts the pointer at a point of the screen; it no longer moves by counts.
        #[arg(long)]
        absolute: bool,
        /// Gamepad or headset: a battery of its own, full when plugged. `battery <id> <percent>` sets its
        /// charge, and the host shows it beside the device (Linux: a power_supply of scope
        /// Device, where the kernel has HID battery support; WSL's has none). Needs a backend with HID reports: usb, iohid or a VM, not uinput.
        #[arg(long)]
        battery: bool,
        /// MIDI: how many ports (USB-MIDI cables), 1-16; default 1. Each is an input and an
        /// output the host lists, and --port picks one.
        #[arg(long)]
        ports: Option<u8>,
        /// Printer: a scanner too, as a multifunction printer is: eSCL beside IPP on the same
        /// IPP over USB interfaces. `load`, `scanner` and `scans` then take the printer.
        #[arg(long)]
        scanner: bool,
        /// Microphone or speaker: make it this computer's default once plugged, as
        /// `configure --default` does. If that fails, the device is unplugged again.
        #[arg(long)]
        default: bool,
        /// With --default: all (default) | console | multimedia | communications | alerts.
        #[arg(long, requires = "default")]
        role: Option<String>,
        #[command(flatten)]
        placement: PlacementFlags,
        #[command(flatten)]
        network: NetworkFlags,
        /// BLE peripheral: its GATT services and what it advertises. A preset (heart-rate,
        /// the default; battery; thermometer; uart) or a JSON file.
        #[arg(long)]
        gatt: Option<String>,
        /// A Bluetooth device (plug ble, or a keyboard, mouse, serial port or headset --via bluetooth):
        /// the adapter it is in range of (an id, as bt1). Without it, the session's only one.
        #[arg(long)]
        adapter: Option<String>,
        /// A Bluetooth device: the input and output it pairs with, which decide how a host
        /// pairs with it. none (the default: Just Works), display (it shows a passkey), yes-no (it
        /// confirms a number), keyboard (a passkey is typed into it), keyboard-display.
        #[arg(long)]
        io: Option<String>,
        /// A BLE device: pair by legacy pairing only, as a Bluetooth 4.0 or 4.1 device does,
        /// not LE Secure Connections.
        #[arg(long)]
        legacy: bool,
        /// Headset --via bluetooth: earbuds that know whether each is in an ear, and tell the
        /// host by AirPods' protocol, so a host takes them for AirPods. `wear` moves them.
        #[arg(long)]
        ear_detection: bool,
    },

    /// Unplug a device, or every device in the session.
    Unplug {
        device: Option<String>,
        #[arg(long, conflicts_with = "device")]
        all: bool,
    },

    /// The session's devices with their state.
    List,

    /// One device: state, where the OS put it, and what the OS told it (e.g. keyboard LEDs).
    Get { device: String },

    /// Tap: hold a key combination or button(s), then release (e.g. ctrl+shift+t, a, left).
    /// A headset's buttons are hook, mute, flash, volume-up, volume-down and play-pause; its
    /// hook is a level, so `hold <id> hook` answers or starts a call and `release` hangs up.
    Press {
        device: String,
        /// Keys or buttons joined by '+'.
        target: String,
        /// How long to hold before releasing.
        #[arg(long, default_value_t = 30)]
        hold_ms: u64,
        /// Repeat the tap this many times.
        #[arg(long, default_value_t = 1)]
        count: u32,
    },

    /// Mouse shortcut for `press <device> <button>`.
    Click {
        device: String,
        #[arg(default_value = "left")]
        button: String,
        #[arg(long, default_value_t = 1)]
        count: u32,
    },

    /// Press and keep holding keys or buttons until `release`.
    Hold { device: String, target: String },

    /// Release held keys or buttons; with no target, release everything and center the sticks.
    Release {
        device: String,
        target: Option<String>,
    },

    /// Type text on a keyboard, through the keyboard layout the OS uses.
    Type {
        device: String,
        text: Option<String>,
        /// Read the text from stdin instead, keeping it out of the process list.
        #[arg(long, conflicts_with = "text")]
        stdin: bool,
        /// The keyboard layout the OS reads this keyboard through: us, gb, de, fr, es, it or tr
        /// (default: this computer's, or us in a VM). A USB keyboard sends keys, not
        /// characters, so typing "z" on a German layout presses the key a US keyboard has "y" on.
        #[arg(long)]
        layout: Option<String>,
        /// Pause between characters.
        #[arg(long, default_value_t = 8)]
        delay_ms: u64,
    },

    /// Move a mouse by a relative amount (+x right, +y down), or an absolute one (`plug mouse
    /// --absolute`) to a point with --to.
    #[command(allow_negative_numbers = true)]
    Move {
        device: String,
        #[arg(required_unless_present = "to")]
        dx: Option<i32>,
        #[arg(required_unless_present = "to")]
        dy: Option<i32>,
        /// x,y, each 0..1 of the screen (0,0 top left): where an absolute mouse puts the pointer.
        #[arg(long, value_parser = parse_point, conflicts_with_all = ["dx", "dy"])]
        to: Option<Point>,
    },

    /// Scroll a mouse wheel by notches (+dy down, +dx right).
    #[command(allow_negative_numbers = true)]
    Scroll {
        device: String,
        dy: i32,
        #[arg(long, default_value_t = 0)]
        dx: i32,
    },

    /// Set a gamepad stick: x and y from -1 to 1, +y up. It stays there until moved again.
    #[command(allow_negative_numbers = true)]
    Stick {
        device: String,
        stick: String,
        x: f32,
        y: f32,
    },

    /// Set a gamepad trigger from 0 (released) to 1 (fully pressed).
    Trigger {
        device: String,
        trigger: String,
        value: f32,
    },

    /// Choose what a camera shows or a microphone (or a headset's) hears.
    ///
    /// Camera: bars (default), color:<#rrggbb|name>, an image, or a video (looped).
    /// Microphone or headset: silence (default), tone[:hz], noise, or an audio file (played once).
    Feed {
        device: String,
        /// A built-in source or a file path. Files are decoded with ffmpeg.
        source: String,
        /// Play an audio file over and over instead of once.
        #[arg(long = "loop")]
        looped: bool,
    },

    /// Record what a speaker (or a headset's earphones) plays or a display shows: start a
    /// recording, then `--stop` it to get its length and level (speaker) or how much the screen
    /// changed (display), and with `--out` a file: a WAV (48 kHz stereo 16-bit) for a speaker
    /// or headset; for a display, a video at
    /// its native size in the format the extension names (mp4, mkv, mov, webm or gif).
    /// Recording a display needs ffmpeg.
    Record {
        device: String,
        /// End the running recording and report it.
        #[arg(long)]
        stop: bool,
        /// Save the stopped recording as this file.
        #[arg(long, requires = "stop")]
        out: Option<String>,
        /// A display's frames a second, 1 to 60 (default 30).
        #[arg(long, conflicts_with = "stop")]
        fps: Option<u32>,
    },

    /// List the files on a storage device's disk, as the host left them; `--out` copies them.
    Files {
        device: String,
        /// Copy every file to this directory (created if missing).
        #[arg(long)]
        out: Option<String>,
    },

    /// Send bytes to a serial port, for the host to read. Text takes C escapes: \r \n \t \0
    /// \e \\ \xHH.
    Send {
        device: String,
        data: String,
        /// The data is hex digits ("41 54 0d") instead of text.
        #[arg(long)]
        hex: bool,
    },

    /// What the host wrote to a serial port, or the MIDI messages it played to a MIDI device,
    /// since the last read or expect.
    Read {
        device: String,
        /// Wait up to this long for the first byte (or message) if there is none yet.
        #[arg(long, default_value_t = 0)]
        wait_ms: u64,
        /// Take at most this many bytes (or messages), leaving the rest.
        #[arg(long)]
        max: Option<usize>,
    },

    /// Wait until the host writes something matching a pattern; consume up to its end. On a
    /// MIDI device, until it plays a message whose text matches ("note-on C4", "cc 7 ",
    /// "sysex f0 7e"): ignoring case, or a regular expression with --regex; consume through
    /// that message. On a network adapter, until the host does something on the network whose
    /// line matches, in the same way: "dns A api.net1.test -> 198.18.0.10", "flow tcp
    /// 198.18.0.10:443 (api) refused", "http GET http://api/x -> 200". Fails with TIMEOUT,
    /// consuming nothing, if it doesn't come in time.
    Expect {
        device: String,
        /// Text (with the same escapes as send) or, with --regex, a regular expression.
        pattern: String,
        #[arg(long)]
        regex: bool,
        #[arg(long, default_value_t = 10_000)]
        timeout_ms: u64,
    },

    /// Raise or drop a serial port's status lines and report line events, as the device end
    /// of the cable: dcd (carrier), dsr, ri (ring), each `name` or `name=off`; and break,
    /// framing, parity, overrun, reported once.
    Signal {
        device: String,
        #[arg(required = true)]
        signals: Vec<String>,
    },

    /// Save what a display shows as a PNG: the pixels the OS sent it. Waits for the OS to take
    /// the display into use, and with --settle-ms for the screen to stop changing that long.
    Screenshot {
        device: String,
        #[arg(long)]
        out: String,
        /// Wait until the OS has sent no update for this long, so an animation or a window
        /// still opening is not caught halfway.
        #[arg(long, default_value_t = 0)]
        settle_ms: u64,
        #[arg(long, default_value_t = 10_000)]
        timeout_ms: u64,
    },

    /// What happened, in order and timed: each change the OS made to a device (LEDs, rumble,
    /// a port opened, a display's mode, a volume), sampled every 20 ms, and each command the
    /// agent gave it. Counters such as bytes and frames are left out; `get` has them.
    Timeline {
        /// Only this device's entries.
        device: Option<String>,
        /// Only entries after this seq: the `next` of an earlier timeline.
        #[arg(long)]
        since: Option<u64>,
    },

    /// Touch a security key (plugged with --presence manual) for the request waiting on it,
    /// waiting for one to come; --deny refuses it instead.
    Approve {
        device: String,
        #[arg(long)]
        deny: bool,
        #[arg(long, default_value_t = 10_000)]
        timeout_ms: u64,
    },

    /// Put a GPS receiver somewhere (lat,lon in degrees), or send it along a route: more
    /// points, travelled in order at --speed. Without a place, change the fix's values where
    /// it is; --lost takes the fix away.
    #[command(allow_negative_numbers = true)]
    Position {
        device: String,
        /// lat,lon: where it is; further points are a route from there.
        points: Vec<String>,
        /// Metres above sea level.
        #[arg(long)]
        alt: Option<f64>,
        /// Metres a second: along the route (default 1.4, a walk), or reported where it stands.
        #[arg(long)]
        speed: Option<f64>,
        /// Course in degrees from true north (a route works out its own).
        #[arg(long)]
        heading: Option<f64>,
        /// Satellites in the fix, 0 to 12 (default 9).
        #[arg(long)]
        satellites: Option<u8>,
        /// Horizontal dilution of precision (default 0.9; 5 and above is a poor fix).
        #[arg(long)]
        hdop: Option<f64>,
        /// No fix: the receiver lost the satellites.
        #[arg(long, conflicts_with = "points")]
        lost: bool,
    },

    /// Set what one sensor of a sensor hub reads: accel x y z in m/s² (or a pose: flat,
    /// face-down, portrait, portrait-flipped, landscape-left, landscape-right), gyro x y z in
    /// degrees a second, magnet x y z in microtesla, light in lux. A gamepad with motion
    /// sensors (a PlayStation, Switch or Steam --model) takes accel and gyro.
    #[command(allow_negative_numbers = true)]
    Sensor {
        device: String,
        /// accel | gyro | magnet | light
        sensor: String,
        #[arg(required = true, num_args = 1..=3)]
        values: Vec<String>,
    },

    /// Put earbuds in the ears, out of them or in their case (`plug headset --via bluetooth
    /// --ear-detection`). Both start in the ears.
    Wear {
        device: String,
        /// in | out | case
        to: String,
        /// Only this earbud: left | right. Without it, both.
        #[arg(long)]
        side: Option<String>,
    },

    /// Set a battery: its charge in percent, and whether the charger is plugged in. Charging
    /// follows (plugged in and not full) unless set; time left follows the charge unless set.
    /// Also sets the battery of a device plugged with one (`plug gamepad|headset --battery`), where
    /// --plugged means its charging cable; such a battery has no time left (--minutes).
    Battery {
        device: String,
        /// Percent, 0 to 100.
        level: Option<f32>,
        #[arg(long, conflicts_with = "unplugged")]
        plugged: bool,
        #[arg(long)]
        unplugged: bool,
        /// Whether it takes charge while plugged in (false: plugged in but held, as battery
        /// care modes do).
        #[arg(long)]
        charging: Option<bool>,
        /// Minutes of use left.
        #[arg(long)]
        minutes: Option<u32>,
        /// Go ahead at or under this computer's critical battery level, where its OS sleeps,
        /// hibernates or shuts down (refused otherwise, unless the battery is in a VM).
        #[arg(long)]
        allow_critical: bool,
    },

    /// Set a printer's conditions: out-of-paper, jam and offline stop it (jobs wait until
    /// cleared); toner-low warns. Each as a name, or name=off; ready clears them all. The host
    /// sees them as the printer's IPP state and its USB port status.
    Printer {
        device: String,
        #[arg(required = true)]
        conditions: Vec<String>,
    },

    /// Set a 3D printer's conditions, or press a button on it. out-of-filament and door-open
    /// pause a print until cleared; jam lays nothing, and the printer does not notice;
    /// thermal-runaway halts it and offline cuts its power, and either loses the print. Each as
    /// a name, or name=off; ready clears them all and restarts a halted printer. pause, resume
    /// and cancel are its buttons; resume also answers a filament change (M600). speed=<n>
    /// runs it n times as fast (0.1 to 10000; 1 is real time), and volume=<x>x<y>x<z> sets the
    /// space it prints in, mm (220x220x250).
    Printer3d {
        device: String,
        #[arg(required = true)]
        words: Vec<String>,
    },

    /// List the jobs a printer received: name, format, pages, size and state. --out saves each
    /// one's document as received, and each page of a raster job (PWG Raster, Apple Raster)
    /// as a PNG; PDF is saved as the PDF it is, not rendered. For a 3D printer, list its prints:
    /// state, layers, size, filament and time. --out saves each one's G-code, and a picture of
    /// what it laid on the bed.
    Jobs {
        device: String,
        /// Save into this directory (created if missing).
        #[arg(long)]
        out: Option<String>,
        /// Only this job.
        #[arg(long)]
        job: Option<u32>,
    },

    /// Send MIDI messages to the host from a MIDI device: note-on <note> [velocity], note-off
    /// <note>, cc <controller> <value>, program <0-127>, bend <-8192..8191>, aftertouch
    /// [<note>] <pressure>, sysex <hex>, raw <hex> (any whole messages), or clock, start,
    /// continue, stop, active-sensing, reset, tune-request, song-position <beats>,
    /// song-select <n>, time-code <byte>. Notes are numbers or names (C4 is 60, middle C).
    /// What the host sends back: read and expect.
    Midi {
        device: String,
        /// The message's words; a negative bend is a number, not an option.
        #[arg(required = true, num_args = 1.., allow_negative_numbers = true)]
        message: Vec<String>,
        /// 1-16.
        #[arg(long)]
        channel: Option<u8>,
        /// A note-on's velocity when the message gives none (default 100).
        #[arg(long)]
        velocity: Option<u8>,
        /// Which port, 1-based (plug midi --ports N).
        #[arg(long)]
        port: Option<u8>,
    },

    /// Play a score on a MIDI device and return when it ends: notes (C4, 60), chords
    /// (C4+E4+G4) and rests (r), separated by spaces or commas. Each lasts --ms unless it
    /// says :<ms>; each note sounds at --velocity unless it says @<velocity>: "C4 E4 G4:500 r
    /// C4+E4+G4@80:1000".
    Play {
        device: String,
        score: String,
        /// How long a step lasts when it does not say.
        #[arg(long, default_value_t = 250)]
        ms: u64,
        /// 1-16.
        #[arg(long)]
        channel: Option<u8>,
        #[arg(long)]
        velocity: Option<u8>,
        /// Which port, 1-based.
        #[arg(long)]
        port: Option<u8>,
    },

    /// Set a scanner's conditions: jam and cover-open stop its document feeder (the glass
    /// still scans); offline stops it. Each as a name, or name=off; ready clears them all. The
    /// host sees them as the scanner's eSCL status. Also a printer plugged with --scanner.
    Scanner {
        device: String,
        #[arg(required = true)]
        conditions: Vec<String>,
    },

    /// Set what a network adapter's network does. Its hosts: `host <name> [ip...]` adds a
    /// name the network's DNS answers, with addresses on its subnet when none are given.
    /// Its DNS: `dns <name> <ip...|nxdomain|servfail|timeout>` overrides an answer, and `dns
    /// <name> cname <name> | txt <text>... | mx <pref> <name>... | srv <prio> <weight> <port>
    /// <name>...` gives it records of that kind, replacing only that kind's. Its flows:
    /// `flow <name|ip|cidr|any>[:port] <allow|refuse|drop|reset-after=<bytes>>`, the newest
    /// that matches wins. Its web: `http http://<host>[:port]/<path> [--status <n>] [--body
    /// <text> | --body-file <file>] [--type <mime>] [--header <name>:<value>] [--delay <ms>]`
    /// makes a fake host answer plain HTTP there (a path ending in * matches by prefix).
    /// `clear [hosts|dns|flows|http]` forgets them. Its portal (under --portal): `portal
    /// open|closed`. Its link: down, up, latency=<ms>, jitter=<ms>, loss=<percent>,
    /// rate=<bits>[k|m|g][bit] (each off to clear), ready clears them all.
    Network {
        device: String,
        #[arg(required = true, allow_hyphen_values = true)]
        words: Vec<String>,
    },

    /// Change a BLE peripheral while a host uses it. `set <uuid> <hex>` gives a characteristic
    /// a new value; `notify <uuid> [hex]` sends it to a subscribed host as a notification or
    /// an indication (setting it first); `fail <uuid> <error|off>` makes the host's reads and
    /// writes of it fail with an ATT error (read-not-permitted, write-not-permitted,
    /// insufficient-authentication, insufficient-authorization, insufficient-encryption,
    /// request-not-supported, unlikely-error, insufficient-resources, or a code in hex);
    /// `advertise on|off`; `rssi <dBm>`; `range out|in` takes it out of range (the host's
    /// connection times out) and back; `disconnect` ends the connection from its side. `pair`
    /// asks the host to pair; `passkey <digits>` types the passkey the host shows, and
    /// `confirm yes|no` answers a number comparison; `forget` drops its bond. A keyboard,
    /// mouse, serial port or headset plugged --via bluetooth takes these too, though a serial
    /// port and a headset have no characteristics to set, notify or fail.
    Ble {
        device: String,
        #[arg(required = true, allow_hyphen_values = true)]
        words: Vec<String>,
    },

    /// Put paper in a scanner. Each SOURCE is a PNG, JPEG or PDF file (every page of a PDF),
    /// test-page or blank. A picture fills as much of the glass as it can, keeping its shape;
    /// a PDF page keeps its own size. Without --adf the page goes on the glass, which holds one
    /// and keeps it after each scan; with none, the test page goes back. With --adf the pages
    /// are stacked in the document feeder, first on top, replacing what was there, and scans
    /// take them off until it is empty; with none, the feeder is emptied.
    Load {
        device: String,
        sources: Vec<String>,
        /// Stack the pages in the document feeder instead of laying one on the glass.
        #[arg(long)]
        adf: bool,
    },

    /// List the scans a scanner made: where from, format, colour mode, resolution, region and
    /// the pages delivered. --out saves each page as the host received it.
    Scans {
        device: String,
        /// Save into this directory (created if missing).
        #[arg(long)]
        out: Option<String>,
        /// Only this scan.
        #[arg(long)]
        job: Option<u32>,
    },

    /// Put the card into a smart card reader, or take it out.
    Card {
        device: String,
        /// insert | remove
        action: String,
    },

    /// Tap a touchscreen, a gamepad's touchpad or a pen at a point: x,y from 0,0 (top left) to
    /// 1,1 (bottom right).
    Tap {
        device: String,
        #[arg(value_parser = parse_point)]
        at: Point,
        /// How long the finger or pen stays down.
        #[arg(long, default_value_t = 50)]
        hold_ms: u64,
        /// Repeat the tap this many times (2 for a double tap).
        #[arg(long, default_value_t = 1)]
        count: u32,
    },

    /// Drag a finger (or several) or the pen along a path: two or more points x,y.
    Swipe {
        device: String,
        #[arg(value_parser = parse_point, num_args = 2.., required = true)]
        points: Vec<Point>,
        /// How long the whole path takes.
        #[arg(long, default_value_t = 300)]
        ms: u64,
        /// Touchscreen: fingers side by side, moving together.
        #[arg(long, default_value_t = 1)]
        fingers: u8,
        /// Touchscreen: distance between those fingers, in screen widths.
        #[arg(long, default_value_t = 0.05)]
        spacing: f32,
        /// Pen: tip pressure while drawing, 0 to 1.
        #[arg(long, default_value_t = 0.5)]
        pressure: f32,
    },

    /// Two fingers on a touchscreen move apart or together about a point: --to below --from
    /// pinches (zoom out), above spreads (zoom in).
    Pinch {
        device: String,
        #[arg(value_parser = parse_point)]
        center: Point,
        /// Distance between the fingers at the start, in screen widths.
        #[arg(long, default_value_t = 0.3)]
        from: f32,
        /// Distance between the fingers at the end.
        #[arg(long, default_value_t = 0.1)]
        to: f32,
        #[arg(long, default_value_t = 300)]
        ms: u64,
        /// The line through the fingers, in degrees from horizontal.
        #[arg(long, default_value_t = 0.0, allow_negative_numbers = true)]
        angle: f32,
    },

    /// One finger on a touchscreen or a gamepad's touchpad (a PlayStation --model, or
    /// steam-controller): down at x,y, move to x,y, or up. It stays down between commands.
    Touch {
        device: String,
        /// down | move | up
        action: String,
        #[arg(value_parser = parse_point)]
        at: Option<Point>,
        /// Which finger, 0 to 9 (0 or 1 on a touchpad; on a steam-controller 0 is on the left
        /// trackpad and 1 on the right): several can be down at once.
        #[arg(long, default_value_t = 0)]
        finger: u8,
    },

    /// The pen: hover over x,y; down at x,y (or where it hovers); move to x,y; up; away.
    Pen {
        device: String,
        /// hover | down | move | up | away
        action: String,
        #[arg(value_parser = parse_point)]
        at: Option<Point>,
        /// Tip pressure, 0 to 1 (down: default 0.5).
        #[arg(long)]
        pressure: Option<f32>,
        /// Tilt in degrees from upright, x,y each -90 to 90 (+x leans right, +y toward you).
        #[arg(long, value_parser = parse_tilt, allow_hyphen_values = true)]
        tilt: Option<[f32; 2]>,
        /// Hold (true) or let go (false) of the barrel button.
        #[arg(long)]
        barrel: Option<bool>,
        /// Turn the pen to its eraser end (true) or back to its tip (false).
        #[arg(long)]
        eraser: Option<bool>,
    },

    /// Wait: a number of milliseconds, or until a device's `get` shows something. --until
    /// takes a path into what `get` returns, alone (until it is set: not null, false, 0 or
    /// empty), with =value or with !=value: observed.mode=1280x800@60, observed.on,
    /// observed.leds.caps_lock=true, observed.inserted!=true.
    Wait {
        /// Milliseconds, or a device id (with --until).
        target: String,
        #[arg(long)]
        until: Option<String>,
        #[arg(long, default_value_t = 10_000)]
        timeout_ms: u64,
        /// How often to look again.
        #[arg(long, default_value_t = 100)]
        interval_ms: u64,
    },

    /// Run several commands in one call, in order: a JSON array of commands, each an array of
    /// its words as on the command line (["press", "kbd1", "enter"]), as an argument or on
    /// stdin. Returns every envelope; ok only if all were.
    Batch {
        /// The JSON array; read from stdin when left out.
        commands: Option<String>,
        /// Stop at the first command that fails.
        #[arg(long)]
        bail: bool,
    },

    /// Serve every command as a tool over the Model Context Protocol, on stdin and stdout
    /// (JSON-RPC, one message a line), for agents that take MCP servers.
    Mcp,

    /// Change a setting of this computer's about a device this session plugged, until it is
    /// unplugged: make a microphone or speaker the default sound device. Unplug, stop, or the
    /// next daemon after a crash puts back what it replaced, unless the setting was changed
    /// since.
    Configure {
        device: String,
        /// Make the microphone or speaker this computer's default input or output.
        #[arg(long)]
        default: bool,
        /// With --default: all (default: every role this OS has) | console | multimedia |
        /// communications (Windows) | alerts (macOS).
        #[arg(long, requires = "default")]
        role: Option<String>,
        /// Put back now what this session changed about the device.
        #[arg(long, conflicts_with_all = ["default", "role", "mode", "position", "scale", "rotate", "primary"])]
        reset: bool,
        #[command(flatten)]
        placement: PlacementFlags,
    },

    /// This computer's settings for hardware, as the OS has them now. Changes nothing.
    Host {
        #[command(subcommand)]
        what: HostWhat,
    },

    /// QEMU guests with agent-hardware devices plugged into them (`plug <kind> --vm <name>`).
    Vm {
        #[command(subcommand)]
        action: VmAction,
    },

    /// Unplug everything and stop the session's daemon.
    Stop,

    /// One-time OS setup that lets this user create devices. Run with sudo (Windows: from an
    /// elevated PowerShell).
    Setup {
        /// Print what would run instead of running it.
        #[arg(long)]
        print: bool,
        /// Also let the agent-hardware group use pcscd from any session (a polkit rule).
        /// pcsc-lite lets in only users logged in at the machine, so a WSL or SSH shell gets
        /// no smart cards without this. It opens every reader, real ones too, to the group,
        /// remote sessions included. Setup without it takes the rule away again.
        #[arg(long)]
        pcsc: bool,
    },

    /// Undo setup: remove agent-hardware's own machine-wide changes. Run with sudo (Windows:
    /// from an elevated PowerShell). Leaves installed packages and test signing alone.
    Teardown {
        /// Print what would run instead of running it.
        #[arg(long)]
        print: bool,
    },

    /// Install what backends and commands need (ffmpeg, QEMU, usbip-win2, ...) with the OS's
    /// package manager. Without names, lists each requirement and whether it is installed.
    Install {
        /// What to install, by the names the list gives; `all` for every missing one.
        names: Vec<String>,
        /// Print what would run instead of running it.
        #[arg(long)]
        print: bool,
    },

    /// Remove packages `install` added, and only those: one the machine had before is never
    /// recorded. Without names, lists what install recorded.
    Uninstall {
        /// What to remove, by requirement name; `all` for everything recorded.
        names: Vec<String>,
        /// Print what would run instead of running it.
        #[arg(long)]
        print: bool,
    },

    /// Guides for agents.
    Skills {
        #[command(subcommand)]
        action: SkillsAction,
    },

    #[command(hide = true)]
    Daemon,

    /// The Windows service that attaches USB devices and creates displays for unelevated
    /// daemons. Started by Windows, never by hand; `setup` installs it.
    #[command(hide = true)]
    Broker,
}

#[derive(Debug, Subcommand)]
pub enum HostWhat {
    /// Every sound device the OS lists, ours and the user's, and what each is the default for.
    Audio,
    /// Every display the OS has online, ours and the user's: where it is, its mode, and which
    /// is the primary.
    Displays,
}

/// Where a display goes. On `plug`, applied once it is plugged (or it is unplugged again);
/// on `configure`, applied to one plugged before. Undone on unplug.
#[derive(Debug, Clone, Default, clap::Args)]
pub struct PlacementFlags {
    /// Display: the mode to drive it in, WIDTHxHEIGHT[@HZ]: one it offers (`get` lists them
    /// under os.modes).
    #[arg(long)]
    mode: Option<String>,
    /// Display: where it goes: right-of|left-of|above|below:<device id|primary|display id>,
    /// or x,y in the desktop's coordinates (points on macOS).
    #[arg(long, allow_hyphen_values = true)]
    position: Option<String>,
    /// Display: pixels a point, 1 or 2 (HiDPI), from the modes it offers.
    #[arg(long)]
    scale: Option<f64>,
    /// Display: degrees clockwise, 0 | 90 | 180 | 270.
    #[arg(long)]
    rotate: Option<u32>,
    /// Display: make it the primary display (the menu bar's, the taskbar's). The user's go
    /// back to being primary on unplug.
    #[arg(long)]
    primary: bool,
    /// Display, Linux: the compositor to place it through, x11 | mutter | kwin | wlr, over the
    /// one found (`status` shows it under host_settings.displays.via). Kept for the daemon.
    #[arg(long)]
    compositor: Option<String>,
}

/// How a network adapter's network is laid out. Fixed for the device's life.
#[derive(Debug, Clone, Default, clap::Args)]
pub struct NetworkFlags {
    /// Network: link (default on this computer: its own addresses only) | domain (and its
    /// DNS for <id>.test) | default (and the default route: the default in a VM).
    #[arg(long)]
    route: Option<String>,
    /// Network: let --route default take this computer's own traffic.
    #[arg(long)]
    allow_default_route: bool,
    /// Network: its IPv4 subnet, a /16 to a /24; default a free /24 of 198.18.0.0/15.
    #[arg(long)]
    subnet: Option<String>,
    /// Network: v4 | v6 | dual (default).
    #[arg(long)]
    ip: Option<String>,
    /// Network: the adapter's MAC address; default one from the device's serial.
    #[arg(long)]
    mac: Option<String>,
    /// Network: seeds which frames loss= drops, so a run repeats.
    #[arg(long)]
    seed: Option<u64>,
    /// Network: what lies past the far side: none (the default), or nat, the internet through
    /// the daemon's own sockets.
    #[arg(long)]
    internet: Option<String>,
    /// Network: DHCP says it is metered (option 43, ANDROID_METERED), as a phone's hotspot does.
    #[arg(long)]
    metered: bool,
    /// Network: a captive portal in front of it, closed until `network <id> portal open` or
    /// the host accepts it on the portal's page.
    #[arg(long)]
    portal: bool,
}

impl NetworkFlags {
    fn args(&self) -> NetworkArgs {
        NetworkArgs {
            route: self.route.clone(),
            allow_default_route: self.allow_default_route,
            subnet: self.subnet.clone(),
            ip: self.ip.clone(),
            mac: self.mac.clone(),
            seed: self.seed,
            portal: self.portal,
            internet: self.internet.clone(),
            metered: self.metered,
        }
    }
}

impl PlacementFlags {
    fn args(&self) -> PlacementArgs {
        PlacementArgs {
            mode: self.mode.clone(),
            position: self.position.clone(),
            scale: self.scale,
            rotate: self.rotate,
            primary: self.primary,
            compositor: self.compositor.clone(),
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum VmAction {
    /// Boot a guest from a disk image (qcow2, raw, vmdk, vhdx, vdi). Returns once QEMU runs;
    /// `vm wait` waits for the guest.
    Start {
        /// A disk image. Unchanged unless --persist: writes go to a throwaway overlay.
        image: String,
        /// VM name (default vm1, vm2, ...).
        #[arg(long)]
        name: Option<String>,
        /// Guest memory (default 2G).
        #[arg(long)]
        memory: Option<String>,
        /// Guest CPUs (default 2).
        #[arg(long)]
        cpus: Option<u32>,
        /// Keep the guest's writes in the image.
        #[arg(long)]
        persist: bool,
        /// The guest's OS: linux (default) or windows. A Windows guest gets hardware Windows has
        /// drivers for, 4G of memory, and a seed disk that installs Windows unattended from
        /// --cdrom: it wipes the image and accepts Windows' licence.
        #[arg(long)]
        os: Option<String>,
        /// Windows: the QEMU guest agent's installer (qemu-ga-x86_64.msi), which the install
        /// sets up. `vm wait` and `vm exec` need it.
        #[arg(long)]
        guest_agent: Option<String>,
        /// cloud-init user-data for the seed disk, instead of the default (an `agent` user,
        /// qemu-guest-agent and usbutils installed on first boot). Windows: an answer file.
        #[arg(long, conflicts_with = "no_seed")]
        user_data: Option<String>,
        /// Attach no seed disk.
        #[arg(long)]
        no_seed: bool,
        /// An ISO to put in the guest's CD drive (an OS installer).
        #[arg(long)]
        cdrom: Option<String>,
        /// auto | kvm | whpx | tcg. auto uses KVM when /dev/kvm is usable (Windows: WHPX when the
        /// Windows Hypervisor Platform is on), else emulates.
        #[arg(long, default_value = "auto")]
        accel: String,
    },
    /// Power a VM off at once, unplugging its devices.
    Stop {
        name: Option<String>,
        #[arg(long, conflicts_with = "name")]
        all: bool,
    },
    /// The session's VMs.
    List,
    /// One VM: its console's last lines and whether its guest agent answers.
    Get { name: String },
    /// Wait until the guest's agent answers (the guest has booted far enough for `vm exec`).
    Wait {
        name: String,
        #[arg(long, default_value_t = 300_000)]
        timeout_ms: u64,
    },
    /// Run a program in the guest and return its exit code and output. Needs qemu-guest-agent
    /// in the guest.
    Exec {
        name: String,
        #[arg(long, default_value_t = 60_000)]
        timeout_ms: u64,
        /// The program and its arguments, after `--`.
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
    /// Save the guest's screen as a PNG.
    Screenshot {
        name: String,
        #[arg(long)]
        out: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum SkillsAction {
    /// Print the agent guide, or one of its references.
    Get {
        /// A reference: devices, backends, commands or development-builds.
        #[arg(value_parser = ["devices", "backends", "commands", "development-builds"])]
        topic: Option<String>,
    },
}

fn parse_point(s: &str) -> Result<Point, String> {
    agent_hardware_core::parse_point(s).map_err(|e| e.message)
}

fn parse_tilt(s: &str) -> Result<[f32; 2], String> {
    let bad = || format!("'{s}' is not a tilt: x,y in degrees, each -90 to 90");
    let (x, y) = s.split_once(',').ok_or_else(bad)?;
    let t = [
        x.trim().parse::<f32>().map_err(|_| bad())?,
        y.trim().parse::<f32>().map_err(|_| bad())?,
    ];
    t.iter()
        .all(|v| v.is_finite() && v.abs() <= 90.0)
        .then_some(t)
        .ok_or_else(bad)
}

fn parse_hex16(s: &str) -> Result<u16, String> {
    let digits = s.trim_start_matches("0x").trim_start_matches("0X");
    u16::from_str_radix(digits, 16).map_err(|_| format!("'{s}' is not a 16-bit hex number"))
}

impl Command {
    /// The request this command sends the daemon, for commands the daemon answers.
    /// `stdin_text` is the text read for `type --stdin`.
    pub fn request(&self, stdin_text: Option<String>) -> Option<Request> {
        Some(match self {
            Command::Status => Request::Status,
            Command::Plug {
                kind,
                via,
                id,
                name,
                vendor_id,
                product_id,
                size,
                fps,
                refresh,
                from,
                image,
                read_only,
                vm,
                pin,
                presence,
                cert,
                key,
                algorithm,
                xinput,
                model,
                absolute: absolute_mouse,
                battery,
                ports,
                scanner,
                default,
                role,
                placement,
                network,
                gatt,
                adapter,
                io,
                legacy,
                ear_detection,
            } => Request::Plug {
                kind: kind.clone(),
                via: via.clone(),
                id: id.clone(),
                name: name.clone(),
                vendor_id: *vendor_id,
                product_id: *product_id,
                size: size.clone(),
                fps: *fps,
                from: from.as_deref().map(absolute),
                image: image.as_deref().map(absolute),
                read_only: *read_only,
                vm: vm.clone(),
                pin: pin.clone(),
                presence: presence.clone(),
                cert: cert.as_deref().map(absolute),
                key: key.as_deref().map(absolute),
                algorithm: algorithm.clone(),
                refresh: *refresh,
                xinput: *xinput,
                model: model.clone(),
                absolute: *absolute_mouse,
                battery: *battery,
                ports: *ports,
                scanner: *scanner,
                default: *default,
                role: role.clone(),
                placement: placement.args(),
                network: network.args(),
                gatt: gatt.as_deref().map(absolute_gatt),
                adapter: adapter.clone(),
                io: io.clone(),
                legacy: *legacy,
                ear_detection: *ear_detection,
            },
            Command::Configure {
                device,
                default,
                role,
                reset,
                placement,
            } => Request::Configure {
                device: device.clone(),
                default: *default,
                role: role.clone(),
                reset: *reset,
                placement: placement.args(),
            },
            Command::Host { what } => match what {
                HostWhat::Audio => Request::HostAudio,
                HostWhat::Displays => Request::HostDisplays,
            },
            Command::Position {
                device,
                points,
                alt,
                speed,
                heading,
                satellites,
                hdop,
                lost,
            } => Request::Position {
                device: device.clone(),
                points: points.clone(),
                alt: *alt,
                speed: *speed,
                heading: *heading,
                satellites: *satellites,
                hdop: *hdop,
                lost: *lost,
            },
            Command::Sensor {
                device,
                sensor,
                values,
            } => Request::Sensor {
                device: device.clone(),
                sensor: sensor.clone(),
                values: values.clone(),
            },
            Command::Battery {
                device,
                level,
                plugged,
                unplugged,
                charging,
                minutes,
                allow_critical,
            } => Request::Battery {
                device: device.clone(),
                level: *level,
                plugged: match (plugged, unplugged) {
                    (true, _) => Some(true),
                    (_, true) => Some(false),
                    _ => None,
                },
                charging: *charging,
                minutes: *minutes,
                allow_critical: *allow_critical,
            },
            Command::Wear { device, to, side } => Request::Wear {
                device: device.clone(),
                to: to.clone(),
                side: side.clone(),
            },
            Command::Card { device, action } => Request::Card {
                device: device.clone(),
                action: action.clone(),
            },
            Command::Midi {
                device,
                message,
                channel,
                velocity,
                port,
            } => Request::Midi {
                device: device.clone(),
                message: message.clone(),
                channel: *channel,
                velocity: *velocity,
                port: *port,
            },
            Command::Play {
                device,
                score,
                ms,
                channel,
                velocity,
                port,
            } => Request::Play {
                device: device.clone(),
                score: score.clone(),
                ms: *ms,
                channel: *channel,
                velocity: *velocity,
                port: *port,
            },
            Command::Printer { device, conditions } => Request::Printer {
                device: device.clone(),
                conditions: conditions.clone(),
            },
            Command::Printer3d { device, words } => Request::Printer3d {
                device: device.clone(),
                words: words.clone(),
            },
            Command::Jobs { device, out, job } => Request::Jobs {
                device: device.clone(),
                out: out.as_deref().map(absolute),
                job: *job,
            },
            Command::Scanner { device, conditions } => Request::Scanner {
                device: device.clone(),
                conditions: conditions.clone(),
            },
            Command::Network { device, words } => Request::Network {
                device: device.clone(),
                words: absolute_body_files(words),
            },
            Command::Ble { device, words } => Request::Ble {
                device: device.clone(),
                words: words.clone(),
            },
            Command::Load {
                device,
                sources,
                adf,
            } => Request::Load {
                device: device.clone(),
                sources: sources.iter().map(|s| absolute_paper(s)).collect(),
                adf: *adf,
            },
            Command::Scans { device, out, job } => Request::Scans {
                device: device.clone(),
                out: out.as_deref().map(absolute),
                job: *job,
            },
            Command::Vm { action } => match action {
                VmAction::Start {
                    image,
                    name,
                    memory,
                    cpus,
                    persist,
                    os,
                    guest_agent,
                    user_data,
                    no_seed,
                    cdrom,
                    accel,
                } => Request::VmStart {
                    name: name.clone(),
                    image: absolute(image),
                    memory: memory.clone(),
                    cpus: *cpus,
                    persist: *persist,
                    os: os.clone(),
                    guest_agent: guest_agent.as_deref().map(absolute),
                    user_data: user_data.as_deref().map(absolute),
                    no_seed: *no_seed,
                    cdrom: cdrom.as_deref().map(absolute),
                    accel: accel.clone(),
                },
                VmAction::Stop { name, all } => Request::VmStop {
                    name: name.clone(),
                    all: *all,
                },
                VmAction::List => Request::VmList,
                VmAction::Get { name } => Request::VmGet { name: name.clone() },
                VmAction::Wait { name, timeout_ms } => Request::VmWait {
                    name: name.clone(),
                    timeout_ms: *timeout_ms,
                },
                VmAction::Exec {
                    name,
                    timeout_ms,
                    command,
                } => Request::VmExec {
                    name: name.clone(),
                    argv: command.clone(),
                    timeout_ms: *timeout_ms,
                },
                VmAction::Screenshot { name, out } => Request::VmScreenshot {
                    name: name.clone(),
                    out: absolute(out),
                },
            },
            Command::Send { device, data, hex } => Request::Send {
                device: device.clone(),
                data: data.clone(),
                hex: *hex,
            },
            Command::Read {
                device,
                wait_ms,
                max,
            } => Request::Read {
                device: device.clone(),
                wait_ms: *wait_ms,
                max: *max,
            },
            Command::Expect {
                device,
                pattern,
                regex,
                timeout_ms,
            } => Request::Expect {
                device: device.clone(),
                pattern: pattern.clone(),
                regex: *regex,
                timeout_ms: *timeout_ms,
            },
            Command::Files { device, out } => Request::Files {
                device: device.clone(),
                out: out.as_deref().map(absolute),
            },
            Command::Signal { device, signals } => Request::Signal {
                device: device.clone(),
                signals: signals.clone(),
            },
            Command::Timeline { device, since } => Request::Timeline {
                device: device.clone(),
                since: *since,
            },
            Command::Screenshot {
                device,
                out,
                settle_ms,
                timeout_ms,
            } => Request::Screenshot {
                device: device.clone(),
                out: absolute(out),
                settle_ms: *settle_ms,
                timeout_ms: *timeout_ms,
            },
            Command::Approve {
                device,
                deny,
                timeout_ms,
            } => Request::Approve {
                device: device.clone(),
                deny: *deny,
                timeout_ms: *timeout_ms,
            },
            Command::Tap {
                device,
                at,
                hold_ms,
                count,
            } => Request::Tap {
                device: device.clone(),
                at: *at,
                hold_ms: *hold_ms,
                count: *count,
            },
            Command::Swipe {
                device,
                points,
                ms,
                fingers,
                spacing,
                pressure,
            } => Request::Swipe {
                device: device.clone(),
                points: points.clone(),
                ms: *ms,
                fingers: *fingers,
                spacing: *spacing,
                pressure: *pressure,
            },
            Command::Pinch {
                device,
                center,
                from,
                to,
                ms,
                angle,
            } => Request::Pinch {
                device: device.clone(),
                center: *center,
                from: *from,
                to: *to,
                ms: *ms,
                angle: *angle,
            },
            Command::Touch {
                device,
                action,
                at,
                finger,
            } => Request::Touch {
                device: device.clone(),
                action: action.clone(),
                at: *at,
                finger: *finger,
            },
            Command::Pen {
                device,
                action,
                at,
                pressure,
                tilt,
                barrel,
                eraser,
            } => Request::Pen {
                device: device.clone(),
                action: action.clone(),
                at: *at,
                pressure: *pressure,
                tilt: *tilt,
                barrel: *barrel,
                eraser: *eraser,
            },
            Command::Feed {
                device,
                source,
                looped,
            } => Request::Feed {
                device: device.clone(),
                source: absolute_source(source),
                looped: *looped,
            },
            Command::Record {
                device,
                stop,
                out,
                fps,
            } => Request::Record {
                device: device.clone(),
                stop: *stop,
                out: out.as_deref().map(absolute),
                fps: *fps,
            },
            Command::Unplug { device, all } => Request::Unplug {
                device: device.clone(),
                all: *all,
            },
            Command::List => Request::List,
            Command::Get { device } => Request::Get {
                device: device.clone(),
            },
            Command::Press {
                device,
                target,
                hold_ms,
                count,
            } => Request::Press {
                device: device.clone(),
                target: target.clone(),
                hold_ms: *hold_ms,
                count: *count,
            },
            Command::Click {
                device,
                button,
                count,
            } => Request::Press {
                device: device.clone(),
                target: button.clone(),
                hold_ms: 30,
                count: *count,
            },
            Command::Hold { device, target } => Request::Hold {
                device: device.clone(),
                target: target.clone(),
            },
            Command::Release { device, target } => Request::Release {
                device: device.clone(),
                target: target.clone(),
            },
            Command::Type {
                device,
                text,
                delay_ms,
                layout,
                ..
            } => Request::Type {
                device: device.clone(),
                text: stdin_text.or_else(|| text.clone()).unwrap_or_default(),
                delay_ms: *delay_ms,
                layout: layout.clone(),
            },
            Command::Move { device, dx, dy, to } => Request::Move {
                device: device.clone(),
                dx: dx.unwrap_or(0),
                dy: dy.unwrap_or(0),
                to: *to,
            },
            Command::Scroll { device, dy, dx } => Request::Scroll {
                device: device.clone(),
                dx: *dx,
                dy: *dy,
            },
            Command::Stick {
                device,
                stick,
                x,
                y,
            } => Request::Stick {
                device: device.clone(),
                stick: stick.clone(),
                x: *x,
                y: *y,
            },
            Command::Trigger {
                device,
                trigger,
                value,
            } => Request::Trigger {
                device: device.clone(),
                trigger: trigger.clone(),
                value: *value,
            },
            Command::Stop => Request::Stop,
            Command::Setup { .. }
            | Command::Teardown { .. }
            | Command::Install { .. }
            | Command::Uninstall { .. }
            | Command::Skills { .. }
            | Command::Daemon
            | Command::Broker
            | Command::Wait { .. }
            | Command::Batch { .. }
            | Command::Mcp => return None,
        })
    }

    pub fn name(&self) -> &'static str {
        match self {
            Command::Wait { .. } => "wait",
            Command::Batch { .. } => "batch",
            Command::Mcp => "mcp",
            Command::Setup { .. } => "setup",
            Command::Install { .. } => "install",
            Command::Teardown { .. } => "teardown",
            Command::Uninstall { .. } => "uninstall",
            Command::Skills { .. } => "skills",
            Command::Daemon => "daemon",
            Command::Broker => "broker",
            Command::Click { .. } => "click",
            other => other
                .request(None)
                .map(|r| r.command())
                .unwrap_or("unknown"),
        }
    }
}

/// A path made absolute, since the daemon's working directory is not the caller's.
fn absolute(path: &str) -> String {
    std::path::absolute(path)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| path.to_string())
}

/// A built-in pattern or sound passes through; a path is made absolute, since the daemon's working directory is
/// not the caller's.
fn absolute_source(source: &str) -> String {
    if agent_hardware_core::Pattern::parse(source).is_some()
        || agent_hardware_core::Sound::parse(source).is_some()
    {
        return source.to_string();
    }
    std::path::absolute(source)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| source.to_string())
}

/// A network rule's words, with the file after each `--body-file` made absolute.
fn absolute_body_files(words: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(words.len());
    for word in words {
        let file = out.last().is_some_and(|w| w == "--body-file");
        out.push(if file { absolute(word) } else { word.clone() });
    }
    out
}

/// A GATT preset passes through, and so does a word that names no file, for the daemon to
/// refuse with the presets' names; a file's path is made absolute.
fn absolute_gatt(choice: &str) -> String {
    let path = std::path::Path::new(choice);
    if agent_hardware_core::GattSpec::preset(choice).is_some()
        || (!path.exists() && path.components().count() == 1 && path.extension().is_none())
    {
        return choice.to_string();
    }
    absolute(choice)
}

/// A scanner's paper: `test-page` and `blank` pass through; a path is made absolute.
fn absolute_paper(source: &str) -> String {
    match source {
        "test-page" | "test" | "blank" | "white" => source.to_string(),
        path => absolute(path),
    }
}

/// `args` with `position`'s points moved after a `--` when one starts with a hyphen
/// (`-33.86,151.21`, south or west), so clap takes it as a point rather than an unknown
/// option: `allow_negative_numbers` covers only whole numbers, and `allow_hyphen_values` would
/// take every option after the first point as a point too. All points move, in order, so a
/// route keeps its order.
pub fn points_last(args: Vec<std::ffi::OsString>) -> Vec<std::ffi::OsString> {
    let text: Vec<Option<&str>> = args.iter().map(|a| a.to_str()).collect();
    // The subcommand: the first word past the program that is no global option or its value.
    let mut at = 1;
    while let Some(Some(a)) = text.get(at) {
        match *a {
            "--session" => at += 2,
            a if a.starts_with("--session=") || a == "--pretty" => at += 1,
            _ => break,
        }
    }
    let point = |a: &Option<&str>| {
        a.and_then(|a| a.split_once(','))
            .is_some_and(|(lat, lon)| lat.parse::<f64>().is_ok() && lon.parse::<f64>().is_ok())
    };
    let hyphen_point = |a: &Option<&str>| point(a) && a.is_some_and(|a| a.starts_with('-'));
    if text.get(at) != Some(&Some("position"))
        || text.contains(&Some("--"))
        || !text[at..].iter().any(hyphen_point)
    {
        return args;
    }
    let moved: Vec<bool> = text
        .iter()
        .enumerate()
        .map(|(i, t)| i > at && point(t))
        .collect();
    let (mut kept, mut points) = (Vec::new(), Vec::new());
    for (arg, moved) in args.into_iter().zip(moved) {
        if moved {
            points.push(arg)
        } else {
            kept.push(arg)
        }
    }
    kept.push("--".into());
    kept.extend(points);
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(line: &str) -> Vec<std::ffi::OsString> {
        line.split(' ').map(Into::into).collect()
    }

    #[test]
    fn points_south_and_west_parse_beside_options() {
        let parsed = |line: &str| match Cli::try_parse_from(points_last(args(line)))
            .unwrap()
            .command
        {
            Command::Position {
                points, alt, speed, ..
            } => (points, alt, speed),
            other => panic!("{other:?}"),
        };
        assert_eq!(
            parsed("ah position gps1 51.5,0.1 -33.86,151.21 --alt 4 --speed 3"),
            (
                vec!["51.5,0.1".to_string(), "-33.86,151.21".to_string()],
                Some(4.0),
                Some(3.0)
            )
        );
        assert_eq!(
            parsed("ah --session x position gps1 --alt 7 -33.86,-151.21 40.7,-74.0"),
            (
                vec!["-33.86,-151.21".to_string(), "40.7,-74.0".to_string()],
                Some(7.0),
                None
            )
        );
        // Untouched where nothing needs it: no hyphen point, another command, an explicit --.
        for line in [
            "ah position gps1 51.5,-0.1 --alt 4",
            "ah sensor s1 accel -1 0 9",
            "ah position gps1 --alt 4 -- -1,2",
        ] {
            assert_eq!(points_last(args(line)), args(line));
        }
    }
}
