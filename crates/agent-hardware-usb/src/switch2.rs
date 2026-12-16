//! A Nintendo Switch 2 Pro Controller on USB: the protocol that SDL's driver
//! (`SDL_hidapi_switch2.c`) and Linux's hid-nintendo (with `hid-nintendo-switch2-usb`) speak.
//! The layouts are from those two and from ndeadly's switch2_controller_research.
//!
//! It is not the first Switch's protocol. The controller has two interfaces: a HID one for
//! input reports and rumble, and a vendor one whose two bulk endpoints carry commands. A
//! driver reads the flash memory (serial number and calibration) with commands, chooses the
//! features and the input report, and has the reports start. Until then the controller sends
//! none, so an app without such a driver sees a gamepad that never moves.
//!
//! Report 0x09, which both drivers choose, packs the motion sensors: the acceleration, and
//! how the controller is turned as a quaternion, from which the driver derives the rotation
//! speed. Report 0x05, which every Switch 2 controller has, gives the speed itself.
//!
//! The real controller has three audio interfaces too, for its headphone jack. They are left
//! out: no driver of the gamepad needs them.

use crate::descriptors::{self, Identity};
use crate::hid_reports::{
    HidShell, Items, ReportKind, ReportRequest, APPLICATION, CONST_VAR, DATA_VAR, PHYSICAL,
};
use crate::ms_os::MsOs;
use crate::pad::{pack_12_bits, saturate, sensor_frame, Changes, Controller};
use crate::server::{ControlReply, Function, Setup};
use agent_hardware_core::{GamepadButton, PeripheralBattery, State};
use serde_json::{json, Value};
use std::collections::{BTreeSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::Notify;
use web_time::Instant;

/// The HID interface's interrupt endpoints and the vendor interface's bulk ones, as the
/// controller numbers them.
const HID_ENDPOINT: u8 = 1;
const COMMAND_ENDPOINT: u8 = 2;
/// The vendor interface. Drivers look for the number.
const COMMAND_INTERFACE: u8 = 1;
const REPORT_LEN: usize = 64;

/// Windows binds nothing to the vendor interface by itself. SDL opens it with libusb, which
/// needs WinUSB there. The GUID is agent-hardware's own.
const MS_OS: MsOs = MsOs {
    interface: COMMAND_INTERFACE,
    compatible_id: b"WINUSB\0\0",
    interface_guid: Some("{6F0A1C52-7D0E-4F0B-9D55-2F1F3C9A7E21}"),
};

const INPUT_COMMON: u8 = 0x05;
const INPUT_PRO: u8 = 0x09;
const OUTPUT_RUMBLE: u8 = 0x02;

// Commands, and the subcommands whose replies carry data or that change something.
const CMD_FLASH: u8 = 0x02;
const FLASH_READ_BLOCK: u8 = 0x01;
const FLASH_READ: u8 = 0x04;
const CMD_INIT: u8 = 0x03;
const INIT_SELECT_REPORT: u8 = 0x0A;
const INIT_USB: u8 = 0x0D;
const CMD_LED: u8 = 0x09;
const LED_PATTERN: u8 = 0x07;
const CMD_BATTERY: u8 = 0x0B;
const BATTERY_VOLTAGE: u8 = 0x03;
const CMD_FEATURES: u8 = 0x0C;
const FEATURES_SET_MASK: u8 = 0x02;
const FEATURES_CLEAR_MASK: u8 = 0x03;
const FEATURES_ENABLE: u8 = 0x04;
const FEATURES_DISABLE: u8 = 0x05;
const CMD_FIRMWARE: u8 = 0x10;

const FEATURE_MOTION: u8 = 0x04;
const FEATURE_RUMBLE: u8 = 0x20;

/// How often a report goes out. The real controller's is 4 ms. The motion fields count time in
/// ticks of 1.25 ms, and SDL divides 800 by the ticks since the last report as whole numbers,
/// which comes out even at 5 ms.
const STREAM_INTERVAL: Duration = Duration::from_millis(5);
const MOTION_TICK_US: u64 = 1250;
/// The most ticks one report's rotation covers. After a pause (the host stopped polling) the
/// report says how the controller turns now, not how far it would have turned meanwhile.
const MAX_MOTION_TICKS: u64 = 8;

/// The stick calibration in the flash: the centre, and the counts from it to either end.
const STICK_CENTER: u16 = 2048;
const STICK_RANGE: u16 = 1500;

/// Sensor scales, as SDL reads them: both reports' accelerometer spans 8 g, and report 5's
/// gyroscope 34.8 radians a second.
const ACCEL_RANGE_G: f32 = 8.0;
const GYRO_RANGE_DPS: f32 = 34.8 * 180.0 / std::f32::consts::PI;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Outputs {
    /// The four player LEDs, bit 0 the first.
    player_leds: Option<u8>,
    /// The low and the high band's amplitude of the left side and the right, out of 1023.
    rumble: Option<[[u16; 2]; 2]>,
}

struct Inner {
    outputs: Outputs,
    states: Changes<State>,
    /// Replies to commands, each a message the host reads in packets of up to 64 bytes.
    replies: VecDeque<Vec<u8>>,
    /// The features a driver may enable, and those it has.
    feature_mask: u8,
    features: u8,
    report: u8,
    streaming: bool,
    counter: u32,
    /// The motion clock at the last report, and how the controller is turned: w, x, y, z.
    ticks: u64,
    orientation: [f64; 4],
}

pub struct Switch2Pro {
    shell: HidShell,
    inner: Mutex<Inner>,
    started: Instant,
}

impl Switch2Pro {
    pub fn new(mut identity: Identity, rest: &State) -> Arc<Self> {
        identity.bcd_device = 0x0200;
        let report = report_descriptor();
        let device = descriptors::device(&identity, 64, 0xEF, 0x02, 0x01);
        let configuration = configuration(report.len() as u16);
        Arc::new(Switch2Pro {
            shell: HidShell::composite(identity, report, HID_ENDPOINT, device, configuration),
            inner: Mutex::new(Inner {
                outputs: Outputs::default(),
                states: Changes::new(rest.clone()),
                replies: VecDeque::new(),
                feature_mask: 0,
                features: 0,
                report: INPUT_PRO,
                streaming: false,
                counter: 0,
                ticks: 0,
                orientation: [1.0, 0.0, 0.0, 0.0],
            }),
            started: Instant::now(),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// What the flash holds at `addr`: the serial number and the factory calibration where
    /// drivers look, erased (0xFF) elsewhere, which also says no user calibration was saved.
    fn flash(&self, addr: u32, len: usize) -> Vec<u8> {
        let mut serial = [0u8; 16];
        for (to, from) in serial.iter_mut().zip(self.shell.identity().serial.bytes()) {
            *to = from;
        }
        // The centre, then the counts above it and below it, x and y each.
        let stick: Vec<u8> = [
            pack_12_bits(STICK_CENTER, STICK_CENTER),
            pack_12_bits(STICK_RANGE, STICK_RANGE),
            pack_12_bits(STICK_RANGE, STICK_RANGE),
        ]
        .concat();
        // The gyroscope's and the accelerometer's bias, three floats each: none.
        let no_bias = [0u8; 12];
        let factory: [(u32, &[u8]); 5] = [
            (0x13002, &serial),
            (0x13044, &no_bias),
            (0x130A8, &stick),
            (0x130E8, &stick),
            (0x1310C, &no_bias),
        ];
        let mut out = vec![0xFF; len];
        for (start, data) in factory {
            for (i, b) in data.iter().enumerate() {
                let at = (start + i as u32).wrapping_sub(addr) as usize;
                if let Some(slot) = out.get_mut(at) {
                    *slot = *b;
                }
            }
        }
        out
    }

    /// Take a command: an 8-byte header (the command, 0x91 for a request, the transport, the
    /// subcommand, 0, the length of what follows, two zeros), then its data. Every one is
    /// answered, as a driver sends the next only after the reply.
    fn command(&self, data: &[u8]) {
        let [cmd, 0x91, transport, sub, _, _, _, _, args @ ..] = data else {
            return;
        };
        let arg = |i: usize| args.get(i).copied().unwrap_or(0);
        let address = u32::from_le_bytes([arg(4), arg(5), arg(6), arg(7)]);
        let mut inner = self.lock();
        let reply = match (*cmd, *sub) {
            (CMD_FLASH, FLASH_READ_BLOCK | FLASH_READ) => {
                let len = if *sub == FLASH_READ {
                    arg(0).min(0x50)
                } else {
                    0x40
                };
                let mut r = vec![len, 0, 0, 0];
                r.extend_from_slice(&address.to_le_bytes());
                r.extend(self.flash(address, usize::from(len)));
                r
            }
            (CMD_INIT, INIT_SELECT_REPORT) => {
                // An ID it does not have is ignored.
                if matches!(arg(0), INPUT_COMMON | INPUT_PRO) {
                    inner.report = arg(0);
                }
                Vec::new()
            }
            (CMD_INIT, INIT_USB) => {
                inner.streaming = true;
                vec![0; 4]
            }
            (CMD_LED, LED_PATTERN) => {
                inner.outputs.player_leds = Some(arg(0) & 0x0F);
                Vec::new()
            }
            (CMD_BATTERY, BATTERY_VOLTAGE) => {
                let mut r = millivolts(&battery_of(inner.states.now()))
                    .to_le_bytes()
                    .to_vec();
                r.extend_from_slice(&[0, 0]);
                r
            }
            (CMD_FEATURES, FEATURES_SET_MASK) => {
                inner.feature_mask = arg(0);
                vec![0; 4]
            }
            (CMD_FEATURES, FEATURES_CLEAR_MASK) => {
                (inner.feature_mask, inner.features) = (0, 0);
                vec![0; 4]
            }
            (CMD_FEATURES, FEATURES_ENABLE) => {
                inner.features |= arg(0) & inner.feature_mask;
                vec![0; 4]
            }
            (CMD_FEATURES, FEATURES_DISABLE) => {
                inner.features &= !arg(0);
                vec![0; 4]
            }
            // Firmware 1.0.14 of a Pro Controller (type 2), its Bluetooth part's 12.0.0, and no
            // version for its sound processor.
            (CMD_FIRMWARE, 0x01) => vec![
                0x01, 0x00, 0x0E, 0x02, 0x0C, 0x00, 0x00, 0x00, 0xFF, 0xFF, 0xFF, 0xFF,
            ],
            (0x11, 0x01) => vec![0x01, 0x00, 0x00, 0x00],
            (0x07, 0x01) => vec![0x00],
            // Anything else is acknowledged without data.
            _ => Vec::new(),
        };
        let mut message = vec![*cmd, 0x01, *transport, *sub, 0x00, 0xF8, 0x00, 0x00];
        message.extend(reply);
        inner.replies.push_back(message);
        drop(inner);
        self.shell.ready().notify_one();
    }

    /// Take output report 2: for each side, a byte that counts and five of rumble, in 16 bytes.
    fn output(&self, data: &[u8]) {
        if let [OUTPUT_RUMBLE, sides @ ..] = data {
            if let (Some(left), Some(right)) = (sides.get(1..6), sides.get(17..22)) {
                self.lock().outputs.rumble = Some([amplitudes(left), amplitudes(right)]);
            }
        }
    }

    /// One report of the stream, `elapsed` into the controller's time: the oldest change still
    /// waiting, or the pad as it is. Nothing while the host has yet to take the last one.
    fn stream(&self, elapsed: Duration) {
        let mut inner = self.lock();
        if !inner.streaming || self.shell.pending() {
            return;
        }
        let state = inner.states.take();
        inner.counter = inner.counter.wrapping_add(1);
        let report = match inner.report {
            INPUT_COMMON => common_report(&state, inner.counter, inner.features, elapsed),
            _ => pro_report(&state, &mut inner, elapsed),
        };
        drop(inner);
        self.shell.push(report);
    }
}

/// One side's amplitudes, low band then high: four 10-bit numbers in five bytes, the high
/// band's frequency and amplitude, then the low band's.
fn amplitudes(b: &[u8]) -> [u16; 2] {
    let high = u16::from(b[1] >> 2) | u16::from(b[2] & 0x0F) << 6;
    let low = u16::from(b[3] >> 6) | u16::from(b[4]) << 2;
    [low, high]
}

fn battery_of(state: &State) -> PeripheralBattery {
    state.battery().unwrap_or_default()
}

/// A lithium cell's voltage at the pad's charge, 3.3 V empty to 4.2 V full.
fn millivolts(b: &PeripheralBattery) -> u16 {
    3300 + u16::from(b.level.min(100)) * 9
}

/// The buttons' bits in report 9, from the first of its three bytes, positional: Nintendo's B
/// is the bottom button (A).
fn pro_bit(b: GamepadButton) -> Option<u32> {
    Some(match b {
        GamepadButton::A => 0,
        GamepadButton::B => 1,
        GamepadButton::X => 2,
        GamepadButton::Y => 3,
        GamepadButton::RightBumper => 4,
        GamepadButton::Start => 6,
        GamepadButton::RightStick => 7,
        GamepadButton::DpadDown => 8,
        GamepadButton::DpadRight => 9,
        GamepadButton::DpadLeft => 10,
        GamepadButton::DpadUp => 11,
        GamepadButton::LeftBumper => 12,
        GamepadButton::Back => 14,
        GamepadButton::LeftStick => 15,
        GamepadButton::Guide => 16,
        GamepadButton::Share => 17,
        GamepadButton::Paddle1 => 18,
        GamepadButton::Paddle3 => 19,
        GamepadButton::C => 20,
        // Not on this controller: core refuses them for this model.
        GamepadButton::MicMute
        | GamepadButton::Touchpad
        | GamepadButton::Paddle2
        | GamepadButton::Paddle4
        | GamepadButton::Fn1
        | GamepadButton::Fn2 => return None,
        GamepadButton::QuickAccess | GamepadButton::LeftPad | GamepadButton::RightPad => {
            return None
        }
    })
}
const PRO_ZR: u32 = 5;
const PRO_ZL: u32 = 13;

/// The same in report 5's four bytes.
fn common_bit(b: GamepadButton) -> Option<u32> {
    Some(match b {
        GamepadButton::X => 0,
        GamepadButton::Y => 1,
        GamepadButton::A => 2,
        GamepadButton::B => 3,
        GamepadButton::RightBumper => 6,
        GamepadButton::Back => 8,
        GamepadButton::Start => 9,
        GamepadButton::RightStick => 10,
        GamepadButton::LeftStick => 11,
        GamepadButton::Guide => 12,
        GamepadButton::Share => 13,
        GamepadButton::C => 14,
        GamepadButton::DpadDown => 16,
        GamepadButton::DpadUp => 17,
        GamepadButton::DpadRight => 18,
        GamepadButton::DpadLeft => 19,
        GamepadButton::LeftBumper => 22,
        GamepadButton::Paddle1 => 24,
        GamepadButton::Paddle3 => 25,
        GamepadButton::MicMute
        | GamepadButton::Touchpad
        | GamepadButton::Paddle2
        | GamepadButton::Paddle4
        | GamepadButton::Fn1
        | GamepadButton::Fn2 => return None,
        GamepadButton::QuickAccess | GamepadButton::LeftPad | GamepadButton::RightPad => {
            return None
        }
    })
}
const COMMON_ZR: u32 = 7;
const COMMON_ZL: u32 = 23;

/// The bits of the held buttons, and of ZL and ZR, which are buttons: pressed while their
/// trigger is past half.
fn button_bits(
    held: &BTreeSet<GamepadButton>,
    bit: fn(GamepadButton) -> Option<u32>,
    zl: Option<u32>,
    zr: Option<u32>,
) -> u32 {
    held.iter()
        .filter_map(|b| bit(*b))
        .chain(zl)
        .chain(zr)
        .fold(0, |bits, b| bits | 1 << b)
}

/// A stick's three bytes: x and y, 12 bits each, up a larger y.
fn stick_bytes(stick: &[f32; 2]) -> [u8; 3] {
    let raw = |v: f32| {
        (f32::from(STICK_CENTER) + v.clamp(-1.0, 1.0) * f32::from(STICK_RANGE)).round() as u16
    };
    pack_12_bits(raw(stick[0]), raw(stick[1]))
}

/// Report 9: the Pro Controller's own.
fn pro_report(state: &State, inner: &mut Inner, elapsed: Duration) -> Vec<u8> {
    let mut r = vec![0u8; REPORT_LEN];
    r[0] = INPUT_PRO;
    r[1] = inner.counter as u8;
    let State::Gamepad {
        held,
        left_stick,
        right_stick,
        left_trigger,
        right_trigger,
        motion,
        ..
    } = state
    else {
        return r;
    };
    // On external power, charging, then the charge in ninths.
    let battery = battery_of(state);
    let level = (u16::from(battery.level.min(100)) * 9 + 50) / 100;
    r[2] = u8::from(battery.plugged) | u8::from(battery.charging) << 1 | (level as u8) << 2;
    let bits = button_bits(
        held,
        pro_bit,
        (*left_trigger >= 0.5).then_some(PRO_ZL),
        (*right_trigger >= 0.5).then_some(PRO_ZR),
    );
    r[3..6].copy_from_slice(&bits.to_le_bytes()[..3]);
    r[6..9].copy_from_slice(&stick_bytes(left_stick));
    r[9..12].copy_from_slice(&stick_bytes(right_stick));
    r[12] = if inner.features & FEATURE_RUMBLE != 0 {
        0x38
    } else {
        0x30
    };

    let now = elapsed.as_micros() as u64 / MOTION_TICK_US;
    let ticks = now.saturating_sub(inner.ticks).clamp(1, MAX_MOTION_TICKS);
    inner.ticks = now;
    if inner.features & FEATURE_MOTION == 0 {
        return r;
    }
    let (accel, gyro) = sensor_frame(&motion.unwrap_or_default());
    inner.orientation = turned(
        inner.orientation,
        gyro,
        ticks as f64 * MOTION_TICK_US as f64 / 1e6,
    );
    r[15] = 30;
    let m = &mut r[16..46];
    // The motion clock and the ticks since the last report, 12 bits each.
    m[..3].copy_from_slice(&pack_12_bits(now as u16 & 0xFFF, ticks as u16));
    pack_orientation(&mut m[4..16], inner.orientation);
    for (i, v) in accel.iter().enumerate() {
        let raw = (f64::from(*v / ACCEL_RANGE_G) * f64::from(i32::MAX)) as i32;
        m[16 + i * 4..20 + i * 4].copy_from_slice(&raw.to_le_bytes());
    }
    r
}

/// `q` after `seconds` of turning at `gyro` (degrees a second about the controller's x, y and
/// z). The quaternion's own x, y and z are the controller's -z, -y and x, which is how SDL
/// takes the difference between two reports apart.
fn turned(q: [f64; 4], gyro: [f32; 3], seconds: f64) -> [f64; 4] {
    let [gx, gy, gz] = gyro.map(|v| f64::from(v).to_radians());
    let speed = (gx * gx + gy * gy + gz * gz).sqrt();
    if speed == 0.0 {
        return q;
    }
    let (sin, cos) = (speed * seconds / 2.0).sin_cos();
    let [dx, dy, dz] = [-gz, -gy, gx].map(|v| v / speed * sin);
    let [w, x, y, z] = q;
    let next = [
        cos * w - dx * x - dy * y - dz * z,
        cos * x + dx * w + dy * z - dz * y,
        cos * y - dx * z + dy * w + dz * x,
        cos * z + dx * y - dy * x + dz * w,
    ];
    let norm = next.iter().map(|v| v * v).sum::<f64>().sqrt();
    next.map(|v| v / norm)
}

/// A quaternion in 12 bytes: which component is the largest, then the other three in turn as
/// 25-bit fractions of it, -1 to 1.
fn pack_orientation(out: &mut [u8], q: [f64; 4]) {
    // The largest component by its index in the report, and the order of the others after it.
    const ORDER: [[usize; 4]; 4] = [[1, 2, 3, 0], [2, 3, 0, 1], [3, 0, 1, 2], [0, 1, 2, 3]];
    let index = (1..4).fold(0, |best, i| {
        if q[ORDER[i][0]].abs() > q[ORDER[best][0]].abs() {
            i
        } else {
            best
        }
    });
    let [largest, a, b, c] = ORDER[index].map(|i| q[i]);
    let [a, b, c] =
        [a, b, c].map(|v| ((v / largest + 1.0) / 2.0 * f64::from(0x1FF_FFFF)).round() as u128);
    // Bits from the first byte: the index at 0, the fractions at 9, 40 and 71.
    let bits = index as u128 | a << 9 | b << 40 | c << 71;
    out.copy_from_slice(&bits.to_le_bytes()[..12]);
}

/// Report 5: the one every Switch 2 controller has.
fn common_report(state: &State, counter: u32, features: u8, elapsed: Duration) -> Vec<u8> {
    let mut r = vec![0u8; REPORT_LEN];
    r[0] = INPUT_COMMON;
    r[1..5].copy_from_slice(&counter.to_le_bytes());
    let State::Gamepad {
        held,
        left_stick,
        right_stick,
        left_trigger,
        right_trigger,
        motion,
        ..
    } = state
    else {
        return r;
    };
    let bits = button_bits(
        held,
        common_bit,
        (*left_trigger >= 0.5).then_some(COMMON_ZL),
        (*right_trigger >= 0.5).then_some(COMMON_ZR),
    );
    r[5..9].copy_from_slice(&bits.to_le_bytes());
    r[11..14].copy_from_slice(&stick_bytes(left_stick));
    r[14..17].copy_from_slice(&stick_bytes(right_stick));
    r[32..34].copy_from_slice(&millivolts(&battery_of(state)).to_le_bytes());
    if features & FEATURE_MOTION == 0 {
        return r;
    }
    r[43..47].copy_from_slice(&(elapsed.as_micros() as u32).to_le_bytes());
    let (accel, gyro) = sensor_frame(&motion.unwrap_or_default());
    let values = accel
        .map(|v| v / ACCEL_RANGE_G)
        .into_iter()
        .chain(gyro.map(|v| v / GYRO_RANGE_DPS));
    for (i, v) in values.enumerate() {
        r[49 + i * 2..51 + i * 2].copy_from_slice(&saturate(v * f32::from(i16::MAX)).to_le_bytes());
    }
    r
}

/// The fields of the controller's report descriptor: a gamepad whose report 5 is vendor data,
/// and whose report 9 has 21 buttons and four 12-bit axes between vendor data.
fn report_descriptor() -> Vec<u8> {
    let mut d = Items::default();
    d.usage_page(0x01).usage(0x05).collection(APPLICATION);
    d.report_id(INPUT_COMMON)
        .usage_page(0xFF)
        .usage(0x01)
        .logical(0, 255)
        .fields(8, 63)
        .input(DATA_VAR);
    d.report_id(INPUT_PRO)
        .usage(0x01)
        .fields(8, 2)
        .input(DATA_VAR);
    d.usage_page(0x09).0.extend_from_slice(&[0x19, 1, 0x29, 21]);
    d.logical(0, 1)
        .fields(1, 21)
        .input(DATA_VAR)
        .fields(3, 1)
        .input(CONST_VAR);
    d.usage_page(0x01).usage(0x01).collection(PHYSICAL);
    d.usage(0x30)
        .usage(0x31)
        .usage(0x33)
        .usage(0x35)
        .logical(0, 4095)
        .fields(12, 4)
        .input(DATA_VAR)
        .end();
    d.usage_page(0xFF)
        .usage(0x02)
        .logical(0, 255)
        .fields(8, 52)
        .input(DATA_VAR);
    d.report_id(OUTPUT_RUMBLE)
        .usage(0x01)
        .fields(8, 63)
        .output(DATA_VAR);
    d.end();
    d.0
}

/// Configuration 1: the HID interface and the vendor one, each with its association, powered
/// by itself and up to 500 mA, as the controller's first two.
fn configuration(report_descriptor_len: u16) -> Vec<u8> {
    const DT_INTERFACE_ASSOCIATION: u8 = 0x0B;
    const INTERRUPT: u8 = 0x03;
    const BULK: u8 = 0x02;
    let mut body = Vec::new();
    let mut interface = |number: u8,
                         class: u8,
                         class_descriptor: &[u8],
                         endpoint: u8,
                         kind: u8,
                         interval: u8| {
        body.extend_from_slice(&[8, DT_INTERFACE_ASSOCIATION, number, 1, class, 0, 0, 0]);
        body.extend_from_slice(&[9, descriptors::DT_INTERFACE, number, 0, 2, class, 0, 0, 0]);
        body.extend_from_slice(class_descriptor);
        for address in [0x80 | endpoint, endpoint] {
            body.extend_from_slice(&[7, descriptors::DT_ENDPOINT, address, kind, 64, 0, interval]);
        }
    };
    interface(
        0,
        0x03,
        &descriptors::hid_descriptor(report_descriptor_len),
        HID_ENDPOINT,
        INTERRUPT,
        4,
    );
    interface(COMMAND_INTERFACE, 0xFF, &[], COMMAND_ENDPOINT, BULK, 0);
    let mut d = vec![9, descriptors::DT_CONFIGURATION];
    d.extend_from_slice(&((9 + body.len()) as u16).to_le_bytes());
    d.extend_from_slice(&[2, 1, 0, 0xC0, 250]);
    d.extend_from_slice(&body);
    d
}

impl Controller for Switch2Pro {
    fn identity(&self) -> &Identity {
        self.shell.identity()
    }

    fn configured(&self) -> bool {
        self.shell.configured()
    }

    fn push(&self, state: &State) {
        let mut inner = self.lock();
        let streaming = inner.streaming;
        inner.states.push(state.clone(), streaming);
    }

    fn observed(&self) -> Value {
        let inner = self.lock();
        let o = inner.outputs;
        // 0 to 1, the scale `trigger` takes.
        let share = |v: u16| f64::from(v) / 1023.0;
        json!({
            "configured": self.shell.configured(),
            "reports_delivered": self.shell.delivered(),
            // Whether a driver has set the controller up, so that its reports run.
            "streaming": inner.streaming,
            "motion_enabled": inner.features & FEATURE_MOTION != 0,
            "rumble": o.rumble.map(|[l, r]| json!({
                "left": share(l[0].max(l[1])),
                "right": share(r[0].max(r[1])),
                "low": share(l[0].max(r[0])),
                "high": share(l[1].max(r[1])),
            })),
            "player_leds": o.player_leds.map(|v| (0..4).map(|i| v & 1 << i != 0).collect::<Vec<_>>()),
        })
    }

    fn protocol(&self) -> &'static str {
        "switch2-pro"
    }

    fn function(self: Arc<Self>) -> Arc<dyn Function> {
        self
    }
}

impl Function for Switch2Pro {
    fn control(&self, setup: Setup, data: &[u8]) -> ControlReply {
        if let Some(reply) = MS_OS.control(setup) {
            return reply;
        }
        self.shell.control(setup, data, |request| match request {
            ReportRequest::Set {
                kind: ReportKind::Output,
                data,
                ..
            } => {
                self.output(data);
                ControlReply::Ack
            }
            ReportRequest::Get { .. } => ControlReply::Stall,
            ReportRequest::Set { .. } => ControlReply::Ack,
        })
    }

    fn poll_in(&self, ep: u32, max_len: usize) -> Option<Vec<u8>> {
        if ep != u32::from(COMMAND_ENDPOINT) {
            return self.shell.poll_in(ep, max_len);
        }
        let mut inner = self.lock();
        let mut message = inner.replies.pop_front()?;
        if message.len() > max_len {
            let rest = message.split_off(max_len);
            inner.replies.push_front(rest);
        }
        Some(message)
    }

    fn unpoll_in(&self, ep: u32, data: Vec<u8>) {
        if ep != u32::from(COMMAND_ENDPOINT) {
            return self.shell.unpoll_in(ep, data);
        }
        self.lock().replies.push_front(data);
    }

    fn has_in(&self, ep: u32) -> bool {
        ep == u32::from(COMMAND_ENDPOINT) || self.shell.has_in(ep)
    }

    fn ready(&self) -> &Notify {
        self.shell.ready()
    }

    fn has_out(&self, ep: u32) -> bool {
        ep == u32::from(COMMAND_ENDPOINT) || self.shell.has_out(ep)
    }

    fn bulk_out(&self, ep: u32, data: &[u8]) -> bool {
        if ep == u32::from(COMMAND_ENDPOINT) {
            self.command(data);
        } else {
            self.output(data);
        }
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
    use agent_hardware_core::{GamepadModel, InputEvent, Motion, Stick, Trigger, G};

    fn pad() -> (Arc<Switch2Pro>, State) {
        let state = State::gamepad(GamepadModel::Switch2Pro, false).unwrap();
        let identity = Identity {
            vendor_id: 0x057e,
            product_id: 0x2069,
            bcd_device: 0x0100,
            manufacturer: "agent-hardware".into(),
            product: "Switch 2 Pro Controller".into(),
            serial: "AH-s2".into(),
        };
        (Switch2Pro::new(identity, &state), state)
    }

    /// Send a command and read its reply in the packets a host reads it in.
    fn command(p: &Switch2Pro, cmd: u8, sub: u8, args: &[u8]) -> Vec<u8> {
        let mut message = vec![cmd, 0x91, 0, sub, 0, args.len() as u8, 0, 0];
        message.extend_from_slice(args);
        assert!(p.bulk_out(2, &message));
        let mut reply = Vec::new();
        while let Some(packet) = p.poll_in(2, 64) {
            reply.extend(packet);
        }
        assert_eq!(&reply[..4], &[cmd, 0x01, 0, sub]);
        reply.split_off(8)
    }

    fn start(p: &Switch2Pro, report: u8) {
        command(p, CMD_FEATURES, FEATURES_SET_MASK, &[0x27, 0, 0, 0]);
        command(p, CMD_FEATURES, FEATURES_ENABLE, &[0x27, 0, 0, 0]);
        command(p, CMD_INIT, INIT_SELECT_REPORT, &[report, 0, 0, 0]);
        command(
            p,
            CMD_INIT,
            INIT_USB,
            &[1, 0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF],
        );
    }

    fn report_at(p: &Switch2Pro, ms: u64) -> Vec<u8> {
        p.stream(Duration::from_millis(ms));
        let r = p.poll_in(1, 64).expect("a report");
        assert_eq!(r.len(), 64);
        r
    }

    fn unpack(b: &[u8]) -> (u16, u16) {
        (
            u16::from(b[0]) | u16::from(b[1] & 0x0F) << 8,
            u16::from(b[1] >> 4) | u16::from(b[2]) << 4,
        )
    }

    #[test]
    fn it_answers_the_drivers_setup_and_only_then_reports() {
        let (p, _) = pad();
        p.stream(Duration::from_millis(5));
        assert!(p.poll_in(1, 64).is_none(), "silent until asked");
        // SDL reads whole blocks, Linux the bytes it wants.
        let block = command(
            &p,
            CMD_FLASH,
            FLASH_READ_BLOCK,
            &[0, 0, 0, 0, 0x00, 0x30, 0x01, 0x00],
        );
        assert_eq!(
            (block.len(), block[0], &block[4..8]),
            (0x48, 0x40, &[0x00, 0x30, 0x01, 0x00][..])
        );
        assert_eq!(&block[8 + 2..8 + 8], b"AH-s2\0");
        let sticks = command(
            &p,
            CMD_FLASH,
            FLASH_READ,
            &[9, 0x7E, 0, 0, 0xA8, 0x30, 0x01, 0x00],
        );
        assert_eq!(
            (sticks.len(), unpack(&sticks[8..]), unpack(&sticks[11..])),
            (17, (2048, 2048), (1500, 1500))
        );
        let bias = command(
            &p,
            CMD_FLASH,
            FLASH_READ_BLOCK,
            &[0, 0, 0, 0, 0x40, 0x30, 0x01, 0x00],
        );
        assert_eq!(
            &bias[12..24],
            &[0; 12],
            "a bias of 0xFF bytes would be no number"
        );
        let user = command(
            &p,
            CMD_FLASH,
            FLASH_READ,
            &[11, 0x7E, 0, 0, 0x40, 0xC0, 0x1F, 0x00],
        );
        assert_eq!(&user[8..], &[0xFF; 11], "no user calibration");
        assert_eq!(
            command(&p, CMD_FIRMWARE, 0x01, &[])[3],
            2,
            "a Pro Controller"
        );
        assert!(
            command(&p, CMD_LED, LED_PATTERN, &[0x03, 0, 0, 0, 0, 0, 0, 0]).is_empty(),
            "SDL reads exactly the header"
        );
        assert_eq!(
            p.observed()["player_leds"],
            json!([true, true, false, false])
        );
        start(&p, INPUT_PRO);
        assert_eq!(report_at(&p, 10)[0], INPUT_PRO);
    }

    #[test]
    fn each_report_carries_the_buttons_sticks_and_battery() {
        let (p, mut s) = pad();
        start(&p, INPUT_PRO);
        for button in [
            GamepadButton::A,
            GamepadButton::DpadUp,
            GamepadButton::C,
            GamepadButton::Paddle1,
        ] {
            s.apply(&InputEvent::PadButton { button, down: true })
                .unwrap();
        }
        s.apply(&InputEvent::Trigger {
            trigger: Trigger::Left,
            value: 1.0,
        })
        .unwrap();
        s.apply(&InputEvent::Stick {
            stick: Stick::Left,
            x: 1.0,
            y: -1.0,
        })
        .unwrap();
        s.set_battery(PeripheralBattery {
            level: 50,
            plugged: true,
            charging: true,
        })
        .unwrap();
        p.push(&s);
        let r = report_at(&p, 5);
        assert_eq!(r[2], 0x03 | 5 << 2, "on the cable, charging, half");
        assert_eq!(&r[3..6], &[0x01, 0x28, 0x14], "B; up and ZL; C and GR");
        assert_eq!(
            (unpack(&r[6..]), unpack(&r[9..])),
            ((3548, 548), (2048, 2048))
        );
        command(&p, CMD_INIT, INIT_SELECT_REPORT, &[INPUT_COMMON, 0, 0, 0]);
        let r = report_at(&p, 10);
        assert_eq!(
            (r[0], &r[5..9]),
            (INPUT_COMMON, &[0x04, 0x40, 0x82, 0x01][..])
        );
        assert_eq!(unpack(&r[11..]), (3548, 548));
        assert_eq!(u16::from_le_bytes([r[32], r[33]]), 3750);
        assert_eq!(
            i16::from_le_bytes([r[53], r[54]]),
            4096,
            "face up: +1 g of 8 on z"
        );
    }

    #[test]
    fn a_quick_tap_keeps_its_own_reports() {
        let (p, mut s) = pad();
        start(&p, INPUT_PRO);
        for down in [true, false] {
            s.apply(&InputEvent::PadButton {
                button: GamepadButton::A,
                down,
            })
            .unwrap();
            p.push(&s);
        }
        assert_eq!((report_at(&p, 5)[3], report_at(&p, 10)[3]), (1, 0));
    }

    /// What SDL makes of report 9's motion: the acceleration in g and the rotation in degrees
    /// a second, both in SDL's frame (`HIDAPI_DriverSwitch2_HandleStatePacket`).
    fn sdl_motion(r: &[u8], last: &mut [f64; 4]) -> ([f64; 3], [f64; 3]) {
        assert_eq!(r[15], 30);
        let m = &r[16..];
        let delta = i32::from(m[1] >> 4) | i32::from(m[2]) << 4;
        let accel = |at: usize| {
            f64::from(i32::from_le_bytes(m[at..at + 4].try_into().unwrap())) * 8.0
                / f64::from(i32::MAX)
        };
        let b = |i: usize| u32::from(m[i]);
        let swizzle =
            [[1, 2, 3, 0], [2, 3, 0, 1], [3, 0, 1, 2], [0, 1, 2, 3]][usize::from(m[4] & 3)];
        let packed = [
            0x1FF_FFFF,
            b(5) >> 1 | b(6) << 7 | b(7) << 15 | (b(8) & 3) << 23,
            b(9) | b(10) << 8 | b(11) << 16 | (b(12) & 1) << 24,
            b(12) >> 7 | b(13) << 1 | b(14) << 9 | b(15) << 17,
        ];
        let mut q = [0.0; 4];
        for (to, v) in swizzle.into_iter().zip(packed) {
            let to: usize = to;
            q[to] = f64::from(v) / f64::from(0x1FF_FFFF) * 2.0 - 1.0;
        }
        let norm = q.iter().map(|v| v * v).sum::<f64>().sqrt().copysign(q[0]);
        let q = q.map(|v| v / norm);
        let l = *last;
        let d = [
            q[0] * l[0] + q[1] * l[1] + q[2] * l[2] + q[3] * l[3],
            q[1] * l[0] - q[0] * l[1] - q[2] * l[3] + q[3] * l[2],
            -q[0] * l[2] + q[1] * l[3] + q[2] * l[0] - q[3] * l[1],
            -q[0] * l[3] - q[1] * l[2] + q[2] * l[1] + q[3] * l[0],
        ];
        *last = q;
        let rate = f64::from(800 / delta);
        let x = (2.0 * (d[0] * d[3] + d[1] * d[2])).atan2(1.0 - 2.0 * (d[2] * d[2] + d[3] * d[3]));
        let y = -(2.0 * (d[0] * d[1] + d[2] * d[3])).atan2(1.0 - 2.0 * (d[1] * d[1] + d[2] * d[2]));
        let z = (2.0 * (d[0] * d[2] - d[1] * d[3])).asin();
        (
            [accel(16), accel(24), -accel(20)],
            [x, y, z].map(|v| (v * rate).to_degrees()),
        )
    }

    #[test]
    fn sdl_reads_the_motion_that_was_set() {
        let close = |got: [f64; 3], want: [f64; 3], within: f64| {
            got.iter().zip(want).all(|(g, w)| (g - w).abs() < within)
        };
        // One axis at a time, then all; each for a full turn and more, so that every component
        // is the largest one at some point.
        for gyro in [
            [90.0, 0.0, 0.0],
            [0.0, -120.0, 0.0],
            [0.0, 0.0, 250.0],
            [40.0, 50.0, -60.0],
            [0.0; 3],
        ] {
            let (p, mut s) = pad();
            start(&p, INPUT_PRO);
            s.apply(&InputEvent::Motion(Motion {
                accel: [0.0, 0.5 * G, -G],
                gyro,
            }))
            .unwrap();
            p.push(&s);
            let mut last = [1.0, 0.0, 0.0, 0.0];
            let want = gyro.map(f64::from);
            for i in 1..=1000 {
                let (accel, rotation) = sdl_motion(&report_at(&p, i * 5), &mut last);
                assert!(close(accel, [0.0, 1.0, 0.5], 0.001), "{accel:?}");
                assert!(
                    close(rotation, [want[0], want[2], -want[1]], 0.5),
                    "report {i} of {gyro:?}: {rotation:?}"
                );
            }
        }
    }

    #[test]
    fn rumble_gives_each_sides_and_each_bands_strength() {
        let (p, _) = pad();
        let mut o = [0u8; 64];
        (o[0], o[1], o[17]) = (OUTPUT_RUMBLE, 0x50, 0x50);
        // Left: the high band's frequency 0x187 and no amplitude, the low band's 0x112 and all
        // of it. Right: the high band at 450.
        o[2..7].copy_from_slice(&[0x87, 0x01, 0x20, 0x11 | 0xC0, 0xFF]);
        o[18..23].copy_from_slice(&[
            0x87,
            0x01 | (450u16 << 2) as u8,
            0x20 | (450u16 >> 6) as u8,
            0x11,
            0x00,
        ]);
        p.bulk_out(1, &o);
        let half = 450.0 / 1023.0;
        assert_eq!(
            p.observed()["rumble"],
            json!({ "left": 1.0, "right": half, "low": 1.0, "high": half })
        );
    }

    #[test]
    fn its_descriptors_declare_each_report_and_both_interfaces() {
        let bits = crate::hid::tests::report_bits(&report_descriptor());
        for key in [
            (0x80, INPUT_COMMON),
            (0x80, INPUT_PRO),
            (0x90, OUTPUT_RUMBLE),
        ] {
            assert_eq!(bits[&key], 63 * 8, "{key:?}");
        }
        let c = configuration(97);
        assert_eq!(
            (usize::from(u16::from_le_bytes([c[2], c[3]])), c[4]),
            (c.len(), 2)
        );
    }
}
