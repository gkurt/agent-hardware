//! Valve's Steam Controller of 2026 on its cable: the protocol that SDL's driver
//! (`SDL_hidapi_steam_triton.c`; Triton is its name for the controller) and Linux's hid-steam
//! (which calls it Ibex) speak. The layouts are from those two and SDL's
//! `controller_structs.h`.
//!
//! The controller is one HID interface. A driver sends it commands in feature report 1 and
//! reads the answer from the same report. Input report 0x42 is the whole pad: buttons, sticks,
//! triggers, both trackpads and the motion sensors. Report 0x43 is the battery. Rumble is
//! output report 0x80.
//!
//! The reports are vendor data, so only a program that knows the controller, such as a game
//! with SDL, sees a gamepad. Until one does, the real controller acts as a mouse and keyboard
//! ("lizard mode"), which is left out.

use crate::descriptors::Identity;
use crate::hid_reports::{HidShell, Items, ReportKind, ReportRequest, APPLICATION, DATA_VAR};
use crate::pad::{saturate, sensor_frame, Changes, Controller};
use crate::server::{ControlReply, Function, Setup};
use agent_hardware_core::{GamepadButton, PeripheralBattery, State};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::Notify;
use web_time::Instant;

const INPUT_STATE: u8 = 0x42;
const INPUT_STATE_LEN: usize = 54;
const INPUT_BATTERY: u8 = 0x43;
const INPUT_BATTERY_LEN: usize = 15;
const FEATURE_COMMAND: u8 = 0x01;
const FEATURE_LEN: usize = 64;
const OUTPUT_RUMBLE: u8 = 0x80;
const OUTPUT_PULSE: u8 = 0x81;
/// The haptic output reports and their sizes with the ID: rumble, pulse, command, tone, sweep
/// and script. The last four are taken and not shown.
const OUTPUTS: [(u8, u8); 6] = [
    (OUTPUT_RUMBLE, 10),
    (OUTPUT_PULSE, 8),
    (0x82, 4),
    (0x83, 10),
    (0x84, 9),
    (0x85, 4),
];

// Commands in the feature report, and what they take.
const CMD_GET_ATTRIBUTES: u8 = 0x83;
const CMD_SET_SETTINGS: u8 = 0x87;
const CMD_GET_STRING: u8 = 0xAE;
const ATTRIBUTE_INTERVAL_US: u8 = 0x0C;
const STRING_LEN: usize = 21;
/// The longest serial number hid-steam takes: it names a thermal zone after the controller, and
/// with a longer name the kernel refuses the zone and the battery with it.
const SERIAL_LEN: usize = 13;
const SETTING_LIZARD_MODE: u8 = 9;

/// How often the state goes out: about the real controller's 4032 µs.
const STREAM_INTERVAL: Duration = Duration::from_millis(4);
/// A battery report every this many state reports, about a second apart.
const BATTERY_EVERY: u32 = 250;

/// Sensor scales, as SDL reads them: ±2 g and ±2000 degrees a second.
const ACCEL_PER_G: f32 = 16384.0;
const GYRO_PER_DPS: f32 = 32768.0 / 2000.0;

/// A trackpad's pressure under a resting finger, and pressed down. Neither driver says what is
/// typical; SDL takes 32768 for all of it.
const PRESSURE_TOUCH: u16 = 2000;
const PRESSURE_CLICK: u16 = 20000;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Outputs {
    /// The low-frequency motor on the left and the high-frequency one on the right.
    rumble: Option<[u16; 2]>,
    /// The last haptic pulse: the side, then on and off times in µs and the count.
    pulse: Option<(u8, [u16; 3])>,
    lizard_mode: Option<bool>,
}

struct Inner {
    outputs: Outputs,
    states: Changes<State>,
    /// The answer to the last command, for the host's next read of the feature report.
    answer: Vec<u8>,
    sequence: u8,
    /// State reports until the next battery report.
    until_battery: u32,
}

pub struct SteamController {
    shell: HidShell,
    inner: Mutex<Inner>,
    started: Instant,
}

impl SteamController {
    pub fn new(identity: Identity, rest: &State) -> Arc<Self> {
        Arc::new(SteamController {
            shell: HidShell::with_out(
                identity,
                report_descriptor(),
                STREAM_INTERVAL.as_millis() as u8,
                0x0100,
            ),
            inner: Mutex::new(Inner {
                outputs: Outputs::default(),
                states: Changes::new(rest.clone()),
                answer: answer(0, &[]),
                sequence: 0,
                until_battery: 0,
            }),
            started: Instant::now(),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Take a command: the report's ID, the command, the length of what follows, then that.
    fn command(&self, data: &[u8]) {
        let [FEATURE_COMMAND, cmd, len, args @ ..] = data else {
            return;
        };
        let args = &args[..usize::from(*len).min(args.len())];
        let mut inner = self.lock();
        let reply = match *cmd {
            // A string by its number: the serial number, whichever is asked.
            CMD_GET_STRING => {
                let mut r = vec![args.first().copied().unwrap_or(1)];
                // Its end, which tells the session's devices apart.
                let serial = self.shell.identity().serial.as_bytes();
                r.extend_from_slice(&serial[serial.len().saturating_sub(SERIAL_LEN)..]);
                r.resize(STRING_LEN, 0);
                r
            }
            // Attributes are a number and a 32-bit value each. This is the one drivers use.
            CMD_GET_ATTRIBUTES => {
                let mut r = vec![ATTRIBUTE_INTERVAL_US];
                r.extend_from_slice(&(STREAM_INTERVAL.as_micros() as u32).to_le_bytes());
                r
            }
            CMD_SET_SETTINGS => {
                for setting in args.chunks_exact(3) {
                    if setting[0] == SETTING_LIZARD_MODE {
                        inner.outputs.lizard_mode = Some(setting[1] != 0 || setting[2] != 0);
                    }
                }
                Vec::new()
            }
            // Anything else is taken without an answer.
            _ => Vec::new(),
        };
        inner.answer = answer(*cmd, &reply);
    }

    /// Take an output report.
    fn output(&self, data: &[u8]) {
        let word = |i: usize| u16::from_le_bytes([data[i], data[i + 1]]);
        match data {
            // The type and the intensity (0 from both drivers), then each side's speed and gain.
            [OUTPUT_RUMBLE, ..] if data.len() >= 10 => {
                self.lock().outputs.rumble = Some([word(4), word(7)])
            }
            [OUTPUT_PULSE, side, ..] if data.len() >= 8 => {
                self.lock().outputs.pulse = Some((*side, [word(2), word(4), word(6)]))
            }
            _ => {}
        }
    }

    /// One report of the stream, `elapsed` into the controller's time: the battery when its
    /// turn comes, else the oldest change still waiting, or the pad as it is. Nothing while the
    /// host has yet to take the last one.
    fn stream(&self, elapsed: Duration) {
        let mut inner = self.lock();
        if self.shell.pending() {
            return;
        }
        let report = if inner.until_battery == 0 {
            inner.until_battery = BATTERY_EVERY;
            battery_report(&inner.states.now().battery().unwrap_or_default())
        } else {
            inner.until_battery -= 1;
            inner.sequence = inner.sequence.wrapping_add(1);
            state_report(&inner.states.take(), inner.sequence, elapsed)
        };
        drop(inner);
        self.shell.push(report);
    }
}

/// The feature report that answers `cmd` with `data`.
fn answer(cmd: u8, data: &[u8]) -> Vec<u8> {
    let mut r = vec![FEATURE_COMMAND, cmd, data.len() as u8];
    r.extend_from_slice(data);
    r.resize(FEATURE_LEN, 0);
    r
}

/// The buttons' bits, from the first of the four bytes.
fn button_bit(b: GamepadButton) -> Option<u32> {
    Some(match b {
        GamepadButton::A => 0,
        GamepadButton::B => 1,
        GamepadButton::X => 2,
        GamepadButton::Y => 3,
        GamepadButton::QuickAccess => 4,
        GamepadButton::RightStick => 5,
        GamepadButton::Start => 6,
        GamepadButton::Paddle1 => 7,
        GamepadButton::Paddle2 => 8,
        GamepadButton::RightBumper => 9,
        GamepadButton::DpadDown => 10,
        GamepadButton::DpadRight => 11,
        GamepadButton::DpadLeft => 12,
        GamepadButton::DpadUp => 13,
        GamepadButton::Back => 14,
        GamepadButton::LeftStick => 15,
        GamepadButton::Guide => 16,
        GamepadButton::Paddle3 => 17,
        GamepadButton::Paddle4 => 18,
        GamepadButton::LeftBumper => 19,
        GamepadButton::RightPad => 22,
        GamepadButton::LeftPad => 26,
        // Not on this controller: core refuses them for this model.
        GamepadButton::Share
        | GamepadButton::MicMute
        | GamepadButton::Touchpad
        | GamepadButton::Fn1
        | GamepadButton::Fn2
        | GamepadButton::C => return None,
    })
}
// What a hand does to the controller besides pressing: touching a stick or a trackpad, and
// pulling a trigger all the way. Nothing sets the touch on the grips (28 and 29).
const RIGHT_STICK_TOUCH: u32 = 20;
const RIGHT_PAD_TOUCH: u32 = 21;
const RIGHT_TRIGGER_FULL: u32 = 23;
const LEFT_STICK_TOUCH: u32 = 24;
const LEFT_PAD_TOUCH: u32 = 25;
const LEFT_TRIGGER_FULL: u32 = 27;

fn state_report(state: &State, sequence: u8, elapsed: Duration) -> Vec<u8> {
    let mut r = vec![0u8; INPUT_STATE_LEN];
    r[0] = INPUT_STATE;
    r[1] = sequence;
    let State::Gamepad {
        held,
        left_stick,
        right_stick,
        left_trigger,
        right_trigger,
        motion,
        touchpad,
        ..
    } = state
    else {
        return r;
    };
    let [left_pad, right_pad] = touchpad.unwrap_or_default();
    let moved =
        |stick: &[f32; 2], click: GamepadButton| *stick != [0.0; 2] || held.contains(&click);
    let touches = [
        (
            LEFT_STICK_TOUCH,
            moved(left_stick, GamepadButton::LeftStick),
        ),
        (
            RIGHT_STICK_TOUCH,
            moved(right_stick, GamepadButton::RightStick),
        ),
        (LEFT_PAD_TOUCH, left_pad.is_some()),
        (RIGHT_PAD_TOUCH, right_pad.is_some()),
        (LEFT_TRIGGER_FULL, *left_trigger >= 1.0),
        (RIGHT_TRIGGER_FULL, *right_trigger >= 1.0),
    ];
    let touched = touches.iter().filter(|(_, is)| *is).map(|(bit, _)| *bit);
    let bits = held
        .iter()
        .filter_map(|b| button_bit(*b))
        .chain(touched)
        .fold(0u32, |bits, b| bits | 1 << b);
    r[2..6].copy_from_slice(&bits.to_le_bytes());
    // Triggers 0 to 32767, then the sticks, up positive.
    let axes = [
        left_trigger.clamp(0.0, 1.0),
        right_trigger.clamp(0.0, 1.0),
        left_stick[0],
        left_stick[1],
        right_stick[0],
        right_stick[1],
    ];
    for (i, v) in axes.into_iter().enumerate() {
        r[6 + i * 2..8 + i * 2].copy_from_slice(&saturate(v * 32767.0).to_le_bytes());
    }
    // Each trackpad's x and y about its centre, up positive, and the pressure.
    for (at, finger, click) in [
        (18, left_pad, GamepadButton::LeftPad),
        (24, right_pad, GamepadButton::RightPad),
    ] {
        let [x, y] = finger.map_or([0; 2], |[x, y]| {
            [x - 0.5, 0.5 - y].map(|v| saturate(v * 65536.0))
        });
        let pressure = match (held.contains(&click), finger.is_some()) {
            (true, _) => PRESSURE_CLICK,
            (false, true) => PRESSURE_TOUCH,
            (false, false) => 0,
        };
        r[at..at + 2].copy_from_slice(&x.to_le_bytes());
        r[at + 2..at + 4].copy_from_slice(&y.to_le_bytes());
        r[at + 4..at + 6].copy_from_slice(&pressure.to_le_bytes());
    }
    // The time in µs, the accelerometer and the gyroscope. The orientation after them, which
    // neither driver reads, stays 0.
    r[30..34].copy_from_slice(&(elapsed.as_micros() as u32).to_le_bytes());
    let (accel, gyro) = sensor_frame(&motion.unwrap_or_default());
    for (i, v) in accel
        .map(|v| v * ACCEL_PER_G)
        .into_iter()
        .chain(gyro.map(|v| v * GYRO_PER_DPS))
        .enumerate()
    {
        r[34 + i * 2..36 + i * 2].copy_from_slice(&saturate(v).to_le_bytes());
    }
    r
}

/// The battery: its state (1 discharging, 2 charging, 4 charged), the charge in percent, then
/// the battery's, the system's and the input voltage (mV), the battery's and the input current
/// (mA) and the temperature (thousandths of a degree Celsius).
fn battery_report(b: &PeripheralBattery) -> Vec<u8> {
    let state = match (b.charging, b.plugged && b.level >= 100) {
        (true, _) => 2,
        (false, true) => 4,
        (false, false) => 1,
    };
    let volts = 3300 + u16::from(b.level.min(100)) * 9;
    let mut r = vec![INPUT_BATTERY, state, b.level.min(100)];
    for word in [volts, volts, if b.plugged { 5000 } else { 0 }, 0, 0, 25000] {
        r.extend_from_slice(&word.to_le_bytes());
    }
    r
}

/// The reports the drivers use, in one vendor collection. Its usage must not be 2: hid-steam
/// takes that for the wireless puck's charging contacts.
fn report_descriptor() -> Vec<u8> {
    let mut d = Items::default();
    d.usage_page(0xFF00)
        .usage(0x01)
        .collection(APPLICATION)
        .logical(0, 255);
    for (id, len) in [
        (INPUT_STATE, INPUT_STATE_LEN),
        (INPUT_BATTERY, INPUT_BATTERY_LEN),
    ] {
        d.report_id(id)
            .usage(u16::from(id))
            .fields(8, (len - 1) as u8)
            .input(DATA_VAR);
    }
    for (id, len) in OUTPUTS {
        d.report_id(id)
            .usage(u16::from(id))
            .fields(8, len - 1)
            .output(DATA_VAR);
    }
    d.report_id(FEATURE_COMMAND)
        .usage(0x01)
        .fields(8, (FEATURE_LEN - 1) as u8)
        .feature(DATA_VAR);
    d.end();
    d.0
}

impl Controller for SteamController {
    fn identity(&self) -> &Identity {
        self.shell.identity()
    }

    fn configured(&self) -> bool {
        self.shell.configured()
    }

    fn push(&self, state: &State) {
        let mut inner = self.lock();
        if inner.states.now().battery() != state.battery() {
            inner.until_battery = 0;
        }
        // The stream runs from the host's first poll.
        let polled = self.shell.delivered() > 0;
        inner.states.push(state.clone(), polled);
    }

    fn observed(&self) -> Value {
        let o = self.lock().outputs;
        json!({
            "configured": self.shell.configured(),
            "reports_delivered": self.shell.delivered(),
            // 0 to 1, the scale `trigger` takes.
            "rumble": o.rumble.map(|[left, right]| json!({ "left": f64::from(left) / 65535.0, "right": f64::from(right) / 65535.0 })),
            "haptic_pulse": o.pulse.map(|(side, [on, off, count])| json!({ "side": side, "on_us": on, "off_us": off, "count": count })),
            // Whether the host asked for the real controller's mouse and keyboard mode.
            "lizard_mode": o.lizard_mode,
        })
    }

    fn protocol(&self) -> &'static str {
        "steam-controller"
    }

    fn function(self: Arc<Self>) -> Arc<dyn Function> {
        self
    }
}

impl Function for SteamController {
    fn control(&self, setup: Setup, data: &[u8]) -> ControlReply {
        self.shell.control(setup, data, |request| match request {
            ReportRequest::Get {
                kind: ReportKind::Feature,
                id: FEATURE_COMMAND,
            } => ControlReply::Data(self.lock().answer.clone()),
            ReportRequest::Get { .. } => ControlReply::Stall,
            ReportRequest::Set {
                kind: ReportKind::Feature,
                data,
                ..
            } => {
                self.command(data);
                ControlReply::Ack
            }
            ReportRequest::Set {
                kind: ReportKind::Output,
                data,
                ..
            } => {
                self.output(data);
                ControlReply::Ack
            }
            ReportRequest::Set { .. } => ControlReply::Ack,
        })
    }

    fn poll_in(&self, ep: u32, max_len: usize) -> Option<Vec<u8>> {
        self.shell.poll_in(ep, max_len)
    }

    fn unpoll_in(&self, ep: u32, data: Vec<u8>) {
        self.shell.unpoll_in(ep, data);
    }

    fn has_in(&self, ep: u32) -> bool {
        self.shell.has_in(ep)
    }

    fn ready(&self) -> &Notify {
        self.shell.ready()
    }

    fn has_out(&self, ep: u32) -> bool {
        self.shell.has_out(ep)
    }

    fn bulk_out(&self, _ep: u32, data: &[u8]) -> bool {
        self.output(data);
        true
    }

    fn tick_interval(&self) -> Option<Duration> {
        Some(STREAM_INTERVAL)
    }

    fn tick(&self) {
        self.stream(self.started.elapsed());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_hardware_core::{GamepadModel, InputEvent, Motion, Stick, Trigger, MAX_TOUCHES};

    fn pad() -> (Arc<SteamController>, State) {
        let state = State::gamepad(GamepadModel::SteamController, false).unwrap();
        let identity = Identity {
            vendor_id: 0x28de,
            product_id: 0x1302,
            bcd_device: 0x0100,
            manufacturer: "agent-hardware".into(),
            product: "Steam Controller".into(),
            serial: "AH25A60AD5-pad1".into(),
        };
        (SteamController::new(identity, &state), state)
    }

    fn report(p: &SteamController) -> Vec<u8> {
        p.stream(Duration::from_millis(4));
        p.poll_in(1, 64).expect("a report")
    }

    /// Send a command in the feature report and read the answer, as both drivers do.
    fn exchange(p: &SteamController, command: &[u8]) -> Vec<u8> {
        let mut data = vec![FEATURE_COMMAND];
        data.extend_from_slice(command);
        data.resize(FEATURE_LEN, 0);
        let setup = |request_type: u8, request: u8| Setup {
            request_type,
            request,
            value: 0x0301,
            index: 0,
            length: 64,
        };
        assert_eq!(p.control(setup(0x21, 0x09), &data), ControlReply::Ack);
        let ControlReply::Data(r) = p.control(setup(0xA1, 0x01), &[]) else {
            panic!("no answer")
        };
        assert_eq!((r.len(), r[0], r[1]), (64, 1, command[0]));
        r[2..].to_vec()
    }

    #[test]
    fn it_answers_the_drivers_commands() {
        let (p, _) = pad();
        let serial = exchange(&p, &[CMD_GET_STRING, 0x15, 0x01]);
        assert_eq!(
            (serial[0], serial[1], &serial[2..16]),
            (21, 1, &b"25A60AD5-pad1\0"[..])
        );
        let attributes = exchange(&p, &[CMD_GET_ATTRIBUTES, 0]);
        assert_eq!(
            &attributes[..6],
            &[5, ATTRIBUTE_INTERVAL_US, 0xA0, 0x0F, 0, 0]
        );
        // SDL turns lizard mode off and the sensors on in one go.
        assert_eq!(
            exchange(
                &p,
                &[CMD_SET_SETTINGS, 6, SETTING_LIZARD_MODE, 0, 0, 48, 0x18, 0]
            )[0],
            0
        );
        assert_eq!(p.observed()["lizard_mode"], json!(false));
    }

    #[test]
    fn the_state_report_carries_the_whole_pad() {
        let (p, mut s) = pad();
        let battery = report(&p);
        assert_eq!(
            (battery.len(), battery[0], battery[1], battery[2]),
            (15, INPUT_BATTERY, 1, 100)
        );
        let rest = report(&p);
        assert_eq!(
            (rest.len(), rest[0], &rest[2..30]),
            (54, INPUT_STATE, &[0; 28][..])
        );
        for button in [
            GamepadButton::A,
            GamepadButton::Paddle2,
            GamepadButton::Paddle3,
            GamepadButton::LeftPad,
            GamepadButton::QuickAccess,
        ] {
            s.apply(&InputEvent::PadButton { button, down: true })
                .unwrap();
        }
        s.apply(&InputEvent::Trigger {
            trigger: Trigger::Right,
            value: 1.0,
        })
        .unwrap();
        s.apply(&InputEvent::Stick {
            stick: Stick::Left,
            x: -1.0,
            y: 1.0,
        })
        .unwrap();
        let mut points = [None; MAX_TOUCHES];
        (points[0], points[1]) = (Some([0.5, 0.0]), Some([1.0, 0.75]));
        s.apply(&InputEvent::Touch { points }).unwrap();
        s.apply(&InputEvent::Motion(Motion {
            accel: [0.0, 0.0, -agent_hardware_core::G],
            gyro: [100.0, 0.0, -1000.0],
        }))
        .unwrap();
        p.push(&s);
        let r = report(&p);
        let word = |i: usize| i16::from_le_bytes([r[i], r[i + 1]]);
        assert_eq!(&r[2..6], &[0x11, 0x01, 0xA2, 0x07], "A and quick access; R5; L4, right pad touch, right trigger full; left stick and pad touch, left pad click");
        assert_eq!(
            (word(6), word(8), word(10), word(12)),
            (0, 32767, -32767, 32767)
        );
        assert_eq!(
            (word(18), word(20), word(22)),
            (0, 32767, 20000),
            "the left pad's top, pressed"
        );
        assert_eq!(
            (word(24), word(26), word(28)),
            (32767, -16384, 2000),
            "the right pad's right edge, low"
        );
        assert_eq!(
            (word(38), word(40), word(44)),
            (16384, 1638, -16384),
            "1 g up; 100 and -1000 °/s"
        );
    }

    #[test]
    fn a_new_charge_goes_out_first_and_a_tap_keeps_its_reports() {
        let (p, mut s) = pad();
        report(&p);
        s.set_battery(PeripheralBattery {
            level: 42,
            plugged: true,
            charging: true,
        })
        .unwrap();
        p.push(&s);
        for down in [true, false] {
            s.apply(&InputEvent::PadButton {
                button: GamepadButton::A,
                down,
            })
            .unwrap();
            p.push(&s);
        }
        let b = report(&p);
        assert_eq!((b[0], b[1], b[2]), (INPUT_BATTERY, 2, 42));
        assert_eq!([(); 3].map(|()| report(&p)[2]), [0, 1, 0]);
    }

    #[test]
    fn rumble_and_pulses_are_shown() {
        let (p, _) = pad();
        p.bulk_out(2, &[OUTPUT_RUMBLE, 0, 0, 0, 0xFF, 0xFF, 0, 0x00, 0x00, 0]);
        p.bulk_out(2, &[OUTPUT_PULSE, 1, 0x90, 0x01, 0, 0, 1, 0]);
        let v = p.observed();
        assert_eq!(v["rumble"], json!({ "left": 1.0, "right": 0.0 }));
        assert_eq!(
            v["haptic_pulse"],
            json!({ "side": 1, "on_us": 400, "off_us": 0, "count": 1 })
        );
    }

    #[test]
    fn the_descriptor_declares_every_report_at_its_size() {
        let bits = crate::hid::tests::report_bits(&report_descriptor());
        assert_eq!(
            (
                bits[&(0x80, INPUT_STATE)],
                bits[&(0x80, INPUT_BATTERY)],
                bits[&(0xB0, FEATURE_COMMAND)]
            ),
            (53 * 8, 14 * 8, 63 * 8)
        );
        for (id, len) in OUTPUTS {
            assert_eq!(bits[&(0x90, id)], (u32::from(len) - 1) * 8);
        }
    }
}
