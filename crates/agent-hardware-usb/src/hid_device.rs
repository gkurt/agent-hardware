//! A HID class device (USB HID 1.11): keyboard, mouse, gamepad, touchscreen or pen, with a
//! battery of its own where it was plugged with one.

use crate::descriptors::{self, Identity};
use crate::hid;
use crate::server::{standard, ControlReply, Function, Setup};
use agent_hardware_core::{DeviceKind, PeripheralBattery, Point, MAX_TOUCHES};
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;
use web_time::Instant;

/// What the host has told the device, readable at any time.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HostView {
    pub configured: bool,
    /// Last output report (keyboard LEDs: bit 0 Num Lock, 1 Caps Lock, 2 Scroll Lock).
    pub output_report: Option<u8>,
    /// A touchscreen's input mode, as the host set it: 0 mouse, 2 multi-touch.
    pub input_mode: Option<u8>,
    /// Interrupt transfers delivered since attach.
    pub reports_delivered: u64,
}

struct Inner {
    host: HostView,
    /// The newest input report of each report ID (0 where reports are unnumbered), which a
    /// GET_REPORT for input answers with.
    current: BTreeMap<u8, Vec<u8>>,
    queue: VecDeque<Vec<u8>>,
    /// The fingers the last touch report put down, so the next one can end those that lifted.
    touches: [Option<Point>; MAX_TOUCHES],
}

// HID 1.11 §7.2.1: GET_REPORT and SET_REPORT name the report type in wValue's high byte.
const REPORT_OUTPUT: u8 = 2;
const REPORT_FEATURE: u8 = 3;

/// The reports waiting for the host, and what the host said. Shared between the daemon,
/// which pushes reports, and [`crate::serve`], which delivers them.
pub struct HidDevice {
    kind: DeviceKind,
    /// Its report descriptor: the kind's, or an absolute mouse's, with a battery's report
    /// where it has one.
    descriptor: Vec<u8>,
    /// The ID its own reports carry when a battery numbered them ([`hid::MAIN_REPORT_ID`]).
    numbered: Option<u8>,
    identity: Identity,
    interface: descriptors::HidInterface,
    device_descriptor: Vec<u8>,
    configuration: Vec<u8>,
    inner: Mutex<Inner>,
    ready: Notify,
    /// The device's clock, for a touchscreen's scan time.
    started: Instant,
}

/// Reports waiting beyond this are a host that stopped polling; drop the oldest.
const MAX_QUEUED: usize = 4096;

impl HidDevice {
    /// A HID device of `kind`, with a battery of its own when `battery` is given; `None` if
    /// the kind is not HID (a camera).
    pub fn new(
        kind: DeviceKind,
        identity: Identity,
        battery: Option<PeripheralBattery>,
    ) -> Option<Arc<Self>> {
        Self::with(
            kind,
            hid::report_descriptor(kind)?,
            agent_hardware_core::State::new(kind),
            identity,
            battery,
        )
    }

    /// A mouse that reports absolute positions (`plug mouse --absolute`).
    pub fn absolute_mouse(identity: Identity) -> Arc<Self> {
        let idle = agent_hardware_core::State::Mouse {
            held: Default::default(),
            absolute: true,
            at: None,
        };
        Self::with(
            DeviceKind::Mouse,
            hid::ABSOLUTE_MOUSE_REPORT_DESCRIPTOR,
            idle,
            identity,
            None,
        )
        .expect("a mouse is HID")
    }

    fn with(
        kind: DeviceKind,
        descriptor: &'static [u8],
        idle: agent_hardware_core::State,
        identity: Identity,
        battery: Option<PeripheralBattery>,
    ) -> Option<Arc<Self>> {
        let mut interface = hid::interface(kind)?;
        let (descriptor, numbered) = match battery {
            Some(_) => (hid::with_battery(descriptor), Some(hid::MAIN_REPORT_ID)),
            None => (descriptor.to_vec(), None),
        };
        interface.report_descriptor_len = descriptor.len() as u16;
        if numbered.is_some() {
            // Room for the report ID in front of the kind's own report.
            interface.max_packet = 64;
        }
        let mut inner = Inner {
            host: HostView::default(),
            current: BTreeMap::new(),
            queue: VecDeque::new(),
            touches: [None; MAX_TOUCHES],
        };
        let idle = hid::report(&idle);
        inner.current.insert(
            numbered.unwrap_or(0),
            numbered.into_iter().chain(idle).collect(),
        );
        if let Some(battery) = battery {
            // The charge the device has when it is plugged in, as a wireless pad reports on
            // connecting; until the host takes it, GET_REPORT answers with it.
            Self::queue(&mut inner, hid::battery_report(&battery));
        }
        Some(Arc::new(HidDevice {
            kind,
            descriptor,
            numbered,
            device_descriptor: descriptors::device(&identity, 64, 0x00, 0x00, 0x00),
            configuration: descriptors::hid_configuration(&interface),
            identity,
            interface,
            inner: Mutex::new(inner),
            ready: Notify::new(),
            started: Instant::now(),
        }))
    }

    pub fn kind(&self) -> DeviceKind {
        self.kind
    }

    pub fn identity(&self) -> &Identity {
        &self.identity
    }

    pub fn host_view(&self) -> HostView {
        self.lock().host
    }

    /// Whether the device was plugged with a battery of its own.
    pub fn has_battery(&self) -> bool {
        self.numbered.is_some()
    }

    /// Queue an input report of the kind's own layout (unnumbered), led by its report ID
    /// where a battery numbered the reports. Every report reaches the host in order, so a
    /// press and its release are both seen even when queued within one polling interval.
    pub fn push_report(&self, report: Vec<u8>) {
        let report = match self.numbered {
            Some(id) => std::iter::once(id).chain(report).collect(),
            None => report,
        };
        let mut inner = self.lock();
        Self::queue(&mut inner, report);
        drop(inner);
        self.ready.notify_one();
    }

    /// Queue the battery's report. Refused (false) for a device plugged without a battery,
    /// whose descriptor has no such report.
    pub fn push_battery(&self, battery: &PeripheralBattery) -> bool {
        if self.numbered.is_none() {
            return false;
        }
        let mut inner = self.lock();
        Self::queue(&mut inner, hid::battery_report(battery));
        drop(inner);
        self.ready.notify_one();
        true
    }

    /// Queue a touch report for the fingers now down, ending any that lifted since the last.
    pub fn push_touches(&self, now: &[Option<Point>; MAX_TOUCHES]) {
        // Scan time counts 100 µs ticks and wraps, as a panel's free-running clock does.
        let scan_time = (self.started.elapsed().as_micros() / 100) as u16;
        let mut inner = self.lock();
        let report = hid::touch_report(&inner.touches, now, scan_time);
        inner.touches = *now;
        Self::queue(&mut inner, report);
        drop(inner);
        self.ready.notify_one();
    }

    /// Queue `report` as it goes on the wire. Numbered reports are filed by their ID,
    /// unnumbered ones under 0.
    fn queue(inner: &mut Inner, report: Vec<u8>) {
        if inner.queue.len() >= MAX_QUEUED {
            inner.queue.pop_front();
        }
        let id = if inner.current.contains_key(&0) {
            0
        } else {
            report.first().copied().unwrap_or(0)
        };
        inner.current.insert(id, report.clone());
        inner.queue.push_back(report);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Function for HidDevice {
    fn control(&self, setup: Setup, data: &[u8]) -> ControlReply {
        const SET_CONFIGURATION: u8 = 0x09;
        const GET_DESCRIPTOR: u8 = 0x06;
        const HID_GET_REPORT: u8 = 0x01;
        const HID_GET_IDLE: u8 = 0x02;
        const HID_GET_PROTOCOL: u8 = 0x03;
        const HID_SET_REPORT: u8 = 0x09;
        const HID_SET_IDLE: u8 = 0x0A;
        const HID_SET_PROTOCOL: u8 = 0x0B;

        match (setup.kind(), setup.recipient(), setup.request) {
            (0, 0, SET_CONFIGURATION) => {
                self.lock().host.configured = setup.value == 1;
                ControlReply::Ack
            }
            // HID class descriptors are requested from the interface.
            (0, 1, GET_DESCRIPTOR) => match setup.value.to_le_bytes()[1] {
                descriptors::DT_HID_REPORT => ControlReply::Data(self.descriptor.clone()),
                descriptors::DT_HID => ControlReply::Data(
                    descriptors::hid_descriptor(self.interface.report_descriptor_len).to_vec(),
                ),
                _ => ControlReply::Stall,
            },
            (1, 1, HID_GET_REPORT) => {
                let [id, kind] = setup.value.to_le_bytes();
                let inner = self.lock();
                if kind == REPORT_FEATURE {
                    hid::feature_report(self.kind, id, inner.host.input_mode)
                        .map_or(ControlReply::Stall, ControlReply::Data)
                } else {
                    let id = if inner.current.contains_key(&0) {
                        0
                    } else {
                        id
                    };
                    inner
                        .current
                        .get(&id)
                        .cloned()
                        .map_or(ControlReply::Stall, ControlReply::Data)
                }
            }
            (1, 1, HID_SET_REPORT) => {
                let [id, kind] = setup.value.to_le_bytes();
                let mut inner = self.lock();
                match kind {
                    REPORT_OUTPUT => {
                        // A numbered output report starts with its ID.
                        if let Some(&byte) = data.get(self.numbered.is_some() as usize) {
                            inner.host.output_report = Some(byte);
                        }
                    }
                    // A numbered feature report starts with its ID; the input mode follows.
                    REPORT_FEATURE
                        if self.kind == DeviceKind::Touchscreen
                            && id == hid::INPUT_MODE_REPORT_ID =>
                    {
                        if let Some(&mode) = data.get(1) {
                            inner.host.input_mode = Some(mode);
                        }
                    }
                    _ => {}
                }
                ControlReply::Ack
            }
            (1, 1, HID_GET_IDLE) => ControlReply::Data(vec![0]),
            (1, 1, HID_GET_PROTOCOL) => ControlReply::Data(vec![1]),
            (1, 1, HID_SET_IDLE | HID_SET_PROTOCOL) => ControlReply::Ack,
            _ => standard(
                setup,
                &self.identity,
                &self.device_descriptor,
                &self.configuration,
            )
            .unwrap_or(ControlReply::Stall),
        }
    }

    fn poll_in(&self, ep: u32, max_len: usize) -> Option<Vec<u8>> {
        if ep != self.interface.endpoint as u32 {
            return None;
        }
        let mut inner = self.lock();
        let mut report = inner.queue.pop_front()?;
        inner.host.reports_delivered += 1;
        report.truncate(max_len);
        Some(report)
    }

    fn unpoll_in(&self, ep: u32, report: Vec<u8>) {
        if ep != self.interface.endpoint as u32 {
            return;
        }
        let mut inner = self.lock();
        inner.queue.push_front(report);
        inner.host.reports_delivered -= 1;
    }

    fn has_in(&self, ep: u32) -> bool {
        ep == self.interface.endpoint as u32
    }

    fn ready(&self) -> &Notify {
        &self.ready
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::serve;
    use crate::server::testing::*;
    use crate::usbip::{
        cmd_submit, cmd_unlink, read_command, RET_SUBMIT, RET_UNLINK, STATUS_STALL, STATUS_UNLINKED,
    };
    use agent_hardware_core::{InputEvent, Key, State};
    use tokio::io::AsyncWriteExt;
    use tokio::time::{timeout, Duration};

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

    #[tokio::test]
    async fn enumerates_and_delivers_reports() {
        let device = HidDevice::new(DeviceKind::Keyboard, identity(), None).unwrap();
        let (mut host, dev_end) = tokio::io::duplex(64 * 1024);
        let task = tokio::spawn(serve(dev_end, device.clone()));

        // Device descriptor, truncated to what the host asked for.
        let r = control_in(&mut host, 1, get_descriptor(1, 0, 0, 8)).await;
        assert_eq!(
            (r.command, r.seqnum, r.status, r.data.len()),
            (RET_SUBMIT, 1, 0, 8)
        );

        // Full configuration and the HID report descriptor.
        assert_eq!(
            control_in(&mut host, 2, get_descriptor(2, 0, 0, 255))
                .await
                .data
                .len(),
            34
        );
        assert_eq!(
            control_in(&mut host, 3, get_descriptor(0x22, 0, 1, 255))
                .await
                .data,
            hid::KEYBOARD_REPORT_DESCRIPTOR
        );

        // Device qualifier stalls: this is a full-speed-only device.
        assert_eq!(
            control_in(&mut host, 4, get_descriptor(6, 0, 0, 10))
                .await
                .status,
            STATUS_STALL
        );

        // SET_CONFIGURATION, then the host sets Caps Lock's LED.
        assert_eq!(
            control_out(&mut host, 5, [0, 9, 1, 0, 0, 0, 0, 0], &[])
                .await
                .status,
            0
        );
        assert_eq!(
            control_out(&mut host, 6, [0x21, 0x09, 0, 2, 0, 0, 1, 0], &[0b10])
                .await
                .status,
            0
        );
        assert_eq!(
            device.host_view(),
            HostView {
                configured: true,
                output_report: Some(0b10),
                input_mode: None,
                reports_delivered: 0
            }
        );

        // An interrupt URB waits for a report; a queued press and release both arrive.
        host.write_all(&cmd_submit(7, true, 1, 8, [0; 8], &[]))
            .await
            .unwrap();
        let mut state = State::new(DeviceKind::Keyboard);
        state
            .apply(&InputEvent::Key {
                key: Key::A,
                down: true,
            })
            .unwrap();
        device.push_report(hid::report(&state));
        state
            .apply(&InputEvent::Key {
                key: Key::A,
                down: false,
            })
            .unwrap();
        device.push_report(hid::report(&state));
        let r = reply_dir(&mut host, true).await;
        assert_eq!((r.seqnum, r.data[2]), (7, 0x04));
        host.write_all(&cmd_submit(8, true, 1, 8, [0; 8], &[]))
            .await
            .unwrap();
        assert_eq!(reply_dir(&mut host, true).await.data, vec![0; 8]);

        // Unlinking a pending URB answers RET_UNLINK and never completes it.
        host.write_all(&cmd_submit(9, true, 1, 8, [0; 8], &[]))
            .await
            .unwrap();
        host.write_all(&cmd_unlink(10, 9)).await.unwrap();
        let r = reply_dir(&mut host, true).await;
        assert_eq!(
            (r.command, r.seqnum, r.status),
            (RET_UNLINK, 10, STATUS_UNLINKED)
        );

        // Unlinking one already answered means the host dropped our answer, as vhci does when
        // the unlink crosses it: the report is sent again, and counted once.
        state
            .apply(&InputEvent::Key {
                key: Key::B,
                down: true,
            })
            .unwrap();
        device.push_report(hid::report(&state));
        host.write_all(&cmd_submit(11, true, 1, 8, [0; 8], &[]))
            .await
            .unwrap();
        assert_eq!(reply_dir(&mut host, true).await.data[2], 0x05);
        host.write_all(&cmd_unlink(12, 11)).await.unwrap();
        let r = reply_dir(&mut host, true).await;
        assert_eq!((r.command, r.seqnum, r.status), (RET_UNLINK, 12, 0));
        host.write_all(&cmd_submit(13, true, 1, 8, [0; 8], &[]))
            .await
            .unwrap();
        let r = reply_dir(&mut host, true).await;
        assert_eq!((r.seqnum, r.data[2]), (13, 0x05));
        assert_eq!(device.host_view().reports_delivered, 3);

        // Detach: the host closes its end and serve returns cleanly.
        drop(host);
        timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn a_battery_has_its_own_numbered_report() {
        let full = PeripheralBattery::default();
        let device = HidDevice::new(DeviceKind::Gamepad, identity(), Some(full)).unwrap();
        assert!(device.has_battery());
        let (mut host, dev_end) = tokio::io::duplex(64 * 1024);
        let task = tokio::spawn(serve(dev_end, device.clone()));
        let descriptor = control_in(&mut host, 1, get_descriptor(0x22, 0, 1, 255))
            .await
            .data;
        assert_eq!(
            descriptor,
            hid::with_battery(hid::GAMEPAD_REPORT_DESCRIPTOR)
        );

        // GET_REPORT(input) by ID, as Linux reads the charge before any input report.
        let get_input = |id: u8| [0xA1, 0x01, id, 1, 0, 0, 64, 0];
        assert_eq!(
            control_in(&mut host, 2, get_input(hid::BATTERY_REPORT_ID))
                .await
                .data,
            vec![hid::BATTERY_REPORT_ID, 100, 0]
        );
        let pad = control_in(&mut host, 3, get_input(hid::MAIN_REPORT_ID))
            .await
            .data;
        assert_eq!(
            (pad[0], pad.len()),
            (hid::MAIN_REPORT_ID, 1 + hid::GAMEPAD_REPORT_LEN)
        );

        // The charge at plug comes first, then the pad's numbered report and the new charge.
        let low = PeripheralBattery {
            level: 15,
            plugged: true,
            charging: true,
        };
        let mut state = State::new(DeviceKind::Gamepad);
        state
            .apply(&InputEvent::PadButton {
                button: agent_hardware_core::GamepadButton::A,
                down: true,
            })
            .unwrap();
        device.push_report(hid::report(&state));
        assert!(device.push_battery(&low));
        let mut got = Vec::new();
        for seq in 4..7 {
            host.write_all(&cmd_submit(seq, true, 1, 64, [0; 8], &[]))
                .await
                .unwrap();
            got.push(reply_dir(&mut host, true).await.data);
        }
        assert_eq!(got[0], vec![hid::BATTERY_REPORT_ID, 100, 0]);
        assert_eq!(
            (got[1][0], got[1][1]),
            (hid::MAIN_REPORT_ID, 1),
            "button 1, after the ID"
        );
        assert_eq!(got[2], vec![hid::BATTERY_REPORT_ID, 15, 1]);
        assert_eq!(
            control_in(&mut host, 7, get_input(hid::BATTERY_REPORT_ID))
                .await
                .data,
            got[2]
        );

        // A device plugged without one has no battery report to send.
        assert!(!HidDevice::new(DeviceKind::Gamepad, identity(), None)
            .unwrap()
            .push_battery(&low));
        drop(host);
        timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn rejects_garbage() {
        let mut bytes = cmd_submit(1, true, 0, 8, [0; 8], &[]);
        bytes[3] = 0x77;
        assert!(read_command(&mut &bytes[..]).await.is_err());
    }
}
