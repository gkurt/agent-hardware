//! An Xbox 360 wired controller: the gamepad XInput reads on Windows, and that Linux's xpad
//! drives. It is no HID device: Microsoft's vendor class (interface 0xFF, subclass 0x5D,
//! protocol 0x01) with its own 20-byte input report and rumble and LED commands on an
//! interrupt OUT endpoint. The layout is the controller's, as Linux's xpad
//! (`drivers/input/joystick/xpad.c`, `xpad360_process_packet`, `xpad_play_effect`,
//! `xpad_send_led_command`) and the free360 documentation describe it.
//!
//! Windows binds its XInput driver (xusb22.sys) to Microsoft's own ids, or to any device
//! whose Microsoft OS 1.0 descriptor names the compatible id `XUSB10`, which is how
//! third-party pads with their own vendor ids get XInput. Linux's xpad matches the
//! interface class for the vendors it lists, pid.codes' 0x1209 among them.

use crate::descriptors::{self, Identity};
use crate::pad::Controller;
use crate::server::{standard, ControlReply, Function, Setup};
use agent_hardware_core::{GamepadButton, State};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;

const EP_IN: u8 = 1;
const EP_OUT: u8 = 1;
pub const REPORT_LEN: usize = 20;

/// Microsoft OS 1.0 descriptors ("Microsoft OS Descriptors", OS_Desc_Intro and
/// OS_Desc_CompatID): the string at index 0xEE names the vendor request that returns the
/// extended compat id descriptor.
const MS_OS_STRING_INDEX: u8 = 0xEE;
const MS_VENDOR_CODE: u8 = 0x90;
const MS_EXTENDED_COMPAT_ID: u16 = 0x0004;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct XboxView {
    pub configured: bool,
    pub reports_delivered: u64,
    /// The rumble motors as the host last set them: the big low-frequency one on the left,
    /// the small high-frequency one on the right, 0 to 255.
    pub rumble: Option<[u8; 2]>,
    /// The ring of lights' last pattern (0 off, 2-5 a quadrant flashing then on, 6-9 a
    /// quadrant on: players 1 to 4).
    pub led: Option<u8>,
}

pub struct XboxPad {
    identity: Identity,
    device_descriptor: Vec<u8>,
    configuration: Vec<u8>,
    inner: Mutex<Inner>,
    ready: Notify,
}

struct Inner {
    view: XboxView,
    queue: VecDeque<Vec<u8>>,
}

const MAX_QUEUED: usize = 4096;

impl XboxPad {
    pub fn new(identity: Identity) -> Arc<XboxPad> {
        Arc::new(XboxPad {
            // Class 0xFF throughout, release 1.14, 8-byte control packets, as the controller.
            device_descriptor: {
                let mut d = descriptors::device(&identity, 8, 0xFF, 0xFF, 0xFF);
                d[12..14].copy_from_slice(&0x0114u16.to_le_bytes());
                d
            },
            configuration: configuration(),
            identity,
            inner: Mutex::new(Inner { view: XboxView::default(), queue: VecDeque::new() }),
            ready: Notify::new(),
        })
    }

    pub fn identity(&self) -> &Identity {
        &self.identity
    }

    pub fn view(&self) -> XboxView {
        self.lock().view
    }

    /// Queue the report for `state`, a gamepad's.
    pub fn push(&self, state: &State) {
        let mut inner = self.lock();
        if inner.queue.len() >= MAX_QUEUED {
            inner.queue.pop_front();
        }
        inner.queue.push_back(report(state));
        drop(inner);
        self.ready.notify_one();
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Configuration 1: the controller's interface 0, its vendor descriptor, and the two
/// interrupt endpoints, as a wired controller reports them (the headset and security
/// interfaces after it are left out; XInput and xpad use interface 0 alone).
fn configuration() -> Vec<u8> {
    let mut body = vec![9, descriptors::DT_INTERFACE, 0, 0, 2, 0xFF, 0x5D, 0x01, 0];
    // The controller's undocumented class descriptor (type 0x21), copied byte for byte:
    // it names the endpoints and their report sizes.
    body.extend_from_slice(&[0x11, 0x21, 0x00, 0x01, 0x01, 0x25, 0x80 | EP_IN, 0x14, 0x00, 0x00, 0x00, 0x00, 0x13, EP_OUT, 0x08, 0x00, 0x00]);
    body.extend_from_slice(&[7, descriptors::DT_ENDPOINT, 0x80 | EP_IN, 0x03, 32, 0, 4]);
    body.extend_from_slice(&[7, descriptors::DT_ENDPOINT, EP_OUT, 0x03, 32, 0, 8]);
    let total = (9 + body.len()) as u16;
    let mut d = vec![9, descriptors::DT_CONFIGURATION];
    d.extend_from_slice(&total.to_le_bytes());
    // Bus powered, remote wakeup, 500 mA, as the controller asks for its rumble motors.
    d.extend_from_slice(&[1, 1, 0, 0xA0, 250]);
    d.extend_from_slice(&body);
    d
}

/// The input report: type 0x00, length 0x14, buttons (two bytes), triggers (0-255), then
/// the sticks as signed 16-bit x, y with +y up, and six unused bytes.
pub fn report(state: &State) -> Vec<u8> {
    let mut r = vec![0u8; REPORT_LEN];
    r[1] = REPORT_LEN as u8;
    let State::Gamepad { held, left_stick, right_stick, left_trigger, right_trigger, .. } = state else {
        return r;
    };
    let mut buttons = 0u16;
    for &b in held {
        buttons |= match b {
            GamepadButton::DpadUp => 0x0001,
            GamepadButton::DpadDown => 0x0002,
            GamepadButton::DpadLeft => 0x0004,
            GamepadButton::DpadRight => 0x0008,
            GamepadButton::Start => 0x0010,
            GamepadButton::Back => 0x0020,
            GamepadButton::LeftStick => 0x0040,
            GamepadButton::RightStick => 0x0080,
            GamepadButton::LeftBumper => 0x0100,
            GamepadButton::RightBumper => 0x0200,
            GamepadButton::Guide => 0x0400,
            GamepadButton::A => 0x1000,
            GamepadButton::B => 0x2000,
            GamepadButton::X => 0x4000,
            GamepadButton::Y => 0x8000,
            // Not on a 360 pad: core refuses them for this model.
            GamepadButton::Share | GamepadButton::MicMute | GamepadButton::Touchpad | GamepadButton::Paddle1 | GamepadButton::Paddle2 | GamepadButton::Paddle3 | GamepadButton::Paddle4 => 0,
        };
    }
    r[2..4].copy_from_slice(&buttons.to_le_bytes());
    r[4] = (left_trigger.clamp(0.0, 1.0) * 255.0).round() as u8;
    r[5] = (right_trigger.clamp(0.0, 1.0) * 255.0).round() as u8;
    for (i, v) in [left_stick[0], left_stick[1], right_stick[0], right_stick[1]].iter().enumerate() {
        let raw = (v.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        r[6 + i * 2..8 + i * 2].copy_from_slice(&raw.to_le_bytes());
    }
    r
}

/// String 0xEE: "MSFT100", then the vendor request code for the OS feature descriptors.
fn ms_os_string() -> Vec<u8> {
    let mut d = vec![18, descriptors::DT_STRING];
    for c in "MSFT100".encode_utf16() {
        d.extend_from_slice(&c.to_le_bytes());
    }
    d.extend_from_slice(&[MS_VENDOR_CODE, 0]);
    d
}

/// The extended compat id descriptor: a 16-byte header and one function section giving
/// interface 0 the compatible id XUSB10.
fn compat_id() -> Vec<u8> {
    let mut d = Vec::with_capacity(40);
    d.extend_from_slice(&40u32.to_le_bytes());
    d.extend_from_slice(&0x0100u16.to_le_bytes());
    d.extend_from_slice(&MS_EXTENDED_COMPAT_ID.to_le_bytes());
    d.push(1);
    d.extend_from_slice(&[0; 7]);
    d.extend_from_slice(&[0, 1]);
    d.extend_from_slice(b"XUSB10\0\0");
    d.extend_from_slice(&[0; 8]);
    d.extend_from_slice(&[0; 6]);
    d
}

impl Controller for XboxPad {
    fn identity(&self) -> &Identity {
        &self.identity
    }

    fn configured(&self) -> bool {
        self.view().configured
    }

    fn push(&self, state: &State) {
        XboxPad::push(self, state);
    }

    fn observed(&self) -> Value {
        let v = self.view();
        json!({
            "configured": v.configured,
            "reports_delivered": v.reports_delivered,
            // 0 to 1, the scale `trigger` takes.
            "rumble": v.rumble.map(|[big, small]| json!({ "left": f64::from(big) / 255.0, "right": f64::from(small) / 255.0 })),
            "led": v.led,
        })
    }

    fn protocol(&self) -> &'static str {
        "xinput"
    }

    fn function(self: std::sync::Arc<Self>) -> std::sync::Arc<dyn Function> {
        self
    }
}

impl Function for XboxPad {
    fn control(&self, setup: Setup, _data: &[u8]) -> ControlReply {
        const GET_DESCRIPTOR: u8 = 0x06;
        const SET_CONFIGURATION: u8 = 0x09;
        match (setup.kind(), setup.recipient(), setup.request) {
            (0, 0, SET_CONFIGURATION) => {
                self.lock().view.configured = setup.value == 1;
                ControlReply::Ack
            }
            (0, 0, GET_DESCRIPTOR) if setup.value == (u16::from(descriptors::DT_STRING) << 8) | u16::from(MS_OS_STRING_INDEX) => {
                ControlReply::Data(ms_os_string())
            }
            // Asked of the device or of the interface, as hosts differ.
            (2, 0 | 1, MS_VENDOR_CODE) if setup.index == MS_EXTENDED_COMPAT_ID => ControlReply::Data(compat_id()),
            _ => standard(setup, &self.identity, &self.device_descriptor, &self.configuration).unwrap_or(ControlReply::Stall),
        }
    }

    fn poll_in(&self, ep: u32, max_len: usize) -> Option<Vec<u8>> {
        if ep != EP_IN as u32 {
            return None;
        }
        let mut inner = self.lock();
        let mut r = inner.queue.pop_front()?;
        inner.view.reports_delivered += 1;
        r.truncate(max_len);
        Some(r)
    }

    fn unpoll_in(&self, ep: u32, report: Vec<u8>) {
        if ep != EP_IN as u32 {
            return;
        }
        let mut inner = self.lock();
        inner.queue.push_front(report);
        inner.view.reports_delivered -= 1;
    }

    fn has_in(&self, ep: u32) -> bool {
        ep == EP_IN as u32
    }

    fn ready(&self) -> &Notify {
        &self.ready
    }

    fn has_out(&self, ep: u32) -> bool {
        ep == EP_OUT as u32
    }

    /// Rumble `00 08 00 <big> <small> 00 00 00`; LED `01 03 <pattern>`. Others are taken
    /// and ignored, as the controller does.
    fn bulk_out(&self, _ep: u32, data: &[u8]) -> bool {
        let mut inner = self.lock();
        match data {
            [0x00, 0x08, _, big, small, ..] => inner.view.rumble = Some([*big, *small]),
            [0x01, 0x03, pattern, ..] => inner.view.led = Some(*pattern),
            _ => {}
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_hardware_core::DeviceKind;

    fn pad() -> Arc<XboxPad> {
        XboxPad::new(Identity {
            vendor_id: 0x1209,
            product_id: 0x0010,
            bcd_device: 0x0114,
            manufacturer: "agent-hardware".into(),
            product: "Xbox 360 Controller".into(),
            serial: "AH-x".into(),
        })
    }

    fn setup(request_type: u8, request: u8, value: u16, index: u16) -> Setup {
        Setup { request_type, request, value, index, length: 255 }
    }

    #[test]
    fn descriptors_are_the_controllers() {
        let p = pad();
        let ControlReply::Data(d) = p.control(setup(0x80, 0x06, 0x0100, 0), &[]) else { panic!() };
        assert_eq!((&d[4..7], d[7], u16::from_le_bytes([d[12], d[13]])), (&[0xFF, 0xFF, 0xFF][..], 8, 0x0114));
        let ControlReply::Data(c) = p.control(setup(0x80, 0x06, 0x0200, 0), &[]) else { panic!() };
        assert_eq!(u16::from_le_bytes([c[2], c[3]]) as usize, c.len());
        assert_eq!(&c[9..18], &[9, 4, 0, 0, 2, 0xFF, 0x5D, 0x01, 0], "interface 0: the 360's class");
        assert_eq!(&c[35..42], &[7, 5, 0x81, 3, 32, 0, 4]);
        assert_eq!(&c[42..49], &[7, 5, 0x01, 3, 32, 0, 8]);
    }

    #[test]
    fn windows_finds_xusb10() {
        let p = pad();
        let ControlReply::Data(s) = p.control(setup(0x80, 0x06, 0x03EE, 0), &[]) else { panic!() };
        assert_eq!((s.len(), s[0], s[16]), (18, 18, MS_VENDOR_CODE));
        assert_eq!(String::from_utf16_lossy(&s[2..16].chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>()), "MSFT100");
        let ControlReply::Data(c) = p.control(setup(0xC0, MS_VENDOR_CODE, 0, 4), &[]) else { panic!() };
        assert_eq!((c.len(), &c[18..24]), (40, &b"XUSB10"[..]));
    }

    #[test]
    fn reports_and_commands() {
        let mut state = State::new(DeviceKind::Gamepad);
        if let State::Gamepad { held, left_stick, right_trigger, .. } = &mut state {
            held.insert(GamepadButton::A);
            held.insert(GamepadButton::DpadLeft);
            *left_stick = [1.0, -0.5];
            *right_trigger = 1.0;
        }
        let r = report(&state);
        assert_eq!((r.len(), r[0], r[1]), (20, 0, 20));
        assert_eq!(u16::from_le_bytes([r[2], r[3]]), 0x1004);
        assert_eq!((r[4], r[5]), (0, 255));
        assert_eq!((i16::from_le_bytes([r[6], r[7]]), i16::from_le_bytes([r[8], r[9]])), (32767, -16384));
        let p = pad();
        assert!(p.bulk_out(1, &[0x00, 0x08, 0x00, 200, 40, 0, 0, 0]));
        assert!(p.bulk_out(1, &[0x01, 0x03, 0x06]));
        assert_eq!((p.view().rumble, p.view().led), (Some([200, 40]), Some(6)));
    }
}
