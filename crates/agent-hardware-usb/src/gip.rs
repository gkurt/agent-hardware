//! An Xbox One, Series or Elite Series 2 wired controller: the Game Input Protocol (GIP) on
//! USB, as Linux's xpad speaks it (`drivers/input/joystick/xpad.c`, v6.8,
//! `xpadone_process_packet`, `xpad_start_xbox_one`, `xpad_play_effect`).
//!
//! It is no HID device. Interface 0 is Microsoft's vendor class (0xFF, subclass 0x47,
//! protocol 0xD0) with an interrupt IN and an interrupt OUT endpoint. Each packet has a
//! four-byte header: the command, options, a sequence number and the payload's length.
//! xpad sends a power-on packet (command 0x05) when it starts; the controller then reports
//! input packets (0x20: buttons, triggers, sticks, and on the Series its share button and on
//! the Elite its paddles) and the guide button in its own packet (0x07, "virtual key"). The
//! host sends rumble (0x09) for the two grips and the two triggers' motors.
//!
//! xpad matches the interface class only for vendors it lists, so a model brings
//! Microsoft's ids; and it names the device from its own table ("Microsoft Xbox Series S|X
//! Controller"), not from the USB strings. Windows' own GIP driver gives apps a controller
//! only once it has authenticated itself with keys that licensed hardware has, so on Windows
//! use the Xbox 360 model (XInput) instead (docs/DESIGN.md says what was tried).

use crate::descriptors::{self, Identity};
use crate::pad::Controller;
use crate::server::{standard, ControlReply, Function, Setup};
use agent_hardware_core::{GamepadButton, State};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::Notify;

const EP_IN: u8 = 2;
const EP_OUT: u8 = 2;
// GIP commands (xpad.c, after the gip-dissector and xone documentation it cites).
const CMD_POWER: u8 = 0x05;
const CMD_VIRTUAL_KEY: u8 = 0x07;
const CMD_RUMBLE: u8 = 0x09;
const CMD_LED: u8 = 0x0A;
const CMD_INPUT: u8 = 0x20;
/// "Internal" in a header's options: a system message.
const OPT_INTERNAL: u8 = 0x20;
/// An input packet's payload: buttons, triggers and sticks (14 bytes), then the Elite's
/// paddles at 18 and the Series' share button at 22 (counted from the packet's start). xpad
/// up to 6.x reads the share button at byte 22; later xpad reads it at `len - 26` for the
/// Series (`MAP_SHARE_OFFSET`), which a 48-byte packet also puts at 22.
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

struct Inner {
    outputs: Outputs,
    queue: VecDeque<Vec<u8>>,
    sequence: u8,
    /// Whether the guide button was down in the last report, which has its own packet.
    guide: bool,
    /// The input packet for the pad's state now, sent when xpad powers the pad on.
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
    inner: Mutex<Inner>,
    ready: Notify,
}

impl GipPad {
    /// The pad (a Series or an Elite 2: core keeps to each one's buttons), at rest as `rest`
    /// says.
    pub fn new(identity: Identity, rest: &State) -> Arc<GipPad> {
        // Class 0xFF throughout, 64-byte control packets. xpad reads an Elite 2's paddles
        // where firmware before 5.0 put them, which it tells by bcdDevice below 0x0500.
        let mut device_descriptor = descriptors::device(&identity, 64, 0xFF, 0x47, 0xD0);
        device_descriptor[12..14].copy_from_slice(&0x0408u16.to_le_bytes());
        Arc::new(GipPad {
            device_descriptor,
            configuration: configuration(),
            identity,
            inner: Mutex::new(Inner { outputs: Outputs::default(), queue: VecDeque::new(), sequence: 0, guide: false, last: input(rest), delivered: 0 }),
            ready: Notify::new(),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn queue(&self, inner: &mut Inner, mut packet: Vec<u8>) {
        inner.sequence = inner.sequence.wrapping_add(1).max(1);
        packet[2] = inner.sequence;
        if inner.queue.len() >= MAX_QUEUED {
            inner.queue.pop_front();
        }
        inner.queue.push_back(packet);
        self.ready.notify_one();
    }

    /// Start the reports over from the pad as it is now: what waited from before is stale.
    fn restart(&self, inner: &mut Inner) {
        inner.queue.clear();
        if inner.guide {
            self.queue(inner, vec![CMD_VIRTUAL_KEY, OPT_INTERNAL, 0, 2, 1, 0x5B]);
        }
        let packet = inner.last.clone();
        self.queue(inner, packet);
    }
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
    let State::Gamepad { held, left_stick, right_stick, left_trigger, right_trigger, .. } = state else {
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
        };
        p[byte] |= 1 << bit;
    }
    // Triggers 0 to 1023, sticks signed 16-bit with +y up (xpad flips y for evdev).
    for (at, v) in [(6, left_trigger), (8, right_trigger)] {
        p[at..at + 2].copy_from_slice(&((v.clamp(0.0, 1.0) * 1023.0).round() as u16).to_le_bytes());
    }
    for (i, v) in [left_stick[0], left_stick[1], right_stick[0], right_stick[1]].iter().enumerate() {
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
        let guide = matches!(state, State::Gamepad { held, .. } if held.contains(&GamepadButton::Guide));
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
            self.queue(&mut inner, vec![CMD_VIRTUAL_KEY, OPT_INTERNAL, 0, 2, u8::from(guide), 0x5B]);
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
            // A new configuration is a new start: the pad waits for xpad's power-on again.
            let mut inner = self.lock();
            inner.outputs.configured = setup.value == 1;
            inner.outputs.powered = false;
            inner.queue.clear();
            return ControlReply::Ack;
        }
        standard(setup, &self.identity, &self.device_descriptor, &self.configuration).unwrap_or(ControlReply::Stall)
    }

    fn poll_in(&self, ep: u32, max_len: usize) -> Option<Vec<u8>> {
        if ep != u32::from(EP_IN) {
            return None;
        }
        let mut inner = self.lock();
        let mut p = inner.queue.pop_front()?;
        inner.delivered += 1;
        p.truncate(max_len);
        Some(p)
    }

    fn unpoll_in(&self, ep: u32, packet: Vec<u8>) {
        if ep != u32::from(EP_IN) {
            return;
        }
        let mut inner = self.lock();
        inner.queue.push_front(packet);
        inner.delivered -= 1;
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

    /// Power on (0x05, payload 0x00) starts the reports over, with the pad as it is: xpad sends
    /// it each time a program opens the pad (`xpad_start_input`); rumble (0x09)
    /// sets the motors; an LED command (0x0A) sets the guide button's light. Others are
    /// taken and ignored.
    fn bulk_out(&self, _ep: u32, data: &[u8]) -> bool {
        let mut inner = self.lock();
        match data {
            [CMD_POWER, _, _, _, 0x00, ..] => {
                inner.outputs.powered = true;
                self.restart(&mut inner);
            }
            // Payload: a sub-command, the motors it sets (bit 0 right, 1 left, 2 right
            // trigger, 3 left trigger), then left trigger, right trigger, left, right.
            [CMD_RUMBLE, _, _, _, _, mask, lt, rt, left, right, ..] => {
                let mut m = inner.outputs.rumble.unwrap_or_default();
                for (bit, slot, v) in [(1, 0, left), (0, 1, right), (3, 2, lt), (2, 3, rt)] {
                    if mask & (1 << bit) != 0 {
                        m[slot] = *v;
                    }
                }
                inner.outputs.rumble = Some(m);
            }
            [CMD_LED, _, _, _, _, mode, brightness, ..] => inner.outputs.led = Some([*mode, *brightness]),
            _ => {}
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_hardware_core::{GamepadModel, InputEvent, Stick, Trigger};

    fn pad(model: GamepadModel) -> Arc<GipPad> {
        let rest = State::gamepad(model, false).unwrap();
        let identity = Identity { vendor_id: 0x045e, product_id: 0x0b12, bcd_device: 0x0100, manufacturer: "agent-hardware".into(), product: "Xbox".into(), serial: "AH-x1".into() };
        GipPad::new(identity, &rest)
    }

    #[test]
    fn interface_zero_is_gip_with_two_interrupt_endpoints() {
        let p = pad(GamepadModel::XboxSeries);
        let ControlReply::Data(c) = p.control(Setup { request_type: 0x80, request: 6, value: 0x0200, index: 0, length: 255 }, &[]) else { panic!() };
        assert_eq!(&c[9..18], &[9, 4, 0, 0, 2, 0xFF, 0x47, 0xD0, 0]);
        assert_eq!((c[20], c[27]), (0x82, 0x02));
        let ControlReply::Data(d) = p.control(Setup { request_type: 0x80, request: 6, value: 0x0100, index: 0, length: 18 }, &[]) else { panic!() };
        assert!(u16::from_le_bytes([d[12], d[13]]) < 0x0500, "xpad reads the old Elite 2 paddle layout");
    }

    #[test]
    fn power_on_starts_the_reports_and_input_carries_the_pad() {
        let p = pad(GamepadModel::XboxSeries);
        assert!(p.poll_in(2, 64).is_none());
        p.bulk_out(2, &[CMD_POWER, OPT_INTERNAL, 1, 1, 0x00]);
        let rest = p.poll_in(2, 64).unwrap();
        assert_eq!((rest[0], rest[3], rest.len()), (CMD_INPUT, INPUT_PAYLOAD, 48));
        let mut s = State::gamepad(GamepadModel::XboxSeries, false).unwrap();
        for e in [
            InputEvent::PadButton { button: GamepadButton::A, down: true },
            InputEvent::PadButton { button: GamepadButton::Share, down: true },
            InputEvent::PadButton { button: GamepadButton::Guide, down: true },
            InputEvent::Stick { stick: Stick::Left, x: 0.0, y: 1.0 },
            InputEvent::Trigger { trigger: Trigger::Right, value: 1.0 },
        ] {
            s.apply(&e).unwrap();
        }
        p.push(&s);
        let key = p.poll_in(2, 64).unwrap();
        assert_eq!((key[0], key[4]), (CMD_VIRTUAL_KEY, 1));
        let r = p.poll_in(2, 64).unwrap();
        assert_eq!((r[4], r[22]), (0x10, 0x01), "A; share");
        assert_eq!((u16::from_le_bytes([r[8], r[9]]), i16::from_le_bytes([r[12], r[13]])), (1023, 32767));
    }

    #[test]
    fn each_power_on_starts_over_from_the_pad_as_it_is() {
        let p = pad(GamepadModel::XboxSeries);
        p.bulk_out(2, &[CMD_POWER, OPT_INTERNAL, 1, 1, 0x00]);
        let mut s = State::gamepad(GamepadModel::XboxSeries, false).unwrap();
        for down in [true, false, true] {
            s.apply(&InputEvent::PadButton { button: GamepadButton::A, down }).unwrap();
            p.push(&s);
        }
        // The program closed the pad and opened it again: xpad powers it on anew.
        p.bulk_out(2, &[CMD_POWER, OPT_INTERNAL, 2, 1, 0x00]);
        let now = p.poll_in(2, 64).unwrap();
        assert_eq!((now[0], now[4]), (CMD_INPUT, 0x10), "A, as it is held now");
        assert!(p.poll_in(2, 64).is_none(), "no backlog from before");
    }

    #[test]
    fn paddles_and_rumble() {
        let p = pad(GamepadModel::XboxElite2);
        p.bulk_out(2, &[CMD_POWER, OPT_INTERNAL, 1, 1, 0x00]);
        p.poll_in(2, 64).unwrap();
        let mut s = State::gamepad(GamepadModel::XboxElite2, false).unwrap();
        s.apply(&InputEvent::PadButton { button: GamepadButton::Paddle3, down: true }).unwrap();
        p.push(&s);
        let r = p.poll_in(2, 64).unwrap();
        assert_eq!((r[18], r[19]), (0x04, 0), "P3 (upper left) is bit 2, in the default profile");
        p.bulk_out(2, &[CMD_RUMBLE, 0, 1, 9, 0, 0x0F, 10, 20, 100, 50, 0xFF, 0, 0xFF]);
        assert_eq!(p.observed()["rumble"], json!({ "left": 1.0, "right": 0.5, "left_trigger": 0.1, "right_trigger": 0.2 }));
    }
}
