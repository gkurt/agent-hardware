//! MIDI 1.0: the messages a MIDI port carries both ways, in the words agents and apps use.
//!
//! Byte layouts follow the MIDI 1.0 Detailed Specification (MMA, 4.2), "Summary of MIDI
//! Messages" (its table I to table VI). What the agent plays goes to the host as messages;
//! what the host plays arrives as bytes, which [`MidiParser`] turns back into messages and an
//! [`MidiInbox`] keeps until the agent reads them (`read`, `expect`), as a serial port's
//! [`crate::Inbox`] keeps bytes. MIDI 2.0 (the Universal MIDI Packet) is not spoken.

use crate::{parse_hex, to_hex, Error, ErrorCode, Result};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeSet, VecDeque};

/// The most ports (USB-MIDI "virtual cables") one device has: a USB-MIDI event packet's
/// cable number is four bits (USB MIDI 1.0 §4).
pub const MAX_PORTS: u8 = 16;
/// The longest system exclusive message taken from the agent or kept from the host. Longer
/// ones from the host are cut there and reported `truncated`.
pub const MAX_SYSEX: usize = 64 * 1024;
/// The most unread messages kept from the host. Past this the oldest go, and `dropped`
/// counts them, as with a serial port's unread bytes.
pub const MAX_UNREAD_MESSAGES: usize = 100_000;
/// The most bytes of unread messages kept from the host. A SysEx can be 64 KiB, so the count
/// alone would let the inbox grow to gigabytes. Past this the oldest go too.
pub const MAX_UNREAD_BYTES: usize = 16 * 1024 * 1024;
/// How many of the host's latest messages `get` shows, read or not.
pub const RECENT_MESSAGES: usize = 16;
/// A note's velocity when the agent gives none: mezzo-forte. A note-off's is 64, which the
/// specification asks of a device without release velocity.
pub const DEFAULT_VELOCITY: u8 = 100;
const RELEASE_VELOCITY: u8 = 64;

/// One MIDI 1.0 message. Channels are 0-15 here and 1-16 wherever an agent reads or writes
/// them, as instruments and DAWs number them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MidiMessage {
    NoteOff {
        channel: u8,
        note: u8,
        velocity: u8,
    },
    NoteOn {
        channel: u8,
        note: u8,
        velocity: u8,
    },
    /// Polyphonic key pressure: aftertouch on one note.
    PolyPressure {
        channel: u8,
        note: u8,
        pressure: u8,
    },
    ControlChange {
        channel: u8,
        controller: u8,
        value: u8,
    },
    ProgramChange {
        channel: u8,
        program: u8,
    },
    /// Channel pressure: aftertouch on the whole channel.
    ChannelPressure {
        channel: u8,
        pressure: u8,
    },
    /// -8192..8191, 0 at rest.
    PitchBend {
        channel: u8,
        value: i16,
    },
    /// A whole system exclusive message, `F0` to `F7` included. `truncated` when the host sent
    /// more than [`MAX_SYSEX`] bytes, or broke it off with another status byte.
    SysEx {
        data: Vec<u8>,
        truncated: bool,
    },
    /// MIDI time code quarter frame (`F1`): its data byte.
    TimeCode(u8),
    /// Song position pointer (`F2`), in MIDI beats (sixteenth notes).
    SongPosition(u16),
    SongSelect(u8),
    TuneRequest,
    Clock,
    Start,
    Continue,
    Stop,
    ActiveSensing,
    Reset,
    /// Bytes that are no message: a status MIDI 1.0 leaves undefined (`F4`, `F5`, `F9`,
    /// `FD`), a stray `F7`, or data with no status before it.
    Undefined(Vec<u8>),
}

/// Data bytes after the status byte `status` (Detailed Specification, table I and II).
fn data_len(status: u8) -> usize {
    match status {
        0xC0..=0xDF | 0xF1 | 0xF3 => 1,
        0x80..=0xBF | 0xE0..=0xEF | 0xF2 => 2,
        _ => 0,
    }
}

impl MidiMessage {
    /// The message on the wire: status byte, then data.
    pub fn to_bytes(&self) -> Vec<u8> {
        let ch = |base: u8, channel: &u8| base | (channel & 0x0F);
        match self {
            MidiMessage::NoteOff {
                channel,
                note,
                velocity,
            } => vec![ch(0x80, channel), *note, *velocity],
            MidiMessage::NoteOn {
                channel,
                note,
                velocity,
            } => vec![ch(0x90, channel), *note, *velocity],
            MidiMessage::PolyPressure {
                channel,
                note,
                pressure,
            } => vec![ch(0xA0, channel), *note, *pressure],
            MidiMessage::ControlChange {
                channel,
                controller,
                value,
            } => vec![ch(0xB0, channel), *controller, *value],
            MidiMessage::ProgramChange { channel, program } => vec![ch(0xC0, channel), *program],
            MidiMessage::ChannelPressure { channel, pressure } => {
                vec![ch(0xD0, channel), *pressure]
            }
            // 14 bits, least significant 7 first, centered on 0x2000.
            MidiMessage::PitchBend { channel, value } => {
                let v = (*value as i32 + 0x2000) as u16;
                vec![ch(0xE0, channel), (v & 0x7F) as u8, (v >> 7) as u8]
            }
            MidiMessage::SysEx { data, .. } => data.clone(),
            MidiMessage::TimeCode(d) => vec![0xF1, *d],
            MidiMessage::SongPosition(beats) => {
                vec![0xF2, (beats & 0x7F) as u8, ((beats >> 7) & 0x7F) as u8]
            }
            MidiMessage::SongSelect(song) => vec![0xF3, *song],
            MidiMessage::TuneRequest => vec![0xF6],
            MidiMessage::Clock => vec![0xF8],
            MidiMessage::Start => vec![0xFA],
            MidiMessage::Continue => vec![0xFB],
            MidiMessage::Stop => vec![0xFC],
            MidiMessage::ActiveSensing => vec![0xFE],
            MidiMessage::Reset => vec![0xFF],
            MidiMessage::Undefined(bytes) => bytes.clone(),
        }
    }

    /// How many bytes [`to_bytes`](Self::to_bytes) gives, without making them.
    pub fn wire_len(&self) -> usize {
        match self {
            MidiMessage::SysEx { data, .. } | MidiMessage::Undefined(data) => data.len(),
            MidiMessage::NoteOff { .. }
            | MidiMessage::NoteOn { .. }
            | MidiMessage::PolyPressure { .. }
            | MidiMessage::ControlChange { .. }
            | MidiMessage::PitchBend { .. }
            | MidiMessage::SongPosition(_) => 3,
            MidiMessage::ProgramChange { .. }
            | MidiMessage::ChannelPressure { .. }
            | MidiMessage::TimeCode(_)
            | MidiMessage::SongSelect(_) => 2,
            MidiMessage::TuneRequest
            | MidiMessage::Clock
            | MidiMessage::Start
            | MidiMessage::Continue
            | MidiMessage::Stop
            | MidiMessage::ActiveSensing
            | MidiMessage::Reset => 1,
        }
    }

    /// The message's name, as `midi` takes it and `read` reports it.
    pub fn name(&self) -> &'static str {
        match self {
            MidiMessage::NoteOff { .. } => "note-off",
            MidiMessage::NoteOn { .. } => "note-on",
            MidiMessage::PolyPressure { .. } | MidiMessage::ChannelPressure { .. } => "aftertouch",
            MidiMessage::ControlChange { .. } => "cc",
            MidiMessage::ProgramChange { .. } => "program",
            MidiMessage::PitchBend { .. } => "bend",
            MidiMessage::SysEx { .. } => "sysex",
            MidiMessage::TimeCode(_) => "time-code",
            MidiMessage::SongPosition(_) => "song-position",
            MidiMessage::SongSelect(_) => "song-select",
            MidiMessage::TuneRequest => "tune-request",
            MidiMessage::Clock => "clock",
            MidiMessage::Start => "start",
            MidiMessage::Continue => "continue",
            MidiMessage::Stop => "stop",
            MidiMessage::ActiveSensing => "active-sensing",
            MidiMessage::Reset => "reset",
            MidiMessage::Undefined(_) => "undefined",
        }
    }

    /// One line, in the words `midi` takes: `note-on C4 100 channel=1`, `cc 7 100
    /// channel=1`, `sysex f0 7e 7f 06 01 f7`. `expect` matches against it.
    pub fn text(&self) -> String {
        let name = self.name();
        match self {
            MidiMessage::NoteOff {
                channel,
                note,
                velocity,
            }
            | MidiMessage::NoteOn {
                channel,
                note,
                velocity,
            } => {
                format!(
                    "{name} {} {velocity} channel={}",
                    note_name(*note),
                    channel + 1
                )
            }
            MidiMessage::PolyPressure {
                channel,
                note,
                pressure,
            } => format!(
                "{name} {} {pressure} channel={}",
                note_name(*note),
                channel + 1
            ),
            MidiMessage::ControlChange {
                channel,
                controller,
                value,
            } => format!("{name} {controller} {value} channel={}", channel + 1),
            MidiMessage::ProgramChange { channel, program } => {
                format!("{name} {program} channel={}", channel + 1)
            }
            MidiMessage::ChannelPressure { channel, pressure } => {
                format!("{name} {pressure} channel={}", channel + 1)
            }
            MidiMessage::PitchBend { channel, value } => {
                format!("{name} {value} channel={}", channel + 1)
            }
            MidiMessage::SysEx { data, truncated } => format!(
                "{name} {}{}",
                to_hex(data),
                if *truncated { " truncated" } else { "" }
            ),
            MidiMessage::TimeCode(v) | MidiMessage::SongSelect(v) => format!("{name} {v}"),
            MidiMessage::SongPosition(v) => format!("{name} {v}"),
            MidiMessage::Undefined(bytes) => format!("{name} {}", to_hex(bytes)),
            MidiMessage::TuneRequest
            | MidiMessage::Clock
            | MidiMessage::Start
            | MidiMessage::Continue
            | MidiMessage::Stop
            | MidiMessage::ActiveSensing
            | MidiMessage::Reset => name.to_string(),
        }
    }

    /// The message's fields as JSON, with its text and bytes.
    pub fn json(&self) -> Value {
        let mut v =
            json!({ "type": self.name(), "text": self.text(), "hex": to_hex(&self.to_bytes()) });
        let mut set = |key: &str, value: Value| v[key] = value;
        match self {
            MidiMessage::NoteOff {
                channel,
                note,
                velocity,
            }
            | MidiMessage::NoteOn {
                channel,
                note,
                velocity,
            } => {
                set("channel", json!(channel + 1));
                set("note", json!(note));
                set("name", json!(note_name(*note)));
                set("velocity", json!(velocity));
            }
            MidiMessage::PolyPressure {
                channel,
                note,
                pressure,
            } => {
                set("channel", json!(channel + 1));
                set("note", json!(note));
                set("name", json!(note_name(*note)));
                set("pressure", json!(pressure));
            }
            MidiMessage::ControlChange {
                channel,
                controller,
                value,
            } => {
                set("channel", json!(channel + 1));
                set("controller", json!(controller));
                set("value", json!(value));
            }
            MidiMessage::ProgramChange { channel, program } => {
                set("channel", json!(channel + 1));
                set("program", json!(program));
            }
            MidiMessage::ChannelPressure { channel, pressure } => {
                set("channel", json!(channel + 1));
                set("pressure", json!(pressure));
            }
            MidiMessage::PitchBend { channel, value } => {
                set("channel", json!(channel + 1));
                set("value", json!(value));
            }
            MidiMessage::SysEx { truncated, .. } => {
                if *truncated {
                    set("truncated", json!(true));
                }
            }
            MidiMessage::TimeCode(value) | MidiMessage::SongSelect(value) => {
                set("value", json!(value))
            }
            MidiMessage::SongPosition(value) => set("value", json!(value)),
            MidiMessage::TuneRequest
            | MidiMessage::Clock
            | MidiMessage::Start
            | MidiMessage::Continue
            | MidiMessage::Stop
            | MidiMessage::ActiveSensing
            | MidiMessage::Reset
            | MidiMessage::Undefined(_) => {}
        }
        v
    }
}

/// Turns a byte stream into messages: running status (Detailed Specification, "Running
/// Status"), real-time messages between the bytes of another, and system exclusive messages
/// of any length up to [`MAX_SYSEX`].
#[derive(Debug, Default, Clone)]
pub struct MidiParser {
    /// The status byte data bytes belong to: a channel message's lasts (running status); a
    /// system common message's only until it is complete.
    status: Option<u8>,
    /// Whether the last status byte has had no message yet: data is owed to it. Running
    /// status owes nothing once a message is complete.
    owed: bool,
    data: Vec<u8>,
    sysex: Option<(Vec<u8>, bool)>,
}

impl MidiParser {
    /// Take one byte; append the messages it completes to `out`.
    pub fn push(&mut self, byte: u8, out: &mut Vec<MidiMessage>) {
        match byte {
            // Real-time messages may come anywhere, even within a system exclusive message,
            // and leave everything else as it was.
            0xF8..=0xFF => out.push(match byte {
                0xF8 => MidiMessage::Clock,
                0xFA => MidiMessage::Start,
                0xFB => MidiMessage::Continue,
                0xFC => MidiMessage::Stop,
                0xFE => MidiMessage::ActiveSensing,
                0xFF => MidiMessage::Reset,
                _ => MidiMessage::Undefined(vec![byte]),
            }),
            0xF7 => match self.sysex.take() {
                Some((mut data, truncated)) => {
                    if !truncated {
                        data.push(0xF7);
                    }
                    out.push(MidiMessage::SysEx { data, truncated });
                }
                None => out.push(MidiMessage::Undefined(vec![byte])),
            },
            0x80..=0xF6 => {
                // Any other status byte ends a system exclusive message without its F7.
                if let Some((data, _)) = self.sysex.take() {
                    out.push(MidiMessage::SysEx {
                        data,
                        truncated: true,
                    });
                }
                self.data.clear();
                self.status = None;
                self.owed = false;
                match byte {
                    0xF0 => self.sysex = Some((vec![0xF0], false)),
                    0xF6 => out.push(MidiMessage::TuneRequest),
                    0xF4 | 0xF5 => out.push(MidiMessage::Undefined(vec![byte])),
                    _ => {
                        self.status = Some(byte);
                        self.owed = true;
                    }
                }
            }
            _ => {
                if let Some((data, truncated)) = &mut self.sysex {
                    if data.len() < MAX_SYSEX {
                        data.push(byte);
                    } else {
                        *truncated = true;
                    }
                    return;
                }
                let Some(status) = self.status else {
                    out.push(MidiMessage::Undefined(vec![byte]));
                    return;
                };
                self.data.push(byte);
                if self.data.len() < data_len(status) {
                    return;
                }
                let d = std::mem::take(&mut self.data);
                self.owed = false;
                // System common messages carry no running status (Detailed Specification,
                // "Running Status": they cancel it).
                if status >= 0xF0 {
                    self.status = None;
                }
                out.push(message(status, &d));
            }
        }
    }

    /// Take every byte of `bytes`; the messages they complete.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<MidiMessage> {
        let mut out = Vec::new();
        for &b in bytes {
            self.push(b, &mut out);
        }
        out
    }

    /// Whether a message has begun and not ended: a status byte with none of its data yet,
    /// some of its data, or a system exclusive message without its F7.
    pub fn pending(&self) -> bool {
        self.sysex.is_some() || self.owed || !self.data.is_empty()
    }
}

/// The message of a complete status byte and its data.
fn message(status: u8, d: &[u8]) -> MidiMessage {
    let channel = status & 0x0F;
    match status & 0xF0 {
        0x80 => MidiMessage::NoteOff {
            channel,
            note: d[0],
            velocity: d[1],
        },
        0x90 => MidiMessage::NoteOn {
            channel,
            note: d[0],
            velocity: d[1],
        },
        0xA0 => MidiMessage::PolyPressure {
            channel,
            note: d[0],
            pressure: d[1],
        },
        0xB0 => MidiMessage::ControlChange {
            channel,
            controller: d[0],
            value: d[1],
        },
        0xC0 => MidiMessage::ProgramChange {
            channel,
            program: d[0],
        },
        0xD0 => MidiMessage::ChannelPressure {
            channel,
            pressure: d[0],
        },
        0xE0 => MidiMessage::PitchBend {
            channel,
            value: ((d[0] as i32 | (d[1] as i32) << 7) - 0x2000) as i16,
        },
        _ => match status {
            0xF1 => MidiMessage::TimeCode(d[0]),
            0xF2 => MidiMessage::SongPosition(d[0] as u16 | (d[1] as u16) << 7),
            0xF3 => MidiMessage::SongSelect(d[0]),
            _ => MidiMessage::Undefined([&[status], d].concat()),
        },
    }
}

const NOTE_NAMES: [&str; 12] = [
    "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
];

/// `60` is `C4`: middle C, as in scientific pitch notation, the General MIDI 2 specification
/// and most DAWs (some, as Yamaha's, call it C3). `0` is `C-1`, `127` `G9`.
pub fn note_name(note: u8) -> String {
    format!(
        "{}{}",
        NOTE_NAMES[(note % 12) as usize],
        note as i32 / 12 - 1
    )
}

/// A note by number (`60`) or name (`C4`, `c#4`, `Db4`, `C-1`).
pub fn parse_note(text: &str) -> Result<u8> {
    let t = text.trim();
    if let Ok(n) = t.parse::<u8>() {
        return seven_bit(n as i64, "a note");
    }
    let bad = || {
        Error::invalid(format!("'{t}' is not a note: a number 0-127 or a name like C4, F#3 or Bb2 (C4 is 60, middle C)"))
    };
    let mut chars = t.chars();
    let letter = chars.next().ok_or_else(bad)?.to_ascii_uppercase();
    let base = match letter {
        'C' => 0,
        'D' => 2,
        'E' => 4,
        'F' => 5,
        'G' => 7,
        'A' => 9,
        'B' => 11,
        _ => return Err(bad()),
    };
    let rest = chars.as_str();
    let (shift, octave) = match rest.chars().next() {
        Some('#') => (1, &rest[1..]),
        Some('b') if rest.len() > 1 => (-1, &rest[1..]),
        _ => (0, rest),
    };
    let octave: i64 = octave.parse().map_err(|_| bad())?;
    let n = (octave + 1) * 12 + base + shift;
    if !(0..=127).contains(&n) {
        return Err(Error::invalid(format!(
            "{t} is outside the MIDI range, C-1 (0) to G9 (127)"
        )));
    }
    Ok(n as u8)
}

fn seven_bit(n: i64, what: &str) -> Result<u8> {
    if !(0..=127).contains(&n) {
        return Err(Error::invalid(format!("{n} is not {what}: 0-127")));
    }
    Ok(n as u8)
}

fn number(text: &str, what: &str) -> Result<u8> {
    let n: i64 = text
        .trim()
        .parse()
        .map_err(|_| Error::invalid(format!("'{text}' is not {what}: 0-127")))?;
    seven_bit(n, what)
}

/// A channel as agents give it, 1-16; 0-15 on the wire.
pub fn parse_channel(channel: u8) -> Result<u8> {
    if !(1..=16).contains(&channel) {
        return Err(Error::invalid(format!("channel {channel} is not 1-16")));
    }
    Ok(channel - 1)
}

/// A velocity, 0-127. A note-on with velocity 0 is a note-off (Detailed Specification, table I).
pub fn parse_velocity(velocity: u8) -> Result<u8> {
    seven_bit(velocity as i64, "a velocity")
}

/// The words of `midi <device> ...`, on `channel` (0-15), with `velocity` for notes that give
/// none: `note-on C4 [vel]`, `note-off C4 [vel]`, `cc <controller> <value>`, `program <n>`,
/// `bend <-8192..8191>`, `aftertouch <pressure>`, `aftertouch <note> <pressure>`, `sysex
/// <hex>`, `raw <hex>` (any complete messages), and the system messages by name (`clock`,
/// `start`, `continue`, `stop`, `active-sensing`, `reset`, `tune-request`, `song-position
/// <beats>`, `song-select <n>`, `time-code <byte>`).
pub fn parse_command(words: &[String], channel: u8, velocity: u8) -> Result<Vec<MidiMessage>> {
    let valid = || json!({ "valid": ["note-on", "note-off", "cc", "program", "bend", "aftertouch", "sysex", "raw", "clock", "start", "continue", "stop", "active-sensing", "reset", "tune-request", "song-position", "song-select", "time-code"] });
    let Some((name, args)) = words.split_first() else {
        return Err(Error::invalid("say what to send: note-on C4, cc 7 100, program 5, bend 2000, sysex f0 .. f7, raw 90 3c 64").with_details(valid()));
    };
    let name = name.trim().to_ascii_lowercase();
    let arity = |range: std::ops::RangeInclusive<usize>, usage: &str| -> Result<()> {
        if range.contains(&args.len()) {
            Ok(())
        } else {
            Err(Error::invalid(format!("usage: {usage}")))
        }
    };
    let message = match name.as_str() {
        "note-on" | "on" | "note" => {
            arity(1..=2, "note-on <note> [velocity]")?;
            let velocity = args
                .get(1)
                .map(|v| number(v, "a velocity"))
                .transpose()?
                .unwrap_or(velocity);
            MidiMessage::NoteOn {
                channel,
                note: parse_note(&args[0])?,
                velocity,
            }
        }
        "note-off" | "off" => {
            arity(1..=2, "note-off <note> [velocity]")?;
            let velocity = args
                .get(1)
                .map(|v| number(v, "a velocity"))
                .transpose()?
                .unwrap_or(RELEASE_VELOCITY);
            MidiMessage::NoteOff {
                channel,
                note: parse_note(&args[0])?,
                velocity,
            }
        }
        "cc" | "control-change" | "control" => {
            arity(2..=2, "cc <controller 0-127> <value 0-127>")?;
            MidiMessage::ControlChange {
                channel,
                controller: number(&args[0], "a controller")?,
                value: number(&args[1], "a value")?,
            }
        }
        "program" | "program-change" | "pc" => {
            arity(1..=1, "program <0-127>")?;
            MidiMessage::ProgramChange {
                channel,
                program: number(&args[0], "a program")?,
            }
        }
        "bend" | "pitch-bend" | "pitchbend" => {
            arity(1..=1, "bend <-8192..8191> (0 is at rest)")?;
            let value: i16 = args[0]
                .trim()
                .parse()
                .ok()
                .filter(|v| (-8192..=8191).contains(v))
                .ok_or_else(|| {
                    Error::invalid(format!(
                        "'{}' is not a bend: -8192..8191, 0 at rest",
                        args[0]
                    ))
                })?;
            MidiMessage::PitchBend { channel, value }
        }
        "aftertouch" | "pressure" => {
            arity(1..=2, "aftertouch <pressure> (the channel's), or aftertouch <note> <pressure> (one note's)")?;
            match args {
                [pressure] => MidiMessage::ChannelPressure {
                    channel,
                    pressure: number(pressure, "a pressure")?,
                },
                [note, pressure] => MidiMessage::PolyPressure {
                    channel,
                    note: parse_note(note)?,
                    pressure: number(pressure, "a pressure")?,
                },
                _ => unreachable!("arity checked"),
            }
        }
        "sysex" => {
            let mut data = parse_hex(&args.join(" "))?;
            if data.first() != Some(&0xF0) {
                data.insert(0, 0xF0);
            }
            if data.last() != Some(&0xF7) {
                data.push(0xF7);
            }
            if data[1..data.len() - 1].iter().any(|b| *b >= 0x80) {
                return Err(Error::invalid(
                    "a system exclusive message's bytes between F0 and F7 are 00-7f",
                ));
            }
            if data.len() > MAX_SYSEX {
                return Err(Error::invalid(format!(
                    "a system exclusive message is at most {MAX_SYSEX} bytes"
                )));
            }
            MidiMessage::SysEx {
                data,
                truncated: false,
            }
        }
        "raw" => return parse_raw(&args.join(" ")),
        "song-position" | "spp" => {
            arity(1..=1, "song-position <0-16383 beats>")?;
            let beats: u16 = args[0]
                .trim()
                .parse()
                .ok()
                .filter(|v| *v < 0x4000)
                .ok_or_else(|| Error::invalid("song-position takes 0-16383 MIDI beats"))?;
            MidiMessage::SongPosition(beats)
        }
        "song-select" => {
            arity(1..=1, "song-select <0-127>")?;
            MidiMessage::SongSelect(number(&args[0], "a song")?)
        }
        "time-code" | "mtc" => {
            arity(1..=1, "time-code <0-127> (a quarter frame's data byte)")?;
            MidiMessage::TimeCode(number(&args[0], "a quarter frame")?)
        }
        other => {
            let m = match other {
                "tune-request" => MidiMessage::TuneRequest,
                "clock" => MidiMessage::Clock,
                "start" => MidiMessage::Start,
                "continue" => MidiMessage::Continue,
                "stop" => MidiMessage::Stop,
                "active-sensing" => MidiMessage::ActiveSensing,
                "reset" => MidiMessage::Reset,
                _ => {
                    return Err(Error::invalid(format!("unknown MIDI message '{other}'"))
                        .with_details(valid()))
                }
            };
            arity(0..=0, other)?;
            m
        }
    };
    Ok(vec![message])
}

/// Complete messages from hex bytes, the escape hatch for anything `midi` has no word for.
/// Every byte must belong to a whole message, so nothing is left half sent.
pub fn parse_raw(hex: &str) -> Result<Vec<MidiMessage>> {
    let bytes = parse_hex(hex)?;
    if bytes.len() > MAX_SYSEX {
        return Err(Error::invalid(format!("at most {MAX_SYSEX} bytes at once")));
    }
    let mut parser = MidiParser::default();
    let messages = parser.feed(&bytes);
    if messages.is_empty() || parser.pending() {
        return Err(Error::invalid(format!("'{hex}' does not end on a whole MIDI message: give a status byte and all its data, as 90 3c 64")));
    }
    if let Some(bad) = messages.iter().find(|m| {
        matches!(
            m,
            MidiMessage::Undefined(_)
                | MidiMessage::SysEx {
                    truncated: true,
                    ..
                }
        )
    }) {
        return Err(Error::invalid(format!(
            "{} is not a MIDI message (a data byte needs a status byte before it)",
            to_hex(&bad.to_bytes())
        )));
    }
    Ok(messages)
}

/// A note held down on a port and channel, until its note-off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct HeldNote {
    /// 1-based, as agents name ports.
    pub port: u8,
    /// 1-16.
    pub channel: u8,
    pub note: u8,
}

impl HeldNote {
    pub fn json(&self) -> Value {
        json!({ "note": note_name(self.note), "number": self.note, "channel": self.channel, "port": self.port })
    }

    /// The note-off that lets it go.
    pub fn release(&self) -> MidiMessage {
        MidiMessage::NoteOff {
            channel: self.channel - 1,
            note: self.note,
            velocity: RELEASE_VELOCITY,
        }
    }
}

/// Follow what `message`, sent on `port` (1-based), does to the notes held: a note-on holds
/// its note, a note-off (or a note-on at velocity 0) lets it go, All Notes Off and All Sound
/// Off (controllers 123 and 120) let go of the channel's, and a reset of all of them.
pub fn track_notes(held: &mut BTreeSet<HeldNote>, port: u8, message: &MidiMessage) {
    match *message {
        MidiMessage::NoteOn {
            channel,
            note,
            velocity,
        } if velocity > 0 => {
            held.insert(HeldNote {
                port,
                channel: channel + 1,
                note,
            });
        }
        MidiMessage::NoteOn { channel, note, .. } | MidiMessage::NoteOff { channel, note, .. } => {
            held.remove(&HeldNote {
                port,
                channel: channel + 1,
                note,
            });
        }
        MidiMessage::ControlChange {
            channel,
            controller: 120 | 123,
            ..
        } => held.retain(|h| !(h.port == port && h.channel == channel + 1)),
        MidiMessage::Reset => held.retain(|h| h.port != port),
        _ => {}
    }
}

/// One message the host sent, as the device received it.
#[derive(Debug, Clone, PartialEq)]
pub struct MidiEvent {
    /// Milliseconds since the device was plugged.
    pub ms: u64,
    /// 1-based.
    pub port: u8,
    pub message: MidiMessage,
}

impl MidiEvent {
    pub fn json(&self) -> Value {
        let mut v = self.message.json();
        v["ms"] = json!(self.ms);
        v["port"] = json!(self.port);
        v
    }

    /// The line `expect` searches: the message's text, then `port=N` past the first port.
    pub fn line(&self) -> String {
        if self.port == 1 {
            self.message.text()
        } else {
            format!("{} port={}", self.message.text(), self.port)
        }
    }
}

/// What the host played that the agent has not read yet, and the latest few whether read or
/// not.
#[derive(Debug, Default)]
pub struct MidiInbox {
    unread: VecDeque<MidiEvent>,
    recent: VecDeque<MidiEvent>,
    /// The MIDI bytes of the unread messages.
    bytes: usize,
    received: u64,
    dropped: u64,
}

impl MidiInbox {
    pub fn push(&mut self, event: MidiEvent) {
        self.received += 1;
        if self.recent.len() == RECENT_MESSAGES {
            self.recent.pop_front();
        }
        self.recent.push_back(event.clone());
        self.bytes += event.message.wire_len();
        self.unread.push_back(event);
        while self.unread.len() > MAX_UNREAD_MESSAGES || self.bytes > MAX_UNREAD_BYTES {
            let Some(old) = self.unread.pop_front() else {
                break;
            };
            self.bytes -= old.message.wire_len();
            self.dropped += 1;
        }
    }

    /// The unread messages, oldest first, without consuming them.
    pub fn unread(&self) -> &VecDeque<MidiEvent> {
        &self.unread
    }

    /// Take the first `n` unread messages.
    pub fn take(&mut self, n: usize) -> Vec<MidiEvent> {
        let n = n.min(self.unread.len());
        let taken: Vec<_> = self.unread.drain(..n).collect();
        self.bytes -= taken.iter().map(|e| e.message.wire_len()).sum::<usize>();
        taken
    }

    pub fn len(&self) -> usize {
        self.unread.len()
    }

    pub fn is_empty(&self) -> bool {
        self.unread.is_empty()
    }

    /// The latest messages, read or not, oldest first.
    pub fn recent(&self) -> impl Iterator<Item = &MidiEvent> {
        self.recent.iter()
    }

    /// Messages the host sent since the device was plugged.
    pub fn received(&self) -> u64 {
        self.received
    }

    /// Messages lost because nobody read them before [`MAX_UNREAD_MESSAGES`] more, or
    /// [`MAX_UNREAD_BYTES`] of them, arrived.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }
}

/// A MIDI device: the agent's end of its ports.
pub trait MidiPort: Send + Sync {
    /// How many ports it has, each an input and an output to the host.
    fn ports(&self) -> u8;
    /// Queue messages for the host on `port` (1-based). They wait in the device until the
    /// host's driver reads them, as a device's transmit buffer does.
    fn send(&self, port: u8, messages: &[MidiMessage]) -> Result<()>;
    /// What the host played and the agent has not read.
    fn inbox(&self) -> std::sync::MutexGuard<'_, MidiInbox>;
}

/// A port as agents give it, 1-based, checked against the device's `ports`.
pub fn parse_port(port: u8, ports: u8) -> Result<u8> {
    if port == 0 || port > ports {
        let range = if ports == 1 {
            "it has only port 1".to_string()
        } else {
            format!("ports are 1-{ports}")
        };
        return Err(
            Error::new(ErrorCode::InvalidArgs, format!("no port {port}: {range}"))
                .with_fix("plug midi --ports N for more"),
        );
    }
    Ok(port)
}

/// The notes a device is plugged with, and how many ports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MidiState {
    pub ports: u8,
    #[serde(serialize_with = "held_notes")]
    pub held: BTreeSet<HeldNote>,
}

impl Default for MidiState {
    fn default() -> Self {
        MidiState {
            ports: 1,
            held: BTreeSet::new(),
        }
    }
}

fn held_notes<S: serde::Serializer>(
    held: &BTreeSet<HeldNote>,
    s: S,
) -> std::result::Result<S::Ok, S::Error> {
    use serde::ser::SerializeSeq;
    let mut seq = s.serialize_seq(Some(held.len()))?;
    for h in held {
        seq.serialize_element(&h.json())?;
    }
    seq.end()
}

/// One step of a `play` score: the notes that sound together, or none for a rest, and for
/// how long.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    /// Note and velocity.
    pub notes: Vec<(u8, u8)>,
    pub ms: u64,
}

/// The most steps one `play` takes.
pub const MAX_STEPS: usize = 10_000;

/// A score: steps separated by spaces or commas. A step is a note (`C4`, `60`), a chord
/// (`C4+E4+G4`) or a rest (`r` or `-`), lasting `ms` unless it says `:<ms>`, each note at
/// `velocity` unless it says `@<velocity>`: `C4 E4 G4:500 r C4+E4+G4@80:1000`.
pub fn parse_score(score: &str, ms: u64, velocity: u8) -> Result<Vec<Step>> {
    let mut steps = Vec::new();
    for token in score
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|t| !t.is_empty())
    {
        let (body, step_ms) = match token.rsplit_once(':') {
            Some((b, d)) => (
                b,
                d.parse::<u64>().map_err(|_| {
                    Error::invalid(format!("'{d}' in '{token}' is not milliseconds"))
                })?,
            ),
            None => (token, ms),
        };
        if step_ms > 60_000 {
            return Err(Error::invalid(format!("'{token}' lasts over a minute")));
        }
        let notes = if matches!(body, "r" | "R" | "-" | "rest") {
            Vec::new()
        } else {
            body.split('+')
                .map(|n| match n.split_once('@') {
                    Some((n, v)) => Ok((parse_note(n)?, number(v, "a velocity")?)),
                    None => Ok((parse_note(n)?, velocity)),
                })
                .collect::<Result<Vec<_>>>()?
        };
        steps.push(Step { notes, ms: step_ms });
        if steps.len() > MAX_STEPS {
            return Err(Error::invalid(format!(
                "a score is at most {MAX_STEPS} steps"
            )));
        }
    }
    if steps.is_empty() {
        return Err(Error::invalid(
            "the score is empty: give notes like 'C4 E4 G4:500 r C4+E4+G4'",
        ));
    }
    Ok(steps)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_string).collect()
    }

    #[test]
    fn notes_by_name_and_number() {
        assert_eq!(parse_note("C4").unwrap(), 60);
        assert_eq!(parse_note("c#4").unwrap(), 61);
        assert_eq!(parse_note("Db4").unwrap(), 61);
        assert_eq!(parse_note("bb2").unwrap(), 46);
        assert_eq!(parse_note("C-1").unwrap(), 0);
        assert_eq!(parse_note("G9").unwrap(), 127);
        assert_eq!(parse_note("64").unwrap(), 64);
        for bad in ["G#9", "H2", "C", "128", ""] {
            assert!(parse_note(bad).is_err(), "{bad}");
        }
        for n in 0..=127 {
            assert_eq!(parse_note(&note_name(n)).unwrap(), n);
        }
    }

    #[test]
    fn commands_make_messages() {
        let one = |s: &str| {
            parse_command(&words(s), 0, DEFAULT_VELOCITY)
                .unwrap()
                .remove(0)
        };
        assert_eq!(one("note-on C4").to_bytes(), [0x90, 60, 100]);
        assert_eq!(one("note-off C4").to_bytes(), [0x80, 60, 64]);
        assert_eq!(
            parse_command(&words("cc 7 100"), 9, 100).unwrap()[0].to_bytes(),
            [0xB9, 7, 100]
        );
        assert_eq!(one("program 5").to_bytes(), [0xC0, 5]);
        assert_eq!(one("bend 0").to_bytes(), [0xE0, 0x00, 0x40]);
        assert_eq!(one("bend -8192").to_bytes(), [0xE0, 0, 0]);
        assert_eq!(one("bend 8191").to_bytes(), [0xE0, 0x7F, 0x7F]);
        assert_eq!(one("aftertouch 30").to_bytes(), [0xD0, 30]);
        assert_eq!(one("aftertouch E4 30").to_bytes(), [0xA0, 64, 30]);
        assert_eq!(
            one("sysex 7e 7f 06 01").to_bytes(),
            [0xF0, 0x7E, 0x7F, 0x06, 0x01, 0xF7]
        );
        assert_eq!(
            one("sysex f0 7e 7f 06 01 f7").to_bytes(),
            [0xF0, 0x7E, 0x7F, 0x06, 0x01, 0xF7]
        );
        assert_eq!(one("song-position 300").to_bytes(), [0xF2, 44, 2]);
        assert_eq!(one("clock").to_bytes(), [0xF8]);
        assert_eq!(
            parse_command(&words("raw 90 3c 64 3e 64 f8"), 0, 100)
                .unwrap()
                .len(),
            3,
            "running status, then a clock"
        );
        for bad in [
            "",
            "note-on",
            "note-on C4 200",
            "cc 7",
            "bend 9000",
            "sysex 7e 80",
            "raw 90 3c",
            "raw 3c",
            "raw 90 3c 64 80",
            "raw f2",
            "clock 1",
            "chord C4",
        ] {
            assert!(parse_command(&words(bad), 0, 100).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_parser_splits_a_stream() {
        let mut p = MidiParser::default();
        // Running status, a clock in the middle of a note, a sysex split over calls, a
        // system common message that cancels running status.
        let mut got = p.feed(&[0x91, 60, 100, 62]);
        got.extend(p.feed(&[0xF8, 90, 0xF0, 0x7E]));
        got.extend(p.feed(&[0x7F, 0xF7, 0xF3, 2, 5]));
        assert_eq!(
            got,
            vec![
                MidiMessage::NoteOn {
                    channel: 1,
                    note: 60,
                    velocity: 100
                },
                MidiMessage::Clock,
                MidiMessage::NoteOn {
                    channel: 1,
                    note: 62,
                    velocity: 90
                },
                MidiMessage::SysEx {
                    data: vec![0xF0, 0x7E, 0x7F, 0xF7],
                    truncated: false
                },
                MidiMessage::SongSelect(2),
                MidiMessage::Undefined(vec![5]),
            ]
        );
        // A status byte breaks off a sysex.
        let got = p.feed(&[0xF0, 1, 2, 0xC0, 7]);
        assert_eq!(
            got,
            vec![
                MidiMessage::SysEx {
                    data: vec![0xF0, 1, 2],
                    truncated: true
                },
                MidiMessage::ProgramChange {
                    channel: 0,
                    program: 7
                }
            ]
        );
        assert!(!p.pending(), "running status alone is not a message begun");
        let bend = p.feed(&[0xE0, 0x00, 0x40]);
        assert_eq!(
            bend,
            vec![MidiMessage::PitchBend {
                channel: 0,
                value: 0
            }]
        );
    }

    #[test]
    fn texts_and_held_notes() {
        let on = MidiMessage::NoteOn {
            channel: 9,
            note: 36,
            velocity: 127,
        };
        assert_eq!(on.text(), "note-on C2 127 channel=10");
        assert_eq!(on.json()["channel"], 10);
        let event = MidiEvent {
            ms: 5,
            port: 2,
            message: on.clone(),
        };
        assert_eq!(event.line(), "note-on C2 127 channel=10 port=2");
        let mut held = BTreeSet::new();
        track_notes(&mut held, 1, &on);
        track_notes(
            &mut held,
            1,
            &MidiMessage::NoteOn {
                channel: 0,
                note: 60,
                velocity: 1,
            },
        );
        assert_eq!(held.len(), 2);
        track_notes(
            &mut held,
            1,
            &MidiMessage::ControlChange {
                channel: 9,
                controller: 123,
                value: 0,
            },
        );
        assert_eq!(held.iter().map(|h| h.note).collect::<Vec<_>>(), vec![60]);
        track_notes(
            &mut held,
            1,
            &MidiMessage::NoteOn {
                channel: 0,
                note: 60,
                velocity: 0,
            },
        );
        assert!(held.is_empty(), "velocity 0 is a note-off");
    }

    #[test]
    fn scores() {
        let steps = parse_score("C4 e4:500, r C4+E4@80+G4:1000", 250, 100).unwrap();
        assert_eq!(steps.len(), 4);
        assert_eq!(
            steps[1],
            Step {
                notes: vec![(64, 100)],
                ms: 500
            }
        );
        assert_eq!(
            steps[2],
            Step {
                notes: vec![],
                ms: 250
            }
        );
        assert_eq!(steps[3].notes, vec![(60, 100), (64, 80), (67, 100)]);
        assert!(parse_score("  ", 250, 100).is_err());
        assert!(parse_score("C4:x", 250, 100).is_err());
        assert!(parse_score("C4@200", 250, 100).is_err());
    }

    #[test]
    fn the_inbox_keeps_the_newest() {
        let mut inbox = MidiInbox::default();
        for ms in 0..(MAX_UNREAD_MESSAGES as u64 + 3) {
            inbox.push(MidiEvent {
                ms,
                port: 1,
                message: MidiMessage::Clock,
            });
        }
        assert_eq!((inbox.len(), inbox.dropped()), (MAX_UNREAD_MESSAGES, 3));
        assert_eq!(inbox.recent().count(), RECENT_MESSAGES);
        assert_eq!(inbox.take(2)[0].ms, 3);

        // Large SysEx messages are bounded by bytes before the count.
        let mut inbox = MidiInbox::default();
        let big = MidiMessage::SysEx {
            data: vec![0; MAX_SYSEX],
            truncated: false,
        };
        let fit = MAX_UNREAD_BYTES / MAX_SYSEX;
        for ms in 0..(fit as u64 + 2) {
            inbox.push(MidiEvent {
                ms,
                port: 1,
                message: big.clone(),
            });
        }
        assert_eq!((inbox.len(), inbox.dropped()), (fit, 2));
        inbox.take(fit);
        inbox.push(MidiEvent {
            ms: 0,
            port: 1,
            message: MidiMessage::Clock,
        });
        assert_eq!(inbox.len(), 1, "taking frees the bytes");
    }
}
