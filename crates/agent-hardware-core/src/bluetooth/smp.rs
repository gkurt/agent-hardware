//! The Security Manager on the peripheral's side (Core 5.4, Vol 3 Part H): the responder in
//! a pairing the host starts, by legacy pairing (§2.3.5.5) or LE Secure Connections
//! (§2.3.5.6), with Just Works, Passkey Entry or Numeric Comparison as the two devices'
//! input and output capabilities decide (§2.3.5.1). The agent plays the peripheral's user:
//! it reads a passkey the peripheral displays, types one in, or answers a numeric comparison.
//! A bonded host's key is kept, so it can encrypt again on a later connection, until the
//! peripheral is unplugged or told to forget it.
//!
//! Values are in SMP's order, least significant octet first, as [`super::crypto`] takes them.

use super::crypto::{c1, f4, f5, f6, g2, s1};
use crate::{Error, Result};
use p256::elliptic_curve::sec1::ToEncodedPoint;
use p256::{PublicKey, SecretKey};
use rand_core::{OsRng, RngCore};
use serde_json::{json, Value};

// Codes (§3.5-3.6).
const PAIRING_REQUEST: u8 = 0x01;
const PAIRING_RESPONSE: u8 = 0x02;
const PAIRING_CONFIRM: u8 = 0x03;
const PAIRING_RANDOM: u8 = 0x04;
const PAIRING_FAILED: u8 = 0x05;
const ENCRYPTION_INFORMATION: u8 = 0x06;
const CENTRAL_IDENTIFICATION: u8 = 0x07;
const IDENTITY_INFORMATION: u8 = 0x08;
const IDENTITY_ADDRESS_INFORMATION: u8 = 0x09;
const SIGNING_INFORMATION: u8 = 0x0A;
const SECURITY_REQUEST: u8 = 0x0B;
const PAIRING_PUBLIC_KEY: u8 = 0x0C;
const PAIRING_DHKEY_CHECK: u8 = 0x0D;
const KEYPRESS_NOTIFICATION: u8 = 0x0E;

// Pairing Failed reasons (§3.5.5).
const PASSKEY_ENTRY_FAILED: u8 = 0x01;
const CONFIRM_VALUE_FAILED: u8 = 0x04;
const PAIRING_NOT_SUPPORTED: u8 = 0x05;
const ENCRYPTION_KEY_SIZE: u8 = 0x06;
const UNSPECIFIED_REASON: u8 = 0x08;
const INVALID_PARAMETERS: u8 = 0x0A;
const DHKEY_CHECK_FAILED: u8 = 0x0B;
const NUMERIC_COMPARISON_FAILED: u8 = 0x0C;

// AuthReq bits (§3.5.1).
const BONDING: u8 = 0x01;
const MITM: u8 = 0x04;
const SC: u8 = 0x08;

// Key distribution bits (§3.6.1).
const ENC_KEY: u8 = 0x01;
const ID_KEY: u8 = 0x02;
const SIGN_KEY: u8 = 0x04;

const MAX_KEY_SIZE: u8 = 16;
const MIN_KEY_SIZE: u8 = 7;

/// The input and output a device has for pairing (§2.3.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Io {
    DisplayOnly,
    DisplayYesNo,
    KeyboardOnly,
    NoInputNoOutput,
    KeyboardDisplay,
}

impl Io {
    /// As `--io` names it.
    pub const NAMES: &[&str] = &["none", "display", "yes-no", "keyboard", "keyboard-display"];

    pub fn parse(s: &str) -> Result<Self> {
        Ok(match s {
            "none" => Io::NoInputNoOutput,
            "display" => Io::DisplayOnly,
            "yes-no" => Io::DisplayYesNo,
            "keyboard" => Io::KeyboardOnly,
            "keyboard-display" => Io::KeyboardDisplay,
            _ => {
                return Err(Error::invalid(format!(
                    "'{s}' is not an input and output for pairing: {}",
                    Io::NAMES.join(", ")
                )))
            }
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Io::NoInputNoOutput => "none",
            Io::DisplayOnly => "display",
            Io::DisplayYesNo => "yes-no",
            Io::KeyboardOnly => "keyboard",
            Io::KeyboardDisplay => "keyboard-display",
        }
    }

    /// Its IO Capability value (Table 3.4).
    fn code(self) -> u8 {
        match self {
            Io::DisplayOnly => 0x00,
            Io::DisplayYesNo => 0x01,
            Io::KeyboardOnly => 0x02,
            Io::NoInputNoOutput => 0x03,
            Io::KeyboardDisplay => 0x04,
        }
    }

    fn from_code(code: u8) -> Option<Self> {
        [
            Io::DisplayOnly,
            Io::DisplayYesNo,
            Io::KeyboardOnly,
            Io::NoInputNoOutput,
            Io::KeyboardDisplay,
        ]
        .into_iter()
        .find(|io| io.code() == code)
    }
}

/// How a peripheral pairs, fixed at plug.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PairingConfig {
    pub io: Io,
    /// Whether it offers LE Secure Connections; without it, pairing is legacy.
    pub secure_connections: bool,
}

impl Default for PairingConfig {
    fn default() -> Self {
        PairingConfig {
            io: Io::NoInputNoOutput,
            secure_connections: true,
        }
    }
}

/// How the passkey or comparison is had (§2.3.5.1), from the peripheral's side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Method {
    JustWorks,
    NumericComparison,
    /// The peripheral displays the passkey, and the host's user types it.
    PasskeyDisplayed,
    /// The peripheral's user types the passkey: the one the host displays, or, where neither
    /// displays, one both users agree on.
    PasskeyTyped,
}

impl Method {
    fn name(self) -> &'static str {
        match self {
            Method::JustWorks => "just-works",
            Method::NumericComparison => "numeric-comparison",
            Method::PasskeyDisplayed | Method::PasskeyTyped => "passkey",
        }
    }
}

/// Table 2.8: the method for an initiator's and a responder's capabilities.
fn method(initiator: Io, responder: Io, secure_connections: bool) -> Method {
    use Io::*;
    let numeric_or = |legacy| {
        if secure_connections {
            Method::NumericComparison
        } else {
            legacy
        }
    };
    match (initiator, responder) {
        (NoInputNoOutput, _) | (_, NoInputNoOutput) => Method::JustWorks,
        (DisplayOnly, DisplayOnly) | (DisplayOnly, DisplayYesNo) | (DisplayYesNo, DisplayOnly) => {
            Method::JustWorks
        }
        (DisplayYesNo, DisplayYesNo) => numeric_or(Method::JustWorks),
        (KeyboardOnly, KeyboardOnly) => Method::PasskeyTyped,
        (KeyboardOnly, DisplayOnly)
        | (KeyboardOnly, DisplayYesNo)
        | (KeyboardOnly, KeyboardDisplay) => Method::PasskeyDisplayed,
        (DisplayOnly, KeyboardOnly)
        | (DisplayYesNo, KeyboardOnly)
        | (KeyboardDisplay, KeyboardOnly) => Method::PasskeyTyped,
        (KeyboardDisplay, DisplayOnly) => Method::PasskeyDisplayed,
        (DisplayOnly, KeyboardDisplay) => Method::PasskeyTyped,
        (KeyboardDisplay, DisplayYesNo) => numeric_or(Method::PasskeyDisplayed),
        (DisplayYesNo, KeyboardDisplay) | (KeyboardDisplay, KeyboardDisplay) => {
            numeric_or(Method::PasskeyTyped)
        }
    }
}

/// A key the link can be encrypted with: an STK or LTK, and how it was had.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Key {
    pub ltk: [u8; 16],
    pub ediv: u16,
    pub rand: [u8; 8],
    /// Had by a method that protects against a man in the middle: not Just Works.
    pub authenticated: bool,
    pub secure_connections: bool,
    pub size: u8,
}

/// The addresses of a connection, as SMP's functions take them: the address, least
/// significant octet first, then its type (0 public, 1 random).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Addresses {
    pub initiator: [u8; 7],
    pub responder: [u8; 7],
}

/// Where a pairing is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// Legacy: waiting for the initiator's confirm value; SC: its public key.
    Started,
    /// SC: waiting for the initiator's confirm value (passkey) or random value.
    Exchanging,
    /// SC: waiting for the initiator's DHKey check.
    Checking,
    /// The key is agreed; waiting for the host to encrypt the link with it.
    Encrypting,
    /// Encrypted; waiting for the initiator's keys.
    Keys,
}

#[derive(Debug, Clone)]
struct Pairing {
    preq: [u8; 7],
    pres: [u8; 7],
    addresses: Addresses,
    secure_connections: bool,
    method: Method,
    bonding: bool,
    key_size: u8,
    /// The keys still to come from the initiator, as distribution bits.
    initiator_keys: u8,
    /// Whether the peripheral distributes an LTK (legacy only).
    distributes_ltk: bool,
    step: Step,
    /// The passkey: shown, or typed by the agent.
    passkey: Option<u32>,
    /// Legacy: the responder's random value and the initiator's confirm.
    random: [u8; 16],
    peer_confirm: Option<[u8; 16]>,
    // SC.
    secret: Option<SecretKey>,
    public_x: [u8; 32],
    peer_x: [u8; 32],
    dhkey: [u8; 32],
    /// The latest nonces: Na, and Nb (`random`). Passkey entry runs 20 rounds of them.
    peer_nonce: [u8; 16],
    round: u8,
    /// Numeric comparison: the number both users see, and the agent's answer.
    number: Option<u32>,
    confirmed: Option<bool>,
    /// The initiator's DHKey check, held until the agent has confirmed.
    peer_check: Option<[u8; 16]>,
    key: Option<Key>,
}

/// The peripheral's Security Manager: its bond and the pairing under way.
#[derive(Debug, Clone)]
pub struct Smp {
    config: PairingConfig,
    pairing: Option<Pairing>,
    bond: Option<Key>,
    /// The host's identity address, from its Identity Address Information.
    bonded_to: Option<String>,
    paired: u64,
    last: &'static str,
    failure: Option<&'static str>,
}

fn random<const N: usize>() -> [u8; N] {
    let mut r = [0u8; N];
    OsRng.fill_bytes(&mut r);
    r
}

/// A key cut to `size` octets: its most significant octets are zero (§2.3.4).
fn truncated(mut key: [u8; 16], size: u8) -> [u8; 16] {
    key[size as usize..].fill(0);
    key
}

/// A passkey as the 128-bit value TK and `ra`/`rb` take (§2.3.5.3, §2.3.5.6.3).
fn passkey_value(passkey: u32) -> [u8; 16] {
    let mut v = [0u8; 16];
    v[..4].copy_from_slice(&passkey.to_le_bytes());
    v
}

fn failure_name(reason: u8) -> &'static str {
    match reason {
        PASSKEY_ENTRY_FAILED => "passkey-entry-failed",
        CONFIRM_VALUE_FAILED => "confirm-value-failed",
        PAIRING_NOT_SUPPORTED => "pairing-not-supported",
        ENCRYPTION_KEY_SIZE => "encryption-key-size",
        INVALID_PARAMETERS => "invalid-parameters",
        DHKEY_CHECK_FAILED => "dhkey-check-failed",
        NUMERIC_COMPARISON_FAILED => "numeric-comparison-failed",
        0x02 => "oob-not-available",
        0x03 => "authentication-requirements",
        0x07 => "command-not-supported",
        0x09 => "repeated-attempts",
        _ => "unspecified-reason",
    }
}

impl Smp {
    pub fn new(config: PairingConfig) -> Self {
        Smp {
            config,
            pairing: None,
            bond: None,
            bonded_to: None,
            paired: 0,
            last: "none",
            failure: None,
        }
    }

    pub fn config(&self) -> PairingConfig {
        self.config
    }

    pub fn bonded(&self) -> bool {
        self.bond.is_some()
    }

    /// Forget the bond, as a device reset does: the host's next encryption with it fails.
    pub fn forget(&mut self) {
        self.bond = None;
        self.bonded_to = None;
    }

    /// A connection ended: a pairing under way is abandoned (§3.4).
    pub fn disconnected(&mut self) {
        if self.pairing.take().is_some() {
            self.last = "failed";
            self.failure = Some("disconnected");
        }
    }

    /// The Security Request that asks the host to pair, or to encrypt with its bond (§3.6.7).
    pub fn security_request(&self) -> Vec<u8> {
        vec![SECURITY_REQUEST, self.auth_req(true)]
    }

    fn auth_req(&self, bonding: bool) -> u8 {
        let mut a = if bonding { BONDING } else { 0 };
        if self.config.io != Io::NoInputNoOutput {
            a |= MITM;
        }
        if self.config.secure_connections {
            a |= SC;
        }
        a
    }

    fn fail(&mut self, reason: u8) -> Vec<Vec<u8>> {
        self.pairing = None;
        self.last = "failed";
        self.failure = Some(failure_name(reason));
        vec![vec![PAIRING_FAILED, reason]]
    }

    /// One SMP PDU from the host. Returns the PDUs that answer it.
    pub fn receive(&mut self, pdu: &[u8], addresses: Addresses) -> Vec<Vec<u8>> {
        let Some((&code, p)) = pdu.split_first() else {
            return Vec::new();
        };
        match code {
            PAIRING_REQUEST if p.len() == 6 => {
                self.request(pdu.try_into().expect("7 octets"), addresses)
            }
            PAIRING_FAILED => {
                if self.pairing.take().is_some() {
                    self.last = "failed";
                    self.failure = Some(failure_name(
                        p.first().copied().unwrap_or(UNSPECIFIED_REASON),
                    ));
                }
                Vec::new()
            }
            // The host's user pressing keys: nothing for the peripheral to do.
            KEYPRESS_NOTIFICATION => Vec::new(),
            _ if self.pairing.is_none() => Vec::new(),
            PAIRING_CONFIRM if p.len() == 16 => self.confirm(p.try_into().expect("16 octets")),
            PAIRING_RANDOM if p.len() == 16 => self.random(p.try_into().expect("16 octets")),
            PAIRING_PUBLIC_KEY if p.len() == 64 => self.public_key(p),
            PAIRING_DHKEY_CHECK if p.len() == 16 => {
                let pairing = self.pairing.as_mut().expect("checked");
                if pairing.step != Step::Checking {
                    return self.fail(UNSPECIFIED_REASON);
                }
                pairing.peer_check = Some(p.try_into().expect("16 octets"));
                self.check()
            }
            ENCRYPTION_INFORMATION
            | CENTRAL_IDENTIFICATION
            | IDENTITY_INFORMATION
            | IDENTITY_ADDRESS_INFORMATION
            | SIGNING_INFORMATION => self.key(code, p),
            _ => self.fail(UNSPECIFIED_REASON),
        }
    }

    fn request(&mut self, preq: [u8; 7], addresses: Addresses) -> Vec<Vec<u8>> {
        let [_, io, _oob, auth, max_key, init_dist, resp_dist] = preq;
        let Some(initiator_io) = Io::from_code(io) else {
            return self.fail(INVALID_PARAMETERS);
        };
        if !(MIN_KEY_SIZE..=MAX_KEY_SIZE).contains(&max_key) {
            return self.fail(ENCRYPTION_KEY_SIZE);
        }
        let secure_connections = auth & SC != 0 && self.config.secure_connections;
        let bonding = auth & BONDING != 0;
        let ours = self.auth_req(bonding);
        let method = if auth & MITM == 0 && ours & MITM == 0 {
            Method::JustWorks
        } else {
            method(initiator_io, self.config.io, secure_connections)
        };
        // Keys go only when both bond (§3.6.1). Under SC the LTK is not sent, as both have it.
        let (init_keys, resp_keys) = if bonding {
            let enc = if secure_connections { 0 } else { ENC_KEY };
            (init_dist & (ID_KEY | SIGN_KEY | enc), resp_dist & enc)
        } else {
            (0, 0)
        };
        let pres = [
            PAIRING_RESPONSE,
            self.config.io.code(),
            0,
            ours,
            MAX_KEY_SIZE,
            init_keys,
            resp_keys,
        ];
        let passkey = (method == Method::PasskeyDisplayed).then(|| OsRng.next_u32() % 1_000_000);
        self.last = "pairing";
        self.failure = None;
        self.pairing = Some(Pairing {
            preq,
            pres,
            addresses,
            secure_connections,
            method,
            bonding,
            key_size: max_key,
            initiator_keys: init_keys,
            distributes_ltk: resp_keys & ENC_KEY != 0,
            step: Step::Started,
            passkey,
            random: random(),
            peer_confirm: None,
            secret: None,
            public_x: [0; 32],
            peer_x: [0; 32],
            dhkey: [0; 32],
            peer_nonce: [0; 16],
            round: 0,
            number: None,
            confirmed: None,
            peer_check: None,
            key: None,
        });
        vec![pres.to_vec()]
    }

    /// The initiator's confirm value: legacy's Mconfirm, or a passkey round's Cai.
    fn confirm(&mut self, value: [u8; 16]) -> Vec<Vec<u8>> {
        let pairing = self.pairing.as_mut().expect("checked");
        let expected = if pairing.secure_connections {
            Step::Exchanging
        } else {
            Step::Started
        };
        // Under SC, only passkey entry has the initiator send confirm values (§2.3.5.6.2).
        let unasked = pairing.secure_connections
            && matches!(
                pairing.method,
                Method::JustWorks | Method::NumericComparison
            );
        if unasked || pairing.step != expected || pairing.peer_confirm.is_some() {
            return self.fail(UNSPECIFIED_REASON);
        }
        pairing.peer_confirm = Some(value);
        self.our_confirm()
    }

    /// Our confirm value, once there is a passkey to make it with.
    fn our_confirm(&mut self) -> Vec<Vec<u8>> {
        let pairing = self.pairing.as_mut().expect("pairing");
        if pairing.peer_confirm.is_none() {
            return Vec::new();
        }
        let tk = match pairing.method {
            Method::JustWorks | Method::NumericComparison => [0; 16],
            Method::PasskeyDisplayed | Method::PasskeyTyped => match pairing.passkey {
                Some(passkey) => passkey_value(passkey),
                None => return Vec::new(),
            },
        };
        let value = if pairing.secure_connections {
            // A passkey round: one bit of the passkey, with a fresh nonce (§2.3.5.6.3).
            pairing.random = random();
            let bit = (pairing.passkey.unwrap_or(0) >> pairing.round) & 1;
            f4(
                &pairing.public_x,
                &pairing.peer_x,
                &pairing.random,
                0x80 | bit as u8,
            )
        } else {
            let a = &pairing.addresses;
            c1(
                &tk,
                &pairing.random,
                &pairing.preq,
                &pairing.pres,
                a.initiator[6],
                a.initiator[..6].try_into().expect("6"),
                a.responder[6],
                a.responder[..6].try_into().expect("6"),
            )
        };
        let mut pdu = vec![PAIRING_CONFIRM];
        pdu.extend_from_slice(&value);
        vec![pdu]
    }

    fn random(&mut self, nonce: [u8; 16]) -> Vec<Vec<u8>> {
        let pairing = self.pairing.as_mut().expect("checked");
        let mut answer = vec![PAIRING_RANDOM];
        answer.extend_from_slice(&pairing.random);
        if !pairing.secure_connections {
            let (Step::Started, Some(confirm)) = (pairing.step, pairing.peer_confirm) else {
                return self.fail(UNSPECIFIED_REASON);
            };
            let tk = pairing.passkey.map_or([0; 16], passkey_value);
            let a = &pairing.addresses;
            if c1(
                &tk,
                &nonce,
                &pairing.preq,
                &pairing.pres,
                a.initiator[6],
                a.initiator[..6].try_into().expect("6"),
                a.responder[6],
                a.responder[..6].try_into().expect("6"),
            ) != confirm
            {
                return self.fail(CONFIRM_VALUE_FAILED);
            }
            let stk = truncated(s1(&tk, &pairing.random, &nonce), pairing.key_size);
            pairing.key = Some(Key {
                ltk: stk,
                ediv: 0,
                rand: [0; 8],
                authenticated: pairing.method != Method::JustWorks,
                secure_connections: false,
                size: pairing.key_size,
            });
            pairing.step = Step::Encrypting;
            return vec![answer];
        }
        if pairing.step != Step::Exchanging {
            return self.fail(UNSPECIFIED_REASON);
        }
        match pairing.method {
            Method::JustWorks | Method::NumericComparison => {
                pairing.peer_nonce = nonce;
                if pairing.method == Method::NumericComparison {
                    pairing.number = Some(g2(
                        &pairing.peer_x,
                        &pairing.public_x,
                        &nonce,
                        &pairing.random,
                    ));
                }
                pairing.step = Step::Checking;
            }
            Method::PasskeyDisplayed | Method::PasskeyTyped => {
                let Some(confirm) = pairing.peer_confirm.take() else {
                    return self.fail(UNSPECIFIED_REASON);
                };
                let bit = (pairing.passkey.unwrap_or(0) >> pairing.round) & 1;
                if f4(&pairing.peer_x, &pairing.public_x, &nonce, 0x80 | bit as u8) != confirm {
                    return self.fail(CONFIRM_VALUE_FAILED);
                }
                pairing.peer_nonce = nonce;
                pairing.round += 1;
                if pairing.round == 20 {
                    pairing.step = Step::Checking;
                }
            }
        }
        vec![answer]
    }

    /// SC: the initiator's public key. Ours answers it, and under Just Works or Numeric
    /// Comparison our confirm value follows at once (§2.3.5.6.2).
    fn public_key(&mut self, p: &[u8]) -> Vec<Vec<u8>> {
        let pairing = self.pairing.as_mut().expect("checked");
        if !pairing.secure_connections || pairing.step != Step::Started {
            return self.fail(UNSPECIFIED_REASON);
        }
        // X and Y, each least significant octet first, as an uncompressed SEC1 point.
        let mut sec1 = vec![0x04];
        sec1.extend(p[..32].iter().rev());
        sec1.extend(p[32..].iter().rev());
        // A key that is not on the curve fails the DHKey check (Erratum 10734).
        let Ok(peer) = PublicKey::from_sec1_bytes(&sec1) else {
            return self.fail(DHKEY_CHECK_FAILED);
        };
        let secret = SecretKey::random(&mut OsRng);
        let shared = p256::ecdh::diffie_hellman(secret.to_nonzero_scalar(), peer.as_affine());
        let mut dhkey: [u8; 32] = shared
            .raw_secret_bytes()
            .as_slice()
            .try_into()
            .expect("32 octets");
        dhkey.reverse();
        let point = secret.public_key().to_encoded_point(false);
        let mut answer = vec![PAIRING_PUBLIC_KEY];
        answer.extend(point.x().expect("uncompressed").iter().rev());
        answer.extend(point.y().expect("uncompressed").iter().rev());
        pairing.public_x = answer[1..33].try_into().expect("32 octets");
        pairing.peer_x = p[..32].try_into().expect("32 octets");
        pairing.dhkey = dhkey;
        pairing.secret = Some(secret);
        pairing.step = Step::Exchanging;
        let mut out = vec![answer];
        if matches!(
            pairing.method,
            Method::JustWorks | Method::NumericComparison
        ) {
            let cb = f4(&pairing.public_x, &pairing.peer_x, &pairing.random, 0);
            let mut confirm = vec![PAIRING_CONFIRM];
            confirm.extend_from_slice(&cb);
            out.push(confirm);
        }
        out
    }

    /// SC: check the initiator's DHKey check, and answer with ours, once the agent has
    /// confirmed a numeric comparison.
    fn check(&mut self) -> Vec<Vec<u8>> {
        let pairing = self.pairing.as_mut().expect("pairing");
        let Some(ea) = pairing.peer_check else {
            return Vec::new();
        };
        if pairing.method == Method::NumericComparison {
            match pairing.confirmed {
                None => return Vec::new(),
                Some(false) => return self.fail(NUMERIC_COMPARISON_FAILED),
                Some(true) => {}
            }
        }
        let a = &pairing.addresses;
        let (na, nb) = (pairing.peer_nonce, pairing.random);
        let (mac_key, ltk) = f5(&pairing.dhkey, &na, &nb, &a.initiator, &a.responder);
        let r = pairing.passkey.map_or([0; 16], passkey_value);
        let io_a: [u8; 3] = pairing.preq[1..4].try_into().expect("3");
        let io_b: [u8; 3] = pairing.pres[1..4].try_into().expect("3");
        if f6(&mac_key, &na, &nb, &r, &io_a, &a.initiator, &a.responder) != ea {
            return self.fail(DHKEY_CHECK_FAILED);
        }
        let eb = f6(&mac_key, &nb, &na, &r, &io_b, &a.responder, &a.initiator);
        let size = pairing.key_size;
        pairing.key = Some(Key {
            ltk: truncated(ltk, size),
            ediv: 0,
            rand: [0; 8],
            authenticated: pairing.method != Method::JustWorks,
            secure_connections: true,
            size,
        });
        pairing.step = Step::Encrypting;
        let mut pdu = vec![PAIRING_DHKEY_CHECK];
        pdu.extend_from_slice(&eb);
        vec![pdu]
    }

    /// The key the host asks to encrypt with, by its EDIV and Rand: the key of the pairing
    /// under way, or the bond's (§2.4.4).
    pub fn key_for(&self, ediv: u16, rand: [u8; 8]) -> Option<Key> {
        if let Some(key) = self
            .pairing
            .as_ref()
            .and_then(|p| p.key)
            .filter(|k| k.ediv == ediv && k.rand == rand)
        {
            return Some(key);
        }
        self.bond.filter(|k| k.ediv == ediv && k.rand == rand)
    }

    /// The link is encrypted with `key`. A pairing waiting for it distributes the
    /// peripheral's keys: returns them.
    pub fn encrypted(&mut self, key: &Key) -> Vec<Vec<u8>> {
        let Some(pairing) = self.pairing.as_mut() else {
            return Vec::new();
        };
        if pairing.step != Step::Encrypting || pairing.key.as_ref() != Some(key) {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut bond = pairing.bonding.then_some(*key);
        if pairing.distributes_ltk {
            // A legacy LTK of its own, which the host keeps with EDIV and Rand to find it by.
            let ltk = Key {
                ltk: truncated(random(), pairing.key_size),
                ediv: OsRng.next_u32() as u16,
                rand: random(),
                ..*key
            };
            let mut info = vec![ENCRYPTION_INFORMATION];
            info.extend_from_slice(&ltk.ltk);
            let mut id = vec![CENTRAL_IDENTIFICATION];
            id.extend_from_slice(&ltk.ediv.to_le_bytes());
            id.extend_from_slice(&ltk.rand);
            out.extend([info, id]);
            bond = Some(ltk);
        } else if !pairing.secure_connections {
            // Legacy without an LTK of its own: the STK lasts only this connection.
            bond = None;
        }
        if let Some(bond) = bond {
            self.bond = Some(bond);
            // The host's address on this connection, until it sends its identity address.
            let mut address: [u8; 6] = pairing.addresses.initiator[..6]
                .try_into()
                .expect("6 octets");
            address.reverse();
            self.bonded_to = Some(crate::address_text(&address));
        }
        pairing.step = Step::Keys;
        self.keys_done();
        out
    }

    /// One of the initiator's keys (§3.6.2-3.6.6). The peripheral keeps none of them but its
    /// identity address, which it shows.
    fn key(&mut self, code: u8, p: &[u8]) -> Vec<Vec<u8>> {
        let pairing = self.pairing.as_mut().expect("checked");
        let (bit, last) = match code {
            ENCRYPTION_INFORMATION => (ENC_KEY, false),
            CENTRAL_IDENTIFICATION => (ENC_KEY, true),
            IDENTITY_INFORMATION => (ID_KEY, false),
            IDENTITY_ADDRESS_INFORMATION => (ID_KEY, true),
            _ => (SIGN_KEY, true),
        };
        if pairing.step != Step::Keys || pairing.initiator_keys & bit == 0 {
            return self.fail(UNSPECIFIED_REASON);
        }
        if code == IDENTITY_ADDRESS_INFORMATION && p.len() == 7 {
            let mut address: Vec<u8> = p[1..].to_vec();
            address.reverse();
            self.bonded_to = Some(crate::address_text(&address.try_into().expect("6 octets")));
        }
        if last {
            pairing.initiator_keys &= !bit;
        }
        self.keys_done();
        Vec::new()
    }

    fn keys_done(&mut self) {
        if self
            .pairing
            .as_ref()
            .is_some_and(|p| p.step == Step::Keys && p.initiator_keys == 0)
        {
            let pairing = self.pairing.take().expect("checked");
            self.paired += 1;
            self.last = "paired";
            if !pairing.bonding {
                self.bonded_to = None;
            }
        }
    }

    /// The agent types the passkey, as the peripheral's user (`ble <id> passkey`).
    pub fn passkey(&mut self, passkey: u32) -> Result<Vec<Vec<u8>>> {
        let Some(pairing) = self
            .pairing
            .as_mut()
            .filter(|p| p.method == Method::PasskeyTyped && p.passkey.is_none())
        else {
            return Err(Error::invalid(format!(
                "no pairing is waiting for a passkey: {}",
                self.waiting()
            )));
        };
        if passkey > 999_999 {
            return Err(Error::invalid("a passkey is six digits, 000000 to 999999"));
        }
        pairing.passkey = Some(passkey);
        Ok(self.our_confirm())
    }

    /// The agent answers a numeric comparison, as the peripheral's user (`ble <id> confirm`).
    pub fn confirm_number(&mut self, yes: bool) -> Result<Vec<Vec<u8>>> {
        let Some(pairing) = self
            .pairing
            .as_mut()
            .filter(|p| p.number.is_some() && p.confirmed.is_none())
        else {
            return Err(Error::invalid(format!(
                "no pairing is waiting for a numeric comparison: {}",
                self.waiting()
            )));
        };
        pairing.confirmed = Some(yes);
        if !yes && pairing.peer_check.is_none() {
            return Ok(self.fail(NUMERIC_COMPARISON_FAILED));
        }
        Ok(self.check())
    }

    /// What the pairing under way waits for, for `get` and for refusals.
    fn waiting(&self) -> &'static str {
        let Some(p) = &self.pairing else {
            return if self.last == "paired" {
                "paired"
            } else {
                "no pairing is under way"
            };
        };
        match (p.method, p.step) {
            (Method::PasskeyTyped, _) if p.passkey.is_none() => "waiting-for-passkey",
            (Method::NumericComparison, _) if p.number.is_some() && p.confirmed.is_none() => {
                "waiting-for-confirmation"
            }
            (_, Step::Encrypting) => "waiting-for-encryption",
            (_, Step::Keys) => "waiting-for-keys",
            _ => "pairing",
        }
    }

    pub fn observed(&self) -> Value {
        let mut o = json!({
            "io": self.config.io.name(),
            "secure_connections": self.config.secure_connections,
            "state": if self.pairing.is_some() { self.waiting() } else { self.last },
            "bonded": self.bond.is_some(),
            "pairings": self.paired,
        });
        if let Some(p) = &self.pairing {
            o["method"] = json!(p.method.name());
            o["secure_connections_used"] = json!(p.secure_connections);
            if p.method == Method::PasskeyDisplayed {
                o["passkey"] = json!(format!("{:06}", p.passkey.unwrap_or(0)));
            }
            if let Some(n) = p.number {
                o["number"] = json!(format!("{n:06}"));
            }
        }
        if let Some(f) = self.failure {
            o["failure"] = json!(f);
        }
        if let Some(b) = &self.bond {
            o["bond"] = json!({ "authenticated": b.authenticated, "secure_connections": b.secure_connections, "key_size": b.size, "host": self.bonded_to });
        }
        o
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ADDRESSES: Addresses = Addresses {
        initiator: [1, 2, 3, 4, 5, 6, 0],
        responder: [0x11, 0x22, 0x33, 0x44, 0x55, 0xC6, 1],
    };

    /// The host's side of a pairing, built from the same functions.
    struct Host {
        preq: [u8; 7],
        pres: [u8; 7],
        secret: SecretKey,
        x: [u8; 32],
        peer_x: [u8; 32],
        dhkey: [u8; 32],
    }

    fn request(io: Io, auth: u8) -> [u8; 7] {
        [PAIRING_REQUEST, io.code(), 0, auth, 16, ID_KEY, ENC_KEY]
    }

    fn host_keys() -> (SecretKey, Vec<u8>) {
        let secret = SecretKey::random(&mut OsRng);
        let point = secret.public_key().to_encoded_point(false);
        let mut pdu = vec![PAIRING_PUBLIC_KEY];
        pdu.extend(point.x().unwrap().iter().rev());
        pdu.extend(point.y().unwrap().iter().rev());
        (secret, pdu)
    }

    /// Start an SC pairing: request, response, public keys. Returns the host and what the
    /// peripheral sent after its public key.
    fn sc_start(smp: &mut Smp, io: Io, auth: u8) -> (Host, Vec<Vec<u8>>) {
        let preq = request(io, auth);
        let pres: [u8; 7] = smp.receive(&preq, ADDRESSES).remove(0).try_into().unwrap();
        assert_eq!(pres[0], PAIRING_RESPONSE);
        let (secret, pk) = host_keys();
        let mut out = smp.receive(&pk, ADDRESSES);
        let theirs = out.remove(0);
        assert_eq!(theirs[0], PAIRING_PUBLIC_KEY);
        let mut sec1 = vec![4];
        sec1.extend(theirs[1..33].iter().rev());
        sec1.extend(theirs[33..].iter().rev());
        let shared = p256::ecdh::diffie_hellman(
            secret.to_nonzero_scalar(),
            PublicKey::from_sec1_bytes(&sec1).unwrap().as_affine(),
        );
        let mut dhkey: [u8; 32] = shared.raw_secret_bytes().as_slice().try_into().unwrap();
        dhkey.reverse();
        let host = Host {
            preq,
            pres,
            secret,
            x: pk[1..33].try_into().unwrap(),
            peer_x: theirs[1..33].try_into().unwrap(),
            dhkey,
        };
        (host, out)
    }

    /// The host's DHKey check, and the peripheral's that must answer it.
    fn checks(h: &Host, na: [u8; 16], nb: [u8; 16], r: [u8; 16]) -> ([u8; 16], [u8; 16], [u8; 16]) {
        let (a, b) = (ADDRESSES.initiator, ADDRESSES.responder);
        let (mac_key, ltk) = f5(&h.dhkey, &na, &nb, &a, &b);
        let ea = f6(
            &mac_key,
            &na,
            &nb,
            &r,
            h.preq[1..4].try_into().unwrap(),
            &a,
            &b,
        );
        let eb = f6(
            &mac_key,
            &nb,
            &na,
            &r,
            h.pres[1..4].try_into().unwrap(),
            &b,
            &a,
        );
        (ea, eb, ltk)
    }

    fn pdu(code: u8, value: &[u8]) -> Vec<u8> {
        [&[code][..], value].concat()
    }

    #[test]
    fn methods_follow_the_table() {
        use Io::*;
        assert_eq!(
            method(KeyboardDisplay, NoInputNoOutput, true),
            Method::JustWorks
        );
        assert_eq!(
            method(KeyboardDisplay, DisplayOnly, true),
            Method::PasskeyDisplayed
        );
        assert_eq!(
            method(KeyboardDisplay, KeyboardOnly, true),
            Method::PasskeyTyped
        );
        assert_eq!(
            method(KeyboardDisplay, DisplayYesNo, true),
            Method::NumericComparison
        );
        assert_eq!(
            method(KeyboardDisplay, DisplayYesNo, false),
            Method::PasskeyDisplayed
        );
        assert_eq!(
            method(KeyboardDisplay, KeyboardDisplay, false),
            Method::PasskeyTyped
        );
        assert_eq!(method(DisplayYesNo, DisplayYesNo, false), Method::JustWorks);
    }

    #[test]
    fn secure_connections_just_works_bonds() {
        let mut smp = Smp::new(PairingConfig::default());
        let (h, mut out) = sc_start(&mut smp, Io::KeyboardDisplay, BONDING | SC);
        let cb = out.remove(0);
        assert_eq!(cb[0], PAIRING_CONFIRM);
        let na: [u8; 16] = random();
        let nb: [u8; 16] = smp.receive(&pdu(PAIRING_RANDOM, &na), ADDRESSES)[0][1..]
            .try_into()
            .unwrap();
        assert_eq!(
            &cb[1..],
            f4(&h.peer_x, &h.x, &nb, 0),
            "the confirm value is the nonce's"
        );
        let (ea, eb, ltk) = checks(&h, na, nb, [0; 16]);
        assert_eq!(
            smp.receive(&pdu(PAIRING_DHKEY_CHECK, &ea), ADDRESSES),
            [pdu(PAIRING_DHKEY_CHECK, &eb)]
        );
        let key = smp.key_for(0, [0; 8]).expect("the LTK");
        assert_eq!(
            (key.ltk, key.authenticated, key.secure_connections),
            (ltk, false, true)
        );
        assert_eq!(smp.observed()["state"], "waiting-for-encryption");
        assert!(smp.encrypted(&key).is_empty(), "SC sends no LTK");
        // The host's identity key and address.
        smp.receive(&pdu(IDENTITY_INFORMATION, &[0; 16]), ADDRESSES);
        smp.receive(
            &pdu(IDENTITY_ADDRESS_INFORMATION, &[0, 6, 5, 4, 3, 2, 1]),
            ADDRESSES,
        );
        let o = smp.observed();
        assert_eq!(
            (o["state"].as_str(), o["bonded"].as_bool()),
            (Some("paired"), Some(true))
        );
        assert_eq!(o["bond"]["host"], "01:02:03:04:05:06");
        // A later connection encrypts with the bond.
        smp.disconnected();
        assert_eq!(smp.key_for(0, [0; 8]), Some(key));
        smp.forget();
        assert_eq!(smp.key_for(0, [0; 8]), None);
        drop(h.secret);
    }

    #[test]
    fn a_wrong_dhkey_check_fails() {
        let mut smp = Smp::new(PairingConfig::default());
        let (_, _) = sc_start(&mut smp, Io::NoInputNoOutput, SC);
        smp.receive(&pdu(PAIRING_RANDOM, &[7; 16]), ADDRESSES);
        assert_eq!(
            smp.receive(&pdu(PAIRING_DHKEY_CHECK, &[0; 16]), ADDRESSES),
            [vec![PAIRING_FAILED, DHKEY_CHECK_FAILED]]
        );
        assert_eq!(smp.observed()["failure"], "dhkey-check-failed");
    }

    #[test]
    fn numeric_comparison_waits_for_the_agent() {
        let mut smp = Smp::new(PairingConfig {
            io: Io::DisplayYesNo,
            secure_connections: true,
        });
        let (h, _) = sc_start(&mut smp, Io::KeyboardDisplay, BONDING | MITM | SC);
        let na: [u8; 16] = random();
        let nb: [u8; 16] = smp.receive(&pdu(PAIRING_RANDOM, &na), ADDRESSES)[0][1..]
            .try_into()
            .unwrap();
        let number = g2(&h.x, &h.peer_x, &na, &nb);
        assert_eq!(smp.observed()["number"], format!("{number:06}"));
        assert_eq!(smp.observed()["state"], "waiting-for-confirmation");
        let (ea, eb, _) = checks(&h, na, nb, [0; 16]);
        assert!(
            smp.receive(&pdu(PAIRING_DHKEY_CHECK, &ea), ADDRESSES)
                .is_empty(),
            "held until the agent confirms"
        );
        assert_eq!(
            smp.confirm_number(true).unwrap(),
            [pdu(PAIRING_DHKEY_CHECK, &eb)]
        );
        assert!(smp.key_for(0, [0; 8]).unwrap().authenticated);
    }

    #[test]
    fn a_number_refused_fails() {
        let mut smp = Smp::new(PairingConfig {
            io: Io::DisplayYesNo,
            secure_connections: true,
        });
        sc_start(&mut smp, Io::KeyboardDisplay, MITM | SC);
        smp.receive(&pdu(PAIRING_RANDOM, &[1; 16]), ADDRESSES);
        assert_eq!(
            smp.confirm_number(false).unwrap(),
            [vec![PAIRING_FAILED, NUMERIC_COMPARISON_FAILED]]
        );
    }

    #[test]
    fn secure_connections_passkey_runs_twenty_rounds() {
        let mut smp = Smp::new(PairingConfig {
            io: Io::KeyboardOnly,
            secure_connections: true,
        });
        let (h, out) = sc_start(&mut smp, Io::KeyboardDisplay, MITM | SC);
        assert!(out.is_empty(), "no confirm value before the passkey rounds");
        let passkey = 123_456u32;
        let mut first = true;
        let (mut na, mut nb) = ([0u8; 16], [0u8; 16]);
        for i in 0..20 {
            let z = 0x80 | ((passkey >> i) & 1) as u8;
            na = random();
            let ca = f4(&h.x, &h.peer_x, &na, z);
            let mut cb = smp.receive(&pdu(PAIRING_CONFIRM, &ca), ADDRESSES);
            if first {
                assert!(cb.is_empty(), "the agent has not typed the passkey");
                assert_eq!(smp.observed()["state"], "waiting-for-passkey");
                cb = smp.passkey(passkey).unwrap();
                first = false;
            }
            let cb = cb.remove(0);
            nb = smp.receive(&pdu(PAIRING_RANDOM, &na), ADDRESSES)[0][1..]
                .try_into()
                .unwrap();
            assert_eq!(&cb[1..], f4(&h.peer_x, &h.x, &nb, z), "round {i}");
        }
        let (ea, eb, _) = checks(&h, na, nb, passkey_value(passkey));
        assert_eq!(
            smp.receive(&pdu(PAIRING_DHKEY_CHECK, &ea), ADDRESSES),
            [pdu(PAIRING_DHKEY_CHECK, &eb)]
        );
    }

    #[test]
    fn a_wrong_passkey_fails_its_round() {
        let mut smp = Smp::new(PairingConfig {
            io: Io::KeyboardOnly,
            secure_connections: true,
        });
        let (h, _) = sc_start(&mut smp, Io::KeyboardDisplay, MITM | SC);
        // The host's passkey has bit 0 set; the agent types one without it.
        let na: [u8; 16] = random();
        smp.receive(
            &pdu(PAIRING_CONFIRM, &f4(&h.x, &h.peer_x, &na, 0x81)),
            ADDRESSES,
        );
        smp.passkey(2).unwrap();
        assert_eq!(
            smp.receive(&pdu(PAIRING_RANDOM, &na), ADDRESSES),
            [vec![PAIRING_FAILED, CONFIRM_VALUE_FAILED]]
        );
    }

    #[test]
    fn legacy_passkey_displayed_then_its_ltk_distributed() {
        let mut smp = Smp::new(PairingConfig {
            io: Io::DisplayOnly,
            secure_connections: false,
        });
        let preq = request(Io::KeyboardDisplay, BONDING | MITM | SC);
        let pres: [u8; 7] = smp.receive(&preq, ADDRESSES).remove(0).try_into().unwrap();
        assert_eq!(pres[3] & SC, 0, "legacy");
        let passkey: u32 = smp.observed()["passkey"].as_str().unwrap().parse().unwrap();
        let tk = passkey_value(passkey);
        let (a, b) = (ADDRESSES.initiator, ADDRESSES.responder);
        let confirm = |r: &[u8; 16]| {
            c1(
                &tk,
                r,
                &preq,
                &pres,
                a[6],
                a[..6].try_into().unwrap(),
                b[6],
                b[..6].try_into().unwrap(),
            )
        };
        let mrand: [u8; 16] = random();
        let sconfirm = smp
            .receive(&pdu(PAIRING_CONFIRM, &confirm(&mrand)), ADDRESSES)
            .remove(0);
        let srand: [u8; 16] = smp.receive(&pdu(PAIRING_RANDOM, &mrand), ADDRESSES)[0][1..]
            .try_into()
            .unwrap();
        assert_eq!(&sconfirm[1..], confirm(&srand));
        let stk = smp.key_for(0, [0; 8]).unwrap();
        assert_eq!(stk.ltk, s1(&tk, &srand, &mrand));
        let keys = smp.encrypted(&stk);
        assert_eq!(
            (keys[0][0], keys[1][0]),
            (ENCRYPTION_INFORMATION, CENTRAL_IDENTIFICATION)
        );
        let ediv = u16::from_le_bytes([keys[1][1], keys[1][2]]);
        let bond = smp
            .key_for(ediv, keys[1][3..11].try_into().unwrap())
            .expect("the distributed LTK");
        assert_eq!(&bond.ltk[..], &keys[0][1..]);
        assert!(bond.authenticated);
        smp.receive(&pdu(IDENTITY_INFORMATION, &[0; 16]), ADDRESSES);
        smp.receive(
            &pdu(IDENTITY_ADDRESS_INFORMATION, &[0, 6, 5, 4, 3, 2, 1]),
            ADDRESSES,
        );
        assert_eq!(smp.observed()["state"], "paired");
    }

    #[test]
    fn a_wrong_legacy_confirm_fails() {
        let mut smp = Smp::new(PairingConfig {
            io: Io::NoInputNoOutput,
            secure_connections: false,
        });
        smp.receive(&request(Io::NoInputNoOutput, 0), ADDRESSES);
        smp.receive(&pdu(PAIRING_CONFIRM, &[0; 16]), ADDRESSES);
        assert_eq!(
            smp.receive(&pdu(PAIRING_RANDOM, &[1; 16]), ADDRESSES),
            [vec![PAIRING_FAILED, CONFIRM_VALUE_FAILED]]
        );
    }

    #[test]
    fn small_keys_are_refused_and_keys_are_cut_to_size() {
        let mut smp = Smp::new(PairingConfig::default());
        let mut preq = request(Io::NoInputNoOutput, 0);
        preq[4] = 6;
        assert_eq!(
            smp.receive(&preq, ADDRESSES),
            [vec![PAIRING_FAILED, ENCRYPTION_KEY_SIZE]]
        );
        assert_eq!(
            truncated([0xFF; 16], 7),
            [0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0, 0, 0, 0, 0, 0, 0, 0, 0]
        );
    }
}
