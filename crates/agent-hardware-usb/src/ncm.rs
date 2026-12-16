//! A USB Ethernet adapter: the communications device class, Network Control Model (USB CDC
//! 1.2, NCM 1.0). Linux drives it with `cdc_ncm`, Windows 10 2004 and later with its in-box
//! `UsbNcm`, and macOS with its own NCM driver. The other end of the cable is
//! [`agent_hardware_core::Lan`]: a small network the agent controls, not the host's real one.
//!
//! Two interfaces, tied by an interface association: a communication interface (class 0x02,
//! subclass 0x0D NCM) with the Ethernet and NCM functional descriptors and a notification
//! endpoint, and a data interface (class 0x0A, protocol 0x01 NTB) whose alternate setting 0
//! has no endpoints and whose setting 1 has a bulk endpoint each way. The host selects setting
//! 1 to bring the link up (NCM 1.0 §5.3). Frames travel in NCM Transfer Blocks, NTB16 (§3.2):
//! a header, a datagram pointer table, and the frames, each without its FCS.

use crate::descriptors::{self, Identity};
use crate::server::{standard, ControlReply, Function, Setup};
use agent_hardware_core::{Capture, Lan, Mac, NetEvent, NetworkPort, NetworkSpec, State, Uplink};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::Notify;
use web_time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const DATA_IN_EP: u8 = 1;
const DATA_OUT_EP: u8 = 2;
const NOTIFY_EP: u8 = 3;
/// High speed: 512-byte bulk packets (USB 2.0 §5.8.3).
const MAX_PACKET: u16 = 512;
const COMM_INTERFACE: u16 = 0;
const DATA_INTERFACE: u16 = 1;
/// The iMACAddress string, past the three of the device's identity.
const STRING_MAC: u8 = 4;
/// The largest NTB either way: what Linux's gadget function offers, and what cdc_ncm asks
/// for by default.
const NTB_MAX: u32 = 16384;
/// The smallest input NTB a host may ask for (NCM 1.0 §6.2.7).
const NTB_MIN: u32 = 2048;
/// Datagrams packed into one NTB for the host, at most.
const MAX_DATAGRAMS: usize = 32;
/// An Ethernet frame without its FCS (ECM 1.2 table 3, wMaxSegmentSize).
const MAX_SEGMENT: u16 = 1514;
/// Frames waiting for the host to read them, past which the oldest go: a host that stopped
/// reading must not grow the daemon without bound.
const MAX_BACKLOG: usize = 1024;

const CS_INTERFACE: u8 = 0x24;
const DT_INTERFACE_ASSOCIATION: u8 = 0x0B;

// Class requests: ECM 1.2 table 6 and NCM 1.0 table 6-2.
const SET_ETHERNET_PACKET_FILTER: u8 = 0x43;
const GET_NTB_PARAMETERS: u8 = 0x80;
const GET_NTB_FORMAT: u8 = 0x83;
const SET_NTB_FORMAT: u8 = 0x84;
const GET_NTB_INPUT_SIZE: u8 = 0x85;
const SET_NTB_INPUT_SIZE: u8 = 0x86;

// Notifications (CDC 1.2 §6.3).
const NETWORK_CONNECTION: u8 = 0x00;
const CONNECTION_SPEED_CHANGE: u8 = 0x2A;

/// "NCMH" and "NCM0": the NTB16 header and a datagram pointer table without CRCs (§3.2.1,
/// §3.3.1). "NCM1" says the datagrams carry CRCs, which we never ask for.
const NTH16: [u8; 4] = *b"NCMH";
const NDP16: [u8; 4] = *b"NCM0";
const NDP16_CRC: [u8; 4] = *b"NCM1";

/// The device and configuration descriptors (CDC 1.2 §5; ECM 1.2 §5.4; NCM 1.0 §5).
pub fn descriptors(identity: &Identity) -> (Vec<u8>, Vec<u8>) {
    // Class 0xEF/0x02/0x01: the interfaces are grouped by an IAD (IAD ECN, table 1).
    let device = descriptors::device(identity, 64, 0xEF, 0x02, 0x01);
    let mut body = Vec::new();
    // IAD: interfaces 0 and 1 are one function, CDC NCM.
    body.extend_from_slice(&[8, DT_INTERFACE_ASSOCIATION, 0, 2, 0x02, 0x0D, 0x00, 0]);
    // Communication interface: one endpoint, class CDC, subclass NCM, no protocol.
    body.extend_from_slice(&[9, descriptors::DT_INTERFACE, 0, 0, 1, 0x02, 0x0D, 0x00, 0]);
    // Header: CDC 1.20.
    body.extend_from_slice(&[5, CS_INTERFACE, 0x00, 0x20, 0x01]);
    // Union: interface 0 controls interface 1.
    body.extend_from_slice(&[5, CS_INTERFACE, 0x06, 0, 1]);
    // Ethernet networking (ECM 1.2 table 3): the MAC address string, no statistics, 1514-byte
    // segments, no multicast filters, no power filters.
    body.extend_from_slice(&[13, CS_INTERFACE, 0x0F, STRING_MAC, 0, 0, 0, 0]);
    body.extend_from_slice(&MAX_SEGMENT.to_le_bytes());
    body.extend_from_slice(&[0, 0, 0]);
    // NCM (NCM 1.0 table 5-2): version 1.00; capabilities: SetEthernetPacketFilter only.
    body.extend_from_slice(&[6, CS_INTERFACE, 0x1A, 0x00, 0x01, 0x01]);
    // Notification endpoint: interrupt IN, 16 bytes (a speed change), every 2^(9-1)
    // microframes, 32 ms.
    body.extend_from_slice(&[
        7,
        descriptors::DT_ENDPOINT,
        0x80 | NOTIFY_EP,
        0x03,
        16,
        0,
        9,
    ]);
    // Data interface, setting 0: no endpoints, so the link is down (NCM 1.0 §5.3).
    body.extend_from_slice(&[9, descriptors::DT_INTERFACE, 1, 0, 0, 0x0A, 0x00, 0x01, 0]);
    // Setting 1: two bulk endpoints.
    body.extend_from_slice(&[9, descriptors::DT_INTERFACE, 1, 1, 2, 0x0A, 0x00, 0x01, 0]);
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

/// The NTB parameter structure (NCM 1.0 table 6-3): NTB16 only, NTB_MAX both ways, each
/// datagram 4-byte aligned, no limit on datagrams an output NTB carries.
fn ntb_parameters() -> Vec<u8> {
    let mut p = Vec::with_capacity(28);
    p.extend_from_slice(&28u16.to_le_bytes());
    p.extend_from_slice(&1u16.to_le_bytes());
    p.extend_from_slice(&NTB_MAX.to_le_bytes());
    p.extend_from_slice(&[4, 0, 0, 0, 4, 0, 0, 0]);
    p.extend_from_slice(&NTB_MAX.to_le_bytes());
    p.extend_from_slice(&[4, 0, 0, 0, 4, 0, 0, 0]);
    p
}

fn le16(d: &[u8], at: usize) -> Option<usize> {
    d.get(at..at + 2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]) as usize)
}

/// The Ethernet frames in an NTB16. Every pointer table the header chains is read; a frame
/// outside the block is skipped, as is a block that is not NTB16.
///
/// The host's bytes bound what this makes: the chain only goes forward, so it ends; a datagram
/// lies after the header and holds one Ethernet frame (14 to 1514 bytes, plus a CRC); and the
/// frames together are no larger than the block. Datagrams that point at the same bytes, or a
/// table that points back at itself, can otherwise ask for gigabytes from one block.
pub fn parse_ntb(data: &[u8]) -> Vec<Vec<u8>> {
    let mut frames = Vec::new();
    if data.len() < 12 || data[0..4] != NTH16 {
        return frames;
    }
    let block = le16(data, 8).unwrap_or(0).min(data.len());
    let block = if block == 0 { data.len() } else { block };
    let data = &data[..block];
    let mut ndp = le16(data, 10).unwrap_or(0);
    let mut total = 0;
    loop {
        if ndp < 12 || ndp + 8 > data.len() {
            break;
        }
        let signature = &data[ndp..ndp + 4];
        if signature != NDP16 && signature != NDP16_CRC {
            break;
        }
        let crc = if signature == NDP16_CRC { 4 } else { 0 };
        let len = le16(data, ndp + 4).unwrap_or(0);
        let mut at = ndp + 8;
        while at + 4 <= (ndp + len).min(data.len()) {
            let (Some(index), Some(length)) = (le16(data, at), le16(data, at + 2)) else {
                break;
            };
            if index == 0 || length == 0 {
                break;
            }
            let length = length.saturating_sub(crc);
            let fits = index >= 12
                && (14..=MAX_SEGMENT as usize).contains(&length)
                && total + length <= block;
            if let Some(frame) = data.get(index..index + length).filter(|_| fits) {
                frames.push(frame.to_vec());
                total += length;
            }
            at += 4;
        }
        let next = le16(data, ndp + 6).unwrap_or(0);
        // NCM 1.0 §3.3.1 lets tables come in any order; a chain that never goes backwards still
        // reads every block a host builds (Linux and Windows chain forwards, if at all).
        if next <= ndp {
            break;
        }
        ndp = next;
    }
    frames
}

fn align4(n: usize) -> usize {
    n.div_ceil(4) * 4
}

/// How many of `frames`, from the front, fit one NTB16 of at most `limit` bytes.
fn fitting(frames: &VecDeque<Vec<u8>>, limit: usize) -> usize {
    let mut payload = 0;
    let mut n = 0;
    for frame in frames.iter().take(MAX_DATAGRAMS) {
        let tables = align4(12 + 8 + 4 * (n + 2));
        if tables + payload + frame.len() > limit {
            break;
        }
        payload += align4(frame.len());
        n += 1;
    }
    n
}

/// An NTB16 of `frames`: the header, one pointer table right after it, then the frames, each
/// 4-byte aligned as the parameters promise.
pub fn build_ntb(sequence: u16, frames: &[Vec<u8>]) -> Vec<u8> {
    let table_len = 8 + 4 * (frames.len() + 1);
    let mut at = align4(12 + table_len);
    let mut pointers = Vec::with_capacity(frames.len());
    for frame in frames {
        pointers.push((at, frame.len()));
        at = align4(at + frame.len());
    }
    let block = pointers.last().map_or(12 + table_len, |(i, l)| i + l);
    let mut d = Vec::with_capacity(block);
    d.extend_from_slice(&NTH16);
    d.extend_from_slice(&12u16.to_le_bytes());
    d.extend_from_slice(&sequence.to_le_bytes());
    d.extend_from_slice(&(block as u16).to_le_bytes());
    d.extend_from_slice(&12u16.to_le_bytes());
    d.extend_from_slice(&NDP16);
    d.extend_from_slice(&(table_len as u16).to_le_bytes());
    d.extend_from_slice(&0u16.to_le_bytes());
    for (index, len) in &pointers {
        d.extend_from_slice(&(*index as u16).to_le_bytes());
        d.extend_from_slice(&(*len as u16).to_le_bytes());
    }
    d.extend_from_slice(&[0; 4]);
    for ((index, _), frame) in pointers.iter().zip(frames) {
        d.resize(*index, 0);
        d.extend_from_slice(frame);
    }
    d
}

/// A notification on the interrupt endpoint (CDC 1.2 §6.3): to the communication interface,
/// device to host.
fn notification(code: u8, value: u16, data: &[u8]) -> Vec<u8> {
    let mut n = vec![0xA1, code];
    n.extend_from_slice(&value.to_le_bytes());
    n.extend_from_slice(&COMM_INTERFACE.to_le_bytes());
    n.extend_from_slice(&(data.len() as u16).to_le_bytes());
    n.extend_from_slice(data);
    n
}

/// The link speed, down then up, in bits a second (CDC 1.2 §6.3.3).
fn speed_change(bits: u64) -> Vec<u8> {
    let bits = bits.min(u32::MAX as u64) as u32;
    let mut data = bits.to_le_bytes().to_vec();
    data.extend_from_slice(&bits.to_le_bytes());
    notification(CONNECTION_SPEED_CHANGE, 0, &data)
}

/// The host's packet filter (ECM 1.2 table 8), by name.
fn filter_names(filter: u16) -> Vec<&'static str> {
    [
        (0, "promiscuous"),
        (1, "all-multicast"),
        (2, "directed"),
        (3, "broadcast"),
        (4, "multicast"),
    ]
    .iter()
    .filter(|(bit, _)| filter & (1 << bit) != 0)
    .map(|(_, name)| *name)
    .collect()
}

struct Link {
    configured: bool,
    /// The data interface's alternate setting: 1 while the host has the link up.
    alt: u8,
    filter: u16,
    ntb_in_max: u32,
    sequence: u16,
    backlog: VecDeque<Vec<u8>>,
    /// NTBs the host cancelled after they were sent (`unpoll_in`), by sequence number, with
    /// their frame counts: their frames are at the backlog's front, earliest NTB first.
    returned: Vec<(u16, usize)>,
    notices: VecDeque<Vec<u8>>,
    /// What the host was last told: the cable, and the speed.
    told_up: Option<bool>,
    told_speed: Option<u64>,
    /// Frames for the host lost while its side was down, or past the backlog.
    discarded: u64,
}

pub struct UsbNcm {
    identity: Identity,
    device_descriptor: Vec<u8>,
    configuration: Vec<u8>,
    mac: Mac,
    link: Mutex<Link>,
    lan: Mutex<Lan>,
    start: Instant,
    ready: Notify,
}

impl UsbNcm {
    pub fn new(identity: Identity, spec: &NetworkSpec, serial: &str) -> Arc<Self> {
        let (device_descriptor, configuration) = descriptors(&identity);
        Arc::new(UsbNcm {
            identity,
            device_descriptor,
            configuration,
            mac: spec.mac.unwrap_or_else(|| Mac::of_adapter(serial)),
            link: Mutex::new(Link {
                configured: false,
                alt: 0,
                filter: 0,
                ntb_in_max: NTB_MAX,
                sequence: 0,
                backlog: VecDeque::new(),
                returned: Vec::new(),
                notices: VecDeque::new(),
                told_up: None,
                told_speed: None,
                discarded: 0,
            }),
            lan: Mutex::new(Lan::new(spec, serial)),
            start: Instant::now(),
            ready: Notify::new(),
        })
    }

    pub fn identity(&self) -> &Identity {
        &self.identity
    }

    /// The host adapter's MAC address, which the host names its interface by (`enx…`).
    pub fn mac(&self) -> Mac {
        self.mac
    }

    fn link(&self) -> MutexGuard<'_, Link> {
        self.link.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn lan(&self) -> MutexGuard<'_, Lan> {
        self.lan.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn now(&self) -> u64 {
        self.start.elapsed().as_micros() as u64
    }

    pub fn configured(&self) -> bool {
        self.link().configured
    }

    /// Tell the host what changed of the cable and its speed, while it has the link up.
    fn announce(&self) {
        let (up, speed) = {
            let lan = self.lan();
            (lan.link_up(), lan.speed())
        };
        let mut l = self.link();
        if l.alt != 1 {
            return;
        }
        // The speed first, then the connection, as Linux's gadget function does.
        // A notice the host has not read yet is stale once a newer one of its kind is queued, so
        // it goes: the queue holds at most one of each, however often the cable is toggled.
        if l.told_speed != Some(speed) {
            l.notices
                .retain(|n| n.get(1) != Some(&CONNECTION_SPEED_CHANGE));
            l.notices.push_back(speed_change(speed));
            l.told_speed = Some(speed);
        }
        if l.told_up != Some(up) {
            l.notices.retain(|n| n.get(1) != Some(&NETWORK_CONNECTION));
            l.notices
                .push_back(notification(NETWORK_CONNECTION, up as u16, &[]));
            l.told_up = Some(up);
        }
        drop(l);
        self.ready.notify_one();
    }

    /// Queue the far side's frames for the host.
    fn deliver(&self, frames: Vec<Vec<u8>>) {
        if frames.is_empty() {
            return;
        }
        {
            let mut l = self.link();
            if l.alt != 1 {
                l.discarded += frames.len() as u64;
                return;
            }
            l.backlog.extend(frames);
            let over = l.backlog.len().saturating_sub(MAX_BACKLOG);
            l.backlog.drain(..over);
            l.discarded += over as u64;
            // The oldest went, which may be frames that came back: what `returned` counts at the
            // front is no longer there to order by.
            if over > 0 {
                l.returned.clear();
            }
        }
        self.ready.notify_one();
    }

    pub fn report(&self, state: &State) -> agent_hardware_core::Result<()> {
        let State::Network(network) = state else {
            return Err(agent_hardware_core::Error::new(
                agent_hardware_core::ErrorCode::WrongKind,
                "a network adapter takes network state",
            ));
        };
        self.lan().set(network);
        self.announce();
        Ok(())
    }

    pub fn observed(&self) -> Value {
        let mut v = self.lan().observed();
        let l = self.link();
        v["configured"] = json!(l.configured);
        // The data interface's setting: frames cross only in setting 1. Drivers select it
        // when they open the interface, but not only then (WSL's cdc_ncm keeps it while the
        // interface is down), so this is not the host's interface state; `ip link` is.
        v["data_interface"] = json!(if l.alt == 1 { "active" } else { "idle" });
        v["packet_filter"] = json!(filter_names(l.filter));
        v["ntb_input_size"] = json!(l.ntb_in_max);
        v["pending"] = json!(l.backlog.len());
        v["traffic"]["discarded"] = json!(l.discarded);
        v
    }
}

impl NetworkPort for UsbNcm {
    fn start_recording(&self) {
        let wall = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_micros() as u64;
        let now = self.now();
        self.lan().start_recording(now, wall);
    }

    fn stop_recording(&self) -> Option<Capture> {
        let now = self.now();
        self.lan().stop_recording(now)
    }

    fn set_uplink(&self, uplink: Box<dyn Uplink>) {
        self.lan().set_uplink(uplink);
    }

    fn events(&self, since: u64) -> Vec<NetEvent> {
        self.lan().events(since)
    }

    fn consume_events(&self, seq: u64) {
        self.lan().consume_events(seq);
    }
}

impl Function for UsbNcm {
    fn control(&self, setup: Setup, data: &[u8]) -> ControlReply {
        const GET_DESCRIPTOR: u8 = 0x06;
        const SET_CONFIGURATION: u8 = 0x09;
        const GET_INTERFACE: u8 = 0x0A;
        const SET_INTERFACE: u8 = 0x0B;
        let class_to_comm =
            setup.kind() == 1 && setup.recipient() == 1 && setup.index == COMM_INTERFACE;
        match (setup.kind(), setup.recipient(), setup.request) {
            (0, 0, SET_CONFIGURATION) => {
                let mut l = self.link();
                l.configured = setup.value == 1;
                l.alt = 0;
                l.backlog.clear();
                l.returned.clear();
                l.told_up = None;
                l.told_speed = None;
                ControlReply::Ack
            }
            (0, 0, GET_DESCRIPTOR)
                if setup.value
                    == (u16::from(descriptors::DT_STRING) << 8) | u16::from(STRING_MAC) =>
            {
                ControlReply::Data(descriptors::text_string(&self.mac.hex()))
            }
            (0, 1, SET_INTERFACE) if setup.index == DATA_INTERFACE && setup.value <= 1 => {
                {
                    let mut l = self.link();
                    l.alt = setup.value as u8;
                    l.backlog.clear();
                    l.returned.clear();
                    l.told_up = None;
                    l.told_speed = None;
                    // A new setting starts the NTB sequence again, as a reset does, and alternate
                    // setting 0 also resets the NTB input size and the packet filter (NCM 1.0 §7.2).
                    l.sequence = 0;
                    l.notices.clear();
                    if setup.value == 0 {
                        l.ntb_in_max = NTB_MAX;
                        l.filter = 0;
                    }
                }
                self.announce();
                ControlReply::Ack
            }
            (0, 1, SET_INTERFACE) if setup.index == COMM_INTERFACE && setup.value == 0 => {
                ControlReply::Ack
            }
            (0, 1, GET_INTERFACE) if setup.index == DATA_INTERFACE => {
                ControlReply::Data(vec![self.link().alt])
            }
            (_, _, GET_NTB_PARAMETERS) if class_to_comm => ControlReply::Data(ntb_parameters()),
            (_, _, GET_NTB_FORMAT) if class_to_comm => ControlReply::Data(vec![0, 0]),
            // NTB16 is the only format offered.
            (_, _, SET_NTB_FORMAT) if class_to_comm => {
                if setup.value == 0 {
                    ControlReply::Ack
                } else {
                    ControlReply::Stall
                }
            }
            (_, _, GET_NTB_INPUT_SIZE) if class_to_comm => {
                ControlReply::Data(self.link().ntb_in_max.to_le_bytes().to_vec())
            }
            // Four bytes, the size; eight only with the capability we do not offer.
            (_, _, SET_NTB_INPUT_SIZE) if class_to_comm => {
                match <[u8; 4]>::try_from(data).map(u32::from_le_bytes) {
                    Ok(size) if (NTB_MIN..=NTB_MAX).contains(&size) => {
                        self.link().ntb_in_max = size;
                        ControlReply::Ack
                    }
                    _ => ControlReply::Stall,
                }
            }
            (_, _, SET_ETHERNET_PACKET_FILTER) if class_to_comm => {
                self.link().filter = setup.value;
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
        let mut l = self.link();
        if ep == NOTIFY_EP as u32 {
            let mut notice = l.notices.pop_front()?;
            notice.truncate(max_len);
            return Some(notice);
        }
        if ep != DATA_IN_EP as u32 || l.backlog.is_empty() {
            return None;
        }
        let limit = max_len.min(l.ntb_in_max as usize);
        let n = fitting(&l.backlog, limit);
        if n == 0 {
            // A frame no NTB the host takes can hold.
            l.backlog.pop_front();
            l.discarded += 1;
            l.returned.clear();
            return None;
        }
        let frames: Vec<Vec<u8>> = l.backlog.drain(..n).collect();
        // What came back goes out again in this NTB or the next, ahead of anything newer.
        l.returned.clear();
        let sequence = l.sequence;
        l.sequence = l.sequence.wrapping_add(1);
        Some(build_ntb(sequence, &frames))
    }

    fn unpoll_in(&self, ep: u32, data: Vec<u8>) {
        let mut l = self.link();
        if ep == NOTIFY_EP as u32 {
            l.notices.push_front(data);
        } else if ep == DATA_IN_EP as u32 {
            l.sequence = l.sequence.wrapping_sub(1);
            // The host may cancel several NTBs, in any order; their frames go back in the
            // order they were first sent, by the NTB's sequence number (NCM 1.0 §3.2.1),
            // compared with wrapping.
            let sequence = data
                .get(6..8)
                .map_or(0, |s| u16::from_le_bytes([s[0], s[1]]));
            let frames = parse_ntb(&data);
            let at: usize = l
                .returned
                .iter()
                .filter(|(s, _)| sequence.wrapping_sub(*s) as i16 > 0)
                .map(|(_, n)| n)
                .sum();
            // Never past the end, whatever `returned` says.
            let at = at.min(l.backlog.len());
            l.returned.push((sequence, frames.len()));
            for (i, frame) in frames.into_iter().enumerate() {
                l.backlog.insert(at + i, frame);
            }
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
        let frames = parse_ntb(data);
        if frames.is_empty() {
            return true;
        }
        let now = self.now();
        let replies = {
            let mut lan = self.lan();
            for frame in &frames {
                lan.from_host(now, frame);
            }
            lan.poll(now)
        };
        self.deliver(replies);
        true
    }

    /// Frames the link's conditions hold back come due between transfers.
    fn tick_interval(&self) -> Option<std::time::Duration> {
        Some(Duration::from_millis(1))
    }

    fn tick(&self) {
        let now = self.now();
        let due = self.lan().poll(now);
        self.deliver(due);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_hardware_core::{NetworkState, Subnet};

    fn identity() -> Identity {
        Identity {
            vendor_id: 0x1209,
            product_id: 0x0015,
            bcd_device: 0x0100,
            manufacturer: "agent-hardware".into(),
            product: "agent-hardware Ethernet".into(),
            serial: "AH00000000-net1".into(),
        }
    }

    fn spec() -> NetworkSpec {
        NetworkSpec {
            subnet: Subnet::parse("198.18.0.0/24").unwrap(),
            domain: "net1.test".into(),
            ..NetworkSpec::default()
        }
    }

    fn setup(request_type: u8, request: u8, value: u16, index: u16, length: u16) -> Setup {
        Setup {
            request_type,
            request,
            value,
            index,
            length,
        }
    }

    // The interfaces, endpoints and functional descriptors are where cdc_ncm looks for them,
    // and the lengths add up.
    #[test]
    fn descriptors_add_up() {
        let (device, configuration) = descriptors(&identity());
        assert_eq!(&device[4..7], &[0xEF, 0x02, 0x01]);
        assert_eq!(
            u16::from_le_bytes([configuration[2], configuration[3]]) as usize,
            configuration.len()
        );
        let mut at = 0;
        let mut kinds = Vec::new();
        while at < configuration.len() {
            kinds.push((
                configuration[at + 1],
                configuration.get(at + 2).copied().unwrap_or(0),
            ));
            at += configuration[at] as usize;
        }
        assert_eq!(at, configuration.len());
        assert!(kinds.contains(&(CS_INTERFACE, 0x0F)), "Ethernet networking");
        assert!(kinds.contains(&(CS_INTERFACE, 0x1A)), "NCM");
    }

    #[test]
    fn ntbs_round_trip() {
        let frames = vec![vec![1u8; 60], vec![2u8; 1514], vec![3u8; 61]];
        let ntb = build_ntb(7, &frames);
        assert_eq!(&ntb[0..4], b"NCMH");
        assert_eq!(u16::from_le_bytes([ntb[8], ntb[9]]) as usize, ntb.len());
        assert_eq!(parse_ntb(&ntb), frames);
    }

    // An NTB as cdc_ncm sends it can put its pointer table after the datagrams.
    #[test]
    fn a_table_at_the_end_is_read() {
        let frame = vec![9u8; 64];
        let mut ntb = Vec::new();
        ntb.extend_from_slice(b"NCMH");
        ntb.extend_from_slice(&12u16.to_le_bytes());
        ntb.extend_from_slice(&0u16.to_le_bytes());
        let table_at = 12 + 64;
        ntb.extend_from_slice(&((table_at + 16) as u16).to_le_bytes());
        ntb.extend_from_slice(&(table_at as u16).to_le_bytes());
        ntb.extend_from_slice(&frame);
        ntb.extend_from_slice(b"NCM0");
        ntb.extend_from_slice(&16u16.to_le_bytes());
        ntb.extend_from_slice(&0u16.to_le_bytes());
        ntb.extend_from_slice(&12u16.to_le_bytes());
        ntb.extend_from_slice(&64u16.to_le_bytes());
        ntb.extend_from_slice(&[0; 4]);
        assert_eq!(parse_ntb(&ntb), vec![frame]);
    }

    #[test]
    fn a_hostile_block_is_bounded() {
        // A table that points back at itself, whose every entry names the same 1500 bytes.
        let mut ntb = vec![0u8; 2048];
        ntb[0..4].copy_from_slice(&NTH16);
        ntb[8..10].copy_from_slice(&2048u16.to_le_bytes());
        ntb[10..12].copy_from_slice(&12u16.to_le_bytes());
        ntb[12..16].copy_from_slice(&NDP16);
        ntb[16..18].copy_from_slice(&512u16.to_le_bytes());
        ntb[18..20].copy_from_slice(&12u16.to_le_bytes());
        for at in (20..520).step_by(4) {
            ntb[at..at + 2].copy_from_slice(&540u16.to_le_bytes());
            ntb[at + 2..at + 4].copy_from_slice(&1500u16.to_le_bytes());
        }
        let frames = parse_ntb(&ntb);
        assert_eq!(
            frames.len(),
            1,
            "no more than the block holds, and the table read once"
        );
        // A datagram past an Ethernet frame's size, or on top of the header, is skipped.
        ntb[20..22].copy_from_slice(&4u16.to_le_bytes());
        ntb[22..24].copy_from_slice(&60u16.to_le_bytes());
        ntb[24..26].copy_from_slice(&540u16.to_le_bytes());
        ntb[26..28].copy_from_slice(&1600u16.to_le_bytes());
        ntb[28..32].fill(0);
        assert!(parse_ntb(&ntb).is_empty());
    }

    // The link comes up when the host selects setting 1: a speed, then the connection; the
    // cable pulled is a disconnection.
    #[test]
    fn the_host_hears_the_cable() {
        let ncm = UsbNcm::new(identity(), &spec(), "AH00000000-net1");
        assert!(ncm.poll_in(NOTIFY_EP as u32, 16).is_none());
        assert_eq!(
            ncm.control(setup(0x01, 0x0B, 1, DATA_INTERFACE, 0), &[]),
            ControlReply::Ack
        );
        assert_eq!(
            ncm.poll_in(NOTIFY_EP as u32, 16).unwrap()[1],
            CONNECTION_SPEED_CHANGE
        );
        assert_eq!(
            ncm.poll_in(NOTIFY_EP as u32, 16).unwrap()[..4],
            [0xA1, NETWORK_CONNECTION, 1, 0]
        );
        let down = NetworkState::new(&spec())
            .with(&["down".to_string()])
            .unwrap();
        ncm.report(&State::Network(down)).unwrap();
        assert_eq!(
            ncm.poll_in(NOTIFY_EP as u32, 16).unwrap()[..4],
            [0xA1, NETWORK_CONNECTION, 0, 0]
        );
    }

    #[test]
    fn the_mac_string_is_twelve_hex_digits() {
        let ncm = UsbNcm::new(
            identity(),
            &NetworkSpec {
                mac: Some(Mac::parse("02:41:48:aa:bb:cc").unwrap()),
                ..spec()
            },
            "x",
        );
        let ControlReply::Data(d) = ncm.control(setup(0x80, 0x06, 0x0304, 0x0409, 255), &[]) else {
            panic!()
        };
        let text: String = d[2..].chunks(2).map(|c| c[0] as char).collect();
        assert_eq!(text, "024148AABBCC");
    }

    // A ping to the gateway comes back in an NTB, and a discarded NTB's frames are sent again.
    #[test]
    fn frames_cross_both_ways() {
        let ncm = UsbNcm::new(identity(), &spec(), "AH00000000-net1");
        ncm.control(setup(0x01, 0x0B, 1, DATA_INTERFACE, 0), &[]);
        let gateway = Mac::of_gateway(&spec().subnet).0;
        let host = [0x02, 0x41, 0x48, 1, 2, 3];
        let mut ip = vec![
            0x45, 0, 0, 28, 0, 0, 0x40, 0, 64, 1, 0, 0, 198, 18, 0, 100, 198, 18, 0, 1,
        ];
        let sum = !ip
            .chunks(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]) as u32)
            .sum::<u32>();
        let sum = ((sum & 0xFFFF) + (sum >> 16)) as u16;
        ip[10..12].copy_from_slice(&sum.to_be_bytes());
        ip.extend_from_slice(&[8, 0, 0xF7, 0xFE, 0, 1, 0, 0]);
        let mut frame = gateway.to_vec();
        frame.extend_from_slice(&host);
        frame.extend_from_slice(&[0x08, 0x00]);
        frame.extend_from_slice(&ip);
        assert!(ncm.bulk_out(DATA_OUT_EP as u32, &build_ntb(0, &[frame])));
        let ntb = ncm
            .poll_in(DATA_IN_EP as u32, NTB_MAX as usize)
            .expect("the echo reply");
        let replies = parse_ntb(&ntb);
        assert_eq!(&replies[0][0..6], &host);
        ncm.unpoll_in(DATA_IN_EP as u32, ntb.clone());
        assert_eq!(
            ncm.poll_in(DATA_IN_EP as u32, NTB_MAX as usize).unwrap(),
            ntb
        );

        // Two NTBs cancelled, the later one first: their frames still go back in order.
        let first = build_ntb(5, &[vec![1; 60]]);
        let second = build_ntb(6, &[vec![2; 60], vec![3; 60]]);
        ncm.unpoll_in(DATA_IN_EP as u32, second);
        ncm.unpoll_in(DATA_IN_EP as u32, first);
        let again = parse_ntb(&ncm.poll_in(DATA_IN_EP as u32, NTB_MAX as usize).unwrap());
        assert_eq!(again.iter().map(|f| f[0]).collect::<Vec<_>>(), [1, 2, 3]);
    }
}
