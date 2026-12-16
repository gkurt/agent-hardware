//! A Classic (BR/EDR) peripheral: a device a host finds by inquiry, pages, pairs with by Secure
//! Simple Pairing, and reaches over L2CAP channels it opens (Core 5.4, Vol 3 Part A). Its
//! channels lead to its SDP server and to its services: a serial port's RFCOMM server, whose
//! one channel is the port (the Serial Port Profile), or earbuds' AVDTP and AVCTP (A2DP and
//! AVRCP).
//!
//! The controller is both ends of the radio link, so the link manager's side of pairing (the
//! public keys, the commitments, the DHKey checks of Vol 2 Part F §4.2) happens inside it. What
//! the host sees, and what this peripheral decides, is the rest: which association model the
//! two devices' input and output choose (Vol 3 Part C §5.2.2.6), what each side's user is
//! asked, and the link key both ends end up with.

use super::aap::PSM_AAP;
use super::earbuds::{Earbuds, EarbudsSpec, Out};
use super::rfcomm::Rfcomm;
use super::sdp::{Record, SdpServer};
use super::smp::Io;
use super::{address_text, bluetooth_address};
use crate::audio::{Player, Tape};
use crate::{
    Error, ErrorCode, HeadsetButton, Inbox, LineEvent, ModemLines, PeripheralBattery, Result, Wear,
};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

/// The BR/EDR signaling channel (Vol 3 Part A §2.1).
const SIGNALING: u16 = 0x0001;
/// The first dynamically allocated channel ID.
const FIRST_DYNAMIC: u16 = 0x0040;

/// Signaling codes (Vol 3 Part A §4).
const COMMAND_REJECT: u8 = 0x01;
const CONNECTION_REQUEST: u8 = 0x02;
const CONNECTION_RESPONSE: u8 = 0x03;
const CONFIGURATION_REQUEST: u8 = 0x04;
const CONFIGURATION_RESPONSE: u8 = 0x05;
const DISCONNECTION_REQUEST: u8 = 0x06;
const DISCONNECTION_RESPONSE: u8 = 0x07;
const ECHO_REQUEST: u8 = 0x08;
const ECHO_RESPONSE: u8 = 0x09;
const INFORMATION_REQUEST: u8 = 0x0A;
const INFORMATION_RESPONSE: u8 = 0x0B;

/// Connection Response results (§4.3).
const CONNECTION_SUCCESSFUL: u16 = 0x0000;
const PSM_NOT_SUPPORTED: u16 = 0x0002;
const SECURITY_BLOCK: u16 = 0x0003;
const NO_RESOURCES: u16 = 0x0004;

/// Configuration options and results (§5, §4.5).
const OPTION_MTU: u8 = 0x01;
const OPTION_RETRANSMISSION: u8 = 0x04;
const CONFIG_SUCCESS: u16 = 0x0000;
const CONFIG_UNACCEPTABLE: u16 = 0x0001;
const CONFIG_UNKNOWN_OPTIONS: u16 = 0x0003;

/// Protocol/service multiplexers (Assigned Numbers §2.4).
pub const PSM_SDP: u16 = 0x0001;
pub const PSM_RFCOMM: u16 = 0x0003;
pub const PSM_AVCTP: u16 = 0x0017;
pub const PSM_AVDTP: u16 = 0x0019;

/// What this side receives in one frame: RFCOMM's largest frame and its header.
const MTU: u16 = 1013;
/// The MTU a channel has until configuration says otherwise (§5.1).
const DEFAULT_MTU: u16 = 672;

/// The serial port's RFCOMM server channel.
const SERIAL_CHANNEL: u8 = 1;

/// Class of Device (Assigned Numbers §2.8): no service class bits, major class
/// Uncategorized (0x1F), as serial adapters commonly give.
const SERIAL_CLASS: u32 = 0x00_1F00;
/// Rendering (bit 18) and Audio (bit 21) services; major class Audio/Video (0x04), minor
/// Wearable Headset (0x01), as earbuds give.
const EARBUDS_CLASS: u32 = 0x24_0404;

/// L2CAP payloads for the host, each with the host's channel ID.
pub type Payloads = Vec<(u16, Vec<u8>)>;

/// What an L2CAP channel carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Sdp,
    Rfcomm,
    /// AVDTP's first channel, its signaling; and the one opened for the stream's media.
    AvdtpSignaling,
    AvdtpMedia,
    Avctp,
    /// AirPods' protocol.
    Aap,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Sdp => "sdp",
            Kind::Rfcomm => "rfcomm",
            Kind::AvdtpSignaling => "avdtp",
            Kind::AvdtpMedia => "avdtp-media",
            Kind::Avctp => "avctp",
            Kind::Aap => "aap",
        }
    }
}

/// What the device is, beyond its SDP server.
#[derive(Debug)]
enum Services {
    /// A serial port: its RFCOMM server, and where the host's data goes.
    Serial {
        rfcomm: Rfcomm,
        inbox: Arc<Mutex<Inbox>>,
    },
    Earbuds(Box<Earbuds>),
}

/// An L2CAP channel the host opened.
#[derive(Debug, Clone)]
struct Channel {
    local: u16,
    remote: u16,
    kind: Kind,
    /// The largest frame the host takes, from its configuration request.
    remote_mtu: u16,
    /// Whether each direction is configured: the host's request answered, and this side's
    /// request answered by the host (§6.1.5).
    configured_in: bool,
    configured_out: bool,
}

impl Channel {
    fn open(&self) -> bool {
        self.configured_in && self.configured_out
    }
}

/// The association model Secure Simple Pairing uses (Vol 3 Part C §5.2.2.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    /// No one compares anything: unauthenticated.
    JustWorks,
    /// Both users check the same six digits.
    Comparison,
    /// The host's user types the passkey this device shows.
    HostTypes,
    /// This device's user types the passkey the host shows.
    DeviceTypes,
    /// Both users type the same passkey.
    BothType,
}

impl Method {
    fn name(self) -> &'static str {
        match self {
            Method::JustWorks => "just-works",
            Method::Comparison => "numeric-comparison",
            Method::HostTypes | Method::DeviceTypes | Method::BothType => "passkey",
        }
    }
}

/// What the host's user is asked: a confirmation of a number, a passkey to type, or a passkey
/// to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostAsk {
    Confirm(u32),
    Passkey,
    Show(u32),
}

/// What came of an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Someone has yet to answer.
    Waiting,
    /// Paired: whether the key is authenticated.
    Paired { authenticated: bool },
    /// Failed, with the HCI error code the host gets.
    Failed(u8),
}

/// HCI Authentication Failure (Vol 1 Part F §2): what a pairing a user refused, or one whose
/// passkeys differ, ends with.
pub const AUTHENTICATION_FAILURE: u8 = 0x05;

/// A pairing under way.
#[derive(Debug, Clone)]
struct Pairing {
    method: Method,
    /// The six digits both sides show, under comparison; the passkey, under passkey entry.
    value: u32,
    host_said: Option<bool>,
    device_said: Option<bool>,
    host_passkey: Option<u32>,
    device_passkey: Option<u32>,
    bonding: bool,
}

/// A link key both ends keep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkKey {
    pub key: [u8; 16],
    pub authenticated: bool,
}

/// The Classic peripheral.
#[derive(Debug)]
pub struct ClassicPeripheral {
    address: [u8; 6],
    name: String,
    class: u32,
    rssi: i8,
    io: Io,
    sdp: SdpServer,
    services: Services,
    channels: Vec<Channel>,
    /// The identifier of this side's next signaling request.
    identifier: u8,
    pairing: Option<Pairing>,
    last_failure: Option<&'static str>,
    bond: Option<LinkKey>,
    pairings: u32,
    /// Whether the link is encrypted, as the controller says.
    encrypted: bool,
}

impl ClassicPeripheral {
    /// A serial port device named `name`, whose address comes from its `serial`. The host's
    /// data goes into `inbox`.
    pub fn serial_port(name: &str, serial: &str, io: Io, inbox: Arc<Mutex<Inbox>>) -> Self {
        let sdp = SdpServer::new(vec![Record::serial_port(SERIAL_CHANNEL, "Serial Port")]);
        Self::new(
            name,
            serial,
            io,
            SERIAL_CLASS,
            sdp,
            Services::Serial {
                rfcomm: Rfcomm::new(SERIAL_CHANNEL),
                inbox,
            },
        )
    }

    /// Earbuds named `name`: what the host plays, and a call's voice, go onto `tape`; the
    /// microphone hears `microphone`.
    pub fn earbuds(
        name: &str,
        serial: &str,
        io: Io,
        tape: Arc<Mutex<Tape>>,
        microphone: Arc<Mutex<Player>>,
        spec: EarbudsSpec,
    ) -> Self {
        let sdp = SdpServer::new(Earbuds::records(name, &spec));
        Self::new(
            name,
            serial,
            io,
            EARBUDS_CLASS,
            sdp,
            Services::Earbuds(Box::new(Earbuds::new(name, serial, tape, microphone, spec))),
        )
    }

    fn new(
        name: &str,
        serial: &str,
        io: Io,
        class: u32,
        sdp: SdpServer,
        services: Services,
    ) -> Self {
        ClassicPeripheral {
            address: bluetooth_address(serial),
            name: name.to_string(),
            class,
            rssi: -50,
            io,
            sdp,
            services,
            channels: Vec::new(),
            identifier: 0,
            pairing: None,
            last_failure: None,
            bond: None,
            pairings: 0,
            encrypted: false,
        }
    }

    /// Its public address (BD_ADDR), most significant octet first.
    pub fn address(&self) -> [u8; 6] {
        self.address
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Its Class of Device, as HCI carries it: three octets, least significant first.
    pub fn class(&self) -> [u8; 3] {
        let b = self.class.to_le_bytes();
        [b[0], b[1], b[2]]
    }

    pub fn rssi(&self) -> i8 {
        self.rssi
    }

    pub fn set_rssi(&mut self, dbm: i8) {
        self.rssi = dbm;
    }

    /// Its Extended Inquiry Response (Vol 3 Part C §8, Supplement Part A): its name and its
    /// services' 16-bit UUIDs, zero-padded to 240 octets.
    pub fn eir(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let name = self.name.as_bytes();
        // Name, complete if it fits, else shortened (type 0x08).
        let (kind, name) = if name.len() <= 200 {
            (0x09, name)
        } else {
            (0x08, &name[..200])
        };
        out.extend([name.len() as u8 + 1, kind]);
        out.extend_from_slice(name);
        let uuids: Vec<u16> = self
            .sdp
            .records()
            .iter()
            .flat_map(Record::classes)
            .collect();
        if !uuids.is_empty() {
            out.extend([1 + 2 * uuids.len() as u8, 0x03]);
            uuids.iter().for_each(|u| out.extend(u.to_le_bytes()));
        }
        out.resize(240, 0);
        out
    }

    /// The service class UUIDs it has, as text, for `details`.
    pub fn services(&self) -> Vec<String> {
        self.sdp
            .records()
            .iter()
            .flat_map(|r| {
                r.classes()
                    .into_iter()
                    .map(|u| format!("{u:04x}"))
                    .chain(r.vendor_class().map(|u| u.to_string()))
            })
            .collect()
    }

    pub fn details(&self) -> Value {
        json!({
            "address": address_text(&self.address),
            "class_of_device": format!("0x{:06x}", self.class),
            "services": self.services(),
            "rfcomm_channel": match &self.services {
                Services::Serial { rfcomm, .. } => Some(rfcomm.channel()),
                Services::Earbuds(e) => Some(e.hfp.channel()),
            },
            "io": self.io.name(),
        })
    }

    /// One whole L2CAP frame's payload from the host on channel `cid`: what goes back, as
    /// payloads and the channels they go on.
    pub fn l2cap(&mut self, cid: u16, payload: &[u8]) -> Vec<(u16, Vec<u8>)> {
        if cid == SIGNALING {
            return self.signaling(payload);
        }
        let Some(c) = self
            .channels
            .iter()
            .find(|c| c.local == cid && c.open())
            .cloned()
        else {
            return Vec::new();
        };
        let answers = match (c.kind, &mut self.services) {
            (Kind::Sdp, _) => vec![self.sdp.receive(payload, c.remote_mtu)],
            (Kind::Rfcomm, Services::Serial { rfcomm, inbox }) => rfcomm.receive(
                payload,
                &mut inbox.lock().unwrap_or_else(|e| e.into_inner()),
            ),
            (Kind::AvdtpSignaling, Services::Earbuds(e)) => {
                e.avdtp.signal(payload).into_iter().collect()
            }
            (Kind::AvdtpMedia, Services::Earbuds(e)) => {
                e.avdtp.media(payload);
                Vec::new()
            }
            (Kind::Avctp, Services::Earbuds(e)) => e.avrcp.receive(payload).into_iter().collect(),
            (Kind::Rfcomm, Services::Earbuds(e)) => e.hfp.receive(payload),
            (Kind::Aap, Services::Earbuds(e)) => e
                .aap
                .as_mut()
                .map(|a| a.receive(payload))
                .unwrap_or_default(),
            // Channels are opened only to what the device has.
            (
                Kind::AvdtpSignaling | Kind::AvdtpMedia | Kind::Avctp | Kind::Aap,
                Services::Serial { .. },
            ) => Vec::new(),
        };
        answers.into_iter().map(|a| (c.remote, a)).collect()
    }

    /// What a host opening a channel to `psm` gets: the channel's kind, or the result that
    /// refuses it (§4.3).
    fn admit(&self, psm: u16) -> std::result::Result<Kind, u16> {
        if psm == PSM_SDP {
            return Ok(Kind::Sdp);
        }
        // Every service but SDP asks for an encrypted link, as Security Mode 4 devices do
        // (Vol 3 Part C §5.2.2.8).
        let has = |kind| self.channels.iter().any(|c| c.kind == kind);
        let kind = match (psm, &self.services) {
            (PSM_RFCOMM, Services::Serial { .. } | Services::Earbuds(_)) if !has(Kind::Rfcomm) => {
                Kind::Rfcomm
            }
            (PSM_RFCOMM, _) => return Err(NO_RESOURCES),
            // A source opens AVDTP's signaling channel first, then the media channel once the
            // stream is open (AVDTP §5.4.6).
            (PSM_AVDTP, Services::Earbuds(_)) if !has(Kind::AvdtpSignaling) => Kind::AvdtpSignaling,
            (PSM_AVDTP, Services::Earbuds(e))
                if e.avdtp.wants_media() && !has(Kind::AvdtpMedia) =>
            {
                Kind::AvdtpMedia
            }
            (PSM_AVDTP, Services::Earbuds(_)) => return Err(NO_RESOURCES),
            (PSM_AVCTP, Services::Earbuds(_)) if !has(Kind::Avctp) => Kind::Avctp,
            (PSM_AVCTP, Services::Earbuds(_)) => return Err(NO_RESOURCES),
            (PSM_AAP, Services::Earbuds(e)) if e.aap.is_some() && !has(Kind::Aap) => Kind::Aap,
            (PSM_AAP, Services::Earbuds(e)) if e.aap.is_some() => return Err(NO_RESOURCES),
            _ => return Err(PSM_NOT_SUPPORTED),
        };
        if !self.encrypted {
            return Err(SECURITY_BLOCK);
        }
        Ok(kind)
    }

    /// A channel of `kind` closed.
    fn closed(&mut self, kind: Kind) {
        match (kind, &mut self.services) {
            (Kind::Rfcomm, Services::Serial { rfcomm, .. }) => rfcomm.closed(),
            (Kind::AvdtpSignaling, Services::Earbuds(e)) => e.avdtp.closed(),
            (Kind::Avctp, Services::Earbuds(e)) => e.avrcp.closed(),
            (Kind::Rfcomm, Services::Earbuds(e)) => e.hfp.closed(),
            (Kind::Aap, Services::Earbuds(e)) => {
                if let Some(a) = &mut e.aap {
                    a.closed();
                }
            }
            (Kind::AvdtpMedia, Services::Earbuds(e)) => e.avdtp.media_closed(),
            (Kind::Sdp, _)
            | (
                Kind::AvdtpSignaling | Kind::AvdtpMedia | Kind::Avctp | Kind::Aap,
                Services::Serial { .. },
            ) => {}
        }
    }

    /// The signaling commands in one C-frame, each answered (§4).
    fn signaling(&mut self, mut payload: &[u8]) -> Vec<(u16, Vec<u8>)> {
        let mut out = Vec::new();
        while let Some(&[code, id, l0, l1]) = payload.first_chunk::<4>() {
            let len = usize::from(u16::from_le_bytes([l0, l1]));
            let Some(data) = payload.get(4..4 + len) else {
                break;
            };
            payload = &payload[4 + len..];
            for answer in self.command(code, id, data) {
                out.push((SIGNALING, answer));
            }
        }
        out
    }

    fn command(&mut self, code: u8, id: u8, d: &[u8]) -> Vec<Vec<u8>> {
        let at = |i: usize| d.get(i..i + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
        match code {
            CONNECTION_REQUEST => {
                let (Some(psm), Some(source)) = (at(0), at(2)) else {
                    return vec![reject(id)];
                };
                let admitted = self.admit(psm);
                let result = admitted.err().unwrap_or(CONNECTION_SUCCESSFUL);
                let local = if result == CONNECTION_SUCCESSFUL {
                    self.allocate()
                } else {
                    0
                };
                let mut out = vec![signal(
                    CONNECTION_RESPONSE,
                    id,
                    &[
                        &local.to_le_bytes()[..],
                        &source.to_le_bytes(),
                        &result.to_le_bytes(),
                        &[0, 0],
                    ]
                    .concat(),
                )];
                if let Ok(kind) = admitted {
                    self.channels.push(Channel {
                        local,
                        remote: source,
                        kind,
                        remote_mtu: DEFAULT_MTU,
                        configured_in: false,
                        configured_out: false,
                    });
                    // This side's configuration: the MTU it takes.
                    let ours = self.next_identifier();
                    out.push(signal(
                        CONFIGURATION_REQUEST,
                        ours,
                        &[
                            &source.to_le_bytes()[..],
                            &[0, 0, OPTION_MTU, 2],
                            &MTU.to_le_bytes(),
                        ]
                        .concat(),
                    ));
                }
                out
            }
            CONFIGURATION_REQUEST => {
                let (Some(local), Some(flags)) = (at(0), at(2)) else {
                    return vec![reject(id)];
                };
                let Some(i) = self.channels.iter().position(|c| c.local == local) else {
                    // Invalid CID in request (§4.1).
                    return vec![signal(
                        COMMAND_REJECT,
                        id,
                        &[&[2, 0][..], &local.to_le_bytes(), &[0, 0]].concat(),
                    )];
                };
                let remote = self.channels[i].remote;
                let (result, options) = configure(&d[4..], &mut self.channels[i].remote_mtu);
                if result == CONFIG_SUCCESS && flags & 1 == 0 {
                    self.channels[i].configured_in = true;
                }
                vec![signal(
                    CONFIGURATION_RESPONSE,
                    id,
                    &[
                        &remote.to_le_bytes()[..],
                        &(flags & 1).to_le_bytes(),
                        &result.to_le_bytes(),
                        &options,
                    ]
                    .concat(),
                )]
            }
            CONFIGURATION_RESPONSE => {
                // The host's answer to this side's request: an MTU is all it asks, and any host
                // takes it, so the direction is configured either way.
                if let Some(c) =
                    at(0).and_then(|local| self.channels.iter_mut().find(|c| c.local == local))
                {
                    c.configured_out = true;
                }
                Vec::new()
            }
            DISCONNECTION_REQUEST => {
                let (Some(local), Some(remote)) = (at(0), at(2)) else {
                    return vec![reject(id)];
                };
                if let Some(i) = self
                    .channels
                    .iter()
                    .position(|c| c.local == local && c.remote == remote)
                {
                    let c = self.channels.remove(i);
                    self.closed(c.kind);
                }
                vec![signal(DISCONNECTION_RESPONSE, id, &d[..4])]
            }
            ECHO_REQUEST => vec![signal(ECHO_RESPONSE, id, d)],
            INFORMATION_REQUEST => {
                let Some(kind) = at(0) else {
                    return vec![reject(id)];
                };
                let data: Vec<u8> = match kind {
                    // The connectionless MTU (§4.10).
                    1 => DEFAULT_MTU.to_le_bytes().to_vec(),
                    // Extended features: fixed channels supported (bit 7), nothing else, so
                    // channels are in basic mode.
                    2 => 0x0000_0080u32.to_le_bytes().to_vec(),
                    // Fixed channels: the signaling channel (bit 1).
                    3 => 0x0000_0000_0000_0002u64.to_le_bytes().to_vec(),
                    // Not supported.
                    _ => {
                        return vec![signal(
                            INFORMATION_RESPONSE,
                            id,
                            &[&kind.to_le_bytes()[..], &[1, 0]].concat(),
                        )]
                    }
                };
                vec![signal(
                    INFORMATION_RESPONSE,
                    id,
                    &[&kind.to_le_bytes()[..], &[0, 0], &data].concat(),
                )]
            }
            // Responses to requests this side did not send, and rejects, are dropped.
            CONNECTION_RESPONSE
            | DISCONNECTION_RESPONSE
            | ECHO_RESPONSE
            | INFORMATION_RESPONSE
            | COMMAND_REJECT => Vec::new(),
            _ => vec![reject(id)],
        }
    }

    fn allocate(&self) -> u16 {
        (FIRST_DYNAMIC..)
            .find(|cid| !self.channels.iter().any(|c| c.local == *cid))
            .expect("a free channel")
    }

    fn next_identifier(&mut self) -> u8 {
        // Identifier 0 is not used (§4).
        self.identifier = self.identifier % 0xFF + 1;
        self.identifier
    }

    /// Bytes for the host: RFCOMM frames, on the RFCOMM channel, as credits allow.
    pub fn serial_send(&mut self, data: &[u8]) -> Vec<(u16, Vec<u8>)> {
        let Services::Serial { rfcomm, .. } = &mut self.services else {
            return Vec::new();
        };
        let frames = rfcomm.send(data);
        self.on(Kind::Rfcomm, frames)
    }

    pub fn serial_signal(
        &mut self,
        lines: ModemLines,
        events: &[LineEvent],
    ) -> Vec<(u16, Vec<u8>)> {
        let Services::Serial { rfcomm, .. } = &mut self.services else {
            return Vec::new();
        };
        let frames = rfcomm.signal(lines, events);
        self.on(Kind::Rfcomm, frames)
    }

    /// Payloads for the open channel of `kind`, as the host's channel IDs.
    fn on(&self, kind: Kind, payloads: Vec<Vec<u8>>) -> Vec<(u16, Vec<u8>)> {
        let Some(c) = self.channels.iter().find(|c| c.kind == kind && c.open()) else {
            return Vec::new();
        };
        payloads.into_iter().map(|f| (c.remote, f)).collect()
    }

    /// Whether a host has the serial port open.
    pub fn serial_connected(&self) -> bool {
        match &self.services {
            Services::Serial { rfcomm, .. } => rfcomm.connected(),
            Services::Earbuds(_) => false,
        }
    }

    /// A headset button pressed or released on earbuds: what it did, and the payloads for the
    /// host.
    pub fn headset_button(
        &mut self,
        button: HeadsetButton,
        down: bool,
    ) -> Result<(Value, Payloads)> {
        let avctp = self
            .channels
            .iter()
            .any(|c| c.kind == Kind::Avctp && c.open());
        let Services::Earbuds(e) = &mut self.services else {
            return Err(Error::new(
                ErrorCode::WrongKind,
                "a serial port has no buttons",
            ));
        };
        let (done, out) = e.button(button, down, avctp)?;
        Ok((done, self.route(out)))
    }

    /// Each payload on the open channel of its kind.
    fn route(&self, out: Out) -> Payloads {
        out.into_iter()
            .flat_map(|(kind, p)| self.on(kind, vec![p]))
            .collect()
    }

    /// The earbuds' battery changed: the payloads for the host.
    pub fn set_battery(&mut self, battery: PeripheralBattery) -> Result<Payloads> {
        let Services::Earbuds(e) = &mut self.services else {
            return Err(Error::new(
                ErrorCode::WrongKind,
                "a serial port has no battery",
            ));
        };
        let out = e.set_battery(battery);
        Ok(self.route(out))
    }

    /// The earbuds moved in or out of the ears: the payloads for the host.
    pub fn set_wear(&mut self, wear: Wear) -> Result<Payloads> {
        let Services::Earbuds(e) = &mut self.services else {
            return Err(Error::new(
                ErrorCode::WrongKind,
                "a serial port is not worn",
            ));
        };
        let out = e.set_wear(wear)?;
        Ok(self.route(out))
    }

    /// Whether a call's voice link may open: earbuds with a Service Level Connection take one.
    pub fn sco_open(&mut self) -> bool {
        let Services::Earbuds(e) = &mut self.services else {
            return false;
        };
        if !e.hfp.connected() {
            return false;
        }
        e.set_voice(true);
        true
    }

    /// Earbuds whose hands-free profile is connected, for tests of calls.
    #[cfg(test)]
    pub fn assume_handsfree(&mut self) {
        if let Services::Earbuds(e) = &mut self.services {
            e.hfp.assume_connected();
        }
    }

    pub fn sco_closed(&mut self) {
        if let Services::Earbuds(e) = &mut self.services {
            e.set_voice(false);
        }
    }

    /// `n` samples of the microphone, at 8 kHz, for the call.
    pub fn voice_in(&mut self, n: usize) -> Vec<i16> {
        let Services::Earbuds(e) = &mut self.services else {
            return Vec::new();
        };
        e.voice_in(n)
    }

    /// The call's voice, at 8 kHz, for the speaker.
    pub fn voice_out(&mut self, samples: &[i16]) {
        if let Services::Earbuds(e) = &mut self.services {
            e.voice_out(samples);
        }
    }

    /// The link was encrypted, or not.
    pub fn set_encrypted(&mut self, encrypted: bool) {
        self.encrypted = encrypted;
    }

    /// The connection ended: its channels close, and a pairing under way fails.
    pub fn disconnected(&mut self) {
        // A reset ends the voice link with no event of its own.
        self.sco_closed();
        for c in std::mem::take(&mut self.channels) {
            self.closed(c.kind);
        }
        self.encrypted = false;
        if self.pairing.is_some() {
            self.fail("disconnected");
        }
    }

    /// Its IO capability and authentication requirements, as IO Capability Response carries
    /// them (Vol 4 Part E §7.7.41): general bonding, with MITM protection when its input and
    /// output allow it. A keyboard and a display is DisplayYesNo here: SSP has no
    /// KeyboardDisplay (Vol 3 Part C §5.2.2.4).
    pub fn io_capability(&self) -> (u8, u8) {
        let io = ssp_io(self.io);
        (io, if io == 3 { 0x04 } else { 0x05 })
    }

    /// The host's IO Capability Request Reply arrived: choose the model, and say what the
    /// host's user is asked. `random` gives the number or passkey.
    pub fn start_pairing(&mut self, host_io: u8, host_auth: u8, random: u32) -> HostAsk {
        let (device_io, device_auth) = self.io_capability();
        let mitm = host_auth & 1 == 1 || device_auth & 1 == 1;
        let method = method(host_io, device_io, mitm);
        let value = random % 1_000_000;
        self.pairing = Some(Pairing {
            method,
            value,
            host_said: None,
            device_said: None,
            host_passkey: None,
            device_passkey: None,
            // Bonding when the host asks for it: dedicated or general (0x02 to 0x05).
            bonding: host_auth >= 2,
        });
        self.last_failure = None;
        match method {
            Method::JustWorks | Method::Comparison => HostAsk::Confirm(value),
            Method::HostTypes | Method::BothType => HostAsk::Passkey,
            Method::DeviceTypes => HostAsk::Show(value),
        }
    }

    /// The host's user confirmed, or refused.
    pub fn host_confirm(&mut self, yes: bool) -> Outcome {
        let Some(p) = &mut self.pairing else {
            return Outcome::Failed(AUTHENTICATION_FAILURE);
        };
        p.host_said = Some(yes);
        self.outcome()
    }

    /// The passkey the host's user typed; `None` if they refused.
    pub fn host_passkey(&mut self, passkey: Option<u32>) -> Outcome {
        let Some(p) = &mut self.pairing else {
            return Outcome::Failed(AUTHENTICATION_FAILURE);
        };
        p.host_said = Some(passkey.is_some());
        p.host_passkey = passkey;
        self.outcome()
    }

    /// The agent, as the device's user, confirms the number (`ble <id> confirm`).
    pub fn device_confirm(&mut self, yes: bool) -> Result<Outcome> {
        match &mut self.pairing {
            Some(p) if p.method == Method::Comparison && p.device_said.is_none() => p.device_said = Some(yes),
            _ => return Err(Error::invalid("no pairing is waiting for a confirmation: observed.pairing.state says what it waits for")),
        }
        Ok(self.outcome())
    }

    /// The agent, as the device's user, types a passkey (`ble <id> passkey`).
    pub fn device_passkey(&mut self, passkey: u32) -> Result<Outcome> {
        match &mut self.pairing {
            Some(p) if matches!(p.method, Method::DeviceTypes | Method::BothType) && p.device_passkey.is_none() => p.device_passkey = Some(passkey),
            _ => return Err(Error::invalid("no pairing is waiting for a passkey: observed.pairing.state says what it waits for")),
        }
        Ok(self.outcome())
    }

    /// Where the pairing stands, once someone has answered.
    fn outcome(&mut self) -> Outcome {
        let Some(p) = &self.pairing else {
            return Outcome::Failed(AUTHENTICATION_FAILURE);
        };
        if p.host_said == Some(false) || p.device_said == Some(false) {
            return self.fail("rejected");
        }
        let done = match p.method {
            Method::JustWorks => p.host_said == Some(true),
            Method::Comparison => p.host_said == Some(true) && p.device_said == Some(true),
            Method::HostTypes => p.host_passkey.is_some(),
            Method::DeviceTypes => p.device_passkey.is_some(),
            Method::BothType => p.host_passkey.is_some() && p.device_passkey.is_some(),
        };
        if !done {
            return Outcome::Waiting;
        }
        let matches = match p.method {
            Method::JustWorks | Method::Comparison => true,
            Method::HostTypes => p.host_passkey == Some(p.value),
            Method::DeviceTypes => p.device_passkey == Some(p.value),
            Method::BothType => p.host_passkey == p.device_passkey,
        };
        if !matches {
            return self.fail("passkey-mismatch");
        }
        Outcome::Paired {
            authenticated: p.method != Method::JustWorks,
        }
    }

    fn fail(&mut self, why: &'static str) -> Outcome {
        self.pairing = None;
        self.last_failure = Some(why);
        Outcome::Failed(AUTHENTICATION_FAILURE)
    }

    /// The host refused or ended the pairing with this HCI error.
    pub fn pairing_failed(&mut self) {
        self.fail("host-refused");
    }

    /// The pairing finished with `key`: kept if the host asked to bond.
    pub fn paired(&mut self, key: LinkKey) {
        let bonding = self.pairing.take().is_some_and(|p| p.bonding);
        self.pairings += 1;
        if bonding {
            self.bond = Some(key);
        }
    }

    pub fn bond(&self) -> Option<LinkKey> {
        self.bond
    }

    pub fn forget(&mut self) -> bool {
        self.bond.take().is_some()
    }

    pub fn pairing_observed(&self) -> Value {
        let state = match &self.pairing {
            None if self.last_failure.is_some() => "failed",
            None if self.bond.is_some() => "paired",
            None => "none",
            Some(p) => match p.method {
                Method::Comparison if p.device_said.is_none() => "waiting-for-confirmation",
                Method::DeviceTypes | Method::BothType if p.device_passkey.is_none() => {
                    "waiting-for-passkey"
                }
                _ => "waiting-for-host",
            },
        };
        let mut o = json!({ "io": self.io.name(), "state": state, "bonded": self.bond.is_some(), "pairings": self.pairings });
        if let Some(p) = &self.pairing {
            o["method"] = json!(p.method.name());
            match p.method {
                Method::Comparison => o["number"] = json!(format!("{:06}", p.value)),
                Method::HostTypes => o["passkey"] = json!(format!("{:06}", p.value)),
                Method::JustWorks | Method::DeviceTypes | Method::BothType => {}
            }
        }
        if let Some(why) = self.last_failure {
            o["failure"] = json!(why);
        }
        if let Some(b) = self.bond {
            o["bond"] = json!({ "authenticated": b.authenticated });
        }
        o
    }

    pub fn observed(&self) -> Value {
        let mut o = json!({
            "channels": self.channels.iter().filter(|c| c.open()).map(|c| c.kind.name()).collect::<Vec<_>>(),
            "sdp_requests": self.sdp.requests,
            "pairing": self.pairing_observed(),
        });
        match &self.services {
            Services::Serial { rfcomm, .. } => o["rfcomm"] = rfcomm.observed(),
            Services::Earbuds(e) => {
                let e = e.observed();
                o["a2dp"] = e["a2dp"].clone();
                o["avrcp"] = e["avrcp"].clone();
                o["hfp"] = e["hfp"].clone();
                o["leds"] = e["leds"].clone();
                if let Some(ears) = e.get("ear_detection") {
                    o["ear_detection"] = ears.clone();
                }
            }
        }
        o
    }
}

/// SSP's IO capability values (Vol 4 Part E §7.1.29): 0 DisplayOnly, 1 DisplayYesNo,
/// 2 KeyboardOnly, 3 NoInputNoOutput.
fn ssp_io(io: Io) -> u8 {
    match io {
        Io::DisplayOnly => 0,
        Io::DisplayYesNo | Io::KeyboardDisplay => 1,
        Io::KeyboardOnly => 2,
        Io::NoInputNoOutput => 3,
    }
}

/// The association model for an initiator (the host) and a responder of these IO
/// capabilities (Vol 3 Part C Table 5.7). Without MITM protection asked by either, it is Just
/// Works. Where the table has numeric comparison with automatic confirmation on one side,
/// neither user is asked to compare, so it is Just Works here too.
fn method(host: u8, device: u8, mitm: bool) -> Method {
    if !mitm || host == 3 || device == 3 {
        return Method::JustWorks;
    }
    match (host, device) {
        (2, 2) => Method::BothType,
        (2, _) => Method::HostTypes,
        (_, 2) => Method::DeviceTypes,
        (1, 1) => Method::Comparison,
        _ => Method::JustWorks,
    }
}

/// Configuration options from the host (§5): the MTU it takes is kept; retransmission modes
/// other than basic are refused with basic mode; unknown options that are not hints are
/// listed back. The result and the options to answer with.
fn configure(mut options: &[u8], remote_mtu: &mut u16) -> (u16, Vec<u8>) {
    let mut unknown = Vec::new();
    let mut unacceptable = Vec::new();
    while let [kind, len, rest @ ..] = options {
        let len = usize::from(*len);
        let Some(value) = rest.get(..len) else { break };
        match kind & 0x7F {
            OPTION_MTU if len == 2 => {
                *remote_mtu = u16::from_le_bytes([value[0], value[1]]).max(48)
            }
            OPTION_RETRANSMISSION if value.first().is_some_and(|m| *m != 0) => {
                unacceptable.extend([OPTION_RETRANSMISSION, 9, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            }
            // Flush timeout, QoS, FCS, flow specification and the extended window size are
            // taken as they are: a basic-mode channel over this link has no use for them.
            0x02..=0x07 => {}
            k if kind & 0x80 == 0 => unknown.push(k),
            _ => {}
        }
        options = &rest[len..];
    }
    if !unknown.is_empty() {
        return (CONFIG_UNKNOWN_OPTIONS, unknown);
    }
    if !unacceptable.is_empty() {
        return (CONFIG_UNACCEPTABLE, unacceptable);
    }
    (CONFIG_SUCCESS, Vec::new())
}

fn signal(code: u8, id: u8, data: &[u8]) -> Vec<u8> {
    let mut out = vec![code, id];
    out.extend((data.len() as u16).to_le_bytes());
    out.extend_from_slice(data);
    out
}

/// Command Reject, "Command not understood" (§4.1).
fn reject(id: u8) -> Vec<u8> {
    signal(COMMAND_REJECT, id, &[0, 0])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(io: Io) -> ClassicPeripheral {
        ClassicPeripheral::serial_port(
            "agent-hardware Serial",
            "AH0001-serial1",
            io,
            Arc::new(Mutex::new(Inbox::default())),
        )
    }

    /// Open a channel to `psm` from host CID 0x0041; the local CID.
    fn open(d: &mut ClassicPeripheral, psm: u16) -> u16 {
        let out = d.l2cap(
            SIGNALING,
            &signal(
                CONNECTION_REQUEST,
                1,
                &[&psm.to_le_bytes()[..], &[0x41, 0]].concat(),
            ),
        );
        assert_eq!(out[0].1[0], CONNECTION_RESPONSE);
        assert_eq!(&out[0].1[8..10], [0, 0], "successful");
        let local = u16::from_le_bytes([out[0].1[4], out[0].1[5]]);
        assert_eq!(out[1].1[0], CONFIGURATION_REQUEST);
        let ours = out[1].1[1];
        // The host configures its side with an MTU of 1013, and takes this side's request.
        let out = d.l2cap(
            SIGNALING,
            &signal(
                CONFIGURATION_REQUEST,
                2,
                &[&local.to_le_bytes()[..], &[0, 0, OPTION_MTU, 2, 0xF5, 0x03]].concat(),
            ),
        );
        assert_eq!(
            out[0].1,
            signal(CONFIGURATION_RESPONSE, 2, &[0x41, 0, 0, 0, 0, 0])
        );
        d.l2cap(
            SIGNALING,
            &signal(
                CONFIGURATION_RESPONSE,
                ours,
                &[&local.to_le_bytes()[..], &[0, 0, 0, 0]].concat(),
            ),
        );
        local
    }

    #[test]
    fn sdp_is_reached_over_its_channel() {
        let mut d = device(Io::NoInputNoOutput);
        let local = open(&mut d, PSM_SDP);
        let out = d.l2cap(
            local,
            &[
                0x02, 0, 1, 0, 8, 0x35, 0x03, 0x19, 0x11, 0x01, 0x00, 0x0A, 0x00,
            ],
        );
        assert_eq!(out[0].0, 0x41);
        assert_eq!(out[0].1[0], 0x03, "a ServiceSearchResponse");
    }

    #[test]
    fn rfcomm_needs_an_encrypted_link() {
        let mut d = device(Io::NoInputNoOutput);
        let out = d.l2cap(SIGNALING, &signal(CONNECTION_REQUEST, 1, &[3, 0, 0x41, 0]));
        assert_eq!(&out[0].1[8..10], SECURITY_BLOCK.to_le_bytes());
        d.set_encrypted(true);
        open(&mut d, PSM_RFCOMM);
        assert_eq!(d.observed()["channels"], json!(["rfcomm"]));
    }

    #[test]
    fn earbuds_open_avdtp_signaling_then_media_once_the_stream_is_open() {
        let tape = Arc::new(Mutex::new(Tape::default()));
        let mut d = ClassicPeripheral::earbuds(
            "agent-hardware Headset",
            "AH0001-hs1",
            Io::NoInputNoOutput,
            tape,
            Default::default(),
            EarbudsSpec::default(),
        );
        let refused = |d: &mut ClassicPeripheral, psm: u16| {
            let out = d.l2cap(
                SIGNALING,
                &signal(
                    CONNECTION_REQUEST,
                    1,
                    &[&psm.to_le_bytes()[..], &[0x42, 0]].concat(),
                ),
            );
            u16::from_le_bytes([out[0].1[8], out[0].1[9]])
        };
        assert_eq!(refused(&mut d, PSM_AVDTP), SECURITY_BLOCK);
        assert_eq!(refused(&mut d, PSM_RFCOMM), SECURITY_BLOCK);
        d.set_encrypted(true);
        let signaling = open(&mut d, PSM_AVDTP);
        assert_eq!(
            refused(&mut d, PSM_AVDTP),
            NO_RESOURCES,
            "no stream to carry yet"
        );
        // Configure SEID 1 for joint stereo SBC, and open it.
        let set = [
            0x10, 0x03, 0x04, 0x04, 0x01, 0x00, 0x07, 0x06, 0x00, 0x00, 0x11, 0x15, 2, 53,
        ];
        assert_eq!(d.l2cap(signaling, &set)[0].1, [0x12, 0x03]);
        assert_eq!(d.l2cap(signaling, &[0x20, 0x06, 0x04])[0].1, [0x22, 0x06]);
        let media = open(&mut d, PSM_AVDTP);
        open(&mut d, PSM_AVCTP);
        assert_eq!(
            d.observed()["channels"],
            json!(["avdtp", "avdtp-media", "avctp"])
        );
        assert_eq!(d.observed()["a2dp"]["state"], "open");
        // Play-pause sends PLAY while nothing streams.
        let (done, out) = d.headset_button(HeadsetButton::PlayPause, true).unwrap();
        assert_eq!(done["sent"], "play");
        assert_eq!(out[0].1[6], 0x44);
        assert_eq!(
            d.headset_button(HeadsetButton::Hook, true)
                .unwrap_err()
                .code,
            ErrorCode::NotConnected,
            "no hands-free connection"
        );
        // The media channel goes with no CLOSE: the stream goes too, and another can be set up.
        let remote = d.channels.iter().find(|c| c.local == media).unwrap().remote;
        d.l2cap(
            SIGNALING,
            &signal(
                DISCONNECTION_REQUEST,
                9,
                &[media.to_le_bytes(), remote.to_le_bytes()].concat(),
            ),
        );
        assert_eq!(d.observed()["a2dp"]["state"], "idle");
        assert_eq!(d.l2cap(signaling, &set)[0].1, [0x12, 0x03]);
    }

    #[test]
    fn earbuds_with_ear_detection_tell_a_host_that_asks() {
        let earbuds = |wear| {
            ClassicPeripheral::earbuds(
                "agent-hardware Headset",
                "AH0001-hs1",
                Io::NoInputNoOutput,
                Default::default(),
                Default::default(),
                EarbudsSpec {
                    battery: None,
                    wear,
                },
            )
        };
        let mut plain = earbuds(None);
        plain.set_encrypted(true);
        let out = plain.l2cap(
            SIGNALING,
            &signal(CONNECTION_REQUEST, 1, &[0x01, 0x10, 0x41, 0]),
        );
        assert_eq!(&out[0].1[8..10], PSM_NOT_SUPPORTED.to_le_bytes());
        let mut d = earbuds(Some(Wear::default()));
        d.set_encrypted(true);
        let local = open(&mut d, PSM_AAP);
        d.l2cap(local, &[0, 0, 4, 0, 1, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        d.l2cap(local, &[4, 0, 4, 0, 0x0F, 0, 0xFF, 0xFF, 0xFF, 0xFF]);
        let out = d
            .set_wear(Wear::default().with(None, crate::EarState::Out))
            .unwrap();
        assert_eq!(out, [(0x41, vec![4, 0, 4, 0, 6, 0, 1, 1])]);
        assert_eq!(d.observed()["ear_detection"]["sent"], 2);
        assert!(d
            .services()
            .contains(&"74ec2172-0bad-4d01-8f77-997b2be0722a".to_string()));
    }

    #[test]
    fn an_unknown_psm_is_refused_and_ertm_is_turned_down() {
        let mut d = device(Io::NoInputNoOutput);
        let out = d.l2cap(
            SIGNALING,
            &signal(CONNECTION_REQUEST, 1, &[0x11, 0, 0x41, 0]),
        );
        assert_eq!(&out[0].1[8..10], PSM_NOT_SUPPORTED.to_le_bytes());
        let mut mtu = DEFAULT_MTU;
        assert_eq!(
            configure(
                &[OPTION_RETRANSMISSION, 9, 3, 0, 0, 0, 0, 0, 0, 0, 0],
                &mut mtu
            )
            .0,
            CONFIG_UNACCEPTABLE
        );
        assert_eq!(
            configure(&[0x7E, 0], &mut mtu),
            (CONFIG_UNKNOWN_OPTIONS, vec![0x7E])
        );
        assert_eq!(
            configure(&[0xFE, 0, OPTION_MTU, 2, 0, 2], &mut mtu),
            (CONFIG_SUCCESS, vec![])
        );
        assert_eq!(mtu, 512);
    }

    #[test]
    fn information_requests_say_basic_mode() {
        let mut d = device(Io::NoInputNoOutput);
        let out = d.l2cap(SIGNALING, &signal(INFORMATION_REQUEST, 5, &[2, 0]));
        assert_eq!(
            out[0].1,
            signal(INFORMATION_RESPONSE, 5, &[2, 0, 0, 0, 0x80, 0, 0, 0])
        );
    }

    #[test]
    fn the_model_follows_the_table() {
        assert_eq!(method(1, 3, true), Method::JustWorks);
        assert_eq!(method(1, 1, true), Method::Comparison);
        assert_eq!(method(2, 0, true), Method::HostTypes);
        assert_eq!(method(1, 2, true), Method::DeviceTypes);
        assert_eq!(method(2, 2, true), Method::BothType);
        assert_eq!(method(1, 1, false), Method::JustWorks);
    }

    #[test]
    fn comparison_waits_for_both_users() {
        let mut d = device(Io::DisplayYesNo);
        assert_eq!(d.start_pairing(1, 0x05, 123_456), HostAsk::Confirm(123_456));
        assert_eq!(d.pairing_observed()["state"], "waiting-for-confirmation");
        assert_eq!(d.pairing_observed()["number"], "123456");
        assert_eq!(d.host_confirm(true), Outcome::Waiting);
        assert_eq!(
            d.device_confirm(true).unwrap(),
            Outcome::Paired {
                authenticated: true
            }
        );
        d.paired(LinkKey {
            key: [7; 16],
            authenticated: true,
        });
        assert_eq!(d.pairing_observed()["state"], "paired");
    }

    #[test]
    fn a_wrong_passkey_fails() {
        let mut d = device(Io::DisplayOnly);
        assert_eq!(d.start_pairing(2, 0x05, 42), HostAsk::Passkey);
        assert_eq!(d.pairing_observed()["passkey"], "000042");
        assert_eq!(
            d.host_passkey(Some(43)),
            Outcome::Failed(AUTHENTICATION_FAILURE)
        );
        assert_eq!(d.pairing_observed()["failure"], "passkey-mismatch");
        assert!(d.bond().is_none());
    }

    #[test]
    fn eir_has_the_name_and_the_serial_port() {
        let d = device(Io::NoInputNoOutput);
        let eir = d.eir();
        assert_eq!(eir.len(), 240);
        assert_eq!(&eir[..2], [22, 0x09]);
        assert_eq!(&eir[2..23], b"agent-hardware Serial");
        assert_eq!(&eir[23..27], [3, 0x03, 0x01, 0x11]);
    }
}
