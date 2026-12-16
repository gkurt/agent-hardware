//! Scanners: the conditions the agent puts a scanner in, the pages it lays on the glass or
//! stacks in the feeder, and the scans the host made of them.
//!
//! A scanner here speaks eSCL (Mopria's eSCL Technical Specification, the protocol Apple
//! calls AirScan), which `agent-hardware-usb` serves. A page is pixels with a size on the
//! glass, so a scan at any resolution and of any region samples the same paper. Positions
//! and sizes are in eSCL's unit, three-hundredths of an inch.

use crate::{Error, Result};
use serde::Serialize;
use serde_json::{json, Value};
use std::sync::Arc;

/// eSCL's length unit (`ThreeHundredthsOfInches`): this many make an inch.
pub const SCAN_UNITS_PER_INCH: u32 = 300;

/// The glass, and the widest and longest sheet the feeder takes: 8.5 inches (Letter's width)
/// by 11.69 (A4's height), so both sizes fit.
pub const SCAN_BED: [u32; 2] = [2550, 3508];

/// The most pixels a loaded page keeps, 64 million (an A4 page at 900 dpi). Larger pictures
/// are refused, rather than held at gigabytes each.
pub const MAX_PAGE_PIXELS: u64 = 64_000_000;

/// The sheets the document feeder holds.
pub const FEEDER_CAPACITY: usize = 50;

/// The conditions the agent set. With none set the scanner is ready. `jam` and `cover-open`
/// stop the feeder only: the glass still scans. `offline` stops everything.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct ScannerState {
    pub jam: bool,
    pub cover_open: bool,
    pub offline: bool,
}

/// The condition names `scanner` takes, in the order `get` lists them.
pub const SCANNER_CONDITIONS: &[&str] = &["jam", "cover-open", "offline"];

impl ScannerState {
    /// The state after `conditions`: each a name (`jam`, `cover-open`, `offline`) to set it,
    /// `name=off` to clear it, or `ready` to clear them all.
    pub fn with(self, conditions: &[String]) -> Result<ScannerState> {
        if conditions.is_empty() {
            return Err(Error::invalid(
                "name a condition: ready, jam, cover-open or offline (name=off clears one)",
            ));
        }
        let mut next = self;
        for c in conditions {
            let c = c.trim().to_ascii_lowercase();
            let (name, on) = match c.split_once('=') {
                Some((name, "on" | "true" | "1")) => (name.to_string(), true),
                Some((name, "off" | "false" | "0")) => (name.to_string(), false),
                Some((_, v)) => return Err(Error::invalid(format!("'{c}': {v} is not on or off"))),
                None => (c.clone(), true),
            };
            let slot = match name.as_str() {
                "ready" | "idle" | "ok" if on => {
                    next = ScannerState::default();
                    continue;
                }
                "ready" | "idle" | "ok" => return Err(Error::invalid(format!("'{c}': ready clears every condition and cannot be turned off; set a condition instead"))),
                "jam" | "paper-jam" | "adf-jam" => &mut next.jam,
                "cover-open" | "door-open" | "adf-open" | "hatch-open" => &mut next.cover_open,
                "offline" => &mut next.offline,
                _ => {
                    return Err(Error::invalid(format!("unknown scanner condition '{name}'"))
                        .with_details(json!({ "valid": std::iter::once(&"ready").chain(SCANNER_CONDITIONS).collect::<Vec<_>>() })))
                }
            };
            *slot = on;
        }
        Ok(next)
    }

    /// One line for a person, as a scanner's panel shows it.
    pub fn message(&self) -> String {
        let mut parts = Vec::new();
        if self.offline {
            parts.push("Offline");
        }
        if self.jam {
            parts.push("Document feeder jammed");
        }
        if self.cover_open {
            parts.push("Document feeder cover open");
        }
        if parts.is_empty() {
            "Ready".into()
        } else {
            parts.join(", ")
        }
    }
}

/// Where a page is scanned from, by eSCL's `InputSource` names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Tray {
    /// The glass: one page, which stays after each scan.
    Platen,
    /// The automatic document feeder: a stack, each scan taking pages off the top until it is
    /// empty.
    Feeder,
}

/// How the host asked the picture to come, by eSCL's `ColorMode` names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum ColorMode {
    #[serde(rename = "RGB24")]
    Rgb24,
    #[serde(rename = "Grayscale8")]
    Grayscale8,
    /// One bit a pixel: each is black or white.
    #[serde(rename = "BlackAndWhite1")]
    BlackAndWhite1,
}

impl ColorMode {
    pub fn name(self) -> &'static str {
        match self {
            ColorMode::Rgb24 => "RGB24",
            ColorMode::Grayscale8 => "Grayscale8",
            ColorMode::BlackAndWhite1 => "BlackAndWhite1",
        }
    }

    pub fn parse(name: &str) -> Option<ColorMode> {
        match name {
            "RGB24" | "RGB48" => Some(ColorMode::Rgb24),
            "Grayscale8" | "Grayscale16" => Some(ColorMode::Grayscale8),
            "BlackAndWhite1" => Some(ColorMode::BlackAndWhite1),
            _ => None,
        }
    }
}

/// A sheet of paper the scanner holds: its pixels, and its size on the glass.
#[derive(Debug, Clone, PartialEq)]
pub struct ScanPage {
    pub width: u32,
    pub height: u32,
    /// `width * height * 3` bytes, red, green, blue.
    pub rgb: Vec<u8>,
    /// Its width and height on the glass, in three-hundredths of an inch.
    pub size: [u32; 2],
    /// What it is: a file's path, with `#page` for a PDF's pages, `test-page` or `blank`.
    pub source: String,
}

impl ScanPage {
    /// A picture as a page: as large as the glass holds without changing its shape, as a
    /// photo is scaled to fill a sheet. A picture carries no size of its own that the agent
    /// can be expected to have set, so this one rule places every picture.
    pub fn picture(width: u32, height: u32, rgb: Vec<u8>, source: &str) -> Result<ScanPage> {
        Self::check(width, height, &rgb, source)?;
        let [bw, bh] = SCAN_BED;
        // Compare width/height with the bed's in integers: w * bh against h * bw.
        let size = if u64::from(width) * u64::from(bh) >= u64::from(height) * u64::from(bw) {
            [
                bw,
                ((u64::from(bw) * u64::from(height)) / u64::from(width)).max(1) as u32,
            ]
        } else {
            [
                ((u64::from(bh) * u64::from(width)) / u64::from(height)).max(1) as u32,
                bh,
            ]
        };
        Ok(ScanPage {
            width,
            height,
            rgb,
            size,
            source: source.into(),
        })
    }

    /// A page of a known size, three-hundredths of an inch (a PDF page's). One larger than
    /// the glass is shrunk to fit it, keeping its shape.
    pub fn sized(
        width: u32,
        height: u32,
        rgb: Vec<u8>,
        size: [u32; 2],
        source: &str,
    ) -> Result<ScanPage> {
        Self::check(width, height, &rgb, source)?;
        let [bw, bh] = SCAN_BED;
        let [w, h] = [size[0].max(1), size[1].max(1)];
        // The smaller of the two shrink factors, as a ratio, so both sides fit.
        let size = if w <= bw && h <= bh {
            [w, h]
        } else if u64::from(w) * u64::from(bh) >= u64::from(h) * u64::from(bw) {
            [
                bw,
                ((u64::from(h) * u64::from(bw)) / u64::from(w)).max(1) as u32,
            ]
        } else {
            [
                ((u64::from(w) * u64::from(bh)) / u64::from(h)).max(1) as u32,
                bh,
            ]
        };
        Ok(ScanPage {
            width,
            height,
            rgb,
            size,
            source: source.into(),
        })
    }

    fn check(width: u32, height: u32, rgb: &[u8], source: &str) -> Result<()> {
        if width == 0 || height == 0 {
            return Err(Error::invalid(format!("{source} has no pixels")));
        }
        if u64::from(width) * u64::from(height) > MAX_PAGE_PIXELS {
            return Err(Error::invalid(format!("{source} is {width}x{height}: a page holds at most {MAX_PAGE_PIXELS} pixels; scale it down")));
        }
        if rgb.len() as u64 != u64::from(width) * u64::from(height) * 3 {
            return Err(Error::internal(format!(
                "{source}: {} bytes for {width}x{height} RGB",
                rgb.len()
            )));
        }
        Ok(())
    }

    /// A white Letter page, as an empty glass scans with its lid closed.
    pub fn blank() -> ScanPage {
        // 10 dpi is plenty for white: sampling spreads it at any resolution.
        let (w, h) = (85, 110);
        ScanPage {
            width: w,
            height: h,
            rgb: vec![0xFF; (w * h * 3) as usize],
            size: [2550, 3300],
            source: "blank".into(),
        }
    }

    /// The page a scanner holds until the agent loads one: a Letter page at 150 dpi with a
    /// title, colour bars, a grey ramp, an inch grid and a target, so a scan shows at once
    /// whether its colours, levels, region and scale came out right.
    pub fn test_page() -> ScanPage {
        const DPI: u32 = 150;
        let (w, h) = (DPI * 17 / 2, DPI * 11);
        let mut p = Canvas {
            width: w,
            height: h,
            rgb: vec![0xFF; (w * h * 3) as usize],
        };
        let inch = |v: f32| (v * DPI as f32) as u32;
        // A frame a quarter inch in from the edge.
        p.frame(
            inch(0.25),
            inch(0.25),
            w - 2 * inch(0.25),
            h - 2 * inch(0.25),
            4,
            [0, 0, 0],
        );
        p.text(
            inch(0.6),
            inch(0.55),
            6,
            "AGENT-HARDWARE TEST PAGE",
            [0, 0, 0],
        );
        p.text(
            inch(0.6),
            inch(0.95),
            3,
            "ESCL SCANNER - LETTER 8.5 X 11 IN",
            [0x40, 0x40, 0x40],
        );
        // Primary and secondary colours, black and white, each 0.9 inch wide.
        let bars: [[u8; 3]; 8] = [
            [0xFF, 0, 0],
            [0, 0xFF, 0],
            [0, 0, 0xFF],
            [0, 0xFF, 0xFF],
            [0xFF, 0, 0xFF],
            [0xFF, 0xFF, 0],
            [0, 0, 0],
            [0xFF, 0xFF, 0xFF],
        ];
        for (i, c) in bars.iter().enumerate() {
            let x = inch(0.6) + i as u32 * inch(0.9);
            p.fill(x, inch(1.4), inch(0.9), inch(1.0), *c);
        }
        p.frame(inch(0.6), inch(1.4), 8 * inch(0.9), inch(1.0), 2, [0, 0, 0]);
        // A smooth grey ramp, then eleven steps from black to white.
        let (rx, rw) = (inch(0.6), 8 * inch(0.9));
        for x in 0..rw {
            let v = (x * 255 / (rw - 1)) as u8;
            p.fill(rx + x, inch(2.6), 1, inch(0.5), [v, v, v]);
        }
        for s in 0..11u32 {
            let v = (s * 255 / 10) as u8;
            let x0 = rx + s * rw / 11;
            p.fill(
                x0,
                inch(3.2),
                rx + (s + 1) * rw / 11 - x0,
                inch(0.5),
                [v, v, v],
            );
        }
        p.frame(rx, inch(2.6), rw, inch(1.1), 2, [0, 0, 0]);
        // An inch grid over the lower half, numbered along its top and left.
        let (gx, gy, gw, gh) = (inch(0.75), inch(4.5), inch(7.0), inch(6.0));
        for i in 0..=7 {
            p.fill(gx + i * inch(1.0), gy, 2, gh, [0x80, 0x80, 0x80]);
        }
        for i in 0..=6 {
            p.fill(gx, gy + i * inch(1.0), gw + 2, 2, [0x80, 0x80, 0x80]);
        }
        for i in 0..7u32 {
            p.text(
                gx + i * inch(1.0) + 6,
                gy + 6,
                2,
                &(i + 1).to_string(),
                [0x40, 0x40, 0x40],
            );
        }
        for i in 1..6u32 {
            p.text(
                gx + 6,
                gy + i * inch(1.0) + 6,
                2,
                &(i + 1).to_string(),
                [0x40, 0x40, 0x40],
            );
        }
        // A target in the grid's centre: rings a tenth of an inch apart.
        let (cx, cy) = ((gx + gw / 2) as i64, (gy + gh / 2) as i64);
        let ring = i64::from(inch(0.1));
        for y in (cy - 12 * ring)..(cy + 12 * ring) {
            for x in (cx - 12 * ring)..(cx + 12 * ring) {
                let d2 = (x - cx).pow(2) + (y - cy).pow(2);
                let r = (d2 as f64).sqrt() as i64;
                if r < 12 * ring && (r / ring) % 2 == 0 {
                    p.set(x as u32, y as u32, [0, 0, 0]);
                }
            }
        }
        // Solid corner marks, which show where a region's edges fell.
        let m = inch(0.25);
        for (x, y) in [(0, 0), (w - m, 0), (0, h - m), (w - m, h - m)] {
            p.fill(x, y, m, m, [0, 0, 0]);
        }
        ScanPage {
            width: w,
            height: h,
            rgb: p.rgb,
            size: [2550, 3300],
            source: "test-page".into(),
        }
    }

    /// The page as `get` and `scans` show it.
    pub fn summary(&self) -> Value {
        let inches =
            |v: u32| (f64::from(v) / f64::from(SCAN_UNITS_PER_INCH) * 100.0).round() / 100.0;
        json!({ "source": self.source, "pixels": [self.width, self.height], "inches": [inches(self.size[0]), inches(self.size[1])] })
    }
}

/// An RGB picture being drawn, for the test page.
struct Canvas {
    width: u32,
    height: u32,
    rgb: Vec<u8>,
}

impl Canvas {
    fn set(&mut self, x: u32, y: u32, c: [u8; 3]) {
        if x < self.width && y < self.height {
            let i = ((y * self.width + x) * 3) as usize;
            self.rgb[i..i + 3].copy_from_slice(&c);
        }
    }

    fn fill(&mut self, x: u32, y: u32, w: u32, h: u32, c: [u8; 3]) {
        for yy in y..(y + h).min(self.height) {
            for xx in x..(x + w).min(self.width) {
                self.set(xx, yy, c);
            }
        }
    }

    fn frame(&mut self, x: u32, y: u32, w: u32, h: u32, t: u32, c: [u8; 3]) {
        self.fill(x, y, w, t, c);
        self.fill(x, y + h - t, w, t, c);
        self.fill(x, y, t, h, c);
        self.fill(x + w - t, y, t, h, c);
    }

    /// Text in a 5x7 font, each dot `scale` pixels square.
    fn text(&mut self, x: u32, y: u32, scale: u32, s: &str, c: [u8; 3]) {
        for (i, ch) in s.chars().enumerate() {
            let rows = glyph(ch);
            let x0 = x + i as u32 * 6 * scale;
            for (r, bits) in rows.iter().enumerate() {
                for col in 0..5 {
                    if bits & (0x10 >> col) != 0 {
                        self.fill(x0 + col * scale, y + r as u32 * scale, scale, scale, c);
                    }
                }
            }
        }
    }
}

/// A character's rows in the classic 5x7 dot-matrix font, top first, bit 4 leftmost. Others
/// than capitals, digits and `-.:` are blank.
fn glyph(c: char) -> [u8; 7] {
    match c.to_ascii_uppercase() {
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x1E],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'J' => [0x07, 0x02, 0x02, 0x02, 0x02, 0x12, 0x0C],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x11, 0x19, 0x15, 0x13, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x15, 0x0A],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x11, 0x0A, 0x04, 0x04, 0x04],
        'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F],
        '3' => [0x1F, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        '-' => [0, 0, 0, 0x1F, 0, 0, 0],
        '.' => [0, 0, 0, 0, 0, 0x0C, 0x0C],
        ':' => [0, 0x0C, 0x0C, 0, 0x0C, 0x0C, 0],
        _ => [0; 7],
    }
}

/// Where a scan job is, as eSCL's `JobState` (PWG 5108.01's job states).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ScanState {
    /// Created; pages are still to be fetched.
    Processing,
    Completed,
    /// The host deleted it before its last page.
    Canceled,
    /// The scanner stopped it: the feeder jammed, its cover opened or it went offline.
    Aborted,
}

impl ScanState {
    /// The `pwg:JobState` value.
    pub fn escl(self) -> &'static str {
        match self {
            ScanState::Processing => "Processing",
            ScanState::Completed => "Completed",
            ScanState::Canceled => "Canceled",
            ScanState::Aborted => "Aborted",
        }
    }

    pub fn done(self) -> bool {
        match self {
            ScanState::Completed | ScanState::Canceled | ScanState::Aborted => true,
            ScanState::Processing => false,
        }
    }
}

/// One page a scan delivered.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ScannedPage {
    /// The picture's width and height in pixels.
    pub pixels: [u32; 2],
    /// The encoded document's size in bytes.
    pub bytes: u64,
    /// The page it is a scan of (its `source`).
    pub of: String,
    /// Whether the scanner still holds the bytes, to be saved. The oldest go first.
    pub kept: bool,
}

/// One scan job, as `scans` lists it: what the host asked for and what it got.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ScanJob {
    pub id: u32,
    /// Its eSCL id, the last part of its `/eSCL/ScanJobs/<uuid>` URL.
    pub uuid: String,
    pub source: Tray,
    /// The MIME type the host asked for.
    pub format: String,
    pub color_mode: ColorMode,
    /// Dots per inch across and down.
    pub resolution: [u32; 2],
    /// The region asked for, in three-hundredths of an inch: x, y, width, height.
    pub region: [u32; 4],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub intent: Option<String>,
    pub state: ScanState,
    /// Why it was aborted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub pages: Vec<ScannedPage>,
}

/// A scanner: the agent's paper, and what the host scanned.
pub trait Scanner: Send + Sync {
    /// Lay `pages` on the glass (one: the glass holds a sheet) or stack them in the feeder,
    /// replacing what was there. No pages empties the feeder.
    fn load(&self, tray: Tray, pages: Vec<ScanPage>) -> Result<()>;
    /// Every scan job since the scanner was plugged, oldest first.
    fn scans(&self) -> Vec<ScanJob>;
    /// A delivered page as the host received it, if the scanner still holds it.
    fn scanned(&self, job: u32, page: usize) -> Option<Arc<Vec<u8>>>;
}

pub const JPEG: &str = "image/jpeg";
pub const PNG: &str = "image/png";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conditions() {
        let s = ScannerState::default()
            .with(&["jam".into(), "offline".into()])
            .unwrap();
        assert!(s.jam && s.offline && !s.cover_open);
        assert_eq!(s.message(), "Offline, Document feeder jammed");
        let s = s.with(&["jam=off".into()]).unwrap();
        assert!(!s.jam && s.offline);
        assert_eq!(s.with(&["ready".into()]).unwrap(), ScannerState::default());
        assert!(s.with(&["smoke".into()]).is_err());
        assert!(s.with(&[]).is_err());
    }

    #[test]
    fn pictures_fill_the_glass_keeping_their_shape() {
        // Wider than the glass: full width.
        let p = ScanPage::picture(400, 200, vec![0; 400 * 200 * 3], "w").unwrap();
        assert_eq!(p.size, [2550, 1275]);
        // Taller: full height.
        let p = ScanPage::picture(100, 400, vec![0; 100 * 400 * 3], "t").unwrap();
        assert_eq!(p.size, [877, 3508]);
        assert!(ScanPage::picture(0, 1, vec![], "z").is_err());
        // A Legal PDF page (8.5 x 14 in) shrinks to the glass' height.
        let p = ScanPage::sized(10, 10, vec![0; 300], [2550, 4200], "pdf").unwrap();
        assert_eq!(p.size, [2129, 3508]);
        let p = ScanPage::sized(10, 10, vec![0; 300], [1800, 2400], "small").unwrap();
        assert_eq!(p.size, [1800, 2400]);
    }

    #[test]
    fn test_page_has_its_marks() {
        let p = ScanPage::test_page();
        assert_eq!((p.width, p.height, p.size), (1275, 1650, [2550, 3300]));
        let at = |x: u32, y: u32| &p.rgb[((y * p.width + x) * 3) as usize..][..3];
        assert_eq!(at(0, 0), [0, 0, 0], "corner mark");
        assert_eq!(
            at(p.width / 2, 30),
            [0xFF, 0xFF, 0xFF],
            "white between the marks"
        );
        // The first colour bar is red.
        assert_eq!(at(100, 280), [0xFF, 0, 0]);
    }
}
