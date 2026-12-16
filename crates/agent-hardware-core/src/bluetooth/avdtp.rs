//! An A2DP sink's stream endpoint (AVDTP 1.3, A2DP 1.4): the signaling a source uses to find,
//! configure, open and start it, and the media channel its SBC frames arrive on.
//!
//! It has one stream endpoint, SEID 1, an audio sink with SBC. It takes 48 kHz, the rate
//! everything here records at, and 44.1 kHz, which is resampled to it. A sink must take both
//! (A2DP §4.3.2.1), and Windows gives up on one that does not.

use super::resample::Resampler;
use super::sbc::{Decoder, FrameError};
use crate::audio::{Tape, SPEAKER_CHANNELS};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

/// The one stream endpoint's ID.
const SEID: u8 = 1;

/// Signal identifiers (AVDTP §8.5).
const DISCOVER: u8 = 0x01;
const GET_CAPABILITIES: u8 = 0x02;
const SET_CONFIGURATION: u8 = 0x03;
const GET_CONFIGURATION: u8 = 0x04;
const RECONFIGURE: u8 = 0x05;
const OPEN: u8 = 0x06;
const START: u8 = 0x07;
const CLOSE: u8 = 0x08;
const SUSPEND: u8 = 0x09;
const ABORT: u8 = 0x0A;
const SECURITY_CONTROL: u8 = 0x0B;
const GET_ALL_CAPABILITIES: u8 = 0x0C;
const DELAY_REPORT: u8 = 0x0D;

/// Message types (§8.4.1).
const COMMAND: u8 = 0;
const GENERAL_REJECT: u8 = 1;
const ACCEPT: u8 = 2;
const REJECT: u8 = 3;

/// Service categories (§8.21.1).
const MEDIA_TRANSPORT: u8 = 0x01;
const MEDIA_CODEC: u8 = 0x07;

/// Error codes (AVDTP §8.20.6.2; A2DP §5.1.3).
const BAD_ACP_SEID: u8 = 0x12;
const SEP_IN_USE: u8 = 0x13;
const BAD_SERV_CATEGORY: u8 = 0x17;
const BAD_PAYLOAD_FORMAT: u8 = 0x18;
const BAD_STATE: u8 = 0x31;
const INVALID_CODEC_TYPE: u8 = 0xC1;
const INVALID_SAMPLING_FREQUENCY: u8 = 0xC3;
const NOT_SUPPORTED_SAMPLING_FREQUENCY: u8 = 0xC4;
const INVALID_CHANNEL_MODE: u8 = 0xC5;
const INVALID_SUBBANDS: u8 = 0xC7;
const INVALID_ALLOCATION_METHOD: u8 = 0xC9;
const INVALID_MINIMUM_BITPOOL_VALUE: u8 = 0xCB;
const INVALID_MAXIMUM_BITPOOL_VALUE: u8 = 0xCD;
const INVALID_BLOCK_LENGTH: u8 = 0xDD;

/// 44.1 kHz in an SBC codec information element's first octet.
const SBC_44100: u8 = 0x20;
/// The SBC codec information element this sink offers (A2DP §4.3.2): 44.1 and 48 kHz with
/// every channel mode; every block length, both subband counts and both allocation methods; a
/// bitpool of 2 to 53, the high-quality setting A2DP recommends (Table 4.7).
const SBC_CAPABILITIES: [u8; 4] = [SBC_44100 | 0x10 | 0x0F, 0xF0 | 0x0C | 0x03, 2, 53];

/// The stream endpoint's state (§6.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Idle,
    Configured,
    Open,
    Streaming,
}

impl State {
    fn name(self) -> &'static str {
        match self {
            State::Idle => "idle",
            State::Configured => "configured",
            State::Open => "open",
            State::Streaming => "streaming",
        }
    }
}

/// The sink.
#[derive(Debug)]
pub struct Avdtp {
    state: State,
    /// The SBC configuration the source set.
    config: Option<[u8; 4]>,
    decoder: Decoder,
    /// From 44.1 kHz, in a stream at that rate, from its first frame on.
    resampler: Option<Resampler>,
    tape: Arc<Mutex<Tape>>,
    frames: u64,
    bad_frames: u64,
}

impl Avdtp {
    /// A sink whose sound goes to `tape`.
    pub fn new(tape: Arc<Mutex<Tape>>) -> Self {
        Avdtp {
            state: State::Idle,
            config: None,
            decoder: Decoder::default(),
            resampler: None,
            tape,
            frames: 0,
            bad_frames: 0,
        }
    }

    /// Whether a second AVDTP channel would be the media channel: the stream is open and has
    /// none yet (§6.13: the source opens it once OPEN is accepted).
    pub fn wants_media(&self) -> bool {
        self.state == State::Open
    }

    pub fn streaming(&self) -> bool {
        self.state == State::Streaming
    }

    /// The signaling channel closed: the stream ends with it (§6.18).
    pub fn closed(&mut self) {
        self.state = State::Idle;
        self.config = None;
    }

    /// The media channel closed. After CLOSE the stream had ended already, and the host may
    /// have configured the next one; without it, the stream ends here.
    pub fn media_closed(&mut self) {
        if matches!(self.state, State::Open | State::Streaming) {
            self.closed();
        }
    }

    /// One signaling message: the answer. Fragmented messages are not expected, since every
    /// command a source sends fits one packet, and are rejected.
    pub fn signal(&mut self, message: &[u8]) -> Option<Vec<u8>> {
        let &[head, id, ref params @ ..] = message else {
            return None;
        };
        let label = head >> 4;
        if head & 0b11 != COMMAND {
            // Answers to commands this side never sends.
            return None;
        }
        let id = id & 0x3F;
        if head >> 2 & 0b11 != 0 {
            return Some(vec![label << 4 | GENERAL_REJECT, id]);
        }
        let accept = |data: &[u8]| [&[label << 4 | ACCEPT, id][..], data].concat();
        let reject = |data: &[u8]| [&[label << 4 | REJECT, id][..], data].concat();
        let seid = params.first().map(|b| b >> 2);
        Some(match id {
            DISCOVER => {
                // SEID 1, in use once configured; audio (0), sink (TSEP 1) (§8.6.2).
                let in_use = u8::from(self.state != State::Idle) << 1;
                accept(&[SEID << 2 | in_use, 0x08])
            }
            GET_CAPABILITIES | GET_ALL_CAPABILITIES if seid == Some(SEID) => {
                accept(&capabilities(&SBC_CAPABILITIES))
            }
            GET_CAPABILITIES | GET_ALL_CAPABILITIES => reject(&[BAD_ACP_SEID]),
            SET_CONFIGURATION => {
                if seid != Some(SEID) {
                    return Some(reject(&[0, BAD_ACP_SEID]));
                }
                if self.state != State::Idle {
                    return Some(reject(&[0, SEP_IN_USE]));
                }
                match configuration(params.get(2..).unwrap_or_default(), true) {
                    Ok(config) => {
                        self.config = Some(config);
                        self.state = State::Configured;
                        accept(&[])
                    }
                    Err((category, error)) => reject(&[category, error]),
                }
            }
            GET_CONFIGURATION => match (seid, self.config) {
                (Some(SEID), Some(config)) => accept(&capabilities(&config)),
                (Some(SEID), None) => reject(&[BAD_STATE]),
                _ => reject(&[BAD_ACP_SEID]),
            },
            RECONFIGURE => {
                if seid != Some(SEID) {
                    return Some(reject(&[0, BAD_ACP_SEID]));
                }
                if self.state != State::Open {
                    return Some(reject(&[0, BAD_STATE]));
                }
                // Only the codec may change (§8.10.1).
                match configuration(params.get(1..).unwrap_or_default(), false) {
                    Ok(config) => {
                        self.config = Some(config);
                        accept(&[])
                    }
                    Err((category, error)) => reject(&[category, error]),
                }
            }
            OPEN => match (seid, self.state) {
                (Some(SEID), State::Configured) => {
                    self.state = State::Open;
                    accept(&[])
                }
                (Some(SEID), _) => reject(&[BAD_STATE]),
                _ => reject(&[BAD_ACP_SEID]),
            },
            START | SUSPEND => {
                let (from, to) = if id == START {
                    (State::Open, State::Streaming)
                } else {
                    (State::Streaming, State::Open)
                };
                match (seid, self.state) {
                    (Some(SEID), s) if s == from => {
                        self.state = to;
                        self.resampler = None;
                        accept(&[])
                    }
                    (Some(SEID), _) => reject(&[SEID << 2, BAD_STATE]),
                    (Some(other), _) => reject(&[other << 2, BAD_ACP_SEID]),
                    (None, _) => reject(&[0, BAD_ACP_SEID]),
                }
            }
            CLOSE => match (seid, self.state) {
                (Some(SEID), State::Open | State::Streaming) => {
                    self.closed();
                    accept(&[])
                }
                (Some(SEID), _) => reject(&[BAD_STATE]),
                _ => reject(&[BAD_ACP_SEID]),
            },
            // ABORT is always accepted (§8.16).
            ABORT => {
                self.closed();
                accept(&[])
            }
            // No content protection or delay reporting is offered, so neither is configured.
            SECURITY_CONTROL | DELAY_REPORT => reject(&[BAD_STATE]),
            _ => vec![label << 4 | GENERAL_REJECT, id],
        })
    }

    /// One media packet: an RTP header (RFC 3550 §5.1), the SBC payload header (A2DP §4.3.4),
    /// and that many frames, decoded onto the tape.
    pub fn media(&mut self, packet: &[u8]) {
        if self.state != State::Streaming {
            return;
        }
        let Some(&[v, ..]) = packet.first_chunk::<1>() else {
            return;
        };
        // Version 2; CSRCs; an extension header.
        if v >> 6 != 2 {
            self.bad_frames += 1;
            return;
        }
        let mut at = 12 + 4 * usize::from(v & 0x0F);
        if v & 0x10 != 0 {
            let Some(&[_, _, l0, l1]) = packet.get(at..).and_then(|p| p.first_chunk::<4>()) else {
                return;
            };
            at += 4 + 4 * usize::from(u16::from_be_bytes([l0, l1]));
        }
        let Some(&count) = packet.get(at) else { return };
        // Fragmented frames (F set) only happen when one frame exceeds the MTU, which this
        // sink's bitpool never allows.
        if count & 0x80 != 0 {
            self.bad_frames += 1;
            return;
        }
        let slow = self.config.is_some_and(|c| c[0] & SBC_44100 != 0);
        let rate = if slow {
            44_100
        } else {
            crate::audio::SAMPLE_RATE
        };
        let mut data = &packet[at + 1..];
        let mut pcm = Vec::new();
        for _ in 0..count & 0x0F {
            match self.decoder.frame(data) {
                Ok((h, len, samples)) => {
                    data = &data[len..];
                    self.frames += 1;
                    if h.rate() != rate {
                        self.bad_frames += 1;
                        continue;
                    }
                    // A mono stream plays in both ears.
                    if h.channels() == 1 {
                        pcm.extend(samples.iter().flat_map(|s| [*s; SPEAKER_CHANNELS as usize]));
                    } else {
                        pcm.extend(samples);
                    }
                }
                Err(FrameError::NotAFrame | FrameError::Short | FrameError::Crc) => {
                    self.bad_frames += 1;
                    break;
                }
            }
        }
        if slow {
            pcm = self
                .resampler
                .get_or_insert_with(Resampler::default)
                .push(&pcm);
        }
        self.tape
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(&pcm);
    }

    pub fn observed(&self) -> Value {
        json!({
            "state": self.state.name(),
            "codec": self.config.map(|c| sbc_observed(&c)),
            "frames": self.frames,
            "bad_frames": self.bad_frames,
        })
    }
}

/// The service capabilities of a SET_CONFIGURATION or GET_CAPABILITIES answer: media
/// transport, and the SBC codec with `sbc` (§8.21).
fn capabilities(sbc: &[u8; 4]) -> Vec<u8> {
    [&[MEDIA_TRANSPORT, 0, MEDIA_CODEC, 6, 0x00, 0x00][..], sbc].concat()
}

/// Check a configuration's service capabilities: one value of each SBC field, within what
/// this sink offers. With `transport`, media transport must be among them (it is the only
/// other category this sink takes). The SBC element, or the category and error to reject with.
fn configuration(mut caps: &[u8], transport: bool) -> Result<[u8; 4], (u8, u8)> {
    let mut sbc = None;
    let mut has_transport = false;
    while let [category, len, rest @ ..] = caps {
        let len = usize::from(*len);
        let value = rest.get(..len).ok_or((*category, BAD_PAYLOAD_FORMAT))?;
        match *category {
            MEDIA_TRANSPORT if transport && len == 0 => has_transport = true,
            MEDIA_CODEC => {
                // Audio, SBC.
                let &[0x00, 0x00, a, b, min, max] = value else {
                    return Err((MEDIA_CODEC, INVALID_CODEC_TYPE));
                };
                sbc = Some([a, b, min, max]);
            }
            other => return Err((other, BAD_SERV_CATEGORY)),
        }
        caps = &rest[len..];
    }
    let sbc = sbc.ok_or((MEDIA_CODEC, INVALID_CODEC_TYPE))?;
    if transport && !has_transport {
        return Err((MEDIA_TRANSPORT, BAD_SERV_CATEGORY));
    }
    let one = |bits: u8| bits.count_ones() == 1;
    let [a, b, min, max] = sbc;
    let fail = |error| Err((MEDIA_CODEC, error));
    if !one(a & 0xF0) {
        return fail(INVALID_SAMPLING_FREQUENCY);
    }
    if a & 0xF0 & SBC_CAPABILITIES[0] == 0 {
        return fail(NOT_SUPPORTED_SAMPLING_FREQUENCY);
    }
    if !one(a & 0x0F) {
        return fail(INVALID_CHANNEL_MODE);
    }
    if !one(b & 0xF0) {
        return fail(INVALID_BLOCK_LENGTH);
    }
    if !one(b & 0x0C) {
        return fail(INVALID_SUBBANDS);
    }
    if !one(b & 0x03) {
        return fail(INVALID_ALLOCATION_METHOD);
    }
    if min < SBC_CAPABILITIES[2] || min > max {
        return fail(INVALID_MINIMUM_BITPOOL_VALUE);
    }
    if max > SBC_CAPABILITIES[3] {
        return fail(INVALID_MAXIMUM_BITPOOL_VALUE);
    }
    Ok(sbc)
}

/// An SBC configuration, for `observed`.
fn sbc_observed(c: &[u8; 4]) -> Value {
    let pick = |bits: u8, names: &[(u8, &'static str)]| {
        names.iter().find(|(b, _)| bits & b != 0).map(|(_, n)| *n)
    };
    json!({
        "codec": "sbc",
        "sample_rate": pick(c[0], &[(0x80, "16000"), (0x40, "32000"), (0x20, "44100"), (0x10, "48000")]).and_then(|r| r.parse::<u32>().ok()),
        "channel_mode": pick(c[0], &[(0x08, "mono"), (0x04, "dual-channel"), (0x02, "stereo"), (0x01, "joint-stereo")]),
        "blocks": pick(c[1], &[(0x80, "4"), (0x40, "8"), (0x20, "12"), (0x10, "16")]).and_then(|r| r.parse::<u8>().ok()),
        "subbands": pick(c[1], &[(0x08, "4"), (0x04, "8")]).and_then(|r| r.parse::<u8>().ok()),
        "allocation": pick(c[1], &[(0x02, "snr"), (0x01, "loudness")]),
        "bitpool": [c[2], c[3]],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sink() -> (Avdtp, Arc<Mutex<Tape>>) {
        let tape = Arc::new(Mutex::new(Tape::default()));
        (Avdtp::new(tape.clone()), tape)
    }

    /// A command with transaction label 3.
    fn command(a: &mut Avdtp, id: u8, params: &[u8]) -> Vec<u8> {
        a.signal(&[&[0x30, id][..], params].concat())
            .expect("an answer")
    }

    /// Joint stereo, 16 blocks, 8 subbands, loudness, bitpool 2 to 53: what libsbc's fixture
    /// was encoded with.
    const JOINT48: [u8; 4] = [0x11, 0x15, 2, 53];

    fn configure(a: &mut Avdtp) {
        let set = [
            &[SEID << 2, 1 << 2, MEDIA_TRANSPORT, 0, MEDIA_CODEC, 6, 0, 0][..],
            &JOINT48,
        ]
        .concat();
        assert_eq!(
            command(a, SET_CONFIGURATION, &set),
            [0x32, SET_CONFIGURATION]
        );
    }

    #[test]
    fn a_source_finds_and_configures_the_sink() {
        let (mut a, _) = sink();
        assert_eq!(command(&mut a, DISCOVER, &[]), [0x32, DISCOVER, 0x04, 0x08]);
        assert_eq!(
            command(&mut a, GET_ALL_CAPABILITIES, &[0x04]),
            [
                0x32,
                GET_ALL_CAPABILITIES,
                1,
                0,
                7,
                6,
                0,
                0,
                0x3F,
                0xFF,
                2,
                53
            ]
        );
        assert_eq!(
            command(&mut a, GET_CAPABILITIES, &[0x08]),
            [0x33, GET_CAPABILITIES, BAD_ACP_SEID]
        );
        configure(&mut a);
        assert_eq!(
            command(&mut a, DISCOVER, &[]),
            [0x32, DISCOVER, 0x06, 0x08],
            "in use"
        );
        assert_eq!(
            command(&mut a, GET_CONFIGURATION, &[0x04]),
            [&[0x32, GET_CONFIGURATION, 1, 0, 7, 6, 0, 0][..], &JOINT48].concat()
        );
        assert_eq!(a.observed()["codec"]["channel_mode"], "joint-stereo");
        assert_eq!(a.observed()["codec"]["sample_rate"], 48000);
    }

    #[test]
    fn a_configuration_outside_the_capabilities_is_refused() {
        let (mut a, _) = sink();
        let at = |sbc: [u8; 4]| {
            [
                &[SEID << 2, 1 << 2, MEDIA_TRANSPORT, 0, MEDIA_CODEC, 6, 0, 0][..],
                &sbc,
            ]
            .concat()
        };
        // 32 kHz.
        assert_eq!(
            command(&mut a, SET_CONFIGURATION, &at([0x41, 0x15, 2, 53])),
            [
                0x33,
                SET_CONFIGURATION,
                MEDIA_CODEC,
                NOT_SUPPORTED_SAMPLING_FREQUENCY
            ]
        );
        // Two channel modes at once.
        assert_eq!(
            command(&mut a, SET_CONFIGURATION, &at([0x13, 0x15, 2, 53]))[3],
            INVALID_CHANNEL_MODE
        );
        // A bitpool past 53.
        assert_eq!(
            command(&mut a, SET_CONFIGURATION, &at([0x11, 0x15, 2, 64]))[3],
            INVALID_MAXIMUM_BITPOOL_VALUE
        );
        // Content protection is not offered.
        let cp = [
            &[
                SEID << 2,
                1 << 2,
                MEDIA_TRANSPORT,
                0,
                0x04,
                2,
                0x02,
                0x00,
                MEDIA_CODEC,
                6,
                0,
                0,
            ][..],
            &JOINT48,
        ]
        .concat();
        assert_eq!(
            command(&mut a, SET_CONFIGURATION, &cp),
            [0x33, SET_CONFIGURATION, 0x04, BAD_SERV_CATEGORY]
        );
        assert_eq!(a.observed()["state"], "idle");
    }

    #[test]
    fn the_stream_opens_starts_and_records_what_the_source_sends() {
        let (mut a, tape) = sink();
        configure(&mut a);
        assert_eq!(
            command(&mut a, START, &[0x04]),
            [0x33, START, 0x04, BAD_STATE],
            "not open yet"
        );
        assert_eq!(command(&mut a, OPEN, &[0x04]), [0x32, OPEN]);
        assert!(a.wants_media());
        assert_eq!(command(&mut a, START, &[0x04]), [0x32, START]);
        tape.lock().unwrap().start(2);
        // Two packets of four frames each, as PipeWire sends them.
        let sbc = include_bytes!("testdata/joint48.sbc");
        for (n, frames) in sbc.chunks(4 * 119).take(2).enumerate() {
            let mut packet = vec![0x80, 0x60, 0, n as u8, 0, 0, 0, 0, 0, 0, 0, 1, 4];
            packet.extend_from_slice(frames);
            a.media(&packet);
        }
        let recording = tape.lock().unwrap().stop().unwrap();
        assert_eq!(recording.frames(), 8 * 128);
        let expected = include_bytes!("testdata/joint48.pcm");
        let first = i16::from_le_bytes([expected[200], expected[201]]);
        assert!((recording.samples[100] - first).abs() <= 4);
        assert_eq!(a.observed()["frames"], 8);
        assert_eq!(command(&mut a, SUSPEND, &[0x04]), [0x32, SUSPEND]);
        assert_eq!(command(&mut a, CLOSE, &[0x04]), [0x32, CLOSE]);
        assert_eq!(a.observed()["state"], "idle");
    }

    #[test]
    fn unknown_signals_get_a_general_reject() {
        let (mut a, _) = sink();
        assert_eq!(command(&mut a, 0x3E, &[]), [0x31, 0x3E]);
        assert_eq!(
            command(&mut a, DELAY_REPORT, &[0x04, 0, 10]),
            [0x33, DELAY_REPORT, BAD_STATE]
        );
    }
}
