//! A Nintendo Switch Pro Controller on USB: the protocol Linux's hid-nintendo speaks
//! (`drivers/hid/hid-nintendo.c`, v6.8), which SDL and Steam speak too.
//!
//! The driver binds by Nintendo's vendor and product ids. Over USB it first sends commands
//! in output report 0x80 (handshake, a faster UART, the handshake again, no timeout) and
//! waits for each echo in input report 0x81. Then it sends subcommands in output report
//! 0x01 and waits for each reply in input report 0x21: device info (the controller type and
//! address), reads of the SPI flash (stick and IMU calibration), enabling the IMU, report
//! mode 0x30, enabling rumble, and the player and home LEDs. From then on the controller
//! streams input report 0x30, the whole pad with three IMU samples, about every 8 ms; the
//! driver times its rumble and subcommands by that stream.
//!
//! The report descriptor declares the real controller's report IDs, each 63 bytes after
//! its ID, all vendor-defined: the protocol is the reports' own layout.

use crate::descriptors::Identity;
use crate::hid_reports::{HidShell, Items, ReportKind, ReportRequest, APPLICATION, DATA_VAR};
use crate::pad::{pack_12_bits, saturate, Changes, Controller};
use crate::server::{ControlReply, Function, Setup};
use agent_hardware_core::{bluetooth_address, GamepadButton, PeripheralBattery, State, G};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::Notify;

const REPORT_LEN: usize = 64;
// hid-nintendo.c: report IDs.
const OUTPUT_RUMBLE_AND_SUBCMD: u8 = 0x01;
const OUTPUT_RUMBLE_ONLY: u8 = 0x10;
const OUTPUT_USB_CMD: u8 = 0x80;
const INPUT_SUBCMD_REPLY: u8 = 0x21;
const INPUT_IMU_DATA: u8 = 0x30;
const INPUT_USB_RESPONSE: u8 = 0x81;
// USB commands that the controller echoes; `JC_USB_CMD_NO_TIMEOUT` (4) has no reply.
const USB_CMD_CONN_STATUS: u8 = 0x01;
const USB_CMD_HANDSHAKE: u8 = 0x02;
const USB_CMD_BAUDRATE_3M: u8 = 0x03;
// Subcommands that reply with data.
const SUBCMD_REQ_DEV_INFO: u8 = 0x02;
const SUBCMD_SPI_FLASH_READ: u8 = 0x10;
const SUBCMD_SET_PLAYER_LIGHTS: u8 = 0x30;
const SUBCMD_SET_HOME_LIGHT: u8 = 0x38;
const SUBCMD_ENABLE_IMU: u8 = 0x40;
const SUBCMD_ENABLE_VIBRATION: u8 = 0x48;
/// The controller type the device info reply names: `JOYCON_CTLR_TYPE_PRO`.
const TYPE_PRO: u8 = 0x03;

/// How often the controller streams report 0x30: a steady stream, as the controller's. The
/// driver dates each report's IMU samples by its average gap between reports, not by when
/// they arrive, and starts from 15 ms (`JC_IMU_DFLT_AVG_DELTA_MS`), inside the 8 to 17 ms it
/// counts as healthy (`JC_INPUT_REPORT_MIN_DELTA`, `..._MAX_DELTA`). So the stream keeps to
/// 15 ms and sends nothing between: an extra report would run motion time fast.
const STREAM_INTERVAL: Duration = Duration::from_millis(15);

/// The stick calibration the flash holds: centre 2048, 1500 counts either way, packed as
/// the factory data is (two 12-bit values in three bytes).
const STICK_CENTER: u16 = 2048;
const STICK_RANGE: f32 = 1500.0;
/// A Pro Controller's factory stick parameters, the same for both sticks (0x6086 and 0x6098:
/// twelve 12-bit values, among them each stick's dead zone and range ratio), and its six-axis
/// horizontal offsets (0x6080), as dekuNukem's Nintendo Switch reverse-engineering notes
/// (spi_flash_notes.md) give a real one's. Linux's hid-nintendo reads none of them, but
/// macOS's GameController does: erased (0xFF) parameters read as a dead zone over the whole
/// stick, and the sticks stayed at 0 (seen on macOS 27.2).
const STICK_PARAMETERS: [u8; 18] = [
    0x0F, 0x30, 0x61, 0x96, 0x30, 0xF3, 0xD4, 0x14, 0x54, 0x41, 0x15, 0x54, 0xC7, 0x79, 0x9C, 0x33,
    0x36, 0x63,
];
const SENSOR_OFFSETS: [u8; 6] = [0x50, 0xFD, 0x00, 0x00, 0xC6, 0x0F];
/// IMU scaling with the factory calibration the flash holds (offset 0, accelerometer scale
/// 16384, gyroscope scale 13371): the driver's 4096 counts a g (`JC_IMU_ACCEL_RES_PER_G`)
/// and 14.247 counts a degree a second (`JC_IMU_GYRO_RES_PER_DPS`).
const ACCEL_PER_G: f32 = 4096.0;
const GYRO_PER_DPS: f32 = 14.247;

/// The rumble amplitudes the high-frequency amplitude code stands for, code / 2 indexing it,
/// out of 1003 (`joycon_rumble_amplitudes`).
const RUMBLE_AMPLITUDES: [u16; 101] = [
    0, 10, 12, 14, 17, 20, 24, 28, 33, 40, 47, 56, 67, 80, 95, 112, 117, 123, 128, 134, 140, 146,
    152, 159, 166, 173, 181, 189, 198, 206, 215, 225, 230, 235, 240, 245, 251, 256, 262, 268, 273,
    279, 286, 292, 298, 305, 311, 318, 325, 332, 340, 347, 355, 362, 370, 378, 387, 395, 404, 413,
    422, 431, 440, 450, 460, 470, 480, 491, 501, 512, 524, 535, 547, 559, 571, 584, 596, 609, 623,
    636, 650, 665, 679, 694, 709, 725, 741, 757, 773, 790, 808, 825, 843, 862, 881, 900, 920, 940,
    960, 981, 1003,
];

#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Outputs {
    /// The four player LEDs, on (low nibble) and flashing (high nibble).
    player_leds: Option<u8>,
    /// The home button's LED brightness, 0 to 15.
    home_led: Option<u8>,
    /// Left and right motor amplitude, out of 1003.
    rumble: Option<[u16; 2]>,
    imu: bool,
    vibration: bool,
    /// Whether the driver finished the USB handshake.
    handshake: bool,
}

struct Inner {
    outputs: Outputs,
    /// Bytes 2 to 48 of the reports: battery, buttons, sticks, then three IMU samples.
    bodies: Changes<[u8; REPORT_LEN]>,
    timer: u8,
    /// Whether the driver set report mode 0x30, so the stream runs.
    streaming: bool,
}

pub struct SwitchPro {
    shell: HidShell,
    mac: [u8; 6],
    inner: Mutex<Inner>,
}

impl SwitchPro {
    pub fn new(identity: Identity, rest: &State) -> Arc<Self> {
        Arc::new(SwitchPro {
            mac: bluetooth_address(&identity.serial),
            // Release 2.00, an 8 ms polling interval, as the controller.
            shell: HidShell::with_out(identity, report_descriptor(), 8, 0x0200),
            inner: Mutex::new(Inner {
                outputs: Outputs::default(),
                bodies: Changes::new(body(rest)),
                timer: 0,
                streaming: false,
            }),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A report `id` with the pad's state, its timer counting reports.
    fn report(inner: &mut Inner, id: u8) -> Vec<u8> {
        let body = *inner.bodies.now();
        Self::report_of(inner, id, &body)
    }

    /// A report `id` carrying `body`, its timer counting reports.
    fn report_of(inner: &mut Inner, id: u8, body: &[u8; REPORT_LEN]) -> Vec<u8> {
        inner.timer = inner.timer.wrapping_add(1);
        let mut r = body.to_vec();
        r[0] = id;
        r[1] = inner.timer;
        r
    }

    fn reply(&self, inner: &mut Inner, ack: u8, subcmd: u8, data: &[u8]) -> Vec<u8> {
        let mut r = Self::report(inner, INPUT_SUBCMD_REPLY);
        // The rumble byte, then the reply: ACK (bit 7, with the reply's kind below), the
        // subcommand, its data; the IMU bytes don't belong in a reply.
        r[12] = 0x80;
        r[13..].fill(0);
        r[13] = ack;
        r[14] = subcmd;
        r[15..15 + data.len()].copy_from_slice(data);
        r
    }

    /// What the flash holds at `addr`: the factory calibration and parameters where drivers
    /// look, erased (0xFF) elsewhere, which also says no user calibration was saved.
    fn flash(&self, addr: u32, len: usize) -> Vec<u8> {
        let mut out = vec![0xFF; len];
        let range = STICK_RANGE as u16;
        // Factory stick calibration: the left stick's is above-centre, centre, below-centre;
        // the right's centre, below, above (`joycon_read_stick_calibration`).
        let left: Vec<u8> = [
            pack_12_bits(range, range),
            pack_12_bits(STICK_CENTER, STICK_CENTER),
            pack_12_bits(range, range),
        ]
        .concat();
        let right: Vec<u8> = [
            pack_12_bits(STICK_CENTER, STICK_CENTER),
            pack_12_bits(range, range),
            pack_12_bits(range, range),
        ]
        .concat();
        // Factory IMU calibration: accelerometer offset and scale, gyroscope offset and
        // scale, x y z each.
        let imu: Vec<u8> = [[0i16; 3], [16384; 3], [0; 3], [13371; 3]]
            .iter()
            .flatten()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        let factory = [
            (0x603D, left),
            (0x6046, right),
            (0x6020, imu),
            (0x6080, SENSOR_OFFSETS.to_vec()),
            (0x6086, STICK_PARAMETERS.to_vec()),
            (0x6098, STICK_PARAMETERS.to_vec()),
        ];
        for (start, data) in factory {
            for (i, b) in data.iter().enumerate() {
                let at = start + i as u32;
                if (addr..addr + len as u32).contains(&at) {
                    out[(at - addr) as usize] = *b;
                }
            }
        }
        out
    }

    /// Take an output report: a USB command, a subcommand (with rumble) or rumble alone.
    fn output(&self, data: &[u8]) {
        let mut inner = self.lock();
        let reply = match data {
            [OUTPUT_USB_CMD, cmd, ..] => match *cmd {
                USB_CMD_HANDSHAKE | USB_CMD_BAUDRATE_3M => {
                    inner.outputs.handshake = true;
                    Some(echo(*cmd, &[]))
                }
                // Connection status: the controller's type and its address, last octet first.
                USB_CMD_CONN_STATUS => Some(echo(
                    *cmd,
                    &[
                        0x00,
                        TYPE_PRO,
                        self.mac[5],
                        self.mac[4],
                        self.mac[3],
                        self.mac[2],
                        self.mac[1],
                        self.mac[0],
                    ],
                )),
                _ => None,
            },
            [OUTPUT_RUMBLE_AND_SUBCMD, _, rumble @ ..] if data.len() >= 11 => {
                inner.outputs.rumble = decode_rumble(&rumble[..8]).or(inner.outputs.rumble);
                let (subcmd, args) = (data[10], &data[11..]);
                Some(self.subcommand(&mut inner, subcmd, args))
            }
            [OUTPUT_RUMBLE_ONLY, _, rumble @ ..] if rumble.len() >= 8 => {
                inner.outputs.rumble = decode_rumble(&rumble[..8]).or(inner.outputs.rumble);
                None
            }
            _ => None,
        };
        drop(inner);
        if let Some(r) = reply {
            self.shell.push(r);
        }
    }

    fn subcommand(&self, inner: &mut Inner, subcmd: u8, args: &[u8]) -> Vec<u8> {
        let arg = |i: usize| args.get(i).copied().unwrap_or(0);
        match subcmd {
            // Firmware 4.33, the type, 2, the address, 1, and "use the SPI colours".
            SUBCMD_REQ_DEV_INFO => {
                let mut data = vec![0x04, 0x21, TYPE_PRO, 0x02];
                data.extend_from_slice(&self.mac);
                data.extend_from_slice(&[0x01, 0x01]);
                self.reply(inner, 0x82, subcmd, &data)
            }
            SUBCMD_SPI_FLASH_READ => {
                let addr = u32::from_le_bytes([arg(0), arg(1), arg(2), arg(3)]);
                let len = usize::from(arg(4)).min(0x1D);
                let mut data = args
                    .get(..5)
                    .map(<[u8]>::to_vec)
                    .unwrap_or_else(|| vec![0; 5]);
                data.resize(5, 0);
                data.extend(self.flash(addr, len));
                self.reply(inner, 0x90, subcmd, &data)
            }
            // Report mode: 0x30 starts the stream.
            0x03 => {
                inner.streaming = arg(0) == INPUT_IMU_DATA;
                self.reply(inner, 0x80, subcmd, &[])
            }
            SUBCMD_ENABLE_IMU => {
                inner.outputs.imu = arg(0) != 0;
                self.reply(inner, 0x80, subcmd, &[])
            }
            SUBCMD_ENABLE_VIBRATION => {
                inner.outputs.vibration = arg(0) != 0;
                self.reply(inner, 0x80, subcmd, &[])
            }
            SUBCMD_SET_PLAYER_LIGHTS => {
                inner.outputs.player_leds = Some(arg(0));
                self.reply(inner, 0x80, subcmd, &[])
            }
            SUBCMD_SET_HOME_LIGHT => {
                inner.outputs.home_led = Some(arg(1) >> 4);
                self.reply(inner, 0x80, subcmd, &[])
            }
            // Anything else is acknowledged, as the controller does for the subcommands it
            // takes without data.
            _ => self.reply(inner, 0x80, subcmd, &[]),
        }
    }
}

/// A USB command's echo, report 0x81.
fn echo(cmd: u8, data: &[u8]) -> Vec<u8> {
    let mut r = vec![0u8; REPORT_LEN];
    r[0] = INPUT_USB_RESPONSE;
    r[1] = cmd;
    r[2..2 + data.len()].copy_from_slice(data);
    r
}

/// The amplitude of each side's rumble, out of 1003, from its high-frequency amplitude code
/// (the second byte of each side's four, above its lowest bit); hid-nintendo gives both
/// bands of a side the same amplitude.
fn decode_rumble(data: &[u8]) -> Option<[u16; 2]> {
    let side = |b: &[u8]| RUMBLE_AMPLITUDES.get(usize::from(b[1] >> 1)).copied();
    Some([side(&data[0..4])?, side(&data[4..8])?])
}

/// Bytes 2 on of a report for `state`: the battery and connection, the 24 button bits, both
/// sticks, the rumble byte, then three identical IMU samples.
fn body(state: &State) -> [u8; REPORT_LEN] {
    let mut r = [0u8; REPORT_LEN];
    let State::Gamepad {
        held,
        left_stick,
        right_stick,
        left_trigger,
        right_trigger,
        motion,
        battery,
        ..
    } = state
    else {
        return r;
    };
    r[2] = battery_byte(&battery.unwrap_or_default());
    let mut bits = 0u32;
    for &b in held {
        // hid-nintendo's procon mapping, positional: Nintendo's B is the bottom button (A).
        let bit = match b {
            GamepadButton::Y => 1, // X: the top button.
            GamepadButton::X => 0, // Y: the left button.
            GamepadButton::A => 2, // B: the bottom button.
            GamepadButton::B => 3, // A: the right button.
            GamepadButton::RightBumper => 6,
            GamepadButton::Back => 8,
            GamepadButton::Start => 9,
            GamepadButton::RightStick => 10,
            GamepadButton::LeftStick => 11,
            GamepadButton::Guide => 12,
            GamepadButton::Share => 13,
            GamepadButton::DpadDown => 16,
            GamepadButton::DpadUp => 17,
            GamepadButton::DpadRight => 18,
            GamepadButton::DpadLeft => 19,
            GamepadButton::LeftBumper => 22,
            // Not on a Pro Controller: core refuses them for this model.
            GamepadButton::MicMute
            | GamepadButton::Touchpad
            | GamepadButton::Paddle1
            | GamepadButton::Paddle2
            | GamepadButton::Paddle3
            | GamepadButton::Paddle4 => continue,
            GamepadButton::Fn1
            | GamepadButton::Fn2
            | GamepadButton::C
            | GamepadButton::QuickAccess
            | GamepadButton::LeftPad
            | GamepadButton::RightPad => continue,
        };
        bits |= 1 << bit;
    }
    // ZL and ZR are buttons, pressed while their trigger is past half.
    if *right_trigger >= 0.5 {
        bits |= 1 << 7;
    }
    if *left_trigger >= 0.5 {
        bits |= 1 << 23;
    }
    r[3..6].copy_from_slice(&bits.to_le_bytes()[..3]);
    for (at, stick) in [(6, left_stick), (9, right_stick)] {
        // Up is a larger raw y: the driver negates it into evdev's down-is-positive.
        let raw =
            |v: f32| (f32::from(STICK_CENTER) + v.clamp(-1.0, 1.0) * STICK_RANGE).round() as u16;
        r[at..at + 3].copy_from_slice(&pack_12_bits(raw(stick[0]), raw(stick[1])));
    }
    r[12] = 0x80;
    // The Pro Controller's IMU axes, as hid-nintendo documents them: x toward the triggers,
    // y to the left, z out of the face, with acceleration as the reaction to gravity (lying
    // face up reads +1 g on z). Agent-hardware's frame has x right, y toward the triggers
    // and the pull of gravity.
    let m = motion.unwrap_or_default();
    let [px, py, pz] = m.accel.map(|v| v / G);
    let [gx, gy, gz] = m.gyro;
    let accel = [-py, px, -pz].map(|v| saturate(v * ACCEL_PER_G));
    let gyro = [gy, -gx, gz].map(|v| saturate(v * GYRO_PER_DPS));
    for sample in 0..3 {
        for (i, v) in accel.iter().chain(gyro.iter()).enumerate() {
            let at = 13 + sample * 12 + i * 2;
            r[at..at + 2].copy_from_slice(&v.to_le_bytes());
        }
    }
    r
}

/// Battery and connection: the level in the top three bits (0 empty, 1 low, 2 medium,
/// 3 high, 4 full, which the driver reports as a capacity level, not a percentage), bit 4
/// charging, bit 0 powered by the host.
fn battery_byte(b: &PeripheralBattery) -> u8 {
    let level = match b.level {
        90.. => 4,
        60..=89 => 3,
        30..=59 => 2,
        10..=29 => 1,
        _ => 0,
    };
    level << 5 | u8::from(b.charging) << 4 | u8::from(b.plugged)
}

fn report_descriptor() -> Vec<u8> {
    let mut d = Items::default();
    d.usage_page(0x01)
        .usage(0x05)
        .collection(APPLICATION)
        .usage_page(0xFF00);
    for (usage, id) in [
        (0x21, INPUT_SUBCMD_REPLY),
        (0x30, INPUT_IMU_DATA),
        (0x31, 0x31),
        (0x81, INPUT_USB_RESPONSE),
    ] {
        d.report_id(id)
            .usage(usage)
            .logical(0, 255)
            .fields(8, (REPORT_LEN - 1) as u8)
            .input(DATA_VAR);
    }
    for (usage, id) in [
        (0x01, OUTPUT_RUMBLE_AND_SUBCMD),
        (0x10, OUTPUT_RUMBLE_ONLY),
        (0x11, 0x11),
        (0x80, OUTPUT_USB_CMD),
    ] {
        d.report_id(id)
            .usage(usage)
            .fields(8, (REPORT_LEN - 1) as u8)
            .output(DATA_VAR);
    }
    d.end();
    d.0
}

impl Controller for SwitchPro {
    fn identity(&self) -> &Identity {
        self.shell.identity()
    }

    fn configured(&self) -> bool {
        self.shell.configured()
    }

    fn push(&self, state: &State) {
        let mut inner = self.lock();
        // In report mode 0x30 the change waits for its turn in the stream; before it, the
        // driver is still asking for calibration and takes only replies.
        let streaming = inner.streaming;
        inner.bodies.push(body(state), streaming);
    }

    fn observed(&self) -> Value {
        let o = self.lock().outputs;
        json!({
            "configured": self.shell.configured(),
            "reports_delivered": self.shell.delivered(),
            "handshake": o.handshake,
            "imu_enabled": o.imu,
            "rumble_enabled": o.vibration,
            // 0 to 1, the scale `trigger` takes.
            "rumble": o.rumble.map(|[l, r]| json!({ "left": f64::from(l) / 1003.0, "right": f64::from(r) / 1003.0 })),
            "player_leds": o.player_leds.map(|v| (0..4).map(|i| match (v >> i & 1, v >> (4 + i) & 1) {
                (_, 1) => "flash",
                (1, _) => "on",
                _ => "off",
            }).collect::<Vec<_>>()),
            "home_led": o.home_led,
        })
    }

    fn protocol(&self) -> &'static str {
        "switch-pro"
    }

    fn function(self: Arc<Self>) -> Arc<dyn Function> {
        self
    }
}

impl Function for SwitchPro {
    fn control(&self, setup: Setup, data: &[u8]) -> ControlReply {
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

    fn tick_interval(&self) -> Option<Duration> {
        Some(STREAM_INTERVAL)
    }

    /// One report of the stream: the oldest change still waiting, or the pad as it is. Nothing
    /// while the host has yet to take the last report, so a host that stopped polling finds
    /// at most a few changes waiting, not a backlog.
    fn tick(&self) {
        let mut inner = self.lock();
        if !inner.streaming || self.shell.pending() {
            return;
        }
        let body = inner.bodies.take();
        let r = Self::report_of(&mut inner, INPUT_IMU_DATA, &body);
        drop(inner);
        self.shell.push(r);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_hardware_core::{GamepadModel, InputEvent, Motion, Stick};

    fn pad() -> (Arc<SwitchPro>, State) {
        let state = State::gamepad(GamepadModel::SwitchPro, false).unwrap();
        let identity = Identity {
            vendor_id: 0x057e,
            product_id: 0x2009,
            bcd_device: 0x0200,
            manufacturer: "agent-hardware".into(),
            product: "Pro Controller".into(),
            serial: "AH-sw".into(),
        };
        (SwitchPro::new(identity, &state), state)
    }

    fn take(p: &SwitchPro) -> Vec<u8> {
        p.shell.poll_in(1, 64).expect("a report")
    }

    fn subcmd(p: &SwitchPro, id: u8, args: &[u8]) -> Vec<u8> {
        let mut o = vec![
            OUTPUT_RUMBLE_AND_SUBCMD,
            0,
            0x00,
            0x01,
            0x40,
            0x40,
            0x00,
            0x01,
            0x40,
            0x40,
            id,
        ];
        o.extend_from_slice(args);
        p.bulk_out(2, &o);
        take(p)
    }

    #[test]
    fn the_driver_gets_its_handshake_and_replies() {
        let (p, _) = pad();
        assert!(p.shell.poll_in(1, 64).is_none(), "silent until asked");
        p.bulk_out(2, &[OUTPUT_USB_CMD, USB_CMD_HANDSHAKE]);
        assert_eq!(&take(&p)[..2], &[INPUT_USB_RESPONSE, USB_CMD_HANDSHAKE]);
        p.bulk_out(2, &[OUTPUT_USB_CMD, 0x04]);
        assert!(p.shell.poll_in(1, 64).is_none(), "no timeout: no reply");
        let info = subcmd(&p, SUBCMD_REQ_DEV_INFO, &[]);
        assert_eq!(
            (info[0], info[13], info[14], info[15 + 2]),
            (INPUT_SUBCMD_REPLY, 0x82, SUBCMD_REQ_DEV_INFO, TYPE_PRO)
        );
        assert_eq!(&info[15 + 4..15 + 10], &p.mac);
        // No user calibration, then the factory's for the left stick.
        let magic = subcmd(&p, SUBCMD_SPI_FLASH_READ, &[0x10, 0x80, 0, 0, 2]);
        assert_eq!(&magic[20..22], &[0xFF, 0xFF]);
        let cal = subcmd(&p, SUBCMD_SPI_FLASH_READ, &[0x3D, 0x60, 0, 0, 9]);
        let field = |i: usize, shift: u32| {
            (u16::from_le_bytes([cal[20 + i], cal[21 + i]]) >> shift) & 0xFFF
        };
        assert_eq!(
            (field(0, 0), field(3, 0), field(4, 4), field(6, 0)),
            (1500, 2048, 2048, 1500)
        );
        let imu = subcmd(&p, SUBCMD_SPI_FLASH_READ, &[0x20, 0x60, 0, 0, 24]);
        assert_eq!(
            i16::from_le_bytes([imu[20 + 6], imu[21 + 6]]),
            16384,
            "accelerometer scale"
        );
        // The stick parameters and sensor offsets, read in one go as macOS reads them.
        let params = subcmd(&p, SUBCMD_SPI_FLASH_READ, &[0x80, 0x60, 0, 0, 24]);
        assert_eq!(&params[20..26], &SENSOR_OFFSETS);
        assert_eq!(&params[26..44], &STICK_PARAMETERS);
        let right = subcmd(&p, SUBCMD_SPI_FLASH_READ, &[0x98, 0x60, 0, 0, 18]);
        assert_eq!(&right[20..38], &STICK_PARAMETERS);
        assert_eq!(subcmd(&p, 0x03, &[0x30])[13], 0x80);
        subcmd(&p, SUBCMD_SET_PLAYER_LIGHTS, &[0x01]);
        assert_eq!(
            p.observed()["player_leds"],
            json!(["on", "off", "off", "off"])
        );
    }

    #[test]
    fn the_stream_carries_buttons_sticks_motion_and_battery() {
        let (p, mut s) = pad();
        p.tick();
        assert!(
            p.shell.poll_in(1, 64).is_none(),
            "no stream before report mode 0x30"
        );
        subcmd(&p, 0x03, &[0x30]);
        p.tick();
        let rest = take(&p);
        assert_eq!(
            (rest[0], rest[2]),
            (INPUT_IMU_DATA, 0x80),
            "full, on battery"
        );
        assert_eq!(
            i16::from_le_bytes([rest[17], rest[18]]),
            4096,
            "face up: +1 g on z"
        );
        s.apply(&InputEvent::PadButton {
            button: GamepadButton::A,
            down: true,
        })
        .unwrap();
        s.apply(&InputEvent::PadButton {
            button: GamepadButton::Share,
            down: true,
        })
        .unwrap();
        s.apply(&InputEvent::Stick {
            stick: Stick::Left,
            x: 1.0,
            y: 1.0,
        })
        .unwrap();
        s.apply(&InputEvent::Motion(Motion {
            accel: [0.0, 0.0, -G],
            gyro: [0.0, 100.0, 0.0],
        }))
        .unwrap();
        s.set_battery(PeripheralBattery {
            level: 40,
            plugged: true,
            charging: true,
        })
        .unwrap();
        p.push(&s);
        assert!(
            p.shell.poll_in(1, 64).is_none(),
            "a change waits for the stream's next report"
        );
        p.tick();
        let r = take(&p);
        assert_eq!(
            (r[2], r[3], r[4]),
            (0x51, 0x04, 0x20),
            "medium and charging; B; capture"
        );
        let x = u16::from(r[6]) | u16::from(r[7] & 0x0F) << 8;
        let y = u16::from(r[7] >> 4) | u16::from(r[8]) << 4;
        assert_eq!((x, y), (3548, 3548));
        assert_eq!(
            i16::from_le_bytes([r[19], r[20]]),
            1425,
            "100 °/s toward the triggers is the controller's x"
        );
        p.tick();
        assert_eq!(take(&p)[3], 0x04, "the stream repeats the state");
    }

    #[test]
    fn a_quick_tap_keeps_its_own_reports() {
        let (p, mut s) = pad();
        subcmd(&p, 0x03, &[0x30]);
        for down in [true, false] {
            s.apply(&InputEvent::PadButton {
                button: GamepadButton::A,
                down,
            })
            .unwrap();
            p.push(&s);
        }
        p.tick();
        assert_eq!(take(&p)[3], 0x04, "the press");
        p.tick();
        assert_eq!(take(&p)[3], 0x00, "then the release, a report later");
    }

    #[test]
    fn rumble_decodes_each_sides_amplitude() {
        let (p, _) = pad();
        p.bulk_out(
            2,
            &[
                OUTPUT_RUMBLE_ONLY,
                0,
                0x00,
                0x01 + 0xC8,
                0x40,
                0x40,
                0x00,
                0x01,
                0x40,
                0x40,
            ],
        );
        assert_eq!(p.observed()["rumble"], json!({ "left": 1.0, "right": 0.0 }));
    }
}
