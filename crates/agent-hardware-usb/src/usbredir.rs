//! Serving a [`Function`] over usbredir, the protocol of QEMU's `usb-redir` device (and SPICE),
//! so a VM's guest sees the device on its own USB controller and binds its own driver.
//!
//! The protocol is spice's `usbredirproto.h` (version 0.7+): every packet is a little-endian
//! header `{type, length, id}`, a fixed type-specific header, then data. The id is 32 bits in
//! the hellos and 64 bits after them when both sides offer `usb_redir_cap_64bits_ids`, which
//! QEMU requires for a device on its xHCI controller. We are the "usb-host"
//! side (the one with the device); QEMU is the "usb-guest" side. Unlike USB/IP, standard
//! requests that change device state travel as their own packets (`set_configuration`,
//! `set_alt_setting`), and interrupt and isochronous IN data is pushed by the device once the
//! guest starts the endpoint, rather than asked for transfer by transfer.

use crate::descriptors;
use crate::server::{ControlReply, Function, Setup};
use crate::Speed;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio::time::Instant;

const HEADER_LEN: usize = 12;
const WIDE_HEADER_LEN: usize = 16;
/// No packet the guest side sends is near this; a larger length means a broken stream.
const MAX_PACKET: usize = 64 * 1024 * 1024;
const ISO_SLACK: Duration = Duration::from_millis(20);
const VERSION: &str = concat!("agent-hardware ", env!("CARGO_PKG_VERSION"));

// Packet types, usbredirproto.h.
const HELLO: u32 = 0;
const DEVICE_CONNECT: u32 = 1;
const RESET: u32 = 3;
const INTERFACE_INFO: u32 = 4;
const EP_INFO: u32 = 5;
const SET_CONFIGURATION: u32 = 6;
const GET_CONFIGURATION: u32 = 7;
const CONFIGURATION_STATUS: u32 = 8;
const SET_ALT_SETTING: u32 = 9;
const GET_ALT_SETTING: u32 = 10;
const ALT_SETTING_STATUS: u32 = 11;
const START_ISO_STREAM: u32 = 12;
const STOP_ISO_STREAM: u32 = 13;
const ISO_STREAM_STATUS: u32 = 14;
const START_INTERRUPT_RECEIVING: u32 = 15;
const STOP_INTERRUPT_RECEIVING: u32 = 16;
const INTERRUPT_RECEIVING_STATUS: u32 = 17;
const CANCEL_DATA_PACKET: u32 = 21;
const CONTROL_PACKET: u32 = 100;
const BULK_PACKET: u32 = 101;
const ISO_PACKET: u32 = 102;
const INTERRUPT_PACKET: u32 = 103;

// Status codes.
const SUCCESS: u8 = 0;
const CANCELLED: u8 = 1;
const INVAL: u8 = 2;
const STALL: u8 = 4;

// Capability bits.
const CAP_CONNECT_DEVICE_VERSION: u32 = 1;
const CAP_EP_INFO_MAX_PACKET_SIZE: u32 = 4;
const CAP_64BITS_IDS: u32 = 5;
const CAP_32BITS_BULK_LENGTH: u32 = 6;
const OUR_CAPS: u32 = (1 << CAP_CONNECT_DEVICE_VERSION)
    | (1 << CAP_EP_INFO_MAX_PACKET_SIZE)
    | (1 << CAP_64BITS_IDS)
    | (1 << CAP_32BITS_BULK_LENGTH);

/// One packet: type, id, and everything after the header (type header and data).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packet {
    pub kind: u32,
    pub id: u64,
    pub body: Vec<u8>,
}

/// A packet with a 32-bit id, or a 64-bit one if `wide`.
pub fn encode(kind: u32, id: u64, body: &[u8], wide: bool) -> Vec<u8> {
    let mut m = Vec::with_capacity(WIDE_HEADER_LEN + body.len());
    m.extend_from_slice(&kind.to_le_bytes());
    m.extend_from_slice(&(body.len() as u32).to_le_bytes());
    if wide {
        m.extend_from_slice(&id.to_le_bytes());
    } else {
        m.extend_from_slice(&(id as u32).to_le_bytes());
    }
    m.extend_from_slice(body);
    m
}

pub async fn read_packet<R: AsyncRead + Unpin>(
    r: &mut R,
    wide: bool,
) -> std::io::Result<Option<Packet>> {
    let mut h = [0u8; WIDE_HEADER_LEN];
    let h = &mut h[..if wide { WIDE_HEADER_LEN } else { HEADER_LEN }];
    match r.read_exact(h).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let le = |at: usize| u32::from_le_bytes([h[at], h[at + 1], h[at + 2], h[at + 3]]);
    let len = le(4) as usize;
    if len > MAX_PACKET {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("usbredir packet of {len} bytes"),
        ));
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body).await?;
    let id = if wide {
        le(8) as u64 | (le(12) as u64) << 32
    } else {
        le(8) as u64
    };
    Ok(Some(Packet {
        kind: le(0),
        id,
        body,
    }))
}

/// The hello packet: a 64-byte version string, then capability words.
pub fn hello(caps: u32) -> Vec<u8> {
    let mut body = [0u8; 64].to_vec();
    body[..VERSION.len()].copy_from_slice(VERSION.as_bytes());
    body.extend_from_slice(&caps.to_le_bytes());
    encode(HELLO, 0, &body, false)
}

/// Endpoint index in usbredir's 32-entry tables: OUT endpoints 0-15, IN endpoints 16-31.
fn ep_index(address: u8) -> usize {
    (((address & 0x80) >> 3) | (address & 0x0F)) as usize
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Endpoint {
    address: u8,
    /// bmAttributes transfer type: 0 control, 1 isochronous, 2 bulk, 3 interrupt.
    kind: u8,
    interval: u8,
    interface: u8,
    /// wMaxPacketSize as in the descriptor, multiplier bits included.
    max_packet: u16,
}

impl Endpoint {
    /// Bytes per (micro)frame: size times the high-bandwidth multiplier (USB 2.0 §9.6.6).
    fn bytes_per_packet(&self) -> usize {
        (self.max_packet & 0x7FF) as usize * (1 + ((self.max_packet >> 11) & 3) as usize)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Interface {
    number: u8,
    class: u8,
    subclass: u8,
    protocol: u8,
}

/// The interfaces and endpoints of `configuration` with each interface at its current
/// alternate setting (USB 2.0 §9.6.3-9.6.6).
fn layout(configuration: &[u8], alts: &BTreeMap<u8, u8>) -> (Vec<Interface>, Vec<Endpoint>) {
    let mut interfaces = Vec::new();
    let mut endpoints = Vec::new();
    let mut current: Option<(u8, bool)> = None;
    let mut at = 0;
    while at + 2 <= configuration.len() {
        let len = configuration[at] as usize;
        if len < 2 || at + len > configuration.len() {
            break;
        }
        let d = &configuration[at..at + len];
        match d[1] {
            descriptors::DT_INTERFACE if len >= 9 => {
                let (number, alt) = (d[2], d[3]);
                let active = alts.get(&number).copied().unwrap_or(0) == alt;
                current = Some((number, active));
                if active {
                    interfaces.push(Interface {
                        number,
                        class: d[5],
                        subclass: d[6],
                        protocol: d[7],
                    });
                }
            }
            descriptors::DT_ENDPOINT if len >= 7 => {
                if let Some((interface, true)) = current {
                    endpoints.push(Endpoint {
                        address: d[2],
                        kind: d[3] & 3,
                        interval: d[6],
                        interface,
                        max_packet: u16::from_le_bytes([d[4], d[5]]),
                    });
                }
            }
            _ => {}
        }
        at += len;
    }
    (interfaces, endpoints)
}

fn interface_info(interfaces: &[Interface], wide: bool) -> Vec<u8> {
    let mut b = vec![0u8; 4 + 4 * 32];
    b[..4].copy_from_slice(&(interfaces.len() as u32).to_le_bytes());
    for (i, f) in interfaces.iter().take(32).enumerate() {
        b[4 + i] = f.number;
        b[4 + 32 + i] = f.class;
        b[4 + 64 + i] = f.subclass;
        b[4 + 96 + i] = f.protocol;
    }
    encode(INTERFACE_INFO, 0, &b, wide)
}

/// `type[32] interval[32] interface[32]`, plus `max_packet_size[32]` when both sides have
/// `ep_info_max_packet_size`. Endpoint 0 is control in both directions; the rest are
/// invalid (255) unless the configuration has them.
fn ep_info(endpoints: &[Endpoint], with_max_packet: bool, max_packet0: u16, wide: bool) -> Vec<u8> {
    let mut kind = [255u8; 32];
    let mut interval = [0u8; 32];
    let mut interface = [0u8; 32];
    let mut max = [0u16; 32];
    for i in [0, 16] {
        kind[i] = 0;
        max[i] = max_packet0;
    }
    for e in endpoints {
        let i = ep_index(e.address);
        kind[i] = e.kind;
        interval[i] = e.interval;
        interface[i] = e.interface;
        max[i] = e.max_packet;
    }
    let mut b = Vec::with_capacity(160);
    b.extend_from_slice(&kind);
    b.extend_from_slice(&interval);
    b.extend_from_slice(&interface);
    if with_max_packet {
        for m in max {
            b.extend_from_slice(&m.to_le_bytes());
        }
    }
    encode(EP_INFO, 0, &b, wide)
}

fn get_descriptor<F: Function + ?Sized>(device: &F, kind: u8, len: u16) -> Vec<u8> {
    let setup = Setup {
        request_type: 0x80,
        request: 0x06,
        value: (kind as u16) << 8,
        index: 0,
        length: len,
    };
    match device.control(setup, &[]) {
        ControlReply::Data(d) => d,
        ControlReply::Ack | ControlReply::Stall => Vec::new(),
    }
}

/// A bulk IN request the guest is waiting on.
struct BulkIn {
    id: u64,
    ep: u8,
    len: usize,
}

struct IsoIn {
    next: Instant,
    bytes: usize,
}

struct Session<F: Function + ?Sized> {
    device: Arc<F>,
    configuration: Vec<u8>,
    max_packet0: u16,
    peer_caps: u32,
    config: u8,
    alts: BTreeMap<u8, u8>,
    endpoints: Vec<Endpoint>,
    pending: VecDeque<BulkIn>,
    interrupt_in: BTreeSet<u8>,
    iso_in: BTreeMap<u8, IsoIn>,
    next_id: u64,
    /// 64-bit ids, once both hellos are exchanged.
    wide: bool,
}

impl<F: Function + ?Sized> Session<F> {
    fn both(&self, cap: u32) -> bool {
        self.peer_caps & (1 << cap) != 0 && OUR_CAPS & (1 << cap) != 0
    }

    fn enc(&self, kind: u32, id: u64, body: &[u8]) -> Vec<u8> {
        encode(kind, id, body, self.wide)
    }

    fn id(&mut self) -> u64 {
        self.next_id = self.next_id.wrapping_add(1);
        self.next_id
    }

    /// Interface and endpoint info for the current configuration and alternate settings,
    /// sent at connection and after every change, as usbredirhost does.
    fn info(&mut self) -> Vec<u8> {
        let (interfaces, endpoints) = if self.config == 0 {
            (Vec::new(), Vec::new())
        } else {
            layout(&self.configuration, &self.alts)
        };
        self.endpoints = endpoints;
        let mut m = ep_info(
            &self.endpoints,
            self.both(CAP_EP_INFO_MAX_PACKET_SIZE),
            self.max_packet0,
            self.wide,
        );
        m.extend(interface_info(&interfaces, self.wide));
        m
    }

    fn endpoint(&self, address: u8) -> Option<Endpoint> {
        self.endpoints
            .iter()
            .copied()
            .find(|e| e.address == address)
    }

    fn device_connect(&self, speed: Speed) -> Vec<u8> {
        let d = get_descriptor(self.device.as_ref(), descriptors::DT_DEVICE, 18);
        let at = |i: usize| d.get(i).copied().unwrap_or(0);
        // usbredir speeds: 0 low, 1 full, 2 high, 3 super.
        let speed = match speed {
            Speed::Full => 1,
            Speed::High => 2,
        };
        let mut b = vec![speed, at(4), at(5), at(6), at(8), at(9), at(10), at(11)];
        if self.both(CAP_CONNECT_DEVICE_VERSION) {
            b.extend_from_slice(&[at(12), at(13)]);
        }
        self.enc(DEVICE_CONNECT, 0, &b)
    }

    fn bulk_header(&self, ep: u8, status: u8, len: usize) -> Vec<u8> {
        let mut b = vec![ep, status];
        b.extend_from_slice(&(len as u16).to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        if self.both(CAP_32BITS_BULK_LENGTH) {
            b.extend_from_slice(&((len >> 16) as u16).to_le_bytes());
        }
        b
    }

    fn standard(&self, request_type: u8, request: u8, value: u16, index: u16) -> bool {
        let setup = Setup {
            request_type,
            request,
            value,
            index,
            length: 0,
        };
        !matches!(self.device.control(setup, &[]), ControlReply::Stall)
    }

    /// Answer one packet from the guest side; returns what to send back.
    fn handle(&mut self, p: Packet) -> Vec<u8> {
        let b = &p.body;
        let byte = |i: usize| b.get(i).copied().unwrap_or(0);
        match p.kind {
            CONTROL_PACKET if b.len() >= 10 => {
                let setup = Setup {
                    request_type: b[2],
                    request: b[1],
                    value: u16::from_le_bytes([b[4], b[5]]),
                    index: u16::from_le_bytes([b[6], b[7]]),
                    length: u16::from_le_bytes([b[8], b[9]]),
                };
                let (status, data) = match self.device.control(setup, &b[10..]) {
                    ControlReply::Data(mut d) => {
                        d.truncate(setup.length as usize);
                        (SUCCESS, d)
                    }
                    ControlReply::Ack => (SUCCESS, Vec::new()),
                    ControlReply::Stall => (STALL, Vec::new()),
                };
                // OUT transfers report how much was taken; IN transfers carry the data.
                let actual = if setup.request_type & 0x80 != 0 {
                    data.len()
                } else if status == SUCCESS {
                    b.len() - 10
                } else {
                    0
                };
                let mut r = b[..10].to_vec();
                r[3] = status;
                r[8..10].copy_from_slice(&(actual as u16).to_le_bytes());
                r.extend_from_slice(&data);
                self.enc(CONTROL_PACKET, p.id, &r)
            }
            BULK_PACKET if b.len() >= 8 => {
                let ep = b[0];
                let header = if self.both(CAP_32BITS_BULK_LENGTH) && b.len() >= 10 {
                    10
                } else {
                    8
                };
                let mut len = u16::from_le_bytes([b[2], b[3]]) as usize;
                if header == 10 {
                    len |= (u16::from_le_bytes([b[8], b[9]]) as usize) << 16;
                }
                if ep & 0x80 != 0 {
                    if self.device.has_in((ep & 0x0F) as u32) {
                        self.pending.push_back(BulkIn { id: p.id, ep, len });
                        Vec::new()
                    } else {
                        self.enc(BULK_PACKET, p.id, &self.bulk_header(ep, STALL, 0))
                    }
                } else {
                    let data = &b[header.min(b.len())..];
                    let ok = self.device.has_out((ep & 0x0F) as u32)
                        && self.device.bulk_out((ep & 0x0F) as u32, data);
                    let (status, n) = if ok {
                        (SUCCESS, data.len())
                    } else {
                        (STALL, 0)
                    };
                    self.enc(BULK_PACKET, p.id, &self.bulk_header(ep, status, n))
                }
            }
            INTERRUPT_PACKET if b.len() >= 4 => {
                // Interrupt OUT: a HID output report sent by endpoint instead of SET_REPORT.
                let ep = b[0];
                let ok = self.device.has_out((ep & 0x0F) as u32)
                    && self.device.bulk_out((ep & 0x0F) as u32, &b[4..]);
                let n = if ok { b.len() - 4 } else { 0 };
                let mut r = vec![ep, if ok { SUCCESS } else { STALL }];
                r.extend_from_slice(&(n as u16).to_le_bytes());
                self.enc(INTERRUPT_PACKET, p.id, &r)
            }
            ISO_PACKET if b.len() >= 4 => {
                // Isochronous OUT: QEMU sends each packet as the guest's controller plays it,
                // so it is already paced; no reply is expected.
                let ep = b[0];
                if ep & 0x80 == 0 && self.device.has_iso_out((ep & 0x0F) as u32) {
                    self.device.iso_out((ep & 0x0F) as u32, &[&b[4..]]);
                }
                Vec::new()
            }
            CANCEL_DATA_PACKET => {
                // Only a bulk IN can still be waiting; anything else was answered already.
                match self.pending.iter().position(|q| q.id == p.id) {
                    Some(i) => {
                        let q = self.pending.remove(i).expect("index in range");
                        self.enc(BULK_PACKET, q.id, &self.bulk_header(q.ep, CANCELLED, 0))
                    }
                    None => Vec::new(),
                }
            }
            SET_CONFIGURATION => {
                let config = byte(0);
                let ok = self.standard(0x00, 0x09, config as u16, 0);
                let mut m = self.enc(
                    CONFIGURATION_STATUS,
                    p.id,
                    &[
                        if ok { SUCCESS } else { STALL },
                        if ok { config } else { self.config },
                    ],
                );
                if ok {
                    self.config = config;
                    self.alts.clear();
                    self.pending.clear();
                    self.interrupt_in.clear();
                    self.iso_in.clear();
                    m.extend(self.info());
                }
                m
            }
            GET_CONFIGURATION => self.enc(CONFIGURATION_STATUS, p.id, &[SUCCESS, self.config]),
            SET_ALT_SETTING => {
                let (interface, alt) = (byte(0), byte(1));
                // A single-setting interface (HID, mass storage) takes alt 0 without a
                // SET_INTERFACE handler of its own (USB 2.0 §9.4.10).
                let ok = self.standard(0x01, 0x0B, alt as u16, interface as u16) || alt == 0;
                let mut m = self.enc(
                    ALT_SETTING_STATUS,
                    p.id,
                    &[if ok { SUCCESS } else { STALL }, interface, alt],
                );
                if ok {
                    self.alts.insert(interface, alt);
                    m.extend(self.info());
                }
                m
            }
            GET_ALT_SETTING => {
                let interface = byte(0);
                self.enc(
                    ALT_SETTING_STATUS,
                    p.id,
                    &[
                        SUCCESS,
                        interface,
                        self.alts.get(&interface).copied().unwrap_or(0),
                    ],
                )
            }
            START_INTERRUPT_RECEIVING => {
                let ep = byte(0);
                let ok = self.endpoint(ep).is_some_and(|e| e.kind == 3)
                    && self.device.has_in((ep & 0x0F) as u32);
                if ok {
                    self.interrupt_in.insert(ep);
                }
                self.enc(
                    INTERRUPT_RECEIVING_STATUS,
                    p.id,
                    &[if ok { SUCCESS } else { INVAL }, ep],
                )
            }
            STOP_INTERRUPT_RECEIVING => {
                let ep = byte(0);
                self.interrupt_in.remove(&ep);
                self.enc(INTERRUPT_RECEIVING_STATUS, p.id, &[SUCCESS, ep])
            }
            START_ISO_STREAM => {
                let ep = byte(0);
                let known = self.endpoint(ep).filter(|e| e.kind == 1);
                let ok = match known {
                    Some(e) if ep & 0x80 != 0 && self.device.has_iso_in((ep & 0x0F) as u32) => {
                        self.iso_in.insert(
                            ep,
                            IsoIn {
                                next: Instant::now(),
                                bytes: e.bytes_per_packet(),
                            },
                        );
                        true
                    }
                    Some(_) => ep & 0x80 == 0 && self.device.has_iso_out((ep & 0x0F) as u32),
                    None => false,
                };
                self.enc(
                    ISO_STREAM_STATUS,
                    p.id,
                    &[if ok { SUCCESS } else { INVAL }, ep],
                )
            }
            STOP_ISO_STREAM => {
                let ep = byte(0);
                self.iso_in.remove(&ep);
                self.enc(ISO_STREAM_STATUS, p.id, &[SUCCESS, ep])
            }
            RESET => {
                // A port reset: the guest enumerates the device again from scratch.
                self.standard(0x00, 0x09, 0, 0);
                self.config = 0;
                self.alts.clear();
                self.pending.clear();
                self.interrupt_in.clear();
                self.iso_in.clear();
                Vec::new()
            }
            // Filters, bulk streams, buffered bulk: never offered, so never asked for.
            _ => Vec::new(),
        }
    }

    /// Data the device has for the guest now: bulk IN answers, interrupt IN reports.
    fn drain(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        let mut blocked: Vec<u8> = Vec::new();
        let mut i = 0;
        while i < self.pending.len() {
            let ep = self.pending[i].ep;
            if blocked.contains(&ep) {
                i += 1;
                continue;
            }
            match self.device.poll_in((ep & 0x0F) as u32, self.pending[i].len) {
                Some(data) => {
                    let q = self.pending.remove(i).expect("index in range");
                    out.extend(self.enc(
                        BULK_PACKET,
                        q.id,
                        &[self.bulk_header(ep, SUCCESS, data.len()), data].concat(),
                    ));
                }
                None => {
                    blocked.push(ep);
                    i += 1;
                }
            }
        }
        for ep in self.interrupt_in.clone() {
            let max = self.endpoint(ep).map_or(64, |e| e.bytes_per_packet());
            while let Some(data) = self.device.poll_in((ep & 0x0F) as u32, max) {
                let mut b = vec![ep, SUCCESS];
                b.extend_from_slice(&(data.len() as u16).to_le_bytes());
                b.extend_from_slice(&data);
                let id = self.id();
                out.extend(self.enc(INTERRUPT_PACKET, id, &b));
            }
        }
        out
    }

    /// Isochronous IN packets whose time has come, one per packet time, as the device's own
    /// clock would send them.
    fn iso_due(&mut self, now: Instant) -> Vec<u8> {
        let packet_time = self.device.iso_packet_time();
        let mut out = Vec::new();
        let streams: Vec<u8> = self.iso_in.keys().copied().collect();
        for ep in streams {
            let Some(s) = self.iso_in.get_mut(&ep) else {
                continue;
            };
            if s.next + ISO_SLACK < now {
                s.next = now;
            }
            let mut due = 0;
            while s.next <= now {
                s.next += packet_time;
                due += 1;
            }
            let bytes = s.bytes;
            if due == 0 {
                continue;
            }
            let lengths = vec![bytes as u32; due];
            for data in self.device.iso_in((ep & 0x0F) as u32, &lengths) {
                let mut b = vec![ep, SUCCESS];
                b.extend_from_slice(&(data.len() as u16).to_le_bytes());
                b.extend_from_slice(&data);
                let id = self.id();
                out.extend(self.enc(ISO_PACKET, id, &b));
            }
        }
        out
    }
}

fn peer_caps(hello: &Packet) -> u32 {
    hello
        .body
        .get(64..68)
        .map_or(0, |c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
}

/// Serve `device` over a usbredir `stream` until the guest side closes it.
pub async fn serve_redir<S, F>(stream: S, device: Arc<F>, speed: Speed) -> std::io::Result<()>
where
    S: AsyncRead + AsyncWrite + Send + 'static,
    F: Function + ?Sized,
{
    let (mut rd, mut wr) = tokio::io::split(stream);
    wr.write_all(&hello(OUR_CAPS)).await?;

    let (tx, mut rx) = mpsc::channel::<std::io::Result<Packet>>(64);
    let reader = tokio::spawn(async move {
        let mut wide = false;
        loop {
            let item = match read_packet(&mut rd, wide).await {
                Ok(Some(p)) => {
                    if p.kind == HELLO {
                        wide = peer_caps(&p) & OUR_CAPS & (1 << CAP_64BITS_IDS) != 0;
                    }
                    Ok(p)
                }
                Ok(None) => break,
                Err(e) => Err(e),
            };
            let failed = item.is_err();
            if tx.send(item).await.is_err() || failed {
                break;
            }
        }
    });

    let configuration = get_descriptor(device.as_ref(), descriptors::DT_CONFIGURATION, 4096);
    let max_packet0 = get_descriptor(device.as_ref(), descriptors::DT_DEVICE, 18)
        .get(7)
        .copied()
        .unwrap_or(64) as u16;
    let mut ticker = device.tick_interval().map(|period| {
        let mut t = tokio::time::interval(period);
        t.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        t
    });
    let mut s = Session {
        device: device.clone(),
        configuration,
        max_packet0,
        peer_caps: 0,
        // Reported as configured, as a device the host side already set up; the guest's own
        // SET_CONFIGURATION follows during its enumeration.
        config: 1,
        alts: BTreeMap::new(),
        endpoints: Vec::new(),
        pending: VecDeque::new(),
        interrupt_in: BTreeSet::new(),
        iso_in: BTreeMap::new(),
        next_id: 0,
        wide: false,
    };
    let mut connected = false;

    let result = async {
        loop {
            if connected {
                let mut out = s.drain();
                out.extend(s.iso_due(Instant::now()));
                if !out.is_empty() {
                    wr.write_all(&out).await?;
                }
            }
            let next_iso = s.iso_in.values().map(|i| i.next).min();
            tokio::select! {
                p = rx.recv() => match p {
                    None => return Ok(()),
                    Some(Err(e)) => return Err(e),
                    Some(Ok(p)) if p.kind == HELLO => {
                        // Packet layouts depend on both sides' capabilities, so the device is
                        // described only once the peer's are known.
                        s.peer_caps = peer_caps(&p);
                        s.wide = s.both(CAP_64BITS_IDS);
                        let mut m = s.info();
                        m.extend(s.device_connect(speed));
                        wr.write_all(&m).await?;
                        connected = true;
                    }
                    Some(Ok(p)) => {
                        let reply = s.handle(p);
                        if !reply.is_empty() {
                            wr.write_all(&reply).await?;
                        }
                    }
                },
                _ = device.ready().notified() => {}
                _ = tokio::time::sleep_until(next_iso.unwrap_or_else(Instant::now)), if next_iso.is_some() => {}
                _ = async { ticker.as_mut().expect("guarded").tick().await }, if ticker.is_some() => device.tick(),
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
    use crate::cdc::CdcAcm;
    use crate::descriptors::Identity;
    use crate::HidDevice;
    use agent_hardware_core::SerialPort;
    use agent_hardware_core::{DeviceKind, InputEvent, Key, State};
    use tokio::io::DuplexStream;
    use tokio::time::timeout;

    const QEMU_CAPS: u32 = OUR_CAPS | 1 << 7;

    fn identity(product: &str) -> Identity {
        Identity {
            vendor_id: 0x1209,
            product_id: 0x0001,
            bcd_device: 0x0100,
            manufacturer: "agent-hardware".into(),
            product: product.into(),
            serial: "AH-test".into(),
        }
    }

    async fn next(host: &mut DuplexStream) -> Packet {
        timeout(Duration::from_secs(2), read_packet(host, true))
            .await
            .expect("packet in time")
            .unwrap()
            .expect("open")
    }

    /// Exchange hellos as QEMU does; returns ep_info, interface_info and device_connect.
    async fn connect(host: &mut DuplexStream) -> (Packet, Packet, Packet) {
        let ours = timeout(Duration::from_secs(2), read_packet(host, false))
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(ours.kind, HELLO);
        assert!(String::from_utf8_lossy(&ours.body[..64]).starts_with("agent-hardware"));
        host.write_all(&hello(QEMU_CAPS)).await.unwrap();
        (next(host).await, next(host).await, next(host).await)
    }

    #[tokio::test]
    async fn serial_port_over_usbredir() {
        let dev = CdcAcm::new(identity("Serial"));
        let (mut host, ours) = tokio::io::duplex(1 << 16);
        tokio::spawn(serve_redir(ours, dev.clone(), Speed::Full));
        let (ep, iface, connect) = connect(&mut host).await;
        assert_eq!((ep.kind, ep.body.len()), (EP_INFO, 160));
        // Bulk IN 0x81 is index 17, bulk OUT 0x02 index 2, interrupt IN 0x83 index 19.
        assert_eq!(
            (ep.body[17], ep.body[2], ep.body[19], ep.body[0]),
            (2, 2, 3, 0)
        );
        assert_eq!(u16::from_le_bytes([ep.body[96 + 34], ep.body[96 + 35]]), 64);
        assert_eq!(
            (
                iface.kind,
                iface.body[0],
                iface.body[4 + 32],
                iface.body[4 + 33]
            ),
            (INTERFACE_INFO, 2, 0x02, 0x0A)
        );
        assert_eq!(connect.kind, DEVICE_CONNECT);
        assert_eq!(
            &connect.body[..8],
            &[1, 0xEF, 0x02, 0x01, 0x09, 0x12, 0x01, 0x00]
        );
        assert_eq!(connect.body.len(), 10);

        // A forwarded GET_DESCRIPTOR.
        let mut c = vec![0x00, 0x06, 0x80, 0, 0x00, 0x01, 0, 0, 18, 0];
        host.write_all(&encode(CONTROL_PACKET, 7, &c, true))
            .await
            .unwrap();
        let r = next(&mut host).await;
        assert_eq!(
            (r.kind, r.id, r.body[3], r.body.len()),
            (CONTROL_PACKET, 7, SUCCESS, 10 + 18)
        );

        host.write_all(&encode(SET_CONFIGURATION, 8, &[1], true))
            .await
            .unwrap();
        assert_eq!(next(&mut host).await.body, vec![SUCCESS, 1]);
        assert_eq!(next(&mut host).await.kind, EP_INFO);
        assert_eq!(next(&mut host).await.kind, INTERFACE_INFO);
        assert!(dev.view().configured);

        // SET_LINE_CODING with its data, then bytes both ways.
        c = vec![0x00, 0x20, 0x21, 0, 0, 0, 0, 0, 7, 0];
        c.extend_from_slice(&[0x00, 0xC2, 0x01, 0x00, 0, 0, 8]);
        host.write_all(&encode(CONTROL_PACKET, 9, &c, true))
            .await
            .unwrap();
        let r = next(&mut host).await;
        assert_eq!(
            (r.body[3], u16::from_le_bytes([r.body[8], r.body[9]])),
            (SUCCESS, 7)
        );
        assert_eq!(dev.view().line.baud, 115_200);

        let mut out = vec![0x02, 0, 4, 0, 0, 0, 0, 0, 0, 0];
        out.extend_from_slice(b"ping");
        host.write_all(&encode(BULK_PACKET, 10, &out, true))
            .await
            .unwrap();
        let r = next(&mut host).await;
        assert_eq!((r.id, r.body[1], r.body[2]), (10, SUCCESS, 4));
        assert_eq!(dev.inbox().unread(), b"ping");

        host.write_all(&encode(
            BULK_PACKET,
            11,
            &[0x81, 0, 64, 0, 0, 0, 0, 0, 0, 0],
            true,
        ))
        .await
        .unwrap();
        host.write_all(&encode(
            BULK_PACKET,
            12,
            &[0x81, 0, 64, 0, 0, 0, 0, 0, 0, 0],
            true,
        ))
        .await
        .unwrap();
        dev.send(b"pong");
        let r = next(&mut host).await;
        assert_eq!((r.id, &r.body[10..]), (11, &b"pong"[..]));
        // The second read is still waiting; cancelling it answers it as cancelled.
        host.write_all(&encode(CANCEL_DATA_PACKET, 12, &[], true))
            .await
            .unwrap();
        let r = next(&mut host).await;
        assert_eq!((r.id, r.body[1]), (12, CANCELLED));
    }

    #[tokio::test]
    async fn keyboard_reports_flow_once_receiving_starts() {
        let dev = HidDevice::new(DeviceKind::Keyboard, identity("Keyboard"), None).unwrap();
        let (mut host, ours) = tokio::io::duplex(1 << 16);
        tokio::spawn(serve_redir(ours, dev.clone(), Speed::Full));
        connect(&mut host).await;
        host.write_all(&encode(SET_CONFIGURATION, 1, &[1], true))
            .await
            .unwrap();
        for _ in 0..3 {
            next(&mut host).await;
        }
        host.write_all(&encode(START_INTERRUPT_RECEIVING, 2, &[0x81], true))
            .await
            .unwrap();
        assert_eq!(next(&mut host).await.body, vec![SUCCESS, 0x81]);

        let mut state = State::new(DeviceKind::Keyboard);
        state
            .apply(&InputEvent::Key {
                key: Key::A,
                down: true,
            })
            .unwrap();
        dev.push_report(crate::hid::report(&state));
        state
            .apply(&InputEvent::Key {
                key: Key::A,
                down: false,
            })
            .unwrap();
        dev.push_report(crate::hid::report(&state));
        // Both reports arrive, in order: the press is never lost to a quick release.
        let mut reports = Vec::new();
        while reports.len() < 2 {
            let r = next(&mut host).await;
            assert_eq!((r.kind, r.body[0]), (INTERRUPT_PACKET, 0x81));
            reports.push(r.body[4..].to_vec());
        }
        assert_eq!(reports[0][2], 0x04, "usage A");
        assert_eq!(reports[1][2], 0x00, "released");
        // An interrupt endpoint the device lacks is refused.
        host.write_all(&encode(START_INTERRUPT_RECEIVING, 3, &[0x85], true))
            .await
            .unwrap();
        assert_eq!(next(&mut host).await.body, vec![INVAL, 0x85]);
    }
}
