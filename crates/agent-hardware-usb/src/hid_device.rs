//! A HID class device (USB HID 1.11): keyboard, mouse, gamepad, touchscreen or pen.

use crate::descriptors::{self, Identity};
use crate::hid;
use crate::server::{standard, ControlReply, Function, Setup};
use agent_hardware_core::{DeviceKind, Point, MAX_TOUCHES};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio::sync::Notify;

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
    current: Vec<u8>,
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
    /// Its report descriptor: the kind's, or an absolute mouse's.
    descriptor: &'static [u8],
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
    /// A HID device of `kind`; `None` if the kind is not HID (a camera).
    pub fn new(kind: DeviceKind, identity: Identity) -> Option<Arc<Self>> {
        Self::with(kind, hid::report_descriptor(kind)?, agent_hardware_core::State::new(kind), identity)
    }

    /// A mouse that reports absolute positions (`plug mouse --absolute`).
    pub fn absolute_mouse(identity: Identity) -> Arc<Self> {
        let idle = agent_hardware_core::State::Mouse { held: Default::default(), absolute: true, at: None };
        Self::with(DeviceKind::Mouse, hid::ABSOLUTE_MOUSE_REPORT_DESCRIPTOR, idle, identity).expect("a mouse is HID")
    }

    fn with(kind: DeviceKind, descriptor: &'static [u8], idle: agent_hardware_core::State, identity: Identity) -> Option<Arc<Self>> {
        let mut interface = hid::interface(kind)?;
        interface.report_descriptor_len = descriptor.len() as u16;
        let idle = hid::report(&idle);
        Some(Arc::new(HidDevice {
            kind,
            descriptor,
            device_descriptor: descriptors::device(&identity, 64, 0x00, 0x00, 0x00),
            configuration: descriptors::hid_configuration(&interface),
            identity,
            interface,
            inner: Mutex::new(Inner { host: HostView::default(), current: idle, queue: VecDeque::new(), touches: [None; MAX_TOUCHES] }),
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

    /// Queue an input report. Every report reaches the host in order, so a press and its
    /// release are both seen even when queued within one polling interval.
    pub fn push_report(&self, report: Vec<u8>) {
        let mut inner = self.lock();
        Self::queue(&mut inner, report);
        drop(inner);
        self.ready.notify_one();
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

    fn queue(inner: &mut Inner, report: Vec<u8>) {
        if inner.queue.len() >= MAX_QUEUED {
            inner.queue.pop_front();
        }
        inner.current = report.clone();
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
                descriptors::DT_HID_REPORT => ControlReply::Data(self.descriptor.to_vec()),
                descriptors::DT_HID => {
                    ControlReply::Data(descriptors::hid_descriptor(self.interface.report_descriptor_len).to_vec())
                }
                _ => ControlReply::Stall,
            },
            (1, 1, HID_GET_REPORT) => {
                let [id, kind] = setup.value.to_le_bytes();
                let inner = self.lock();
                if kind == REPORT_FEATURE {
                    hid::feature_report(self.kind, id, inner.host.input_mode).map_or(ControlReply::Stall, ControlReply::Data)
                } else {
                    ControlReply::Data(inner.current.clone())
                }
            }
            (1, 1, HID_SET_REPORT) => {
                let [id, kind] = setup.value.to_le_bytes();
                let mut inner = self.lock();
                match kind {
                    REPORT_OUTPUT => {
                        if let Some(&byte) = data.first() {
                            inner.host.output_report = Some(byte);
                        }
                    }
                    // A numbered feature report starts with its ID; the input mode follows.
                    REPORT_FEATURE if self.kind == DeviceKind::Touchscreen && id == hid::INPUT_MODE_REPORT_ID => {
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
            _ => standard(setup, &self.identity, &self.device_descriptor, &self.configuration)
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
    use crate::usbip::{cmd_submit, cmd_unlink, read_command, RET_SUBMIT, RET_UNLINK, STATUS_STALL, STATUS_UNLINKED};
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
        let device = HidDevice::new(DeviceKind::Keyboard, identity()).unwrap();
        let (mut host, dev_end) = tokio::io::duplex(64 * 1024);
        let task = tokio::spawn(serve(dev_end, device.clone()));

        // Device descriptor, truncated to what the host asked for.
        let r = control_in(&mut host, 1, get_descriptor(1, 0, 0, 8)).await;
        assert_eq!((r.command, r.seqnum, r.status, r.data.len()), (RET_SUBMIT, 1, 0, 8));

        // Full configuration and the HID report descriptor.
        assert_eq!(control_in(&mut host, 2, get_descriptor(2, 0, 0, 255)).await.data.len(), 34);
        assert_eq!(control_in(&mut host, 3, get_descriptor(0x22, 0, 1, 255)).await.data, hid::KEYBOARD_REPORT_DESCRIPTOR);

        // Device qualifier stalls: this is a full-speed-only device.
        assert_eq!(control_in(&mut host, 4, get_descriptor(6, 0, 0, 10)).await.status, STATUS_STALL);

        // SET_CONFIGURATION, then the host sets Caps Lock's LED.
        assert_eq!(control_out(&mut host, 5, [0, 9, 1, 0, 0, 0, 0, 0], &[]).await.status, 0);
        assert_eq!(control_out(&mut host, 6, [0x21, 0x09, 0, 2, 0, 0, 1, 0], &[0b10]).await.status, 0);
        assert_eq!(device.host_view(), HostView { configured: true, output_report: Some(0b10), input_mode: None, reports_delivered: 0 });

        // An interrupt URB waits for a report; a queued press and release both arrive.
        host.write_all(&cmd_submit(7, true, 1, 8, [0; 8], &[])).await.unwrap();
        let mut state = State::new(DeviceKind::Keyboard);
        state.apply(&InputEvent::Key { key: Key::A, down: true }).unwrap();
        device.push_report(hid::report(&state));
        state.apply(&InputEvent::Key { key: Key::A, down: false }).unwrap();
        device.push_report(hid::report(&state));
        let r = reply_dir(&mut host, true).await;
        assert_eq!((r.seqnum, r.data[2]), (7, 0x04));
        host.write_all(&cmd_submit(8, true, 1, 8, [0; 8], &[])).await.unwrap();
        assert_eq!(reply_dir(&mut host, true).await.data, vec![0; 8]);

        // Unlinking a pending URB answers RET_UNLINK and never completes it.
        host.write_all(&cmd_submit(9, true, 1, 8, [0; 8], &[])).await.unwrap();
        host.write_all(&cmd_unlink(10, 9)).await.unwrap();
        let r = reply_dir(&mut host, true).await;
        assert_eq!((r.command, r.seqnum, r.status), (RET_UNLINK, 10, STATUS_UNLINKED));

        // Detach: the host closes its end and serve returns cleanly.
        drop(host);
        timeout(Duration::from_secs(2), task).await.unwrap().unwrap().unwrap();
    }

    #[tokio::test]
    async fn rejects_garbage() {
        let mut bytes = cmd_submit(1, true, 0, 8, [0; 8], &[]);
        bytes[3] = 0x77;
        assert!(read_command(&mut &bytes[..]).await.is_err());
    }
}
