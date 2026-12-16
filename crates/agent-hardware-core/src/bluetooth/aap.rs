//! The accessory protocol AirPods speak to their host, as far as ear detection, battery and
//! the device's identity go.
//! Apple publishes no specification. The layouts here are the ones the LibrePods project
//! worked out from AirPods Pro 2 (its `docs/AAP Definitions.md`), and hosts other than Apple's
//! that read them are written from the same notes.
//!
//! The host opens an L2CAP channel to a fixed PSM and sends a handshake, then asks for
//! notifications. From then on the earbuds say where each of them is, and their charge,
//! whenever it changes. They name themselves after the handshake, and hand out the keys of
//! their Bluetooth LE advertising when asked. Nothing on the channel is authenticated beyond the encrypted link.

use super::fnv1a;
use crate::{EarSide, EarState, PeripheralBattery, Wear};
use serde_json::{json, Value};

pub const PSM_AAP: u16 = 0x1001;
/// The service a host knows AirPods by, 74ec2172-0bad-4d01-8f77-997b2be0722a.
pub const SERVICE: [u8; 16] = [
    0x74, 0xEC, 0x21, 0x72, 0x0B, 0xAD, 0x4D, 0x01, 0x8F, 0x77, 0x99, 0x7B, 0x2B, 0xE0, 0x72, 0x2A,
];

/// What the host's handshake begins with, and what the answer does. Real AirPods answer at
/// greater length; the rest has no known meaning, and hosts look only at these octets.
const HANDSHAKE: [u8; 4] = [0x00, 0x00, 0x04, 0x00];
const HANDSHAKE_ACK: [u8; 4] = [0x01, 0x00, 0x04, 0x00];
/// Every message after the handshake: this, then a 16-bit little-endian opcode.
const HEADER: [u8; 4] = [0x04, 0x00, 0x04, 0x00];

const BATTERY: u8 = 0x04;
const EAR_DETECTION: u8 = 0x06;
const REQUEST_NOTIFICATIONS: u8 = 0x0F;
const INFORMATION: u8 = 0x1D;
const FEATURES_ACK: u8 = 0x2B;
const KEYS_REQUEST: u8 = 0x30;
const KEYS: u8 = 0x31;
const SET_FEATURES: u8 = 0x4D;

/// The keys a host may ask for, by their bit in its request: the identity resolving key of the
/// LE advertising, and the one its contents are encrypted with.
const ADVERTISING_KEYS: [u8; 2] = [0x01, 0x04];

fn message(opcode: u8, data: &[u8]) -> Vec<u8> {
    [&HEADER[..], &[opcode, 0], data].concat()
}

#[derive(Debug)]
pub struct Aap {
    name: String,
    serial: String,
    wear: Wear,
    battery: Option<PeripheralBattery>,
    handshaken: bool,
    /// Whether the host asked for notifications.
    notifying: bool,
    /// Ear detection messages sent.
    sent: u32,
    /// Opcodes the host sent that nothing here answers, for `observed`.
    unanswered: Vec<u8>,
}

impl Aap {
    pub fn new(name: &str, serial: &str, wear: Wear, battery: Option<PeripheralBattery>) -> Self {
        Aap {
            name: name.to_string(),
            serial: serial.to_string(),
            wear,
            battery,
            handshaken: false,
            notifying: false,
            sent: 0,
            unanswered: Vec::new(),
        }
    }

    /// A message from the host: the answers.
    pub fn receive(&mut self, m: &[u8]) -> Vec<Vec<u8>> {
        if m.starts_with(&HANDSHAKE) {
            self.handshaken = true;
            return vec![HANDSHAKE_ACK.to_vec(), self.information()];
        }
        // AirPods answer nothing before the handshake.
        let Some(&opcode) = m
            .strip_prefix(&HEADER)
            .and_then(<[u8]>::first)
            .filter(|_| self.handshaken)
        else {
            return Vec::new();
        };
        match opcode {
            SET_FEATURES => vec![message(FEATURES_ACK, &[])],
            REQUEST_NOTIFICATIONS => {
                self.notifying = true;
                self.battery_message()
                    .into_iter()
                    .chain([self.ear_message()])
                    .collect()
            }
            KEYS_REQUEST => vec![self.keys(m.get(HEADER.len() + 2).copied().unwrap_or(0))],
            other => {
                if !self.unanswered.contains(&other) {
                    self.unanswered.push(other);
                }
                Vec::new()
            }
        }
    }

    /// The earbuds moved: what goes to the host.
    pub fn set_wear(&mut self, wear: Wear) -> Vec<Vec<u8>> {
        let was = std::mem::replace(&mut self.wear, wear);
        if !self.notifying || was == wear {
            return Vec::new();
        }
        // The battery message lists the primary first, which is how a host knows which
        // earbud each octet of the ear message is about.
        let order = if was.primary == wear.primary {
            None
        } else {
            self.battery_message()
        };
        order.into_iter().chain([self.ear_message()]).collect()
    }

    pub fn set_battery(&mut self, battery: PeripheralBattery) -> Vec<Vec<u8>> {
        self.battery = Some(battery);
        if self.notifying {
            self.battery_message().into_iter().collect()
        } else {
            Vec::new()
        }
    }

    /// The host closed the channel.
    pub fn closed(&mut self) {
        self.handshaken = false;
        self.notifying = false;
    }

    /// Who the earbuds are: a 2, the length of the rest, 4, 0, and NUL-terminated strings in a
    /// fixed order. The model and the maker are agent-hardware's own, not one of Apple's, so no
    /// app takes the earbuds for a model whose features they lack. No string may be empty:
    /// LibrePods' Rust app skips empty ones, and would take the next for it.
    fn information(&self) -> Vec<u8> {
        let (left, right) = (format!("{}-L", self.serial), format!("{}-R", self.serial));
        // Name, model number, maker, serial number, firmware version twice, hardware revision,
        // the firmware updater's id, the left and right earbuds' serial numbers, and a version.
        let strings = [
            &self.name,
            "agent-hardware",
            "agent-hardware",
            &self.serial,
            "1.0.0",
            "1.0.0",
            "1.0.0",
            "agent-hardware",
            &left,
            &right,
            "1",
        ];
        let mut body = vec![4, 0];
        for s in strings {
            body.extend(s.bytes().chain([0]));
        }
        message(
            INFORMATION,
            &[&[2], &(body.len() as u16).to_le_bytes()[..], &body].concat(),
        )
    }

    /// The keys of `wanted`'s bits: their count, then each one's type, its length and itself.
    /// The earbuds send no LE advertising, so nothing is ever encrypted with them. They are
    /// made from the serial number, so that they stay the same from one plug to the next.
    /// LibrePods' Rust app lists a device only once it has its keys.
    fn keys(&self, wanted: u8) -> Vec<u8> {
        let wanted = ADVERTISING_KEYS.iter().filter(|k| wanted & **k != 0);
        let mut data = vec![wanted.clone().count() as u8];
        for kind in wanted {
            data.extend([*kind, 0, 16, 0]);
            for half in 0..2 {
                data.extend(fnv1a(&format!("{} key {kind}.{half}", self.serial)).to_be_bytes());
            }
        }
        message(KEYS, &data)
    }

    fn ear_message(&mut self) -> Vec<u8> {
        self.sent += 1;
        message(
            EAR_DETECTION,
            &self.wear.ordered().map(|(_, state)| match state {
                EarState::In => 0,
                EarState::Out => 1,
                EarState::Case => 2,
            }),
        )
    }

    /// Both earbuds' charge: the pair has one battery here, so each has the same. The case has
    /// none here, so it is disconnected (4), as a case away from its earbuds is. It is listed
    /// all the same, because LibrePods' Qt app takes only a message with all three.
    fn battery_message(&self) -> Option<Vec<u8>> {
        let b = self.battery?;
        // Charging 1, discharging 2.
        let status = if b.charging { 1 } else { 2 };
        let mut data = vec![3];
        for (side, _) in self.wear.ordered() {
            let component = match side {
                EarSide::Left => 4,
                EarSide::Right => 2,
            };
            data.extend([component, 1, b.level, status, 1]);
        }
        data.extend([8, 1, 0, 4, 1]);
        Some(message(BATTERY, &data))
    }

    pub fn observed(&self) -> Value {
        json!({
            "handshaken": self.handshaken,
            "notifying": self.notifying,
            "sent": self.sent,
            "unanswered": self.unanswered.iter().map(|o| format!("{o:02x}")).collect::<Vec<_>>(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HELLO: [u8; 16] = [0, 0, 4, 0, 1, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    const NOTIFY: [u8; 10] = [4, 0, 4, 0, 0x0F, 0, 0xFF, 0xFF, 0xFF, 0xFF];

    #[test]
    fn a_host_hears_where_the_earbuds_are_once_it_asks() {
        let mut a = Aap::new("Buds", "AH1", Wear::default(), None);
        assert!(a.receive(&NOTIFY).is_empty(), "no handshake yet");
        assert_eq!(a.receive(&HELLO)[0], [1, 0, 4, 0]);
        assert!(
            a.set_wear(Wear::default().with(None, EarState::Out))
                .is_empty(),
            "not asked for"
        );
        assert_eq!(
            a.receive(&[4, 0, 4, 0, 0x4D, 0, 0xD7, 0, 0, 0, 0, 0, 0, 0]),
            [[4, 0, 4, 0, 0x2B, 0]]
        );
        assert_eq!(a.receive(&NOTIFY), [[4, 0, 4, 0, 6, 0, 1, 1]]);
        assert_eq!(a.set_wear(Wear::default()), [[4, 0, 4, 0, 6, 0, 0, 0]]);
        assert!(a.set_wear(Wear::default()).is_empty(), "nothing changed");
        assert!(a
            .receive(&[4, 0, 4, 0, 0x09, 0, 0x0D, 2, 0, 0, 0])
            .is_empty());
        assert_eq!(
            a.observed(),
            json!({ "handshaken": true, "notifying": true, "sent": 2, "unanswered": ["09"] })
        );
        a.closed();
        assert!(a
            .set_wear(Wear::default().with(None, EarState::Case))
            .is_empty());
    }

    #[test]
    fn a_new_primary_is_named_by_the_battery_message() {
        let battery = PeripheralBattery {
            level: 80,
            plugged: false,
            charging: false,
        };
        let mut a = Aap::new("Buds", "AH1", Wear::default(), Some(battery));
        a.receive(&HELLO);
        assert_eq!(
            a.receive(&NOTIFY)[0],
            [4, 0, 4, 0, 4, 0, 3, 4, 1, 80, 2, 1, 2, 1, 80, 2, 1, 8, 1, 0, 4, 1]
        );
        let out = a.set_wear(Wear::default().with(Some(EarSide::Left), EarState::Case));
        assert_eq!(
            out,
            [
                vec![4, 0, 4, 0, 4, 0, 3, 2, 1, 80, 2, 1, 4, 1, 80, 2, 1, 8, 1, 0, 4, 1],
                vec![4, 0, 4, 0, 6, 0, 0, 2]
            ]
        );
        assert_eq!(
            a.set_battery(PeripheralBattery {
                level: 40,
                plugged: true,
                charging: true
            })[0][7..12],
            [2, 1, 40, 1, 1]
        );
    }

    #[test]
    fn the_earbuds_name_themselves_and_give_the_keys_asked_for() {
        let mut a = Aap::new("Buds", "AH1", Wear::default(), None);
        let info = a.receive(&HELLO)[1].clone();
        assert_eq!(info[..7], [4, 0, 4, 0, 0x1D, 0, 2]);
        assert_eq!(
            u16::from_le_bytes([info[7], info[8]]) as usize,
            info.len() - 9
        );
        let strings: Vec<&str> = std::str::from_utf8(&info[11..])
            .unwrap()
            .split_terminator('\0')
            .collect();
        assert_eq!(
            (
                strings.len(),
                strings[0],
                strings[3],
                strings[8],
                strings[9]
            ),
            (11, "Buds", "AH1", "AH1-L", "AH1-R")
        );
        assert!(strings.iter().all(|s| !s.is_empty()));

        let both = a.receive(&[4, 0, 4, 0, 0x30, 0, 5, 0]).remove(0);
        assert_eq!(
            (&both[..11], both.len()),
            (&[4, 0, 4, 0, 0x31, 0, 2, 1, 0, 16, 0][..], 7 + 2 * 20)
        );
        assert_eq!(both[27..31], [4, 0, 16, 0]);
        assert_ne!(both[11..27], both[31..]);
        assert_eq!(
            a.receive(&[4, 0, 4, 0, 0x30, 0, 1, 0])[0][6..],
            [&[1][..], &both[7..27]].concat()
        );
    }
}
