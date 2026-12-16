//! An Xbox Series or Elite Series 2 controller as it is over Bluetooth: a HID device, which the
//! wired pads ([`crate::gip`]) are not. It exists for transports that carry only HID, as macOS's
//! IOHIDUserDevice does (`--via iohid`); on USB the model stays its wired self.
//!
//! Each pad is one real pad's Bluetooth form, its report descriptor byte for byte:
//!
//! - The Series pad as it is on Bluetooth LE, 045e:0b13 (SDL's `usb_ids.h`,
//!   `USB_PRODUCT_XBOX_SERIES_X_BLE`), with the descriptor of a model 1914 pad on firmware
//!   5.5.2641 (DsHidMini, `docs/XINPUTHID.md`), which DJm00n/ControllersInfo's dumps of the
//!   same model on Bluetooth LE and on 5.17 match.
//! - The Elite 2 as it is on classic Bluetooth with its firmware 4.x, 045e:0b05
//!   (`USB_PRODUCT_XBOX_ONE_ELITE_SERIES_2_BLUETOOTH`), with the descriptor of a model 1797 pad
//!   (DJm00n/ControllersInfo, `xboxone_model_1797_bluetooth_hid_report_descriptor.bin`). Its
//!   firmware 5.x form on Bluetooth LE (045e:0b22) moves the paddles to byte 19 of a 20-byte
//!   report, which macOS's Xbox plugin (`XboxOneHIDServicePlugin`, macOS 27.2) reads as the
//!   profile: it takes an Elite's paddles from byte 17 of a 39-byte report or byte 33 of a
//!   55-byte one, and the profile from byte 19 or 35. So on macOS the 0b22 form has no
//!   paddles, and this one does. SDL reads both.
//!
//! Input report 1, as SDL reads it (`SDL_hidapi_xboxone.c`,
//! `HIDAPI_DriverXboxOneBluetooth_HandleStatePacket` and `_HandleButtons`), offsets counting
//! the ID:
//!
//! - 1 to 8: the sticks, x and y left then right, 0 to 65535 centred at 32768, +y down.
//! - 9 to 12: left then right trigger (Brake and Accelerator), 10 bits each in 16.
//! - 13: the d-pad as a hat, 1 (up) to 8 clockwise, 0 released.
//! - 14 and 15: buttons 1 to 15: A, B, (C), X, Y, (Z), LB, RB, (LT, RT), View, Menu, Xbox,
//!   left stick, right stick; the ones in brackets are never pressed.
//! - 16, bit 0: the Series' share button (Consumer Record); the Elite 2's View (AC Back),
//!   which its button 11 is not.
//! - The Elite 2's 17 to 38: the paddles in the low four bits of 17 (Assign Selection, P1 to
//!   P4 in bits 0 to 3), the profile in 19 (0 the default, in which SDL and macOS pass the
//!   paddles on), and media fields that stay 0.
//!
//! So the Series' report is 17 bytes and the Elite 2's 39, the sizes SDL expects of firmware
//! 5.x and of the Elite's 4.8. The Elite 2 sends its Xbox button in report 2 of its own, bit 0
//! (AC Home), as SDL's `_HandleGuidePacket` and macOS's plugin read it.
//!
//! Rumble is output report 3 (`HIDAPI_DriverXboxOne_UpdateRumble`, and the descriptors'
//! Physical Interface Device usages): which motors to drive (bit 0 the right grip's, 1 the
//! left grip's, 2 the right trigger's, 3 the left trigger's), their magnitudes 0 to 100 (left
//! trigger, right trigger, left grip, right grip), then duration, delay and loop count.
//!
//! Neither reports a battery, as the models do not on USB: the Series pad's charge is the
//! Bluetooth LE Battery Service's, which this form cannot carry, and the Elite 2's report 4
//! goes unsent.

use crate::descriptors::Identity;
use crate::hid_reports::{HidShell, ReportKind, ReportRequest};
use crate::pad::Controller;
use crate::server::{ControlReply, Function, Setup};
use agent_hardware_core::{GamepadButton, GamepadModel, State};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::Notify;

/// The vendor and product ids of `model` on Bluetooth, if it has a Bluetooth HID form.
pub fn ids(model: GamepadModel) -> Option<(u16, u16)> {
    match model {
        GamepadModel::XboxSeries => Some((0x045e, 0x0b13)),
        GamepadModel::XboxElite2 => Some((0x045e, 0x0b05)),
        GamepadModel::Generic
        | GamepadModel::Xbox360
        | GamepadModel::DualSense
        | GamepadModel::DualSenseEdge
        | GamepadModel::DualShock4
        | GamepadModel::SwitchPro
        | GamepadModel::Switch2Pro
        | GamepadModel::SteamController => None,
    }
}

const INPUT_REPORT: u8 = 0x01;
const GUIDE_REPORT: u8 = 0x02;
const RUMBLE_REPORT: u8 = 0x03;
const SERIES_INPUT_LEN: usize = 17;
const ELITE2_INPUT_LEN: usize = 39;
const RUMBLE_LEN: usize = 9;

/// The pads' versions: the Series' 5.15, which SDL's test device of this layout reports, and
/// the Elite 2's 4.7, which the same pad as DJm00n dumped it reports on USB.
const SERIES_VERSION: u16 = 0x0515;
const ELITE2_VERSION: u16 = 0x0407;

struct Inner {
    /// Left grip, right grip, left trigger, right trigger: 0 to 100, as last set.
    rumble: Option<[u8; 4]>,
    /// The Elite 2's Xbox button as its report 2 last said.
    guide: bool,
}

pub struct XboxBluetoothPad {
    model: GamepadModel,
    shell: HidShell,
    inner: Mutex<Inner>,
}

impl XboxBluetoothPad {
    /// The pad at rest. `None` for a model with no Bluetooth HID form.
    pub fn new(model: GamepadModel, mut identity: Identity, rest: &State) -> Option<Arc<Self>> {
        let (descriptor, version) = match model {
            GamepadModel::XboxSeries => (SERIES_DESCRIPTOR.to_vec(), SERIES_VERSION),
            GamepadModel::XboxElite2 => (ELITE2_DESCRIPTOR.to_vec(), ELITE2_VERSION),
            GamepadModel::Generic
            | GamepadModel::Xbox360
            | GamepadModel::DualSense
            | GamepadModel::DualSenseEdge
            | GamepadModel::DualShock4
            | GamepadModel::SwitchPro
            | GamepadModel::Switch2Pro
            | GamepadModel::SteamController => return None,
        };
        identity.bcd_device = version;
        // The pads report every 8 ms or so over Bluetooth.
        let pad = Arc::new(XboxBluetoothPad {
            model,
            shell: HidShell::with_out(identity, descriptor, 8, version),
            inner: Mutex::new(Inner {
                rumble: None,
                guide: false,
            }),
        });
        pad.push(rest);
        Some(pad)
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Input report 1 for `state`.
    fn report(&self, state: &State) -> Vec<u8> {
        let elite = self.model == GamepadModel::XboxElite2;
        let mut r = vec![
            0u8;
            if elite {
                ELITE2_INPUT_LEN
            } else {
                SERIES_INPUT_LEN
            }
        ];
        r[0] = INPUT_REPORT;
        let State::Gamepad {
            held,
            left_stick,
            right_stick,
            left_trigger,
            right_trigger,
            ..
        } = state
        else {
            return r;
        };
        // State's sticks are +y up; the pad's are +y down.
        for (i, v) in [
            left_stick[0],
            -left_stick[1],
            right_stick[0],
            -right_stick[1],
        ]
        .iter()
        .enumerate()
        {
            let raw = ((v.clamp(-1.0, 1.0) + 1.0) * 32767.5).round() as u16;
            r[1 + i * 2..3 + i * 2].copy_from_slice(&raw.to_le_bytes());
        }
        for (at, v) in [(9, left_trigger), (11, right_trigger)] {
            r[at..at + 2]
                .copy_from_slice(&((v.clamp(0.0, 1.0) * 1023.0).round() as u16).to_le_bytes());
        }
        // The descriptor's hat runs 1 to 8 with 0 for none; agent-hardware's 0 to 7 with 8.
        r[13] = (crate::hid::hat(held) + 1) % 9;
        let (mut buttons, paddles) = buttons(held);
        if elite {
            // View is AC Back in byte 16, and the Xbox button is in report 2.
            r[16] = u8::from(buttons & BUTTON_VIEW != 0);
            buttons &= !(BUTTON_VIEW | BUTTON_XBOX);
            r[17] = paddles;
        } else {
            r[16] = u8::from(held.contains(&GamepadButton::Share));
        }
        r[14..16].copy_from_slice(&buttons.to_le_bytes());
        r
    }

    /// Take output report 3: rumble.
    fn output(&self, data: &[u8]) {
        let [RUMBLE_REPORT, enable, lt, rt, left, right, ..] = *data else {
            return;
        };
        if data.len() < RUMBLE_LEN {
            return;
        }
        let on = |bit: u8, v: u8| {
            if enable & (1 << bit) != 0 {
                v.min(100)
            } else {
                0
            }
        };
        self.lock().rumble = Some([on(1, left), on(0, right), on(3, lt), on(2, rt)]);
    }
}

/// Buttons 11 and 13 of report 1: View and Xbox.
const BUTTON_VIEW: u16 = 1 << 10;
const BUTTON_XBOX: u16 = 1 << 12;

/// Buttons 1 to 15 as bits 0 to 14, and the Elite 2's paddles.
fn buttons(held: &BTreeSet<GamepadButton>) -> (u16, u8) {
    let (mut b, mut p) = (0u16, 0u8);
    for &button in held {
        let bit = match button {
            GamepadButton::A => 0,
            GamepadButton::B => 1,
            GamepadButton::X => 3,
            GamepadButton::Y => 4,
            GamepadButton::LeftBumper => 6,
            GamepadButton::RightBumper => 7,
            GamepadButton::Back => 10,
            GamepadButton::Start => 11,
            GamepadButton::Guide => 12,
            GamepadButton::LeftStick => 13,
            GamepadButton::RightStick => 14,
            GamepadButton::Paddle1 => {
                p |= 0x01;
                continue;
            }
            GamepadButton::Paddle2 => {
                p |= 0x02;
                continue;
            }
            GamepadButton::Paddle3 => {
                p |= 0x04;
                continue;
            }
            GamepadButton::Paddle4 => {
                p |= 0x08;
                continue;
            }
            // On the hat or in a byte of its own; the rest are not on these pads (core refuses
            // them for these models).
            GamepadButton::DpadUp
            | GamepadButton::DpadDown
            | GamepadButton::DpadLeft
            | GamepadButton::DpadRight
            | GamepadButton::Share => continue,
            GamepadButton::MicMute
            | GamepadButton::Touchpad
            | GamepadButton::Fn1
            | GamepadButton::Fn2
            | GamepadButton::C
            | GamepadButton::QuickAccess
            | GamepadButton::LeftPad
            | GamepadButton::RightPad => continue,
        };
        b |= 1 << bit;
    }
    (b, p)
}

impl Controller for XboxBluetoothPad {
    fn identity(&self) -> &Identity {
        self.shell.identity()
    }

    fn configured(&self) -> bool {
        self.shell.configured()
    }

    fn push(&self, state: &State) {
        // The Elite 2's Xbox button goes in report 2, sent when it changes.
        if self.model == GamepadModel::XboxElite2 {
            let guide = matches!(state, State::Gamepad { held, .. } if held.contains(&GamepadButton::Guide));
            let mut inner = self.lock();
            if inner.guide != guide {
                inner.guide = guide;
                self.shell.push(vec![GUIDE_REPORT, u8::from(guide)]);
            }
        }
        let r = self.report(state);
        self.shell.push(r);
    }

    fn observed(&self) -> Value {
        let rumble = self.lock().rumble;
        json!({
            "configured": self.shell.configured(),
            "reports_delivered": self.shell.delivered(),
            // 0 to 1, the scale `trigger` takes, as the wired pad's.
            "rumble": rumble.map(|m| {
                let f = |v: u8| f64::from(v) / 100.0;
                json!({ "left": f(m[0]), "right": f(m[1]), "left_trigger": f(m[2]), "right_trigger": f(m[3]) })
            }),
        })
    }

    fn protocol(&self) -> &'static str {
        "xbox-bluetooth-hid"
    }

    fn function(self: Arc<Self>) -> Arc<dyn Function> {
        self
    }
}

impl Function for XboxBluetoothPad {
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
            // The pads have no feature reports, and send their input as it changes.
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
}

/// The Xbox Series X|S controller's descriptor on Bluetooth LE, firmware 5.5.2641: report 1
/// (the pad), report 3 (rumble, Physical Interface Device usages).
#[rustfmt::skip]
const SERIES_DESCRIPTOR: [u8; 283] = [
    0x05, 0x01, 0x09, 0x05, 0xA1, 0x01, 0x85, 0x01, 0x09, 0x01, 0xA1, 0x00, 0x09, 0x30, 0x09, 0x31,
    0x15, 0x00, 0x27, 0xFF, 0xFF, 0x00, 0x00, 0x95, 0x02, 0x75, 0x10, 0x81, 0x02, 0xC0, 0x09, 0x01,
    0xA1, 0x00, 0x09, 0x32, 0x09, 0x35, 0x15, 0x00, 0x27, 0xFF, 0xFF, 0x00, 0x00, 0x95, 0x02, 0x75,
    0x10, 0x81, 0x02, 0xC0, 0x05, 0x02, 0x09, 0xC5, 0x15, 0x00, 0x26, 0xFF, 0x03, 0x95, 0x01, 0x75,
    0x0A, 0x81, 0x02, 0x15, 0x00, 0x25, 0x00, 0x75, 0x06, 0x95, 0x01, 0x81, 0x03, 0x05, 0x02, 0x09,
    0xC4, 0x15, 0x00, 0x26, 0xFF, 0x03, 0x95, 0x01, 0x75, 0x0A, 0x81, 0x02, 0x15, 0x00, 0x25, 0x00,
    0x75, 0x06, 0x95, 0x01, 0x81, 0x03, 0x05, 0x01, 0x09, 0x39, 0x15, 0x01, 0x25, 0x08, 0x35, 0x00,
    0x46, 0x3B, 0x01, 0x66, 0x14, 0x00, 0x75, 0x04, 0x95, 0x01, 0x81, 0x42, 0x75, 0x04, 0x95, 0x01,
    0x15, 0x00, 0x25, 0x00, 0x35, 0x00, 0x45, 0x00, 0x65, 0x00, 0x81, 0x03, 0x05, 0x09, 0x19, 0x01,
    0x29, 0x0F, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x0F, 0x81, 0x02, 0x15, 0x00, 0x25, 0x00,
    0x75, 0x01, 0x95, 0x01, 0x81, 0x03, 0x05, 0x0C, 0x0A, 0xB2, 0x00, 0x15, 0x00, 0x25, 0x01, 0x95,
    0x01, 0x75, 0x01, 0x81, 0x02, 0x15, 0x00, 0x25, 0x00, 0x75, 0x07, 0x95, 0x01, 0x81, 0x03, 0x05,
    0x0F, 0x09, 0x21, 0x85, 0x03, 0xA1, 0x02, 0x09, 0x97, 0x15, 0x00, 0x25, 0x01, 0x75, 0x04, 0x95,
    0x01, 0x91, 0x02, 0x15, 0x00, 0x25, 0x00, 0x75, 0x04, 0x95, 0x01, 0x91, 0x03, 0x09, 0x70, 0x15,
    0x00, 0x25, 0x64, 0x75, 0x08, 0x95, 0x04, 0x91, 0x02, 0x09, 0x50, 0x66, 0x01, 0x10, 0x55, 0x0E,
    0x15, 0x00, 0x26, 0xFF, 0x00, 0x75, 0x08, 0x95, 0x01, 0x91, 0x02, 0x09, 0xA7, 0x15, 0x00, 0x26,
    0xFF, 0x00, 0x75, 0x08, 0x95, 0x01, 0x91, 0x02, 0x65, 0x00, 0x55, 0x00, 0x09, 0x7C, 0x15, 0x00,
    0x26, 0xFF, 0x00, 0x75, 0x08, 0x95, 0x01, 0x91, 0x02, 0xC0, 0xC0,
];

/// The Xbox Elite Series 2 controller's descriptor on Bluetooth (classic), firmware 4.x: report 1
/// with View as AC Back, the paddles and the profile, report 2 (the Xbox button), report 3
/// (rumble), report 4 (the battery), report 5 (a keyboard), and vendor feature reports.
#[rustfmt::skip]
const ELITE2_DESCRIPTOR: [u8; 1037] = [
    0x05, 0x01, 0x09, 0x05, 0xA1, 0x01, 0x85, 0x01, 0x09, 0x01, 0xA1, 0x00, 0x09, 0x30, 0x09, 0x31,
    0x15, 0x00, 0x27, 0xFF, 0xFF, 0x00, 0x00, 0x95, 0x02, 0x75, 0x10, 0x81, 0x02, 0xC0, 0x09, 0x01,
    0xA1, 0x00, 0x09, 0x32, 0x09, 0x35, 0x15, 0x00, 0x27, 0xFF, 0xFF, 0x00, 0x00, 0x95, 0x02, 0x75,
    0x10, 0x81, 0x02, 0xC0, 0x05, 0x02, 0x09, 0xC5, 0x15, 0x00, 0x26, 0xFF, 0x03, 0x95, 0x01, 0x75,
    0x0A, 0x81, 0x02, 0x15, 0x00, 0x25, 0x00, 0x75, 0x06, 0x95, 0x01, 0x81, 0x03, 0x05, 0x02, 0x09,
    0xC4, 0x15, 0x00, 0x26, 0xFF, 0x03, 0x95, 0x01, 0x75, 0x0A, 0x81, 0x02, 0x15, 0x00, 0x25, 0x00,
    0x75, 0x06, 0x95, 0x01, 0x81, 0x03, 0x05, 0x01, 0x09, 0x39, 0x15, 0x01, 0x25, 0x08, 0x35, 0x00,
    0x46, 0x3B, 0x01, 0x66, 0x14, 0x00, 0x75, 0x04, 0x95, 0x01, 0x81, 0x42, 0x75, 0x04, 0x95, 0x01,
    0x15, 0x00, 0x25, 0x00, 0x35, 0x00, 0x45, 0x00, 0x65, 0x00, 0x81, 0x03, 0x05, 0x09, 0x19, 0x01,
    0x29, 0x0F, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x0F, 0x81, 0x02, 0x15, 0x00, 0x25, 0x00,
    0x75, 0x01, 0x95, 0x01, 0x81, 0x03, 0x05, 0x0C, 0x0A, 0x24, 0x02, 0x15, 0x00, 0x25, 0x01, 0x95,
    0x01, 0x75, 0x01, 0x81, 0x02, 0x15, 0x00, 0x25, 0x00, 0x75, 0x07, 0x95, 0x01, 0x81, 0x03, 0x05,
    0x0C, 0x09, 0x01, 0xA1, 0x01, 0x0A, 0x81, 0x00, 0x15, 0x00, 0x26, 0xFF, 0x00, 0x95, 0x01, 0x75,
    0x04, 0x81, 0x02, 0x15, 0x00, 0x25, 0x00, 0x95, 0x01, 0x75, 0x04, 0x81, 0x03, 0x0A, 0x84, 0x00,
    0x15, 0x00, 0x26, 0xFF, 0x00, 0x95, 0x01, 0x75, 0x04, 0x81, 0x02, 0x15, 0x00, 0x25, 0x00, 0x95,
    0x01, 0x75, 0x04, 0x81, 0x03, 0x0A, 0x85, 0x00, 0x15, 0x00, 0x26, 0xFF, 0x00, 0x95, 0x01, 0x75,
    0x08, 0x81, 0x02, 0x0A, 0x99, 0x00, 0x15, 0x00, 0x26, 0xFF, 0x00, 0x95, 0x01, 0x75, 0x04, 0x81,
    0x02, 0x15, 0x00, 0x25, 0x00, 0x95, 0x01, 0x75, 0x04, 0x81, 0x03, 0x0A, 0x9E, 0x00, 0x15, 0x00,
    0x26, 0xFF, 0x00, 0x95, 0x01, 0x75, 0x08, 0x81, 0x02, 0x0A, 0xA1, 0x00, 0x15, 0x00, 0x26, 0xFF,
    0x00, 0x95, 0x01, 0x75, 0x08, 0x81, 0x02, 0x0A, 0xA2, 0x00, 0x15, 0x00, 0x26, 0xFF, 0x00, 0x95,
    0x01, 0x75, 0x08, 0x81, 0x02, 0x0A, 0xA3, 0x00, 0x15, 0x00, 0x26, 0xFF, 0x00, 0x95, 0x01, 0x75,
    0x08, 0x81, 0x02, 0x0A, 0xA4, 0x00, 0x15, 0x00, 0x26, 0xFF, 0x00, 0x95, 0x01, 0x75, 0x08, 0x81,
    0x02, 0x0A, 0xB9, 0x00, 0x15, 0x00, 0x26, 0xFF, 0x00, 0x95, 0x01, 0x75, 0x08, 0x81, 0x02, 0x0A,
    0xBA, 0x00, 0x15, 0x00, 0x26, 0xFF, 0x00, 0x95, 0x01, 0x75, 0x08, 0x81, 0x02, 0x0A, 0xBB, 0x00,
    0x15, 0x00, 0x26, 0xFF, 0x00, 0x95, 0x01, 0x75, 0x08, 0x81, 0x02, 0x0A, 0xBE, 0x00, 0x15, 0x00,
    0x26, 0xFF, 0x00, 0x95, 0x01, 0x75, 0x08, 0x81, 0x02, 0x0A, 0xC0, 0x00, 0x15, 0x00, 0x26, 0xFF,
    0x00, 0x95, 0x01, 0x75, 0x08, 0x81, 0x02, 0x0A, 0xC1, 0x00, 0x15, 0x00, 0x26, 0xFF, 0x00, 0x95,
    0x01, 0x75, 0x08, 0x81, 0x02, 0x0A, 0xC2, 0x00, 0x15, 0x00, 0x26, 0xFF, 0x00, 0x95, 0x01, 0x75,
    0x08, 0x81, 0x02, 0x0A, 0xC3, 0x00, 0x15, 0x00, 0x26, 0xFF, 0x00, 0x95, 0x01, 0x75, 0x08, 0x81,
    0x02, 0x0A, 0xC4, 0x00, 0x15, 0x00, 0x26, 0xFF, 0x00, 0x95, 0x01, 0x75, 0x08, 0x81, 0x02, 0x0A,
    0xC5, 0x00, 0x15, 0x00, 0x26, 0xFF, 0x00, 0x95, 0x01, 0x75, 0x08, 0x81, 0x02, 0x0A, 0xC6, 0x00,
    0x15, 0x00, 0x26, 0xFF, 0x00, 0x95, 0x01, 0x75, 0x08, 0x81, 0x02, 0x0A, 0xC7, 0x00, 0x15, 0x00,
    0x26, 0xFF, 0x00, 0x95, 0x01, 0x75, 0x08, 0x81, 0x02, 0x0A, 0xC8, 0x00, 0x15, 0x00, 0x26, 0xFF,
    0x00, 0x95, 0x01, 0x75, 0x08, 0x81, 0x02, 0xC0, 0x05, 0x0C, 0x09, 0x01, 0x85, 0x02, 0xA1, 0x01,
    0x05, 0x0C, 0x0A, 0x23, 0x02, 0x15, 0x00, 0x25, 0x01, 0x95, 0x01, 0x75, 0x01, 0x81, 0x02, 0x15,
    0x00, 0x25, 0x00, 0x75, 0x07, 0x95, 0x01, 0x81, 0x03, 0xC0, 0x05, 0x0F, 0x09, 0x21, 0x85, 0x03,
    0xA1, 0x02, 0x09, 0x97, 0x15, 0x00, 0x25, 0x01, 0x75, 0x04, 0x95, 0x01, 0x91, 0x02, 0x15, 0x00,
    0x25, 0x00, 0x75, 0x04, 0x95, 0x01, 0x91, 0x03, 0x09, 0x70, 0x15, 0x00, 0x25, 0x64, 0x75, 0x08,
    0x95, 0x04, 0x91, 0x02, 0x09, 0x50, 0x66, 0x01, 0x10, 0x55, 0x0E, 0x15, 0x00, 0x26, 0xFF, 0x00,
    0x75, 0x08, 0x95, 0x01, 0x91, 0x02, 0x09, 0xA7, 0x15, 0x00, 0x26, 0xFF, 0x00, 0x75, 0x08, 0x95,
    0x01, 0x91, 0x02, 0x65, 0x00, 0x55, 0x00, 0x09, 0x7C, 0x15, 0x00, 0x26, 0xFF, 0x00, 0x75, 0x08,
    0x95, 0x01, 0x91, 0x02, 0xC0, 0x05, 0x06, 0x09, 0x20, 0x85, 0x04, 0x15, 0x00, 0x26, 0xFF, 0x00,
    0x75, 0x08, 0x95, 0x01, 0x81, 0x02, 0x06, 0x00, 0xFF, 0x09, 0x01, 0xA1, 0x02, 0x85, 0x06, 0x09,
    0x01, 0x15, 0x00, 0x25, 0x64, 0x75, 0x08, 0x95, 0x01, 0xB1, 0x02, 0x09, 0x02, 0x15, 0x00, 0x25,
    0x64, 0x75, 0x08, 0x95, 0x01, 0xB1, 0x02, 0x09, 0x03, 0x15, 0x00, 0x26, 0xFF, 0x00, 0x75, 0x08,
    0x95, 0x01, 0xB1, 0x02, 0x09, 0x04, 0x26, 0xFF, 0x00, 0x75, 0x08, 0x95, 0x3C, 0xB2, 0x02, 0x01,
    0xC0, 0x06, 0x00, 0xFF, 0x09, 0x02, 0xA1, 0x02, 0x85, 0x07, 0x09, 0x05, 0x15, 0x00, 0x25, 0x64,
    0x75, 0x08, 0x95, 0x01, 0xB1, 0x02, 0x09, 0x06, 0x15, 0x00, 0x25, 0x64, 0x75, 0x08, 0x95, 0x01,
    0xB1, 0x02, 0x09, 0x07, 0x15, 0x00, 0x25, 0x64, 0x75, 0x08, 0x95, 0x01, 0xB1, 0x02, 0xC0, 0x06,
    0x00, 0xFF, 0x09, 0x03, 0xA1, 0x02, 0x85, 0x08, 0x09, 0x08, 0x15, 0x00, 0x25, 0x64, 0x75, 0x08,
    0x95, 0x01, 0xB1, 0x02, 0x09, 0x09, 0x15, 0x00, 0x25, 0x64, 0x75, 0x08, 0x95, 0x01, 0xB1, 0x02,
    0x09, 0x0A, 0x15, 0x00, 0x26, 0xFF, 0x00, 0x75, 0x08, 0x95, 0x01, 0xB1, 0x02, 0xC0, 0x06, 0x00,
    0xFF, 0x09, 0x04, 0xA1, 0x01, 0x85, 0x09, 0x09, 0x0B, 0x15, 0x00, 0x25, 0x64, 0x75, 0x08, 0x95,
    0x01, 0xB1, 0x02, 0x09, 0x0C, 0x15, 0x00, 0x25, 0x64, 0x75, 0x08, 0x95, 0x01, 0xB1, 0x02, 0x09,
    0x0D, 0x15, 0x00, 0x25, 0x64, 0x75, 0x08, 0x95, 0x01, 0xB1, 0x02, 0x09, 0x0E, 0x15, 0x00, 0x26,
    0xFF, 0x00, 0x75, 0x08, 0x95, 0x01, 0xB1, 0x02, 0x09, 0x0F, 0x26, 0xFF, 0x00, 0x75, 0x08, 0x95,
    0x3C, 0xB2, 0x02, 0x01, 0xC0, 0x06, 0x00, 0xFF, 0x09, 0x05, 0xA1, 0x01, 0x85, 0x0A, 0x09, 0x10,
    0x15, 0x00, 0x27, 0xFF, 0xFF, 0xFF, 0x7F, 0x75, 0x20, 0x95, 0x01, 0x81, 0x02, 0x09, 0x11, 0x15,
    0x00, 0x27, 0xFF, 0xFF, 0xFF, 0x7F, 0x75, 0x20, 0x95, 0x01, 0x81, 0x02, 0x09, 0x12, 0x15, 0x00,
    0x26, 0xFF, 0x00, 0x75, 0x08, 0x95, 0x02, 0x81, 0x02, 0x09, 0x13, 0x15, 0x00, 0x26, 0xFF, 0x00,
    0x75, 0x08, 0x95, 0x01, 0x81, 0x02, 0xC0, 0x06, 0x00, 0xFF, 0x09, 0x06, 0xA1, 0x02, 0x85, 0x0B,
    0x09, 0x14, 0x15, 0x00, 0x25, 0x64, 0x75, 0x08, 0x95, 0x01, 0xB1, 0x02, 0xC0, 0xC0, 0x05, 0x01,
    0x09, 0x06, 0xA1, 0x01, 0x85, 0x05, 0x05, 0x07, 0x19, 0xE0, 0x29, 0xE7, 0x15, 0x00, 0x25, 0x01,
    0x75, 0x01, 0x95, 0x08, 0x81, 0x02, 0x95, 0x01, 0x75, 0x08, 0x81, 0x03, 0x95, 0x06, 0x75, 0x08,
    0x15, 0x00, 0x25, 0x65, 0x05, 0x07, 0x19, 0x00, 0x29, 0x65, 0x81, 0x00, 0xC0,
];
#[cfg(test)]
mod tests {
    use super::*;
    use agent_hardware_core::{InputEvent, Stick, Trigger};

    fn pad(model: GamepadModel) -> (Arc<XboxBluetoothPad>, State) {
        let state = State::gamepad(model, false).unwrap();
        let identity = Identity {
            vendor_id: 0x045e,
            product_id: 0x0b13,
            bcd_device: 0x0100,
            manufacturer: "agent-hardware".into(),
            product: "Xbox".into(),
            serial: "AH-xb".into(),
        };
        (
            XboxBluetoothPad::new(model, identity, &state).unwrap(),
            state,
        )
    }

    fn next(p: &XboxBluetoothPad) -> Vec<u8> {
        p.shell.poll_in(1, 64).expect("a report")
    }

    #[test]
    fn the_descriptors_are_the_pads_and_declare_the_reports_sdl_reads() {
        assert_eq!(
            (SERIES_DESCRIPTOR.len(), ELITE2_DESCRIPTOR.len()),
            (283, 1037)
        );
        for (d, input) in [
            (&SERIES_DESCRIPTOR[..], SERIES_INPUT_LEN),
            (&ELITE2_DESCRIPTOR[..], ELITE2_INPUT_LEN),
        ] {
            let bits = crate::hid::tests::report_bits(d);
            assert_eq!(bits[&(0x80, INPUT_REPORT)], (input as u32 - 1) * 8);
            assert_eq!(bits[&(0x90, RUMBLE_REPORT)], (RUMBLE_LEN as u32 - 1) * 8);
        }
        assert_eq!(
            crate::hid::tests::report_bits(&ELITE2_DESCRIPTOR)[&(0x80, GUIDE_REPORT)],
            8,
            "one byte, AC Home in bit 0"
        );
    }

    #[test]
    fn at_rest_the_sticks_are_centred_and_the_hat_released() {
        let (p, _) = pad(GamepadModel::XboxSeries);
        let r = next(&p);
        assert_eq!(r.len(), SERIES_INPUT_LEN);
        assert_eq!(
            r[..13],
            [1, 0x00, 0x80, 0x00, 0x80, 0x00, 0x80, 0x00, 0x80, 0, 0, 0, 0]
        );
        assert_eq!(r[13..], [0, 0, 0, 0]);
        assert_eq!(p.identity().bcd_device, SERIES_VERSION);
    }

    #[test]
    fn a_series_report_carries_every_control() {
        let (p, mut s) = pad(GamepadModel::XboxSeries);
        next(&p);
        for e in [
            InputEvent::PadButton {
                button: GamepadButton::A,
                down: true,
            },
            InputEvent::PadButton {
                button: GamepadButton::Y,
                down: true,
            },
            InputEvent::PadButton {
                button: GamepadButton::RightBumper,
                down: true,
            },
            InputEvent::PadButton {
                button: GamepadButton::Back,
                down: true,
            },
            InputEvent::PadButton {
                button: GamepadButton::Guide,
                down: true,
            },
            InputEvent::PadButton {
                button: GamepadButton::RightStick,
                down: true,
            },
            InputEvent::PadButton {
                button: GamepadButton::Share,
                down: true,
            },
            InputEvent::PadButton {
                button: GamepadButton::DpadDown,
                down: true,
            },
            InputEvent::PadButton {
                button: GamepadButton::DpadLeft,
                down: true,
            },
            InputEvent::Stick {
                stick: Stick::Left,
                x: 1.0,
                y: 1.0,
            },
            InputEvent::Stick {
                stick: Stick::Right,
                x: -1.0,
                y: -1.0,
            },
            InputEvent::Trigger {
                trigger: Trigger::Left,
                value: 1.0,
            },
            InputEvent::Trigger {
                trigger: Trigger::Right,
                value: 0.5,
            },
        ] {
            s.apply(&e).unwrap();
        }
        p.push(&s);
        let r = next(&p);
        let word = |i: usize| u16::from_le_bytes([r[i], r[i + 1]]);
        assert_eq!(
            (word(1), word(3), word(5), word(7)),
            (65535, 0, 0, 65535),
            "left stick right and up, right stick left and down: +y down"
        );
        assert_eq!((word(9), word(11)), (1023, 512));
        assert_eq!(r[13], 6, "down-left");
        // A (bit 0), Y (4), RB (7); View (10), Xbox (12), right stick (14).
        assert_eq!(
            u16::from_le_bytes([r[14], r[15]]),
            0x0001 | 0x0010 | 0x0080 | 0x0400 | 0x1000 | 0x4000
        );
        assert_eq!(r[16], 1, "share");
    }

    #[test]
    fn sdl_reads_the_series_report_as_these_buttons() {
        // HIDAPI_DriverXboxOneBluetooth_HandleButtons' bits, report ID at 0.
        let (p, mut s) = pad(GamepadModel::XboxSeries);
        next(&p);
        for (button, byte, bit) in [
            (GamepadButton::A, 14, 0x01),
            (GamepadButton::B, 14, 0x02),
            (GamepadButton::X, 14, 0x08),
            (GamepadButton::Y, 14, 0x10),
            (GamepadButton::LeftBumper, 14, 0x40),
            (GamepadButton::RightBumper, 14, 0x80),
            (GamepadButton::Back, 15, 0x04),
            (GamepadButton::Start, 15, 0x08),
            (GamepadButton::Guide, 15, 0x10),
            (GamepadButton::LeftStick, 15, 0x20),
            (GamepadButton::RightStick, 15, 0x40),
            (GamepadButton::Share, 16, 0x01),
        ] {
            s.apply(&InputEvent::PadButton { button, down: true })
                .unwrap();
            p.push(&s);
            let r = next(&p);
            assert_eq!(r[byte], bit, "{button:?}");
            assert_eq!(
                r[14..17].iter().map(|b| b.count_ones()).sum::<u32>(),
                1,
                "{button:?} alone"
            );
            s.apply(&InputEvent::PadButton {
                button,
                down: false,
            })
            .unwrap();
        }
    }

    #[test]
    fn an_elite_2_reports_paddles_where_macos_and_sdl_read_them() {
        let (p, mut s) = pad(GamepadModel::XboxElite2);
        assert_eq!(next(&p).len(), ELITE2_INPUT_LEN);
        for (button, bit) in [
            (GamepadButton::Paddle1, 0x01),
            (GamepadButton::Paddle2, 0x02),
            (GamepadButton::Paddle3, 0x04),
            (GamepadButton::Paddle4, 0x08),
        ] {
            s.apply(&InputEvent::PadButton { button, down: true })
                .unwrap();
            p.push(&s);
            let r = next(&p);
            assert_eq!(
                (r[17], r[19]),
                (bit, 0),
                "{button:?}, in profile 0, which passes the paddles on"
            );
            s.apply(&InputEvent::PadButton {
                button,
                down: false,
            })
            .unwrap();
        }
        // View is AC Back in byte 16, not button 11.
        s.apply(&InputEvent::PadButton {
            button: GamepadButton::Back,
            down: true,
        })
        .unwrap();
        p.push(&s);
        let r = next(&p);
        assert_eq!((r[14], r[15], r[16]), (0, 0, 1));
        s.apply(&InputEvent::PadButton {
            button: GamepadButton::Back,
            down: false,
        })
        .unwrap();
    }

    #[test]
    fn an_elite_2_sends_its_xbox_button_in_a_report_of_its_own() {
        let (p, mut s) = pad(GamepadModel::XboxElite2);
        next(&p);
        s.apply(&InputEvent::PadButton {
            button: GamepadButton::Guide,
            down: true,
        })
        .unwrap();
        p.push(&s);
        assert_eq!(next(&p), [GUIDE_REPORT, 1]);
        assert_eq!(next(&p)[15], 0, "not in report 1");
        // Another change sends no report 2 while the button stays down.
        s.apply(&InputEvent::PadButton {
            button: GamepadButton::A,
            down: true,
        })
        .unwrap();
        p.push(&s);
        assert_eq!(next(&p)[0], INPUT_REPORT);
        s.apply(&InputEvent::PadButton {
            button: GamepadButton::Guide,
            down: false,
        })
        .unwrap();
        p.push(&s);
        assert_eq!(next(&p), [GUIDE_REPORT, 0]);
    }

    #[test]
    fn rumble_drives_the_motors_it_enables() {
        let (p, _) = pad(GamepadModel::XboxSeries);
        assert!(p.observed()["rumble"].is_null());
        // SDL's packet: all four motors, left trigger 10, right trigger 20, grips 100 and 50.
        let set = |data: &[u8]| {
            p.control(
                Setup {
                    request_type: 0x21,
                    request: 0x09,
                    value: 0x0200 | u16::from(RUMBLE_REPORT),
                    index: 0,
                    length: data.len() as u16,
                },
                data,
            )
        };
        assert!(matches!(
            set(&[0x03, 0x0F, 10, 20, 100, 50, 0xFF, 0x00, 0xEB]),
            ControlReply::Ack
        ));
        assert_eq!(
            p.observed()["rumble"],
            json!({ "left": 1.0, "right": 0.5, "left_trigger": 0.1, "right_trigger": 0.2 })
        );
        // Linux's hid-microsoft enables the grips only.
        assert!(p.bulk_out(2, &[0x03, 0x03, 10, 20, 30, 40, 0xFF, 0x00, 0xEB]));
        assert_eq!(
            p.observed()["rumble"],
            json!({ "left": 0.3, "right": 0.4, "left_trigger": 0.0, "right_trigger": 0.0 })
        );
    }

    #[test]
    fn only_the_newer_xbox_pads_have_a_bluetooth_form() {
        for model in GamepadModel::ALL {
            let identity = Identity {
                vendor_id: 0,
                product_id: 0,
                bcd_device: 0,
                manufacturer: String::new(),
                product: String::new(),
                serial: String::new(),
            };
            let Ok(rest) = State::gamepad(*model, false) else {
                continue;
            };
            assert_eq!(
                XboxBluetoothPad::new(*model, identity, &rest).is_some(),
                ids(*model).is_some(),
                "{model:?}"
            );
        }
        assert_eq!(ids(GamepadModel::XboxSeries), Some((0x045e, 0x0b13)));
        assert_eq!(ids(GamepadModel::XboxElite2), Some((0x045e, 0x0b05)));
    }
}
