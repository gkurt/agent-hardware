//! Recording the cable as pcapng (draft-ietf-opsawg-pcapng): what Wireshark and tcpdump read.
//! One section, one Ethernet interface with microsecond timestamps, and an enhanced packet
//! block per frame whose flags say which way it went.

use serde_json::{json, Value};
use std::collections::VecDeque;

/// Frames kept, newest first, past which the oldest go: a long recording must not grow the
/// daemon without bound.
const MAX_BYTES: usize = 64 * 1024 * 1024;

/// Which way a frame crossed the cable, as the host's adapter saw it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// The far side sent it, and it reached the host.
    Inbound,
    /// The host sent it.
    Outbound,
}

/// A running recording.
pub(crate) struct Recorder {
    /// The far side's clock and the wall clock at the start, in microseconds.
    start: u64,
    start_wall: u64,
    frames: VecDeque<(u64, Direction, Vec<u8>)>,
    bytes: usize,
    dropped: u64,
}

impl Recorder {
    pub(crate) fn new(now: u64, wall: u64) -> Recorder {
        Recorder {
            start: now,
            start_wall: wall,
            frames: VecDeque::new(),
            bytes: 0,
            dropped: 0,
        }
    }

    pub(crate) fn push(&mut self, now: u64, direction: Direction, frame: &[u8]) {
        let at = self.start_wall + now.saturating_sub(self.start);
        self.bytes += frame.len();
        self.frames.push_back((at, direction, frame.to_vec()));
        while self.bytes > MAX_BYTES {
            let Some((_, _, gone)) = self.frames.pop_front() else {
                break;
            };
            self.bytes -= gone.len();
            self.dropped += 1;
        }
    }

    pub(crate) fn finish(self, now: u64) -> Capture {
        let mut file = section_header();
        file.extend_from_slice(&interface_description());
        for (at, direction, frame) in &self.frames {
            file.extend_from_slice(&enhanced_packet(*at, *direction, frame));
        }
        Capture {
            frames: self.frames.len(),
            bytes: self.bytes,
            dropped: self.dropped,
            micros: now.saturating_sub(self.start),
            pcapng: file,
        }
    }
}

/// A finished recording.
#[derive(Debug, Clone)]
pub struct Capture {
    pub frames: usize,
    /// Bytes of frames kept.
    pub bytes: usize,
    /// The oldest frames let go to keep the recording within its limit.
    pub dropped: u64,
    pub micros: u64,
    pub pcapng: Vec<u8>,
}

impl Capture {
    pub fn summary(&self) -> Value {
        json!({
            "frames": self.frames,
            "bytes": self.bytes,
            "dropped": self.dropped,
            "seconds": (self.micros as f64 / 1e6 * 1000.0).round() / 1000.0,
            "format": "pcapng",
        })
    }
}

fn block(kind: u32, body: &[u8]) -> Vec<u8> {
    let padded = body.len().div_ceil(4) * 4;
    let total = (12 + padded) as u32;
    let mut b = Vec::with_capacity(total as usize);
    b.extend_from_slice(&kind.to_le_bytes());
    b.extend_from_slice(&total.to_le_bytes());
    b.extend_from_slice(body);
    b.resize(8 + padded, 0);
    b.extend_from_slice(&total.to_le_bytes());
    b
}

/// The section header block (§4.1): byte-order magic, version 1.0, length unknown.
fn section_header() -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&0x1A2B_3C4Du32.to_le_bytes());
    body.extend_from_slice(&1u16.to_le_bytes());
    body.extend_from_slice(&0u16.to_le_bytes());
    body.extend_from_slice(&u64::MAX.to_le_bytes());
    block(0x0A0D_0D0A, &body)
}

/// The interface description block (§4.2): link type 1, Ethernet; no snap length; the default
/// timestamp resolution, microseconds.
fn interface_description() -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&1u16.to_le_bytes());
    body.extend_from_slice(&0u16.to_le_bytes());
    body.extend_from_slice(&0u32.to_le_bytes());
    block(1, &body)
}

/// An enhanced packet block (§4.3) with the `epb_flags` option (§4.3.1), whose low two bits
/// are the direction: 1 inbound, 2 outbound.
fn enhanced_packet(micros: u64, direction: Direction, frame: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(32 + frame.len());
    body.extend_from_slice(&0u32.to_le_bytes());
    body.extend_from_slice(&((micros >> 32) as u32).to_le_bytes());
    body.extend_from_slice(&(micros as u32).to_le_bytes());
    body.extend_from_slice(&(frame.len() as u32).to_le_bytes());
    body.extend_from_slice(&(frame.len() as u32).to_le_bytes());
    body.extend_from_slice(frame);
    body.resize(body.len().div_ceil(4) * 4, 0);
    let flags: u32 = match direction {
        Direction::Inbound => 1,
        Direction::Outbound => 2,
    };
    body.extend_from_slice(&2u16.to_le_bytes());
    body.extend_from_slice(&4u16.to_le_bytes());
    body.extend_from_slice(&flags.to_le_bytes());
    body.extend_from_slice(&[0, 0, 0, 0]);
    block(6, &body)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Every block's two lengths agree, and the blocks tile the file exactly.
    #[test]
    fn blocks_tile_the_file() {
        let mut r = Recorder::new(1_000, 1_700_000_000_000_000);
        r.push(1_500, Direction::Outbound, &[0xAA; 61]);
        r.push(2_000, Direction::Inbound, &[0xBB; 64]);
        let capture = r.finish(3_000);
        assert_eq!(capture.frames, 2);
        let file = &capture.pcapng;
        let mut at = 0;
        let mut kinds = Vec::new();
        while at < file.len() {
            let kind = u32::from_le_bytes(file[at..at + 4].try_into().unwrap());
            let len = u32::from_le_bytes(file[at + 4..at + 8].try_into().unwrap()) as usize;
            assert_eq!(len % 4, 0);
            assert_eq!(
                u32::from_le_bytes(file[at + len - 4..at + len].try_into().unwrap()) as usize,
                len
            );
            kinds.push(kind);
            at += len;
        }
        assert_eq!(at, file.len());
        assert_eq!(kinds, [0x0A0D_0D0A, 1, 6, 6]);
    }

    #[test]
    fn the_oldest_frames_go_first() {
        let mut r = Recorder::new(0, 0);
        for _ in 0..3 {
            r.push(0, Direction::Inbound, &vec![0; MAX_BYTES / 2]);
        }
        let capture = r.finish(0);
        assert_eq!((capture.frames, capture.dropped), (2, 1));
    }
}
