//! Wireless earbuds: an A2DP sink for what the host plays, and AVRCP for their buttons and
//! volume. A host plays to them as to any Bluetooth headphones.

use super::avdtp::Avdtp;
use super::avrcp::{self, Avrcp};
use super::sdp::Record;
use crate::audio::Tape;
use crate::{Error, ErrorCode, HeadsetButton, Result};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

#[derive(Debug)]
pub struct Earbuds {
    pub avdtp: Avdtp,
    pub avrcp: Avrcp,
    /// The PASS THROUGH operation a held play-pause button sent, which its release repeats.
    held: Option<u8>,
}

impl Earbuds {
    /// Earbuds whose sound goes to `tape`.
    pub fn new(tape: Arc<Mutex<Tape>>) -> Self {
        Earbuds { avdtp: Avdtp::new(tape), avrcp: Avrcp::default(), held: None }
    }

    pub fn records(name: &str) -> Vec<Record> {
        vec![Record::audio_sink(name), Record::av_remote(false), Record::av_remote(true)]
    }

    /// A button pressed (`down`) or released, with the remote control channel open (`avctp`):
    /// what it did, and the AVCTP packets for the host.
    pub fn button(&mut self, button: HeadsetButton, down: bool, avctp: bool) -> Result<(Value, Vec<Vec<u8>>)> {
        let op = match button {
            // Play when nothing plays, pause when something does, as earbuds with one button
            // do: the stream's state says which.
            HeadsetButton::PlayPause => match (down, self.held) {
                (false, Some(op)) => op,
                _ if self.avdtp.streaming() => avrcp::PAUSE,
                _ => avrcp::PLAY,
            },
            HeadsetButton::VolumeUp => avrcp::VOLUME_UP,
            HeadsetButton::VolumeDown => avrcp::VOLUME_DOWN,
            HeadsetButton::Hook | HeadsetButton::Mute | HeadsetButton::Flash => {
                return Err(Error::new(ErrorCode::Unsupported, format!("Bluetooth earbuds have no {} button: they carry music (A2DP), not calls", button.name())));
            }
        };
        if !avctp {
            return Err(Error::new(ErrorCode::NotConnected, "no host has the earbuds' remote control (AVRCP) open: connect them from the host first"));
        }
        let volume = matches!(button, HeadsetButton::VolumeUp | HeadsetButton::VolumeDown);
        // With absolute volume the earbuds keep the volume, and tell the host it changed.
        if volume && self.avrcp.absolute_volume() {
            let packets = if down { self.avrcp.step_volume(button == HeadsetButton::VolumeUp).into_iter().collect() } else { Vec::new() };
            return Ok((json!({ "volume": self.avrcp.observed()["volume"] }), packets));
        }
        if button == HeadsetButton::PlayPause {
            self.held = down.then_some(op);
        }
        let name = match op {
            avrcp::PLAY => "play",
            avrcp::PAUSE => "pause",
            avrcp::VOLUME_UP => "volume-up",
            _ => "volume-down",
        };
        Ok((json!({ "sent": name }), vec![self.avrcp.pass_through(op, down)]))
    }

    pub fn observed(&self) -> Value {
        json!({ "a2dp": self.avdtp.observed(), "avrcp": self.avrcp.observed() })
    }
}
