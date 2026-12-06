use crate::descriptors::{self, Identity};
use crate::hid;
use crate::usbip::{self, Command, Submit};
use agent_hardware_core::DeviceKind;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, Notify};

/// A decoded SETUP packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Setup {
    pub request_type: u8,
    pub request: u8,
    pub value: u16,
    pub index: u16,
    pub length: u16,
}

impl Setup {
    pub fn parse(b: [u8; 8]) -> Self {
        Setup {
            request_type: b[0],
            request: b[1],
            value: u16::from_le_bytes([b[2], b[3]]),
            index: u16::from_le_bytes([b[4], b[5]]),
            length: u16::from_le_bytes([b[6], b[7]]),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlReply {
    Data(Vec<u8>),
    Ack,
    Stall,
}

/// What the host has told the device, readable at any time.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HostView {
    pub configured: bool,
    /// Last output report (keyboard LEDs: bit 0 Num Lock, 1 Caps Lock, 2 Scroll Lock).
    pub output_report: Option<u8>,
    /// Interrupt transfers delivered since attach.
    pub reports_delivered: u64,
}

struct Inner {
    host: HostView,
    current: Vec<u8>,
    queue: VecDeque<Vec<u8>>,
}

/// A HID device: its descriptors, the reports waiting for the host, and what the host said.
/// Shared between the daemon (which pushes reports) and [`serve`] (which delivers them).
pub struct HidDevice {
    kind: DeviceKind,
    identity: Identity,
    interface: descriptors::HidInterface,
    inner: Mutex<Inner>,
    ready: Notify,
}

/// Reports waiting beyond this are a host that stopped polling; drop the oldest.
const MAX_QUEUED: usize = 4096;

impl HidDevice {
    pub fn new(kind: DeviceKind, identity: Identity) -> Arc<Self> {
        let idle = hid::report(&agent_hardware_core::State::new(kind));
        Arc::new(HidDevice {
            kind,
            identity,
            interface: hid::interface(kind),
            inner: Mutex::new(Inner { host: HostView::default(), current: idle, queue: VecDeque::new() }),
            ready: Notify::new(),
        })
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
    /// release are both seen even when they are queued within one polling interval.
    pub fn push_report(&self, report: Vec<u8>) {
        let mut inner = self.lock();
        if inner.queue.len() >= MAX_QUEUED {
            inner.queue.pop_front();
        }
        inner.current = report.clone();
        inner.queue.push_back(report);
        drop(inner);
        self.ready.notify_one();
    }

    fn pop_report(&self) -> Option<Vec<u8>> {
        let mut inner = self.lock();
        let report = inner.queue.pop_front();
        if report.is_some() {
            inner.host.reports_delivered += 1;
        }
        report
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Answer a control transfer on endpoint 0.
    pub fn control(&self, setup: Setup, data: &[u8]) -> ControlReply {
        const GET_STATUS: u8 = 0x00;
        const CLEAR_FEATURE: u8 = 0x01;
        const SET_FEATURE: u8 = 0x03;
        const SET_ADDRESS: u8 = 0x05;
        const GET_DESCRIPTOR: u8 = 0x06;
        const GET_CONFIGURATION: u8 = 0x08;
        const SET_CONFIGURATION: u8 = 0x09;
        const GET_INTERFACE: u8 = 0x0A;
        const SET_INTERFACE: u8 = 0x0B;
        const HID_GET_REPORT: u8 = 0x01;
        const HID_GET_IDLE: u8 = 0x02;
        const HID_GET_PROTOCOL: u8 = 0x03;
        const HID_SET_REPORT: u8 = 0x09;
        const HID_SET_IDLE: u8 = 0x0A;
        const HID_SET_PROTOCOL: u8 = 0x0B;

        let class = setup.request_type & 0x60;
        let recipient = setup.request_type & 0x1F;
        let reply = match (class, setup.request) {
            // Standard requests.
            (0x00, GET_DESCRIPTOR) => {
                let [index, kind] = setup.value.to_le_bytes();
                match (kind, recipient) {
                    (descriptors::DT_DEVICE, 0) => Some(descriptors::device(&self.identity, 64)),
                    (descriptors::DT_CONFIGURATION, 0) if index == 0 => {
                        Some(descriptors::hid_configuration(&self.interface))
                    }
                    (descriptors::DT_STRING, 0) => descriptors::string(&self.identity, index),
                    (descriptors::DT_HID_REPORT, 1) => Some(hid::report_descriptor(self.kind).to_vec()),
                    (descriptors::DT_HID, 1) => {
                        Some(descriptors::hid_descriptor(self.interface.report_descriptor_len).to_vec())
                    }
                    // Device qualifier, BOS, other-speed: a full-speed USB 2.0 device has none.
                    _ => None,
                }
                .map(ControlReply::Data)
                .unwrap_or(ControlReply::Stall)
            }
            (0x00, GET_STATUS) => ControlReply::Data(vec![0, 0]),
            (0x00, GET_CONFIGURATION) => ControlReply::Data(vec![self.lock().host.configured as u8]),
            (0x00, SET_CONFIGURATION) => {
                self.lock().host.configured = setup.value == 1;
                ControlReply::Ack
            }
            (0x00, GET_INTERFACE) => ControlReply::Data(vec![0]),
            (0x00, SET_INTERFACE | SET_ADDRESS | CLEAR_FEATURE | SET_FEATURE) => ControlReply::Ack,
            // HID class requests, addressed to interface 0.
            (0x20, HID_GET_REPORT) => ControlReply::Data(self.lock().current.clone()),
            (0x20, HID_SET_REPORT) => {
                if let Some(&byte) = data.first() {
                    self.lock().host.output_report = Some(byte);
                }
                ControlReply::Ack
            }
            (0x20, HID_GET_IDLE) => ControlReply::Data(vec![0]),
            (0x20, HID_GET_PROTOCOL) => ControlReply::Data(vec![1]),
            (0x20, HID_SET_IDLE | HID_SET_PROTOCOL) => ControlReply::Ack,
            _ => ControlReply::Stall,
        };
        reply
    }
}

/// Serve `device` over `stream` until the host detaches or the stream fails.
///
/// Interrupt IN URBs are held until a report is queued, exactly as a device NAKs polls until
/// it has something to say; an URB the host unlinks in the meantime is answered with
/// `RET_UNLINK` and never completed.
pub async fn serve<S>(stream: S, device: Arc<HidDevice>) -> std::io::Result<()>
where
    S: AsyncRead + AsyncWrite + Send + 'static,
{
    let (mut rd, mut wr) = tokio::io::split(stream);
    let (tx, mut rx) = mpsc::channel::<std::io::Result<Command>>(64);
    let reader = tokio::spawn(async move {
        loop {
            let next = usbip::read_command(&mut rd).await;
            let done = !matches!(next, Ok(Some(_)));
            let item = match next {
                Ok(Some(cmd)) => Ok(cmd),
                Ok(None) => break,
                Err(e) => Err(e),
            };
            if tx.send(item).await.is_err() || done {
                break;
            }
        }
    });

    let endpoint = device.interface.endpoint as u32;
    let mut pending: VecDeque<Submit> = VecDeque::new();
    let result = async {
        loop {
            while !pending.is_empty() {
                let Some(report) = device.pop_report() else { break };
                let urb = pending.pop_front().expect("checked non-empty");
                let len = report.len().min(urb.transfer_buffer_length as usize);
                wr.write_all(&usbip::ret_submit(&urb, 0, &report[..len])).await?;
            }
            tokio::select! {
                cmd = rx.recv() => match cmd {
                    None => return Ok(()),
                    Some(Err(e)) => return Err(e),
                    Some(Ok(Command::Submit(s))) => {
                        if s.ep == 0 {
                            let reply = device.control(Setup::parse(s.setup), &s.data);
                            let msg = match reply {
                                ControlReply::Data(mut d) => {
                                    d.truncate(s.transfer_buffer_length as usize);
                                    usbip::ret_submit(&s, 0, &d)
                                }
                                ControlReply::Ack => usbip::ret_submit(&s, 0, &[]),
                                ControlReply::Stall => usbip::ret_submit(&s, usbip::STATUS_STALL, &[]),
                            };
                            wr.write_all(&msg).await?;
                        } else if s.ep == endpoint && s.dir_in {
                            pending.push_back(s);
                        } else {
                            wr.write_all(&usbip::ret_submit(&s, usbip::STATUS_STALL, &[])).await?;
                        }
                    }
                    Some(Ok(Command::Unlink { seqnum, unlink_seqnum })) => {
                        let before = pending.len();
                        pending.retain(|u| u.seqnum != unlink_seqnum);
                        let status = if pending.len() < before { usbip::STATUS_UNLINKED } else { 0 };
                        wr.write_all(&usbip::ret_unlink(seqnum, status)).await?;
                    }
                },
                _ = device.ready.notified() => {}
            }
        }
    }
    .await;
    reader.abort();
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usbip::{cmd_submit, cmd_unlink, read_command, HEADER_LEN, RET_SUBMIT, RET_UNLINK};
    use agent_hardware_core::{InputEvent, Key, State};
    use tokio::io::{AsyncReadExt, DuplexStream};
    use tokio::time::{timeout, Duration};

    fn identity() -> Identity {
        Identity {
            vendor_id: 0x1209,
            product_id: 0x0001,
            bcd_device: 0x0100,
            manufacturer: "agent-hardware".into(),
            product: "agent-hardware Keyboard".into(),
            serial: "AH-test".into(),
        }
    }

    struct Reply {
        command: u32,
        seqnum: u32,
        status: i32,
        data: Vec<u8>,
    }

    /// Read one reply as vhci does: a payload follows only for IN transfers.
    async fn reply_dir(host: &mut DuplexStream, dir_in: bool) -> Reply {
        let mut h = [0u8; HEADER_LEN];
        timeout(Duration::from_secs(2), host.read_exact(&mut h)).await.expect("reply in time").unwrap();
        let be = |at: usize| u32::from_be_bytes([h[at], h[at + 1], h[at + 2], h[at + 3]]);
        let command = be(0);
        let actual = if command == RET_SUBMIT && dir_in { be(24) as usize } else { 0 };
        let mut data = vec![0u8; actual];
        timeout(Duration::from_secs(2), host.read_exact(&mut data)).await.expect("payload in time").unwrap();
        Reply { command, seqnum: be(4), status: be(20) as i32, data }
    }

    async fn reply(host: &mut DuplexStream) -> Reply {
        reply_dir(host, true).await
    }

    async fn reply_out(host: &mut DuplexStream) -> Reply {
        reply_dir(host, false).await
    }

    fn get_descriptor(kind: u8, index: u8, recipient: u8, len: u16) -> [u8; 8] {
        let l = len.to_le_bytes();
        [0x80 | recipient, 0x06, index, kind, 0, 0, l[0], l[1]]
    }

    #[tokio::test]
    async fn enumerates_and_delivers_reports() {
        let device = HidDevice::new(DeviceKind::Keyboard, identity());
        let (mut host, dev_end) = tokio::io::duplex(64 * 1024);
        let task = tokio::spawn(serve(dev_end, device.clone()));

        // Device descriptor, truncated to what the host asked for.
        host.write_all(&cmd_submit(1, true, 0, 8, get_descriptor(1, 0, 0, 8), &[])).await.unwrap();
        let r = reply(&mut host).await;
        assert_eq!((r.command, r.seqnum, r.status, r.data.len()), (RET_SUBMIT, 1, 0, 8));

        // Full configuration and the HID report descriptor.
        host.write_all(&cmd_submit(2, true, 0, 255, get_descriptor(2, 0, 0, 255), &[])).await.unwrap();
        assert_eq!(reply(&mut host).await.data.len(), 34);
        host.write_all(&cmd_submit(3, true, 0, 255, get_descriptor(0x22, 0, 1, 255), &[])).await.unwrap();
        assert_eq!(reply(&mut host).await.data, hid::KEYBOARD_REPORT_DESCRIPTOR);

        // Unknown descriptor stalls.
        host.write_all(&cmd_submit(4, true, 0, 10, get_descriptor(6, 0, 0, 10), &[])).await.unwrap();
        assert_eq!(reply(&mut host).await.status, usbip::STATUS_STALL);

        // SET_CONFIGURATION, then the host sets Caps Lock's LED.
        host.write_all(&cmd_submit(5, false, 0, 0, [0, 9, 1, 0, 0, 0, 0, 0], &[])).await.unwrap();
        assert_eq!(reply_out(&mut host).await.status, 0);
        host.write_all(&cmd_submit(6, false, 0, 1, [0x21, 0x09, 0, 2, 0, 0, 1, 0], &[0b10])).await.unwrap();
        assert_eq!(reply_out(&mut host).await.status, 0);
        assert_eq!(device.host_view(), HostView { configured: true, output_report: Some(0b10), reports_delivered: 0 });

        // An interrupt URB waits for a report; a queued press and release both arrive.
        host.write_all(&cmd_submit(7, true, 1, 8, [0; 8], &[])).await.unwrap();
        let mut state = State::new(DeviceKind::Keyboard);
        state.apply(&InputEvent::Key { key: Key::A, down: true }).unwrap();
        device.push_report(hid::report(&state));
        state.apply(&InputEvent::Key { key: Key::A, down: false }).unwrap();
        device.push_report(hid::report(&state));
        let r = reply(&mut host).await;
        assert_eq!((r.seqnum, r.data[2]), (7, 0x04));
        host.write_all(&cmd_submit(8, true, 1, 8, [0; 8], &[])).await.unwrap();
        assert_eq!(reply(&mut host).await.data, vec![0; 8]);

        // Unlinking a pending URB answers RET_UNLINK and never completes it.
        host.write_all(&cmd_submit(9, true, 1, 8, [0; 8], &[])).await.unwrap();
        host.write_all(&cmd_unlink(10, 9)).await.unwrap();
        let r = reply(&mut host).await;
        assert_eq!((r.command, r.seqnum, r.status), (RET_UNLINK, 10, usbip::STATUS_UNLINKED));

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
