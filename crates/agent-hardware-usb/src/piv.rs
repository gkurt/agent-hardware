//! A PIV card (NIST SP 800-73-4): the smart card application Windows, macOS and OpenSC
//! support without a vendor driver. It holds one key, P-256 or RSA-2048, and its certificate
//! in the PIV Authentication slot (9A), signs with it once the PIN is verified, and answers
//! ISO 7816-4 short APDUs, taking longer commands chained and sending responses longer than
//! 256 bytes in parts (61xx, GET RESPONSE).
//!
//! It implements what hosts use to log in and sign: SELECT, GET DATA (CHUID, the
//! certificate, the discovery object, key history), VERIFY, CHANGE REFERENCE DATA and GENERAL
//! AUTHENTICATE (ECDSA, or the RSA private-key operation). Card management (PUT DATA,
//! GENERATE ASYMMETRIC KEY PAIR, the management key) is refused: the agent sets the card up
//! at plug time instead.
//!
//! RSA is there for Windows: its in-box PIV minidriver decodes a certificate's public key
//! only as RSA, so it maps no key container for a P-256 card.

use agent_hardware_core::{CardAlgorithm, CardSpec, Error, Result};
use p256::ecdsa::signature::hazmat::PrehashSigner;
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use p256::pkcs8::DecodePrivateKey;
use rand_core::{OsRng, RngCore};
use rsa::pkcs1::DecodeRsaPrivateKey;
use rsa::pkcs8::EncodePublicKey;
use rsa::traits::PublicKeyParts;
use rsa::{BigUint, RsaPrivateKey};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use web_time::{Duration, SystemTime, UNIX_EPOCH};

/// The PIV application's AID: the RID of NIST, PIX 0000 1000 01 00 (SP 800-73-4 Part 1 §2.2).
pub const PIV_AID: [u8; 11] = [
    0xA0, 0x00, 0x00, 0x03, 0x08, 0x00, 0x00, 0x10, 0x00, 0x01, 0x00,
];

/// The answer to reset (ISO 7816-3 §8): direct convention; T0 says TD1 and 14 historical
/// bytes follow; TD1 offers T=0 and TD2 T=1, the protocol it speaks; a category indicator
/// 0x80 and one compact-TLV object (card issuer's data, tag 5) naming it; then the check
/// byte, XOR of T0 to the last historical byte, which T=1 requires.
pub fn atr() -> Vec<u8> {
    let mut a = vec![0x3B, 0x8E, 0x80, 0x01, 0x80, 0x5C];
    a.extend_from_slice(b"agent-hw PIV");
    let tck = a[1..].iter().fold(0, |x, b| x ^ b);
    a.push(tck);
    a
}

// Status words (ISO 7816-4 §5.6).
const SW_OK: u16 = 0x9000;
const SW_WRONG_LENGTH: u16 = 0x6700;
const SW_SECURITY: u16 = 0x6982;
const SW_BLOCKED: u16 = 0x6983;
const SW_CONDITIONS: u16 = 0x6985;
const SW_WRONG_DATA: u16 = 0x6A80;
const SW_NOT_SUPPORTED: u16 = 0x6A81;
const SW_NOT_FOUND: u16 = 0x6A82;
const SW_WRONG_P1P2: u16 = 0x6A86;
const SW_REF_NOT_FOUND: u16 = 0x6A88;
const SW_INS: u16 = 0x6D00;
const SW_CLA: u16 = 0x6E00;

const PIN_TRIES: u8 = 3;
/// Algorithm identifiers (SP 800-78-4 table 6-2): 0x07 RSA 2048, 0x11 ECC curve P-256.
const ALG_RSA2048: u8 = 0x07;
const ALG_P256: u8 = 0x11;
/// RSA-2048's modulus, and so its challenges and results, in bytes.
const RSA_BYTES: usize = 256;
const SLOT_AUTHENTICATION: u8 = 0x9A;
const PIV_PIN: u8 = 0x80;

/// Data objects by their tag (SP 800-73-4 Part 1 table 3).
const TAG_CHUID: [u8; 3] = [0x5F, 0xC1, 0x02];
const TAG_CERT_9A: [u8; 3] = [0x5F, 0xC1, 0x05];
const TAG_KEY_HISTORY: [u8; 3] = [0x5F, 0xC1, 0x0C];
const TAG_DISCOVERY: [u8; 1] = [0x7E];

/// A BER-TLV with definite length (ISO 7816-4 §5.2.2): one byte under 128, else 0x81 or
/// 0x82 and the length.
pub fn tlv(tag: &[u8], value: &[u8]) -> Vec<u8> {
    let mut t = tag.to_vec();
    match value.len() {
        n @ 0..=0x7F => t.push(n as u8),
        n @ 0x80..=0xFF => t.extend_from_slice(&[0x81, n as u8]),
        n => {
            t.push(0x82);
            t.extend_from_slice(&(n as u16).to_be_bytes());
        }
    }
    t.extend_from_slice(value);
    t
}

/// The TLVs of a BER-encoded run, as (tag, value). Tags of one or several bytes (a first
/// byte with low bits 11111 continues while the high bit is set).
fn parse_tlvs(mut data: &[u8]) -> Option<Vec<(Vec<u8>, &[u8])>> {
    let mut out = Vec::new();
    while !data.is_empty() {
        let mut t = 1;
        if data[0] & 0x1F == 0x1F {
            while *data.get(t)? & 0x80 != 0 {
                t += 1;
            }
            t += 1;
        }
        let tag = data.get(..t)?.to_vec();
        let (len, l) = match *data.get(t)? {
            n @ 0..=0x7F => (n as usize, 1),
            0x81 => (*data.get(t + 1)? as usize, 2),
            0x82 => (
                u16::from_be_bytes([*data.get(t + 1)?, *data.get(t + 2)?]) as usize,
                3,
            ),
            _ => return None,
        };
        let value = data.get(t + l..t + l + len)?;
        out.push((tag, value));
        data = &data[t + l + len..];
    }
    Some(out)
}

/// A PIN as the card stores and compares it: ASCII digits padded to 8 bytes with 0xFF
/// (SP 800-73-4 Part 2 §3.2.1).
fn padded(pin: &str) -> [u8; 8] {
    let mut p = [0xFF; 8];
    p[..pin.len()].copy_from_slice(pin.as_bytes());
    p
}

fn valid_padded(p: &[u8]) -> bool {
    let digits = p.iter().take_while(|b| b.is_ascii_digit()).count();
    p.len() == 8 && (6..=8).contains(&digits) && p[digits..].iter().all(|&b| b == 0xFF)
}

/// The key in slot 9A.
enum CardKey {
    P256(SigningKey),
    Rsa(Box<RsaPrivateKey>),
}

impl CardKey {
    fn generate(algorithm: CardAlgorithm) -> Result<CardKey> {
        Ok(match algorithm {
            CardAlgorithm::P256 => CardKey::P256(SigningKey::random(&mut OsRng)),
            CardAlgorithm::Rsa2048 => CardKey::Rsa(Box::new(
                RsaPrivateKey::new(&mut OsRng, RSA_BYTES * 8)
                    .map_err(|e| Error::internal(format!("making an RSA key: {e}")))?,
            )),
        })
    }

    /// A private key from its DER: P-256 as PKCS #8 or SEC1, RSA-2048 as PKCS #8 or PKCS #1.
    fn import(der: &[u8]) -> Result<CardKey> {
        if let Ok(secret) =
            p256::SecretKey::from_pkcs8_der(der).or_else(|_| p256::SecretKey::from_sec1_der(der))
        {
            return Ok(CardKey::P256(SigningKey::from(secret)));
        }
        let rsa: RsaPrivateKey = rsa::pkcs8::DecodePrivateKey::from_pkcs8_der(der)
            .or_else(|_| RsaPrivateKey::from_pkcs1_der(der))
            .map_err(|_| {
                Error::invalid(
                    "the key is neither P-256 (PKCS #8 or SEC1) nor RSA (PKCS #8 or PKCS #1)",
                )
            })?;
        if rsa.size() != RSA_BYTES {
            return Err(Error::invalid(format!(
                "the RSA key is {} bits; the card holds RSA-2048",
                rsa.size() * 8
            )));
        }
        Ok(CardKey::Rsa(Box::new(rsa)))
    }

    fn algorithm(&self) -> CardAlgorithm {
        match self {
            CardKey::P256(_) => CardAlgorithm::P256,
            CardKey::Rsa(_) => CardAlgorithm::Rsa2048,
        }
    }

    /// Its PIV algorithm identifier, as P1 of GENERAL AUTHENTICATE names it.
    fn id(&self) -> u8 {
        match self {
            CardKey::P256(_) => ALG_P256,
            CardKey::Rsa(_) => ALG_RSA2048,
        }
    }

    /// The SubjectPublicKeyInfo (RFC 5280 §4.1.2.7; RFC 5480 for P-256, RFC 3279 §2.3.1 for
    /// RSA), DER.
    fn spki(&self) -> Vec<u8> {
        match self {
            CardKey::P256(key) => {
                let point = key.verifying_key().to_encoded_point(false);
                seq(&[
                    seq(&[der(0x06, OID_EC_PUBLIC_KEY), der(0x06, OID_P256)]),
                    der(0x03, &[&[0u8][..], point.as_bytes()].concat()),
                ])
            }
            CardKey::Rsa(key) => key
                .to_public_key()
                .to_public_key_der()
                .expect("an RSA public key encodes")
                .as_bytes()
                .to_vec(),
        }
    }
}

pub struct PivCard {
    key: CardKey,
    cert: Vec<u8>,
    subject: String,
    chuid: Vec<u8>,
    pin: [u8; 8],
    tries: u8,
    verified: bool,
    /// Response bytes the host has yet to fetch with GET RESPONSE.
    pending: Vec<u8>,
    /// Command data received so far with the chaining bit set (ISO 7816-4 §5.1.1.1).
    chained: Vec<u8>,
    apdus: u64,
    signatures: u64,
    recent: VecDeque<Value>,
}

impl PivCard {
    pub fn new(spec: &CardSpec) -> Result<PivCard> {
        let (key, cert) = match &spec.identity {
            Some((cert, key)) => {
                let key = CardKey::import(key)?;
                if certificate_spki(cert).as_deref() != Some(key.spki().as_slice()) {
                    return Err(Error::invalid(
                        "the certificate's public key is not the key's",
                    ));
                }
                (key, cert.clone())
            }
            None => {
                let key = CardKey::generate(spec.algorithm)?;
                let cert = self_signed(&key, &spec.subject, SystemTime::now());
                (key, cert)
            }
        };
        let mut guid = [0u8; 16];
        OsRng.fill_bytes(&mut guid);
        // FASC-N of a non-government card: agency code 9999 and the rest nines, as test
        // cards and YubiKeys carry (SP 800-73-4 Part 1 §3.1.2 lets a non-federal issuer do so).
        let fascn = [
            0xD4, 0xE7, 0x39, 0xDA, 0x73, 0x9C, 0xED, 0x39, 0xCE, 0x73, 0x9D, 0x83, 0x68, 0x58,
            0x21, 0x08, 0x42, 0x10, 0x84, 0x21, 0xC8, 0x42, 0x10, 0xC3, 0xEB,
        ];
        let mut chuid = tlv(&[0x30], &fascn);
        chuid.extend(tlv(&[0x34], &guid));
        chuid.extend(tlv(&[0x35], b"20491231"));
        // An unsigned CHUID: the issuer signature is empty, as on self-issued cards.
        chuid.extend(tlv(&[0x3E], &[]));
        chuid.extend(tlv(&[0xFE], &[]));
        Ok(PivCard {
            key,
            cert,
            subject: spec.subject.clone(),
            chuid,
            pin: padded(&spec.pin),
            tries: PIN_TRIES,
            verified: false,
            pending: Vec::new(),
            chained: Vec::new(),
            apdus: 0,
            signatures: 0,
            recent: VecDeque::new(),
        })
    }

    /// What a power cycle clears: the verified PIN, a half-read response, a half-sent chain.
    pub fn reset(&mut self) {
        self.verified = false;
        self.pending.clear();
        self.chained.clear();
    }

    pub fn view(&self) -> Value {
        let fingerprint: String = Sha256::digest(&self.cert)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        json!({
            "pin": { "verified": self.verified, "tries_left": self.tries, "blocked": self.tries == 0 },
            "certificate": {
                "slot": "9a",
                "algorithm": self.key.algorithm().name(),
                "subject": self.subject,
                "sha256": fingerprint,
                "pem": pem(&self.cert),
            },
            "apdus": self.apdus,
            "signatures": self.signatures,
            "recent": self.recent,
        })
    }

    /// Answer one command APDU with its response APDU (data, then SW1 SW2).
    pub fn transmit(&mut self, apdu: &[u8]) -> Vec<u8> {
        self.apdus += 1;
        let (name, data, sw) = self.answer(apdu);
        if self.recent.len() >= 50 {
            self.recent.pop_front();
        }
        self.recent
            .push_back(json!({ "command": name, "status": format!("{sw:04X}") }));
        let mut r = data;
        r.extend_from_slice(&sw.to_be_bytes());
        r
    }

    fn answer(&mut self, apdu: &[u8]) -> (String, Vec<u8>, u16) {
        let Some(&[cla, ins, p1, p2]) = apdu
            .get(..4)
            .map(|h| <&[u8; 4]>::try_from(h).expect("four bytes"))
        else {
            return ("short".into(), Vec::new(), SW_WRONG_LENGTH);
        };
        // Short APDUs only (ISO 7816-4 §5.1): Lc and Le are single bytes, Le 0 meaning 256.
        let (body, le) = match apdu.len() {
            4 => (&[][..], 256),
            5 => (&[][..], if apdu[4] == 0 { 256 } else { apdu[4] as usize }),
            n if apdu[4] != 0 && n == 5 + apdu[4] as usize => (&apdu[5..], 256),
            n if apdu[4] != 0 && n == 6 + apdu[4] as usize => (
                &apdu[5..n - 1],
                if apdu[n - 1] == 0 {
                    256
                } else {
                    apdu[n - 1] as usize
                },
            ),
            _ => return ("malformed".into(), Vec::new(), SW_WRONG_LENGTH),
        };
        if cla & !0x10 != 0 {
            return (format!("cla {cla:02x}"), Vec::new(), SW_CLA);
        }
        if ins == 0xC0 {
            if self.pending.is_empty() {
                return ("get-response".into(), Vec::new(), SW_CONDITIONS);
            }
            let (data, sw) = self.next_part(le);
            return ("get-response".into(), data, sw);
        }
        self.pending.clear();
        if cla & 0x10 != 0 {
            self.chained.extend_from_slice(body);
            return (format!("chain {ins:02x}"), Vec::new(), SW_OK);
        }
        let mut whole = std::mem::take(&mut self.chained);
        whole.extend_from_slice(body);
        let (name, response, sw) = self.command(ins, p1, p2, &whole);
        if sw != SW_OK || response.is_empty() {
            return (name, Vec::new(), sw);
        }
        self.pending = response;
        let (data, sw) = self.next_part(le);
        (name, data, sw)
    }

    /// The next part of a pending response: at most `le` bytes, then 61xx while more is left
    /// (xx the bytes left, 00 for 256 or more).
    fn next_part(&mut self, le: usize) -> (Vec<u8>, u16) {
        let n = self.pending.len().min(le);
        let part: Vec<u8> = self.pending.drain(..n).collect();
        match self.pending.len() {
            0 => (part, SW_OK),
            left => (part, 0x6100 | left.min(256) as u16 & 0xFF),
        }
    }

    fn command(&mut self, ins: u8, p1: u8, p2: u8, data: &[u8]) -> (String, Vec<u8>, u16) {
        match ins {
            0xA4 => self.select(p1, p2, data),
            0xCB => self.get_data(p1, p2, data),
            0x20 => ("verify".into(), Vec::new(), self.verify(p1, p2, data)),
            0x24 => (
                "change-pin".into(),
                Vec::new(),
                self.change_pin(p1, p2, data),
            ),
            0x87 => self.authenticate(p1, p2, data),
            // PUT DATA, GENERATE ASYMMETRIC KEY PAIR, RESET RETRY COUNTER: card management,
            // which this card leaves to plug time.
            0xDB | 0x47 | 0x2C => (format!("ins {ins:02x}"), Vec::new(), SW_NOT_SUPPORTED),
            _ => (format!("ins {ins:02x}"), Vec::new(), SW_INS),
        }
    }

    fn select(&mut self, p1: u8, p2: u8, aid: &[u8]) -> (String, Vec<u8>, u16) {
        if (p1, p2) != (0x04, 0x00) {
            return ("select".into(), Vec::new(), SW_WRONG_P1P2);
        }
        // A host may select by the AID's first bytes (SP 800-73-4 Part 1 §2.2: the RID and
        // PIX without the version).
        if aid.len() < 5 || !PIV_AID.starts_with(aid) {
            return ("select".into(), Vec::new(), SW_NOT_FOUND);
        }
        self.reset();
        // Application property template (SP 800-73-4 Part 2 §3.1.1, table 3).
        let mut apt = tlv(&[0x4F], &PIV_AID[5..]);
        apt.extend(tlv(&[0x79], &tlv(&[0x4F], &PIV_AID[..5])));
        apt.extend(tlv(&[0x50], b"agent-hardware PIV"));
        let mut algorithms = tlv(&[0x80], &[self.key.id()]);
        algorithms.extend(tlv(&[0x06], &[0x00]));
        apt.extend(tlv(&[0xAC], &algorithms));
        ("select".into(), tlv(&[0x61], &apt), SW_OK)
    }

    fn get_data(&self, p1: u8, p2: u8, data: &[u8]) -> (String, Vec<u8>, u16) {
        if (p1, p2) != (0x3F, 0xFF) {
            return ("get-data".into(), Vec::new(), SW_WRONG_P1P2);
        }
        let tag = match parse_tlvs(data).as_deref() {
            Some([(t, v)]) if t == &[0x5C] => v.to_vec(),
            _ => return ("get-data".into(), Vec::new(), SW_WRONG_DATA),
        };
        let name = format!(
            "get-data {}",
            tag.iter().map(|b| format!("{b:02X}")).collect::<String>()
        );
        let object = match tag.as_slice() {
            t if t == TAG_DISCOVERY => {
                // The PIV AID, and the PIN usage policy: the PIV PIN only (Part 1 §3.3.2).
                let mut d = tlv(&[0x4F], &PIV_AID);
                d.extend(tlv(&[0x5F, 0x2F], &[0x40, 0x00]));
                return (name, tlv(&[0x7E], &d), SW_OK);
            }
            t if t == TAG_CHUID => self.chuid.clone(),
            t if t == TAG_CERT_9A => {
                let mut c = tlv(&[0x70], &self.cert);
                c.extend(tlv(&[0x71], &[0x00])); // CertInfo: not compressed
                c.extend(tlv(&[0xFE], &[]));
                c
            }
            t if t == TAG_KEY_HISTORY => {
                // No retired keys, on the card or off it.
                let mut h = tlv(&[0xC1], &[0]);
                h.extend(tlv(&[0xC2], &[0]));
                h.extend(tlv(&[0xFE], &[]));
                h
            }
            _ => return (name, Vec::new(), SW_NOT_FOUND),
        };
        (name, tlv(&[0x53], &object), SW_OK)
    }

    fn verify(&mut self, p1: u8, p2: u8, data: &[u8]) -> u16 {
        if p2 != PIV_PIN {
            return SW_REF_NOT_FOUND;
        }
        // P1 FF: forget that the PIN was verified (Part 2 §3.2.1).
        if p1 == 0xFF {
            self.verified = false;
            return SW_OK;
        }
        if p1 != 0x00 {
            return SW_WRONG_P1P2;
        }
        if self.tries == 0 {
            return SW_BLOCKED;
        }
        // No data: report whether the PIN is verified, or the tries left.
        if data.is_empty() {
            return if self.verified {
                SW_OK
            } else {
                0x63C0 | self.tries as u16
            };
        }
        if data.len() != 8 {
            return SW_WRONG_DATA;
        }
        if data == self.pin {
            self.tries = PIN_TRIES;
            self.verified = true;
            SW_OK
        } else {
            self.tries -= 1;
            self.verified = false;
            if self.tries == 0 {
                SW_BLOCKED
            } else {
                0x63C0 | self.tries as u16
            }
        }
    }

    fn change_pin(&mut self, p1: u8, p2: u8, data: &[u8]) -> u16 {
        if (p1, p2) != (0x00, PIV_PIN) {
            return if p2 == PIV_PIN {
                SW_WRONG_P1P2
            } else {
                SW_REF_NOT_FOUND
            };
        }
        if self.tries == 0 {
            return SW_BLOCKED;
        }
        if data.len() != 16 || !valid_padded(&data[8..]) {
            return SW_WRONG_DATA;
        }
        match self.verify(0x00, PIV_PIN, &data[..8]) {
            SW_OK => {
                self.pin.copy_from_slice(&data[8..]);
                SW_OK
            }
            sw => sw,
        }
    }

    /// GENERAL AUTHENTICATE with the 9A key (Part 2 §3.2.4). For P-256 the challenge is a
    /// digest the host already computed, truncated or padded to the curve's size, and the
    /// response an ECDSA signature. For RSA it is a block the host already padded (PKCS #1
    /// v1.5 or PSS), as long as the modulus, and the response the raw private-key operation
    /// on it: a signature, or for a padded ciphertext its decryption (SP 800-78-4 §3.1).
    fn authenticate(&mut self, alg: u8, slot: u8, data: &[u8]) -> (String, Vec<u8>, u16) {
        let name = format!("authenticate {slot:02x}");
        if slot != SLOT_AUTHENTICATION {
            return (name, Vec::new(), SW_REF_NOT_FOUND);
        }
        if alg != self.key.id() {
            return (name, Vec::new(), SW_WRONG_P1P2);
        }
        // The dynamic authentication template: an empty response tag 82 (asking for it) and a
        // challenge 81. A key agreement (85) is for the key management slot, absent here.
        let inner = match parse_tlvs(data).as_deref() {
            Some([(t, v)]) if t == &[0x7C] => parse_tlvs(v),
            _ => None,
        };
        let Some(items) = inner else {
            return (name, Vec::new(), SW_WRONG_DATA);
        };
        let asks = items.iter().any(|(t, v)| t == &[0x82] && v.is_empty());
        let challenge = items.iter().find(|(t, _)| t == &[0x81]).map(|(_, v)| *v);
        let (true, Some(digest)) = (asks, challenge) else {
            return (name, Vec::new(), SW_WRONG_DATA);
        };
        let size = match self.key {
            CardKey::P256(_) => 32,
            CardKey::Rsa(_) => RSA_BYTES,
        };
        if digest.len() != size {
            return (name, Vec::new(), SW_WRONG_DATA);
        }
        if !self.verified {
            return (name, Vec::new(), SW_SECURITY);
        }
        let result = match &self.key {
            CardKey::P256(key) => match PrehashSigner::<Signature>::sign_prehash(key, digest) {
                Ok(signature) => signature.to_der().as_bytes().to_vec(),
                Err(_) => return (name, Vec::new(), SW_WRONG_DATA),
            },
            // A block at or over the modulus is no RSA input (RFC 8017 §5.1.2).
            CardKey::Rsa(key) => match rsa::hazmat::rsa_decrypt_and_check(
                key.as_ref(),
                Some(&mut OsRng),
                &BigUint::from_bytes_be(digest),
            ) {
                Ok(m) => {
                    let m = m.to_bytes_be();
                    [vec![0; RSA_BYTES - m.len()], m].concat()
                }
                Err(_) => return (name, Vec::new(), SW_WRONG_DATA),
            },
        };
        self.signatures += 1;
        ("sign".into(), tlv(&[0x7C], &tlv(&[0x82], &result)), SW_OK)
    }
}

/// The PEM text of a certificate.
fn pem(der: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut b64 = String::new();
    for chunk in der.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |a, (i, b)| a | (*b as u32) << (16 - 8 * i));
        for i in 0..4 {
            b64.push(if i <= chunk.len() {
                ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char
            } else {
                '='
            });
        }
    }
    let lines: Vec<&str> = b64
        .as_bytes()
        .chunks(64)
        .map(|l| std::str::from_utf8(l).expect("ascii"))
        .collect();
    format!(
        "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
        lines.join("\n")
    )
}

// DER (X.690) for the certificate the card makes.
fn der(tag: u8, content: &[u8]) -> Vec<u8> {
    tlv(&[tag], content)
}
fn seq(parts: &[Vec<u8>]) -> Vec<u8> {
    der(0x30, &parts.concat())
}
const OID_ECDSA_SHA256: &[u8] = &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x04, 0x03, 0x02];
const OID_RSA_SHA256: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01, 0x0B];
const OID_EC_PUBLIC_KEY: &[u8] = &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x02, 0x01];
const OID_P256: &[u8] = &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x03, 0x01, 0x07];
const OID_COMMON_NAME: &[u8] = &[0x55, 0x04, 0x03];
const OID_KEY_USAGE: &[u8] = &[0x55, 0x1D, 0x0F];
const OID_EXT_KEY_USAGE: &[u8] = &[0x55, 0x1D, 0x25];
const OID_CLIENT_AUTH: &[u8] = &[0x2B, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x02];

/// UTCTime, `YYMMDDHHMMSSZ` (RFC 5280 §4.1.2.5.1: for years 1950 to 2049).
fn utc_time(t: SystemTime) -> Vec<u8> {
    let secs = t.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let (y, m, d) = crate::gps::civil((secs / 86_400) as i64);
    let s = secs % 86_400;
    der(
        0x17,
        format!(
            "{:02}{m:02}{d:02}{:02}{:02}{:02}Z",
            y % 100,
            s / 3600,
            s / 60 % 60,
            s % 60
        )
        .as_bytes(),
    )
}

/// An X.509 v3 certificate for `key`, signed by itself: valid from a day before `now` to the
/// end of 2049, for client authentication (TLS, SSH, Windows logon), signed with SHA-256.
fn self_signed(key: &CardKey, subject: &str, now: SystemTime) -> Vec<u8> {
    let mut serial = [0u8; 16];
    OsRng.fill_bytes(&mut serial);
    serial[0] = (serial[0] & 0x7F) | 0x40; // positive, and no leading zero to strip
    let name = seq(&[der(
        0x31,
        &seq(&[der(0x06, OID_COMMON_NAME), der(0x0C, subject.as_bytes())]),
    )]);
    // RFC 5758 §3.2: ECDSA's parameters are absent; RFC 4055 §5: RSA's are NULL.
    let algorithm = match key {
        CardKey::P256(_) => seq(&[der(0x06, OID_ECDSA_SHA256)]),
        CardKey::Rsa(_) => seq(&[der(0x06, OID_RSA_SHA256), der(0x05, &[])]),
    };
    // Key usage, critical (RFC 5280 §4.2.1.3): digital signature (bit 0), and for RSA key
    // encipherment (bit 2) too, since Windows files the 9A RSA key as a key-exchange key.
    let usage = match key {
        CardKey::P256(_) => [0x07, 0x80],
        CardKey::Rsa(_) => [0x05, 0xA0],
    };
    let key_usage = seq(&[
        der(0x06, OID_KEY_USAGE),
        der(0x01, &[0xFF]),
        der(0x04, &der(0x03, &usage)),
    ]);
    let ext_key_usage = seq(&[
        der(0x06, OID_EXT_KEY_USAGE),
        der(0x04, &seq(&[der(0x06, OID_CLIENT_AUTH)])),
    ]);
    let tbs = seq(&[
        der(0xA0, &der(0x02, &[2])),
        der(0x02, &serial),
        algorithm.clone(),
        name.clone(),
        seq(&[
            utc_time(now - Duration::from_secs(86_400)),
            der(0x17, b"491231235959Z"),
        ]),
        name,
        key.spki(),
        der(0xA3, &seq(&[key_usage, ext_key_usage])),
    ]);
    let signature = match key {
        CardKey::P256(key) => Signer::<Signature>::sign(key, &tbs)
            .to_der()
            .as_bytes()
            .to_vec(),
        CardKey::Rsa(key) => {
            let signer = rsa::pkcs1v15::SigningKey::<Sha256>::new(key.as_ref().clone());
            rsa::signature::SignatureEncoding::to_vec(&rsa::signature::Signer::sign(&signer, &tbs))
        }
    };
    seq(&[
        tbs,
        algorithm,
        der(0x03, &[&[0u8][..], &signature].concat()),
    ])
}

/// A certificate's SubjectPublicKeyInfo, DER.
fn certificate_spki(cert: &[u8]) -> Option<Vec<u8>> {
    let outer = parse_tlvs(cert)?;
    let [(t, certificate)] = outer.as_slice() else {
        return None;
    };
    if t != &[0x30] {
        return None;
    }
    let (_, tbs) = parse_tlvs(certificate)?.into_iter().next()?;
    let fields = parse_tlvs(tbs)?;
    // version [0] is optional (v1 certificates leave it out); the key info follows serial,
    // signature, issuer, validity and subject.
    let skip = if fields.first()?.0 == [0xA0] { 6 } else { 5 };
    let (tag, spki) = fields.get(skip)?;
    (tag == &[0x30]).then(|| tlv(tag, spki))
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::ecdsa::signature::Verifier;
    use p256::ecdsa::VerifyingKey;
    use p256::pkcs8::DecodePublicKey;
    use rsa::pkcs1::EncodeRsaPrivateKey;
    use rsa::RsaPublicKey;

    fn card() -> PivCard {
        PivCard::new(&CardSpec::default()).unwrap()
    }

    fn sw(r: &[u8]) -> u16 {
        u16::from_be_bytes([r[r.len() - 2], r[r.len() - 1]])
    }

    /// Send an APDU and follow 61xx with GET RESPONSE, as a host does.
    fn exchange(card: &mut PivCard, apdu: &[u8]) -> (Vec<u8>, u16) {
        let mut r = card.transmit(apdu);
        let mut data = Vec::new();
        while sw(&r) & 0xFF00 == 0x6100 {
            data.extend_from_slice(&r[..r.len() - 2]);
            r = card.transmit(&[0x00, 0xC0, 0x00, 0x00, 0x00]);
        }
        data.extend_from_slice(&r[..r.len() - 2]);
        (data, sw(&r))
    }

    #[test]
    fn atr_checks_out() {
        let a = atr();
        assert_eq!(a[1] & 0x0F, 14, "historical bytes");
        assert_eq!(
            a[1..].iter().fold(0, |x, b| x ^ b),
            0,
            "TCK makes T0..TCK XOR to zero"
        );
    }

    #[test]
    fn selects_reads_and_signs() {
        let mut c = card();
        // Select by the truncated AID, as OpenSC does.
        let (apt, s) = exchange(
            &mut c,
            &[
                0x00, 0xA4, 0x04, 0x00, 0x05, 0xA0, 0x00, 0x00, 0x03, 0x08, 0x00,
            ],
        );
        assert_eq!((s, apt[0]), (SW_OK, 0x61));
        // The certificate is longer than one response: it comes in parts.
        let first = c.transmit(&[
            0x00, 0xCB, 0x3F, 0xFF, 0x05, 0x5C, 0x03, 0x5F, 0xC1, 0x05, 0x00,
        ]);
        assert_eq!(sw(&first) & 0xFF00, 0x6100);
        let (object, s) = exchange(
            &mut c,
            &[
                0x00, 0xCB, 0x3F, 0xFF, 0x05, 0x5C, 0x03, 0x5F, 0xC1, 0x05, 0x00,
            ],
        );
        assert_eq!(s, SW_OK);
        let outer = parse_tlvs(&object).unwrap();
        let inner = parse_tlvs(outer[0].1).unwrap();
        assert_eq!(inner[0].0, vec![0x70]);
        let cert = inner[0].1;
        let public = VerifyingKey::from_public_key_der(&certificate_spki(cert).unwrap()).unwrap();
        // The certificate verifies with its own key.
        let top = parse_tlvs(cert).unwrap();
        let parts = parse_tlvs(top[0].1).unwrap();
        let tbs = tlv(&parts[0].0, parts[0].1);
        let sig = Signature::from_der(&parts[2].1[1..]).unwrap();
        public.verify(&tbs, &sig).unwrap();

        // Signing needs the PIN.
        let digest = Sha256::digest(b"hello");
        let mut auth = vec![0x00, 0x87, ALG_P256, 0x9A];
        let template = tlv(
            &[0x7C],
            &[tlv(&[0x82], &[]), tlv(&[0x81], &digest)].concat(),
        );
        auth.push(template.len() as u8);
        auth.extend_from_slice(&template);
        auth.push(0x00);
        assert_eq!(exchange(&mut c, &auth).1, SW_SECURITY);
        let wrong = [&[0x00, 0x20, 0x00, 0x80, 0x08][..], &padded("654321")].concat();
        assert_eq!(exchange(&mut c, &wrong).1, 0x63C2);
        assert_eq!(
            exchange(&mut c, &[0x00, 0x20, 0x00, 0x80]).1,
            0x63C2,
            "tries left"
        );
        let right = [&[0x00, 0x20, 0x00, 0x80, 0x08][..], &padded("123456")].concat();
        assert_eq!(exchange(&mut c, &right).1, SW_OK);
        let (response, s) = exchange(&mut c, &auth);
        assert_eq!(s, SW_OK);
        let t = parse_tlvs(&response).unwrap();
        let r = parse_tlvs(t[0].1).unwrap();
        let sig = Signature::from_der(r[0].1).unwrap();
        public.verify(b"hello", &sig).unwrap();
        assert_eq!(c.view()["signatures"], 1);
        // A power cycle forgets the PIN.
        c.reset();
        assert_eq!(exchange(&mut c, &auth).1, SW_SECURITY);
    }

    #[test]
    fn pin_blocks_and_changes() {
        let mut c = card();
        let change = [
            &[0x00, 0x24, 0x00, 0x80, 0x10][..],
            &padded("123456"),
            &padded("24681357"),
        ]
        .concat();
        assert_eq!(exchange(&mut c, &change).1, SW_OK);
        let old = [&[0x00, 0x20, 0x00, 0x80, 0x08][..], &padded("123456")].concat();
        assert_eq!(exchange(&mut c, &old).1, 0x63C2);
        assert_eq!(exchange(&mut c, &old).1, 0x63C1);
        assert_eq!(exchange(&mut c, &old).1, SW_BLOCKED);
        let new = [&[0x00, 0x20, 0x00, 0x80, 0x08][..], &padded("24681357")].concat();
        assert_eq!(
            exchange(&mut c, &new).1,
            SW_BLOCKED,
            "blocked stays blocked"
        );
        assert_eq!(c.view()["pin"]["blocked"], true);
    }

    #[test]
    fn imports_a_matching_key_only() {
        let key = SigningKey::random(&mut OsRng);
        let cert = self_signed(&CardKey::P256(key.clone()), "imported", SystemTime::now());
        let sec1 = p256::SecretKey::from(&key).to_sec1_der().unwrap().to_vec();
        let spec = CardSpec {
            identity: Some((cert.clone(), sec1)),
            ..CardSpec::default()
        };
        assert!(PivCard::new(&spec).is_ok());
        let other = p256::SecretKey::random(&mut OsRng)
            .to_sec1_der()
            .unwrap()
            .to_vec();
        let spec = CardSpec {
            identity: Some((cert, other)),
            ..CardSpec::default()
        };
        assert!(PivCard::new(&spec).is_err());
    }

    /// Send `data` to INS 87 as a host does when it is longer than a short APDU carries:
    /// chained parts of at most 255 bytes, CLA 10 on all but the last (ISO 7816-4 §5.1.1.1).
    fn authenticate_chained(card: &mut PivCard, alg: u8, data: &[u8]) -> (Vec<u8>, u16) {
        let parts: Vec<&[u8]> = data.chunks(255).collect();
        for part in &parts[..parts.len() - 1] {
            let apdu = [&[0x10, 0x87, alg, 0x9A, part.len() as u8][..], part].concat();
            assert_eq!(card.transmit(&apdu), vec![0x90, 0x00]);
        }
        let last = parts[parts.len() - 1];
        exchange(
            card,
            &[
                &[0x00, 0x87, alg, 0x9A, last.len() as u8][..],
                last,
                &[0x00],
            ]
            .concat(),
        )
    }

    #[test]
    fn rsa_card_signs_what_windows_sends() {
        let mut c = PivCard::new(&CardSpec {
            algorithm: CardAlgorithm::Rsa2048,
            ..CardSpec::default()
        })
        .unwrap();
        assert_eq!(c.view()["certificate"]["algorithm"], "rsa2048");
        let (apt, _) = exchange(
            &mut c,
            &[
                0x00, 0xA4, 0x04, 0x00, 0x05, 0xA0, 0x00, 0x00, 0x03, 0x08, 0x00,
            ],
        );
        assert!(
            apt.windows(3).any(|w| w == [0x80, 0x01, ALG_RSA2048]),
            "the APT lists RSA 2048"
        );
        let (object, _) = exchange(
            &mut c,
            &[
                0x00, 0xCB, 0x3F, 0xFF, 0x05, 0x5C, 0x03, 0x5F, 0xC1, 0x05, 0x00,
            ],
        );
        let outer = parse_tlvs(&object).unwrap();
        let cert = parse_tlvs(outer[0].1).unwrap()[0].1.to_vec();
        let public = RsaPublicKey::from_public_key_der(&certificate_spki(&cert).unwrap()).unwrap();
        assert_eq!(public.size(), RSA_BYTES);
        // The certificate verifies with its own key, PKCS #1 v1.5 and SHA-256.
        let verifier = rsa::pkcs1v15::VerifyingKey::<Sha256>::new(public.clone());
        let top = parse_tlvs(&cert).unwrap();
        let parts = parse_tlvs(top[0].1).unwrap();
        let tbs = tlv(&parts[0].0, parts[0].1);
        let sig = rsa::pkcs1v15::Signature::try_from(&parts[2].1[1..]).unwrap();
        rsa::signature::Verifier::verify(&verifier, &tbs, &sig).unwrap();

        // The host pads (EMSA-PKCS1-v1_5, RFC 8017 §9.2: 00 01 FF..FF 00 DigestInfo) and the
        // card applies its private key: the result is the signature.
        let digest_info = [
            &[
                0x30, 0x31, 0x30, 0x0D, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02,
                0x01, 0x05, 0x00, 0x04, 0x20,
            ][..],
            &Sha256::digest(b"hello"),
        ]
        .concat();
        let block = [
            &[0x00, 0x01][..],
            &vec![0xFF; RSA_BYTES - 3 - digest_info.len()],
            &[0x00],
            &digest_info,
        ]
        .concat();
        let template = tlv(&[0x7C], &[tlv(&[0x82], &[]), tlv(&[0x81], &block)].concat());
        assert_eq!(
            authenticate_chained(&mut c, ALG_RSA2048, &template).1,
            SW_SECURITY
        );
        let right = [&[0x00, 0x20, 0x00, 0x80, 0x08][..], &padded("123456")].concat();
        assert_eq!(exchange(&mut c, &right).1, SW_OK);
        assert_eq!(
            authenticate_chained(&mut c, ALG_P256, &template).1,
            SW_WRONG_P1P2,
            "not this key's algorithm"
        );
        let (response, s) = authenticate_chained(&mut c, ALG_RSA2048, &template);
        assert_eq!(s, SW_OK);
        let t = parse_tlvs(&response).unwrap();
        let r = parse_tlvs(t[0].1).unwrap();
        assert_eq!(r[0].1.len(), RSA_BYTES);
        let sig = rsa::pkcs1v15::Signature::try_from(r[0].1).unwrap();
        rsa::signature::Verifier::verify(&verifier, b"hello", &sig).unwrap();
        // A block over the modulus is refused, not reduced.
        let over = tlv(
            &[0x7C],
            &[tlv(&[0x82], &[]), tlv(&[0x81], &[0xFF; RSA_BYTES])].concat(),
        );
        assert_eq!(
            authenticate_chained(&mut c, ALG_RSA2048, &over).1,
            SW_WRONG_DATA
        );
        assert_eq!(c.view()["signatures"], 1);
    }

    #[test]
    fn imports_an_rsa_key() {
        let key = CardKey::generate(CardAlgorithm::Rsa2048).unwrap();
        let cert = self_signed(&key, "imported", SystemTime::now());
        let CardKey::Rsa(rsa) = &key else {
            unreachable!()
        };
        let pkcs1 = rsa.to_pkcs1_der().unwrap().as_bytes().to_vec();
        let card = PivCard::new(&CardSpec {
            identity: Some((cert.clone(), pkcs1)),
            ..CardSpec::default()
        })
        .unwrap();
        assert_eq!(card.view()["certificate"]["algorithm"], "rsa2048");
        // A P-256 key with an RSA certificate does not match.
        let other = p256::SecretKey::random(&mut OsRng)
            .to_sec1_der()
            .unwrap()
            .to_vec();
        assert!(PivCard::new(&CardSpec {
            identity: Some((cert, other)),
            ..CardSpec::default()
        })
        .is_err());
    }
}
