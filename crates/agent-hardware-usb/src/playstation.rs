//! A DualSense, DualSense Edge or DualShock 4 on USB: the reports Linux's hid-playstation reads
//! (`drivers/hid/hid-playstation.c`, v6.8), which SDL, Steam and games on every OS read too.
//!
//! The driver binds by Sony's vendor and product ids, then asks for three feature reports
//! (pairing, firmware and calibration) and takes input report 1, 64 bytes, as the pad's whole
//! state: sticks, triggers, buttons, motion, touchpad and battery. It sends rumble, the
//! lightbar, the player LEDs and the mic LED in an output report on the interrupt OUT
//! endpoint, which it needs (usbhid sends `hid_hw_output_report` nowhere else). Games send
//! the DualSense's adaptive-trigger effects in the same report.
//!
//! The Edge speaks the DualSense's protocol. Its function buttons and paddles are four more
//! bits of the report (`DS_EDGE_BUTTONS_FN1` and on in newer kernels' hid-playstation, and
//! SDL's SDL_hidapi_ps5.c). Its stored profiles, which only Sony's own app reads and writes,
//! are left out.
//!
//! The report descriptor is agent-hardware's own: hid-playstation reads raw reports, so only
//! the report IDs and sizes must match the real pad's. It names the sticks, triggers, hat and
//! buttons with Generic Desktop and Button usages, as the real one does, so an OS without the
//! driver still sees a gamepad.

use crate::descriptors::Identity;
use crate::hid_reports::{
    HidShell, Items, ReportKind, ReportRequest, APPLICATION, CONST_VAR, DATA_VAR,
};
use crate::pad::{controller_frame, saturate, Controller};
use crate::server::{ControlReply, Function, Setup};
use agent_hardware_core::{
    bluetooth_address, GamepadButton, PeripheralBattery, Point, State, PAD_TOUCHES,
};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::Notify;
use web_time::Instant;

/// Which PlayStation pad.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sony {
    DualSense,
    DualSenseEdge,
    DualShock4,
}

// hid-playstation.c: report IDs and sizes on USB, each size counting the ID.
const INPUT_REPORT: u8 = 0x01;
const INPUT_LEN: usize = 64;
const DS_OUTPUT_REPORT: u8 = 0x02;
const DS_OUTPUT_LEN: usize = 63;
const DS_CALIBRATION: (u8, usize) = (0x05, 41);
const DS_PAIRING: (u8, usize) = (0x09, 20);
const DS_FIRMWARE: (u8, usize) = (0x20, 64);
const DS4_OUTPUT_REPORT: u8 = 0x05;
const DS4_OUTPUT_LEN: usize = 32;
const DS4_CALIBRATION: (u8, usize) = (0x02, 37);
const DS4_PAIRING: (u8, usize) = (0x12, 16);
const DS4_FIRMWARE: (u8, usize) = (0xA3, 49);

/// The calibration the pad reports, chosen so that the driver's scaling is exact: the
/// accelerometer reads 8192 counts a g (its `DS_ACC_RES_PER_G`, with no bias), the gyroscope
/// 16 counts a degree a second (an 1080 °/s span over ±8640 counts). Raw readings are then
/// value × these.
const ACCEL_PER_G: f32 = 8192.0;
const GYRO_PER_DPS: f32 = 16.0;
const GYRO_SPEED: i16 = 540;

/// The touchpad's resolution (`DS_TOUCHPAD_WIDTH`, `DS4_TOUCHPAD_HEIGHT` and so on).
fn touchpad_size(sony: Sony) -> (f32, f32) {
    match sony {
        Sony::DualSense | Sony::DualSenseEdge => (1920.0, 1080.0),
        Sony::DualShock4 => (1920.0, 942.0),
    }
}

/// What the host last set, from its output reports.
#[derive(Debug, Clone, Default, PartialEq)]
struct Outputs {
    /// Left (big, low-frequency) and right motors, 0 to 255.
    rumble: Option<[u8; 2]>,
    lightbar: Option<[u8; 3]>,
    /// The DualShock 4's lightbar blink, on and off times in centiseconds.
    blink: Option<[u8; 2]>,
    /// The DualSense's five player LEDs, bit 0 the leftmost.
    player_leds: Option<u8>,
    /// The DualSense's mic LED: 0 off, 1 on, 2 pulsing.
    mic_led: Option<u8>,
    /// The DualSense's adaptive-trigger effects, left and right: 11 bytes each, the mode
    /// first.
    triggers: [Option<[u8; 11]>; 2],
}

struct Inner {
    outputs: Outputs,
    /// The fingers of the last report and their tracking numbers, which count up with each
    /// new touch as the pad's do.
    touches: [Option<Point>; PAD_TOUCHES],
    ids: [u8; PAD_TOUCHES],
    next_id: u8,
    sequence: u8,
}

pub struct PlayStationPad {
    sony: Sony,
    shell: HidShell,
    mac: [u8; 6],
    inner: Mutex<Inner>,
    started: Instant,
}

impl PlayStationPad {
    /// The pad, with its battery as plugged.
    pub fn new(sony: Sony, identity: Identity, rest: &State) -> Arc<Self> {
        let mac = bluetooth_address(&identity.serial);
        // A pad's polling interval: 4 ms, 250 reports a second (the DualSense asks for 4,
        // the DualShock 4 for 5).
        let pad = Arc::new(PlayStationPad {
            sony,
            shell: HidShell::with_out(identity, report_descriptor(sony), 4, 0x0100),
            mac,
            inner: Mutex::new(Inner {
                outputs: Outputs::default(),
                touches: [None; PAD_TOUCHES],
                ids: [0; PAD_TOUCHES],
                next_id: 0,
                sequence: 0,
            }),
            started: Instant::now(),
        });
        // The pad at rest, with its charge, for the driver's first read.
        pad.push(rest);
        pad
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn feature(&self, id: u8) -> Option<Vec<u8>> {
        let (calibration, pairing, firmware) = match self.sony {
            Sony::DualSense | Sony::DualSenseEdge => (DS_CALIBRATION, DS_PAIRING, DS_FIRMWARE),
            Sony::DualShock4 => (DS4_CALIBRATION, DS4_PAIRING, DS4_FIRMWARE),
        };
        let blank = |(id, len): (u8, usize)| {
            let mut r = vec![0u8; len];
            r[0] = id;
            r
        };
        if id == pairing.0 {
            // The address at bytes 1 to 6, last octet first (the driver prints it `%pMR`).
            let mut r = blank(pairing);
            for (i, b) in self.mac.iter().rev().enumerate() {
                r[1 + i] = *b;
            }
            return Some(r);
        }
        if id == firmware.0 {
            let mut r = blank(firmware);
            match self.sony {
                // Hardware and firmware versions (le32 at 24 and 28), and the update version
                // at 44: 2.36, past the 2.21 the driver needs to use rumble v2.
                Sony::DualSense | Sony::DualSenseEdge => {
                    r[24..28].copy_from_slice(&0x0000_0611u32.to_le_bytes());
                    r[28..32].copy_from_slice(&0x0110_002Au32.to_le_bytes());
                    r[44..46].copy_from_slice(&0x0224u16.to_le_bytes());
                }
                Sony::DualShock4 => {
                    r[35..37].copy_from_slice(&0x3100u16.to_le_bytes());
                    r[41..43].copy_from_slice(&0x8001u16.to_le_bytes());
                }
            }
            return Some(r);
        }
        if id == calibration.0 {
            // Gyro bias, then plus and minus for pitch, yaw and roll, the speed they were
            // taken at, then plus and minus for the accelerometer's x, y and z (the USB order
            // of both pads, `dualsense_get_calibration_data`).
            let span = (GYRO_PER_DPS * f32::from(GYRO_SPEED)) as i16;
            let one_g = ACCEL_PER_G as i16;
            let words: [i16; 17] = [
                0, 0, 0, span, -span, span, -span, span, -span, GYRO_SPEED, GYRO_SPEED, one_g,
                -one_g, one_g, -one_g, one_g, -one_g,
            ];
            let mut r = blank(calibration);
            for (i, w) in words.iter().enumerate() {
                r[1 + i * 2..3 + i * 2].copy_from_slice(&w.to_le_bytes());
            }
            return Some(r);
        }
        None
    }

    /// The input report for `state`.
    fn report(&self, state: &State) -> Vec<u8> {
        let mut r = vec![0u8; INPUT_LEN];
        r[0] = INPUT_REPORT;
        let State::Gamepad {
            held,
            left_stick,
            right_stick,
            left_trigger,
            right_trigger,
            motion,
            touchpad,
            battery,
            ..
        } = state
        else {
            return r;
        };
        let mut inner = self.lock();
        inner.sequence = inner.sequence.wrapping_add(1);
        let sticks = [
            left_stick[0],
            -left_stick[1],
            right_stick[0],
            -right_stick[1],
        ]
        .map(|v| ((v.clamp(-1.0, 1.0) + 1.0) * 127.5).round() as u8);
        let triggers =
            [left_trigger, right_trigger].map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8);
        let buttons = buttons(held, *left_trigger > 0.0, *right_trigger > 0.0);
        let (accel, gyro) = controller_frame(&motion.unwrap_or_default());
        let gyro = gyro.map(|v| saturate(v * GYRO_PER_DPS));
        let accel = accel.map(|v| saturate(v * ACCEL_PER_G));
        let fingers = self.fingers(&mut inner, &touchpad.unwrap_or_default());
        let battery = battery.unwrap_or_default();
        match self.sony {
            Sony::DualSense | Sony::DualSenseEdge => {
                r[1..5].copy_from_slice(&sticks);
                r[5..7].copy_from_slice(&triggers);
                r[7] = inner.sequence;
                r[8..11].copy_from_slice(&buttons);
                motion_fields(&mut r[16..28], gyro, accel);
                // 0.33 µs a count.
                let ticks = (self.started.elapsed().as_nanos() * 3 / 1000) as u32;
                r[28..32].copy_from_slice(&ticks.to_le_bytes());
                r[33..37].copy_from_slice(&fingers[0]);
                r[37..41].copy_from_slice(&fingers[1]);
                r[53] = dualsense_status(&battery);
            }
            Sony::DualShock4 => {
                r[1..5].copy_from_slice(&sticks);
                r[5..8].copy_from_slice(&buttons);
                // The low six bits of the third byte count reports.
                r[7] |= (inner.sequence & 0x3F) << 2;
                r[8..10].copy_from_slice(&triggers);
                // 5.33 µs a count.
                let ticks = (self.started.elapsed().as_micros() * 3 / 16) as u16;
                r[10..12].copy_from_slice(&ticks.to_le_bytes());
                motion_fields(&mut r[13..25], gyro, accel);
                r[30] = dualshock4_status(&battery);
                // One touch report: its timestamp, then the two fingers.
                r[33] = 1;
                r[34] = inner.sequence;
                r[35..39].copy_from_slice(&fingers[0]);
                r[39..43].copy_from_slice(&fingers[1]);
            }
        }
        r
    }

    /// The two touch points: a contact byte (bit 7 set when lifted, the touch's number below
    /// it), then x and y as 12-bit numbers packed in three bytes.
    fn fingers(
        &self,
        inner: &mut Inner,
        now: &[Option<Point>; PAD_TOUCHES],
    ) -> [[u8; 4]; PAD_TOUCHES] {
        let (w, h) = touchpad_size(self.sony);
        std::array::from_fn(|i| {
            if now[i].is_some() && inner.touches[i].is_none() {
                inner.ids[i] = inner.next_id;
                inner.next_id = (inner.next_id + 1) & 0x7F;
            }
            inner.touches[i] = now[i];
            match now[i] {
                Some([x, y]) => {
                    let x = ((x * w).round() as u16).min(w as u16 - 1);
                    let y = ((y * h).round() as u16).min(h as u16 - 1);
                    [
                        inner.ids[i],
                        x as u8,
                        ((x >> 8) as u8 & 0x0F) | ((y as u8 & 0x0F) << 4),
                        (y >> 4) as u8,
                    ]
                }
                None => [0x80 | inner.ids[i], 0, 0, 0],
            }
        })
    }

    /// Take an output report.
    fn output(&self, data: &[u8]) {
        let mut inner = self.lock();
        let o = &mut inner.outputs;
        match (self.sony, data) {
            (Sony::DualSense | Sony::DualSenseEdge, [DS_OUTPUT_REPORT, rest @ ..])
                if data.len() >= 48 =>
            {
                let (flag0, flag1, flag2) = (rest[0], rest[1], rest[38]);
                // Rumble: compatible vibration (flag 0 bit 0), or its v2 (flag 2 bit 2).
                if flag0 & 0x01 != 0 || flag2 & 0x04 != 0 {
                    o.rumble = Some([rest[3], rest[2]]);
                }
                if flag0 & 0x04 != 0 {
                    o.triggers[1] = rest[10..21].try_into().ok();
                }
                if flag0 & 0x08 != 0 {
                    o.triggers[0] = rest[21..32].try_into().ok();
                }
                // `dualsense_output_report_common`: the mic LED at 8, the player LEDs at 43,
                // the lightbar's red, green and blue at 44 to 46.
                if flag1 & 0x01 != 0 {
                    o.mic_led = Some(rest[8]);
                }
                if flag1 & 0x04 != 0 {
                    o.lightbar = Some([rest[44], rest[45], rest[46]]);
                }
                if flag1 & 0x10 != 0 {
                    // Bit 5 asks for no fade; the LEDs are the low five.
                    o.player_leds = Some(rest[43] & 0x1F);
                }
            }
            (Sony::DualShock4, [DS4_OUTPUT_REPORT, rest @ ..]) if data.len() >= 11 => {
                let flag0 = rest[0];
                if flag0 & 0x01 != 0 {
                    o.rumble = Some([rest[4], rest[3]]);
                }
                if flag0 & 0x02 != 0 {
                    o.lightbar = Some([rest[5], rest[6], rest[7]]);
                }
                if flag0 & 0x04 != 0 {
                    o.blink = Some([rest[8], rest[9]]);
                }
            }
            _ => {}
        }
    }
}

/// The three button bytes both pads share: the hat and the face buttons, the shoulders and
/// the middle buttons, then PS, the touchpad click, (DualSense) the mic button and (Edge) the
/// function buttons and paddles. L2 and R2
/// read as pressed while their triggers are.
fn buttons(held: &BTreeSet<GamepadButton>, l2: bool, r2: bool) -> [u8; 3] {
    let mut b = [
        crate::hid::hat(held),
        u8::from(l2) << 2 | u8::from(r2) << 3,
        0,
    ];
    for &button in held {
        let (byte, bit) = match button {
            GamepadButton::X => (0, 4),
            GamepadButton::A => (0, 5),
            GamepadButton::B => (0, 6),
            GamepadButton::Y => (0, 7),
            GamepadButton::LeftBumper => (1, 0),
            GamepadButton::RightBumper => (1, 1),
            GamepadButton::Back => (1, 4),
            GamepadButton::Start => (1, 5),
            GamepadButton::LeftStick => (1, 6),
            GamepadButton::RightStick => (1, 7),
            GamepadButton::Guide => (2, 0),
            GamepadButton::Touchpad => (2, 1),
            GamepadButton::MicMute => (2, 2),
            GamepadButton::Fn1 => (2, 4),
            GamepadButton::Fn2 => (2, 5),
            GamepadButton::Paddle3 => (2, 6),
            GamepadButton::Paddle1 => (2, 7),
            // On the hat, or not on these pads (core refuses them for a PlayStation model).
            GamepadButton::DpadUp
            | GamepadButton::DpadDown
            | GamepadButton::DpadLeft
            | GamepadButton::DpadRight => continue,
            GamepadButton::Share
            | GamepadButton::Paddle2
            | GamepadButton::Paddle4
            | GamepadButton::C
            | GamepadButton::QuickAccess
            | GamepadButton::LeftPad
            | GamepadButton::RightPad => continue,
        };
        b[byte] |= 1 << bit;
    }
    b
}

/// Gyroscope then accelerometer, x, y and z, signed 16-bit little-endian.
fn motion_fields(out: &mut [u8], gyro: [i16; 3], accel: [i16; 3]) {
    for (i, v) in gyro.iter().chain(accel.iter()).enumerate() {
        out[i * 2..i * 2 + 2].copy_from_slice(&v.to_le_bytes());
    }
}

/// The DualSense's status byte: the charge in tenths below, the charging state above (0
/// discharging, 1 charging, 2 full). The driver shows a tenth n as n × 10 + 5 percent, and 10
/// as 100. A pad on its cable and not charging is full only at 100; below that the DualSense
/// has no state for it, so it reads as discharging.
fn dualsense_status(b: &PeripheralBattery) -> u8 {
    let state = match (b.charging, b.plugged && b.level >= 100) {
        (true, _) => 1,
        (false, true) => 2,
        (false, false) => 0,
    };
    (b.level.min(100) / 10) | state << 4
}

/// The DualShock 4's first status byte: the charge in tenths, and bit 4 set on the cable.
/// On the cable 0 to 10 read as charging and 11 as full; off it, as discharging. So a pad on
/// its cable and not charging below 100 reads as charging, which the DualShock 4 cannot say
/// otherwise.
fn dualshock4_status(b: &PeripheralBattery) -> u8 {
    let tenths = b.level.min(100) / 10;
    match (b.plugged, b.charging) {
        (true, false) if b.level >= 100 => 0x10 | 11,
        (true, _) => 0x10 | tenths,
        (false, _) => tenths,
    }
}

fn report_descriptor(sony: Sony) -> Vec<u8> {
    let mut d = Items::default();
    d.usage_page(0x01).usage(0x05).collection(APPLICATION);
    d.report_id(INPUT_REPORT);
    // The sticks: X and Y, then Z and Rz for the right one, as the real descriptors name them.
    d.usage(0x30)
        .usage(0x31)
        .usage(0x32)
        .usage(0x35)
        .logical(0, 255)
        .fields(8, 4)
        .input(DATA_VAR);
    let vendor = |d: &mut Items, usage: u16, size: u8, count: u8| {
        d.usage_page(0xFF00)
            .usage(usage)
            .fields(size, count)
            .input(DATA_VAR);
        d.usage_page(0x01);
    };
    let triggers = |d: &mut Items| {
        d.usage(0x33)
            .usage(0x34)
            .logical(0, 255)
            .fields(8, 2)
            .input(DATA_VAR);
    };
    let hat_and_buttons = |d: &mut Items, buttons: u8| {
        // Hat: 0-7, 0-315 degrees, 8 for centered (HID 1.11 Appendix A, unit 0x14: degrees).
        d.usage(0x39)
            .logical(0, 7)
            .0
            .extend_from_slice(&[0x35, 0x00, 0x46, 0x3B, 0x01, 0x65, 0x14]);
        d.fields(4, 1).input(0x42);
        d.0.extend_from_slice(&[0x65, 0x00, 0x45, 0x00]);
        d.usage_page(0x09)
            .0
            .extend_from_slice(&[0x19, 0x01, 0x29, buttons]);
        d.logical(0, 1).fields(1, buttons).input(DATA_VAR);
        d.usage_page(0x01);
    };
    let (output, calibration, pairing, firmware) = match sony {
        Sony::DualSense | Sony::DualSenseEdge => {
            triggers(&mut d);
            vendor(&mut d, 0x20, 8, 1); // sequence number
            hat_and_buttons(&mut d, 15);
            d.fields(1, 13).input(CONST_VAR);
            vendor(&mut d, 0x21, 8, (INPUT_LEN - 12) as u8);
            (
                (DS_OUTPUT_REPORT, DS_OUTPUT_LEN),
                DS_CALIBRATION,
                DS_PAIRING,
                DS_FIRMWARE,
            )
        }
        Sony::DualShock4 => {
            hat_and_buttons(&mut d, 14);
            vendor(&mut d, 0x20, 6, 1); // report counter
            triggers(&mut d);
            vendor(&mut d, 0x21, 8, (INPUT_LEN - 10) as u8);
            (
                (DS4_OUTPUT_REPORT, DS4_OUTPUT_LEN),
                DS4_CALIBRATION,
                DS4_PAIRING,
                DS4_FIRMWARE,
            )
        }
    };
    d.usage_page(0xFF00);
    d.report_id(output.0)
        .usage(0x22)
        .fields(8, (output.1 - 1) as u8)
        .output(DATA_VAR);
    for (usage, (id, len)) in [(0x23, calibration), (0x24, pairing), (0x25, firmware)] {
        d.report_id(id)
            .usage(usage)
            .fields(8, (len - 1) as u8)
            .feature(DATA_VAR);
    }
    d.end();
    d.0
}

impl Controller for PlayStationPad {
    fn identity(&self) -> &Identity {
        self.shell.identity()
    }

    fn configured(&self) -> bool {
        self.shell.configured()
    }

    fn push(&self, state: &State) {
        let r = self.report(state);
        self.shell.push(r);
    }

    fn observed(&self) -> Value {
        let o = self.lock().outputs.clone();
        let hex = |rgb: [u8; 3]| format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2]);
        let mut v = json!({
            "configured": self.shell.configured(),
            "reports_delivered": self.shell.delivered(),
            // 0 to 1, the scale `trigger` takes.
            "rumble": o.rumble.map(|[left, right]| json!({ "left": f64::from(left) / 255.0, "right": f64::from(right) / 255.0 })),
            "lightbar": o.lightbar.map(hex),
        });
        match self.sony {
            Sony::DualSense | Sony::DualSenseEdge => {
                v["player_leds"] = json!(o
                    .player_leds
                    .map(|bits| (0..5).map(|i| bits & (1 << i) != 0).collect::<Vec<_>>()));
                v["mic_led"] = json!(o.mic_led.map(|m| match m {
                    0 => "off",
                    1 => "on",
                    _ => "pulse",
                }));
                let effect = |e: Option<[u8; 11]>| {
                    e.map(|e| json!({ "mode": trigger_mode(e[0]), "raw": e.iter().map(|b| format!("{b:02x}")).collect::<String>() }))
                };
                v["trigger_effects"] =
                    json!({ "left": effect(o.triggers[0]), "right": effect(o.triggers[1]) });
            }
            Sony::DualShock4 => {
                v["blink"] = json!(o.blink.map(|[on, off]| json!({ "on_ms": u32::from(on) * 10, "off_ms": u32::from(off) * 10 })));
            }
        }
        v
    }

    fn protocol(&self) -> &'static str {
        match self.sony {
            Sony::DualSense => "dualsense",
            Sony::DualSenseEdge => "dualsense-edge",
            Sony::DualShock4 => "dualshock4",
        }
    }

    fn function(self: Arc<Self>) -> Arc<dyn Function> {
        self
    }
}

/// An adaptive-trigger effect's mode byte, by the names the DualSense's community
/// documentation gives them (Sony publishes none); the raw bytes go beside it.
fn trigger_mode(mode: u8) -> &'static str {
    match mode {
        0x00 | 0x05 => "off",
        0x01 | 0x21 => "feedback",
        0x02 | 0x25 => "weapon",
        0x06 | 0x26 => "vibration",
        _ => "other",
    }
}

impl Function for PlayStationPad {
    fn control(&self, setup: Setup, data: &[u8]) -> ControlReply {
        self.shell.control(setup, data, |request| match request {
            ReportRequest::Get {
                kind: ReportKind::Feature,
                id,
            } => self
                .feature(id)
                .map_or(ControlReply::Stall, ControlReply::Data),
            // The pad's state as the last report said it.
            ReportRequest::Get {
                kind: ReportKind::Input,
                ..
            } => ControlReply::Stall,
            ReportRequest::Set {
                kind: ReportKind::Output,
                data,
                ..
            } => {
                self.output(data);
                ControlReply::Ack
            }
            ReportRequest::Get { .. } | ReportRequest::Set { .. } => ControlReply::Ack,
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

    fn bulk_out(&self, ep: u32, data: &[u8]) -> bool {
        if self.shell.has_out(ep) {
            self.output(data);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_hardware_core::{GamepadModel, InputEvent, Motion, MAX_TOUCHES};

    fn pad(sony: Sony) -> (Arc<PlayStationPad>, State) {
        let model = match sony {
            Sony::DualSense => GamepadModel::DualSense,
            Sony::DualSenseEdge => GamepadModel::DualSenseEdge,
            Sony::DualShock4 => GamepadModel::DualShock4,
        };
        let state = State::gamepad(model, false).unwrap();
        let identity = Identity {
            vendor_id: 0x054c,
            product_id: 0x0ce6,
            bcd_device: 0x0100,
            manufacturer: "agent-hardware".into(),
            product: "DualSense".into(),
            serial: "AH-ds".into(),
        };
        (PlayStationPad::new(sony, identity, &state), state)
    }

    fn get_feature(p: &PlayStationPad, id: u8, len: u16) -> Vec<u8> {
        let ControlReply::Data(d) = p.control(
            Setup {
                request_type: 0xA1,
                request: 0x01,
                value: 0x0300 | u16::from(id),
                index: 0,
                length: len,
            },
            &[],
        ) else {
            panic!("no feature {id:#x}")
        };
        d
    }

    #[test]
    fn features_have_the_sizes_the_driver_asks_for() {
        let (ds, _) = pad(Sony::DualSense);
        for (id, len) in [DS_PAIRING, DS_FIRMWARE, DS_CALIBRATION] {
            let r = get_feature(&ds, id, len as u16);
            assert_eq!((r.len(), r[0]), (len, id));
        }
        let fw = get_feature(&ds, DS_FIRMWARE.0, 64);
        assert!(u16::from_le_bytes([fw[44], fw[45]]) >= 0x0215, "rumble v2");
        let cal = get_feature(&ds, DS_CALIBRATION.0, 41);
        let word = |i: usize| i16::from_le_bytes([cal[i], cal[i + 1]]);
        assert_eq!(
            (word(7) - word(1)) as i32 + (word(1) - word(9)) as i32,
            17280,
            "a nonzero gyro span"
        );
        assert_eq!((word(23), word(25)), (8192, -8192));
        let (ds4, _) = pad(Sony::DualShock4);
        for (id, len) in [DS4_PAIRING, DS4_FIRMWARE, DS4_CALIBRATION] {
            assert_eq!(get_feature(&ds4, id, len as u16).len(), len);
        }
    }

    #[test]
    fn a_dualsense_report_carries_the_whole_pad() {
        let (p, mut s) = pad(Sony::DualSense);
        let rest = p.shell.poll_in(1, 64).unwrap();
        assert_eq!(
            (rest.len(), rest[1], rest[8] & 0x0F),
            (64, 128, 8),
            "centered, hat released"
        );
        assert_eq!(rest[53], 10, "full and discharging");
        assert_eq!(
            i16::from_le_bytes([rest[24], rest[25]]),
            8192,
            "face up: +1 g on y"
        );
        s.apply(&InputEvent::PadButton {
            button: GamepadButton::A,
            down: true,
        })
        .unwrap();
        s.apply(&InputEvent::PadButton {
            button: GamepadButton::MicMute,
            down: true,
        })
        .unwrap();
        s.apply(&InputEvent::Trigger {
            trigger: agent_hardware_core::Trigger::Left,
            value: 1.0,
        })
        .unwrap();
        s.apply(&InputEvent::Motion(Motion {
            accel: [0.0, 0.0, -agent_hardware_core::G],
            gyro: [100.0, 0.0, 0.0],
        }))
        .unwrap();
        let mut points = [None; MAX_TOUCHES];
        points[0] = Some([0.5, 0.5]);
        s.apply(&InputEvent::Touch { points }).unwrap();
        s.set_battery(PeripheralBattery {
            level: 42,
            plugged: true,
            charging: true,
        })
        .unwrap();
        p.push(&s);
        let r = p.shell.poll_in(1, 64).unwrap();
        assert_eq!(
            (r[5], r[8], r[9], r[10]),
            (255, 0x28, 0x04, 0x04),
            "L2 full, cross and the hat, L2 pressed, mic"
        );
        assert_eq!(i16::from_le_bytes([r[16], r[17]]), 1600, "100 °/s on x");
        assert_eq!(r[33], 0, "first touch, finger down");
        let x = u16::from(r[34]) | u16::from(r[35] & 0x0F) << 8;
        let y = u16::from(r[35] >> 4) | u16::from(r[36]) << 4;
        assert_eq!((x, y), (960, 540));
        assert_eq!(r[37] & 0x80, 0x80, "second finger up");
        assert_eq!(r[53], 0x14, "4 tenths, charging");
    }

    #[test]
    fn an_edge_adds_its_function_buttons_and_paddles() {
        let (p, mut s) = pad(Sony::DualSenseEdge);
        p.shell.poll_in(1, 64).unwrap();
        for (button, bit) in [
            (GamepadButton::Fn1, 4),
            (GamepadButton::Fn2, 5),
            (GamepadButton::Paddle3, 6),
            (GamepadButton::Paddle1, 7),
        ] {
            s.apply(&InputEvent::PadButton { button, down: true })
                .unwrap();
            p.push(&s);
            assert_eq!(p.shell.poll_in(1, 64).unwrap()[10], 1 << bit, "{button:?}");
            s.apply(&InputEvent::PadButton {
                button,
                down: false,
            })
            .unwrap();
        }
    }

    #[test]
    fn a_dualshock4_reports_its_cable_and_touches() {
        let (p, mut s) = pad(Sony::DualShock4);
        p.shell.poll_in(1, 64).unwrap();
        s.set_battery(PeripheralBattery {
            level: 100,
            plugged: true,
            charging: false,
        })
        .unwrap();
        s.apply(&InputEvent::PadButton {
            button: GamepadButton::Touchpad,
            down: true,
        })
        .unwrap();
        p.push(&s);
        let r = p.shell.poll_in(1, 64).unwrap();
        assert_eq!(
            (r[7] & 0x03, r[30], r[33]),
            (0x02, 0x1B, 1),
            "touchpad click, full on the cable, one touch report"
        );
    }

    #[test]
    fn output_reports_set_rumble_lights_and_trigger_effects() {
        let (p, _) = pad(Sony::DualSense);
        let mut o = vec![0u8; DS_OUTPUT_LEN];
        o[0] = DS_OUTPUT_REPORT;
        o[1] = 0x02 | 0x04; // haptics select, right trigger effect
        o[2] = 0x04 | 0x10 | 0x01; // lightbar, player LEDs, mic LED
        o[3] = 40; // right motor
        o[4] = 200; // left motor
        o[9] = 1; // mic LED on
        o[11] = 0x21;
        o[39] = 0x04; // rumble v2
        o[44] = 0x24; // the middle player LED, and bit 5: no fade
        o[45..48].copy_from_slice(&[0, 0, 255]);
        assert!(p.bulk_out(2, &o));
        let v = p.observed();
        assert_eq!(v["rumble"]["left"], json!(200.0 / 255.0));
        assert_eq!(
            (v["lightbar"].as_str(), v["mic_led"].as_str()),
            (Some("#0000ff"), Some("on"))
        );
        assert_eq!(v["player_leds"], json!([false, false, true, false, false]));
        assert_eq!(v["trigger_effects"]["right"]["mode"], "feedback");
        assert!(v["trigger_effects"]["left"].is_null());
    }

    #[test]
    fn the_descriptor_declares_every_report_at_its_size() {
        for sony in [Sony::DualSense, Sony::DualSenseEdge, Sony::DualShock4] {
            let d = report_descriptor(sony);
            let bits = crate::hid::tests::report_bits(&d);
            assert_eq!(
                bits[&(0x80, INPUT_REPORT)],
                (INPUT_LEN as u32 - 1) * 8,
                "{sony:?} input"
            );
            let (out, features) = match sony {
                Sony::DualSense | Sony::DualSenseEdge => (
                    (DS_OUTPUT_REPORT, DS_OUTPUT_LEN),
                    [DS_CALIBRATION, DS_PAIRING, DS_FIRMWARE],
                ),
                Sony::DualShock4 => (
                    (DS4_OUTPUT_REPORT, DS4_OUTPUT_LEN),
                    [DS4_CALIBRATION, DS4_PAIRING, DS4_FIRMWARE],
                ),
            };
            assert_eq!(bits[&(0x90, out.0)], (out.1 as u32 - 1) * 8);
            for (id, len) in features {
                assert_eq!(bits[&(0xB0, id)], (len as u32 - 1) * 8);
            }
        }
    }
}
