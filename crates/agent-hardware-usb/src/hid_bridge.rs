//! A HID class function served without USB: for OS interfaces that take HID reports
//! directly (macOS's `IOHIDUserDevice`), the same [`Function`] a USB transport serves, driven
//! as a USB host would drive it.
//!
//! [`HidBridge::new`] enumerates the function as a host does (USB 2.0 ch. 9): it reads the
//! configuration descriptor for the HID interface and its interrupt endpoints, selects the
//! configuration, and reads the report descriptor (HID 1.11 §7.1.1). After that, reports go
//! the ways they would over USB: input reports from the interrupt IN endpoint, output reports
//! to the interrupt OUT endpoint where there is one (a security key's CTAPHID packets) and
//! otherwise in SET_REPORT (a keyboard's LEDs), feature reports in SET_REPORT and GET_REPORT
//! (HID 1.11 §7.2). So a device behaves the same whichever carries it.

use crate::descriptors::{DT_CONFIGURATION, DT_ENDPOINT, DT_HID_REPORT, DT_INTERFACE};
use crate::server::{ControlReply, Function, Setup};
use std::sync::Arc;
use tokio::sync::Notify;

/// The HID interface class (HID 1.11 §4.1).
const CLASS_HID: u8 = 0x03;
/// Standard requests (USB 2.0 table 9-4).
const GET_DESCRIPTOR: u8 = 0x06;
const SET_CONFIGURATION: u8 = 0x09;
/// HID class requests (HID 1.11 §7.2).
const GET_REPORT: u8 = 0x01;
const SET_REPORT: u8 = 0x09;
/// A report is read whole: no report here comes near this, and a function hands a report
/// larger than the length asked for in parts, as packets.
const MAX_REPORT: usize = 4096;

/// A report's type, numbered as in HID 1.11 §7.2.1 (GET_REPORT's wValue high byte).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportType {
    Input = 1,
    Output = 2,
    Feature = 3,
}

pub struct HidBridge {
    function: Arc<dyn Function>,
    interface: u16,
    report_descriptor: Vec<u8>,
    /// Interrupt IN endpoint numbers.
    inputs: Vec<u32>,
    /// The interrupt OUT endpoint's number, where the interface has one.
    output: Option<u32>,
}

impl HidBridge {
    /// Enumerate `function`: an error when it has no HID interface, or answers a standard
    /// request wrongly.
    pub fn new(function: Arc<dyn Function>) -> Result<HidBridge, String> {
        let head = descriptor(&*function, DT_CONFIGURATION, 0, 0, 9)?;
        if head.len() < 9 {
            return Err("a configuration descriptor shorter than 9 bytes".into());
        }
        let total = u16::from_le_bytes([head[2], head[3]]);
        let configuration = descriptor(&*function, DT_CONFIGURATION, 0, 0, total)?;
        let (interface, inputs, output) =
            hid_interface(&configuration).ok_or("the device has no HID interface")?;
        let value = head[5] as u16;
        match function.control(
            Setup {
                request_type: 0x00,
                request: SET_CONFIGURATION,
                value,
                index: 0,
                length: 0,
            },
            &[],
        ) {
            ControlReply::Ack => {}
            other => return Err(format!("SET_CONFIGURATION({value}) was answered {other:?}")),
        }
        // A standard request to the interface (bmRequestType 0x81), HID 1.11 §7.1.1.
        let report_descriptor = match function.control(
            Setup {
                request_type: 0x81,
                request: GET_DESCRIPTOR,
                value: (DT_HID_REPORT as u16) << 8,
                index: interface,
                length: u16::MAX,
            },
            &[],
        ) {
            ControlReply::Data(d) if !d.is_empty() => d,
            other => return Err(format!("GET_DESCRIPTOR(report) was answered {other:?}")),
        };
        Ok(HidBridge {
            function,
            interface,
            report_descriptor,
            inputs,
            output,
        })
    }

    pub fn report_descriptor(&self) -> &[u8] {
        &self.report_descriptor
    }

    /// Signalled whenever [`HidBridge::take_input`] may have reports.
    pub fn ready(&self) -> &Notify {
        self.function.ready()
    }

    /// How often the function wants [`HidBridge::tick`]: a device that sends reports on a
    /// timer of its own (a Switch Pro's stream), which a USB server ticks between transfers.
    pub fn tick_interval(&self) -> Option<std::time::Duration> {
        self.function.tick_interval()
    }

    /// Let the function do its timed work, as a USB server does every [`HidBridge::tick_interval`].
    pub fn tick(&self) {
        self.function.tick();
    }

    /// Every input report waiting, oldest first, each whole (with its report ID, where the
    /// descriptor numbers reports).
    pub fn take_input(&self) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        for &ep in &self.inputs {
            while let Some(report) = self.function.poll_in(ep, MAX_REPORT) {
                out.push(report);
            }
        }
        out
    }

    /// Deliver a report from the host. `report` is as USB carries it: led by its ID where
    /// the descriptor numbers reports. Whether the device took it.
    pub fn set_report(&self, kind: ReportType, id: u8, report: &[u8]) -> bool {
        if let (ReportType::Output, Some(ep)) = (kind, self.output) {
            return self.function.bulk_out(ep, report);
        }
        let setup = Setup {
            request_type: 0x21,
            request: SET_REPORT,
            value: (kind as u16) << 8 | id as u16,
            index: self.interface,
            length: report.len() as u16,
        };
        matches!(
            self.function.control(setup, report),
            ControlReply::Ack | ControlReply::Data(_)
        )
    }

    /// Ask the device for a report, of up to `max` bytes; `None` when it has no such report.
    pub fn get_report(&self, kind: ReportType, id: u8, max: usize) -> Option<Vec<u8>> {
        let setup = Setup {
            request_type: 0xA1,
            request: GET_REPORT,
            value: (kind as u16) << 8 | id as u16,
            index: self.interface,
            length: max.min(u16::MAX as usize) as u16,
        };
        match self.function.control(setup, &[]) {
            ControlReply::Data(mut d) => {
                d.truncate(max);
                Some(d)
            }
            ControlReply::Ack | ControlReply::Stall => None,
        }
    }
}

/// A standard GET_DESCRIPTOR to the device (bmRequestType 0x80).
fn descriptor(
    function: &dyn Function,
    kind: u8,
    index: u8,
    language: u16,
    length: u16,
) -> Result<Vec<u8>, String> {
    match function.control(
        Setup {
            request_type: 0x80,
            request: GET_DESCRIPTOR,
            value: (kind as u16) << 8 | index as u16,
            index: language,
            length,
        },
        &[],
    ) {
        ControlReply::Data(d) => Ok(d),
        other => Err(format!(
            "GET_DESCRIPTOR({kind:#04x}) was answered {other:?}"
        )),
    }
}

/// The first HID interface in a configuration descriptor: its number, its interrupt IN
/// endpoints' numbers, and its interrupt OUT endpoint's (USB 2.0 §9.6.5, §9.6.6).
fn hid_interface(configuration: &[u8]) -> Option<(u16, Vec<u32>, Option<u32>)> {
    let mut found: Option<(u16, Vec<u32>, Option<u32>)> = None;
    let mut at = 0;
    while at + 2 <= configuration.len() {
        let len = configuration[at] as usize;
        if len < 2 || at + len > configuration.len() {
            break;
        }
        let d = &configuration[at..at + len];
        match d[1] {
            DT_INTERFACE if len >= 9 => {
                if found.is_some() {
                    break;
                }
                if d[5] == CLASS_HID {
                    found = Some((d[2] as u16, Vec::new(), None));
                }
            }
            // Interrupt endpoints only (bmAttributes' transfer type 3).
            DT_ENDPOINT if len >= 7 && d[3] & 0b11 == 3 => {
                if let Some((_, inputs, output)) = found.as_mut() {
                    let number = (d[2] & 0x0F) as u32;
                    if d[2] & 0x80 != 0 {
                        inputs.push(number);
                    } else {
                        *output = Some(number);
                    }
                }
            }
            _ => {}
        }
        at += len;
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::descriptors::Identity;
    use crate::{hid, FidoKey, HidDevice};
    use agent_hardware_core::{DeviceKind, InputEvent, Key, State};

    fn identity() -> Identity {
        Identity {
            vendor_id: 0x1209,
            product_id: 0x0001,
            bcd_device: 0x0100,
            manufacturer: "agent-hardware".into(),
            product: "Keyboard".into(),
            serial: "AH-test".into(),
        }
    }

    #[test]
    fn a_keyboard_types_and_hears_its_leds() {
        let kbd = HidDevice::new(DeviceKind::Keyboard, identity(), None).unwrap();
        let bridge = HidBridge::new(kbd.clone()).unwrap();
        assert_eq!(bridge.report_descriptor(), hid::KEYBOARD_REPORT_DESCRIPTOR);
        assert!(kbd.host_view().configured);
        bridge.take_input();

        let mut state = State::new(DeviceKind::Keyboard);
        state
            .apply(&InputEvent::Key {
                key: Key::A,
                down: true,
            })
            .unwrap();
        kbd.push_report(hid::report(&state));
        let reports = bridge.take_input();
        assert_eq!(
            reports.last().unwrap()[2],
            hid::key_usage(Key::A),
            "{reports:?}"
        );

        // Caps Lock on: the output report goes in SET_REPORT, as the keyboard has no OUT
        // endpoint.
        assert!(bridge.set_report(ReportType::Output, 0, &[0b010]));
        assert_eq!(kbd.host_view().output_report, Some(0b010));
    }

    #[test]
    fn a_security_key_takes_ctaphid_packets_on_its_out_endpoint() {
        let key = FidoKey::new(identity(), agent_hardware_core::PresenceMode::Auto, None);
        let bridge = HidBridge::new(key.clone()).unwrap();
        // CTAPHID_INIT on the broadcast channel (CTAP 2.0 §8.1.9.1.3) with an 8-byte nonce.
        let mut init = vec![0xFF, 0xFF, 0xFF, 0xFF, 0x86, 0x00, 0x08];
        init.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        init.resize(64, 0);
        assert!(bridge.set_report(ReportType::Output, 0, &init));
        let answer = bridge.take_input();
        assert_eq!(answer.len(), 1);
        assert_eq!(&answer[0][..5], &[0xFF, 0xFF, 0xFF, 0xFF, 0x86]);
        assert_eq!(
            &answer[0][7..15],
            &[1, 2, 3, 4, 5, 6, 7, 8],
            "the nonce comes back"
        );
    }

    #[test]
    fn every_hid_kind_enumerates() {
        for kind in [
            DeviceKind::Mouse,
            DeviceKind::Gamepad,
            DeviceKind::Touchscreen,
            DeviceKind::Pen,
        ] {
            let f = HidDevice::new(kind, identity(), None).unwrap();
            assert_eq!(
                HidBridge::new(f).unwrap().report_descriptor(),
                hid::report_descriptor(kind).unwrap(),
                "{kind:?}"
            );
        }
        let tablet = HidBridge::new(HidDevice::absolute_mouse(identity())).unwrap();
        assert_eq!(
            tablet.report_descriptor(),
            hid::ABSOLUTE_MOUSE_REPORT_DESCRIPTOR
        );
        for f in [
            crate::SensorHub::new(identity()) as Arc<dyn Function>,
            crate::BatteryDevice::new(identity()),
        ] {
            assert!(!HidBridge::new(f).unwrap().report_descriptor().is_empty());
        }
        // A touchscreen's maximum contact count is a feature report the host reads.
        let touch =
            HidBridge::new(HidDevice::new(DeviceKind::Touchscreen, identity(), None).unwrap())
                .unwrap();
        let max = touch
            .get_report(ReportType::Feature, hid::CONTACT_MAX_REPORT_ID, 64)
            .unwrap();
        assert_eq!(
            max,
            [
                hid::CONTACT_MAX_REPORT_ID,
                agent_hardware_core::MAX_TOUCHES as u8
            ]
        );
    }

    #[test]
    fn a_function_without_a_hid_interface_is_refused() {
        let serial = crate::CdcAcm::new(identity());
        assert!(HidBridge::new(serial)
            .err()
            .unwrap()
            .contains("no HID interface"));
    }
}
