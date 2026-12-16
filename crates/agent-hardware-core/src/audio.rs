//! Audio: what a microphone hears, and what a speaker records.
//!
//! Everything is 48 kHz signed 16-bit, the rate every OS's USB audio driver and audio server
//! takes without resampling. Microphones are mono; speakers are stereo, as nearly everything
//! apps play is. Sound is *pulled*: a microphone asks its [`Player`] for the next samples
//! whenever the host reads it, so a clip starts when something listens and never runs ahead
//! of the listener. A speaker hands what the host plays to its [`Tape`].

use crate::{Error, Result};
use serde::Serialize;
use std::sync::Arc;

pub const SAMPLE_RATE: u32 = 48_000;
/// Frequency of a bare `tone`.
pub const DEFAULT_TONE_HZ: f32 = 440.0;
/// Level of generated tones and noise: -12 dBFS, loud enough to read, short of clipping.
const LEVEL: f64 = 0.25;
/// Channels a speaker plays: left and right, interleaved.
pub const SPEAKER_CHANNELS: u16 = 2;
/// The longest recording kept; what plays after this is dropped. Ten minutes of stereo is
/// 115 MB in memory.
pub const MAX_RECORDING_SECS: u64 = 600;
/// A recording whose peak stays below this is reported as silent.
const SILENCE_DBFS: f32 = -60.0;

/// What a microphone hears.
#[derive(Debug, Clone)]
pub enum Sound {
    Silence,
    Tone {
        hz: f32,
    },
    /// White noise.
    Noise,
    /// Decoded samples, played once (then silence) or looped.
    Clip {
        samples: Arc<Vec<i16>>,
        name: String,
        looped: bool,
    },
}

impl Sound {
    /// Parse a built-in sound: `silence`, `noise`, `tone` or `tone:<hz>`. `None` means the
    /// input is not a built-in sound (so it may be a file).
    pub fn parse(input: &str) -> Option<Result<Sound>> {
        let lower = input.trim().to_ascii_lowercase();
        match lower.as_str() {
            "silence" => return Some(Ok(Sound::Silence)),
            "noise" => return Some(Ok(Sound::Noise)),
            "tone" => {
                return Some(Ok(Sound::Tone {
                    hz: DEFAULT_TONE_HZ,
                }))
            }
            _ => {}
        }
        let hz = lower.strip_prefix("tone:")?;
        Some(match hz.trim_end_matches("hz").parse::<f32>() {
            Ok(hz) if (20.0..=20_000.0).contains(&hz) => Ok(Sound::Tone { hz }),
            _ => Err(Error::invalid(format!(
                "tone frequency '{hz}' must be 20 to 20000 Hz"
            ))),
        })
    }

    pub fn name(&self) -> String {
        match self {
            Sound::Silence => "silence".into(),
            Sound::Noise => "noise".into(),
            Sound::Tone { hz } => format!("tone:{hz}"),
            Sound::Clip { name, .. } => name.clone(),
        }
    }
}

/// How far a clip has played, for `get`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ClipProgress {
    pub played_ms: u64,
    pub duration_ms: u64,
    pub looped: bool,
    /// Played to the end (never, for a looped clip).
    pub done: bool,
}

/// Produces a [`Sound`]'s samples in order.
#[derive(Debug)]
pub struct Player {
    sound: Sound,
    /// Samples produced since the sound started.
    position: u64,
    rng: u32,
}

impl Default for Player {
    fn default() -> Self {
        Player::new(Sound::Silence)
    }
}

impl Player {
    pub fn new(sound: Sound) -> Self {
        Player {
            sound,
            position: 0,
            rng: 0x9E37_79B9,
        }
    }

    /// Switch to `sound`, from its start.
    pub fn play(&mut self, sound: Sound) {
        self.sound = sound;
        self.position = 0;
    }

    pub fn sound(&self) -> &Sound {
        &self.sound
    }

    /// Fill `out` with the next samples.
    pub fn fill(&mut self, out: &mut [i16]) {
        let amplitude = LEVEL * i16::MAX as f64;
        match &self.sound {
            Sound::Silence => out.fill(0),
            Sound::Tone { hz } => {
                let step = *hz as f64 / SAMPLE_RATE as f64;
                for (i, s) in out.iter_mut().enumerate() {
                    // The phase from the absolute position, so long tones don't drift.
                    let phase = ((self.position + i as u64) as f64 * step).fract();
                    *s = (amplitude * (phase * std::f64::consts::TAU).sin()).round() as i16;
                }
            }
            Sound::Noise => {
                for s in out.iter_mut() {
                    // xorshift32: plenty for test noise, and deterministic.
                    self.rng ^= self.rng << 13;
                    self.rng ^= self.rng >> 17;
                    self.rng ^= self.rng << 5;
                    let unit = self.rng as f64 / u32::MAX as f64 * 2.0 - 1.0;
                    *s = (amplitude * unit).round() as i16;
                }
            }
            Sound::Clip {
                samples, looped, ..
            } => {
                let len = samples.len() as u64;
                for (i, s) in out.iter_mut().enumerate() {
                    let at = self.position + i as u64;
                    *s = match (len, looped) {
                        (0, _) => 0,
                        (_, true) => samples[(at % len) as usize],
                        (_, false) => samples.get(at as usize).copied().unwrap_or(0),
                    };
                }
            }
        }
        self.position += out.len() as u64;
    }

    /// Progress through a clip; `None` for generated sounds, which never end.
    pub fn progress(&self) -> Option<ClipProgress> {
        let Sound::Clip {
            samples, looped, ..
        } = &self.sound
        else {
            return None;
        };
        let len = samples.len() as u64;
        let played = if *looped {
            self.position
        } else {
            self.position.min(len)
        };
        let ms = |n: u64| n * 1000 / SAMPLE_RATE as u64;
        Some(ClipProgress {
            played_ms: ms(played),
            duration_ms: ms(len),
            looped: *looped,
            done: !*looped && self.position >= len,
        })
    }
}

/// What a speaker played between `record` and `record --stop`: interleaved samples.
#[derive(Debug, Clone, PartialEq)]
pub struct Recording {
    pub samples: Vec<i16>,
    pub channels: u16,
    /// It reached [`MAX_RECORDING_SECS`] and later sound was dropped.
    pub truncated: bool,
}

/// A recording's measurements, for the `record --stop` reply.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct RecordingSummary {
    pub duration_ms: u64,
    pub sample_rate: u32,
    pub channels: u16,
    /// Loudest sample, in dB relative to full scale; `None` for digital silence.
    pub peak_dbfs: Option<f32>,
    pub rms_dbfs: Option<f32>,
    /// Nothing reached -60 dBFS.
    pub silent: bool,
    pub truncated: bool,
}

/// Full-scale-relative level of a sample magnitude; `None` for zero.
pub fn dbfs(level: f64) -> Option<f32> {
    (level > 0.0).then(|| (20.0 * (level / i16::MAX as f64).log10()) as f32)
}

impl Recording {
    pub fn frames(&self) -> u64 {
        self.samples.len() as u64 / self.channels.max(1) as u64
    }

    pub fn summary(&self) -> RecordingSummary {
        let peak = self
            .samples
            .iter()
            .map(|&s| (s as i32).unsigned_abs())
            .max()
            .unwrap_or(0);
        let rms = if self.samples.is_empty() {
            0.0
        } else {
            (self
                .samples
                .iter()
                .map(|&s| (s as f64).powi(2))
                .sum::<f64>()
                / self.samples.len() as f64)
                .sqrt()
        };
        let peak_dbfs = dbfs(peak as f64);
        RecordingSummary {
            duration_ms: self.frames() * 1000 / SAMPLE_RATE as u64,
            sample_rate: SAMPLE_RATE,
            channels: self.channels,
            peak_dbfs,
            rms_dbfs: dbfs(rms),
            silent: peak_dbfs.is_none_or(|p| p < SILENCE_DBFS),
            truncated: self.truncated,
        }
    }

    /// The recording as a WAV file: a RIFF header and 16-bit PCM (the canonical 44-byte
    /// layout of the Microsoft WAVE format, `WAVE_FORMAT_PCM`).
    pub fn wav(&self) -> Vec<u8> {
        let data_len = (self.samples.len() * 2) as u32;
        let block_align = self.channels * 2;
        let mut w = Vec::with_capacity(44 + data_len as usize);
        w.extend_from_slice(b"RIFF");
        w.extend_from_slice(&(36 + data_len).to_le_bytes());
        w.extend_from_slice(b"WAVEfmt ");
        w.extend_from_slice(&16u32.to_le_bytes());
        w.extend_from_slice(&1u16.to_le_bytes()); // PCM
        w.extend_from_slice(&self.channels.to_le_bytes());
        w.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
        w.extend_from_slice(&(SAMPLE_RATE * block_align as u32).to_le_bytes());
        w.extend_from_slice(&block_align.to_le_bytes());
        w.extend_from_slice(&16u16.to_le_bytes());
        w.extend_from_slice(b"data");
        w.extend_from_slice(&data_len.to_le_bytes());
        for s in &self.samples {
            w.extend_from_slice(&s.to_le_bytes());
        }
        w
    }
}

/// Where a speaker puts what it plays while a recording runs.
#[derive(Debug, Default)]
pub struct Tape {
    recording: Option<Recording>,
}

impl Tape {
    /// Start a new recording, discarding any running one.
    pub fn start(&mut self, channels: u16) {
        self.recording = Some(Recording {
            samples: Vec::new(),
            channels,
            truncated: false,
        });
    }

    /// End the recording, if one is running.
    pub fn stop(&mut self) -> Option<Recording> {
        self.recording.take()
    }

    pub fn recording(&self) -> Option<&Recording> {
        self.recording.as_ref()
    }

    /// Append interleaved samples, if recording.
    pub fn push(&mut self, samples: &[i16]) {
        let Some(r) = self.recording.as_mut() else {
            return;
        };
        let limit = (MAX_RECORDING_SECS * SAMPLE_RATE as u64 * r.channels as u64) as usize;
        let room = limit.saturating_sub(r.samples.len());
        if samples.len() > room {
            r.truncated = true;
        }
        r.samples
            .extend_from_slice(&samples[..samples.len().min(room)]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tape_records_only_while_running() {
        let mut tape = Tape::default();
        tape.push(&[1, 2]);
        assert!(tape.stop().is_none());
        tape.start(2);
        tape.push(&[i16::MAX, -i16::MAX, 0, 0]);
        let r = tape.stop().unwrap();
        assert_eq!((r.frames(), r.truncated), (2, false));
        let s = r.summary();
        assert_eq!(s.peak_dbfs, Some(0.0));
        assert!(
            (s.rms_dbfs.unwrap() + 3.01).abs() < 0.01,
            "half full-scale power is -3 dB"
        );
        assert!(!s.silent);
        assert!(
            Recording {
                samples: vec![0; 96],
                channels: 2,
                truncated: false
            }
            .summary()
            .silent
        );

        let wav = r.wav();
        assert_eq!(wav.len(), 44 + 8);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(u32::from_le_bytes([wav[4], wav[5], wav[6], wav[7]]), 36 + 8);
        assert_eq!(u16::from_le_bytes([wav[22], wav[23]]), 2, "channels");
        assert_eq!(
            u32::from_le_bytes([wav[28], wav[29], wav[30], wav[31]]),
            192_000,
            "byte rate"
        );
        assert_eq!(&wav[44..46], &i16::MAX.to_le_bytes());
    }

    #[test]
    fn parse_sounds() {
        assert!(matches!(Sound::parse("silence"), Some(Ok(Sound::Silence))));
        assert!(matches!(Sound::parse("Tone"), Some(Ok(Sound::Tone { hz })) if hz == 440.0));
        assert!(
            matches!(Sound::parse("tone:1000hz"), Some(Ok(Sound::Tone { hz })) if hz == 1000.0)
        );
        assert!(Sound::parse("tone:5").unwrap().is_err());
        assert!(Sound::parse("/tmp/a.wav").is_none());
        assert_eq!(Sound::Tone { hz: 1000.0 }.name(), "tone:1000");
    }

    #[test]
    fn tone_has_its_frequency() {
        // 1 kHz at 48 kHz: 48 samples a cycle, so 2 rising zero crossings in 96 samples.
        let mut p = Player::new(Sound::Tone { hz: 1000.0 });
        let mut out = [0i16; 96];
        p.fill(&mut out);
        let rising = out.windows(2).filter(|w| w[0] < 0 && w[1] >= 0).count();
        assert_eq!(
            rising, 1,
            "one crossing inside the window, one at its edges"
        );
        assert_eq!(out[0], 0);
        assert_eq!(
            out[12],
            (LEVEL * i16::MAX as f64).round() as i16,
            "peak a quarter cycle in"
        );
        // Continuing picks up the phase where it stopped.
        let mut next = [0i16; 12];
        p.fill(&mut next);
        assert_eq!(next[0], 0);
    }

    #[test]
    fn clip_plays_once_then_silence() {
        let samples = Arc::new(vec![7i16; 48_000]);
        let mut p = Player::new(Sound::Clip {
            samples: samples.clone(),
            name: "a".into(),
            looped: false,
        });
        let mut out = vec![0i16; 36_000];
        p.fill(&mut out);
        assert_eq!(
            p.progress().unwrap(),
            ClipProgress {
                played_ms: 750,
                duration_ms: 1000,
                looped: false,
                done: false
            }
        );
        p.fill(&mut out);
        assert_eq!(out[11_999], 7);
        assert_eq!(out[12_000], 0);
        assert!(p.progress().unwrap().done);

        p.play(Sound::Clip {
            samples,
            name: "a".into(),
            looped: true,
        });
        p.fill(&mut out);
        p.fill(&mut out);
        assert!(out.iter().all(|&s| s == 7));
        let progress = p.progress().unwrap();
        assert!(!progress.done && progress.played_ms == 1500);
    }
}
