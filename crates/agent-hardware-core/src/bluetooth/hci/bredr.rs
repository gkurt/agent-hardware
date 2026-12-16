//! The controller's BR/EDR side (Core 5.4, Vol 4 Part E): inquiry results for the Classic
//! peripherals in range, the remote name, paging them into ACL connections, and Secure Simple
//! Pairing's events and replies (§7.1.10 to §7.1.36, §7.7.40 to §7.7.49).
//!
//! The controller is both ends of each link: the peripheral's link manager answers at once,
//! so a page completes as soon as it starts and a name request at once.

use super::*;
use crate::bluetooth::classic::{ClassicPeripheral, HostAsk, LinkKey, Outcome};

/// How long after an inquiry starts a device in range answers it: one train's scan, about
/// 100 ms, as an inquiry usually hears a device close by in its first second.
const INQUIRY_ANSWER_US: u64 = 100_000;
/// One baseband slot, the unit of the page timeout (§7.3.16).
const SLOT_US: u64 = 625;
/// 20 s, in slots (§7.3.41).
const DEFAULT_SUPERVISION_TIMEOUT: u16 = 0x7D00;
/// Mode Change's modes (§7.7.20).
const ACTIVE: u8 = 0;
const SNIFF: u8 = 2;

/// A Classic peripheral in range.
#[derive(Debug)]
pub(super) struct ClassicInRange {
    pub(super) id: String,
    pub(super) peripheral: ClassicPeripheral,
    /// Whether it answers inquiries (`ble advertise`), and whether it is in range at all.
    discoverable: bool,
    in_range: bool,
    /// Whether the running inquiry has had it.
    inquired: bool,
    /// Inquiry results the host has had of it.
    found: u64,
}

/// Who asked for the authentication under way on a link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Asker {
    /// The host, with Authentication Requested: it gets Authentication Complete.
    Host,
    /// The peripheral, which encrypts the link once it has a key (`ble <id> pair`).
    Peripheral,
}

/// A BR/EDR connection to a Classic peripheral.
#[derive(Debug)]
pub(super) struct ClassicLink {
    pub(super) handle: u16,
    pub(super) peer: String,
    pub(super) address: [u8; 6],
    rx: Vec<u8>,
    key: Option<LinkKey>,
    pub(super) encrypted: bool,
    authenticating: Option<Asker>,
    link_policy: u16,
    /// When the host wants unsent data dropped, in slots; 0 is never (§7.3.29).
    flush_timeout: u16,
    /// How long without the peer ends the connection, in slots (§7.3.41).
    supervision_timeout: u16,
    /// The host's role, central until it or the peripheral switches.
    role: u8,
    /// Whether the link is in sniff mode.
    sniff: bool,
    /// Its voice link, during a call.
    pub(super) sco: Option<super::sco::Sco>,
}

impl HciController {
    /// Put a Classic peripheral in range: discoverable and connectable.
    pub fn add_classic(&mut self, id: &str, peripheral: ClassicPeripheral) {
        self.remove_peripheral(id);
        self.classic_air.push(ClassicInRange {
            id: id.to_string(),
            peripheral,
            discoverable: true,
            in_range: true,
            inquired: false,
            found: 0,
        });
    }

    /// An inquiry started: every device in range answers it again.
    pub(super) fn inquiry_started(&mut self) {
        for p in &mut self.classic_air {
            p.inquired = false;
        }
    }

    /// Inquiry results due by `now`, and a page that timed out.
    pub(super) fn bredr_tick(&mut self, now: u64) {
        if let Some((address, until)) = self.paging {
            if now >= until {
                self.paging = None;
                self.connection_complete(PAGE_TIMEOUT, 0, address);
            }
        }
        let s = &self.settings;
        if s.inquiry_until.is_none() || now < s.inquiry_started + INQUIRY_ANSWER_US {
            return;
        }
        // Each device answers the general inquiry access code; a limited one asks only for
        // devices in limited discoverable mode, which these are not.
        if s.inquiry_lap != GIAC {
            return;
        }
        let mode = s.inquiry_mode;
        let mut results = Vec::new();
        for p in self
            .classic_air
            .iter_mut()
            .filter(|p| p.discoverable && p.in_range && !p.inquired)
        {
            p.inquired = true;
            p.found += 1;
            let d = &p.peripheral;
            // One response: the address, page scan repetition mode R1, the class, a clock
            // offset, and per mode the RSSI and the EIR (§7.7.2, §7.7.33, §7.7.38).
            let mut r = vec![1];
            r.extend(reversed(d.address()));
            r.push(1);
            match mode {
                0 => {
                    r.extend([0, 0]);
                    r.extend(d.class());
                    r.extend([0, 0]);
                    results.push((EV_INQUIRY_RESULT, r));
                }
                1 => {
                    r.push(0);
                    r.extend(d.class());
                    r.extend([0, 0, d.rssi() as u8]);
                    results.push((EV_INQUIRY_RESULT_RSSI, r));
                }
                _ => {
                    r.push(0);
                    r.extend(d.class());
                    r.extend([0, 0, d.rssi() as u8]);
                    r.extend(d.eir());
                    results.push((EV_EXTENDED_INQUIRY_RESULT, r));
                }
            }
        }
        for (code, r) in results {
            self.event(code, &r);
        }
    }

    /// A free connection handle, LE or BR/EDR.
    pub(super) fn new_handle(&mut self) -> u16 {
        let mut handle = self.next_handle;
        let taken = |c: &Self, h: u16| {
            c.links.iter().any(|l| l.handle == h)
                || c.classic_links
                    .iter()
                    .any(|l| l.handle == h || l.sco.as_ref().is_some_and(|s| s.handle == h))
        };
        while taken(self, handle) {
            handle = handle % MAX_HANDLE + 1;
        }
        self.next_handle = handle % MAX_HANDLE + 1;
        handle
    }

    fn connection_complete(&mut self, status: u8, handle: u16, address: [u8; 6]) {
        let mut e = vec![status];
        e.extend(handle.to_le_bytes());
        e.extend(reversed(address));
        // An ACL link, not encrypted (§7.7.3).
        e.extend([0x01, 0x00]);
        self.event(EV_CONNECTION_COMPLETE, &e);
    }

    fn classic_by_address(&self, address: [u8; 6]) -> Option<usize> {
        self.classic_air
            .iter()
            .position(|p| p.in_range && p.peripheral.address() == address)
    }

    fn classic_link_by_address(&self, address: [u8; 6]) -> Option<usize> {
        self.classic_links.iter().position(|l| l.address == address)
    }

    pub(super) fn classic_link(&self, p: &[u8]) -> Option<usize> {
        let handle = u16::from_le_bytes([p[0], p[1]]);
        self.classic_links.iter().position(|l| l.handle == handle)
    }

    pub(super) fn peer(&mut self, link: usize) -> Option<&mut ClassicPeripheral> {
        let id = &self.classic_links[link].peer;
        self.classic_air
            .iter_mut()
            .find(|p| &p.id == id)
            .map(|p| &mut p.peripheral)
    }

    /// End BR/EDR connection `index`, for `reason`.
    pub(super) fn classic_disconnect(&mut self, index: usize, reason: u8) {
        // Its voice link goes first, as a host expects (§7.7.5).
        self.sco_disconnect(index, reason);
        let link = self.classic_links.remove(index);
        self.flush(link.handle);
        if let Some(p) = self.classic_air.iter_mut().find(|p| p.id == link.peer) {
            p.peripheral.disconnected();
        }
        let mut e = vec![SUCCESS];
        e.extend(link.handle.to_le_bytes());
        e.push(reason);
        self.event(EV_DISCONNECTION_COMPLETE, &e);
    }

    /// One whole L2CAP frame from the host on a BR/EDR link, for the peripheral.
    pub(super) fn classic_acl(&mut self, index: usize, head: u16, data: &[u8]) {
        let link = &mut self.classic_links[index];
        if head >> 12 & 0b11 == PB_CONTINUING {
            link.rx.extend_from_slice(data);
        } else {
            link.rx = data.to_vec();
        }
        let Some(&[l0, l1, c0, c1]) = link.rx.first_chunk::<4>() else {
            return;
        };
        let length = usize::from(u16::from_le_bytes([l0, l1]));
        if link.rx.len() < 4 + length {
            return;
        }
        let frame = std::mem::take(&mut link.rx);
        let handle = link.handle;
        let Some(p) = self.peer(index) else { return };
        let answers = p.l2cap(u16::from_le_bytes([c0, c1]), &frame[4..4 + length]);
        self.send_classic(handle, answers);
    }

    /// L2CAP payloads for the host on a BR/EDR link, in ACL packets of at most the BR/EDR
    /// buffer size.
    fn send_classic(&mut self, handle: u16, payloads: Vec<(u16, Vec<u8>)>) {
        for (cid, payload) in payloads {
            let frame = l2cap::frame(cid, &payload);
            for (n, chunk) in frame.chunks(usize::from(ACL_MTU)).enumerate() {
                let pb = if n == 0 { PB_FIRST } else { PB_CONTINUING };
                let mut packet = (handle | pb << 12).to_le_bytes().to_vec();
                packet.extend((chunk.len() as u16).to_le_bytes());
                packet.extend_from_slice(chunk);
                self.acl_out.push_back(packet);
            }
        }
    }

    /// Bytes for the host's end of a serial port.
    pub fn serial_send(&mut self, id: &str, data: &[u8]) {
        let handle = self
            .classic_links
            .iter()
            .find(|l| l.peer == id)
            .map(|l| l.handle);
        let Some(p) = self.classic_air.iter_mut().find(|p| p.id == id) else {
            return;
        };
        let payloads = p.peripheral.serial_send(data);
        if let Some(h) = handle {
            self.send_classic(h, payloads);
        }
    }

    pub fn serial_signal(
        &mut self,
        id: &str,
        lines: crate::ModemLines,
        events: &[crate::LineEvent],
    ) {
        let handle = self
            .classic_links
            .iter()
            .find(|l| l.peer == id)
            .map(|l| l.handle);
        let Some(p) = self.classic_air.iter_mut().find(|p| p.id == id) else {
            return;
        };
        let payloads = p.peripheral.serial_signal(lines, events);
        if let Some(h) = handle {
            self.send_classic(h, payloads);
        }
    }

    /// A headset button pressed or released on Classic earbuds: what it did.
    pub fn headset_button(
        &mut self,
        id: &str,
        button: crate::HeadsetButton,
        down: bool,
    ) -> Result<Value> {
        let handle = self
            .classic_links
            .iter()
            .find(|l| l.peer == id)
            .map(|l| l.handle);
        let Some(p) = self.classic_air.iter_mut().find(|p| p.id == id) else {
            return Err(Error::invalid(format!(
                "{id} is not in range of this adapter"
            )));
        };
        let (done, payloads) = p.peripheral.headset_button(button, down)?;
        if let Some(h) = handle {
            self.send_classic(h, payloads);
        }
        Ok(done)
    }

    /// Earbuds' battery changed: they tell the host, if one has them connected.
    pub fn headset_battery(&mut self, id: &str, battery: crate::PeripheralBattery) -> Result<()> {
        let handle = self
            .classic_links
            .iter()
            .find(|l| l.peer == id)
            .map(|l| l.handle);
        let Some(p) = self.classic_air.iter_mut().find(|p| p.id == id) else {
            return Err(Error::invalid(format!(
                "{id} is not in range of this adapter"
            )));
        };
        let payloads = p.peripheral.set_battery(battery)?;
        if let Some(h) = handle {
            self.send_classic(h, payloads);
        }
        Ok(())
    }

    /// Earbuds moved in or out of the ears: they tell the host, if one has them connected.
    pub fn headset_wear(&mut self, id: &str, wear: crate::Wear) -> Result<()> {
        let handle = self
            .classic_links
            .iter()
            .find(|l| l.peer == id)
            .map(|l| l.handle);
        let Some(p) = self.classic_air.iter_mut().find(|p| p.id == id) else {
            return Err(Error::invalid(format!(
                "{id} is not in range of this adapter"
            )));
        };
        let payloads = p.peripheral.set_wear(wear)?;
        if let Some(h) = handle {
            self.send_classic(h, payloads);
        }
        Ok(())
    }

    fn random(&mut self) -> u64 {
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.rng = x;
        x
    }

    /// Ask the host for its link key, for `asker`.
    fn authenticate(&mut self, index: usize, asker: Asker) {
        self.classic_links[index].authenticating = Some(asker);
        let address = self.classic_links[index].address;
        self.event(EV_LINK_KEY_REQUEST, &reversed(address));
    }

    /// Authentication on link `index` ended with `status`: the host gets Authentication
    /// Complete if it asked, and the peripheral encrypts the link if it asked.
    fn authenticated(&mut self, index: usize, status: u8) {
        let Some(asker) = self.classic_links[index].authenticating.take() else {
            return;
        };
        let handle = self.classic_links[index].handle;
        let [lo, hi] = handle.to_le_bytes();
        match asker {
            Asker::Host => self.event(EV_AUTHENTICATION_COMPLETE, &[status, lo, hi]),
            Asker::Peripheral if status == SUCCESS => self.set_encryption(index, true),
            Asker::Peripheral => {}
        }
    }

    fn set_encryption(&mut self, index: usize, on: bool) {
        self.classic_links[index].encrypted = on;
        let [lo, hi] = self.classic_links[index].handle.to_le_bytes();
        if let Some(p) = self.peer(index) {
            p.set_encrypted(on);
        }
        // Encryption on is E0 for a P-192 key (§7.7.8).
        self.event(EV_ENCRYPTION_CHANGE, &[SUCCESS, lo, hi, on as u8]);
    }

    /// Where a pairing stands after an answer.
    fn pairing_outcome(&mut self, index: usize, outcome: Outcome) {
        let address = reversed(self.classic_links[index].address);
        match outcome {
            Outcome::Waiting => {}
            Outcome::Paired { authenticated } => {
                let mut key = [0u8; 16];
                key[..8].copy_from_slice(&self.random().to_le_bytes());
                key[8..].copy_from_slice(&self.random().to_le_bytes());
                let link_key = LinkKey { key, authenticated };
                if let Some(p) = self.peer(index) {
                    p.paired(link_key);
                }
                self.classic_links[index].key = Some(link_key);
                self.event(
                    EV_SIMPLE_PAIRING_COMPLETE,
                    &[&[SUCCESS][..], &address].concat(),
                );
                // Key type: authenticated or unauthenticated combination key from P-192
                // (§7.7.24); the link has no Secure Connections.
                self.event(
                    EV_LINK_KEY_NOTIFICATION,
                    &[
                        &address[..],
                        &key,
                        &[if authenticated { 0x05 } else { 0x04 }],
                    ]
                    .concat(),
                );
                self.authenticated(index, SUCCESS);
            }
            Outcome::Failed(status) => {
                self.event(
                    EV_SIMPLE_PAIRING_COMPLETE,
                    &[&[status][..], &address].concat(),
                );
                self.authenticated(index, status);
            }
        }
    }

    /// The BR/EDR commands: a reply, or `None` for a command that is not one of them.
    pub(super) fn bredr_answer(&mut self, opcode: u16, p: &[u8], now: u64) -> Option<Reply> {
        let sized = |n: usize| p.len() == n;
        let address = |p: &[u8]| reversed(p[..6].try_into().expect("6 octets"));
        let complete = |status: u8, rest: &[u8]| Reply::Complete([&[status][..], rest].concat());
        Some(match opcode {
            // The address, packet types, page scan repetition mode, a reserved octet, the
            // clock offset and whether to allow a role switch (§7.1.5).
            CREATE_CONNECTION if sized(13) => {
                let a = address(p);
                if self.classic_link_by_address(a).is_some() {
                    return Some(Reply::Status(CONNECTION_ALREADY_EXISTS));
                }
                if self.paging.is_some() {
                    return Some(Reply::Status(DISALLOWED));
                }
                if self.classic_by_address(a).is_none() {
                    // Nobody answers the page: it times out.
                    self.paging = Some((a, now + u64::from(self.settings.page_timeout) * SLOT_US));
                    return Some(Reply::Status(SUCCESS));
                }
                let i = self.classic_by_address(a).expect("found");
                let handle = self.new_handle();
                // A new connection takes the default policy (§7.2.12).
                let link_policy = self.settings.link_policy;
                let peer = self.classic_air[i].id.clone();
                self.classic_links.push(ClassicLink {
                    handle,
                    peer,
                    address: a,
                    rx: Vec::new(),
                    key: None,
                    encrypted: false,
                    authenticating: None,
                    link_policy,
                    flush_timeout: 0,
                    supervision_timeout: DEFAULT_SUPERVISION_TIMEOUT,
                    role: CENTRAL,
                    sniff: false,
                    sco: None,
                });
                self.connection_complete(SUCCESS, handle, a);
                Reply::Status(SUCCESS)
            }
            // A cancelled page completes with Unknown Connection Identifier (§7.1.7).
            CREATE_CONNECTION_CANCEL if sized(6) => {
                let a = address(p);
                if self.paging.is_some_and(|(b, _)| b == a) {
                    self.paging = None;
                    self.connection_complete(UNKNOWN_CONNECTION, 0, a);
                    return Some(complete(SUCCESS, &p[..6]));
                }
                complete(DISALLOWED, &p[..6])
            }
            // The address, page scan repetition mode, a reserved octet and the clock offset
            // (§7.1.19). The name comes at once; a device not yet connected also tells the
            // host's features first, Secure Simple Pairing among them (§7.7.50).
            REMOTE_NAME_REQUEST if sized(10) => {
                let a = address(p);
                let mut e = vec![SUCCESS];
                e.extend_from_slice(&p[..6]);
                match self.classic_by_address(a) {
                    Some(i) => {
                        if self.classic_link_by_address(a).is_none() {
                            self.event(
                                EV_REMOTE_HOST_FEATURES,
                                &[&p[..6], &[0x01, 0, 0, 0, 0, 0, 0, 0][..]].concat(),
                            );
                        }
                        let mut name = self.classic_air[i].peripheral.name().as_bytes().to_vec();
                        name.resize(NAME_LEN, 0);
                        e.extend(name);
                    }
                    None => {
                        e[0] = PAGE_TIMEOUT;
                        e.extend([0; NAME_LEN]);
                    }
                }
                self.event(EV_REMOTE_NAME_COMPLETE, &e);
                Reply::Status(SUCCESS)
            }
            // Names come at once, so none is ever under way to cancel.
            REMOTE_NAME_REQUEST_CANCEL if sized(6) => complete(INVALID_PARAMETERS, &p[..6]),
            READ_REMOTE_FEATURES if sized(2) => {
                if self.classic_link(p).is_none() {
                    return Some(Reply::Status(UNKNOWN_CONNECTION));
                }
                self.event(
                    EV_REMOTE_FEATURES,
                    &[&[SUCCESS, p[0], p[1]][..], &FEATURES].concat(),
                );
                Reply::Status(SUCCESS)
            }
            // Page 0 is the controller's features, page 1 the host's: Secure Simple Pairing
            // (Host Support), bit 64 (Vol 2 Part C §3.3).
            READ_REMOTE_EXTENDED_FEATURES if sized(3) => {
                if self.classic_link(p).is_none() {
                    return Some(Reply::Status(UNKNOWN_CONNECTION));
                }
                let features = match p[2] {
                    0 => FEATURES,
                    1 => [0x01, 0, 0, 0, 0, 0, 0, 0],
                    _ => return Some(Reply::Status(INVALID_PARAMETERS)),
                };
                self.event(
                    EV_REMOTE_EXTENDED_FEATURES,
                    &[
                        &[SUCCESS, p[0], p[1], p[2], MAX_FEATURES_PAGE][..],
                        &features,
                    ]
                    .concat(),
                );
                Reply::Status(SUCCESS)
            }
            READ_CLOCK_OFFSET if sized(2) => {
                if self.classic_link(p).is_none() {
                    return Some(Reply::Status(UNKNOWN_CONNECTION));
                }
                self.event(EV_CLOCK_OFFSET, &[SUCCESS, p[0], p[1], 0, 0]);
                Reply::Status(SUCCESS)
            }
            CHANGE_CONNECTION_PACKET_TYPE if sized(4) => {
                if self.classic_link(p).is_none() {
                    return Some(Reply::Status(UNKNOWN_CONNECTION));
                }
                self.event(EV_PACKET_TYPE_CHANGED, &[SUCCESS, p[0], p[1], p[2], p[3]]);
                Reply::Status(SUCCESS)
            }
            WRITE_LINK_SUPERVISION_TIMEOUT if sized(4) => match self.classic_link(p) {
                Some(i) => {
                    self.classic_links[i].supervision_timeout = u16::from_le_bytes([p[2], p[3]]);
                    complete(SUCCESS, &p[..2])
                }
                None => complete(UNKNOWN_CONNECTION, &p[..2]),
            },
            READ_LINK_SUPERVISION_TIMEOUT if sized(2) => match self.classic_link(p) {
                Some(i) => complete(
                    SUCCESS,
                    &[
                        &p[..2],
                        &self.classic_links[i].supervision_timeout.to_le_bytes()[..],
                    ]
                    .concat(),
                ),
                None => complete(UNKNOWN_CONNECTION, &[p[0], p[1], 0, 0]),
            },
            ROLE_DISCOVERY if sized(2) => match self.classic_link(p) {
                Some(i) => complete(SUCCESS, &[p[0], p[1], self.classic_links[i].role]),
                None => complete(UNKNOWN_CONNECTION, &[p[0], p[1], 0]),
            },
            READ_AUTOMATIC_FLUSH_TIMEOUT if sized(2) => match self.classic_link(p) {
                Some(i) => complete(
                    SUCCESS,
                    &[
                        &p[..2],
                        &self.classic_links[i].flush_timeout.to_le_bytes()[..],
                    ]
                    .concat(),
                ),
                None => complete(UNKNOWN_CONNECTION, &[p[0], p[1], 0, 0]),
            },
            // Data goes at once, so none is ever old enough to flush.
            WRITE_AUTOMATIC_FLUSH_TIMEOUT if sized(4) => match self.classic_link(p) {
                Some(i) => {
                    self.classic_links[i].flush_timeout = u16::from_le_bytes([p[2], p[3]]);
                    complete(SUCCESS, &p[..2])
                }
                None => complete(UNKNOWN_CONNECTION, &p[..2]),
            },
            // The power now, or the most there is (§7.3.35): always 0 dBm.
            READ_TRANSMIT_POWER_LEVEL if sized(3) && p[2] <= 1 => match self.classic_link(p) {
                Some(_) => complete(SUCCESS, &[p[0], p[1], 0]),
                None => complete(UNKNOWN_CONNECTION, &[p[0], p[1], 0]),
            },
            // 255 is the best there is (§7.5.3): nothing is lost.
            READ_LINK_QUALITY if sized(2) => match self.classic_link(p) {
                Some(_) => complete(SUCCESS, &[p[0], p[1], 0xFF]),
                None => complete(UNKNOWN_CONNECTION, &[p[0], p[1], 0]),
            },
            // On BR/EDR it is how far the signal is from the golden receive range, in dB
            // (§7.5.4): 0 is inside it.
            READ_RSSI if sized(2) && self.classic_link(p).is_some() => {
                complete(SUCCESS, &[p[0], p[1], 0])
            }
            // A handle, flags, a service type, and four flow values (§7.2.6). The link gives any
            // host what it asks for, so the event has the same (§7.7.13).
            QOS_SETUP if sized(20) => {
                if self.classic_link(p).is_none() {
                    return Some(Reply::Status(UNKNOWN_CONNECTION));
                }
                self.event(EV_QOS_SETUP_COMPLETE, &[&[SUCCESS][..], p].concat());
                Reply::Status(SUCCESS)
            }
            // The device's address and the host's new role (§7.2.8). The peripheral agrees. The
            // host hears of a switch only if its role changed (§7.7.18).
            SWITCH_ROLE if sized(7) && p[6] <= 1 => {
                let Some(i) = self.classic_link_by_address(address(p)) else {
                    return Some(Reply::Status(UNKNOWN_CONNECTION));
                };
                if self.classic_links[i].role != p[6] {
                    self.classic_links[i].role = p[6];
                    self.event(EV_ROLE_CHANGE, &[&[SUCCESS][..], p].concat());
                }
                Reply::Status(SUCCESS)
            }
            // A handle, the longest and shortest interval, an attempt and a timeout (§7.2.2).
            // Intervals are even, and the link takes the longest. Data still goes at once.
            SNIFF_MODE if sized(10) => {
                let Some(i) = self.classic_link(p) else {
                    return Some(Reply::Status(UNKNOWN_CONNECTION));
                };
                let (max, min) = (
                    u16::from_le_bytes([p[2], p[3]]),
                    u16::from_le_bytes([p[4], p[5]]),
                );
                if min < 2 || min > max || min % 2 == 1 || max % 2 == 1 {
                    return Some(Reply::Status(INVALID_PARAMETERS));
                }
                if self.classic_links[i].sniff {
                    return Some(Reply::Status(DISALLOWED));
                }
                self.classic_links[i].sniff = true;
                self.event(EV_MODE_CHANGE, &[SUCCESS, p[0], p[1], SNIFF, p[2], p[3]]);
                Reply::Status(SUCCESS)
            }
            EXIT_SNIFF_MODE if sized(2) => {
                let Some(i) = self.classic_link(p) else {
                    return Some(Reply::Status(UNKNOWN_CONNECTION));
                };
                if !std::mem::take(&mut self.classic_links[i].sniff) {
                    return Some(Reply::Status(DISALLOWED));
                }
                self.event(EV_MODE_CHANGE, &[SUCCESS, p[0], p[1], ACTIVE, 0, 0]);
                Reply::Status(SUCCESS)
            }
            READ_LINK_POLICY if sized(2) => match self.classic_link(p) {
                Some(i) => complete(
                    SUCCESS,
                    &[
                        &p[..2],
                        &self.classic_links[i].link_policy.to_le_bytes()[..],
                    ]
                    .concat(),
                ),
                None => complete(UNKNOWN_CONNECTION, &[p[0], p[1], 0, 0]),
            },
            WRITE_LINK_POLICY if sized(4) => match self.classic_link(p) {
                Some(i) => {
                    self.classic_links[i].link_policy = u16::from_le_bytes([p[2], p[3]]);
                    complete(SUCCESS, &p[..2])
                }
                None => complete(UNKNOWN_CONNECTION, &p[..2]),
            },
            AUTHENTICATION_REQUESTED if sized(2) => {
                let Some(i) = self.classic_link(p) else {
                    return Some(Reply::Status(UNKNOWN_CONNECTION));
                };
                self.authenticate(i, Asker::Host);
                Reply::Status(SUCCESS)
            }
            // The host's key for the device (§7.1.10): the device has the same one, has none
            // (PIN or Key Missing), or has another (Authentication Failure), as its link
            // manager finds when it answers the challenge.
            LINK_KEY_REQUEST_REPLY if sized(22) => {
                let Some(i) = self.classic_link_by_address(address(p)) else {
                    return Some(complete(UNKNOWN_CONNECTION, &p[..6]));
                };
                let key: [u8; 16] = p[6..22].try_into().expect("16");
                let status = match self.peer(i).and_then(|d| d.bond()) {
                    Some(b) if b.key == key => {
                        self.classic_links[i].key = Some(b);
                        SUCCESS
                    }
                    Some(_) => AUTHENTICATION_FAILURE,
                    None => PIN_OR_KEY_MISSING,
                };
                self.authenticated(i, status);
                complete(SUCCESS, &p[..6])
            }
            // No key: Secure Simple Pairing starts, with the host's IO capability first.
            LINK_KEY_REQUEST_NEGATIVE_REPLY if sized(6) => {
                let Some(i) = self.classic_link_by_address(address(p)) else {
                    return Some(complete(UNKNOWN_CONNECTION, &p[..6]));
                };
                if self.settings.simple_pairing {
                    self.event(EV_IO_CAPABILITY_REQUEST, &p[..6]);
                } else {
                    // Legacy pairing with a PIN is not offered.
                    self.authenticated(i, AUTHENTICATION_FAILURE);
                }
                complete(SUCCESS, &p[..6])
            }
            // The host's IO capability, OOB data present, and authentication requirements
            // (§7.1.29). The device answers with its own, and the model they choose says
            // what the host's user is asked.
            IO_CAPABILITY_REQUEST_REPLY if sized(9) => {
                let Some(i) = self.classic_link_by_address(address(p)) else {
                    return Some(complete(UNKNOWN_CONNECTION, &p[..6]));
                };
                let random = self.random() as u32;
                let Some(d) = self.peer(i) else {
                    return Some(complete(UNKNOWN_CONNECTION, &p[..6]));
                };
                let (io, auth) = d.io_capability();
                let ask = d.start_pairing(p[6], p[8], random);
                self.event(
                    EV_IO_CAPABILITY_RESPONSE,
                    &[&p[..6], &[io, 0, auth][..]].concat(),
                );
                match ask {
                    HostAsk::Confirm(n) => self.event(
                        EV_USER_CONFIRMATION_REQUEST,
                        &[&p[..6], &n.to_le_bytes()[..]].concat(),
                    ),
                    HostAsk::Passkey => self.event(EV_USER_PASSKEY_REQUEST, &p[..6]),
                    HostAsk::Show(n) => self.event(
                        EV_USER_PASSKEY_NOTIFICATION,
                        &[&p[..6], &n.to_le_bytes()[..]].concat(),
                    ),
                }
                complete(SUCCESS, &p[..6])
            }
            IO_CAPABILITY_REQUEST_NEGATIVE_REPLY if sized(7) => {
                let Some(i) = self.classic_link_by_address(address(p)) else {
                    return Some(complete(UNKNOWN_CONNECTION, &p[..6]));
                };
                if let Some(d) = self.peer(i) {
                    d.pairing_failed();
                }
                self.pairing_outcome(i, Outcome::Failed(p[6]));
                complete(SUCCESS, &p[..6])
            }
            USER_CONFIRMATION_REQUEST_REPLY | USER_CONFIRMATION_REQUEST_NEGATIVE_REPLY
                if sized(6) =>
            {
                let Some(i) = self.classic_link_by_address(address(p)) else {
                    return Some(complete(UNKNOWN_CONNECTION, &p[..6]));
                };
                let outcome = self
                    .peer(i)
                    .map(|d| d.host_confirm(opcode == USER_CONFIRMATION_REQUEST_REPLY))
                    .unwrap_or(Outcome::Failed(AUTHENTICATION_FAILURE));
                self.pairing_outcome(i, outcome);
                complete(SUCCESS, &p[..6])
            }
            USER_PASSKEY_REQUEST_REPLY if sized(10) => {
                let Some(i) = self.classic_link_by_address(address(p)) else {
                    return Some(complete(UNKNOWN_CONNECTION, &p[..6]));
                };
                let passkey = u32::from_le_bytes(p[6..10].try_into().expect("4"));
                let outcome = self
                    .peer(i)
                    .map(|d| d.host_passkey(Some(passkey)))
                    .unwrap_or(Outcome::Failed(AUTHENTICATION_FAILURE));
                self.pairing_outcome(i, outcome);
                complete(SUCCESS, &p[..6])
            }
            USER_PASSKEY_REQUEST_NEGATIVE_REPLY if sized(6) => {
                let Some(i) = self.classic_link_by_address(address(p)) else {
                    return Some(complete(UNKNOWN_CONNECTION, &p[..6]));
                };
                let outcome = self
                    .peer(i)
                    .map(|d| d.host_passkey(None))
                    .unwrap_or(Outcome::Failed(AUTHENTICATION_FAILURE));
                self.pairing_outcome(i, outcome);
                complete(SUCCESS, &p[..6])
            }
            // Encryption needs a key from authentication first (§7.1.16).
            SET_CONNECTION_ENCRYPTION if sized(3) && p[2] <= 1 => {
                let Some(i) = self.classic_link(p) else {
                    return Some(Reply::Status(UNKNOWN_CONNECTION));
                };
                if self.classic_links[i].key.is_none() {
                    return Some(Reply::Status(PIN_OR_KEY_MISSING));
                }
                self.set_encryption(i, p[2] == 1);
                Reply::Status(SUCCESS)
            }
            // The ACL handle, the bandwidths, the latency, the voice setting, the retransmission
            // effort and the packet types (§7.1.26).
            SETUP_SYNCHRONOUS_CONNECTION if sized(17) => self.setup_sco(p),
            _ => return None,
        })
    }

    /// What `ble <id> <words>` asks of a Classic peripheral; `None` if `id` is not one.
    pub(super) fn classic_command(
        &mut self,
        id: &str,
        command: &BleCommand,
    ) -> Option<Result<Value>> {
        let i = self.classic_air.iter().position(|p| p.id == id)?;
        let link = self.classic_links.iter().position(|l| l.peer == id);
        let not_gatt = || {
            Err(Error::invalid(format!(
                "{id} is a Classic device: it has no GATT characteristics to set, notify or fail"
            )))
        };
        Some(match command {
            BleCommand::Set { .. } | BleCommand::Notify { .. } | BleCommand::Fail { .. } => {
                not_gatt()
            }
            BleCommand::Advertise(on) => {
                self.classic_air[i].discoverable = *on;
                Ok(json!({ "discoverable": on }))
            }
            BleCommand::Rssi(dbm) => {
                self.classic_air[i].peripheral.set_rssi(*dbm);
                Ok(json!({ "rssi": dbm }))
            }
            BleCommand::Range(in_range) => {
                self.classic_air[i].in_range = *in_range;
                if let (false, Some(l)) = (*in_range, link) {
                    self.classic_disconnect(l, CONNECTION_TIMEOUT);
                }
                Ok(json!({ "in_range": in_range }))
            }
            BleCommand::Disconnect => match link {
                Some(l) => {
                    self.classic_disconnect(l, REMOTE_USER_TERMINATED);
                    Ok(json!({ "disconnected": true }))
                }
                None => Err(Error::invalid(format!("{id} is not connected"))),
            },
            BleCommand::Pair => match link {
                Some(l) if self.classic_links[l].encrypted => {
                    Err(Error::invalid(format!("{id}'s link is already encrypted")))
                }
                Some(l) if self.classic_links[l].authenticating.is_some() => Err(Error::invalid(
                    format!("{id} is already pairing: see observed.pairing"),
                )),
                Some(l) => {
                    self.authenticate(l, Asker::Peripheral);
                    Ok(json!({ "requested": true }))
                }
                None => Err(Error::invalid(format!(
                    "{id} is not connected: a host pairs over a connection"
                ))),
            },
            BleCommand::Passkey(passkey) => self.classic_air[i]
                .peripheral
                .device_passkey(*passkey)
                .map(|outcome| {
                    if let Some(l) = link {
                        self.pairing_outcome(l, outcome);
                    }
                    json!({ "passkey": format!("{passkey:06}") })
                }),
            BleCommand::Confirm(yes) => {
                self.classic_air[i]
                    .peripheral
                    .device_confirm(*yes)
                    .map(|outcome| {
                        if let Some(l) = link {
                            self.pairing_outcome(l, outcome);
                        }
                        json!({ "confirmed": yes })
                    })
            }
            BleCommand::Forget => Ok(json!({ "forgot": self.classic_air[i].peripheral.forget() })),
        })
    }

    /// What the host has had of a Classic peripheral, for its `get`.
    pub(super) fn classic_observed(&self, id: &str) -> Option<Value> {
        let p = self.classic_air.iter().find(|p| p.id == id)?;
        let link = self.classic_links.iter().find(|l| l.peer == id);
        let mut o = json!({
            "in_range": p.in_range,
            "discoverable": p.discoverable && p.in_range,
            "rssi": p.peripheral.rssi(),
            "discovered": p.found > 0,
            "inquiry_results": p.found,
            "connected": link.is_some(),
            "encrypted": link.is_some_and(|l| l.encrypted),
        });
        if let Some(k) = link.and_then(|l| l.key) {
            o["authenticated"] = json!(k.authenticated);
        }
        if let (Some(o), Value::Object(d)) = (o.as_object_mut(), p.peripheral.observed()) {
            o.extend(d);
        }
        Some(o)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bluetooth::smp::Io;
    use std::sync::{Arc, Mutex};

    /// A controller with SSP on, the EIR inquiry mode, every event unmasked, and a serial port
    /// in range; and the port's inbox.
    fn setup(io: Io) -> (HciController, Arc<Mutex<crate::Inbox>>, [u8; 6]) {
        let mut c = HciController::new("agent-hardware Bluetooth", "AH0001-bt1");
        let inbox = Arc::new(Mutex::new(crate::Inbox::default()));
        let device = ClassicPeripheral::serial_port(
            "agent-hardware Serial",
            "AH0001-serial1",
            io,
            inbox.clone(),
        );
        let address = device.address();
        c.add_classic("serial1", device);
        command(&mut c, SET_EVENT_MASK, &[0xFF; 8]);
        command(&mut c, WRITE_SIMPLE_PAIRING_MODE, &[1]);
        command(&mut c, WRITE_INQUIRY_MODE, &[2]);
        events(&mut c);
        (c, inbox, address)
    }

    fn command(c: &mut HciController, opcode: u16, params: &[u8]) {
        let mut packet = opcode.to_le_bytes().to_vec();
        packet.push(params.len() as u8);
        packet.extend_from_slice(params);
        c.command(&packet, 0);
    }

    /// Every event waiting, as (code, parameters).
    fn events(c: &mut HciController) -> Vec<(u8, Vec<u8>)> {
        std::iter::from_fn(|| c.take_event())
            .map(|e| (e[0], e[2..].to_vec()))
            .collect()
    }

    fn codes(e: &[(u8, Vec<u8>)]) -> Vec<u8> {
        e.iter().map(|(c, _)| *c).collect()
    }

    /// Page the device and pair Just Works; the handle.
    fn connect_and_pair(c: &mut HciController, address: [u8; 6]) -> u16 {
        let a = reversed(address);
        command(
            c,
            CREATE_CONNECTION,
            &[&a[..], &[0x18, 0xCC, 1, 0, 0, 0, 1]].concat(),
        );
        let e = events(c);
        assert_eq!(codes(&e), [EV_COMMAND_STATUS, EV_CONNECTION_COMPLETE]);
        assert_eq!(e[1].1[0], SUCCESS);
        let handle = u16::from_le_bytes([e[1].1[1], e[1].1[2]]);
        let [lo, hi] = handle.to_le_bytes();
        command(c, AUTHENTICATION_REQUESTED, &[lo, hi]);
        assert_eq!(codes(&events(c)), [EV_COMMAND_STATUS, EV_LINK_KEY_REQUEST]);
        command(c, LINK_KEY_REQUEST_NEGATIVE_REPLY, &a);
        assert_eq!(
            codes(&events(c)),
            [EV_COMMAND_COMPLETE, EV_IO_CAPABILITY_REQUEST]
        );
        // DisplayYesNo, no OOB data, general bonding without MITM, as BlueZ asks.
        command(
            c,
            IO_CAPABILITY_REQUEST_REPLY,
            &[&a[..], &[1, 0, 0x04]].concat(),
        );
        let e = events(c);
        assert_eq!(
            codes(&e),
            [
                EV_COMMAND_COMPLETE,
                EV_IO_CAPABILITY_RESPONSE,
                EV_USER_CONFIRMATION_REQUEST
            ]
        );
        assert_eq!(
            e[1].1[6..],
            [3, 0, 0x04],
            "NoInputNoOutput, general bonding"
        );
        command(c, USER_CONFIRMATION_REQUEST_REPLY, &a);
        let e = events(c);
        assert_eq!(
            codes(&e),
            [
                EV_COMMAND_COMPLETE,
                EV_SIMPLE_PAIRING_COMPLETE,
                EV_LINK_KEY_NOTIFICATION,
                EV_AUTHENTICATION_COMPLETE
            ]
        );
        assert_eq!(e[2].1[22], 0x04, "an unauthenticated key");
        command(c, SET_CONNECTION_ENCRYPTION, &[lo, hi, 1]);
        assert_eq!(
            events(c)[1],
            (EV_ENCRYPTION_CHANGE, vec![SUCCESS, lo, hi, 1])
        );
        handle
    }

    /// An L2CAP frame from the host in one ACL packet; the frames the device answers with.
    fn l2cap(c: &mut HciController, handle: u16, cid: u16, payload: &[u8]) -> Vec<(u16, Vec<u8>)> {
        let frame = l2cap::frame(cid, payload);
        let mut packet = (handle | PB_FIRST << 12).to_le_bytes().to_vec();
        packet.extend((frame.len() as u16).to_le_bytes());
        packet.extend(frame);
        c.acl(&packet);
        events(c);
        std::iter::from_fn(|| c.take_acl())
            .map(|p| (u16::from_le_bytes([p[6], p[7]]), p[8..].to_vec()))
            .collect()
    }

    #[test]
    fn an_inquiry_finds_the_device_with_its_eir() {
        let (mut c, _, address) = setup(Io::NoInputNoOutput);
        command(&mut c, INQUIRY, &[0x33, 0x8B, 0x9E, 0x08, 0x00]);
        events(&mut c);
        c.tick(INQUIRY_ANSWER_US);
        let e = events(&mut c);
        assert_eq!(e[0].0, EV_EXTENDED_INQUIRY_RESULT);
        assert_eq!(e[0].1[1..7], reversed(address));
        assert_eq!(e[0].1[9..12], [0x00, 0x1F, 0x00], "the class of device");
        assert_eq!(e[0].1[15..17], [22, 0x09], "the name, in the EIR");
        // Once per inquiry.
        c.tick(INQUIRY_ANSWER_US * 2);
        assert!(events(&mut c).is_empty());
    }

    #[test]
    fn a_page_to_nobody_times_out() {
        let (mut c, _, _) = setup(Io::NoInputNoOutput);
        command(
            &mut c,
            CREATE_CONNECTION,
            &[1, 2, 3, 4, 5, 6, 0x18, 0xCC, 1, 0, 0, 0, 1],
        );
        assert_eq!(codes(&events(&mut c)), [EV_COMMAND_STATUS]);
        c.tick(0x2000 * SLOT_US);
        let e = events(&mut c);
        assert_eq!((e[0].0, e[0].1[0]), (EV_CONNECTION_COMPLETE, PAGE_TIMEOUT));
    }

    #[test]
    fn the_host_pairs_encrypts_and_opens_the_serial_port() {
        let (mut c, inbox, address) = setup(Io::NoInputNoOutput);
        let handle = connect_and_pair(&mut c, address);
        // L2CAP to RFCOMM, from host CID 0x0040.
        let out = l2cap(&mut c, handle, 1, &[0x02, 1, 4, 0, 3, 0, 0x40, 0]);
        assert_eq!(out[0].1[0], 0x03);
        assert_eq!(out[0].1[8..10], [0, 0], "connection successful");
        let local = u16::from_le_bytes([out[0].1[4], out[0].1[5]]);
        let ours = out[1].1[1];
        let [l0, l1] = local.to_le_bytes();
        l2cap(&mut c, handle, 1, &[0x04, 2, 4, 0, l0, l1, 0, 0]);
        l2cap(&mut c, handle, 1, &[0x05, ours, 6, 0, l0, l1, 0, 0, 0, 0]);
        // SABM on DLCI 0, then DLCI 2 (no PN: no credits), then data.
        assert_eq!(
            l2cap(&mut c, handle, local, &[0x03, 0x3F, 0x01, 0x1C])[0].1,
            [0x03, 0x73, 0x01, 0xD7]
        );
        let sabm = [
            0x0B,
            0x3F,
            0x01,
            super::super::super::rfcomm_check(&[0x0B, 0x3F, 0x01]),
        ];
        let out = l2cap(&mut c, handle, local, &sabm);
        assert_eq!(out[0].0, 0x40);
        let uih = [
            0x0B,
            0xEF,
            0x05,
            b'h',
            b'i',
            super::super::super::rfcomm_check(&[0x0B, 0xEF]),
        ];
        l2cap(&mut c, handle, local, &uih);
        assert_eq!(inbox.lock().unwrap().unread(), b"hi");
        // And back, on the host's channel.
        c.serial_send("serial1", b"ok");
        let p = c.take_acl().expect("data for the host");
        assert_eq!(u16::from_le_bytes([p[6], p[7]]), 0x40);
        assert!(p.ends_with(&[b'o', b'k', super::super::super::rfcomm_check(&[0x09, 0xEF])]));
        assert_eq!(
            c.peripheral_observed("serial1").unwrap()["rfcomm"]["connected"],
            true
        );
    }

    #[test]
    fn the_host_switches_roles_and_sniffs() {
        let (mut c, _, address) = setup(Io::NoInputNoOutput);
        let [lo, hi] = connect_and_pair(&mut c, address).to_le_bytes();
        let a = reversed(address);
        command(&mut c, SWITCH_ROLE, &[&a[..], &[1]].concat());
        assert_eq!(
            events(&mut c)[1],
            (EV_ROLE_CHANGE, [&[SUCCESS][..], &a, &[1]].concat())
        );
        command(&mut c, ROLE_DISCOVERY, &[lo, hi]);
        assert_eq!(events(&mut c)[0].1[3..], [SUCCESS, lo, hi, 1]);
        // Asking for the role it has changes nothing.
        command(&mut c, SWITCH_ROLE, &[&a[..], &[1]].concat());
        assert_eq!(codes(&events(&mut c)), [EV_COMMAND_STATUS]);

        command(&mut c, EXIT_SNIFF_MODE, &[lo, hi]);
        assert_eq!(events(&mut c)[0].1[0], DISALLOWED);
        let sniff = [lo, hi, 0x20, 0x03, 0x90, 0x01, 4, 0, 1, 0];
        command(&mut c, SNIFF_MODE, &sniff);
        assert_eq!(
            events(&mut c)[1],
            (EV_MODE_CHANGE, vec![SUCCESS, lo, hi, SNIFF, 0x20, 0x03])
        );
        command(&mut c, SNIFF_MODE, &sniff);
        assert_eq!(events(&mut c)[0].1[0], DISALLOWED);
        command(&mut c, EXIT_SNIFF_MODE, &[lo, hi]);
        assert_eq!(
            events(&mut c)[1],
            (EV_MODE_CHANGE, vec![SUCCESS, lo, hi, ACTIVE, 0, 0])
        );
    }

    #[test]
    fn a_links_settings_read_back() {
        let (mut c, _, address) = setup(Io::NoInputNoOutput);
        let [lo, hi] = connect_and_pair(&mut c, address).to_le_bytes();
        let mut result = |opcode: u16, p: &[u8]| {
            command(&mut c, opcode, p);
            events(&mut c)[0].1[3..].to_vec()
        };
        assert_eq!(
            result(READ_LINK_SUPERVISION_TIMEOUT, &[lo, hi]),
            [SUCCESS, lo, hi, 0x00, 0x7D]
        );
        result(WRITE_LINK_SUPERVISION_TIMEOUT, &[lo, hi, 0x40, 0x1F]);
        assert_eq!(
            result(READ_LINK_SUPERVISION_TIMEOUT, &[lo, hi]),
            [SUCCESS, lo, hi, 0x40, 0x1F]
        );
        result(WRITE_AUTOMATIC_FLUSH_TIMEOUT, &[lo, hi, 0x80, 0]);
        assert_eq!(
            result(READ_AUTOMATIC_FLUSH_TIMEOUT, &[lo, hi]),
            [SUCCESS, lo, hi, 0x80, 0]
        );
        assert_eq!(
            result(READ_LINK_QUALITY, &[lo, hi]),
            [SUCCESS, lo, hi, 0xFF]
        );
        assert_eq!(result(READ_RSSI, &[lo, hi]), [SUCCESS, lo, hi, 0]);
        assert_eq!(
            result(READ_RSSI, &[0xEE, 0x0E]),
            [UNKNOWN_CONNECTION, 0xEE, 0x0E, 0]
        );
    }

    #[test]
    fn data_waits_for_room_in_the_hosts_buffers() {
        let (mut c, _, address) = setup(Io::NoInputNoOutput);
        command(&mut c, HOST_BUFFER_SIZE, &[0xFC, 0x0F, 0xFF, 1, 0, 0, 0]);
        command(&mut c, SET_CONTROLLER_TO_HOST_FLOW_CONTROL, &[1]);
        events(&mut c);
        let handle = connect_and_pair(&mut c, address);
        c.send_classic(handle, vec![(1, vec![1]), (1, vec![2])]);
        assert_eq!(c.take_acl().expect("the first")[8..], [1]);
        assert!(
            c.take_acl().is_none(),
            "the host holds one, all it has room for"
        );
        let [lo, hi] = handle.to_le_bytes();
        command(&mut c, HOST_NUMBER_OF_COMPLETED_PACKETS, &[1, lo, hi, 1, 0]);
        assert!(events(&mut c).is_empty(), "it has no event of its own");
        assert_eq!(c.take_acl().expect("the second")[8..], [2]);
        // It changes only with nothing connected, and a connection that ends frees its room.
        command(&mut c, SET_CONTROLLER_TO_HOST_FLOW_CONTROL, &[0]);
        assert_eq!(events(&mut c)[0].1[3], DISALLOWED);
        command(&mut c, DISCONNECT, &[lo, hi, 0x13]);
        events(&mut c);
        let handle = connect_and_pair(&mut c, address);
        c.send_classic(handle, vec![(1, vec![3])]);
        assert_eq!(c.take_acl().expect("the third")[8..], [3]);
        // What waits when a connection ends goes with it, and takes no room from the next.
        c.send_classic(handle, vec![(1, vec![4]), (1, vec![5])]);
        command(
            &mut c,
            DISCONNECT,
            &[handle.to_le_bytes()[0], handle.to_le_bytes()[1], 0x13],
        );
        events(&mut c);
        assert!(c.take_acl().is_none());
        let handle = connect_and_pair(&mut c, address);
        c.send_classic(handle, vec![(1, vec![6])]);
        assert_eq!(c.take_acl().expect("the sixth")[8..], [6]);
    }

    #[test]
    fn the_device_does_not_take_over_a_pairing_under_way() {
        let (mut c, _, address) = setup(Io::NoInputNoOutput);
        command(
            &mut c,
            CREATE_CONNECTION,
            &[&reversed(address)[..], &[0x18, 0xCC, 1, 0, 0, 0, 1]].concat(),
        );
        let handle = u16::from_le_bytes([events(&mut c)[1].1[1], 0]);
        command(&mut c, AUTHENTICATION_REQUESTED, &handle.to_le_bytes());
        events(&mut c);
        assert!(c.peripheral_command("serial1", &BleCommand::Pair).is_err());
        assert!(events(&mut c).is_empty());
    }

    #[test]
    fn a_bonded_host_authenticates_with_its_key_and_a_stale_one_fails() {
        let (mut c, _, address) = setup(Io::NoInputNoOutput);
        let handle = connect_and_pair(&mut c, address);
        let [lo, hi] = handle.to_le_bytes();
        let key = c.classic_links[0].key.unwrap().key;
        command(&mut c, DISCONNECT, &[lo, hi, 0x13]);
        events(&mut c);
        let a = reversed(address);
        command(
            &mut c,
            CREATE_CONNECTION,
            &[&a[..], &[0x18, 0xCC, 1, 0, 0, 0, 1]].concat(),
        );
        let handle = u16::from_le_bytes([events(&mut c)[1].1[1], 0]);
        command(&mut c, AUTHENTICATION_REQUESTED, &handle.to_le_bytes());
        events(&mut c);
        command(&mut c, LINK_KEY_REQUEST_REPLY, &[&a[..], &key[..]].concat());
        assert_eq!(
            events(&mut c)[1],
            (EV_AUTHENTICATION_COMPLETE, vec![SUCCESS, handle as u8, 0])
        );
        c.peripheral_command("serial1", &BleCommand::Forget)
            .unwrap();
        command(&mut c, AUTHENTICATION_REQUESTED, &handle.to_le_bytes());
        events(&mut c);
        command(&mut c, LINK_KEY_REQUEST_REPLY, &[&a[..], &key[..]].concat());
        assert_eq!(events(&mut c)[1].1[0], PIN_OR_KEY_MISSING);
    }

    #[test]
    fn numeric_comparison_waits_for_the_agent() {
        let (mut c, _, address) = setup(Io::DisplayYesNo);
        let a = reversed(address);
        command(
            &mut c,
            CREATE_CONNECTION,
            &[&a[..], &[0x18, 0xCC, 1, 0, 0, 0, 1]].concat(),
        );
        let handle = u16::from_le_bytes([events(&mut c)[1].1[1], 0]);
        command(&mut c, AUTHENTICATION_REQUESTED, &handle.to_le_bytes());
        command(&mut c, LINK_KEY_REQUEST_NEGATIVE_REPLY, &a);
        // MITM asked: numeric comparison.
        command(
            &mut c,
            IO_CAPABILITY_REQUEST_REPLY,
            &[&a[..], &[1, 0, 0x05]].concat(),
        );
        let e = events(&mut c);
        let number = u32::from_le_bytes(e.last().unwrap().1[6..10].try_into().unwrap());
        let o = c.peripheral_observed("serial1").unwrap();
        assert_eq!(o["pairing"]["number"], format!("{number:06}"));
        command(&mut c, USER_CONFIRMATION_REQUEST_REPLY, &a);
        assert_eq!(
            codes(&events(&mut c)),
            [EV_COMMAND_COMPLETE],
            "waiting for the device's user"
        );
        c.peripheral_command("serial1", &BleCommand::Confirm(true))
            .unwrap();
        let e = events(&mut c);
        assert_eq!(
            codes(&e),
            [
                EV_SIMPLE_PAIRING_COMPLETE,
                EV_LINK_KEY_NOTIFICATION,
                EV_AUTHENTICATION_COMPLETE
            ]
        );
        assert_eq!(e[1].1[22], 0x05, "an authenticated key");
    }

    /// Setup Synchronous Connection's parameters on `handle`: 8 kHz bandwidths, a 16 ms
    /// latency, the 16-bit CVSD voice setting, power-saving retransmission, and every packet
    /// type allowed, as BlueZ sends them for CVSD.
    fn setup_sco(c: &mut HciController, handle: u16) -> Vec<(u8, Vec<u8>)> {
        let mut p = handle.to_le_bytes().to_vec();
        p.extend(8000u32.to_le_bytes());
        p.extend(8000u32.to_le_bytes());
        p.extend(16u16.to_le_bytes());
        p.extend(0x0060u16.to_le_bytes());
        p.push(1);
        p.extend(0x003Fu16.to_le_bytes());
        command(c, SETUP_SYNCHRONOUS_CONNECTION, &p);
        events(c)
    }

    #[test]
    fn a_serial_port_turns_down_a_voice_link() {
        let (mut c, _, address) = setup(Io::NoInputNoOutput);
        let handle = connect_and_pair(&mut c, address);
        let e = setup_sco(&mut c, handle);
        assert_eq!(
            codes(&e),
            [EV_COMMAND_STATUS, EV_SYNCHRONOUS_CONNECTION_COMPLETE]
        );
        assert_eq!(e[1].1[0], 0x0D, "limited resources");
    }

    #[test]
    fn earbuds_carry_a_calls_voice_both_ways() {
        let mut c = HciController::new("agent-hardware Bluetooth", "AH0001-bt1");
        let tape = Arc::new(Mutex::new(crate::Tape::default()));
        let microphone = Arc::new(Mutex::new(crate::Player::new(crate::Sound::Tone {
            hz: 1000.0,
        })));
        let device = ClassicPeripheral::earbuds(
            "agent-hardware Headset",
            "AH0001-hs1",
            Io::NoInputNoOutput,
            tape.clone(),
            microphone,
            Default::default(),
        );
        let address = device.address();
        c.add_classic("hs1", device);
        command(&mut c, SET_EVENT_MASK, &[0xFF; 8]);
        command(&mut c, WRITE_SIMPLE_PAIRING_MODE, &[1]);
        events(&mut c);
        let handle = connect_and_pair(&mut c, address);
        assert_eq!(
            setup_sco(&mut c, handle)[1].1[0],
            0x0D,
            "no call without hands-free"
        );
        c.classic_air[0].peripheral.assume_handsfree();
        let e = setup_sco(&mut c, handle);
        assert_eq!(
            codes(&e),
            [EV_COMMAND_STATUS, EV_SYNCHRONOUS_CONNECTION_COMPLETE]
        );
        let done = &e[1].1;
        assert_eq!(
            (done[0], &done[3..9], done[9]),
            (SUCCESS, &reversed(address)[..], 0x02),
            "an eSCO link"
        );
        let sco = u16::from_le_bytes([done[1], done[2]]);
        assert_ne!(sco, handle);
        // 6 ms of microphone: two packets of 24 samples.
        let packets = c.sco_take(6);
        assert_eq!(packets.len(), 2);
        assert_eq!(
            (
                u16::from_le_bytes([packets[0][0], packets[0][1]]),
                packets[0][2],
                packets[0].len()
            ),
            (sco, 48, 51)
        );
        // The host's voice goes onto the tape at 48 kHz.
        tape.lock().unwrap().start(2);
        let mut packet = sco.to_le_bytes().to_vec();
        packet.push(48);
        packet.extend([0u8; 48]);
        c.sco(&packet);
        assert_eq!(
            tape.lock().unwrap().stop().unwrap().samples.len(),
            24 * 6 * 2
        );
        // Ending the ACL link ends the voice link first.
        let [lo, hi] = handle.to_le_bytes();
        command(&mut c, DISCONNECT, &[lo, hi, 0x13]);
        let e = events(&mut c);
        assert_eq!(
            codes(&e),
            [
                EV_COMMAND_STATUS,
                EV_DISCONNECTION_COMPLETE,
                EV_DISCONNECTION_COMPLETE
            ]
        );
        assert_eq!(e[1].1[1..3], sco.to_le_bytes());
        assert!(c.sco_take(6).is_empty());
        // So does a reset, with no event.
        let voice = |c: &HciController| {
            c.peripheral_observed("hs1").unwrap()["hfp"]["voice"]["connected"].clone()
        };
        let handle = connect_and_pair(&mut c, address);
        c.classic_air[0].peripheral.assume_handsfree();
        setup_sco(&mut c, handle);
        assert_eq!(voice(&c), true);
        command(&mut c, RESET, &[]);
        assert_eq!(voice(&c), false);
    }
}
