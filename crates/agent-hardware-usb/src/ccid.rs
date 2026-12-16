//! A smart card reader: the USB CCID class (Chip/Smart Card Interface Devices, rev 1.1), with
//! one slot holding a [`PivCard`]. Every OS has a class driver for it (Windows `usbccid.sys`,
//! macOS's CryptoTokenKit, libccid under pcsc-lite on Linux), so the card reaches PC/SC and
//! from there browsers, SSH agents and login.
//!
//! The reader works at short APDU level (dwFeatures 0x00020000): the host sends whole command
//! APDUs in XfrBlock messages and gets whole responses back, so the card's protocol details
//! (T=1 blocks, waiting times) never cross the bus. Card insertion and removal are reported on
//! the interrupt endpoint (NotifySlotChange) as a reader's switch does.

use crate::descriptors::{self, Identity};
use crate::piv::{atr, PivCard};
use crate::server::{standard, ControlReply, Function, Setup};
use agent_hardware_core::{CardSpec, Result};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::Notify;

const BULK_IN_EP: u8 = 1;
const BULK_OUT_EP: u8 = 2;
const NOTIFY_EP: u8 = 3;

/// The longest message either way: a 10-byte header and a short APDU's 261 bytes
/// (CCID §5.1, dwMaxCCIDMessageLength).
const MAX_MESSAGE: u32 = 271;

// Message types (CCID §6.1, §6.2, §6.3).
const ICC_POWER_ON: u8 = 0x62;
const ICC_POWER_OFF: u8 = 0x63;
const GET_SLOT_STATUS: u8 = 0x65;
const XFR_BLOCK: u8 = 0x6F;
const GET_PARAMETERS: u8 = 0x6C;
const RESET_PARAMETERS: u8 = 0x6D;
const SET_PARAMETERS: u8 = 0x61;
const ESCAPE: u8 = 0x6B;
const ICC_CLOCK: u8 = 0x6E;
const T0_APDU: u8 = 0x6A;
const SECURE: u8 = 0x69;
const MECHANICAL: u8 = 0x71;
const ABORT: u8 = 0x72;
const SET_DATA_RATE: u8 = 0x73;
const DATA_BLOCK: u8 = 0x80;
const SLOT_STATUS: u8 = 0x81;
const PARAMETERS: u8 = 0x82;
const ESCAPE_REPLY: u8 = 0x83;
const DATA_RATE: u8 = 0x84;
const NOTIFY_SLOT_CHANGE: u8 = 0x50;

/// bmCommandStatus, bits 6-7 of bStatus: the command failed.
const FAILED: u8 = 0x40;
// bError (CCID table 6.2-2).
const CMD_NOT_SUPPORTED: u8 = 0x00;
const BAD_SLOT: u8 = 5;
const ICC_MUTE: u8 = 0xFE;

/// T=1 protocol data (CCID table 6.1-7): Fi/Di 372/1, checksum LRC, no extra guard time,
/// BWI 4 / CWI 13, clock stop not allowed, IFSC 254, NAD 0.
const T1_PARAMETERS: [u8; 7] = [0x11, 0x10, 0x00, 0x4D, 0x00, 0xFE, 0x00];
/// 3.58 MHz and 9600 bps: ISO 7816-3's defaults.
const CLOCK_KHZ: u32 = 3580;
const DATA_RATE_BPS: u32 = 9600;

/// The CCID class descriptor (CCID §5.1, table 5.1-1).
fn ccid_descriptor() -> Vec<u8> {
    let mut d = vec![0x36, 0x21];
    d.extend_from_slice(&0x0110u16.to_le_bytes()); // bcdCCID 1.10
    d.push(0); // bMaxSlotIndex: one slot
    d.push(0x07); // bVoltageSupport: 5 V, 3 V, 1.8 V
    d.extend_from_slice(&2u32.to_le_bytes()); // dwProtocols: T=1
    d.extend_from_slice(&CLOCK_KHZ.to_le_bytes()); // dwDefaultClock
    d.extend_from_slice(&CLOCK_KHZ.to_le_bytes()); // dwMaximumClock
    d.push(0); // bNumClockSupported
    d.extend_from_slice(&DATA_RATE_BPS.to_le_bytes()); // dwDataRate
    d.extend_from_slice(&DATA_RATE_BPS.to_le_bytes()); // dwMaxDataRate
    d.push(0); // bNumDataRatesSupported
    d.extend_from_slice(&254u32.to_le_bytes()); // dwMaxIFSD
    d.extend_from_slice(&0u32.to_le_bytes()); // dwSynchProtocols
    d.extend_from_slice(&0u32.to_le_bytes()); // dwMechanical
                                              // dwFeatures: automatic configuration from the ATR, activation, voltage, clock, baud
                                              // rate, parameter negotiation and PPS (0xFE), and short APDU level exchange.
    d.extend_from_slice(&0x0002_00FEu32.to_le_bytes());
    d.extend_from_slice(&MAX_MESSAGE.to_le_bytes()); // dwMaxCCIDMessageLength
    d.push(0xFF); // bClassGetResponse: echo the command's class
    d.push(0xFF); // bClassEnvelope
    d.extend_from_slice(&0u16.to_le_bytes()); // wLcdLayout: none
    d.push(0); // bPINSupport: no PIN pad
    d.push(1); // bMaxCCIDBusySlots
    d
}

/// Configuration 1: one interface, class 0x0B (smart card), with bulk OUT, bulk IN and
/// interrupt IN endpoints.
fn configuration() -> Vec<u8> {
    let mut body = vec![9, descriptors::DT_INTERFACE, 0, 0, 3, 0x0B, 0, 0, 0];
    body.extend(ccid_descriptor());
    body.extend_from_slice(&[7, descriptors::DT_ENDPOINT, BULK_OUT_EP, 0x02, 64, 0, 0]);
    body.extend_from_slice(&[
        7,
        descriptors::DT_ENDPOINT,
        0x80 | BULK_IN_EP,
        0x02,
        64,
        0,
        0,
    ]);
    body.extend_from_slice(&[
        7,
        descriptors::DT_ENDPOINT,
        0x80 | NOTIFY_EP,
        0x03,
        8,
        0,
        16,
    ]);
    let total = (9 + body.len()) as u16;
    let mut c = vec![9, descriptors::DT_CONFIGURATION];
    c.extend_from_slice(&total.to_le_bytes());
    c.extend_from_slice(&[1, 1, 0, 0x80, 50]);
    c.extend(body);
    c
}

struct Reader {
    configured: bool,
    card: PivCard,
    inserted: bool,
    powered: bool,
    /// A bulk OUT message still arriving.
    partial: Vec<u8>,
    /// Response messages for the host, the first perhaps partly taken.
    responses: VecDeque<Vec<u8>>,
    notices: VecDeque<Vec<u8>>,
    messages: u64,
}

impl Reader {
    /// bmICCStatus: 0 present and active, 1 present and inactive, 2 no card.
    fn icc(&self) -> u8 {
        match (self.inserted, self.powered) {
            (false, _) => 2,
            (true, true) => 0,
            (true, false) => 1,
        }
    }

    fn reply(&self, kind: u8, seq: u8, failed: Option<u8>, specific: u8, data: &[u8]) -> Vec<u8> {
        let mut r = vec![kind];
        r.extend_from_slice(&(data.len() as u32).to_le_bytes());
        r.extend_from_slice(&[
            0,
            seq,
            self.icc() | failed.map_or(0, |_| FAILED),
            failed.unwrap_or(0),
            specific,
        ]);
        r.extend_from_slice(data);
        r
    }

    /// Answer one complete PC_to_RDR message.
    fn handle(&mut self, m: &[u8]) -> Vec<u8> {
        self.messages += 1;
        let (kind, slot, seq) = (m[0], m[5], m[6]);
        let data = &m[10..];
        let response_type = match kind {
            ICC_POWER_ON | XFR_BLOCK | SECURE => DATA_BLOCK,
            GET_PARAMETERS | RESET_PARAMETERS | SET_PARAMETERS => PARAMETERS,
            ESCAPE => ESCAPE_REPLY,
            SET_DATA_RATE => DATA_RATE,
            _ => SLOT_STATUS,
        };
        if slot != 0 {
            return self.reply(response_type, seq, Some(BAD_SLOT), 0, &[]);
        }
        match kind {
            ICC_POWER_ON => {
                if !self.inserted {
                    return self.reply(DATA_BLOCK, seq, Some(ICC_MUTE), 0, &[]);
                }
                self.powered = true;
                self.card.reset();
                self.reply(DATA_BLOCK, seq, None, 0, &atr())
            }
            ICC_POWER_OFF => {
                self.powered = false;
                self.card.reset();
                self.reply(SLOT_STATUS, seq, None, 0, &[])
            }
            GET_SLOT_STATUS | ICC_CLOCK | ABORT => self.reply(SLOT_STATUS, seq, None, 0, &[]),
            XFR_BLOCK => {
                if !self.inserted || !self.powered {
                    return self.reply(DATA_BLOCK, seq, Some(ICC_MUTE), 0, &[]);
                }
                let response = self.card.transmit(data);
                self.reply(DATA_BLOCK, seq, None, 0, &response)
            }
            // bProtocolNum 1 (T=1) and its parameters, whatever the host proposes: with an
            // APDU level reader they describe a link the host never sees.
            GET_PARAMETERS | RESET_PARAMETERS | SET_PARAMETERS => {
                if !self.inserted {
                    return self.reply(PARAMETERS, seq, Some(ICC_MUTE), 1, &[]);
                }
                self.reply(PARAMETERS, seq, None, 1, &T1_PARAMETERS)
            }
            SET_DATA_RATE => {
                let mut rate = CLOCK_KHZ.to_le_bytes().to_vec();
                rate.extend_from_slice(&DATA_RATE_BPS.to_le_bytes());
                self.reply(DATA_RATE, seq, None, 0, &rate)
            }
            ESCAPE | SECURE | T0_APDU | MECHANICAL => {
                self.reply(response_type, seq, Some(CMD_NOT_SUPPORTED), 0, &[])
            }
            _ => self.reply(SLOT_STATUS, seq, Some(CMD_NOT_SUPPORTED), 0, &[]),
        }
    }
}

pub struct CardReader {
    identity: Identity,
    device_descriptor: Vec<u8>,
    configuration: Vec<u8>,
    reader: Mutex<Reader>,
    ready: Notify,
}

impl CardReader {
    pub fn new(identity: Identity, spec: &CardSpec) -> Result<Arc<Self>> {
        Ok(Arc::new(CardReader {
            device_descriptor: descriptors::device(&identity, 64, 0, 0, 0),
            configuration: configuration(),
            identity,
            reader: Mutex::new(Reader {
                configured: false,
                card: PivCard::new(spec)?,
                inserted: true,
                powered: false,
                partial: Vec::new(),
                responses: VecDeque::new(),
                notices: VecDeque::new(),
                messages: 0,
            }),
            ready: Notify::new(),
        }))
    }

    pub fn identity(&self) -> &Identity {
        &self.identity
    }

    fn lock(&self) -> MutexGuard<'_, Reader> {
        self.reader.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn configured(&self) -> bool {
        self.lock().configured
    }

    /// Put the card in or take it out, and tell the host. Taking it out powers it down and
    /// loses what it was doing, as pulling a card does.
    pub fn insert(&self, inserted: bool) {
        {
            let mut r = self.lock();
            if r.inserted == inserted {
                return;
            }
            r.inserted = inserted;
            if !inserted {
                r.powered = false;
                r.card.reset();
            }
            // bmSlotICCState for slot 0: bit 0 present, bit 1 changed (CCID §6.3.1).
            let notice = vec![NOTIFY_SLOT_CHANGE, inserted as u8 | 0b10];
            r.notices.truncate(15);
            r.notices.push_back(notice);
        }
        self.ready.notify_one();
    }

    /// How many messages the host has sent, if it has taken everything there is for it: the
    /// count stands still once it has finished with the card.
    pub fn settled(&self) -> Option<u64> {
        let r = self.lock();
        (r.partial.is_empty() && r.responses.is_empty() && r.notices.is_empty())
            .then_some(r.messages)
    }

    pub fn view(&self) -> Value {
        let r = self.lock();
        let mut v = json!({
            "configured": r.configured,
            "inserted": r.inserted,
            "powered": r.powered,
            "messages": r.messages,
        });
        if let (Value::Object(o), Value::Object(card)) = (&mut v, r.card.view()) {
            o.extend(card);
        }
        v
    }
}

impl Function for CardReader {
    fn control(&self, setup: Setup, _data: &[u8]) -> ControlReply {
        const SET_CONFIGURATION: u8 = 0x09;
        const CCID_ABORT: u8 = 0x01;
        match (setup.kind(), setup.recipient(), setup.request) {
            (0, 0, SET_CONFIGURATION) => {
                self.lock().configured = setup.value == 1;
                ControlReply::Ack
            }
            // ABORT goes with an Abort message on the bulk pipe; both just finish here, as
            // every command completes at once. Clock and data rate lists: none to give
            // (bNumClockSupported and bNumDataRatesSupported are 0).
            (1, 1, CCID_ABORT) => ControlReply::Ack,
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
        let mut r = self.lock();
        if ep == NOTIFY_EP as u32 {
            return r.notices.pop_front();
        }
        if ep != BULK_IN_EP as u32 {
            return None;
        }
        let first = r.responses.front_mut()?;
        if first.len() > max_len {
            return Some(first.drain(..max_len).collect());
        }
        r.responses.pop_front()
    }

    // A piece of a response goes back as its own entry: the next transfer sends it, then
    // the rest, the same bytes in the same order.
    fn unpoll_in(&self, ep: u32, data: Vec<u8>) {
        let mut r = self.lock();
        if ep == NOTIFY_EP as u32 {
            r.notices.push_front(data);
        } else if ep == BULK_IN_EP as u32 {
            r.responses.push_front(data);
        }
    }

    fn has_in(&self, ep: u32) -> bool {
        ep == BULK_IN_EP as u32 || ep == NOTIFY_EP as u32
    }

    fn ready(&self) -> &Notify {
        &self.ready
    }

    fn has_out(&self, ep: u32) -> bool {
        ep == BULK_OUT_EP as u32
    }

    fn bulk_out(&self, _ep: u32, data: &[u8]) -> bool {
        let mut answered = false;
        {
            let mut r = self.lock();
            r.partial.extend_from_slice(data);
            // A message may span transfers; answer each as soon as it is whole.
            while r.partial.len() >= 10 {
                let len =
                    u32::from_le_bytes([r.partial[1], r.partial[2], r.partial[3], r.partial[4]]);
                if len > MAX_MESSAGE {
                    // Out of step with the host: drop what we have rather than wait forever.
                    r.partial.clear();
                    break;
                }
                let total = 10 + len as usize;
                if r.partial.len() < total {
                    break;
                }
                let message: Vec<u8> = r.partial.drain(..total).collect();
                let reply = r.handle(&message);
                r.responses.push_back(reply);
                answered = true;
            }
        }
        if answered {
            self.ready.notify_one();
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A response piece the host discarded (it unlinked the transfer after our answer) is
    // sent again, and the response still arrives whole.
    #[test]
    fn a_discarded_response_piece_is_sent_again() {
        let whole = {
            let r = reader();
            r.bulk_out(2, &message(ICC_POWER_ON, 1, &[]));
            r.poll_in(1, 512).unwrap()
        };
        let r = reader();
        r.bulk_out(2, &message(ICC_POWER_ON, 1, &[]));
        let piece = r.poll_in(1, 4).unwrap();
        r.unpoll_in(1, piece);
        let mut again = r.poll_in(1, 4).unwrap();
        again.extend(r.poll_in(1, 512).unwrap());
        assert_eq!(again, whole);
    }

    fn reader() -> Arc<CardReader> {
        let identity = Identity {
            vendor_id: 0x1209,
            product_id: 0x000F,
            bcd_device: 0x0100,
            manufacturer: "agent-hardware".into(),
            product: "Smart Card Reader".into(),
            serial: "AH-card1".into(),
        };
        CardReader::new(identity, &CardSpec::default()).unwrap()
    }

    fn message(kind: u8, seq: u8, data: &[u8]) -> Vec<u8> {
        let mut m = vec![kind];
        m.extend_from_slice(&(data.len() as u32).to_le_bytes());
        m.extend_from_slice(&[0, seq, 0, 0, 0]);
        m.extend_from_slice(data);
        m
    }

    #[test]
    fn descriptor_layout() {
        let c = configuration();
        assert_eq!(u16::from_le_bytes([c[2], c[3]]) as usize, c.len());
        assert_eq!(ccid_descriptor().len(), 0x36);
        let mut at = 0;
        let mut kinds = Vec::new();
        while at < c.len() {
            kinds.push(c[at + 1]);
            at += c[at] as usize;
        }
        assert_eq!(
            (at, kinds),
            (c.len(), vec![0x02, 0x04, 0x21, 0x05, 0x05, 0x05])
        );
    }

    #[test]
    fn powers_on_exchanges_and_notices_removal() {
        let r = reader();
        // A message split across two transfers, as a host may send it.
        let on = message(ICC_POWER_ON, 1, &[]);
        r.bulk_out(2, &on[..4]);
        assert!(r.poll_in(1, 512).is_none());
        r.bulk_out(2, &on[4..]);
        let reply = r.poll_in(1, 512).unwrap();
        assert_eq!(
            (reply[0], reply[6], reply[7], &reply[10..]),
            (DATA_BLOCK, 1, 0, atr().as_slice())
        );

        let select = [
            0x00, 0xA4, 0x04, 0x00, 0x05, 0xA0, 0x00, 0x00, 0x03, 0x08, 0x00,
        ];
        r.bulk_out(2, &message(XFR_BLOCK, 2, &select));
        let reply = r.poll_in(1, 512).unwrap();
        assert_eq!(&reply[reply.len() - 2..], &[0x90, 0x00]);
        // A host reading in 64-byte packets gets the same bytes.
        r.bulk_out(2, &message(XFR_BLOCK, 3, &select));
        let mut whole = Vec::new();
        while let Some(part) = r.poll_in(1, 64) {
            whole.extend(part);
        }
        assert_eq!(whole[10..], reply[10..]);

        assert_eq!(r.settled(), Some(3));
        r.insert(false);
        assert_eq!(r.settled(), None, "the host has yet to hear of it");
        assert_eq!(r.poll_in(3, 8).unwrap(), vec![NOTIFY_SLOT_CHANGE, 0b10]);
        r.bulk_out(2, &message(XFR_BLOCK, 4, &select));
        let reply = r.poll_in(1, 512).unwrap();
        assert_eq!(
            (reply[7] & 0x03, reply[7] & FAILED, reply[8]),
            (2, FAILED, ICC_MUTE),
            "no card"
        );
        r.insert(true);
        assert_eq!(r.poll_in(3, 8).unwrap(), vec![NOTIFY_SLOT_CHANGE, 0b11]);
        assert_eq!(r.view()["powered"], false);
    }
}
