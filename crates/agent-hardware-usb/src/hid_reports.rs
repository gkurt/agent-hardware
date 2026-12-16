//! What HID functions built from numbered reports share (USB HID 1.11): the sensor hub and the
//! battery. Each keeps its values in its own state and hands this module its report bytes;
//! this module answers the standard and HID class requests and carries input reports to the
//! host.

use crate::descriptors::{self, HidInterface, Identity};
use crate::server::{standard, ControlReply, Setup};
use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard};
use tokio::sync::Notify;

/// HID 1.11 §7.2.1: the report type in GET_REPORT and SET_REPORT's wValue high byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportKind {
    Input,
    Output,
    Feature,
}

/// A GET_REPORT or SET_REPORT for the function to answer.
#[derive(Debug)]
pub enum ReportRequest<'a> {
    Get {
        kind: ReportKind,
        id: u8,
    },
    /// `data` starts with the report ID, as a numbered report does on the wire.
    Set {
        kind: ReportKind,
        id: u8,
        data: &'a [u8],
    },
}

/// A HID report descriptor, item by item (HID 1.11 §6.2.2). Each method appends one short
/// item in the fewest bytes that hold its value.
#[derive(Debug, Default)]
pub struct Items(pub Vec<u8>);

// Item prefixes: tag and type, with the size bits left 0.
const INPUT: u8 = 0x80;
const OUTPUT: u8 = 0x90;
const FEATURE: u8 = 0xB0;
const COLLECTION: u8 = 0xA0;
const END_COLLECTION: u8 = 0xC0;
const USAGE_PAGE: u8 = 0x04;
const LOGICAL_MIN: u8 = 0x14;
const LOGICAL_MAX: u8 = 0x24;
const UNIT_EXPONENT: u8 = 0x54;
const UNIT: u8 = 0x64;
const REPORT_SIZE: u8 = 0x74;
const REPORT_ID: u8 = 0x84;
const REPORT_COUNT: u8 = 0x94;
const USAGE: u8 = 0x08;

/// Collection types (HID 1.11 §6.2.2.6).
pub const PHYSICAL: u8 = 0x00;
pub const APPLICATION: u8 = 0x01;
pub const LOGICAL: u8 = 0x02;

/// Main item flags (HID 1.11 §6.2.2.5): bit 0 constant, bit 1 variable (else array).
pub const DATA_ARRAY: u8 = 0x00;
pub const DATA_VAR: u8 = 0x02;
pub const CONST_VAR: u8 = 0x03;

impl Items {
    fn unsigned(&mut self, prefix: u8, v: u32) -> &mut Self {
        match v {
            0..=0xFF => self.0.extend_from_slice(&[prefix | 1, v as u8]),
            0x100..=0xFFFF => {
                self.0.push(prefix | 2);
                self.0.extend_from_slice(&(v as u16).to_le_bytes());
            }
            _ => {
                self.0.push(prefix | 3);
                self.0.extend_from_slice(&v.to_le_bytes());
            }
        }
        self
    }

    /// Logical bounds are signed: 255 takes two bytes, as one byte 0xFF would read -1.
    fn signed(&mut self, prefix: u8, v: i32) -> &mut Self {
        if let Ok(b) = i8::try_from(v) {
            self.0.extend_from_slice(&[prefix | 1, b as u8]);
        } else if let Ok(w) = i16::try_from(v) {
            self.0.push(prefix | 2);
            self.0.extend_from_slice(&w.to_le_bytes());
        } else {
            self.0.push(prefix | 3);
            self.0.extend_from_slice(&v.to_le_bytes());
        }
        self
    }

    pub fn usage_page(&mut self, page: u16) -> &mut Self {
        self.unsigned(USAGE_PAGE, page as u32)
    }
    pub fn usage(&mut self, usage: u16) -> &mut Self {
        self.unsigned(USAGE, usage as u32)
    }
    pub fn collection(&mut self, kind: u8) -> &mut Self {
        self.0.extend_from_slice(&[COLLECTION | 1, kind]);
        self
    }
    pub fn end(&mut self) -> &mut Self {
        self.0.push(END_COLLECTION);
        self
    }
    pub fn logical(&mut self, min: i32, max: i32) -> &mut Self {
        self.signed(LOGICAL_MIN, min).signed(LOGICAL_MAX, max)
    }
    /// A power of ten, as a two's complement nibble: what Windows reads, and Linux accepts
    /// beside the plain integer the spec's wording suggests (hid-core.c, Unit Exponent).
    pub fn unit_exponent(&mut self, e: i8) -> &mut Self {
        self.0
            .extend_from_slice(&[UNIT_EXPONENT | 1, (e as u8) & 0x0F]);
        self
    }
    pub fn unit(&mut self, unit: u32) -> &mut Self {
        self.unsigned(UNIT, unit)
    }
    /// Size in bits and count of the fields that follow.
    pub fn fields(&mut self, size: u8, count: u8) -> &mut Self {
        self.0
            .extend_from_slice(&[REPORT_SIZE | 1, size, REPORT_COUNT | 1, count]);
        self
    }
    pub fn report_id(&mut self, id: u8) -> &mut Self {
        self.0.extend_from_slice(&[REPORT_ID | 1, id]);
        self
    }
    pub fn input(&mut self, flags: u8) -> &mut Self {
        self.0.extend_from_slice(&[INPUT | 1, flags]);
        self
    }
    pub fn output(&mut self, flags: u8) -> &mut Self {
        self.0.extend_from_slice(&[OUTPUT | 1, flags]);
        self
    }
    pub fn feature(&mut self, flags: u8) -> &mut Self {
        self.0.extend_from_slice(&[FEATURE | 1, flags]);
        self
    }
}

/// Input reports beyond this many waiting are a host that stopped polling.
const MAX_QUEUED: usize = 64;

/// The interrupt OUT endpoint of a shell made [`HidShell::with_out`].
pub const OUT_ENDPOINT: u8 = 2;

struct Pipe {
    configured: bool,
    queue: VecDeque<Vec<u8>>,
    delivered: u64,
}

/// A HID interface with an interrupt IN endpoint (and an OUT one where the function asks for
/// it), the descriptors that announce it, and the input reports waiting for the host.
pub struct HidShell {
    identity: Identity,
    interface: HidInterface,
    device_descriptor: Vec<u8>,
    configuration: Vec<u8>,
    report_descriptor: Vec<u8>,
    /// String descriptors past the three every device has (manufacturer, product, serial),
    /// numbered from 4, for reports that name a string by index.
    strings: Vec<String>,
    pipe: Mutex<Pipe>,
    ready: Notify,
}

impl HidShell {
    /// `interval` is the endpoint's polling interval in milliseconds (full speed frames).
    pub fn new(
        identity: Identity,
        report_descriptor: Vec<u8>,
        interval: u8,
        strings: Vec<String>,
    ) -> Self {
        Self::build(identity, report_descriptor, interval, strings, None)
    }

    /// A shell with interrupt OUT endpoint [`OUT_ENDPOINT`] too, whose transfers the function
    /// takes in its own [`crate::Function::bulk_out`]: a game controller's, whose driver
    /// sends rumble and lights there and nowhere else.
    pub fn with_out(
        identity: Identity,
        report_descriptor: Vec<u8>,
        interval: u8,
        bcd_device: u16,
    ) -> Self {
        let mut shell = Self::build(
            identity,
            report_descriptor,
            interval,
            Vec::new(),
            Some(OUT_ENDPOINT),
        );
        shell.device_descriptor[12..14].copy_from_slice(&bcd_device.to_le_bytes());
        shell
    }

    /// A shell whose HID interface is one of several: the device and configuration descriptors
    /// are the function's own, and name interrupt endpoint `endpoint` both IN and OUT for it.
    pub fn composite(
        identity: Identity,
        report_descriptor: Vec<u8>,
        endpoint: u8,
        device_descriptor: Vec<u8>,
        configuration: Vec<u8>,
    ) -> Self {
        let mut shell = Self::build(identity, report_descriptor, 1, Vec::new(), Some(endpoint));
        shell.interface.endpoint = endpoint;
        shell.device_descriptor = device_descriptor;
        shell.configuration = configuration;
        shell
    }

    fn build(
        identity: Identity,
        report_descriptor: Vec<u8>,
        interval: u8,
        strings: Vec<String>,
        out_endpoint: Option<u8>,
    ) -> Self {
        let interface = HidInterface {
            subclass: 0,
            protocol: 0,
            report_descriptor_len: report_descriptor.len() as u16,
            endpoint: 1,
            max_packet: 64,
            interval,
            out_endpoint,
        };
        HidShell {
            device_descriptor: descriptors::device(&identity, 64, 0, 0, 0),
            configuration: descriptors::hid_configuration(&interface),
            identity,
            interface,
            report_descriptor,
            strings,
            pipe: Mutex::new(Pipe {
                configured: false,
                queue: VecDeque::new(),
                delivered: 0,
            }),
            ready: Notify::new(),
        }
    }

    pub fn identity(&self) -> &Identity {
        &self.identity
    }

    pub fn report_descriptor(&self) -> &[u8] {
        &self.report_descriptor
    }

    fn lock(&self) -> MutexGuard<'_, Pipe> {
        self.pipe.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn configured(&self) -> bool {
        self.lock().configured
    }

    /// Input reports the host has taken since attach.
    pub fn delivered(&self) -> u64 {
        self.lock().delivered
    }

    /// Queue an input report, replacing one with the same report ID that the host has not
    /// taken yet. These reports carry levels, not events: a host that stops polling (no
    /// program has the device open) should find the newest value when it starts again, not a
    /// backlog of old ones.
    pub fn push_latest(&self, report: Vec<u8>) {
        {
            let mut pipe = self.lock();
            match pipe.queue.iter_mut().find(|r| r.first() == report.first()) {
                Some(waiting) => *waiting = report,
                None => {
                    if pipe.queue.len() >= MAX_QUEUED {
                        pipe.queue.pop_front();
                    }
                    pipe.queue.push_back(report);
                }
            }
        }
        self.ready.notify_one();
    }

    /// Queue an input report behind those waiting. A game controller's reports carry
    /// presses: a press and its release are both seen, even within one polling interval.
    pub fn push(&self, report: Vec<u8>) {
        {
            let mut pipe = self.lock();
            if pipe.queue.len() >= MAX_QUEUED {
                pipe.queue.pop_front();
            }
            pipe.queue.push_back(report);
        }
        self.ready.notify_one();
    }

    /// Whether the host has an input report still to take.
    pub fn pending(&self) -> bool {
        !self.lock().queue.is_empty()
    }

    pub fn has_out(&self, ep: u32) -> bool {
        self.interface
            .out_endpoint
            .is_some_and(|out| u32::from(out) == ep)
    }

    /// Answer a control transfer: descriptors, configuration and the HID class requests here,
    /// GET_REPORT and SET_REPORT by `reports`.
    pub fn control(
        &self,
        setup: Setup,
        data: &[u8],
        reports: impl FnOnce(ReportRequest) -> ControlReply,
    ) -> ControlReply {
        const SET_CONFIGURATION: u8 = 0x09;
        const GET_DESCRIPTOR: u8 = 0x06;
        if let Some(reply) = class_request(setup, data, &self.report_descriptor, reports) {
            return reply;
        }
        match (setup.kind(), setup.recipient(), setup.request) {
            (0, 0, SET_CONFIGURATION) => {
                self.lock().configured = setup.value == 1;
                ControlReply::Ack
            }
            (0, 0, GET_DESCRIPTOR)
                if setup.value.to_le_bytes()[1] == descriptors::DT_STRING
                    && setup.value.to_le_bytes()[0] > 3 =>
            {
                let index = setup.value.to_le_bytes()[0] as usize - 4;
                match self.strings.get(index) {
                    Some(text) => {
                        let units: Vec<u16> = text.encode_utf16().take(126).collect();
                        let mut d = vec![(2 + units.len() * 2) as u8, descriptors::DT_STRING];
                        units
                            .iter()
                            .for_each(|u| d.extend_from_slice(&u.to_le_bytes()));
                        ControlReply::Data(d)
                    }
                    None => ControlReply::Stall,
                }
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

    pub fn poll_in(&self, ep: u32, max_len: usize) -> Option<Vec<u8>> {
        if ep != self.interface.endpoint as u32 {
            return None;
        }
        let mut pipe = self.lock();
        let mut report = pipe.queue.pop_front()?;
        pipe.delivered += 1;
        report.truncate(max_len);
        Some(report)
    }

    /// A report the host discarded (`Function::unpoll_in`): first in line again, and not
    /// delivered.
    pub fn unpoll_in(&self, ep: u32, report: Vec<u8>) {
        if ep != self.interface.endpoint as u32 {
            return;
        }
        let mut pipe = self.lock();
        pipe.queue.push_front(report);
        pipe.delivered -= 1;
    }

    pub fn has_in(&self, ep: u32) -> bool {
        ep == self.interface.endpoint as u32
    }

    pub fn ready(&self) -> &Notify {
        &self.ready
    }
}

/// A request to a HID interface (HID 1.11 §7): its class descriptors and the class requests,
/// with GET_REPORT and SET_REPORT answered by `reports`. `None` for any other request, which
/// the device answers itself (it may hold more interfaces than this one: the headset).
pub fn class_request(
    setup: Setup,
    data: &[u8],
    report_descriptor: &[u8],
    reports: impl FnOnce(ReportRequest) -> ControlReply,
) -> Option<ControlReply> {
    const GET_DESCRIPTOR: u8 = 0x06;
    const GET_REPORT: u8 = 0x01;
    const GET_IDLE: u8 = 0x02;
    const GET_PROTOCOL: u8 = 0x03;
    const SET_REPORT: u8 = 0x09;
    const SET_IDLE: u8 = 0x0A;
    const SET_PROTOCOL: u8 = 0x0B;
    let kind = |value: u16| match value.to_le_bytes()[1] {
        1 => Some(ReportKind::Input),
        2 => Some(ReportKind::Output),
        3 => Some(ReportKind::Feature),
        _ => None,
    };
    Some(match (setup.kind(), setup.recipient(), setup.request) {
        (0, 1, GET_DESCRIPTOR) => match setup.value.to_le_bytes()[1] {
            descriptors::DT_HID_REPORT => ControlReply::Data(report_descriptor.to_vec()),
            descriptors::DT_HID => ControlReply::Data(
                descriptors::hid_descriptor(report_descriptor.len() as u16).to_vec(),
            ),
            _ => ControlReply::Stall,
        },
        (1, 1, GET_REPORT) => match kind(setup.value) {
            Some(k) => reports(ReportRequest::Get {
                kind: k,
                id: setup.value.to_le_bytes()[0],
            }),
            None => ControlReply::Stall,
        },
        (1, 1, SET_REPORT) => match kind(setup.value) {
            Some(k) => reports(ReportRequest::Set {
                kind: k,
                id: setup.value.to_le_bytes()[0],
                data,
            }),
            None => ControlReply::Stall,
        },
        (1, 1, GET_IDLE) => ControlReply::Data(vec![0]),
        (1, 1, GET_PROTOCOL) => ControlReply::Data(vec![1]),
        (1, 1, SET_IDLE | SET_PROTOCOL) => ControlReply::Ack,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn items_take_the_fewest_bytes() {
        let mut i = Items::default();
        i.usage_page(0x20)
            .usage(0x0453)
            .logical(0, 255)
            .logical(-1, i32::MAX)
            .unit_exponent(-3)
            .unit(0x1001);
        assert_eq!(
            i.0,
            vec![
                0x05, 0x20, // usage page
                0x0A, 0x53, 0x04, // usage, two bytes
                0x15, 0x00, 0x26, 0xFF, 0x00, // 0..255: 255 needs two bytes
                0x15, 0xFF, 0x27, 0xFF, 0xFF, 0xFF, 0x7F, // -1..i32::MAX
                0x55, 0x0D, // 10^-3
                0x66, 0x01, 0x10, // seconds
            ]
        );
    }
}
