//! A USB MIDI device: the USB Device Class Definition for MIDI Devices 1.0 ("USB MIDI 1.0"),
//! which every OS drives with an in-box driver (Linux's snd-usb-audio as an ALSA rawmidi
//! device and sequencer ports, Windows' usbaudio.sys as WinMM and WinRT MIDI ports, macOS's
//! AppleUSBAudio as CoreMIDI ports). Browsers reach it through Web MIDI.
//!
//! Two interfaces (§4): an audio control interface with nothing in it but a header naming the
//! other (ADC 1.0 §4.3.2), and a MIDIStreaming interface. That one has, for each port, an
//! embedded MIDI IN jack fed by the bulk OUT endpoint and wired to an external MIDI OUT jack
//! (the host plays to the device), and an external MIDI IN jack wired to an embedded MIDI OUT
//! jack read by the bulk IN endpoint (the device plays to the host). Each port is a cable
//! number of the 32-bit USB-MIDI event packets both endpoints carry (§4): the cable in the
//! high nibble of the first byte, the Code Index Number (CIN, table 4-1) in the low one, then
//! up to three bytes of MIDI. MIDI 2.0 (USB MIDI 2.0's alternate setting 1, UMP) is not
//! offered; hosts that speak it use MIDI 1.0 with this device.

use crate::descriptors::{self, Identity};
use crate::server::{standard, ControlReply, Function, Setup};
use crate::uac;
use agent_hardware_core::{
    Error, MidiEvent, MidiInbox, MidiMessage, MidiParser, MidiPort, Result, MAX_PORTS,
};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::Notify;
use web_time::Instant;

/// Bulk OUT, host to device.
const OUT_EP: u8 = 1;
/// Bulk IN, device to host.
const IN_EP: u8 = 2;
/// Bulk endpoints at full speed have at most 64-byte packets (USB 2.0 §5.8.3): 16 events.
const MAX_PACKET: u16 = 64;
const MS_INTERFACE: u16 = 1;
/// Event packets the device holds for the host before the oldest messages go: a host that
/// never opens the port must not grow the daemon without bound. Whole messages go, so the host
/// never gets half a SysEx, and `lost` counts them.
const MAX_PENDING: usize = 64 * 1024;

const CS_INTERFACE: u8 = 0x24;
const CS_ENDPOINT: u8 = 0x25;
// MIDIStreaming descriptor subtypes (§A.1) and jack types (§A.2).
const MS_HEADER: u8 = 0x01;
const MIDI_IN_JACK: u8 = 0x02;
const MIDI_OUT_JACK: u8 = 0x03;
const MS_GENERAL: u8 = 0x01;
const EMBEDDED: u8 = 0x01;
const EXTERNAL: u8 = 0x02;

/// The jacks of port `cable` (0-based): ids 1 to 4 for the first, 5 to 8 for the second.
struct Jacks {
    /// Embedded MIDI IN: what the host writes to the OUT endpoint enters here.
    host_in: u8,
    /// External MIDI OUT, the socket it leaves by.
    out_socket: u8,
    /// External MIDI IN, the socket the device's own playing enters by.
    in_socket: u8,
    /// Embedded MIDI OUT: what the host reads from the IN endpoint.
    host_out: u8,
}

fn jacks(cable: u8) -> Jacks {
    let base = 1 + cable * 4;
    Jacks {
        host_in: base,
        out_socket: base + 1,
        in_socket: base + 2,
        host_out: base + 3,
    }
}

/// A MIDI IN jack (§6.1.2.2), without a string.
fn in_jack(kind: u8, id: u8) -> [u8; 6] {
    [6, CS_INTERFACE, MIDI_IN_JACK, kind, id, 0]
}

/// A MIDI OUT jack (§6.1.2.3) with one input pin, wired to pin 1 of `source`.
fn out_jack(kind: u8, id: u8, source: u8) -> [u8; 9] {
    [9, CS_INTERFACE, MIDI_OUT_JACK, kind, id, 1, source, 1, 0]
}

/// A bulk endpoint as the MIDIStreaming interface has it: the standard descriptor in its
/// audio-class 9-byte form (§6.2.1, bRefresh and bSynchAddress 0), then the class-specific
/// one naming the embedded jacks it carries (§6.2.2).
fn endpoint(address: u8, embedded: &[u8]) -> Vec<u8> {
    let mut d = vec![9, descriptors::DT_ENDPOINT, address, 0x02];
    d.extend_from_slice(&MAX_PACKET.to_le_bytes());
    d.extend_from_slice(&[0, 0, 0]);
    d.extend_from_slice(&[
        4 + embedded.len() as u8,
        CS_ENDPOINT,
        MS_GENERAL,
        embedded.len() as u8,
    ]);
    d.extend_from_slice(embedded);
    d
}

/// The device and configuration descriptors (USB MIDI 1.0 §6, laid out as its appendix B
/// example) for `ports` ports.
pub fn descriptors(identity: &Identity, ports: u8) -> (Vec<u8>, Vec<u8>) {
    let device = descriptors::device(identity, 64, 0, 0, 0);
    let all: Vec<Jacks> = (0..ports).map(jacks).collect();
    let mut ms = Vec::new();
    for j in &all {
        ms.extend_from_slice(&in_jack(EMBEDDED, j.host_in));
        ms.extend_from_slice(&out_jack(EXTERNAL, j.out_socket, j.host_in));
        ms.extend_from_slice(&in_jack(EXTERNAL, j.in_socket));
        ms.extend_from_slice(&out_jack(EMBEDDED, j.host_out, j.in_socket));
    }
    ms.extend(endpoint(
        OUT_EP,
        &all.iter().map(|j| j.host_in).collect::<Vec<_>>(),
    ));
    ms.extend(endpoint(
        0x80 | IN_EP,
        &all.iter().map(|j| j.host_out).collect::<Vec<_>>(),
    ));
    // Class-specific MS interface header (§6.1.2.1): MIDIStreaming 1.0, and the total length
    // of the class-specific descriptors, which counts the endpoints' too.
    let total = (7 + ms.len()) as u16;
    let mut body = uac::control_interface(&[MS_INTERFACE as u8], &[]);
    // Interface 1: two endpoints, audio class, MIDIStreaming subclass (§A.3: 0x03).
    body.extend_from_slice(&[
        9,
        descriptors::DT_INTERFACE,
        MS_INTERFACE as u8,
        0,
        2,
        0x01,
        0x03,
        0,
        0,
    ]);
    body.extend_from_slice(&[7, CS_INTERFACE, MS_HEADER, 0x00, 0x01]);
    body.extend_from_slice(&total.to_le_bytes());
    body.extend(ms);
    (device, uac::configuration(2, &body))
}

/// MIDI bytes an event packet carries, by its Code Index Number (table 4-1). 0 and 1 are
/// reserved for future cable and miscellaneous events, and carry none.
fn cin_len(cin: u8) -> usize {
    match cin {
        0x5 | 0xF => 1,
        0x2 | 0x6 | 0xC | 0xD => 2,
        0x3 | 0x4 | 0x7 | 0x8 | 0x9 | 0xA | 0xB | 0xE => 3,
        _ => 0,
    }
}

/// `message` as event packets on `cable` (§4, table 4-1). A system exclusive message goes
/// three bytes a packet (CIN 4), and its last one to three bytes, the F7 among them, with CIN
/// 5, 6 or 7 (§4: "SysEx ends with following single byte", two, three).
pub fn packets(cable: u8, message: &MidiMessage) -> Vec<[u8; 4]> {
    let bytes = message.to_bytes();
    let packet = |cin: u8, chunk: &[u8]| {
        let mut p = [cable << 4 | cin, 0, 0, 0];
        p[1..1 + chunk.len()].copy_from_slice(chunk);
        p
    };
    match message {
        MidiMessage::SysEx { .. } => {
            let mut out = Vec::new();
            let mut rest = bytes.as_slice();
            while rest.len() > 3 {
                out.push(packet(0x4, &rest[..3]));
                rest = &rest[3..];
            }
            out.push(packet(0x4 + rest.len() as u8, rest));
            out
        }
        MidiMessage::NoteOff { .. }
        | MidiMessage::NoteOn { .. }
        | MidiMessage::PolyPressure { .. }
        | MidiMessage::ControlChange { .. }
        | MidiMessage::ProgramChange { .. }
        | MidiMessage::ChannelPressure { .. }
        | MidiMessage::PitchBend { .. } => vec![packet(bytes[0] >> 4, &bytes)],
        // Two- and three-byte system common messages; a one-byte one (tune request) is CIN 5.
        MidiMessage::TimeCode(_) | MidiMessage::SongSelect(_) => vec![packet(0x2, &bytes)],
        MidiMessage::SongPosition(_) => vec![packet(0x3, &bytes)],
        MidiMessage::TuneRequest => vec![packet(0x5, &bytes)],
        // Real-time messages, and any other lone byte: CIN F, "single byte".
        MidiMessage::Clock
        | MidiMessage::Start
        | MidiMessage::Continue
        | MidiMessage::Stop
        | MidiMessage::ActiveSensing
        | MidiMessage::Reset
        | MidiMessage::Undefined(_) => bytes.iter().map(|b| packet(0xF, &[*b])).collect(),
    }
}

/// What the host has done to the device.
#[derive(Debug, Clone, PartialEq)]
pub struct MidiView {
    pub configured: bool,
    pub ports: u8,
    /// Messages the host sent, in all.
    pub received: u64,
    /// Messages the host sent that the agent has not read.
    pub unread: usize,
    /// Messages lost because the agent did not read them in time.
    pub dropped: u64,
    /// Event packets the host has read from the device, in all.
    pub delivered: u64,
    /// Event packets sent by the agent that the host has not read yet. They wait until an
    /// app opens the port, which is when Linux's and Windows' drivers start reading.
    pub pending: usize,
    /// Messages sent by the agent that the host never got: the oldest, past [`MAX_PENDING`]
    /// packets, and the rest of one the host was reading when it configured the device again.
    pub lost: u64,
    /// The host's latest messages, read or not, oldest first.
    pub recent: Vec<MidiEvent>,
}

struct Port {
    configured: bool,
    /// The agent's messages for the host, each as its event packets, oldest first.
    outbox: VecDeque<Vec<[u8; 4]>>,
    /// How many packets of the first message the host has read already.
    started: usize,
    /// Packets in `outbox` the host has not read.
    queued: usize,
    delivered: u64,
    lost: u64,
    /// One per cable, so a message split over packets is put back together per port.
    parsers: Vec<MidiParser>,
}

pub struct UsbMidi {
    identity: Identity,
    ports: u8,
    device_descriptor: Vec<u8>,
    configuration: Vec<u8>,
    plugged: Instant,
    port: Mutex<Port>,
    inbox: Mutex<MidiInbox>,
    ready: Notify,
}

impl UsbMidi {
    pub fn new(identity: Identity, ports: u8) -> Result<Arc<Self>> {
        if !(1..=MAX_PORTS).contains(&ports) {
            return Err(Error::invalid(format!(
                "a MIDI device has 1 to {MAX_PORTS} ports"
            )));
        }
        let (device_descriptor, configuration) = descriptors(&identity, ports);
        Ok(Arc::new(UsbMidi {
            identity,
            ports,
            device_descriptor,
            configuration,
            plugged: Instant::now(),
            port: Mutex::new(Port {
                configured: false,
                outbox: VecDeque::new(),
                started: 0,
                queued: 0,
                delivered: 0,
                lost: 0,
                parsers: vec![MidiParser::default(); ports as usize],
            }),
            inbox: Mutex::new(MidiInbox::default()),
            ready: Notify::new(),
        }))
    }

    pub fn identity(&self) -> &Identity {
        &self.identity
    }

    fn lock(&self) -> MutexGuard<'_, Port> {
        self.port.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn view(&self) -> MidiView {
        let (received, unread, dropped, recent) = {
            let inbox = self.inbox();
            (
                inbox.received(),
                inbox.len(),
                inbox.dropped(),
                inbox.recent().cloned().collect(),
            )
        };
        let p = self.lock();
        MidiView {
            configured: p.configured,
            ports: self.ports,
            received,
            unread,
            dropped,
            delivered: p.delivered,
            pending: p.queued,
            lost: p.lost,
            recent,
        }
    }
}

impl MidiPort for UsbMidi {
    fn ports(&self) -> u8 {
        self.ports
    }

    fn send(&self, port: u8, messages: &[MidiMessage]) -> Result<()> {
        agent_hardware_core::parse_port(port, self.ports)?;
        {
            let mut p = self.lock();
            for m in messages {
                let message = packets(port - 1, m);
                p.queued += message.len();
                p.outbox.push_back(message);
            }
            // The oldest message the host has not begun goes first; the one it is reading
            // stays whole.
            while p.queued > MAX_PENDING {
                let oldest = usize::from(p.started > 0);
                let Some(gone) = p.outbox.remove(oldest) else {
                    break;
                };
                p.queued -= gone.len();
                p.lost += 1;
            }
        }
        self.ready.notify_one();
        Ok(())
    }

    fn inbox(&self) -> MutexGuard<'_, MidiInbox> {
        self.inbox.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Function for UsbMidi {
    fn control(&self, setup: Setup, _data: &[u8]) -> ControlReply {
        const SET_CONFIGURATION: u8 = 0x09;
        const SET_INTERFACE: u8 = 0x0B;
        match (setup.kind(), setup.recipient(), setup.request) {
            (0, 0, SET_CONFIGURATION) => {
                let mut p = self.lock();
                p.configured = setup.value == 1;
                // The host starts over, as after a reset: a message it was sending is gone, and
                // so is the rest of one it was reading, which a fresh parser on its side would
                // take for stray data bytes. Whole messages still queued keep: the agent sent
                // them for whoever opens the port.
                p.parsers
                    .iter_mut()
                    .for_each(|parser| *parser = MidiParser::default());
                if p.started > 0 {
                    let rest = p.outbox.pop_front().map_or(0, |m| m.len()) - p.started;
                    p.queued -= rest;
                    p.started = 0;
                    p.lost += 1;
                }
                ControlReply::Ack
            }
            // Each interface has only alternate setting 0 (§6.1.1: no MIDI 2.0 setting).
            (0, 1, SET_INTERFACE) if setup.index <= MS_INTERFACE && setup.value == 0 => {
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
        if ep != IN_EP as u32 {
            return None;
        }
        // Whole event packets only (§4: a transfer carries 32-bit packets).
        let room = max_len / 4;
        let mut p = self.lock();
        if p.queued == 0 || room == 0 {
            return None;
        }
        let mut out = Vec::with_capacity(room.min(p.queued) * 4);
        while out.len() / 4 < room {
            let Some(first) = p.outbox.front() else { break };
            let (from, len) = (p.started, first.len());
            let n = (len - from).min(room - out.len() / 4);
            out.extend(first[from..from + n].iter().flatten());
            if from + n == len {
                p.outbox.pop_front();
                p.started = 0;
            } else {
                p.started = from + n;
            }
            p.queued -= n;
            p.delivered += n as u64;
        }
        Some(out)
    }

    // The packets go back in front as one message. A message partly sent first keeps only
    // its unsent rest, so `started` (an offset into the first message) can be 0 again.
    fn unpoll_in(&self, ep: u32, data: Vec<u8>) {
        if ep != IN_EP as u32 {
            return;
        }
        let back: Vec<[u8; 4]> = data
            .chunks_exact(4)
            .map(|c| [c[0], c[1], c[2], c[3]])
            .collect();
        let mut p = self.lock();
        if p.started > 0 {
            let started = std::mem::take(&mut p.started);
            if let Some(first) = p.outbox.front_mut() {
                first.drain(..started);
            }
        }
        p.queued += back.len();
        p.delivered -= back.len() as u64;
        p.outbox.push_front(back);
    }

    fn has_in(&self, ep: u32) -> bool {
        ep == IN_EP as u32
    }

    fn ready(&self) -> &Notify {
        &self.ready
    }

    fn has_out(&self, ep: u32) -> bool {
        ep == OUT_EP as u32
    }

    fn bulk_out(&self, _ep: u32, data: &[u8]) -> bool {
        let ms = self.plugged.elapsed().as_millis() as u64;
        let mut messages = Vec::new();
        {
            let mut p = self.lock();
            for packet in data.chunks_exact(4) {
                let (cable, cin) = (packet[0] >> 4, packet[0] & 0x0F);
                // A cable the device does not have: nothing is wired to it.
                let Some(parser) = p.parsers.get_mut(cable as usize) else {
                    continue;
                };
                let mut out = Vec::new();
                for &b in &packet[1..1 + cin_len(cin)] {
                    parser.push(b, &mut out);
                }
                messages.extend(out.into_iter().map(|m| (cable, m)));
            }
        }
        let mut inbox = self.inbox();
        for (cable, message) in messages {
            inbox.push(MidiEvent {
                ms,
                port: cable + 1,
                message,
            });
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Packets the host discarded go out again first, even when the transfer split a
    // message, and are counted once.
    #[test]
    fn discarded_packets_are_sent_again() {
        let dev = UsbMidi::new(identity(), 1).unwrap();
        let notes: Vec<MidiMessage> = (60..63)
            .map(|note| MidiMessage::NoteOn {
                channel: 0,
                note,
                velocity: 100,
            })
            .collect();
        dev.send(
            1,
            &[MidiMessage::SysEx {
                data: vec![0xF0, 1, 2, 3, 4, 5, 6, 0xF7],
                truncated: false,
            }],
        )
        .unwrap();
        dev.send(1, &notes).unwrap();
        let all = {
            let other = UsbMidi::new(identity(), 1).unwrap();
            other
                .send(
                    1,
                    &[MidiMessage::SysEx {
                        data: vec![0xF0, 1, 2, 3, 4, 5, 6, 0xF7],
                        truncated: false,
                    }],
                )
                .unwrap();
            other.send(1, &notes).unwrap();
            other.poll_in(IN_EP as u32, 512).unwrap()
        };
        // Two packets of the SysEx's three: the message is split.
        let first = dev.poll_in(IN_EP as u32, 8).unwrap();
        dev.unpoll_in(IN_EP as u32, first);
        assert_eq!(dev.poll_in(IN_EP as u32, 512).unwrap(), all);
        let p = dev.lock();
        assert_eq!((p.delivered as usize, p.queued), (all.len() / 4, 0));
    }
    use crate::server::{serve, testing::*};
    use crate::usbip::cmd_submit;
    use tokio::io::AsyncWriteExt;

    fn identity() -> Identity {
        Identity {
            vendor_id: 0x1209,
            product_id: 0x0014,
            bcd_device: 0x0100,
            manufacturer: "agent-hardware".into(),
            product: "agent-hardware MIDI".into(),
            serial: "AH-midi1".into(),
        }
    }

    #[test]
    fn descriptor_layout() {
        for ports in [1, 2, 16] {
            let (device, config) = descriptors(&identity(), ports);
            assert_eq!(&device[4..7], &[0, 0, 0], "class per interface");
            assert_eq!(
                u16::from_le_bytes([config[2], config[3]]) as usize,
                config.len()
            );
            assert_eq!(config[4], 2, "two interfaces");
            // Walk the descriptors: each length byte must land on the next one exactly.
            let (mut at, mut kinds) = (0, Vec::new());
            while at < config.len() {
                kinds.push((config[at + 1], config.get(at + 2).copied().unwrap_or(0)));
                at += config[at] as usize;
            }
            assert_eq!(at, config.len());
            let count = |k: (u8, u8)| kinds.iter().filter(|x| **x == k).count();
            assert_eq!(count((CS_INTERFACE, MIDI_IN_JACK)), 2 * ports as usize);
            assert_eq!(count((CS_INTERFACE, MIDI_OUT_JACK)), 2 * ports as usize);
            assert_eq!(
                kinds
                    .iter()
                    .filter(|k| k.0 == descriptors::DT_ENDPOINT)
                    .count(),
                2
            );
            // wTotalLength of the MS header: from the header to the end, endpoints included.
            let header = config
                .windows(3)
                .position(|w| w == [7, CS_INTERFACE, MS_HEADER])
                .unwrap();
            assert_eq!(
                u16::from_le_bytes([config[header + 5], config[header + 6]]) as usize,
                config.len() - header
            );
        }
    }

    #[test]
    fn messages_become_packets() {
        let on = MidiMessage::NoteOn {
            channel: 2,
            note: 60,
            velocity: 100,
        };
        assert_eq!(packets(1, &on), vec![[0x19, 0x92, 60, 100]]);
        assert_eq!(
            packets(
                0,
                &MidiMessage::ProgramChange {
                    channel: 0,
                    program: 5
                }
            ),
            vec![[0x0C, 0xC0, 5, 0]]
        );
        assert_eq!(packets(0, &MidiMessage::Clock), vec![[0x0F, 0xF8, 0, 0]]);
        assert_eq!(
            packets(0, &MidiMessage::SongPosition(1)),
            vec![[0x03, 0xF2, 1, 0]]
        );
        let sysex = |n: usize| MidiMessage::SysEx {
            data: [vec![0xF0], vec![0x11; n], vec![0xF7]].concat(),
            truncated: false,
        };
        // Two to seven bytes: each way the last packet can end.
        assert_eq!(packets(0, &sysex(0)), vec![[0x06, 0xF0, 0xF7, 0]]);
        assert_eq!(packets(0, &sysex(1)), vec![[0x07, 0xF0, 0x11, 0xF7]]);
        assert_eq!(
            packets(0, &sysex(2)),
            vec![[0x04, 0xF0, 0x11, 0x11], [0x05, 0xF7, 0, 0]]
        );
        assert_eq!(
            packets(0, &sysex(3)),
            vec![[0x04, 0xF0, 0x11, 0x11], [0x06, 0x11, 0xF7, 0]]
        );
        assert_eq!(
            packets(0, &sysex(4)),
            vec![[0x04, 0xF0, 0x11, 0x11], [0x07, 0x11, 0x11, 0xF7]]
        );
        // And back: the packets put together again are the message.
        for n in 0..40 {
            let mut parser = MidiParser::default();
            let mut out = Vec::new();
            for p in packets(0, &sysex(n)) {
                for &b in &p[1..1 + cin_len(p[0] & 0xF)] {
                    parser.push(b, &mut out);
                }
            }
            assert_eq!(out, vec![sysex(n)]);
        }
    }

    #[tokio::test]
    async fn messages_both_ways() {
        let dev = UsbMidi::new(identity(), 2).unwrap();
        let (mut host, ours) = tokio::io::duplex(1 << 16);
        tokio::spawn(serve(ours, dev.clone()));

        // Host to device: a note on port 2, a sysex split over packets on port 1 with a clock
        // between, zero padding, and a cable the device does not have.
        let data = [
            [0x19, 0x91, 60, 100],
            [0x04, 0xF0, 0x7E, 0x7F],
            [0x0F, 0xF8, 0, 0],
            [0x06, 0x09, 0xF7, 0],
            [0, 0, 0, 0],
            [0x59, 0x90, 1, 1],
        ]
        .concat();
        host.write_all(&cmd_submit(
            1,
            false,
            OUT_EP as u32,
            data.len() as u32,
            [0; 8],
            &data,
        ))
        .await
        .unwrap();
        assert_eq!(reply_dir(&mut host, false).await.status, 0);
        let texts: Vec<String> = dev.inbox().unread().iter().map(|e| e.line()).collect();
        assert_eq!(
            texts,
            vec![
                "note-on C4 100 channel=2 port=2",
                "clock",
                "sysex f0 7e 7f 09 f7"
            ]
        );

        // Device to host: a transfer takes whole packets, as many as fit.
        dev.send(
            1,
            &[
                MidiMessage::NoteOn {
                    channel: 0,
                    note: 64,
                    velocity: 90,
                },
                MidiMessage::NoteOff {
                    channel: 0,
                    note: 64,
                    velocity: 64,
                },
            ],
        )
        .unwrap();
        dev.send(2, &[MidiMessage::Start]).unwrap();
        assert!(dev.send(3, &[MidiMessage::Start]).is_err(), "no port 3");
        host.write_all(&cmd_submit(2, true, IN_EP as u32, 8, [0; 8], &[]))
            .await
            .unwrap();
        assert_eq!(
            reply_dir(&mut host, true).await.data,
            [0x09, 0x90, 64, 90, 0x08, 0x80, 64, 64]
        );
        host.write_all(&cmd_submit(3, true, IN_EP as u32, 64, [0; 8], &[]))
            .await
            .unwrap();
        assert_eq!(reply_dir(&mut host, true).await.data, [0x1F, 0xFA, 0, 0]);
        let v = dev.view();
        assert_eq!(
            (v.received, v.unread, v.delivered, v.pending, v.recent.len()),
            (3, 3, 3, 0, 3)
        );
    }

    fn configure(dev: &UsbMidi) {
        assert!(matches!(
            dev.control(
                Setup {
                    request_type: 0,
                    request: 0x09,
                    value: 1,
                    index: 0,
                    length: 0
                },
                &[]
            ),
            ControlReply::Ack
        ));
    }

    #[test]
    fn the_outbox_keeps_messages_whole() {
        let dev = UsbMidi::new(identity(), 1).unwrap();
        configure(&dev);
        assert_eq!(dev.poll_in(IN_EP as u32, 3), None, "no room for a packet");

        // A sysex of 7 packets, read 4 then 3, then a note.
        let sysex = MidiMessage::SysEx {
            data: [vec![0xF0], vec![1; 18], vec![0xF7]].concat(),
            truncated: false,
        };
        let note = MidiMessage::NoteOn {
            channel: 0,
            note: 60,
            velocity: 1,
        };
        dev.send(1, &[sysex.clone(), note.clone()]).unwrap();
        assert_eq!(dev.poll_in(IN_EP as u32, 16).unwrap().len(), 16);
        assert_eq!(
            dev.poll_in(IN_EP as u32, 64).unwrap().len(),
            16,
            "the rest of the sysex and the note"
        );
        assert_eq!(dev.view().pending, 0);

        // Past MAX_PENDING the oldest whole messages go, never the one being read.
        let per = packets(0, &sysex).len();
        dev.send(1, std::slice::from_ref(&sysex)).unwrap();
        dev.poll_in(IN_EP as u32, 4).unwrap();
        let more = MAX_PENDING / per + 1;
        dev.send(1, &vec![sysex.clone(); more]).unwrap();
        let v = dev.view();
        assert!(
            v.pending <= MAX_PENDING && v.lost >= 1,
            "{} pending, {} lost",
            v.pending,
            v.lost
        );
        assert_eq!(
            v.pending % per,
            per - 1,
            "the sysex being read is whole, and so is each other"
        );

        // A new configuration drops the rest of the one being read, and resets the parsers.
        configure(&dev);
        let v2 = dev.view();
        assert_eq!((v2.pending % per, v2.lost), (0, v.lost + 1));
        dev.bulk_out(OUT_EP as u32, &[0x04, 0xF0, 1, 2]);
        configure(&dev);
        dev.bulk_out(OUT_EP as u32, &[0x09, 0x90, 60, 1]);
        let texts: Vec<String> = dev.inbox().unread().iter().map(|e| e.line()).collect();
        assert_eq!(
            texts,
            vec!["note-on C4 1 channel=1"],
            "the half sysex did not survive"
        );
    }
}
