//! Video for camera devices: the format a camera streams, and frames to stream.
//!
//! Frames are packed YUYV 4:2:2 (YUY2): each pair of pixels is `Y0 U Y1 V`, two bytes a
//! pixel. It is the one uncompressed format every OS's USB video class driver accepts, so
//! frames travel to the backend already in it.

use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoFormat {
    pub width: u16,
    pub height: u16,
    pub fps: u16,
}

impl Default for VideoFormat {
    fn default() -> Self {
        VideoFormat {
            width: 640,
            height: 480,
            fps: 30,
        }
    }
}

impl VideoFormat {
    /// Parse `640x480` and a frame rate.
    pub fn parse(size: Option<&str>, fps: Option<u16>) -> Result<Self> {
        let mut f = VideoFormat::default();
        if let Some(size) = size {
            let (w, h) = size
                .to_ascii_lowercase()
                .split_once('x')
                .and_then(|(w, h)| {
                    Some((w.trim().parse::<u16>().ok()?, h.trim().parse::<u16>().ok()?))
                })
                .ok_or_else(|| Error::invalid(format!("size '{size}' is not WIDTHxHEIGHT")))?;
            f.width = w;
            f.height = h;
        }
        if let Some(fps) = fps {
            f.fps = fps;
        }
        if f.width < 16 || f.height < 16 || f.width > 1920 || f.height > 1080 || f.width % 2 != 0 {
            return Err(Error::invalid(
                "camera size must be 16x16 to 1920x1080, with an even width",
            ));
        }
        if !(1..=60).contains(&f.fps) {
            return Err(Error::invalid("camera fps must be 1 to 60"));
        }
        Ok(f)
    }

    /// Bytes in one YUYV frame.
    pub fn frame_len(&self) -> usize {
        self.width as usize * self.height as usize * 2
    }

    /// Frame interval in the 100 ns units USB video uses.
    pub fn interval_100ns(&self) -> u32 {
        10_000_000 / self.fps as u32
    }
}

/// One YUYV frame of a known format.
pub type Frame = Arc<Vec<u8>>;

/// A built-in source that needs no decoder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pattern {
    /// Seven color bars over a strip with a square that moves one step a frame, so motion
    /// (and a stalled stream) is visible.
    Bars,
    /// One flat color, RGB.
    Color([u8; 3]),
}

impl Pattern {
    /// `bars`, `color:#ff8800`, `color:red`.
    pub fn parse(source: &str) -> Option<Result<Self>> {
        let s = source.trim().to_ascii_lowercase();
        if s == "bars" {
            return Some(Ok(Pattern::Bars));
        }
        let color = s.strip_prefix("color:")?;
        Some(parse_color(color).map(Pattern::Color))
    }

    pub fn name(&self) -> String {
        match self {
            Pattern::Bars => "bars".into(),
            Pattern::Color([r, g, b]) => format!("color:#{r:02x}{g:02x}{b:02x}"),
        }
    }

    /// Frame number `n` of this pattern.
    pub fn render(&self, format: VideoFormat, n: u64) -> Vec<u8> {
        let (w, h) = (format.width as usize, format.height as usize);
        match *self {
            Pattern::Color(rgb) => {
                let [y, u, v] = yuv(rgb);
                [y, u, y, v].repeat(w * h / 2)
            }
            Pattern::Bars => {
                const BARS: [[u8; 3]; 7] = [
                    [192, 192, 192],
                    [192, 192, 0],
                    [0, 192, 192],
                    [0, 192, 0],
                    [192, 0, 192],
                    [192, 0, 0],
                    [0, 0, 192],
                ];
                let strip_top = h * 3 / 4;
                let square = (h - strip_top).min(w / 8).max(2);
                let x0 = (n as usize * 4) % (w - square + 1);
                let mut out = Vec::with_capacity(w * h * 2);
                for row in 0..h {
                    for pair in 0..w / 2 {
                        let x = pair * 2;
                        let rgb = if row < strip_top {
                            BARS[x * 7 / w]
                        } else if (x0..x0 + square).contains(&x) {
                            [255, 255, 255]
                        } else {
                            [16, 16, 16]
                        };
                        let [y, u, v] = yuv(rgb);
                        out.extend_from_slice(&[y, u, y, v]);
                    }
                }
                out
            }
        }
    }
}

fn parse_color(s: &str) -> Result<[u8; 3]> {
    let named = match s {
        "black" => Some([0, 0, 0]),
        "white" => Some([255, 255, 255]),
        "red" => Some([255, 0, 0]),
        "green" => Some([0, 255, 0]),
        "blue" => Some([0, 0, 255]),
        "gray" | "grey" => Some([128, 128, 128]),
        _ => None,
    };
    if let Some(c) = named {
        return Ok(c);
    }
    let hex = s.strip_prefix('#').unwrap_or(s);
    let byte = |i: usize| {
        hex.get(i..i + 2)
            .and_then(|h| u8::from_str_radix(h, 16).ok())
    };
    match (hex.len(), byte(0), byte(2), byte(4)) {
        (6, Some(r), Some(g), Some(b)) => Ok([r, g, b]),
        _ => Err(Error::invalid(format!(
            "'{s}' is not a color (use #rrggbb or a name like red)"
        ))),
    }
}

/// BT.601 limited-range RGB to YUV, the convention USB video and V4L2 assume for YUYV.
pub fn yuv([r, g, b]: [u8; 3]) -> [u8; 3] {
    let (r, g, b) = (r as i32, g as i32, b as i32);
    let y = ((66 * r + 129 * g + 25 * b + 128) >> 8) + 16;
    let u = ((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128;
    let v = ((112 * r - 94 * g - 18 * b + 128) >> 8) + 128;
    [
        y.clamp(0, 255) as u8,
        u.clamp(0, 255) as u8,
        v.clamp(0, 255) as u8,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        assert_eq!(
            VideoFormat::parse(Some("1280x720"), Some(15)).unwrap(),
            VideoFormat {
                width: 1280,
                height: 720,
                fps: 15
            }
        );
        assert!(VideoFormat::parse(Some("641x480"), None).is_err());
        assert!(VideoFormat::parse(Some("big"), None).is_err());
        assert_eq!(VideoFormat::default().interval_100ns(), 333_333);
    }

    #[test]
    fn patterns() {
        let f = VideoFormat {
            width: 64,
            height: 48,
            fps: 30,
        };
        assert_eq!(
            Pattern::parse("color:#ff0000").unwrap().unwrap(),
            Pattern::Color([255, 0, 0])
        );
        assert_eq!(
            Pattern::parse("COLOR:red").unwrap().unwrap().name(),
            "color:#ff0000"
        );
        assert!(Pattern::parse("color:nope").unwrap().is_err());
        assert!(Pattern::parse("/tmp/x.png").is_none());
        for p in [Pattern::Bars, Pattern::Color([1, 2, 3])] {
            assert_eq!(p.render(f, 7).len(), f.frame_len());
        }
        assert_ne!(
            Pattern::Bars.render(f, 0),
            Pattern::Bars.render(f, 1),
            "bars move"
        );
    }

    #[test]
    fn bt601() {
        assert_eq!(yuv([0, 0, 0]), [16, 128, 128]);
        assert_eq!(yuv([255, 255, 255]), [235, 128, 128]);
    }
}
