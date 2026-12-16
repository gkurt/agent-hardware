//! What `ble <id> <words>` asks of a peripheral: one command, its words parsed here.

use super::gatt::Uuid;
use crate::{parse_hex, Error, Result};

/// ATT errors a characteristic can be made to answer with (Vol 3 Part F §3.4.1.1), by name.
pub const ATT_ERRORS: &[(&str, u8)] = &[
    ("read-not-permitted", 0x02),
    ("write-not-permitted", 0x03),
    ("insufficient-authentication", 0x05),
    ("request-not-supported", 0x06),
    ("insufficient-authorization", 0x08),
    ("unlikely-error", 0x0E),
    ("insufficient-encryption", 0x0F),
    ("insufficient-resources", 0x11),
];

/// The name of an ATT error code: one of [`ATT_ERRORS`], or its hex.
pub fn att_error_name(code: u8) -> String {
    ATT_ERRORS
        .iter()
        .find(|(_, c)| *c == code)
        .map_or_else(|| format!("0x{code:02x}"), |(n, _)| n.to_string())
}

/// A characteristic as a command names it: its UUID, or, where several services have one of
/// that UUID, `<service>/<characteristic>`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CharacteristicName {
    pub service: Option<Uuid>,
    pub uuid: Uuid,
    /// Which of the characteristics of this UUID, counting from 1, where one service has
    /// several, as a HID service has a Report characteristic for each report.
    pub index: Option<u8>,
}

impl CharacteristicName {
    /// `<uuid>`, `<service>/<uuid>`, or either with `#<n>`.
    pub fn parse(s: &str) -> Result<Self> {
        let (name, index) = match s.split_once('#') {
            Some((name, n)) => (
                name,
                Some(n.parse::<u8>().ok().filter(|&n| n >= 1).ok_or_else(|| {
                    Error::invalid(format!("'#{n}' in {s} is not a number from 1"))
                })?),
            ),
            None => (s, None),
        };
        Ok(match name.split_once('/') {
            Some((service, uuid)) => CharacteristicName {
                service: Some(Uuid::parse(service)?),
                uuid: Uuid::parse(uuid)?,
                index,
            },
            None => CharacteristicName {
                service: None,
                uuid: Uuid::parse(name)?,
                index,
            },
        })
    }
}

impl std::fmt::Display for CharacteristicName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(service) = self.service {
            write!(f, "{service}/")?;
        }
        write!(f, "{}", self.uuid)?;
        match self.index {
            Some(n) => write!(f, "#{n}"),
            None => Ok(()),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum BleCommand {
    /// Give a characteristic a new value, which the host reads from now on.
    Set {
        characteristic: CharacteristicName,
        value: Vec<u8>,
    },
    /// Send a characteristic's value to the host, as a notification or an indication, as it
    /// subscribed; with a value, set it first.
    Notify {
        characteristic: CharacteristicName,
        value: Option<Vec<u8>>,
    },
    /// Answer the host's reads and writes of a characteristic with an ATT error, or (`None`)
    /// stop.
    Fail {
        characteristic: CharacteristicName,
        error: Option<u8>,
    },
    Advertise(bool),
    /// The signal strength scans report, in dBm.
    Rssi(i8),
    /// In range of the adapter, or not: out of range, it neither advertises nor stays
    /// connected.
    Range(bool),
    /// End the connection from the peripheral's side.
    Disconnect,
    /// Ask the host to pair, or to encrypt with the bond it has (an SMP Security Request).
    Pair,
    /// Type the passkey the host shows, as the peripheral's user.
    Passkey(u32),
    /// Answer a numeric comparison, as the peripheral's user.
    Confirm(bool),
    /// Forget the bond, as a device reset does.
    Forget,
}

const USAGE: &str = "set <uuid> <hex> | notify <uuid> [hex] | fail <uuid> <error|off> | advertise on|off | rssi <dBm> | range out|in | disconnect | pair | passkey <6 digits> | confirm yes|no | forget, where <uuid> is a characteristic's, or <service>/<characteristic>";

impl BleCommand {
    pub fn parse(words: &[String]) -> Result<Self> {
        let words: Vec<&str> = words.iter().map(String::as_str).collect();
        let on_off = |w: &str, on: &str, off: &str| match w {
            w if w == on => Ok(true),
            w if w == off => Ok(false),
            _ => Err(Error::invalid(format!("'{w}' is not {on} or {off}"))),
        };
        let value = |hex: &str| {
            let v = parse_hex(hex)?;
            if v.len() > 512 {
                return Err(Error::invalid(format!(
                    "a value is at most 512 bytes; {hex} is {}",
                    v.len()
                )));
            }
            Ok(v)
        };
        let name = CharacteristicName::parse;
        Ok(match words.as_slice() {
            ["set", uuid, hex @ ..] if !hex.is_empty() => BleCommand::Set {
                characteristic: name(uuid)?,
                value: value(&hex.concat())?,
            },
            ["notify", uuid] => BleCommand::Notify {
                characteristic: name(uuid)?,
                value: None,
            },
            ["notify", uuid, hex @ ..] => BleCommand::Notify {
                characteristic: name(uuid)?,
                value: Some(value(&hex.concat())?),
            },
            ["fail", uuid, "off"] => BleCommand::Fail {
                characteristic: name(uuid)?,
                error: None,
            },
            ["fail", uuid, error] => {
                let code = match ATT_ERRORS.iter().find(|(n, _)| n == error) {
                    Some((_, c)) => *c,
                    // An application error (0x80-0x9F), or any other code, in hex.
                    None => parse_hex(error)
                        .ok()
                        .and_then(|b| (b.len() == 1 && b[0] != 0).then_some(b[0]))
                        .ok_or_else(|| {
                            Error::invalid(format!(
                                "'{error}' is not an ATT error: {}, or a code in hex (0x80)",
                                ATT_ERRORS
                                    .iter()
                                    .map(|(n, _)| *n)
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            ))
                        })?,
                };
                BleCommand::Fail {
                    characteristic: name(uuid)?,
                    error: Some(code),
                }
            }
            ["advertise", w] => BleCommand::Advertise(on_off(w, "on", "off")?),
            ["rssi", dbm] => {
                let v: i8 = dbm
                    .parse()
                    .ok()
                    .filter(|v| (-127..=20).contains(v))
                    .ok_or_else(|| {
                        Error::invalid(format!(
                            "'{dbm}' is not a signal strength from -127 to 20 dBm"
                        ))
                    })?;
                BleCommand::Rssi(v)
            }
            ["range", w] => BleCommand::Range(on_off(w, "in", "out")?),
            ["disconnect"] => BleCommand::Disconnect,
            ["pair"] => BleCommand::Pair,
            ["passkey", digits] => {
                let ok = digits.len() == 6 && digits.bytes().all(|b| b.is_ascii_digit());
                BleCommand::Passkey(if ok {
                    digits.parse().expect("six digits")
                } else {
                    return Err(Error::invalid(format!(
                        "'{digits}' is not a passkey: six digits, as 012345"
                    )));
                })
            }
            ["confirm", w] => BleCommand::Confirm(on_off(w, "yes", "no")?),
            ["forget"] => BleCommand::Forget,
            _ => {
                return Err(Error::invalid(format!(
                    "'{}' is not a ble command: {USAGE}",
                    words.join(" ")
                )))
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(words: &str) -> Result<BleCommand> {
        BleCommand::parse(&words.split(' ').map(String::from).collect::<Vec<_>>())
    }

    #[test]
    fn commands_parse() {
        let hr = CharacteristicName {
            service: None,
            uuid: Uuid::from_u16(0x2A37),
            index: None,
        };
        assert_eq!(
            parse("set 2a37 00 48").unwrap(),
            BleCommand::Set {
                characteristic: hr,
                value: vec![0x00, 0x48]
            }
        );
        assert_eq!(
            parse("notify 2a37").unwrap(),
            BleCommand::Notify {
                characteristic: hr,
                value: None
            }
        );
        assert_eq!(
            parse("notify 2a37 0048").unwrap(),
            BleCommand::Notify {
                characteristic: hr,
                value: Some(vec![0x00, 0x48])
            }
        );
        assert_eq!(
            parse("fail 2a37 insufficient-authentication").unwrap(),
            BleCommand::Fail {
                characteristic: hr,
                error: Some(0x05)
            }
        );
        assert_eq!(
            parse("fail 2a37 80").unwrap(),
            BleCommand::Fail {
                characteristic: hr,
                error: Some(0x80)
            }
        );
        assert_eq!(
            parse("fail 2a37 off").unwrap(),
            BleCommand::Fail {
                characteristic: hr,
                error: None
            }
        );
        let in_service = CharacteristicName {
            service: Some(Uuid::from_u16(0x180D)),
            uuid: Uuid::from_u16(0x2A37),
            index: None,
        };
        assert_eq!(
            CharacteristicName::parse("1812/2a4d#2").unwrap(),
            CharacteristicName {
                service: Some(Uuid::from_u16(0x1812)),
                uuid: Uuid::from_u16(0x2A4D),
                index: Some(2)
            }
        );
        assert_eq!(
            CharacteristicName::parse("1812/2a4d#2")
                .unwrap()
                .to_string(),
            "1812/2a4d#2"
        );
        assert!(CharacteristicName::parse("2a4d#0").is_err());
        assert_eq!(
            parse("set 180d/2a37 01").unwrap(),
            BleCommand::Set {
                characteristic: in_service,
                value: vec![1]
            }
        );
        assert_eq!(in_service.to_string(), "180d/2a37");
        assert_eq!(
            parse("advertise off").unwrap(),
            BleCommand::Advertise(false)
        );
        assert_eq!(parse("rssi -70").unwrap(), BleCommand::Rssi(-70));
        assert_eq!(parse("range out").unwrap(), BleCommand::Range(false));
        assert_eq!(parse("disconnect").unwrap(), BleCommand::Disconnect);
        assert_eq!(parse("passkey 012345").unwrap(), BleCommand::Passkey(12345));
        assert!(parse("passkey 12345").is_err());
        assert_eq!(parse("confirm no").unwrap(), BleCommand::Confirm(false));
    }

    #[test]
    fn bad_words_are_refused() {
        for words in [
            "set 2a37",
            "set 180d/ 01",
            "set /2a37 01",
            "fail 2a37 nope",
            "fail 2a37 00",
            "rssi -200",
            "advertise maybe",
            "range far",
            "jump",
        ] {
            assert!(parse(words).is_err(), "{words}");
        }
        assert_eq!(att_error_name(0x05), "insufficient-authentication");
        assert_eq!(att_error_name(0x80), "0x80");
    }
}
