//! An Xbox One, Series or Elite Series 2 wired controller: the Gaming Input Protocol (GIP) on
//! USB, as Windows' own driver and Linux's xpad speak it. The sources are Microsoft's open
//! specification [MS-GIPUSB] ("Gaming Input Protocol (GIP) Universal Serial Bus (USB)
//! Extension", 2024-09-26; section numbers below are its own) and xpad
//! (`drivers/input/joystick/xpad.c`, v6.8, `xpadone_process_packet`, `xpad_start_xbox_one`,
//! `xpad_play_effect`).
//!
//! It is no HID device. Interface 0 is Microsoft's vendor class (0xFF, subclass 0x47,
//! protocol 0xD0) with an interrupt IN and an interrupt OUT endpoint. Each packet has a
//! four-byte header (2.2.10): the message type, flags, a sequence number and the payload's
//! length.
//!
//! The controller says hello (0x02) every 500 ms until the host answers. Windows asks for its
//! metadata (0x04), which lists the messages it speaks and the interfaces it has, and then
//! starts it (0x05, state 0). xpad needs neither and starts it at once. Once started, the
//! controller reports input (0x20: buttons, triggers, sticks, and on the Series its share
//! button and on the Elite its paddles), the guide button in its own message (0x07) and its
//! status (0x03). The host sends rumble (0x09) for the two grips and the two triggers' motors.
//!
//! Windows then authenticates a controller as licensed hardware, unless its metadata lists the
//! interface that opts out of that over USB, which 5.1 tells controllers for a Windows PC to
//! list. This one does. The specification gives no such way out for an Xbox console.
//!
//! xpad matches the interface class only for vendors it lists, so a model brings
//! Microsoft's ids; and it names the device from its own table ("Microsoft Xbox Series S|X
//! Controller"), not from the USB strings.

use crate::descriptors::{self, Identity};
use crate::pad::Controller;
use crate::server::{standard, ControlReply, Function, Setup};
use agent_hardware_core::{GamepadButton, GamepadModel, State};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::Notify;

const EP_IN: u8 = 2;
const EP_OUT: u8 = 2;
// Message types (3.1.5.4).
const CMD_PROTOCOL_CONTROL: u8 = 0x01;
const CMD_HELLO: u8 = 0x02;
const CMD_STATUS: u8 = 0x03;
const CMD_METADATA: u8 = 0x04;
const CMD_SET_STATE: u8 = 0x05;
const CMD_SECURITY: u8 = 0x06;
const CMD_VIRTUAL_KEY: u8 = 0x07;
const CMD_RUMBLE: u8 = 0x09;
const CMD_LED: u8 = 0x0A;
const CMD_INPUT: u8 = 0x20;
// Flags (2.2.10.2): a system message, "acknowledge me", a fragment of a longer message, and
// the first of its fragments.
const FLAG_SYSTEM: u8 = 0x20;
const FLAG_ACK_ME: u8 = 0x10;
const FLAG_FRAGMENT: u8 = 0x80;
const FLAG_FIRST: u8 = 0x40;
/// What fits in a 64-byte packet after a fragment's six-byte header.
const FRAGMENT: usize = 58;
// States a host sets (3.1.5.5.5).
const STATE_START: u8 = 0;
const STATE_STOP: u8 = 1;
const STATE_OFF: u8 = 4;
const STATE_QUIESCE: u8 = 5;
const STATE_RESET: u8 = 7;
// The status byte (3.1.5.5.2.2.1): at full power with no battery, and powering off.
const STATUS_ON: u8 = 0x80;
const STATUS_OFF: u8 = 0x00;
/// The time between two hellos (3.1.5.5.1), which the status reports count by too.
const TICK: Duration = Duration::from_millis(500);
/// A status report each second for the first ten seconds, then each 20 seconds (3.1.5.5.2).
const STATUS_EARLY: u32 = 2;
const STATUS_EARLY_UNTIL: u32 = 20;
const STATUS_LATE: u32 = 40;
/// The firmware version, major then minor: the hello gives it, and the metadata must list the
/// same (2.2.2.4.4). bcdDevice is the same version. xpad reads an Elite 2's paddles where
/// firmware before 5.0 put them, which it tells by bcdDevice.
const FIRMWARE: [u16; 2] = [4, 8];

// The interfaces the metadata lists (2.2.2.4.6), as a GUID lies in memory: its first three
// fields little endian.
const I_CONTROLLER: [u8; 16] = guid(0x9776FF56, 0x9BFD, 0x4581, 0xAD45_B645_BBA5_26D6);
const I_GAMEPAD: [u8; 16] = guid(0x082E402C, 0x07DF, 0x45E1, 0xA5AB_A312_7AF1_97B5);
const I_NAVIGATION: [u8; 16] = guid(0xB8F31FE7, 0x7386, 0x40E9, 0xA9F8_2F21_263A_CFB7);
/// The opt-out from authentication over USB (5.1).
const I_SECURITY_OPT_OUT: [u8; 16] = guid(0x7A34CE77, 0x7DE2, 0x45C6, 0x8CA4_0042_C08B_D94A);
/// Input reports carry a console function map, where the share button is (3.1.5.6.1.3.1).
const I_CONSOLE_FUNCTION_MAP: [u8; 16] = guid(0xECDDD2FE, 0xD387, 0x4294, 0xBD96_1A71_2E3D_C77D);
/// Input reports end in eight bytes of "dynamic latency input", after the function map. The
/// specification does not have this one, nor the next: they are in SDL's `SDL_hidapi_gip.c`
/// (`GUID_DynamicLatencyInput`, `GUID_IEliteButtons`).
const I_DYNAMIC_LATENCY: [u8; 16] = guid(0x87F2E56B, 0xC3BB, 0x49B1, 0x8265_FFFF_F377_99EE);
/// Input reports carry an Elite's paddles.
const I_ELITE_BUTTONS: [u8; 16] = guid(0x37D19FF7, 0xB5C6, 0x49D1, 0xA75E_03B2_4BEF_8C89);

const fn guid(a: u32, b: u16, c: u16, d: u64) -> [u8; 16] {
    let (a, b, c, d) = (
        a.to_le_bytes(),
        b.to_le_bytes(),
        c.to_le_bytes(),
        d.to_be_bytes(),
    );
    [
        a[0], a[1], a[2], a[3], b[0], b[1], c[0], c[1], d[0], d[1], d[2], d[3], d[4], d[5], d[6],
        d[7],
    ]
}

/// An input packet's payload: buttons, triggers and sticks (14 bytes), then four bytes of the
/// vendor's own, the 18-byte console function map and the 8 bytes of dynamic latency input.
/// Counted from the packet's start, the Elite's paddles are at 18 and the Series' share
/// button, the map's first function, at 22. xpad up to 6.x reads the share button at byte 22;
/// later xpad reads it at `len - 26` for the Series (`MAP_SHARE_OFFSET`), which is 22 too.
const INPUT_PAYLOAD: u8 = 0x2C;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Outputs {
    configured: bool,
    powered: bool,
    /// Left and right grip motors, then left and right trigger motors, 0 to 100.
    rumble: Option<[u8; 4]>,
    /// The guide button's LED: mode (0 off, 1 on, 2 fast blink, ...) and brightness.
    led: Option<[u8; 2]>,
}

/// The metadata on its way to the host.
#[derive(Debug, Clone, Copy)]
struct Transfer {
    /// All its fragments share one number (3.1.5.2).
    sequence: u8,
    /// Ticks since the host last acknowledged any of it.
    waited: u32,
}

struct Inner {
    outputs: Outputs,
    queue: VecDeque<Vec<u8>>,
    /// The last sequence number of the system messages, which share theirs, and of the input
    /// reports, which have their own (2.2.10.3).
    sequence: u8,
    input_sequence: u8,
    /// Whether the pad says hello, because no host has answered yet.
    greeting: bool,
    metadata: Option<Transfer>,
    /// Ticks since the host started the pad.
    ticks: u32,
    /// Whether the guide button was down in the last report, which has its own packet.
    guide: bool,
    /// The input packet for the pad's state now, sent when the host starts the pad.
    last: Vec<u8>,
    delivered: u64,
}

/// Packets waiting for the host. xpad polls only while a program has the pad's event node
/// open, and powers the pad on again at each open, which drops what waited; this bound only
/// keeps a pad nobody opens from growing without end.
const MAX_QUEUED: usize = 64;

pub struct GipPad {
    identity: Identity,
    device_descriptor: Vec<u8>,
    configuration: Vec<u8>,
    metadata: Vec<u8>,
    inner: Mutex<Inner>,
    ready: Notify,
}

impl GipPad {
    /// The pad (a Series or an Elite 2: core keeps to each one's buttons), at rest as `rest`
    /// says.
    pub fn new(model: GamepadModel, identity: Identity, rest: &State) -> Arc<GipPad> {
        // Class 0xFF throughout, 64-byte control packets.
        let mut device_descriptor = descriptors::device(&identity, 64, 0xFF, 0x47, 0xD0);
        device_descriptor[12..14].copy_from_slice(&(FIRMWARE[0] << 8 | FIRMWARE[1]).to_le_bytes());
        Arc::new(GipPad {
            device_descriptor,
            configuration: configuration(),
            metadata: metadata(model),
            identity,
            inner: Mutex::new(Inner {
                outputs: Outputs::default(),
                queue: VecDeque::new(),
                sequence: 0,
                input_sequence: 0,
                greeting: false,
                metadata: None,
                ticks: 0,
                guide: false,
                last: input(rest),
                delivered: 0,
            }),
            ready: Notify::new(),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Send a message of its own, with the next number of its sequence.
    fn queue(&self, inner: &mut Inner, mut packet: Vec<u8>) {
        let sequence = if packet[0] == CMD_INPUT {
            &mut inner.input_sequence
        } else {
            &mut inner.sequence
        };
        packet[2] = next(sequence);
        self.send(inner, packet);
    }

    /// Send a packet that has its sequence number.
    fn send(&self, inner: &mut Inner, packet: Vec<u8>) {
        if inner.queue.len() >= MAX_QUEUED {
            inner.queue.pop_front();
        }
        inner.queue.push_back(packet);
        self.ready.notify_one();
    }

    /// Send a message the pad repeats on its own, unless one still waits: a host that does not
    /// read, as xpad while no program has the pad open, gets one when it does.
    fn repeat(&self, inner: &mut Inner, packet: Vec<u8>) {
        if !inner.queue.iter().any(|p| p[0] == packet[0]) {
            self.queue(inner, packet);
        }
    }

    /// Start the reports over from the pad as it is now: what waited from before is stale.
    fn start(&self, inner: &mut Inner) {
        inner.queue.clear();
        inner.outputs.powered = true;
        inner.greeting = false;
        inner.metadata = None;
        inner.ticks = 0;
        self.queue(inner, status(STATUS_ON));
        if inner.guide {
            self.queue(inner, vec![CMD_VIRTUAL_KEY, FLAG_SYSTEM, 0, 2, 1, 0x5B]);
        }
        let packet = inner.last.clone();
        self.queue(inner, packet);
    }

    /// Off, or off and on again: the pad's last words are a status that says so (3.1.1), and
    /// after a reset it says hello as if just plugged in.
    fn power_off(&self, inner: &mut Inner, again: bool) {
        inner.queue.clear();
        inner.outputs = Outputs {
            configured: inner.outputs.configured,
            ..Outputs::default()
        };
        inner.metadata = None;
        inner.greeting = again;
        self.queue(inner, status(STATUS_OFF));
    }
}

/// The next number of a sequence, in which 0 is reserved (2.2.10.3).
fn next(sequence: &mut u8) -> u8 {
    *sequence = sequence.wrapping_add(1).max(1);
    *sequence
}

/// Hello (3.1.5.5.1): the device's id, its USB ids, then the versions of its firmware (major,
/// minor, build, revision), hardware, radio protocol, security protocol and GIP.
fn hello(identity: &Identity) -> Vec<u8> {
    let mut p = vec![CMD_HELLO, FLAG_SYSTEM, 0, 28];
    p.extend_from_slice(&device_id(&identity.serial));
    for v in [
        identity.vendor_id,
        identity.product_id,
        FIRMWARE[0],
        FIRMWARE[1],
        0,
        0,
    ] {
        p.extend_from_slice(&v.to_le_bytes());
    }
    p.extend_from_slice(&[1, 0, 1, 0, 1, 0, 1, 0]);
    p
}

/// The device's id (2.2.1.3), little endian: 0000FFFB in its upper half. The lower half is
/// random on a real controller, so that no two have the same; here it is the serial's hash
/// (FNV-1a), which is as different and stays the same for a pad.
fn device_id(serial: &str) -> [u8; 8] {
    let hash = serial.bytes().fold(0x811C_9DC5u32, |h, b| {
        (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
    });
    (0x0000_FFFB_0000_0000 | u64::from(hash)).to_le_bytes()
}

/// The extended status message (3.1.5.5.2.2), with no events.
fn status(power: u8) -> Vec<u8> {
    vec![CMD_STATUS, FLAG_SYSTEM, 0, 4, power, 0, 0, 0]
}

/// What the controller is (2.2.2), in the form Microsoft's metadata compiler gives: the layout
/// is that of the compiled example in 2.2.2. A 16-byte header ends in the whole length. The
/// device's part follows: its length, seven offsets from its own start to its lists, six
/// reserved bytes and the lists, each with its count first. Then come the messages that are
/// not system messages, 23 bytes each.
fn metadata(model: GamepadModel) -> Vec<u8> {
    const CLASS: &[u8] = b"Windows.Xbox.Input.Gamepad";
    /// The length, the offsets and the reserved bytes before the first list.
    const LISTS: usize = 22;
    const UPSTREAM: u8 = 0x10;
    const DOWNSTREAM: u8 = 0x08;
    // The most specific first (2.2.2.4.6).
    let mut interfaces = match model {
        GamepadModel::XboxElite2 => vec![I_ELITE_BUTTONS],
        _ => vec![I_CONSOLE_FUNCTION_MAP, I_DYNAMIC_LATENCY],
    };
    interfaces.extend([I_GAMEPAD, I_NAVIGATION, I_CONTROLLER, I_SECURITY_OPT_OUT]);

    let mut class = vec![1];
    class.extend_from_slice(&(CLASS.len() as u16).to_le_bytes());
    class.extend_from_slice(CLASS);
    let mut firmware = vec![1];
    firmware.extend(FIRMWARE.iter().flat_map(|v| v.to_le_bytes()));
    let mut guids = vec![interfaces.len() as u8];
    guids.extend(interfaces.iter().flatten());
    let lists: [&[u8]; 6] = [
        &firmware,
        // No audio formats.
        &[0],
        // The system messages it sends, and those it takes. 2.2.2.4.1 and 2.2.2.4.2 want the
        // security exchange (6) in both, even of a controller that opts out of it.
        &[
            6,
            CMD_PROTOCOL_CONTROL,
            CMD_HELLO,
            CMD_STATUS,
            CMD_METADATA,
            CMD_SECURITY,
            CMD_VIRTUAL_KEY,
        ],
        &[
            5,
            CMD_PROTOCOL_CONTROL,
            CMD_METADATA,
            CMD_SET_STATE,
            CMD_SECURITY,
            CMD_LED,
        ],
        &class,
        &guids,
    ];
    let mut offsets = Vec::new();
    let mut at = LISTS as u16;
    for list in lists {
        offsets.extend_from_slice(&at.to_le_bytes());
        at += list.len() as u16;
    }
    offsets.extend_from_slice(&[0, 0]); // no HID descriptor

    // The header's length, then the format's version, 1.0.
    let mut d = vec![0x10, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    d.extend_from_slice(&at.to_le_bytes());
    d.extend_from_slice(&offsets);
    d.extend_from_slice(&[0; 6]);
    d.extend(lists.concat());
    d.push(2);
    // A message's own length, type, longest payload, data type (1, "custom") and direction.
    for (command, longest, direction) in [
        (CMD_INPUT, INPUT_PAYLOAD, UPSTREAM),
        (CMD_RUMBLE, 9, DOWNSTREAM),
    ] {
        let mut m = [0u8; 23];
        (m[0], m[2], m[3], m[5], m[7]) = (23, command, longest, 1, direction);
        d.extend_from_slice(&m);
    }
    let total = (d.len() as u16).to_le_bytes();
    d[14..16].copy_from_slice(&total);
    d
}

/// The fragment of the metadata at `offset`, or at its end the empty one that closes the
/// transfer (3.1.5.2). The first gives the whole length, the others their offset, which is
/// two bytes even where one would do, to make the header even. The first and the last ask to
/// be acknowledged.
fn fragment(message: &[u8], sequence: u8, offset: usize) -> Vec<u8> {
    let data = &message[offset..message.len().min(offset + FRAGMENT)];
    let (mut flags, mut field) = (FLAG_SYSTEM | FLAG_FRAGMENT, offset);
    if offset == 0 {
        (flags, field) = (flags | FLAG_FIRST, message.len());
    }
    if !data.is_empty() && (offset == 0 || offset + data.len() == message.len()) {
        flags |= FLAG_ACK_ME;
    }
    let mut p = vec![
        CMD_METADATA,
        flags,
        sequence,
        data.len() as u8,
        field as u8 | 0x80,
        (field >> 7) as u8,
    ];
    p.extend_from_slice(data);
    p
}

/// Configuration 1: interface 0, Microsoft's GIP class, with its two interrupt endpoints
/// (the audio interfaces a real controller has after it are left out; xpad uses interface 0
/// alone).
fn configuration() -> Vec<u8> {
    let mut body = vec![9, descriptors::DT_INTERFACE, 0, 0, 2, 0xFF, 0x47, 0xD0, 0];
    body.extend_from_slice(&[7, descriptors::DT_ENDPOINT, 0x80 | EP_IN, 0x03, 64, 0, 4]);
    body.extend_from_slice(&[7, descriptors::DT_ENDPOINT, EP_OUT, 0x03, 64, 0, 4]);
    let total = (9 + body.len()) as u16;
    let mut d = vec![9, descriptors::DT_CONFIGURATION];
    d.extend_from_slice(&total.to_le_bytes());
    // Bus powered, remote wakeup, 500 mA, as the controller asks for its motors.
    d.extend_from_slice(&[1, 1, 0, 0xA0, 250]);
    d.extend_from_slice(&body);
    d
}

/// The input packet for `state`.
fn input(state: &State) -> Vec<u8> {
    let mut p = vec![0u8; 4 + INPUT_PAYLOAD as usize];
    p[0] = CMD_INPUT;
    p[3] = INPUT_PAYLOAD;
    let State::Gamepad {
        held,
        left_stick,
        right_stick,
        left_trigger,
        right_trigger,
        ..
    } = state
    else {
        return p;
    };
    for &b in held {
        let (byte, bit) = match b {
            GamepadButton::Start => (4, 2),
            GamepadButton::Back => (4, 3),
            GamepadButton::A => (4, 4),
            GamepadButton::B => (4, 5),
            GamepadButton::X => (4, 6),
            GamepadButton::Y => (4, 7),
            GamepadButton::DpadUp => (5, 0),
            GamepadButton::DpadDown => (5, 1),
            GamepadButton::DpadLeft => (5, 2),
            GamepadButton::DpadRight => (5, 3),
            GamepadButton::LeftBumper => (5, 4),
            GamepadButton::RightBumper => (5, 5),
            GamepadButton::LeftStick => (5, 6),
            GamepadButton::RightStick => (5, 7),
            // Elite Series 2, firmware before 5.0: P1 to P4 in bits 0 to 3 (upper right, lower
            // right, upper left, lower left: xpad's `xpad_btn_paddles`, and SDL's Elite
            // mapping), with byte 19 (the profile) 0 for the default profile, which xpad needs.
            GamepadButton::Paddle1 => (18, 0),
            GamepadButton::Paddle2 => (18, 1),
            GamepadButton::Paddle3 => (18, 2),
            GamepadButton::Paddle4 => (18, 3),
            // The Series' share button.
            GamepadButton::Share => (22, 0),
            // The guide button goes in its own packet; the rest are not on these pads (core
            // refuses them for these models).
            GamepadButton::Guide | GamepadButton::MicMute | GamepadButton::Touchpad => continue,
            GamepadButton::Fn1
            | GamepadButton::Fn2
            | GamepadButton::C
            | GamepadButton::QuickAccess
            | GamepadButton::LeftPad
            | GamepadButton::RightPad => continue,
        };
        p[byte] |= 1 << bit;
    }
    // Triggers 0 to 1023, sticks signed 16-bit with +y up (xpad flips y for evdev).
    for (at, v) in [(6, left_trigger), (8, right_trigger)] {
        p[at..at + 2].copy_from_slice(&((v.clamp(0.0, 1.0) * 1023.0).round() as u16).to_le_bytes());
    }
    for (i, v) in [left_stick[0], left_stick[1], right_stick[0], right_stick[1]]
        .iter()
        .enumerate()
    {
        let raw = (v.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        p[10 + i * 2..12 + i * 2].copy_from_slice(&raw.to_le_bytes());
    }
    p
}

impl Controller for GipPad {
    fn identity(&self) -> &Identity {
        &self.identity
    }

    fn configured(&self) -> bool {
        self.lock().outputs.configured
    }

    fn push(&self, state: &State) {
        let guide =
            matches!(state, State::Gamepad { held, .. } if held.contains(&GamepadButton::Guide));
        let mut inner = self.lock();
        inner.last = input(state);
        // A pad reports only once powered on; the power-on sends where it is then.
        if !inner.outputs.powered {
            inner.guide = guide;
            return;
        }
        if guide != inner.guide {
            inner.guide = guide;
            // Virtual key: pressed or not, then the key's code (0x5B, the left Windows key).
            self.queue(
                &mut inner,
                vec![CMD_VIRTUAL_KEY, FLAG_SYSTEM, 0, 2, u8::from(guide), 0x5B],
            );
        }
        let packet = inner.last.clone();
        self.queue(&mut inner, packet);
    }

    fn observed(&self) -> Value {
        let inner = self.lock();
        let o = inner.outputs;
        json!({
            "configured": o.configured,
            "reports_delivered": inner.delivered,
            "powered_on": o.powered,
            // 0 to 1, the scale `trigger` takes: GIP's motors run 0 to 100.
            "rumble": o.rumble.map(|m| {
                let f = |v: u8| (f64::from(v) / 100.0).min(1.0);
                json!({ "left": f(m[0]), "right": f(m[1]), "left_trigger": f(m[2]), "right_trigger": f(m[3]) })
            }),
            "led": o.led.map(|[mode, brightness]| json!({ "mode": mode, "brightness": brightness })),
        })
    }

    fn protocol(&self) -> &'static str {
        "gip"
    }

    fn function(self: Arc<Self>) -> Arc<dyn Function> {
        self
    }
}

impl Function for GipPad {
    fn control(&self, setup: Setup, _data: &[u8]) -> ControlReply {
        const SET_CONFIGURATION: u8 = 0x09;
        if (setup.kind(), setup.recipient(), setup.request) == (0, 0, SET_CONFIGURATION) {
            // A new configuration is a new start: the pad says hello and waits to be started.
            let mut inner = self.lock();
            inner.outputs.configured = setup.value == 1;
            inner.outputs.powered = false;
            inner.queue.clear();
            inner.metadata = None;
            inner.greeting = inner.outputs.configured;
            if inner.greeting {
                self.repeat(&mut inner, hello(&self.identity));
            }
            return ControlReply::Ack;
        }
        standard(
            setup,
            &self.identity,
            &self.device_descriptor,
            &self.configuration,
        )
        .unwrap_or(ControlReply::Stall)
    }

    fn poll_in(&self, ep: u32, max_len: usize) -> Option<Vec<u8>> {
        if ep != u32::from(EP_IN) {
            return None;
        }
        let mut inner = self.lock();
        let mut p = inner.queue.pop_front()?;
        inner.delivered += u64::from(is_report(&p));
        p.truncate(max_len);
        Some(p)
    }

    fn unpoll_in(&self, ep: u32, packet: Vec<u8>) {
        if ep != u32::from(EP_IN) {
            return;
        }
        let mut inner = self.lock();
        inner.delivered -= u64::from(is_report(&packet));
        inner.queue.push_front(packet);
    }

    fn has_in(&self, ep: u32) -> bool {
        ep == u32::from(EP_IN)
    }

    fn ready(&self) -> &Notify {
        &self.ready
    }

    fn has_out(&self, ep: u32) -> bool {
        ep == u32::from(EP_OUT)
    }

    fn tick_interval(&self) -> Option<Duration> {
        Some(TICK)
    }

    /// Hello again while no host answers, then a status report now and then.
    fn tick(&self) {
        let mut inner = self.lock();
        // Metadata the host stopped acknowledging for a second is lost: back to hello (3.1.1).
        if let Some(transfer) = &mut inner.metadata {
            transfer.waited += 1;
            if transfer.waited > 2 {
                inner.metadata = None;
                inner.queue.clear();
                inner.greeting = true;
            }
        }
        if inner.greeting {
            self.repeat(&mut inner, hello(&self.identity));
        }
        if !inner.outputs.powered {
            return;
        }
        inner.ticks = inner.ticks.wrapping_add(1);
        let every = if inner.ticks <= STATUS_EARLY_UNTIL {
            STATUS_EARLY
        } else {
            STATUS_LATE
        };
        if inner.ticks % every == 0 {
            self.repeat(&mut inner, status(STATUS_ON));
        }
    }

    /// Start (0x05, state 0) starts the reports over, with the pad as it is: xpad sends it each
    /// time a program opens the pad (`xpad_start_input`). Rumble (0x09) sets the motors; an LED
    /// command (0x0A) sets the guide button's light. Others are taken and ignored.
    fn bulk_out(&self, _ep: u32, data: &[u8]) -> bool {
        let mut inner = self.lock();
        // What the host wants acknowledged (3.1.5.1): the message's type and flags, and the
        // length that came. Windows' own acknowledgements have this layout.
        if let [command, flags, sequence, length, ..] = *data {
            if flags & FLAG_ACK_ME != 0
                && flags & FLAG_FRAGMENT == 0
                && command != CMD_PROTOCOL_CONTROL
            {
                self.send(
                    &mut inner,
                    vec![
                        CMD_PROTOCOL_CONTROL,
                        FLAG_SYSTEM,
                        sequence,
                        9,
                        0,
                        command,
                        flags & FLAG_SYSTEM,
                        length,
                        0,
                        0,
                        0,
                        0,
                        0,
                    ],
                );
            }
        }
        match data {
            [CMD_METADATA, ..] => {
                inner.greeting = false;
                // A request during a transfer starts it over (2.2.2).
                inner.queue.clear();
                let sequence = next(&mut inner.sequence);
                inner.metadata = Some(Transfer {
                    sequence,
                    waited: 0,
                });
                let first = fragment(&self.metadata, sequence, 0);
                self.send(&mut inner, first);
            }
            // The host has this much of the metadata: send the rest, or close the transfer.
            [CMD_PROTOCOL_CONTROL, _, _, _, 0, CMD_METADATA, _, low, high, ..] => {
                let Some(transfer) = &mut inner.metadata else {
                    return true;
                };
                transfer.waited = 0;
                let sequence = transfer.sequence;
                let have = usize::from(u16::from_le_bytes([*low, *high]));
                if have >= self.metadata.len() {
                    inner.metadata = None;
                    self.send(
                        &mut inner,
                        fragment(&self.metadata, sequence, self.metadata.len()),
                    );
                }
                for offset in (have..self.metadata.len()).step_by(FRAGMENT) {
                    self.send(&mut inner, fragment(&self.metadata, sequence, offset));
                }
            }
            [CMD_SET_STATE, _, _, _, state, ..] => match *state {
                STATE_START => self.start(&mut inner),
                STATE_STOP => inner.outputs.powered = false,
                STATE_OFF => self.power_off(&mut inner, false),
                STATE_RESET => self.power_off(&mut inner, true),
                STATE_QUIESCE => inner.outputs.rumble = inner.outputs.rumble.map(|_| [0; 4]),
                _ => {}
            },
            // Payload (3.1.5.6.1): a sub-command, the motors it sets (bit 0 right, 1 left,
            // 2 right trigger, 3 left trigger), then left trigger, right trigger, left,
            // right, and the duration, which is 0 to stop them all.
            [CMD_RUMBLE, _, _, _, _, mask, lt, rt, left, right, duration, ..] => {
                let mut m = inner.outputs.rumble.unwrap_or_default();
                for (bit, slot, v) in [(1, 0, left), (0, 1, right), (3, 2, lt), (2, 3, rt)] {
                    if mask & (1 << bit) != 0 {
                        m[slot] = *v;
                    }
                }
                inner.outputs.rumble = Some(if *duration == 0 { [0; 4] } else { m });
            }
            [CMD_LED, _, _, _, _, mode, brightness, ..] => {
                inner.outputs.led = Some([*mode, *brightness])
            }
            _ => {}
        }
        true
    }
}

/// Whether a packet reports what the pad does: `reports_delivered` leaves out the protocol's
/// own messages.
fn is_report(packet: &[u8]) -> bool {
    matches!(packet[0], CMD_INPUT | CMD_VIRTUAL_KEY)
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_hardware_core::{GamepadModel, InputEvent, Stick, Trigger};

    fn pad(model: GamepadModel) -> Arc<GipPad> {
        let rest = State::gamepad(model, false).unwrap();
        let identity = Identity {
            vendor_id: 0x045e,
            product_id: 0x0b12,
            bcd_device: 0x0100,
            manufacturer: "agent-hardware".into(),
            product: "Xbox".into(),
            serial: "AH-x1".into(),
        };
        GipPad::new(model, identity, &rest)
    }

    #[test]
    fn interface_zero_is_gip_with_two_interrupt_endpoints() {
        let p = pad(GamepadModel::XboxSeries);
        let ControlReply::Data(c) = p.control(
            Setup {
                request_type: 0x80,
                request: 6,
                value: 0x0200,
                index: 0,
                length: 255,
            },
            &[],
        ) else {
            panic!()
        };
        assert_eq!(&c[9..18], &[9, 4, 0, 0, 2, 0xFF, 0x47, 0xD0, 0]);
        assert_eq!((c[20], c[27]), (0x82, 0x02));
        let ControlReply::Data(d) = p.control(
            Setup {
                request_type: 0x80,
                request: 6,
                value: 0x0100,
                index: 0,
                length: 18,
            },
            &[],
        ) else {
            panic!()
        };
        assert!(
            u16::from_le_bytes([d[12], d[13]]) < 0x0500,
            "xpad reads the old Elite 2 paddle layout"
        );
    }

    fn configure(p: &GipPad) {
        assert!(matches!(
            p.control(
                Setup {
                    request_type: 0,
                    request: 9,
                    value: 1,
                    index: 0,
                    length: 0
                },
                &[]
            ),
            ControlReply::Ack
        ));
    }

    /// The next packet that is not a status report.
    fn poll(p: &GipPad) -> Option<Vec<u8>> {
        std::iter::from_fn(|| p.poll_in(2, 64)).find(|r| r[0] != CMD_STATUS)
    }

    /// Ask for the metadata and acknowledge it as Windows does: the first fragment, then all.
    fn read_metadata(p: &GipPad) -> Vec<u8> {
        p.bulk_out(2, &[CMD_METADATA, FLAG_SYSTEM, 1, 0]);
        let first = p.poll_in(2, 64).unwrap();
        assert_eq!(
            (first[0], first[1], first[3]),
            (CMD_METADATA, 0xF0, FRAGMENT as u8)
        );
        let total = usize::from(first[4] & 0x7F) | usize::from(first[5]) << 7;
        assert!(
            p.poll_in(2, 64).is_none(),
            "the rest waits for the acknowledgement"
        );
        let mut message = first[6..].to_vec();
        let ack = |have: usize| {
            let [low, high] = (have as u16).to_le_bytes();
            p.bulk_out(
                2,
                &[
                    CMD_PROTOCOL_CONTROL,
                    FLAG_SYSTEM,
                    first[2],
                    9,
                    0,
                    CMD_METADATA,
                    FLAG_SYSTEM,
                    low,
                    high,
                    0,
                    0,
                    0,
                    0,
                ],
            );
        };
        ack(message.len());
        while message.len() < total {
            let f = p.poll_in(2, 64).unwrap();
            assert!(f.len() <= 64);
            assert_eq!(
                (f[2], usize::from(f[4] & 0x7F) | usize::from(f[5]) << 7),
                (first[2], message.len()),
                "one sequence number, and its offset"
            );
            message.extend_from_slice(&f[6..6 + usize::from(f[3])]);
            assert_eq!(
                f[1],
                if message.len() == total { 0xB0 } else { 0xA0 },
                "the last asks to be acknowledged"
            );
        }
        ack(total);
        let [low, high] = [total as u8 | 0x80, (total >> 7) as u8];
        assert_eq!(
            p.poll_in(2, 64).unwrap(),
            [CMD_METADATA, 0xA0, first[2], 0, low, high],
            "an empty fragment closes the transfer"
        );
        message
    }

    #[test]
    fn says_hello_until_a_host_answers() {
        let p = pad(GamepadModel::XboxSeries);
        p.tick();
        assert!(p.poll_in(2, 64).is_none(), "not before it is configured");
        configure(&p);
        let h = p.poll_in(2, 64).unwrap();
        assert_eq!(
            (h.len(), &h[..4]),
            (32, &[CMD_HELLO, FLAG_SYSTEM, 1, 28][..])
        );
        assert_eq!(h[8..12], [0xFB, 0xFF, 0, 0], "the form a device id has");
        assert_eq!(
            h[12..20],
            [0x5E, 0x04, 0x12, 0x0B, 4, 0, 8, 0],
            "ids and firmware"
        );
        assert_eq!(h[24..], [1, 0, 1, 0, 1, 0, 1, 0]);
        p.tick();
        p.tick();
        assert_eq!(p.poll_in(2, 64).unwrap()[0], CMD_HELLO);
        assert!(p.poll_in(2, 64).is_none(), "one hello waits at a time");
        assert_eq!(
            p.observed()["reports_delivered"],
            0,
            "hellos are not reports"
        );
        read_metadata(&p);
        p.tick();
        assert!(p.poll_in(2, 64).is_none(), "the host has answered");
    }

    #[test]
    fn two_pads_have_two_device_ids() {
        assert_ne!(device_id("AH-x1"), device_id("AH-x2"));
    }

    #[test]
    fn metadata_lists_the_firmware_the_messages_and_the_interfaces() {
        for (model, own) in [
            (
                GamepadModel::XboxSeries,
                &[I_CONSOLE_FUNCTION_MAP, I_DYNAMIC_LATENCY][..],
            ),
            (GamepadModel::XboxElite2, &[I_ELITE_BUTTONS][..]),
        ] {
            let p = pad(model);
            configure(&p);
            p.poll_in(2, 64).unwrap();
            let m = read_metadata(&p);
            let u16_at = |at: usize| usize::from(u16::from_le_bytes([m[at], m[at + 1]]));
            assert_eq!((u16_at(0), u16_at(14)), (16, m.len()));
            let list = |n: usize| &m[16 + u16_at(18 + n * 2)..];
            assert_eq!(
                list(0)[..5],
                [1, 4, 0, 8, 0],
                "the hello's firmware version"
            );
            assert_eq!(list(2)[..7], [6, 1, 2, 3, 4, 6, 7]);
            assert_eq!(list(3)[..6], [5, 1, 4, 5, 6, 10]);
            assert_eq!(&list(4)[..29], b"\x01\x1a\0Windows.Xbox.Input.Gamepad");
            let guids = list(5);
            let guids: Vec<&[u8]> = guids[1..].chunks(16).take(usize::from(guids[0])).collect();
            for i in own
                .iter()
                .chain(&[I_CONTROLLER, I_GAMEPAD, I_NAVIGATION, I_SECURITY_OPT_OUT])
            {
                assert!(guids.contains(&&i[..]));
            }
            assert_eq!(guids.len(), own.len() + 4);
            let messages = &m[16 + u16_at(16)..];
            assert_eq!((messages[0], messages.len()), (2, 1 + 2 * 23));
            assert_eq!(
                (messages[3], messages[4], messages[8]),
                (CMD_INPUT, INPUT_PAYLOAD, 0x10)
            );
            assert_eq!(
                (messages[26], messages[27], messages[31]),
                (CMD_RUMBLE, 9, 0x08)
            );
        }
    }

    #[test]
    fn metadata_the_host_drops_starts_over_from_hello() {
        let p = pad(GamepadModel::XboxSeries);
        configure(&p);
        p.poll_in(2, 64).unwrap();
        p.bulk_out(2, &[CMD_METADATA, FLAG_SYSTEM, 1, 0]);
        p.poll_in(2, 64).unwrap();
        for _ in 0..3 {
            assert!(p.poll_in(2, 64).is_none());
            p.tick();
        }
        assert_eq!(p.poll_in(2, 64).unwrap()[0], CMD_HELLO);
    }

    #[test]
    fn status_reports_and_the_states_a_host_sets() {
        let p = pad(GamepadModel::XboxSeries);
        configure(&p);
        p.poll_in(2, 64).unwrap();
        p.bulk_out(2, &[CMD_SET_STATE, FLAG_SYSTEM, 1, 1, STATE_START]);
        assert_eq!(
            p.poll_in(2, 64).unwrap(),
            [CMD_STATUS, FLAG_SYSTEM, 2, 4, 0x80, 0, 0, 0]
        );
        assert_eq!(
            p.poll_in(2, 64).unwrap()[..3],
            [CMD_INPUT, 0, 1],
            "input counts on its own"
        );
        let statuses = |ticks: u32| {
            (0..ticks)
                .filter(|_| {
                    p.tick();
                    p.poll_in(2, 64).is_some()
                })
                .count()
        };
        assert_eq!(
            (statuses(20), statuses(20), statuses(40)),
            (10, 1, 1),
            "each second for ten, then each 20 seconds"
        );

        p.bulk_out(
            2,
            &[CMD_RUMBLE, 0, 1, 9, 0, 0x0F, 10, 20, 100, 50, 0xFF, 0, 0xFF],
        );
        p.bulk_out(2, &[CMD_SET_STATE, FLAG_SYSTEM, 2, 1, STATE_QUIESCE]);
        assert_eq!(p.observed()["rumble"]["left"], 0.0);
        assert_eq!(p.observed()["powered_on"], true);

        p.bulk_out(2, &[CMD_SET_STATE, FLAG_SYSTEM, 3, 1, STATE_RESET]);
        let last = p.poll_in(2, 64).unwrap();
        assert_eq!((last[0], last[4]), (CMD_STATUS, 0), "powering off");
        p.tick();
        assert_eq!(p.poll_in(2, 64).unwrap()[0], CMD_HELLO);

        p.bulk_out(2, &[CMD_SET_STATE, FLAG_SYSTEM, 4, 1, STATE_OFF]);
        assert_eq!(p.poll_in(2, 64).unwrap()[4], 0);
        p.tick();
        assert!(p.poll_in(2, 64).is_none(), "off is off");
        assert_eq!(p.observed()["powered_on"], false);
    }

    #[test]
    fn acknowledges_what_asks_for_it() {
        let p = pad(GamepadModel::XboxSeries);
        p.bulk_out(2, &[CMD_LED, FLAG_SYSTEM | FLAG_ACK_ME, 7, 3, 0, 1, 20]);
        assert_eq!(
            p.poll_in(2, 64).unwrap(),
            [
                CMD_PROTOCOL_CONTROL,
                FLAG_SYSTEM,
                7,
                9,
                0,
                CMD_LED,
                FLAG_SYSTEM,
                3,
                0,
                0,
                0,
                0,
                0
            ]
        );
        assert_eq!(p.observed()["led"]["brightness"], 20);
    }

    #[test]
    fn power_on_starts_the_reports_and_input_carries_the_pad() {
        let p = pad(GamepadModel::XboxSeries);
        assert!(poll(&p).is_none());
        p.bulk_out(2, &[CMD_SET_STATE, FLAG_SYSTEM, 1, 1, 0x00]);
        let rest = poll(&p).unwrap();
        assert_eq!(
            (rest[0], rest[3], rest.len()),
            (CMD_INPUT, INPUT_PAYLOAD, 48)
        );
        let mut s = State::gamepad(GamepadModel::XboxSeries, false).unwrap();
        for e in [
            InputEvent::PadButton {
                button: GamepadButton::A,
                down: true,
            },
            InputEvent::PadButton {
                button: GamepadButton::Share,
                down: true,
            },
            InputEvent::PadButton {
                button: GamepadButton::Guide,
                down: true,
            },
            InputEvent::Stick {
                stick: Stick::Left,
                x: 0.0,
                y: 1.0,
            },
            InputEvent::Trigger {
                trigger: Trigger::Right,
                value: 1.0,
            },
        ] {
            s.apply(&e).unwrap();
        }
        p.push(&s);
        let key = poll(&p).unwrap();
        assert_eq!((key[0], key[4]), (CMD_VIRTUAL_KEY, 1));
        let r = poll(&p).unwrap();
        assert_eq!((r[4], r[22]), (0x10, 0x01), "A; share");
        assert_eq!(
            (
                u16::from_le_bytes([r[8], r[9]]),
                i16::from_le_bytes([r[12], r[13]])
            ),
            (1023, 32767)
        );
    }

    #[test]
    fn each_power_on_starts_over_from_the_pad_as_it_is() {
        let p = pad(GamepadModel::XboxSeries);
        p.bulk_out(2, &[CMD_SET_STATE, FLAG_SYSTEM, 1, 1, 0x00]);
        let mut s = State::gamepad(GamepadModel::XboxSeries, false).unwrap();
        for down in [true, false, true] {
            s.apply(&InputEvent::PadButton {
                button: GamepadButton::A,
                down,
            })
            .unwrap();
            p.push(&s);
        }
        // The program closed the pad and opened it again: xpad powers it on anew.
        p.bulk_out(2, &[CMD_SET_STATE, FLAG_SYSTEM, 2, 1, 0x00]);
        let now = poll(&p).unwrap();
        assert_eq!((now[0], now[4]), (CMD_INPUT, 0x10), "A, as it is held now");
        assert!(poll(&p).is_none(), "no backlog from before");
    }

    #[test]
    fn paddles_and_rumble() {
        let p = pad(GamepadModel::XboxElite2);
        p.bulk_out(2, &[CMD_SET_STATE, FLAG_SYSTEM, 1, 1, 0x00]);
        poll(&p).unwrap();
        let mut s = State::gamepad(GamepadModel::XboxElite2, false).unwrap();
        s.apply(&InputEvent::PadButton {
            button: GamepadButton::Paddle3,
            down: true,
        })
        .unwrap();
        p.push(&s);
        let r = poll(&p).unwrap();
        assert_eq!(
            (r[18], r[19]),
            (0x04, 0),
            "P3 (upper left) is bit 2, in the default profile"
        );
        p.bulk_out(
            2,
            &[CMD_RUMBLE, 0, 1, 9, 0, 0x0F, 10, 20, 100, 50, 0xFF, 0, 0xFF],
        );
        assert_eq!(
            p.observed()["rumble"],
            json!({ "left": 1.0, "right": 0.5, "left_trigger": 0.1, "right_trigger": 0.2 })
        );
        // A duration of 0 stops the motors, whatever their levels.
        p.bulk_out(2, &[CMD_RUMBLE, 0, 2, 9, 0, 0x0F, 10, 20, 100, 50, 0, 0, 0]);
        assert_eq!(
            p.observed()["rumble"],
            json!({ "left": 0.0, "right": 0.0, "left_trigger": 0.0, "right_trigger": 0.0 })
        );
    }
}
