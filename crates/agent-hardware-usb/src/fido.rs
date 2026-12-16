//! A FIDO security key on USB: a HID device in the FIDO Alliance usage page carrying CTAPHID
//! (CTAP 2.0 §8.1), the framing every OS and browser speaks to USB security keys, with the
//! authenticator of [`crate::ctap`] behind it.
//!
//! The host writes 64-byte packets to the interrupt OUT endpoint and reads 64-byte packets from
//! the interrupt IN endpoint. A message is an initialization packet (channel, command, length,
//! 57 bytes) and continuation packets (channel, sequence, 59 bytes). A CTAP2 request is
//! answered from a worker thread, so the key can send keepalives and wait for a touch while
//! the USB transport keeps serving.

use crate::ctap::{self, Authenticator};
use crate::descriptors::{self, Identity};
use crate::server::{standard, ControlReply, Function, Setup};
use agent_hardware_core::{PresenceMode, SecurityKey};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use tokio::sync::Notify;
use web_time::{Duration, Instant};

const IN_EP: u8 = 1;
const OUT_EP: u8 = 2;
const PACKET: usize = 64;
const INIT_DATA: usize = PACKET - 7;
const CONT_DATA: usize = PACKET - 5;
/// The longest message 128 continuation packets can carry (§8.1.4).
const MAX_MESSAGE: usize = INIT_DATA + 128 * CONT_DATA;
const BROADCAST: u32 = 0xFFFF_FFFF;

// CTAPHID commands (§8.1.9), without the initialization packet's top bit.
const PING: u8 = 0x01;
const INIT: u8 = 0x06;
const WINK: u8 = 0x08;
const CBOR: u8 = 0x10;
const CANCEL: u8 = 0x11;
const KEEPALIVE: u8 = 0x3B;
const ERROR: u8 = 0x3F;

// CTAPHID_ERROR codes (§8.1.9.1.6).
const ERR_INVALID_CMD: u8 = 0x01;
const ERR_INVALID_LEN: u8 = 0x03;
const ERR_INVALID_SEQ: u8 = 0x04;
const ERR_CHANNEL_BUSY: u8 = 0x06;
const ERR_INVALID_CHANNEL: u8 = 0x0B;

/// INIT's capability flags: WINK, CBOR, and NMSG (no CTAP1/U2F messages) (§8.1.9.1.3).
const CAPABILITIES: u8 = 0x01 | 0x04 | 0x08;
const STATUS_UPNEEDED: u8 = 2;
/// Keepalives go out at least this often while a request waits (§8.1.9.1.7).
const KEEPALIVE_EVERY: Duration = Duration::from_millis(100);
/// How long a request waits for `approve` before it fails as a key nobody touched does.
pub const TOUCH_TIMEOUT: Duration = Duration::from_secs(30);
/// Packets waiting for a host that stopped reading; past this the oldest go.
const MAX_QUEUED: usize = 1024;

/// The report descriptor (FIDO CTAP 2.0 §8.1.8.2): usage page 0xF1D0, usage CTAPHID, one
/// 64-byte input report and one 64-byte output report, no report ids.
pub static REPORT_DESCRIPTOR: [u8; 34] = [
    0x06, 0xD0, 0xF1, // Usage Page (FIDO Alliance)
    0x09, 0x01, // Usage (CTAPHID)
    0xA1, 0x01, // Collection (Application)
    0x09, 0x20, //   Usage (Input Report Data)
    0x15, 0x00, 0x26, 0xFF, 0x00, 0x75, 0x08, 0x95, 0x40, // 0..255, 8 bits, 64 of them
    0x81, 0x02, //   Input (Data, Variable, Absolute)
    0x09, 0x21, //   Usage (Output Report Data)
    0x15, 0x00, 0x26, 0xFF, 0x00, 0x75, 0x08, 0x95, 0x40, 0x91,
    0x02, //   Output (Data, Variable, Absolute)
    0xC0, // End Collection
];

/// Configuration 1: one HID interface, an interrupt IN and an interrupt OUT endpoint of 64
/// bytes polled every 5 ms, as USB security keys have.
fn configuration() -> Vec<u8> {
    let mut body = vec![9, descriptors::DT_INTERFACE, 0, 0, 2, 0x03, 0, 0, 0];
    body.extend_from_slice(&descriptors::hid_descriptor(REPORT_DESCRIPTOR.len() as u16));
    for address in [0x80 | IN_EP, OUT_EP] {
        body.extend_from_slice(&[7, descriptors::DT_ENDPOINT, address, 0x03]);
        body.extend_from_slice(&(PACKET as u16).to_le_bytes());
        body.push(5);
    }
    let total = (9 + body.len()) as u16;
    let mut d = vec![9, descriptors::DT_CONFIGURATION];
    d.extend_from_slice(&total.to_le_bytes());
    d.extend_from_slice(&[1, 1, 0, 0x80, 50]);
    d.extend_from_slice(&body);
    d
}

/// A message being received, packet by packet.
struct Assembly {
    cid: u32,
    cmd: u8,
    total: usize,
    data: Vec<u8>,
    seq: u8,
}

struct Inner {
    configured: bool,
    next_cid: u32,
    assembling: Option<Assembly>,
    out: VecDeque<Vec<u8>>,
    /// The channel whose CTAP2 request is being answered.
    busy: Option<u32>,
    cancel: bool,
    /// The request waiting for a touch, and the agent's answer to it.
    pending: Option<Value>,
    decision: Option<bool>,
    winks: u64,
}

pub struct FidoKey {
    identity: Identity,
    device_descriptor: Vec<u8>,
    configuration: Vec<u8>,
    presence: PresenceMode,
    inner: Mutex<Inner>,
    changed: Condvar,
    authenticator: Mutex<Authenticator>,
    /// What `get` shows of the authenticator, taken after each request: the authenticator
    /// itself is locked while a request waits for a touch.
    snapshot: Mutex<Value>,
    ready: Notify,
    me: Weak<FidoKey>,
}

impl FidoKey {
    pub fn new(identity: Identity, presence: PresenceMode, pin: Option<&str>) -> Arc<Self> {
        let authenticator = Authenticator::new(pin);
        let snapshot = authenticator.view();
        Arc::new_cyclic(|me| FidoKey {
            device_descriptor: descriptors::device(&identity, 64, 0, 0, 0),
            configuration: configuration(),
            identity,
            presence,
            inner: Mutex::new(Inner {
                configured: false,
                next_cid: 1,
                assembling: None,
                out: VecDeque::new(),
                busy: None,
                cancel: false,
                pending: None,
                decision: None,
                winks: 0,
            }),
            changed: Condvar::new(),
            authenticator: Mutex::new(authenticator),
            snapshot: Mutex::new(snapshot),
            ready: Notify::new(),
            me: me.clone(),
        })
    }

    pub fn identity(&self) -> &Identity {
        &self.identity
    }

    pub fn configured(&self) -> bool {
        self.lock().configured
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// What the host and the key have done, for `get`.
    pub fn view(&self) -> Value {
        let mut v = self
            .snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let inner = self.lock();
        v["configured"] = json!(inner.configured);
        v["presence"] = json!(self.presence);
        v["waiting_for_touch"] = inner.pending.clone().unwrap_or(Value::Null);
        v["winks"] = json!(inner.winks);
        v
    }

    /// Queue a message for the host, split into packets.
    fn send(&self, inner: &mut Inner, cid: u32, cmd: u8, payload: &[u8]) {
        for packet in packets(cid, cmd, payload) {
            if inner.out.len() >= MAX_QUEUED {
                inner.out.pop_front();
            }
            inner.out.push_back(packet);
        }
        self.ready.notify_one();
    }

    fn error(&self, inner: &mut Inner, cid: u32, code: u8) {
        self.send(inner, cid, ERROR, &[code]);
    }

    /// One packet from the host.
    fn packet(&self, p: &[u8; PACKET]) {
        let cid = u32::from_be_bytes([p[0], p[1], p[2], p[3]]);
        let mut inner = self.lock();
        if p[4] & 0x80 == 0 {
            // A continuation packet: only the channel being received may send one, in order.
            let seq = p[4];
            let Some(a) = inner.assembling.as_mut().filter(|a| a.cid == cid) else {
                return; // Stray continuations are ignored (§8.1.5.3).
            };
            if seq != a.seq {
                inner.assembling = None;
                return self.error(&mut inner, cid, ERR_INVALID_SEQ);
            }
            a.seq += 1;
            let take = (a.total - a.data.len()).min(CONT_DATA);
            a.data.extend_from_slice(&p[5..5 + take]);
            if a.data.len() == a.total {
                let a = inner.assembling.take().expect("checked above");
                self.dispatch(&mut inner, a.cid, a.cmd, a.data);
            }
            return;
        }
        let cmd = p[4] & 0x7F;
        let total = u16::from_be_bytes([p[5], p[6]]) as usize;
        let data = p[7..7 + total.min(INIT_DATA)].to_vec();
        if cmd == INIT {
            // INIT allocates a channel (on the broadcast channel) or resynchronizes one,
            // abandoning whatever it was doing (§8.1.9.1.3).
            if total != 8 {
                return self.error(&mut inner, cid, ERR_INVALID_LEN);
            }
            if inner.assembling.as_ref().is_some_and(|a| a.cid == cid) {
                inner.assembling = None;
            }
            let channel = if cid == BROADCAST {
                let c = inner.next_cid;
                inner.next_cid = if c >= BROADCAST - 1 { 1 } else { c + 1 };
                c
            } else {
                if inner.busy == Some(cid) {
                    inner.cancel = true;
                    self.changed.notify_all();
                }
                cid
            };
            let mut reply = data;
            reply.extend_from_slice(&channel.to_be_bytes());
            // CTAPHID protocol version 2, then the device's version (1.0.0) and capabilities.
            reply.extend_from_slice(&[2, 1, 0, 0, CAPABILITIES]);
            return self.send(&mut inner, cid, INIT, &reply);
        }
        if cid == 0 || cid == BROADCAST {
            return self.error(&mut inner, cid, ERR_INVALID_CHANNEL);
        }
        if cmd == CANCEL {
            if inner.busy == Some(cid) {
                inner.cancel = true;
                self.changed.notify_all();
            }
            return;
        }
        if inner.busy.is_some() || inner.assembling.as_ref().is_some_and(|a| a.cid != cid) {
            return self.error(&mut inner, cid, ERR_CHANNEL_BUSY);
        }
        if total > MAX_MESSAGE {
            return self.error(&mut inner, cid, ERR_INVALID_LEN);
        }
        if data.len() == total {
            inner.assembling = None;
            self.dispatch(&mut inner, cid, cmd, data);
        } else {
            inner.assembling = Some(Assembly {
                cid,
                cmd,
                total,
                data,
                seq: 0,
            });
        }
    }

    /// A whole message from the host.
    fn dispatch(&self, inner: &mut Inner, cid: u32, cmd: u8, data: Vec<u8>) {
        match cmd {
            PING => self.send(inner, cid, PING, &data),
            WINK => {
                inner.winks += 1;
                self.send(inner, cid, WINK, &[]);
            }
            CBOR if data.is_empty() => self.error(inner, cid, ERR_INVALID_LEN),
            CBOR => {
                inner.busy = Some(cid);
                inner.cancel = false;
                let Some(me) = self.me.upgrade() else { return };
                std::thread::spawn(move || me.answer_cbor(cid, &data));
            }
            // CTAPHID_MSG (CTAP1/U2F) and LOCK are not offered: INIT says NMSG.
            _ => self.error(inner, cid, ERR_INVALID_CMD),
        }
    }

    /// Answer one CTAP2 request, on its own thread.
    fn answer_cbor(&self, cid: u32, message: &[u8]) {
        let (reply, snapshot) = {
            let mut authenticator = self.authenticator.lock().unwrap_or_else(|e| e.into_inner());
            let reply = authenticator.handle(message, &mut |what| self.wait_for_touch(cid, what));
            (reply, authenticator.view())
        };
        *self.snapshot.lock().unwrap_or_else(|e| e.into_inner()) = snapshot;
        let mut inner = self.lock();
        inner.busy = None;
        self.send(&mut inner, cid, CBOR, &reply);
    }

    /// The touch: at once with `--presence auto`; otherwise wait for the agent's `approve`,
    /// telling the host so every 100 ms, until it answers, the host cancels, or time runs out.
    fn wait_for_touch(&self, cid: u32, what: &Value) -> Result<(), u8> {
        if self.presence == PresenceMode::Auto {
            return Ok(());
        }
        let deadline = Instant::now() + TOUCH_TIMEOUT;
        let mut inner = self.lock();
        inner.pending = Some(what.clone());
        inner.decision = None;
        let result = loop {
            if let Some(approved) = inner.decision.take() {
                break if approved {
                    Ok(())
                } else {
                    Err(ctap::ERR_OPERATION_DENIED)
                };
            }
            if inner.cancel {
                break Err(ctap::ERR_KEEPALIVE_CANCEL);
            }
            let now = Instant::now();
            if now >= deadline {
                break Err(ctap::ERR_USER_ACTION_TIMEOUT);
            }
            self.send(&mut inner, cid, KEEPALIVE, &[STATUS_UPNEEDED]);
            inner = self
                .changed
                .wait_timeout(inner, KEEPALIVE_EVERY.min(deadline - now))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        };
        inner.pending = None;
        result
    }
}

/// A message as CTAPHID packets: an initialization packet, then continuations, zero-padded.
fn packets(cid: u32, cmd: u8, payload: &[u8]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut p = Vec::with_capacity(PACKET);
    p.extend_from_slice(&cid.to_be_bytes());
    p.push(0x80 | cmd);
    p.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    let first = payload.len().min(INIT_DATA);
    p.extend_from_slice(&payload[..first]);
    p.resize(PACKET, 0);
    out.push(p);
    for (seq, chunk) in payload[first..].chunks(CONT_DATA).enumerate() {
        let mut p = Vec::with_capacity(PACKET);
        p.extend_from_slice(&cid.to_be_bytes());
        p.push(seq as u8);
        p.extend_from_slice(chunk);
        p.resize(PACKET, 0);
        out.push(p);
    }
    out
}

impl SecurityKey for FidoKey {
    fn presence(&self) -> PresenceMode {
        self.presence
    }

    fn waiting(&self) -> Option<Value> {
        self.lock().pending.clone()
    }

    fn answer(&self, approve: bool) -> Option<Value> {
        let mut inner = self.lock();
        let pending = inner.pending.clone()?;
        inner.decision = Some(approve);
        self.changed.notify_all();
        Some(pending)
    }
}

impl Function for FidoKey {
    fn control(&self, setup: Setup, _data: &[u8]) -> ControlReply {
        const GET_DESCRIPTOR: u8 = 0x06;
        const SET_CONFIGURATION: u8 = 0x09;
        const HID_SET_IDLE: u8 = 0x0A;
        const HID_SET_REPORT: u8 = 0x09;
        match (setup.kind(), setup.recipient(), setup.request) {
            (0, 0, SET_CONFIGURATION) => {
                self.lock().configured = setup.value == 1;
                ControlReply::Ack
            }
            (0, 1, GET_DESCRIPTOR) => match setup.value.to_le_bytes()[1] {
                descriptors::DT_HID_REPORT => ControlReply::Data(REPORT_DESCRIPTOR.to_vec()),
                descriptors::DT_HID => ControlReply::Data(
                    descriptors::hid_descriptor(REPORT_DESCRIPTOR.len() as u16).to_vec(),
                ),
                _ => ControlReply::Stall,
            },
            // Messages go by the interrupt endpoints only; reports by control are not used.
            (1, 1, HID_SET_IDLE | HID_SET_REPORT) => ControlReply::Ack,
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
        let mut packet = self.lock().out.pop_front()?;
        packet.truncate(max_len);
        Some(packet)
    }

    fn unpoll_in(&self, ep: u32, packet: Vec<u8>) {
        if ep == IN_EP as u32 {
            self.lock().out.push_front(packet);
        }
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

    fn bulk_out(&self, ep: u32, data: &[u8]) -> bool {
        if ep != OUT_EP as u32 {
            return false;
        }
        // A short write is padded, as the report is always 64 bytes.
        let mut p = [0u8; PACKET];
        let n = data.len().min(PACKET);
        p[..n].copy_from_slice(&data[..n]);
        self.packet(&p);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A packet the host discarded is sent again before the next one.
    #[test]
    fn a_discarded_packet_is_sent_again() {
        let key = FidoKey::new(identity(), PresenceMode::Auto, None);
        write(&key, BROADCAST, INIT, &[1, 2, 3, 4, 5, 6, 7, 8]);
        let packet = key.poll_in(IN_EP as u32, 64).unwrap();
        key.unpoll_in(IN_EP as u32, packet.clone());
        assert_eq!(key.poll_in(IN_EP as u32, 64).unwrap(), packet);
    }

    fn identity() -> Identity {
        Identity {
            vendor_id: 0x1209,
            product_id: 0x000B,
            bcd_device: 0x0100,
            manufacturer: "agent-hardware".into(),
            product: "Security Key".into(),
            serial: "AH-key1".into(),
        }
    }

    /// Send a message as a host does, packet by packet.
    fn write(key: &FidoKey, cid: u32, cmd: u8, payload: &[u8]) {
        for p in packets(cid, cmd, payload) {
            assert!(key.bulk_out(OUT_EP as u32, &p));
        }
    }

    /// Read one message, skipping keepalives unless asked for.
    fn read(key: &FidoKey, keepalives: bool) -> (u32, u8, Vec<u8>) {
        let start = Instant::now();
        let next = || loop {
            if let Some(p) = key.poll_in(IN_EP as u32, 64) {
                return p;
            }
            assert!(start.elapsed() < Duration::from_secs(5), "no reply");
            std::thread::sleep(Duration::from_millis(1));
        };
        loop {
            let p = next();
            let cid = u32::from_be_bytes([p[0], p[1], p[2], p[3]]);
            let cmd = p[4] & 0x7F;
            let total = u16::from_be_bytes([p[5], p[6]]) as usize;
            let mut data = p[7..7 + total.min(INIT_DATA)].to_vec();
            let mut seq = 0;
            while data.len() < total {
                let c = next();
                assert_eq!(c[4], seq);
                seq += 1;
                let take = (total - data.len()).min(CONT_DATA);
                data.extend_from_slice(&c[5..5 + take]);
            }
            if cmd != KEEPALIVE || keepalives {
                return (cid, cmd, data);
            }
        }
    }

    fn channel(key: &FidoKey) -> u32 {
        write(key, BROADCAST, INIT, &[1, 2, 3, 4, 5, 6, 7, 8]);
        let (cid, cmd, data) = read(key, false);
        assert_eq!(
            (cid, cmd, &data[..8], data[12], data[16]),
            (
                BROADCAST,
                INIT,
                &[1, 2, 3, 4, 5, 6, 7, 8][..],
                2,
                CAPABILITIES
            )
        );
        u32::from_be_bytes([data[8], data[9], data[10], data[11]])
    }

    #[test]
    fn descriptors() {
        let c = configuration();
        assert_eq!(u16::from_le_bytes([c[2], c[3]]) as usize, c.len());
        assert_eq!(c.len(), 9 + 9 + 9 + 7 + 7);
        assert_eq!(
            &c[18 + 7..18 + 9],
            &(REPORT_DESCRIPTOR.len() as u16).to_le_bytes()
        );
    }

    #[test]
    fn channels_ping_and_cbor() {
        let key = FidoKey::new(identity(), PresenceMode::Auto, None);
        let cid = channel(&key);
        assert_ne!(
            cid,
            channel(&key),
            "each INIT on the broadcast channel gets a new channel"
        );

        // A ping long enough to need continuation packets comes back whole.
        let payload: Vec<u8> = (0..300u32).map(|i| i as u8).collect();
        write(&key, cid, PING, &payload);
        assert_eq!(read(&key, false), (cid, PING, payload));

        // getInfo over CBOR.
        write(&key, cid, CBOR, &[0x04]);
        let (_, cmd, reply) = read(&key, false);
        assert_eq!((cmd, reply[0]), (CBOR, ctap::OK));

        // U2F messages are refused; the broadcast channel takes only INIT.
        write(&key, cid, 0x03, &[0; 10]);
        assert_eq!(read(&key, false), (cid, ERROR, vec![ERR_INVALID_CMD]));
        write(&key, BROADCAST, PING, &[1]);
        assert_eq!(
            read(&key, false),
            (BROADCAST, ERROR, vec![ERR_INVALID_CHANNEL])
        );

        // Out-of-order continuation.
        let mut ps = packets(cid, PING, &[7; 100]);
        ps[1][4] = 5;
        for p in ps {
            key.bulk_out(OUT_EP as u32, &p);
        }
        assert_eq!(read(&key, false), (cid, ERROR, vec![ERR_INVALID_SEQ]));

        write(&key, cid, WINK, &[]);
        assert_eq!(read(&key, false).1, WINK);
        assert_eq!(key.view()["winks"], 1);
    }

    /// makeCredential with the minimum: hash, rp, user, ES256.
    fn make_credential() -> Vec<u8> {
        use ciborium::value::Value as C;
        let t = |s: &str| C::Text(s.into());
        let params = C::Map(vec![
            (C::Integer(1.into()), C::Bytes(vec![0; 32])),
            (
                C::Integer(2.into()),
                C::Map(vec![(t("id"), t("example.com"))]),
            ),
            (
                C::Integer(3.into()),
                C::Map(vec![(t("id"), C::Bytes(vec![1])), (t("name"), t("alice"))]),
            ),
            (
                C::Integer(4.into()),
                C::Array(vec![C::Map(vec![
                    (t("alg"), C::Integer((-7).into())),
                    (t("type"), t("public-key")),
                ])]),
            ),
        ]);
        let mut m = vec![0x01];
        ciborium::into_writer(&params, &mut m).unwrap();
        m
    }

    #[test]
    fn waits_for_a_touch() {
        let key = FidoKey::new(identity(), PresenceMode::Manual, None);
        let cid = channel(&key);
        write(&key, cid, CBOR, &make_credential());
        // Keepalives say a touch is needed, and the agent can see what for.
        let (_, cmd, status) = read(&key, true);
        assert_eq!((cmd, status), (KEEPALIVE, vec![STATUS_UPNEEDED]));
        assert_eq!(key.waiting().unwrap()["rp"], "example.com");
        // Another channel finds the key busy.
        let other = channel(&key);
        write(&key, other, PING, &[1]);
        assert_eq!(read(&key, false), (other, ERROR, vec![ERR_CHANNEL_BUSY]));
        assert_eq!(key.answer(true).unwrap()["command"], "make_credential");
        let (_, cmd, reply) = read(&key, false);
        assert_eq!((cmd, reply[0]), (CBOR, ctap::OK));
        assert!(key.waiting().is_none());
        assert_eq!(key.view()["credentials"][0]["rp"], "example.com");

        // Denied, then cancelled by the host.
        write(&key, cid, CBOR, &make_credential());
        while key.waiting().is_none() {
            std::thread::sleep(Duration::from_millis(1));
        }
        key.answer(false);
        assert_eq!(read(&key, false).2, vec![ctap::ERR_OPERATION_DENIED]);
        write(&key, cid, CBOR, &make_credential());
        while key.waiting().is_none() {
            std::thread::sleep(Duration::from_millis(1));
        }
        write(&key, cid, CANCEL, &[]);
        assert_eq!(read(&key, false).2, vec![ctap::ERR_KEEPALIVE_CANCEL]);
        assert!(key.answer(true).is_none(), "nothing waits now");
    }
}
