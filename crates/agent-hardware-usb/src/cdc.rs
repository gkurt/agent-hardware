//! A USB serial port: the communications device class, abstract control model (USB CDC 1.2 and
//! its PSTN subclass, "CDC-ACM"), which every OS drives with an in-box driver (`cdc_acm` as
//! `/dev/ttyACM*`, `usbser.sys` as a COM port, macOS's `AppleUSBCDCACM` as `/dev/cu.usbmodem*`).
//!
//! Two interfaces, tied by an interface association (IAD ECN) so composite-aware hosts keep
//! them together: a communication interface (class 0x02, subclass 0x02 ACM) carrying line
//! settings on endpoint 0 and a notification endpoint, and a data interface (class 0x0A) with
//! a bulk endpoint each way. Bytes move at bus speed whatever baud rate the host sets, as on
//! any native USB serial device; the settings are recorded for the agent to check.

use crate::descriptors::{self, Identity};
use crate::server::{standard, ControlReply, Function, Setup};
use agent_hardware_core::{Inbox, LineCoding, LineEvent, ModemLines, SerialPort, MAX_SEND};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::Notify;

const DATA_IN_EP: u8 = 1;
const DATA_OUT_EP: u8 = 2;
const NOTIFY_EP: u8 = 3;
/// Bulk endpoints at full speed have at most 64-byte packets (USB 2.0 §5.8.3).
const MAX_PACKET: u16 = 64;
const COMM_INTERFACE: u16 = 0;
/// Bytes the device holds for the host before the oldest go: a host that never opens the port
/// must not grow the daemon without bound.
const MAX_PENDING: usize = 4 * MAX_SEND;

const CS_INTERFACE: u8 = 0x24;
const DT_INTERFACE_ASSOCIATION: u8 = 0x0B;

// Class requests, CDC PSTN 1.2 table 13.
const SET_LINE_CODING: u8 = 0x20;
const GET_LINE_CODING: u8 = 0x21;
const SET_CONTROL_LINE_STATE: u8 = 0x22;
const SEND_BREAK: u8 = 0x23;

/// Notifications not yet taken by the host past this are dropped, oldest first: a port nobody
/// opens must not grow the daemon.
const MAX_NOTICES: usize = 64;

/// The UART state bitmap of a SERIAL_STATE notification (PSTN 1.2 table 31). The first four
/// are levels; the rest are one-shot ("reset after being sent"), as is break.
const STATE_DCD: u16 = 1 << 0;
const STATE_DSR: u16 = 1 << 1;
const STATE_BREAK: u16 = 1 << 2;
const STATE_RING: u16 = 1 << 3;
const STATE_FRAMING: u16 = 1 << 4;
const STATE_PARITY: u16 = 1 << 5;
const STATE_OVERRUN: u16 = 1 << 6;

fn line_bits(lines: ModemLines) -> u16 {
    (lines.dcd as u16 * STATE_DCD) | (lines.dsr as u16 * STATE_DSR) | (lines.ri as u16 * STATE_RING)
}

fn event_bit(event: LineEvent) -> u16 {
    match event {
        LineEvent::Break => STATE_BREAK,
        LineEvent::Framing => STATE_FRAMING,
        LineEvent::Parity => STATE_PARITY,
        LineEvent::Overrun => STATE_OVERRUN,
    }
}

/// A SERIAL_STATE notification (PSTN 1.2 §6.5.4): class request to the interface, device to
/// host (0xA1), notification 0x20, wValue 0, wIndex the communication interface, two bytes of
/// UART state.
fn serial_state(bits: u16) -> Vec<u8> {
    let mut n = vec![0xA1, 0x20, 0, 0];
    n.extend_from_slice(&COMM_INTERFACE.to_le_bytes());
    n.extend_from_slice(&2u16.to_le_bytes());
    n.extend_from_slice(&bits.to_le_bytes());
    n
}

/// The device and configuration descriptors (CDC 1.2 §5; PSTN 1.2 §5.3).
pub fn descriptors(identity: &Identity) -> (Vec<u8>, Vec<u8>) {
    // Class 0xEF/0x02/0x01: the interfaces are grouped by an IAD (IAD ECN, table 1).
    let device = descriptors::device(identity, 64, 0xEF, 0x02, 0x01);
    let mut body = Vec::new();
    // IAD: interfaces 0 and 1 are one function, CDC ACM, no class protocol.
    body.extend_from_slice(&[8, DT_INTERFACE_ASSOCIATION, 0, 2, 0x02, 0x02, 0x00, 0]);
    // Communication interface: one endpoint, class CDC, subclass ACM. Protocol 0 ("no specific
    // protocol"), not 1 (AT commands): this is not a modem, and modem managers leave it alone.
    body.extend_from_slice(&[9, descriptors::DT_INTERFACE, 0, 0, 1, 0x02, 0x02, 0x00, 0]);
    // Header: CDC 1.20.
    body.extend_from_slice(&[5, CS_INTERFACE, 0x00, 0x20, 0x01]);
    // Call management: the device handles none; data interface 1.
    body.extend_from_slice(&[5, CS_INTERFACE, 0x01, 0x00, 1]);
    // ACM: line coding and control line state (bit 1), send break (bit 2).
    body.extend_from_slice(&[4, CS_INTERFACE, 0x02, 0x06]);
    // Union: interface 0 controls interface 1.
    body.extend_from_slice(&[5, CS_INTERFACE, 0x06, 0, 1]);
    // Notification endpoint: interrupt IN, 16 bytes, every 16 ms.
    body.extend_from_slice(&[
        7,
        descriptors::DT_ENDPOINT,
        0x80 | NOTIFY_EP,
        0x03,
        16,
        0,
        16,
    ]);
    // Data interface: two bulk endpoints.
    body.extend_from_slice(&[9, descriptors::DT_INTERFACE, 1, 0, 2, 0x0A, 0x00, 0x00, 0]);
    for address in [0x80 | DATA_IN_EP, DATA_OUT_EP] {
        body.extend_from_slice(&[7, descriptors::DT_ENDPOINT, address, 0x02]);
        body.extend_from_slice(&MAX_PACKET.to_le_bytes());
        body.push(0);
    }
    let total = (9 + body.len()) as u16;
    let mut configuration = vec![9, descriptors::DT_CONFIGURATION];
    configuration.extend_from_slice(&total.to_le_bytes());
    configuration.extend_from_slice(&[2, 1, 0, 0x80, 50]);
    configuration.extend_from_slice(&body);
    (device, configuration)
}

/// Decode the 7-byte line coding structure (PSTN 1.2 table 17).
fn line_coding(b: &[u8; 7]) -> LineCoding {
    LineCoding {
        baud: u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        stop_bits: match b[4] {
            1 => "1.5",
            2 => "2",
            _ => "1",
        },
        parity: match b[5] {
            1 => "odd",
            2 => "even",
            3 => "mark",
            4 => "space",
            _ => "none",
        },
        data_bits: b[6],
    }
}

/// What the host has done to the port.
#[derive(Debug, Clone, PartialEq)]
pub struct SerialView {
    pub configured: bool,
    pub line: LineCoding,
    /// Data terminal ready: Linux, Windows and macOS raise it while a program has the port
    /// open (unless it turns it off), so it is the best sign that something is listening.
    pub dtr: bool,
    pub rts: bool,
    /// Breaks the host sent.
    pub breaks: u64,
    /// Bytes the host wrote, in all.
    pub received: u64,
    /// Bytes the host wrote that the agent has not read.
    pub unread: usize,
    /// Bytes lost because the agent did not read them in time.
    pub dropped: u64,
    /// Bytes the host has read from the device, in all.
    pub delivered: u64,
    /// Bytes sent by the agent that the host has not read yet.
    pub pending: usize,
    /// Line-state notifications the host has not taken yet. The host's driver listens only
    /// while a program has the port open, so these wait for the next open.
    pub notices_pending: usize,
}

struct Port {
    configured: bool,
    line: [u8; 7],
    dtr: bool,
    rts: bool,
    breaks: u64,
    outbox: VecDeque<u8>,
    delivered: u64,
    lines: ModemLines,
    notices: VecDeque<Vec<u8>>,
}

impl Port {
    fn notify(&mut self, bits: u16) {
        if self.notices.len() >= MAX_NOTICES {
            self.notices.pop_front();
        }
        self.notices.push_back(serial_state(bits));
    }
}

pub struct CdcAcm {
    identity: Identity,
    device_descriptor: Vec<u8>,
    configuration: Vec<u8>,
    port: Mutex<Port>,
    inbox: Mutex<Inbox>,
    ready: Notify,
}

impl CdcAcm {
    pub fn new(identity: Identity) -> Arc<Self> {
        let (device_descriptor, configuration) = descriptors(&identity);
        // 9600 8N1 until the host says otherwise: what most devices power up with.
        let mut line = [0u8; 7];
        line[..4].copy_from_slice(&9600u32.to_le_bytes());
        line[6] = 8;
        Arc::new(CdcAcm {
            identity,
            device_descriptor,
            configuration,
            port: Mutex::new(Port {
                configured: false,
                line,
                dtr: false,
                rts: false,
                breaks: 0,
                outbox: VecDeque::new(),
                delivered: 0,
                lines: ModemLines::default(),
                notices: VecDeque::new(),
            }),
            inbox: Mutex::new(Inbox::default()),
            ready: Notify::new(),
        })
    }

    pub fn identity(&self) -> &Identity {
        &self.identity
    }

    fn lock(&self) -> MutexGuard<'_, Port> {
        self.port.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Queue `data` in place of whatever the host has not read yet: for output that is a
    /// current value (a GPS receiver's latest epoch) rather than a stream to deliver in full.
    /// A host that reads continuously has taken the last lot long before the next arrives.
    pub fn replace_pending(&self, data: &[u8]) {
        {
            let mut p = self.lock();
            p.outbox.clear();
            p.outbox.extend(data);
        }
        self.ready.notify_one();
    }

    pub fn view(&self) -> SerialView {
        let (received, unread, dropped) = {
            let inbox = self.inbox();
            (inbox.received(), inbox.len(), inbox.dropped())
        };
        let p = self.lock();
        SerialView {
            configured: p.configured,
            line: line_coding(&p.line),
            dtr: p.dtr,
            rts: p.rts,
            breaks: p.breaks,
            received,
            unread,
            dropped,
            delivered: p.delivered,
            pending: p.outbox.len(),
            notices_pending: p.notices.len(),
        }
    }
}

impl SerialPort for CdcAcm {
    fn send(&self, data: &[u8]) {
        {
            let mut p = self.lock();
            p.outbox.extend(data);
            let over = p.outbox.len().saturating_sub(MAX_PENDING);
            p.outbox.drain(..over);
        }
        self.ready.notify_one();
    }

    fn inbox(&self) -> MutexGuard<'_, Inbox> {
        self.inbox.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn signal(&self, lines: ModemLines, events: &[LineEvent]) -> agent_hardware_core::Result<()> {
        {
            let mut p = self.lock();
            let level = line_bits(lines);
            if lines != p.lines {
                p.notify(level);
            }
            // Each event is a notification with its bit set, then one without: a host counts
            // an event for every notification that carries its bit.
            for &event in events {
                p.notify(level | event_bit(event));
                p.notify(level);
            }
            p.lines = lines;
        }
        self.ready.notify_one();
        Ok(())
    }

    fn open(&self) -> Option<bool> {
        Some(self.lock().dtr)
    }
}

impl Function for CdcAcm {
    fn control(&self, setup: Setup, data: &[u8]) -> ControlReply {
        const SET_CONFIGURATION: u8 = 0x09;
        let class_to_comm =
            setup.kind() == 1 && setup.recipient() == 1 && setup.index == COMM_INTERFACE;
        match setup.request {
            SET_CONFIGURATION if setup.kind() == 0 && setup.recipient() == 0 => {
                self.lock().configured = setup.value == 1;
                ControlReply::Ack
            }
            SET_LINE_CODING if class_to_comm => match <[u8; 7]>::try_from(data) {
                Ok(line) => {
                    self.lock().line = line;
                    ControlReply::Ack
                }
                Err(_) => ControlReply::Stall,
            },
            GET_LINE_CODING if class_to_comm => ControlReply::Data(self.lock().line.to_vec()),
            // wValue bit 0 is DTR, bit 1 RTS (PSTN 1.2 table 18).
            SET_CONTROL_LINE_STATE if class_to_comm => {
                let mut p = self.lock();
                p.dtr = setup.value & 1 != 0;
                p.rts = setup.value & 2 != 0;
                ControlReply::Ack
            }
            // wValue is the break's length in ms; 0 ends one (PSTN 1.2 §6.3.13).
            SEND_BREAK if class_to_comm => {
                if setup.value != 0 {
                    self.lock().breaks += 1;
                }
                ControlReply::Ack
            }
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
        let mut p = self.lock();
        // The notification endpoint answers only when a line changes; until then the host's
        // transfer stays queued, as on hardware.
        if ep == NOTIFY_EP as u32 {
            let mut notice = p.notices.pop_front()?;
            notice.truncate(max_len);
            return Some(notice);
        }
        if ep != DATA_IN_EP as u32 {
            return None;
        }
        if p.outbox.is_empty() {
            return None;
        }
        let n = p.outbox.len().min(max_len);
        p.delivered += n as u64;
        Some(p.outbox.drain(..n).collect())
    }

    fn unpoll_in(&self, ep: u32, data: Vec<u8>) {
        let mut p = self.lock();
        if ep == NOTIFY_EP as u32 {
            p.notices.push_front(data);
        } else if ep == DATA_IN_EP as u32 {
            p.delivered -= data.len() as u64;
            data.into_iter().rev().for_each(|b| p.outbox.push_front(b));
        }
    }

    fn has_in(&self, ep: u32) -> bool {
        ep == DATA_IN_EP as u32 || ep == NOTIFY_EP as u32
    }

    fn ready(&self) -> &Notify {
        &self.ready
    }

    fn has_out(&self, ep: u32) -> bool {
        ep == DATA_OUT_EP as u32
    }

    fn bulk_out(&self, _ep: u32, data: &[u8]) -> bool {
        self.inbox().push(data);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Bytes the host discarded are sent again, first, and counted once.
    #[test]
    fn discarded_bytes_are_sent_again() {
        let dev = CdcAcm::new(identity());
        dev.send(b"hello");
        let first = dev.poll_in(DATA_IN_EP as u32, 3).unwrap();
        dev.unpoll_in(DATA_IN_EP as u32, first);
        assert_eq!(dev.poll_in(DATA_IN_EP as u32, 64).unwrap(), b"hello");
        assert_eq!(dev.lock().delivered, 5);
    }
    use crate::server::{serve, testing::*};
    use crate::usbip::cmd_submit;
    use tokio::io::AsyncWriteExt;

    fn identity() -> Identity {
        Identity {
            vendor_id: 0x1209,
            product_id: 0x0008,
            bcd_device: 0x0100,
            manufacturer: "agent-hardware".into(),
            product: "Serial".into(),
            serial: "AH-serial1".into(),
        }
    }

    #[test]
    fn descriptor_layout() {
        let (device, config) = descriptors(&identity());
        assert_eq!(&device[4..7], &[0xEF, 0x02, 0x01]);
        assert_eq!(
            u16::from_le_bytes([config[2], config[3]]) as usize,
            config.len()
        );
        assert_eq!(config[4], 2, "two interfaces");
        // Walk the descriptors: each length byte must land on the next one exactly.
        let mut at = 0;
        let mut kinds = Vec::new();
        while at < config.len() {
            kinds.push(config[at + 1]);
            at += config[at] as usize;
        }
        assert_eq!(at, config.len());
        assert_eq!(
            kinds,
            vec![0x02, 0x0B, 0x04, 0x24, 0x24, 0x24, 0x24, 0x05, 0x04, 0x05, 0x05]
        );
    }

    #[tokio::test]
    async fn bytes_both_ways_and_line_settings() {
        let dev = CdcAcm::new(identity());
        let (mut host, ours) = tokio::io::duplex(1 << 16);
        tokio::spawn(serve(ours, dev.clone()));

        // 115200 8E2, as a host program would set before opening the port.
        let mut line = 115_200u32.to_le_bytes().to_vec();
        line.extend_from_slice(&[2, 2, 8]);
        let r = control_out(
            &mut host,
            1,
            [0x21, SET_LINE_CODING, 0, 0, 0, 0, 7, 0],
            &line,
        )
        .await;
        assert_eq!(r.status, 0);
        let r = control_in(&mut host, 2, [0xA1, GET_LINE_CODING, 0, 0, 0, 0, 7, 0]).await;
        assert_eq!(r.data, line);
        let r = control_out(
            &mut host,
            3,
            [0x21, SET_CONTROL_LINE_STATE, 3, 0, 0, 0, 0, 0],
            &[],
        )
        .await;
        assert_eq!(r.status, 0);
        let v = dev.view();
        assert_eq!(v.line.summary(), "115200 8E2");
        assert!(v.dtr && v.rts);

        // Host to device.
        host.write_all(&cmd_submit(
            4,
            false,
            DATA_OUT_EP as u32,
            4,
            [0; 8],
            b"AT\r\n",
        ))
        .await
        .unwrap();
        assert_eq!(reply_dir(&mut host, false).await.status, 0);
        assert_eq!(dev.inbox().unread(), b"AT\r\n");

        // Device to host: a read waits until the agent sends, then gets at most its length.
        host.write_all(&cmd_submit(5, true, DATA_IN_EP as u32, 64, [0; 8], &[]))
            .await
            .unwrap();
        dev.send(&[b'x'; 100]);
        let r = reply_dir(&mut host, true).await;
        assert_eq!((r.seqnum, r.data.len()), (5, 64));
        host.write_all(&cmd_submit(6, true, DATA_IN_EP as u32, 64, [0; 8], &[]))
            .await
            .unwrap();
        assert_eq!(reply_dir(&mut host, true).await.data.len(), 36);
        let v = dev.view();
        assert_eq!(
            (v.received, v.unread, v.delivered, v.pending),
            (4, 4, 100, 0)
        );
    }

    #[tokio::test]
    async fn line_state_notifications() {
        let dev = CdcAcm::new(identity());
        let (mut host, ours) = tokio::io::duplex(1 << 16);
        tokio::spawn(serve(ours, dev.clone()));

        // Carrier and DSR up, then a break: three notifications, the break's bit set once.
        dev.signal(
            ModemLines {
                dcd: true,
                dsr: true,
                ri: false,
            },
            &[LineEvent::Break],
        )
        .unwrap();
        assert_eq!(dev.view().notices_pending, 3);
        let mut states = Vec::new();
        for seq in 1..=3 {
            host.write_all(&cmd_submit(seq, true, NOTIFY_EP as u32, 16, [0; 8], &[]))
                .await
                .unwrap();
            let r = reply_dir(&mut host, true).await;
            assert_eq!(
                &r.data[..8],
                &[0xA1, 0x20, 0, 0, 0, 0, 2, 0],
                "SERIAL_STATE to interface 0"
            );
            states.push(u16::from_le_bytes([r.data[8], r.data[9]]));
        }
        assert_eq!(states, vec![0b011, 0b111, 0b011]);

        // Setting the same lines again says nothing; dropping carrier does.
        dev.signal(
            ModemLines {
                dcd: true,
                dsr: true,
                ri: false,
            },
            &[],
        )
        .unwrap();
        assert_eq!(dev.view().notices_pending, 0);
        dev.signal(
            ModemLines {
                dcd: false,
                dsr: true,
                ri: true,
            },
            &[],
        )
        .unwrap();
        host.write_all(&cmd_submit(4, true, NOTIFY_EP as u32, 16, [0; 8], &[]))
            .await
            .unwrap();
        let r = reply_dir(&mut host, true).await;
        assert_eq!(
            u16::from_le_bytes([r.data[8], r.data[9]]),
            STATE_DSR | STATE_RING
        );
    }
}
