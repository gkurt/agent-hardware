//! A Classic peripheral's RFCOMM server (RFCOMM 1.2, on 3GPP TS 07.10): one server channel,
//! whose data link connection is a serial port. The host is the initiator: it opens the
//! multiplexer on DLCI 0, negotiates the channel's parameters, and opens the channel's DLCI.
//!
//! Flow control is by credits (RFCOMM §6.5) when the host offers them in parameter
//! negotiation, as BlueZ and Windows do: each data frame takes one of the receiver's credits,
//! and the receiver gives more back.

use crate::{Inbox, LineEvent, ModemLines};
use serde_json::{json, Value};
use std::collections::VecDeque;

/// Frame types, without the P/F bit (TS 07.10 §5.2.1.3).
const SABM: u8 = 0x2F;
const UA: u8 = 0x63;
const DM: u8 = 0x0F;
const DISC: u8 = 0x43;
const UIH: u8 = 0xEF;
const PF: u8 = 0x10;

/// Multiplexer control message types, without the EA and C/R bits (TS 07.10 §5.4.6.3,
/// RFCOMM §5.5).
const PN: u8 = 0x80;
const TEST: u8 = 0x20;
const FCON: u8 = 0xA0;
const FCOFF: u8 = 0x60;
const MSC: u8 = 0xE0;
const NSC: u8 = 0x10;
const RPN: u8 = 0x90;
const RLS: u8 = 0x50;
const CR: u8 = 0x02;
const EA: u8 = 0x01;

/// Credit based flow control offered (0xF) and accepted (0xE), in PN's convergence layer
/// nibble (RFCOMM §5.5.3).
const CFC_OFFERED: u8 = 0xF0;
const CFC_ACCEPTED: u8 = 0xE0;

/// The largest frame this side takes: what fits an L2CAP MTU of 1013 less RFCOMM's header.
const MAX_FRAME: u16 = 1008;
/// Credits given to the host at a time: as many frames as it may send unanswered.
const CREDITS: u8 = 7;

/// V.24 signals in MSC's signals octet (TS 07.10 §5.4.6.3.7): flow control, ready to
/// communicate, ready to receive, incoming call, data valid.
const FC: u8 = 0x02;
const RTC: u8 = 0x04;
const RTR: u8 = 0x08;
const IC: u8 = 0x40;
const DV: u8 = 0x80;

/// The serial port's data link connection.
#[derive(Debug, Default)]
struct Dlc {
    dlci: u8,
    open: bool,
    /// Whether credits are in use, as the host's PN asked.
    credits_on: bool,
    /// Frames this side may send.
    to_send: u32,
    /// Frames the host may still send before it needs more.
    granted: u32,
    frame: u16,
    /// The host's DTR and RTS, from its MSC: RTC and RTR (RFCOMM §6.3).
    dtr: bool,
    rts: bool,
    /// Whether the host's MSC asked this side to stop sending.
    stopped: bool,
}

/// The server: the multiplexer and the one channel.
#[derive(Debug)]
pub struct Rfcomm {
    channel: u8,
    mux: bool,
    dlc: Dlc,
    /// Whether the host stopped every channel with FCoff.
    all_stopped: bool,
    lines: ModemLines,
    /// Bytes for the host, waiting for credits.
    outbox: VecDeque<u8>,
    /// Bytes the host has had.
    pub delivered: u64,
}

impl Rfcomm {
    pub fn new(channel: u8) -> Self {
        Rfcomm {
            channel,
            mux: false,
            dlc: Dlc::default(),
            all_stopped: false,
            lines: ModemLines::default(),
            outbox: VecDeque::new(),
            delivered: 0,
        }
    }

    pub fn channel(&self) -> u8 {
        self.channel
    }

    pub fn connected(&self) -> bool {
        self.dlc.open
    }

    /// One frame from the host (an L2CAP payload): data goes into `inbox`, and the frames to
    /// answer with come back.
    pub fn receive(&mut self, f: &[u8], inbox: &mut Inbox) -> Vec<Vec<u8>> {
        let Some(&[address, control, l0]) = f.first_chunk::<3>() else {
            return Vec::new();
        };
        let (length, header) = if l0 & 1 == 1 {
            (usize::from(l0 >> 1), 3)
        } else {
            (
                usize::from(l0 >> 1) | usize::from(*f.get(3).unwrap_or(&0)) << 7,
                4,
            )
        };
        let dlci = address >> 2;
        let kind = control & !PF;
        let pf = control & PF != 0;
        // A UIH frame on a channel with credits carries a credit octet when P/F is set.
        let credit = kind == UIH && pf && dlci != 0 && self.dlc.credits_on;
        let start = header + credit as usize;
        let Some(&fcs) = f.get(start + length) else {
            return Vec::new();
        };
        // UIH's check covers the address and control fields only (TS 07.10 §5.2.1.6).
        let covered = if kind == UIH { &f[..2] } else { &f[..header] };
        if fcs != check(covered) || f.len() != start + length + 1 {
            return Vec::new();
        }
        let info = &f[start..start + length];
        match kind {
            SABM if dlci == 0 => {
                self.mux = true;
                vec![frame(0, UA | PF, true, &[])]
            }
            SABM if self.mux && dlci >> 1 == self.channel => {
                self.dlc.dlci = dlci;
                self.dlc.open = true;
                if !self.dlc.credits_on {
                    self.dlc.frame = 127;
                }
                let mut out = vec![frame(dlci, UA | PF, true, &[])];
                // This side's modem status, which the host waits for before it sends.
                out.push(self.msc_frame(true, None));
                out.extend(self.grant());
                out.extend(self.flush());
                out
            }
            SABM => vec![frame(dlci, DM | PF, true, &[])],
            DISC if dlci == 0 => {
                self.closed();
                vec![frame(0, UA | PF, true, &[])]
            }
            DISC if dlci == self.dlc.dlci && self.dlc.open => {
                self.dlc.open = false;
                vec![frame(dlci, UA | PF, true, &[])]
            }
            DISC => vec![frame(dlci, DM | PF, true, &[])],
            UIH if dlci == 0 => self.control(info),
            UIH if dlci == self.dlc.dlci && self.dlc.open => {
                if credit {
                    self.dlc.to_send += u32::from(f[header]);
                }
                let mut out = Vec::new();
                if !info.is_empty() {
                    inbox.push(info);
                    self.dlc.granted = self.dlc.granted.saturating_sub(1);
                    out.extend(self.grant());
                }
                out.extend(self.flush());
                out
            }
            // UA and DM answer commands this side does not send; anything else is dropped.
            _ => Vec::new(),
        }
    }

    /// A multiplexer control message on DLCI 0 (TS 07.10 §5.4.6).
    fn control(&mut self, info: &[u8]) -> Vec<Vec<u8>> {
        let Some((&kind, rest)) = info.split_first() else {
            return Vec::new();
        };
        let Some((&len, value)) = rest.split_first() else {
            return Vec::new();
        };
        let value = &value[..usize::from(len >> 1).min(value.len())];
        let command = kind & CR != 0;
        let message = kind & !(CR | EA);
        if !command {
            // A response to this side's MSC.
            return Vec::new();
        }
        let reply = |v: &[u8]| {
            frame(
                0,
                UIH,
                false,
                &[&[message | EA, (v.len() as u8) << 1 | EA][..], v].concat(),
            )
        };
        match message {
            PN if value.len() == 8 => {
                let dlci = value[0] & 0x3F;
                if dlci >> 1 != self.channel {
                    return vec![frame(dlci, DM | PF, true, &[])];
                }
                let offered = value[1] & 0xF0 == CFC_OFFERED;
                self.dlc.credits_on = offered;
                self.dlc.frame = u16::from_le_bytes([value[4], value[5]]).clamp(23, MAX_FRAME);
                self.dlc.to_send = if offered { u32::from(value[7] & 7) } else { 0 };
                self.dlc.granted = if offered { u32::from(CREDITS) } else { 0 };
                let [f0, f1] = self.dlc.frame.to_le_bytes();
                let cl = if offered { CFC_ACCEPTED } else { 0 };
                vec![reply(&[
                    dlci,
                    cl,
                    value[2],
                    0,
                    f0,
                    f1,
                    0,
                    if offered { CREDITS } else { 0 },
                ])]
            }
            MSC if value.len() >= 2 => {
                let signals = value[1];
                if value[0] >> 2 == self.dlc.dlci {
                    self.dlc.dtr = signals & RTC != 0;
                    self.dlc.rts = signals & RTR != 0;
                    self.dlc.stopped = signals & FC != 0;
                }
                let mut out = vec![reply(value)];
                out.extend(self.flush());
                out
            }
            // A query (one octet) gets the port's settings, 9600 8N1 with no flow control; a
            // setting is taken as asked (RFCOMM §5.5.1, TS 07.10 §5.4.6.3.9).
            RPN if value.len() == 1 => {
                vec![reply(&[value[0], 0x03, 0x03, 0x00, 0x11, 0x13, 0xFF, 0x3F])]
            }
            RPN => vec![reply(value)],
            RLS | TEST => vec![reply(value)],
            FCON | FCOFF => {
                self.all_stopped = message == FCOFF;
                let mut out = vec![reply(&[])];
                out.extend(self.flush());
                out
            }
            // A command it does not know gets Non Supported Command with its type (§5.4.6.3.8).
            _ => vec![reply_nsc(kind)],
        }
    }

    /// Queue bytes for the host, and the frames that carry what credits let through now.
    pub fn send(&mut self, data: &[u8]) -> Vec<Vec<u8>> {
        self.outbox.extend(data);
        self.flush()
    }

    /// Frames of queued data, as many as the host's credits and flow control allow.
    pub fn flush(&mut self) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        let d = &mut self.dlc;
        while d.open
            && !self.outbox.is_empty()
            && !d.stopped
            && !self.all_stopped
            && (!d.credits_on || d.to_send > 0)
        {
            let n = self.outbox.len().min(usize::from(d.frame));
            let chunk: Vec<u8> = self.outbox.drain(..n).collect();
            self.delivered += n as u64;
            if d.credits_on {
                d.to_send -= 1;
            }
            out.push(frame(d.dlci, UIH, false, &chunk));
        }
        out
    }

    /// Credits back to the host once it has used half of them.
    fn grant(&mut self) -> Vec<Vec<u8>> {
        let d = &mut self.dlc;
        if !d.credits_on || d.granted > u32::from(CREDITS / 2) {
            return Vec::new();
        }
        let more = u32::from(CREDITS) - d.granted;
        d.granted = u32::from(CREDITS);
        // An empty UIH frame with P/F set and the credit octet (RFCOMM §6.5.2).
        let mut f = frame(d.dlci, UIH | PF, false, &[]);
        f.insert(3, more as u8);
        vec![f]
    }

    /// The modem lines: DSR is the host's RTC, DCD its DV, RI its IC (RFCOMM §6.3). The port
    /// is always ready to take data, so RTR (CTS) stays on.
    pub fn signal(&mut self, lines: ModemLines, events: &[LineEvent]) -> Vec<Vec<u8>> {
        self.lines = lines;
        if !self.dlc.open {
            return Vec::new();
        }
        let breaking = events.contains(&LineEvent::Break);
        let mut out = vec![self.msc_frame(true, breaking.then_some(1))];
        // Overrun, parity and framing errors go in a Remote Line Status message: bit 0 says
        // there is one, bits 1 to 3 which (TS 07.10 §5.4.6.3.10).
        for (event, bits) in [
            (LineEvent::Overrun, 0b0011),
            (LineEvent::Parity, 0b0101),
            (LineEvent::Framing, 0b1001),
        ] {
            if events.contains(&event) {
                let value = [self.dlc.dlci << 2 | CR | EA, bits];
                out.push(frame(
                    0,
                    UIH,
                    false,
                    &[&[RLS | CR | EA, (value.len() as u8) << 1 | EA][..], &value].concat(),
                ));
            }
        }
        out
    }

    /// An MSC command of this side's lines, with a break of `length` units of 200 ms if any.
    fn msc_frame(&self, command: bool, length: Option<u8>) -> Vec<u8> {
        let l = self.lines;
        let signals = EA | RTR | (l.dsr as u8 * RTC) | (l.ri as u8 * IC) | (l.dcd as u8 * DV);
        let mut value = vec![self.dlc.dlci << 2 | CR | EA, signals];
        if let Some(n) = length {
            // A break signal: bit 1 set, its length in bits 4 to 7 (§5.4.6.3.7).
            value.push(n << 4 | 0x02 | EA);
        }
        let kind = MSC | EA | if command { CR } else { 0 };
        frame(
            0,
            UIH,
            false,
            &[&[kind, (value.len() as u8) << 1 | EA][..], &value].concat(),
        )
    }

    /// The L2CAP channel closed: the multiplexer and the channel with it.
    pub fn closed(&mut self) {
        self.mux = false;
        self.dlc = Dlc::default();
        self.all_stopped = false;
    }

    pub fn observed(&self) -> Value {
        json!({
            "channel": self.channel,
            "connected": self.dlc.open,
            "dtr": self.dlc.dtr,
            "rts": self.dlc.rts,
            "credit_flow": self.dlc.credits_on,
            "frame_size": self.dlc.frame,
            "pending": self.outbox.len(),
            "delivered": self.delivered,
        })
    }
}

/// A Non Supported Command response, naming the command's type octet.
fn reply_nsc(kind: u8) -> Vec<u8> {
    frame(0, UIH, false, &[NSC | EA, 1 << 1 | EA, kind])
}

/// A frame from this side, the responder: a command or UIH has C/R clear, a response has it
/// set (TS 07.10 §5.2.1.2). Length in one octet when it fits, else two.
fn frame(dlci: u8, control: u8, response: bool, info: &[u8]) -> Vec<u8> {
    let mut f = vec![dlci << 2 | (response as u8) << 1 | EA, control];
    let n = info.len();
    if n <= 127 {
        f.push((n as u8) << 1 | 1);
    } else {
        // EA clear in the first octet: the length goes on in the second (TS 07.10 §5.2.1.5).
        f.extend([((n & 0x7F) as u8) << 1, (n >> 7) as u8]);
    }
    let covered = if control & !PF == UIH { 2 } else { f.len() };
    let fcs = check(&f[..covered]);
    f.extend_from_slice(info);
    f.push(fcs);
    f
}

/// The frame check sequence: CRC-8 with x^8 + x^2 + x + 1, bits reversed, ones' complement
/// (TS 07.10 §5.2.1.6).
pub(super) fn check(data: &[u8]) -> u8 {
    let mut crc = 0xFFu8;
    for &b in data {
        crc ^= b;
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                crc >> 1 ^ 0xE0
            } else {
                crc >> 1
            };
        }
    }
    0xFF - crc
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A frame from the host, the initiator: commands have C/R set.
    fn host(dlci: u8, control: u8, info: &[u8], credits: Option<u8>) -> Vec<u8> {
        let mut f = vec![dlci << 2 | CR | EA, control, (info.len() as u8) << 1 | 1];
        let covered = if control & !PF == UIH { 2 } else { 3 };
        let fcs = check(&f[..covered]);
        f.extend(credits);
        f.extend_from_slice(info);
        f.push(fcs);
        f
    }

    fn opened() -> (Rfcomm, Inbox) {
        let mut r = Rfcomm::new(1);
        let mut inbox = Inbox::default();
        assert_eq!(
            r.receive(&host(0, SABM | PF, &[], None), &mut inbox),
            vec![vec![0x03, 0x73, 0x01, 0xD7]]
        );
        // PN for DLCI 2: UIH frames, credits offered, frame size 1000, 3 credits for us.
        let pn = [PN | CR | EA, 8 << 1 | 1, 2, 0xF0, 0, 0, 0xE8, 0x03, 0, 3];
        let out = r.receive(&host(0, UIH, &pn, None), &mut inbox);
        assert_eq!(
            &out[0][3..13],
            [PN | EA, 8 << 1 | 1, 2, 0xE0, 0, 0, 0xE8, 0x03, 0, CREDITS]
        );
        let out = r.receive(&host(2, SABM | PF, &[], None), &mut inbox);
        assert_eq!(out[0][..2], [0x0B, 0x73], "UA on DLCI 2");
        assert!(r.connected());
        (r, inbox)
    }

    #[test]
    fn the_check_is_the_spec_example() {
        // SABM on DLCI 0 from the initiator, and the responder's UA (TS 07.10 examples).
        assert_eq!(check(&[0x03, 0x3F, 0x01]), 0x1C);
        assert_eq!(check(&[0x03, 0x73, 0x01]), 0xD7);
    }

    #[test]
    fn data_goes_both_ways_within_credits() {
        let (mut r, mut inbox) = opened();
        r.receive(&host(2, UIH, b"AT\r", None), &mut inbox);
        assert_eq!(inbox.unread(), b"AT\r");
        // Three credits from the host: the fourth frame waits.
        // The frame size is the 1000 octets the host asked for.
        let frames = r.send(&[b'x'; 1000 * 4]);
        assert_eq!(frames.len(), 3);
        assert_eq!(r.observed()["pending"], 1000);
        let more = r.receive(&host(2, UIH | PF, &[], Some(5)), &mut inbox);
        assert_eq!(more.len(), 1);
        assert_eq!(r.delivered, 1000 * 4);
    }

    #[test]
    fn the_host_gets_credits_back() {
        let (mut r, mut inbox) = opened();
        let mut granted = 0;
        for _ in 0..CREDITS {
            for f in r.receive(&host(2, UIH, b"a", None), &mut inbox) {
                if f[1] == UIH | PF {
                    granted += f[3];
                }
            }
        }
        assert!(granted >= CREDITS / 2, "credits come back as they are used");
    }

    #[test]
    fn msc_carries_the_lines_both_ways() {
        let (mut r, mut inbox) = opened();
        // The host's DTR (RTC) and RTS (RTR) on.
        let out = r.receive(
            &host(
                0,
                UIH,
                &[MSC | CR | EA, 2 << 1 | 1, 2 << 2 | CR | EA, EA | RTC | RTR],
                None,
            ),
            &mut inbox,
        );
        assert_eq!(out[0][3], MSC | EA, "a response");
        assert_eq!(r.observed()["dtr"], true);
        let out = r.signal(
            ModemLines {
                dcd: true,
                dsr: true,
                ri: false,
            },
            &[LineEvent::Break, LineEvent::Parity],
        );
        assert_eq!(out[0][6], EA | RTR | RTC | DV);
        assert_eq!(out[0][7], 1 << 4 | 0x02 | EA, "a break");
        assert_eq!(out[1][3], RLS | CR | EA);
    }

    #[test]
    fn another_channel_is_refused() {
        let mut r = Rfcomm::new(1);
        let mut inbox = Inbox::default();
        r.receive(&host(0, SABM | PF, &[], None), &mut inbox);
        let out = r.receive(&host(6, SABM | PF, &[], None), &mut inbox);
        assert_eq!(out[0][1], DM | PF);
    }
}
