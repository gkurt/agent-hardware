//! Wireless earbuds: an A2DP sink for what the host plays, AVRCP for their buttons and volume,
//! and the Hands-Free Profile for calls, whose voice goes over SCO. A host plays to them, and
//! calls through them, as through any Bluetooth earbuds. With ear detection, they also speak
//! AirPods' protocol, which tells the host where each earbud is.
//!
//! Everything else here is 48 kHz; call audio is 8 kHz. The microphone's 48 kHz sound is
//! averaged six samples at a time into 8 kHz, and the call's 8 kHz sound is interpolated six
//! times over onto the same tape the music goes to.

use super::aap::{self, Aap};
use super::avdtp::Avdtp;
use super::avrcp::{self, Avrcp};
use super::classic::Kind;
use super::hfp::{self, Hfp};
use super::sdp::Record;
use crate::audio::{Player, Tape};
use crate::{Error, ErrorCode, HeadsetButton, PeripheralBattery, Result, Wear};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

/// The hands-free unit's RFCOMM server channel.
pub const HFP_CHANNEL: u8 = 1;
/// 48 kHz samples to one 8 kHz sample.
const DECIMATION: usize = 6;

/// Payloads for the host, each for the open channel of its kind.
pub(super) type Out = Vec<(Kind, Vec<u8>)>;

/// What earbuds have beyond their sound and buttons, each if they were plugged with it.
#[derive(Debug, Clone, Copy, Default)]
pub struct EarbudsSpec {
    pub battery: Option<PeripheralBattery>,
    pub wear: Option<Wear>,
}

#[derive(Debug)]
pub struct Earbuds {
    pub avdtp: Avdtp,
    pub avrcp: Avrcp,
    pub hfp: Hfp,
    pub aap: Option<Aap>,
    /// The PASS THROUGH operation a held play-pause button sent, which its release repeats.
    held: Option<u8>,
    /// What the microphone hears, and where the speaker's sound goes.
    microphone: Arc<Mutex<Player>>,
    tape: Arc<Mutex<Tape>>,
    /// Whether a call's voice link is up, and the last 8 kHz sample it played, which the next
    /// interpolates from.
    voice: bool,
    last: i16,
    voice_in: u64,
    voice_out: u64,
}

impl Earbuds {
    /// Earbuds named `name`, whose speaker plays onto `tape` and whose microphone hears
    /// `microphone`.
    pub fn new(
        name: &str,
        serial: &str,
        tape: Arc<Mutex<Tape>>,
        microphone: Arc<Mutex<Player>>,
        spec: EarbudsSpec,
    ) -> Self {
        Earbuds {
            avdtp: Avdtp::new(tape.clone()),
            avrcp: Avrcp::default(),
            hfp: Hfp::new(HFP_CHANNEL, spec.battery),
            aap: spec.wear.map(|w| Aap::new(name, serial, w, spec.battery)),
            held: None,
            microphone,
            tape,
            voice: false,
            last: 0,
            voice_in: 0,
            voice_out: 0,
        }
    }

    pub fn records(name: &str, spec: &EarbudsSpec) -> Vec<Record> {
        let mut records = vec![
            Record::audio_sink(name),
            Record::av_remote(false),
            Record::av_remote(true),
            Record::handsfree(HFP_CHANNEL, hfp::SDP_FEATURES),
        ];
        records.extend(
            spec.wear
                .map(|_| Record::vendor(aap::SERVICE, aap::PSM_AAP)),
        );
        records
    }

    /// A button pressed (`down`) or released: what it did, and the payloads for the host.
    /// `avctp` says whether the remote control channel is open.
    pub fn button(
        &mut self,
        button: HeadsetButton,
        down: bool,
        avctp: bool,
    ) -> Result<(Value, Out)> {
        let rfcomm = |frames: Vec<Vec<u8>>| {
            frames
                .into_iter()
                .map(|f| (Kind::Rfcomm, f))
                .collect::<Out>()
        };
        let volume = matches!(button, HeadsetButton::VolumeUp | HeadsetButton::VolumeDown);
        let up = button == HeadsetButton::VolumeUp;
        match button {
            HeadsetButton::Hook | HeadsetButton::Mute | HeadsetButton::Flash => {
                let (done, frames) = self.hfp.button(button, down)?;
                return Ok((done, rfcomm(frames)));
            }
            // During a call the volume buttons set the call's speaker gain (HFP §4.29.2).
            HeadsetButton::VolumeUp | HeadsetButton::VolumeDown
                if self.voice && self.hfp.connected() =>
            {
                let frames = if down {
                    self.hfp.step_volume(up)
                } else {
                    Vec::new()
                };
                return Ok((
                    json!({ "speaker_gain": self.hfp.observed()["speaker_gain"] }),
                    rfcomm(frames),
                ));
            }
            HeadsetButton::VolumeUp | HeadsetButton::VolumeDown | HeadsetButton::PlayPause => {}
        }
        if !avctp {
            return Err(Error::new(ErrorCode::NotConnected, "no host has the earbuds' remote control (AVRCP) open: connect them from the host first"));
        }
        // With absolute volume the earbuds keep the volume, and tell the host it changed.
        if volume && self.avrcp.absolute_volume() {
            let packets = if down {
                self.avrcp
                    .step_volume(up)
                    .into_iter()
                    .map(|p| (Kind::Avctp, p))
                    .collect()
            } else {
                Vec::new()
            };
            return Ok((
                json!({ "volume": self.avrcp.observed()["volume"] }),
                packets,
            ));
        }
        let op = match button {
            // Play when nothing plays, pause when something does, as earbuds with one button
            // do: the stream's state says which.
            _ if volume => {
                if up {
                    avrcp::VOLUME_UP
                } else {
                    avrcp::VOLUME_DOWN
                }
            }
            _ => match (down, self.held) {
                (false, Some(op)) => op,
                _ if self.avdtp.streaming() => avrcp::PAUSE,
                _ => avrcp::PLAY,
            },
        };
        if button == HeadsetButton::PlayPause {
            self.held = down.then_some(op);
        }
        let name = match op {
            avrcp::PLAY => "play",
            avrcp::PAUSE => "pause",
            avrcp::VOLUME_UP => "volume-up",
            _ => "volume-down",
        };
        Ok((
            json!({ "sent": name }),
            vec![(Kind::Avctp, self.avrcp.pass_through(op, down))],
        ))
    }

    /// The battery changed: what goes to the host.
    pub fn set_battery(&mut self, battery: PeripheralBattery) -> Out {
        let aap = self
            .aap
            .as_mut()
            .map(|a| a.set_battery(battery))
            .unwrap_or_default();
        self.hfp
            .set_battery(battery)
            .into_iter()
            .map(|f| (Kind::Rfcomm, f))
            .chain(aap.into_iter().map(|m| (Kind::Aap, m)))
            .collect()
    }

    /// The earbuds moved in or out of the ears: what goes to the host.
    pub fn set_wear(&mut self, wear: Wear) -> Result<Out> {
        let Some(a) = &mut self.aap else {
            return Err(Error::internal("these earbuds have no ear detection"));
        };
        Ok(a.set_wear(wear)
            .into_iter()
            .map(|m| (Kind::Aap, m))
            .collect())
    }

    /// A call's voice link opened, or closed.
    pub fn set_voice(&mut self, on: bool) {
        self.voice = on;
        self.last = 0;
    }

    /// The next `n` samples of the microphone at 8 kHz: silence while muted, though what it
    /// hears goes on, as a muted microphone's surroundings do.
    pub fn voice_in(&mut self, n: usize) -> Vec<i16> {
        let mut heard = vec![0i16; n * DECIMATION];
        self.microphone
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .fill(&mut heard);
        self.voice_in += n as u64;
        if self.hfp.muted() {
            return vec![0; n];
        }
        heard
            .chunks(DECIMATION)
            .map(|c| (c.iter().map(|s| i32::from(*s)).sum::<i32>() / DECIMATION as i32) as i16)
            .collect()
    }

    /// Call audio from the host, at 8 kHz: onto the tape, at 48 kHz in both ears.
    pub fn voice_out(&mut self, samples: &[i16]) {
        let mut pcm = Vec::with_capacity(samples.len() * DECIMATION * 2);
        for &s in samples {
            for k in 1..=DECIMATION as i32 {
                let v = (i32::from(self.last)
                    + (i32::from(s) - i32::from(self.last)) * k / DECIMATION as i32)
                    as i16;
                pcm.extend([v, v]);
            }
            self.last = s;
        }
        self.voice_out += samples.len() as u64;
        self.tape
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(&pcm);
    }

    pub fn observed(&self) -> Value {
        let mut hfp = self.hfp.observed();
        hfp["voice"] = json!({ "connected": self.voice, "samples_in": self.voice_in, "samples_out": self.voice_out });
        let mut o = json!({ "a2dp": self.avdtp.observed(), "avrcp": self.avrcp.observed(), "hfp": hfp, "leds": self.hfp.leds() });
        if let Some(a) = &self.aap {
            o["ear_detection"] = a.observed();
        }
        o
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::Sound;

    #[test]
    fn call_audio_is_resampled_both_ways() {
        let tape = Arc::new(Mutex::new(Tape::default()));
        let microphone = Arc::new(Mutex::new(Player::new(Sound::Tone { hz: 1000.0 })));
        let mut e = Earbuds::new(
            "Earbuds",
            "AH0001-hs1",
            tape.clone(),
            microphone,
            EarbudsSpec::default(),
        );
        e.set_voice(true);
        // A 1 kHz tone at 8 kHz is eight samples a cycle; averaged from 48 kHz it keeps its
        // shape, a little quieter.
        let heard = e.voice_in(16);
        let peak = heard.iter().map(|s| s.abs()).max().unwrap();
        assert!(peak > 6000 && peak < 8200, "peak {peak}");
        assert!(
            heard[..8].iter().map(|s| i32::from(*s)).sum::<i32>().abs() < 200,
            "a whole cycle sums to about nothing"
        );
        tape.lock().unwrap().start(2);
        e.voice_out(&[600, 1200]);
        let r = tape.lock().unwrap().stop().unwrap();
        assert_eq!(r.samples.len(), 2 * 6 * 2);
        assert_eq!(&r.samples[..4], [100, 100, 200, 200]);
        assert_eq!(r.samples[r.samples.len() - 1], 1200);
    }
}
