//! A FIDO2 authenticator: the Client to Authenticator Protocol, CTAP 2.0 (FIDO Alliance
//! Proposed Standard, 2019-01-30; section numbers below are from it). This is the key's
//! logic, whatever carries its messages; [`crate::fido`] carries them over USB HID.
//!
//! What it does: makeCredential and getAssertion with ES256 (P-256) keys, discoverable
//! ("resident") credentials and server-side ones, PIN protocol 1, reset, and getInfo. Its
//! attestation is "packed" self-attestation, signed by the credential's own key: honest, as
//! no certificate vouches for it, and accepted wherever attestation "none" is (relying
//! parties' default). Credentials live in memory: unplugging the key forgets them.
//!
//! User presence (the touch) is the caller's: each operation that needs it calls a
//! [`Presence`] callback, which approves, denies, or reports the host gave up.

use ciborium::value::{Integer, Value};
use hmac::{Hmac, Mac};
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use rand_core::{OsRng, RngCore};
use serde_json::{json, Value as Json};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use web_time::{Duration, Instant};

// Status codes, §6.3.
pub const OK: u8 = 0x00;
pub const ERR_INVALID_COMMAND: u8 = 0x01;
pub const ERR_INVALID_PARAMETER: u8 = 0x02;
pub const ERR_INVALID_LENGTH: u8 = 0x03;
pub const ERR_CBOR_UNEXPECTED_TYPE: u8 = 0x11;
pub const ERR_INVALID_CBOR: u8 = 0x12;
pub const ERR_MISSING_PARAMETER: u8 = 0x14;
pub const ERR_CREDENTIAL_EXCLUDED: u8 = 0x19;
pub const ERR_UNSUPPORTED_ALGORITHM: u8 = 0x26;
pub const ERR_OPERATION_DENIED: u8 = 0x27;
pub const ERR_UNSUPPORTED_OPTION: u8 = 0x2B;
pub const ERR_INVALID_OPTION: u8 = 0x2C;
pub const ERR_KEEPALIVE_CANCEL: u8 = 0x2D;
pub const ERR_NO_CREDENTIALS: u8 = 0x2E;
pub const ERR_USER_ACTION_TIMEOUT: u8 = 0x2F;
pub const ERR_NOT_ALLOWED: u8 = 0x30;
pub const ERR_PIN_INVALID: u8 = 0x31;
pub const ERR_PIN_BLOCKED: u8 = 0x32;
pub const ERR_PIN_AUTH_INVALID: u8 = 0x33;
pub const ERR_PIN_AUTH_BLOCKED: u8 = 0x34;
pub const ERR_PIN_NOT_SET: u8 = 0x35;
pub const ERR_PIN_REQUIRED: u8 = 0x36;
pub const ERR_PIN_POLICY_VIOLATION: u8 = 0x37;
pub const ERR_REQUEST_TOO_LARGE: u8 = 0x39;

// Commands, §5.
const MAKE_CREDENTIAL: u8 = 0x01;
const GET_ASSERTION: u8 = 0x02;
const GET_INFO: u8 = 0x04;
const CLIENT_PIN: u8 = 0x06;
const RESET: u8 = 0x07;
const GET_NEXT_ASSERTION: u8 = 0x08;

/// COSE algorithm ES256 (ECDSA with P-256 and SHA-256), RFC 8152 table 5.
const ES256: i64 = -7;
/// COSE algorithm ECDH-ES + HKDF-256, the key agreement key's (§5.5.4).
const ECDH_ES_HKDF_256: i64 = -25;

// authenticatorData flags, WebAuthn §6.1.
const FLAG_UP: u8 = 0x01;
const FLAG_UV: u8 = 0x04;
const FLAG_AT: u8 = 0x40;

/// The largest message the key takes, advertised in getInfo.
pub const MAX_MSG_SIZE: usize = 1200;
/// PIN attempts before the PIN is blocked for good (§5.5.2.2).
const PIN_RETRIES: u8 = 8;
/// Wrong PINs in a row before the key wants a power cycle (§5.5.5).
const PIN_ATTEMPTS_PER_BOOT: u8 = 3;
/// A reset is honored only this soon after power-up (§5.6).
const RESET_WINDOW: Duration = Duration::from_secs(10);
/// Discoverable credentials the key holds; more is a full key (KEY_STORE_FULL).
const MAX_RESIDENT: usize = 100;
const LOG_LEN: usize = 50;

/// An identifier for this model of key, given in getInfo and every new credential. A fixed
/// one, so a relying party that keeps AAGUIDs can tell agent-hardware keys apart.
pub const AAGUID: [u8; 16] = *b"agent-hardware\x00\x01";

/// Ask for the user's touch: `Ok` once given, or the status to fail with (denied, timed out,
/// cancelled by the host). The JSON says what the request is, for whoever answers.
pub type Presence<'a> = &'a mut dyn FnMut(&Json) -> Result<(), u8>;

/// A credential the key made.
struct Credential {
    id: Vec<u8>,
    rp_id: String,
    rp_name: Option<String>,
    user_id: Vec<u8>,
    user_name: Option<String>,
    display_name: Option<String>,
    key: SigningKey,
    resident: bool,
    sign_count: u32,
}

/// What getNextAssertion still has to give (§5.3).
struct Pending {
    credentials: VecDeque<Vec<u8>>,
    client_data_hash: Vec<u8>,
    flags: u8,
}

pub struct Authenticator {
    credentials: Vec<Credential>,
    /// LEFT(SHA-256(PIN), 16), once a PIN is set.
    pin_hash: Option<[u8; 16]>,
    retries: u8,
    failures_this_boot: u8,
    /// PIN protocol 1's key agreement key and PIN token, both new at power-up (§5.5.2).
    key_agreement: p256::SecretKey,
    pin_token: [u8; 32],
    next: Option<Pending>,
    powered_up: Instant,
    log: VecDeque<Json>,
    requests: u64,
}

type Params = Vec<(Value, Value)>;
type Reply = Result<Value, u8>;

impl Authenticator {
    /// A key straight from the box, with `pin` already set if given.
    pub fn new(pin: Option<&str>) -> Self {
        let mut token = [0u8; 32];
        OsRng.fill_bytes(&mut token);
        Authenticator {
            credentials: Vec::new(),
            pin_hash: pin.map(pin_hash),
            retries: PIN_RETRIES,
            failures_this_boot: 0,
            key_agreement: p256::SecretKey::random(&mut OsRng),
            pin_token: token,
            next: None,
            powered_up: Instant::now(),
            log: VecDeque::new(),
            requests: 0,
        }
    }

    /// One CTAP2 message (command byte, then CBOR parameters) to its response (status byte,
    /// then CBOR).
    pub fn handle(&mut self, message: &[u8], presence: Presence) -> Vec<u8> {
        let Some((&command, params)) = message.split_first() else {
            return vec![ERR_INVALID_LENGTH];
        };
        self.requests += 1;
        let mut note = json!({ "command": command_name(command) });
        let reply = if message.len() > MAX_MSG_SIZE {
            Err(ERR_REQUEST_TOO_LARGE)
        } else {
            match command {
                GET_INFO => Ok(self.info()),
                GET_NEXT_ASSERTION => self.next_assertion(),
                MAKE_CREDENTIAL | GET_ASSERTION | CLIENT_PIN => {
                    decode(params).and_then(|p| match command {
                        MAKE_CREDENTIAL => self.make_credential(&p, presence, &mut note),
                        GET_ASSERTION => self.get_assertion(&p, presence, &mut note),
                        _ => self.client_pin(&p, &mut note),
                    })
                }
                RESET => self.reset(presence),
                _ => Err(ERR_INVALID_COMMAND),
            }
        };
        let mut out = Vec::new();
        match reply {
            Ok(Value::Null) => out.push(OK),
            Ok(v) => {
                out.push(OK);
                ciborium::into_writer(&v, &mut out).expect("writing to a Vec cannot fail");
            }
            Err(status) => out.push(status),
        }
        note["status"] = json!(status_name(out[0]));
        if self.log.len() >= LOG_LEN {
            self.log.pop_front();
        }
        self.log.push_back(note);
        out
    }

    /// What the agent sees in `get`: the credentials (no keys), the PIN's state, the requests.
    pub fn view(&self) -> Json {
        json!({
            "credentials": self.credentials.iter().map(|c| json!({
                "id": base64url(&c.id),
                "rp": c.rp_id,
                "rp_name": c.rp_name,
                "user": c.user_name,
                "display_name": c.display_name,
                "user_id": base64url(&c.user_id),
                "discoverable": c.resident,
                "sign_count": c.sign_count,
            })).collect::<Vec<_>>(),
            "pin_set": self.pin_hash.is_some(),
            "pin_retries": self.retries,
            "requests": self.requests,
            "recent": self.log,
        })
    }

    fn info(&self) -> Value {
        // Option keys in CTAP's canonical order: shorter first, then bytewise (§6).
        let options = vec![
            (text("rk"), Value::Bool(true)),
            (text("up"), Value::Bool(true)),
            (text("plat"), Value::Bool(false)),
            (text("clientPin"), Value::Bool(self.pin_hash.is_some())),
        ];
        Value::Map(vec![
            (int(1), Value::Array(vec![text("FIDO_2_0")])),
            (int(3), Value::Bytes(AAGUID.to_vec())),
            (int(4), Value::Map(options)),
            (int(5), int(MAX_MSG_SIZE as i64)),
            (int(6), Value::Array(vec![int(1)])),
        ])
    }

    /// authenticatorMakeCredential (§5.1).
    fn make_credential(&mut self, p: &Params, presence: Presence, note: &mut Json) -> Reply {
        let client_data_hash = bytes(need(p, 1)?)?.to_vec();
        let rp = need(p, 2)?;
        let rp_id = text_of(field(rp, "id").ok_or(ERR_MISSING_PARAMETER)?)?.to_string();
        let rp_name = field(rp, "name")
            .and_then(|v| v.as_text())
            .map(str::to_string);
        let user = need(p, 3)?;
        let user_id = bytes(field(user, "id").ok_or(ERR_MISSING_PARAMETER)?)?.to_vec();
        let user_name = field(user, "name")
            .and_then(|v| v.as_text())
            .map(str::to_string);
        let display_name = field(user, "displayName")
            .and_then(|v| v.as_text())
            .map(str::to_string);
        note["rp"] = json!(rp_id);
        note["user"] = json!(user_name);
        let algorithms = need(p, 4)?.as_array().ok_or(ERR_CBOR_UNEXPECTED_TYPE)?;
        let es256 = algorithms.iter().any(|a| {
            field(a, "alg").and_then(as_i64) == Some(ES256)
                && field(a, "type").and_then(|t| t.as_text()) == Some("public-key")
        });
        if !es256 {
            return Err(ERR_UNSUPPORTED_ALGORITHM);
        }
        let options = get(p, 7);
        let rk = option(options, "rk")?.unwrap_or(false);
        if option(options, "up")? == Some(false) {
            return Err(ERR_INVALID_OPTION);
        }
        let uv = self.verify_pin(
            get(p, 8),
            get(p, 9),
            &client_data_hash,
            options,
            presence,
            note,
        )?;
        let asked = json!({ "command": "make_credential", "rp": rp_id, "user": user_name });

        if let Some(exclude) = get(p, 5) {
            let exclude = exclude.as_array().ok_or(ERR_CBOR_UNEXPECTED_TYPE)?;
            let known = exclude
                .iter()
                .filter_map(|d| field(d, "id")?.as_bytes())
                .any(|id| self.find(id, &rp_id).is_some());
            if known {
                // The touch comes first, so a page cannot learn silently that the key is
                // already registered (§5.1 step 3).
                presence(&asked)?;
                return Err(ERR_CREDENTIAL_EXCLUDED);
            }
        }
        presence(&asked)?;

        if rk {
            // A new discoverable credential replaces the one for the same account (§5.1
            // step 4 of WebAuthn's authenticatorMakeCredential).
            self.credentials
                .retain(|c| !(c.resident && c.rp_id == rp_id && c.user_id == user_id));
            if self.credentials.iter().filter(|c| c.resident).count() >= MAX_RESIDENT {
                return Err(0x28); // CTAP2_ERR_KEY_STORE_FULL
            }
        }
        let mut id = vec![0u8; 32];
        OsRng.fill_bytes(&mut id);
        let key = SigningKey::random(&mut OsRng);
        let mut auth_data = rp_id_hash(&rp_id).to_vec();
        auth_data.push(FLAG_UP | if uv { FLAG_UV } else { 0 } | FLAG_AT);
        auth_data.extend_from_slice(&0u32.to_be_bytes());
        auth_data.extend_from_slice(&AAGUID);
        auth_data.extend_from_slice(&(id.len() as u16).to_be_bytes());
        auth_data.extend_from_slice(&id);
        ciborium::into_writer(&cose_key(&key, ES256), &mut auth_data)
            .expect("writing to a Vec cannot fail");
        // Packed self-attestation: the credential's key signs authData || clientDataHash
        // (WebAuthn §8.2).
        let signature = sign(&key, &auth_data, &client_data_hash);
        self.credentials.push(Credential {
            id: id.clone(),
            rp_id,
            rp_name,
            user_id,
            user_name,
            display_name,
            key,
            resident: rk,
            sign_count: 0,
        });
        note["credential"] = json!(base64url(&id));
        Ok(Value::Map(vec![
            (int(1), text("packed")),
            (int(2), Value::Bytes(auth_data)),
            (
                int(3),
                Value::Map(vec![
                    (text("alg"), int(ES256)),
                    (text("sig"), Value::Bytes(signature)),
                ]),
            ),
        ]))
    }

    /// authenticatorGetAssertion (§5.2).
    fn get_assertion(&mut self, p: &Params, presence: Presence, note: &mut Json) -> Reply {
        let rp_id = text_of(need(p, 1)?)?.to_string();
        let client_data_hash = bytes(need(p, 2)?)?.to_vec();
        note["rp"] = json!(rp_id);
        let options = get(p, 5);
        if option(options, "rk")?.is_some() {
            return Err(ERR_INVALID_OPTION);
        }
        let up = option(options, "up")?.unwrap_or(true);
        let uv = self.verify_pin(
            get(p, 6),
            get(p, 7),
            &client_data_hash,
            options,
            presence,
            note,
        )?;

        // The credentials that may answer: those the relying party listed, or else every
        // discoverable one for it, newest first.
        let ids: Vec<Vec<u8>> = match get(p, 3) {
            Some(list) => {
                let list = list.as_array().ok_or(ERR_CBOR_UNEXPECTED_TYPE)?;
                list.iter()
                    .filter_map(|d| field(d, "id")?.as_bytes())
                    .filter(|id| self.find(id, &rp_id).is_some())
                    .take(1)
                    .cloned()
                    .collect()
            }
            None => self
                .credentials
                .iter()
                .rev()
                .filter(|c| c.resident && c.rp_id == rp_id)
                .map(|c| c.id.clone())
                .collect(),
        };
        if ids.is_empty() {
            return Err(ERR_NO_CREDENTIALS);
        }
        if up {
            let user = self
                .find(&ids[0], &rp_id)
                .and_then(|i| self.credentials[i].user_name.clone());
            presence(&json!({ "command": "get_assertion", "rp": rp_id, "user": user }))?;
        }
        let flags = if up { FLAG_UP } else { 0 } | if uv { FLAG_UV } else { 0 };
        let count = ids.len();
        let mut queue: VecDeque<Vec<u8>> = ids.into();
        let first = queue.pop_front().expect("not empty");
        let mut reply = self.assertion(&first, &client_data_hash, flags, note)?;
        if count > 1 {
            if let Value::Map(m) = &mut reply {
                m.push((int(5), int(count as i64)));
            }
            self.next = Some(Pending {
                credentials: queue,
                client_data_hash,
                flags,
            });
        } else {
            self.next = None;
        }
        Ok(reply)
    }

    /// authenticatorGetNextAssertion (§5.3): the next of the accounts a getAssertion found.
    fn next_assertion(&mut self) -> Reply {
        let pending = self.next.as_mut().ok_or(ERR_NOT_ALLOWED)?;
        let id = pending.credentials.pop_front().ok_or(ERR_NOT_ALLOWED)?;
        let (hash, flags) = (pending.client_data_hash.clone(), pending.flags);
        if pending.credentials.is_empty() {
            self.next = None;
        }
        self.assertion(&id, &hash, flags, &mut json!({}))
    }

    fn assertion(
        &mut self,
        id: &[u8],
        client_data_hash: &[u8],
        flags: u8,
        note: &mut Json,
    ) -> Reply {
        let c = self
            .credentials
            .iter_mut()
            .find(|c| c.id == id)
            .ok_or(ERR_NO_CREDENTIALS)?;
        c.sign_count += 1;
        let mut auth_data = rp_id_hash(&c.rp_id).to_vec();
        auth_data.push(flags);
        auth_data.extend_from_slice(&c.sign_count.to_be_bytes());
        let signature = sign(&c.key, &auth_data, client_data_hash);
        note["user"] = json!(c.user_name);
        note["credential"] = json!(base64url(&c.id));
        let mut reply = vec![
            (
                int(1),
                Value::Map(vec![
                    (text("id"), Value::Bytes(c.id.clone())),
                    (text("type"), text("public-key")),
                ]),
            ),
            (int(2), Value::Bytes(auth_data)),
            (int(3), Value::Bytes(signature)),
        ];
        if c.resident {
            // Who the account is: its handle always, its names only after user verification
            // (§5.2, "user").
            let mut user = vec![(text("id"), Value::Bytes(c.user_id.clone()))];
            if flags & FLAG_UV != 0 {
                if let Some(n) = &c.user_name {
                    user.push((text("name"), text(n)));
                }
                if let Some(n) = &c.display_name {
                    user.push((text("displayName"), text(n)));
                }
            }
            reply.push((int(4), Value::Map(user)));
        }
        Ok(Value::Map(reply))
    }

    /// Check a request's pinAuth; `true` when it proves the PIN (user verification).
    fn verify_pin(
        &mut self,
        pin_auth: Option<&Value>,
        protocol: Option<&Value>,
        client_data_hash: &[u8],
        options: Option<&Value>,
        presence: Presence,
        note: &Json,
    ) -> Result<bool, u8> {
        let Some(pin_auth) = pin_auth else {
            // No built-in user verification (no fingerprint reader): only a PIN gives UV.
            if option(options, "uv")? == Some(true) {
                return Err(ERR_UNSUPPORTED_OPTION);
            }
            // A key with a PIN makes credentials only for a host that knows it (§5.1 step 6).
            if self.pin_hash.is_some() && note["command"] == "make_credential" {
                return Err(ERR_PIN_REQUIRED);
            }
            return Ok(false);
        };
        let pin_auth = bytes(pin_auth)?;
        if pin_auth.is_empty() {
            // A zero-length pinAuth asks the user to pick this key (browsers send it to each
            // key when several are plugged in): touch, then say whether a PIN is set (§5.1
            // step 2).
            presence(&json!({ "command": "select", "rp": note["rp"] }))?;
            return Err(if self.pin_hash.is_some() {
                ERR_PIN_INVALID
            } else {
                ERR_PIN_NOT_SET
            });
        }
        if protocol.and_then(as_i64) != Some(1) {
            return Err(ERR_PIN_AUTH_INVALID);
        }
        if self.pin_hash.is_none() {
            return Err(ERR_PIN_NOT_SET);
        }
        let expected = hmac16(&self.pin_token, &[client_data_hash]);
        if pin_auth != expected {
            return Err(ERR_PIN_AUTH_INVALID);
        }
        Ok(true)
    }

    /// authenticatorClientPIN, protocol 1 (§5.5).
    fn client_pin(&mut self, p: &Params, note: &mut Json) -> Reply {
        if as_i64(need(p, 1)?) != Some(1) {
            return Err(ERR_INVALID_PARAMETER);
        }
        let sub = as_i64(need(p, 2)?).ok_or(ERR_CBOR_UNEXPECTED_TYPE)?;
        note["subcommand"] = json!(match sub {
            1 => "get_retries",
            2 => "get_key_agreement",
            3 => "set_pin",
            4 => "change_pin",
            5 => "get_pin_token",
            _ => "unknown",
        });
        match sub {
            1 => Ok(Value::Map(vec![(int(3), int(self.retries as i64))])),
            2 => {
                let key = SigningKey::from(&self.key_agreement);
                Ok(Value::Map(vec![(int(1), cose_key(&key, ECDH_ES_HKDF_256))]))
            }
            3 => {
                if self.pin_hash.is_some() {
                    return Err(ERR_PIN_AUTH_INVALID);
                }
                let shared = self.shared_secret(need(p, 3)?)?;
                let new_pin_enc = bytes(need(p, 5)?)?;
                if bytes(need(p, 4)?)? != hmac16(&shared, &[new_pin_enc]) {
                    return Err(ERR_PIN_AUTH_INVALID);
                }
                self.pin_hash = Some(pin_hash(&decrypt_pin(&shared, new_pin_enc)?));
                self.retries = PIN_RETRIES;
                Ok(Value::Null)
            }
            4 => {
                let shared = self.shared_secret(need(p, 3)?)?;
                let new_pin_enc = bytes(need(p, 5)?)?;
                let pin_hash_enc = bytes(need(p, 6)?)?;
                if bytes(need(p, 4)?)? != hmac16(&shared, &[new_pin_enc, pin_hash_enc]) {
                    return Err(ERR_PIN_AUTH_INVALID);
                }
                self.check_pin(&shared, pin_hash_enc)?;
                self.pin_hash = Some(pin_hash(&decrypt_pin(&shared, new_pin_enc)?));
                Ok(Value::Null)
            }
            5 => {
                let shared = self.shared_secret(need(p, 3)?)?;
                self.check_pin(&shared, bytes(need(p, 6)?)?)?;
                let mut token = self.pin_token;
                aes_cbc(&shared, &mut token, true);
                Ok(Value::Map(vec![(int(2), Value::Bytes(token.to_vec()))]))
            }
            _ => Err(ERR_INVALID_PARAMETER),
        }
    }

    /// Compare the host's encrypted PIN hash with the PIN, counting the attempt (§5.5.5).
    fn check_pin(&mut self, shared: &[u8; 32], pin_hash_enc: &[u8]) -> Result<(), u8> {
        let stored = self.pin_hash.ok_or(ERR_PIN_NOT_SET)?;
        if self.retries == 0 {
            return Err(ERR_PIN_BLOCKED);
        }
        if self.failures_this_boot >= PIN_ATTEMPTS_PER_BOOT {
            return Err(ERR_PIN_AUTH_BLOCKED);
        }
        let mut given: [u8; 16] = pin_hash_enc.try_into().map_err(|_| ERR_INVALID_LENGTH)?;
        aes_cbc(shared, &mut given, false);
        self.retries -= 1;
        if given != stored {
            // A wrong PIN also replaces the key agreement key, so the host starts again.
            self.key_agreement = p256::SecretKey::random(&mut OsRng);
            self.failures_this_boot += 1;
            return Err(if self.retries == 0 {
                ERR_PIN_BLOCKED
            } else if self.failures_this_boot >= PIN_ATTEMPTS_PER_BOOT {
                ERR_PIN_AUTH_BLOCKED
            } else {
                ERR_PIN_INVALID
            });
        }
        self.retries = PIN_RETRIES;
        self.failures_this_boot = 0;
        Ok(())
    }

    /// PIN protocol 1's shared secret: SHA-256 of the ECDH x coordinate with the host's
    /// key agreement key (§5.5.4).
    fn shared_secret(&self, host_key: &Value) -> Result<[u8; 32], u8> {
        let x = field_int(host_key, -2)
            .and_then(|v| v.as_bytes())
            .ok_or(ERR_MISSING_PARAMETER)?;
        let y = field_int(host_key, -3)
            .and_then(|v| v.as_bytes())
            .ok_or(ERR_MISSING_PARAMETER)?;
        let mut sec1 = vec![0x04];
        sec1.extend_from_slice(x);
        sec1.extend_from_slice(y);
        let public = p256::PublicKey::from_sec1_bytes(&sec1).map_err(|_| ERR_INVALID_PARAMETER)?;
        let shared =
            p256::ecdh::diffie_hellman(self.key_agreement.to_nonzero_scalar(), public.as_affine());
        Ok(Sha256::digest(shared.raw_secret_bytes()).into())
    }

    /// authenticatorReset (§5.6): everything goes, if asked within 10 s of power-up and touched.
    fn reset(&mut self, presence: Presence) -> Reply {
        if self.powered_up.elapsed() > RESET_WINDOW {
            return Err(ERR_NOT_ALLOWED);
        }
        presence(&json!({ "command": "reset" }))?;
        let powered_up = self.powered_up;
        let (log, requests) = (std::mem::take(&mut self.log), self.requests);
        *self = Authenticator::new(None);
        self.powered_up = powered_up;
        self.log = log;
        self.requests = requests;
        Ok(Value::Null)
    }

    fn find(&self, id: &[u8], rp_id: &str) -> Option<usize> {
        self.credentials
            .iter()
            .position(|c| c.id == id && c.rp_id == rp_id)
    }
}

fn command_name(command: u8) -> &'static str {
    match command {
        MAKE_CREDENTIAL => "make_credential",
        GET_ASSERTION => "get_assertion",
        GET_INFO => "get_info",
        CLIENT_PIN => "client_pin",
        RESET => "reset",
        GET_NEXT_ASSERTION => "get_next_assertion",
        _ => "unknown",
    }
}

/// A status as the spec names it, for the request log.
pub fn status_name(status: u8) -> &'static str {
    match status {
        OK => "ok",
        ERR_INVALID_COMMAND => "invalid_command",
        ERR_INVALID_PARAMETER => "invalid_parameter",
        ERR_INVALID_LENGTH => "invalid_length",
        ERR_CBOR_UNEXPECTED_TYPE => "cbor_unexpected_type",
        ERR_INVALID_CBOR => "invalid_cbor",
        ERR_MISSING_PARAMETER => "missing_parameter",
        ERR_CREDENTIAL_EXCLUDED => "credential_excluded",
        ERR_UNSUPPORTED_ALGORITHM => "unsupported_algorithm",
        ERR_OPERATION_DENIED => "operation_denied",
        0x28 => "key_store_full",
        ERR_UNSUPPORTED_OPTION => "unsupported_option",
        ERR_INVALID_OPTION => "invalid_option",
        ERR_KEEPALIVE_CANCEL => "keepalive_cancel",
        ERR_NO_CREDENTIALS => "no_credentials",
        ERR_USER_ACTION_TIMEOUT => "user_action_timeout",
        ERR_NOT_ALLOWED => "not_allowed",
        ERR_PIN_INVALID => "pin_invalid",
        ERR_PIN_BLOCKED => "pin_blocked",
        ERR_PIN_AUTH_INVALID => "pin_auth_invalid",
        ERR_PIN_AUTH_BLOCKED => "pin_auth_blocked",
        ERR_PIN_NOT_SET => "pin_not_set",
        ERR_PIN_REQUIRED => "pin_required",
        ERR_PIN_POLICY_VIOLATION => "pin_policy_violation",
        ERR_REQUEST_TOO_LARGE => "request_too_large",
        _ => "other",
    }
}

fn decode(params: &[u8]) -> Result<Params, u8> {
    match ciborium::from_reader::<Value, _>(params) {
        Ok(Value::Map(m)) => Ok(m),
        Ok(_) => Err(ERR_CBOR_UNEXPECTED_TYPE),
        Err(_) => Err(ERR_INVALID_CBOR),
    }
}

fn int(v: i64) -> Value {
    Value::Integer(Integer::from(v))
}

fn text(s: &str) -> Value {
    Value::Text(s.to_string())
}

fn as_i64(v: &Value) -> Option<i64> {
    v.as_integer()
        .and_then(|i| i64::try_from(i128::from(i)).ok())
}

fn get(p: &Params, key: i64) -> Option<&Value> {
    p.iter()
        .find(|(k, _)| as_i64(k) == Some(key))
        .map(|(_, v)| v)
}

fn need(p: &Params, key: i64) -> Result<&Value, u8> {
    get(p, key).ok_or(ERR_MISSING_PARAMETER)
}

fn bytes(v: &Value) -> Result<&[u8], u8> {
    v.as_bytes()
        .map(Vec::as_slice)
        .ok_or(ERR_CBOR_UNEXPECTED_TYPE)
}

fn text_of(v: &Value) -> Result<&str, u8> {
    v.as_text().ok_or(ERR_CBOR_UNEXPECTED_TYPE)
}

/// A text-keyed field of a CBOR map (rp, user, a credential descriptor).
fn field<'a>(map: &'a Value, name: &str) -> Option<&'a Value> {
    map.as_map()?
        .iter()
        .find(|(k, _)| k.as_text() == Some(name))
        .map(|(_, v)| v)
}

/// An integer-keyed field of a CBOR map (a COSE key).
fn field_int(map: &Value, key: i64) -> Option<&Value> {
    map.as_map()?
        .iter()
        .find(|(k, _)| as_i64(k) == Some(key))
        .map(|(_, v)| v)
}

/// A boolean in the options map; absent is `None`.
fn option(options: Option<&Value>, name: &str) -> Result<Option<bool>, u8> {
    match options.and_then(|o| field(o, name)) {
        None => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(ERR_CBOR_UNEXPECTED_TYPE),
    }
}

fn rp_id_hash(rp_id: &str) -> [u8; 32] {
    Sha256::digest(rp_id.as_bytes()).into()
}

fn pin_hash(pin: impl AsRef<[u8]>) -> [u8; 16] {
    Sha256::digest(pin.as_ref())[..16]
        .try_into()
        .expect("16 of 32 bytes")
}

/// LEFT(HMAC-SHA-256(key, parts...), 16): PIN protocol 1's pinAuth.
fn hmac16(key: &[u8], parts: &[&[u8]]) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC takes any key length");
    for part in parts {
        mac.update(part);
    }
    mac.finalize().into_bytes()[..16].to_vec()
}

/// AES-256-CBC with a zero IV and no padding, in place: PIN protocol 1's cipher.
fn aes_cbc(key: &[u8; 32], data: &mut [u8], encrypt: bool) {
    use cbc::cipher::block_padding::NoPadding;
    use cbc::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit};
    let iv = [0u8; 16];
    let len = data.len();
    if encrypt {
        cbc::Encryptor::<aes::Aes256>::new(key.into(), &iv.into())
            .encrypt_padded_mut::<NoPadding>(data, len)
            .expect("whole blocks");
    } else {
        cbc::Decryptor::<aes::Aes256>::new(key.into(), &iv.into())
            .decrypt_padded_mut::<NoPadding>(data)
            .expect("whole blocks");
    }
}

/// The new PIN from newPinEnc: at least 64 bytes, the PIN padded with zeros, at least 4
/// characters (§5.5.5).
fn decrypt_pin(shared: &[u8; 32], enc: &[u8]) -> Result<Vec<u8>, u8> {
    if enc.len() < 64 || enc.len() % 16 != 0 {
        return Err(ERR_PIN_POLICY_VIOLATION);
    }
    let mut pin = enc.to_vec();
    aes_cbc(shared, &mut pin, false);
    let len = pin.iter().position(|&b| b == 0).unwrap_or(pin.len());
    pin.truncate(len);
    if pin.len() < 4 || std::str::from_utf8(&pin).map_or(true, |s| s.chars().count() < 4) {
        return Err(ERR_PIN_POLICY_VIOLATION);
    }
    Ok(pin)
}

/// A P-256 public key as a COSE_Key (RFC 8152 §13.1.1), keys in canonical order: kty, alg,
/// crv, x, y.
fn cose_key(key: &SigningKey, alg: i64) -> Value {
    let point = key.verifying_key().to_encoded_point(false);
    Value::Map(vec![
        (int(1), int(2)),
        (int(3), int(alg)),
        (int(-1), int(1)),
        (
            int(-2),
            Value::Bytes(point.x().expect("uncompressed").to_vec()),
        ),
        (
            int(-3),
            Value::Bytes(point.y().expect("uncompressed").to_vec()),
        ),
    ])
}

/// An ES256 signature over authData || clientDataHash, DER-encoded as WebAuthn wants.
fn sign(key: &SigningKey, auth_data: &[u8], client_data_hash: &[u8]) -> Vec<u8> {
    let mut message = auth_data.to_vec();
    message.extend_from_slice(client_data_hash);
    let signature: Signature = key.sign(&message);
    signature.to_der().as_bytes().to_vec()
}

/// Base64url without padding, as WebAuthn writes credential ids.
pub fn base64url(data: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, &b)| n | (b as u32) << (16 - 8 * i));
        for i in 0..chunk.len() + 1 {
            out.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::ecdsa::signature::Verifier;
    use p256::ecdsa::VerifyingKey;

    fn approve(_: &Json) -> Result<(), u8> {
        Ok(())
    }

    fn call(a: &mut Authenticator, command: u8, params: Value) -> (u8, Value) {
        call_with(a, command, params, &mut approve)
    }

    fn call_with(
        a: &mut Authenticator,
        command: u8,
        params: Value,
        presence: Presence,
    ) -> (u8, Value) {
        let mut message = vec![command];
        if params != Value::Null {
            ciborium::into_writer(&params, &mut message).unwrap();
        }
        let out = a.handle(&message, presence);
        let body = if out.len() > 1 {
            ciborium::from_reader(&out[1..]).unwrap()
        } else {
            Value::Null
        };
        (out[0], body)
    }

    fn map(entries: Vec<(i64, Value)>) -> Value {
        Value::Map(entries.into_iter().map(|(k, v)| (int(k), v)).collect())
    }

    fn tmap(entries: Vec<(&str, Value)>) -> Value {
        Value::Map(entries.into_iter().map(|(k, v)| (text(k), v)).collect())
    }

    fn make(rp: &str, user: &str, rk: bool, extra: Vec<(i64, Value)>) -> Value {
        let mut e = vec![
            (1, Value::Bytes(vec![7; 32])),
            (2, tmap(vec![("id", text(rp)), ("name", text("Example"))])),
            (
                3,
                tmap(vec![
                    ("id", Value::Bytes(user.as_bytes().to_vec())),
                    ("name", text(user)),
                    ("displayName", text("A User")),
                ]),
            ),
            (
                4,
                Value::Array(vec![tmap(vec![
                    ("alg", int(-7)),
                    ("type", text("public-key")),
                ])]),
            ),
            (7, tmap(vec![("rk", Value::Bool(rk))])),
        ];
        // Extra entries replace the defaults.
        e.retain(|(k, _)| !extra.iter().any(|(x, _)| x == k));
        e.extend(extra);
        e.sort_by_key(|(k, _)| *k);
        map(e)
    }

    fn at(v: &Value, key: i64) -> &Value {
        field_int(v, key).unwrap_or_else(|| panic!("no {key} in {v:?}"))
    }

    /// The credential id and public key from makeCredential's authData (WebAuthn §6.5.1).
    fn attested(auth_data: &[u8]) -> (Vec<u8>, VerifyingKey) {
        assert_eq!(&auth_data[37..53], &AAGUID);
        let len = u16::from_be_bytes([auth_data[53], auth_data[54]]) as usize;
        let id = auth_data[55..55 + len].to_vec();
        let cose: Value = ciborium::from_reader(&auth_data[55 + len..]).unwrap();
        let mut sec1 = vec![4];
        sec1.extend_from_slice(at(&cose, -2).as_bytes().unwrap());
        sec1.extend_from_slice(at(&cose, -3).as_bytes().unwrap());
        (id, VerifyingKey::from_sec1_bytes(&sec1).unwrap())
    }

    fn verify(key: &VerifyingKey, auth_data: &[u8], hash: &[u8], sig: &[u8]) {
        let mut m = auth_data.to_vec();
        m.extend_from_slice(hash);
        key.verify(&m, &Signature::from_der(sig).unwrap())
            .expect("signature verifies");
    }

    #[test]
    fn info() {
        let mut a = Authenticator::new(None);
        let (status, info) = call(&mut a, GET_INFO, Value::Null);
        assert_eq!(status, OK);
        assert_eq!(at(&info, 1).as_array().unwrap()[0], text("FIDO_2_0"));
        assert_eq!(field(at(&info, 4), "clientPin"), Some(&Value::Bool(false)));
        // Canonical CBOR: the encoding is the same however it is decoded and written again.
        let mut out = Vec::new();
        ciborium::into_writer(&info, &mut out).unwrap();
        assert_eq!(a.handle(&[GET_INFO], &mut approve)[1..], out[..]);
    }

    #[test]
    fn register_and_sign_in() {
        let mut a = Authenticator::new(None);
        let (status, made) = call(
            &mut a,
            MAKE_CREDENTIAL,
            make("example.com", "alice", false, vec![]),
        );
        assert_eq!(status, OK);
        assert_eq!(at(&made, 1), &text("packed"));
        let auth_data = at(&made, 2).as_bytes().unwrap();
        assert_eq!(&auth_data[..32], &rp_id_hash("example.com"));
        assert_eq!(auth_data[32], FLAG_UP | FLAG_AT);
        let (id, key) = attested(auth_data);
        verify(
            &key,
            auth_data,
            &[7; 32],
            field(at(&made, 3), "sig").unwrap().as_bytes().unwrap(),
        );

        // Sign in with the credential the site listed: a fresh counter, a valid signature.
        let allow = Value::Array(vec![tmap(vec![
            ("id", Value::Bytes(id.clone())),
            ("type", text("public-key")),
        ])]);
        let request = map(vec![
            (1, text("example.com")),
            (2, Value::Bytes(vec![9; 32])),
            (3, allow.clone()),
        ]);
        let (status, got) = call(&mut a, GET_ASSERTION, request.clone());
        assert_eq!(status, OK);
        let auth_data = at(&got, 2).as_bytes().unwrap();
        assert_eq!(
            (auth_data[32], &auth_data[33..37]),
            (FLAG_UP, &[0, 0, 0, 1][..])
        );
        verify(&key, auth_data, &[9; 32], at(&got, 3).as_bytes().unwrap());
        assert!(
            field_int(&got, 4).is_none(),
            "no user for a server-side credential"
        );

        // Another site cannot use it, nor can a silent check: up=false gives no UP flag.
        let (status, _) = call(
            &mut a,
            GET_ASSERTION,
            map(vec![
                (1, text("evil.com")),
                (2, Value::Bytes(vec![9; 32])),
                (3, allow.clone()),
            ]),
        );
        assert_eq!(status, ERR_NO_CREDENTIALS);
        let silent = map(vec![
            (1, text("example.com")),
            (2, Value::Bytes(vec![9; 32])),
            (3, allow),
            (5, tmap(vec![("up", Value::Bool(false))])),
        ]);
        assert_eq!(
            at(&call(&mut a, GET_ASSERTION, silent).1, 2)
                .as_bytes()
                .unwrap()[32],
            0
        );

        // Excluded: already registered, said after the touch.
        let exclude = Value::Array(vec![tmap(vec![
            ("id", Value::Bytes(id)),
            ("type", text("public-key")),
        ])]);
        let mut touched = 0;
        let (status, _) = call_with(
            &mut a,
            MAKE_CREDENTIAL,
            make("example.com", "alice", false, vec![(5, exclude)]),
            &mut |_| {
                touched += 1;
                Ok(())
            },
        );
        assert_eq!((status, touched), (ERR_CREDENTIAL_EXCLUDED, 1));
    }

    #[test]
    fn discoverable_credentials() {
        let mut a = Authenticator::new(None);
        for user in ["alice", "bob"] {
            assert_eq!(
                call(
                    &mut a,
                    MAKE_CREDENTIAL,
                    make("example.com", user, true, vec![])
                )
                .0,
                OK
            );
        }
        // Re-registering alice replaces her credential.
        assert_eq!(
            call(
                &mut a,
                MAKE_CREDENTIAL,
                make("example.com", "alice", true, vec![])
            )
            .0,
            OK
        );
        assert_eq!(a.credentials.len(), 2);

        let (status, got) = call(
            &mut a,
            GET_ASSERTION,
            map(vec![
                (1, text("example.com")),
                (2, Value::Bytes(vec![1; 32])),
            ]),
        );
        assert_eq!(status, OK);
        assert_eq!(at(&got, 5), &int(2));
        assert_eq!(
            field(at(&got, 4), "id").unwrap().as_bytes().unwrap(),
            b"alice",
            "newest first"
        );
        assert!(
            field(at(&got, 4), "name").is_none(),
            "names only after user verification"
        );
        let (status, next) = call(&mut a, GET_NEXT_ASSERTION, Value::Null);
        assert_eq!(status, OK);
        assert_eq!(
            field(at(&next, 4), "id").unwrap().as_bytes().unwrap(),
            b"bob"
        );
        assert_eq!(
            call(&mut a, GET_NEXT_ASSERTION, Value::Null).0,
            ERR_NOT_ALLOWED
        );

        let denied = call_with(
            &mut a,
            GET_ASSERTION,
            map(vec![
                (1, text("example.com")),
                (2, Value::Bytes(vec![1; 32])),
            ]),
            &mut |_| Err(ERR_OPERATION_DENIED),
        );
        assert_eq!(denied.0, ERR_OPERATION_DENIED);
        assert_eq!(
            a.view()["recent"].as_array().unwrap().last().unwrap()["status"],
            "operation_denied"
        );
    }

    /// The host's half of PIN protocol 1: its own key agreement key and the shared secret.
    fn host_secret(a: &mut Authenticator) -> (Value, [u8; 32]) {
        let (_, reply) = call(a, CLIENT_PIN, map(vec![(1, int(1)), (2, int(2))]));
        let theirs = at(&reply, 1);
        let mut sec1 = vec![4];
        sec1.extend_from_slice(at(theirs, -2).as_bytes().unwrap());
        sec1.extend_from_slice(at(theirs, -3).as_bytes().unwrap());
        let public = p256::PublicKey::from_sec1_bytes(&sec1).unwrap();
        let mine = p256::SecretKey::random(&mut OsRng);
        let shared = p256::ecdh::diffie_hellman(mine.to_nonzero_scalar(), public.as_affine());
        (
            cose_key(&SigningKey::from(&mine), ECDH_ES_HKDF_256),
            Sha256::digest(shared.raw_secret_bytes()).into(),
        )
    }

    fn pin_token(a: &mut Authenticator, pin: &str) -> Result<Vec<u8>, u8> {
        let (key, shared) = host_secret(a);
        let mut hash = pin_hash(pin);
        aes_cbc(&shared, &mut hash, true);
        let (status, reply) = call(
            a,
            CLIENT_PIN,
            map(vec![
                (1, int(1)),
                (2, int(5)),
                (3, key),
                (6, Value::Bytes(hash.to_vec())),
            ]),
        );
        if status != OK {
            return Err(status);
        }
        let mut token = at(&reply, 2).as_bytes().unwrap().clone();
        aes_cbc(&shared, &mut token, false);
        Ok(token)
    }

    #[test]
    fn pin() {
        let mut a = Authenticator::new(None);
        // Set a PIN as a host does: encrypted, padded to 64 bytes, authenticated.
        let (key, shared) = host_secret(&mut a);
        let mut new_pin = b"1234".to_vec();
        new_pin.resize(64, 0);
        aes_cbc(&shared, &mut new_pin, true);
        let auth = hmac16(&shared, &[&new_pin]);
        let set = map(vec![
            (1, int(1)),
            (2, int(3)),
            (3, key),
            (4, Value::Bytes(auth)),
            (5, Value::Bytes(new_pin)),
        ]);
        assert_eq!(call(&mut a, CLIENT_PIN, set).0, OK);
        assert_eq!(
            field(at(&call(&mut a, GET_INFO, Value::Null).1, 4), "clientPin"),
            Some(&Value::Bool(true))
        );

        // Now a credential needs the PIN's token.
        assert_eq!(
            call(
                &mut a,
                MAKE_CREDENTIAL,
                make("example.com", "alice", true, vec![])
            )
            .0,
            ERR_PIN_REQUIRED
        );
        let token = pin_token(&mut a, "1234").unwrap();
        let pin_auth = Value::Bytes(hmac16(&token, &[&[7; 32]]));
        let (status, made) = call(
            &mut a,
            MAKE_CREDENTIAL,
            make(
                "example.com",
                "alice",
                true,
                vec![(8, pin_auth), (9, int(1))],
            ),
        );
        assert_eq!(status, OK);
        assert_eq!(
            at(&made, 2).as_bytes().unwrap()[32],
            FLAG_UP | FLAG_UV | FLAG_AT
        );
        let bad = Value::Bytes(vec![0; 16]);
        assert_eq!(
            call(
                &mut a,
                MAKE_CREDENTIAL,
                make("example.com", "bob", true, vec![(8, bad), (9, int(1))])
            )
            .0,
            ERR_PIN_AUTH_INVALID
        );

        // A verified sign-in names the account.
        let pin_auth = Value::Bytes(hmac16(&token, &[&[3; 32]]));
        let (status, got) = call(
            &mut a,
            GET_ASSERTION,
            map(vec![
                (1, text("example.com")),
                (2, Value::Bytes(vec![3; 32])),
                (6, pin_auth),
                (7, int(1)),
            ]),
        );
        assert_eq!(status, OK);
        assert_eq!(field(at(&got, 4), "name"), Some(&text("alice")));

        // Wrong PINs: retries count down, and three in a row block until power-up.
        assert_eq!(pin_token(&mut a, "0000"), Err(ERR_PIN_INVALID));
        assert_eq!(pin_token(&mut a, "0000"), Err(ERR_PIN_INVALID));
        assert_eq!(pin_token(&mut a, "0000"), Err(ERR_PIN_AUTH_BLOCKED));
        assert_eq!(pin_token(&mut a, "1234"), Err(ERR_PIN_AUTH_BLOCKED));
        assert_eq!(a.view()["pin_retries"], 5);
    }

    #[test]
    fn plugged_with_a_pin_and_reset() {
        let mut a = Authenticator::new(Some("4321"));
        assert!(pin_token(&mut a, "4321").is_ok());
        // A zero-length pinAuth asks for a touch, then says a PIN is set.
        let probe = make(
            "example.com",
            "alice",
            false,
            vec![(8, Value::Bytes(vec![])), (9, int(1))],
        );
        assert_eq!(call(&mut a, MAKE_CREDENTIAL, probe).0, ERR_PIN_INVALID);
        assert_eq!(call(&mut a, RESET, Value::Null).0, OK);
        assert_eq!(a.view()["pin_set"], false);
        assert_eq!(
            call(
                &mut a,
                MAKE_CREDENTIAL,
                make("example.com", "alice", false, vec![])
            )
            .0,
            OK
        );
    }

    #[test]
    fn malformed_requests() {
        let mut a = Authenticator::new(None);
        assert_eq!(
            a.handle(&[MAKE_CREDENTIAL, 0xff], &mut approve),
            vec![ERR_INVALID_CBOR]
        );
        assert_eq!(
            call(
                &mut a,
                MAKE_CREDENTIAL,
                map(vec![(1, Value::Bytes(vec![0; 32]))])
            )
            .0,
            ERR_MISSING_PARAMETER
        );
        let rs1 = make(
            "x",
            "y",
            false,
            vec![(
                4,
                Value::Array(vec![tmap(vec![
                    ("alg", int(-257)),
                    ("type", text("public-key")),
                ])]),
            )],
        );
        assert_eq!(
            call(&mut a, MAKE_CREDENTIAL, rs1).0,
            ERR_UNSUPPORTED_ALGORITHM
        );
        assert_eq!(a.handle(&[0x0A], &mut approve), vec![ERR_INVALID_COMMAND]);
    }

    #[test]
    fn base64url_encodes() {
        assert_eq!(base64url(b""), "");
        assert_eq!(base64url(b"f"), "Zg");
        assert_eq!(base64url(b"fo"), "Zm8");
        assert_eq!(base64url(b"foo"), "Zm9v");
        assert_eq!(base64url(&[0xfb, 0xff]), "-_8");
    }
}
