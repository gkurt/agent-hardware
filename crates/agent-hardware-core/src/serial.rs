//! Serial ports: bytes in both directions, and the line settings the host chose.
//!
//! What the host writes collects in an [`Inbox`] until the agent reads it (`read`, `expect`);
//! what the agent sends waits in the device until the host reads it.

use crate::{Error, Result};
use serde::Serialize;
use std::collections::VecDeque;

/// The most unread bytes kept from the host. Past this the oldest go, and `dropped` counts
/// them: a device that stopped reading loses data rather than memory.
pub const MAX_UNREAD: usize = 1 << 20;
/// The most bytes one `send` takes.
pub const MAX_SEND: usize = 1 << 20;

/// The status lines a serial device drives toward the host (CDC PSTN 1.2 §6.5.4,
/// SERIAL_STATE): what a program sees as carrier detect, data set ready and ring indicator
/// (`TIOCM_CD`, `TIOCM_DSR`, `TIOCM_RI`; Windows' `MS_RLSD_ON`, `MS_DSR_ON`, `MS_RING_ON`).
/// All low until the agent raises them, as on a device that never reports them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct ModemLines {
    pub dcd: bool,
    pub dsr: bool,
    pub ri: bool,
}

/// A condition a device reports once, about the data it received: a break, or a character
/// with a framing or parity error, or data lost to an overrun.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LineEvent {
    Break,
    Framing,
    Parity,
    Overrun,
}

impl LineEvent {
    pub const ALL: &'static [LineEvent] = &[
        LineEvent::Break,
        LineEvent::Framing,
        LineEvent::Parity,
        LineEvent::Overrun,
    ];

    pub fn name(self) -> &'static str {
        match self {
            LineEvent::Break => "break",
            LineEvent::Framing => "framing",
            LineEvent::Parity => "parity",
            LineEvent::Overrun => "overrun",
        }
    }
}

/// Parse `signal` arguments against the current lines: `dcd` or `dcd=on` raises a line,
/// `dcd=off` drops it (also `1`/`0`, `true`/`false`, `high`/`low`); `break`, `framing`, `parity`
/// and `overrun` are one-off events, reported in order after the lines change.
pub fn parse_signals(
    mut lines: ModemLines,
    args: &[String],
) -> Result<(ModemLines, Vec<LineEvent>)> {
    let valid = || serde_json::json!({ "valid": ["dcd", "dsr", "ri", "break", "framing", "parity", "overrun"] });
    if args.is_empty() {
        return Err(Error::invalid(
            "name a line (dcd, dsr, ri) or an event (break, framing, parity, overrun)",
        )
        .with_details(valid()));
    }
    let mut events = Vec::new();
    for arg in args {
        let (name, value) = match arg.split_once('=') {
            Some((n, v)) => (
                n.trim().to_ascii_lowercase(),
                Some(v.trim().to_ascii_lowercase()),
            ),
            None => (arg.trim().to_ascii_lowercase(), None),
        };
        let line = match name.as_str() {
            "dcd" | "cd" | "carrier" | "rlsd" => Some(&mut lines.dcd),
            "dsr" => Some(&mut lines.dsr),
            "ri" | "ring" => Some(&mut lines.ri),
            _ => None,
        };
        if let Some(line) = line {
            *line = match value.as_deref() {
                None | Some("on" | "1" | "true" | "high") => true,
                Some("off" | "0" | "false" | "low") => false,
                Some(other) => {
                    return Err(Error::invalid(format!(
                        "'{other}' is not on or off, in '{arg}'"
                    )))
                }
            };
            continue;
        }
        let event = LineEvent::ALL.iter().copied().find(|e| e.name() == name);
        match (event, value) {
            (Some(e), None) => events.push(e),
            (Some(e), Some(_)) => {
                return Err(Error::invalid(format!(
                    "{} is an event and takes no value",
                    e.name()
                )))
            }
            (None, _) => {
                return Err(
                    Error::invalid(format!("unknown line or event '{name}'")).with_details(valid())
                )
            }
        }
    }
    Ok((lines, events))
}

/// What the host wrote that the agent has not read yet.
#[derive(Debug, Default)]
pub struct Inbox {
    buf: VecDeque<u8>,
    received: u64,
    dropped: u64,
}

impl Inbox {
    pub fn push(&mut self, data: &[u8]) {
        self.received += data.len() as u64;
        self.buf.extend(data);
        let over = self.buf.len().saturating_sub(MAX_UNREAD);
        if over > 0 {
            self.buf.drain(..over);
            self.dropped += over as u64;
        }
    }

    /// The unread bytes, oldest first, without consuming them.
    pub fn unread(&mut self) -> &[u8] {
        self.buf.make_contiguous()
    }

    pub fn len(&self) -> usize {
        self.buf.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    /// Consume the first `n` unread bytes.
    pub fn consume(&mut self, n: usize) {
        self.buf.drain(..n.min(self.buf.len()));
    }

    /// Bytes the host wrote since the device was plugged.
    pub fn received(&self) -> u64 {
        self.received
    }

    /// Bytes lost because nobody read them before [`MAX_UNREAD`] more arrived.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }
}

/// The host's line settings (CDC PSTN 1.2 §6.3.11, `SET_LINE_CODING`). A USB serial device
/// that is not a UART bridge carries bytes at bus speed whatever these say; they are reported
/// because software under test sets them, and getting them wrong is a classic bug.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct LineCoding {
    pub baud: u32,
    pub data_bits: u8,
    /// `none`, `odd`, `even`, `mark` or `space`.
    pub parity: &'static str,
    /// `1`, `1.5` or `2`.
    pub stop_bits: &'static str,
}

impl LineCoding {
    /// `9600 8N1`-style shorthand.
    pub fn summary(&self) -> String {
        let p = self
            .parity
            .chars()
            .next()
            .unwrap_or('n')
            .to_ascii_uppercase();
        format!("{} {}{}{}", self.baud, self.data_bits, p, self.stop_bits)
    }
}

/// Bytes from text with C-style escapes: `\n`, `\r`, `\t`, `\0`, `\e` (ESC), `\\` and `\xHH`.
/// Anything else after a backslash is an error, so a typo never sends something unintended.
pub fn unescape(text: &str) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            let mut b = [0; 4];
            out.extend_from_slice(c.encode_utf8(&mut b).as_bytes());
            continue;
        }
        match chars.next() {
            Some('n') => out.push(b'\n'),
            Some('r') => out.push(b'\r'),
            Some('t') => out.push(b'\t'),
            Some('0') => out.push(0),
            Some('e') => out.push(0x1B),
            Some('\\') => out.push(b'\\'),
            Some('x') => {
                let hex: String = chars.by_ref().take(2).collect();
                let byte = (hex.len() == 2)
                    .then(|| u8::from_str_radix(&hex, 16).ok())
                    .flatten();
                out.push(byte.ok_or_else(|| {
                    Error::invalid(format!("\\x needs two hex digits, got '\\x{hex}'"))
                })?);
            }
            Some(other) => {
                return Err(Error::invalid(format!(
                    "unknown escape '\\{other}' (use \\n \\r \\t \\0 \\e \\\\ or \\xHH)"
                )))
            }
            None => {
                return Err(Error::invalid(
                    "the text ends in a lone '\\' (write \\\\ for a backslash)",
                ))
            }
        }
    }
    Ok(out)
}

/// Bytes from hex digits, optionally separated by spaces, `:` or `-`: `"41 54 0d"`.
pub fn parse_hex(text: &str) -> Result<Vec<u8>> {
    let digits: String = text
        .chars()
        .filter(|c| !matches!(c, ' ' | ':' | '-' | '\t' | '\n'))
        .collect();
    if digits.len() % 2 != 0 {
        return Err(Error::invalid("hex needs an even number of digits"));
    }
    (0..digits.len())
        .step_by(2)
        .map(|i| {
            digits
                .get(i..i + 2)
                .and_then(|d| u8::from_str_radix(d, 16).ok())
                .ok_or_else(|| Error::invalid(format!("'{text}' is not hex")))
        })
        .collect()
}

pub fn to_hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Where `needle` first occurs in `haystack`.
pub fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signals() {
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let (lines, events) = parse_signals(
            ModemLines::default(),
            &args(&["dcd", "DSR=on", "break", "parity"]),
        )
        .unwrap();
        assert_eq!(
            lines,
            ModemLines {
                dcd: true,
                dsr: true,
                ri: false
            }
        );
        assert_eq!(events, vec![LineEvent::Break, LineEvent::Parity]);
        let (lines, events) = parse_signals(lines, &args(&["dcd=off", "ring=1"])).unwrap();
        assert_eq!(
            (lines, events.len()),
            (
                ModemLines {
                    dcd: false,
                    dsr: true,
                    ri: true
                },
                0
            )
        );
        assert!(parse_signals(lines, &args(&["cts"])).is_err());
        assert!(parse_signals(lines, &args(&["dcd=maybe"])).is_err());
        assert!(parse_signals(lines, &args(&["break=on"])).is_err());
        assert!(parse_signals(lines, &[]).is_err());
    }

    #[test]
    fn escapes() {
        assert_eq!(unescape(r"AT\r\n").unwrap(), b"AT\r\n");
        assert_eq!(
            unescape(r"\x1b[0m\e\0\t\\é").unwrap(),
            b"\x1b[0m\x1b\0\t\\\xc3\xa9"
        );
        assert!(unescape(r"\q").is_err());
        assert!(unescape(r"\x4").is_err());
        assert!(unescape("trailing\\").is_err());
        assert_eq!(parse_hex("41 54:0D-0a").unwrap(), b"AT\r\n");
        assert!(parse_hex("4").is_err());
        assert!(parse_hex("zz").is_err());
        assert_eq!(to_hex(b"AT"), "41 54");
    }

    #[test]
    fn inbox_keeps_the_newest() {
        let mut inbox = Inbox::default();
        inbox.push(b"hello ");
        inbox.push(b"world");
        assert_eq!(find(inbox.unread(), b"wor"), Some(6));
        inbox.consume(6);
        assert_eq!(inbox.unread(), b"world");
        inbox.push(&vec![b'x'; MAX_UNREAD]);
        assert_eq!(inbox.len(), MAX_UNREAD);
        assert_eq!(inbox.dropped(), 5);
        assert_eq!(inbox.received(), 11 + MAX_UNREAD as u64);
    }
}
