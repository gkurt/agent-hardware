//! Printers: the conditions the agent puts a printer in, the jobs the host sent it, and the
//! raster formats a job can be turned into pictures from.
//!
//! A printer takes documents in the formats IPP Everywhere names (PWG 5100.14): PDF, PWG
//! Raster (PWG 5102.4) and Apple Raster (URF, the format AirPrint sends). Raster pages are
//! decoded here, so the daemon can save each as a PNG the agent can look at. PDF is kept as
//! the PDF it is: rendering it would need a PDF interpreter, which this crate does not hold.

use crate::{find, Error, Result, ScannerState};
use serde::Serialize;
use serde_json::json;
use std::sync::Arc;

/// The conditions the agent set. With none set the printer is ready (idle, or processing a
/// job). `toner_low` is a warning: the printer goes on printing. The others stop it, as each
/// stops a real printer, and jobs wait until the agent clears them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct PrinterState {
    pub out_of_paper: bool,
    pub jam: bool,
    pub offline: bool,
    pub toner_low: bool,
    /// The scanner's conditions, on a printer plugged with `--scanner` (a multifunction
    /// printer); `printer` leaves them alone and `scanner` sets them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scanner: Option<ScannerState>,
}

/// The condition names `printer` takes, in the order `get` lists them.
pub const PRINTER_CONDITIONS: &[&str] = &["out-of-paper", "jam", "offline", "toner-low"];

impl PrinterState {
    /// The state after `conditions`: each a name (`out-of-paper`, `jam`, `offline`,
    /// `toner-low`) to set it, `name=off` to clear it, or `ready` to clear them all.
    pub fn with(self, conditions: &[String]) -> Result<PrinterState> {
        if conditions.is_empty() {
            return Err(Error::invalid("name a condition: ready, out-of-paper, jam, offline or toner-low (name=off clears one)"));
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
                    next = PrinterState { scanner: next.scanner, ..PrinterState::default() };
                    continue;
                }
                "ready" | "idle" | "ok" => return Err(Error::invalid(format!("'{c}': ready clears every condition and cannot be turned off; set a condition instead"))),
                "out-of-paper" | "paper-out" | "no-paper" | "media-empty" => &mut next.out_of_paper,
                "jam" | "paper-jam" | "media-jam" => &mut next.jam,
                "offline" => &mut next.offline,
                "toner-low" | "low-toner" => &mut next.toner_low,
                _ => {
                    return Err(Error::invalid(format!("unknown printer condition '{name}'"))
                        .with_details(json!({ "valid": std::iter::once(&"ready").chain(PRINTER_CONDITIONS).collect::<Vec<_>>() })))
                }
            };
            *slot = on;
        }
        Ok(next)
    }

    /// Whether the printer has stopped: it takes jobs, but prints none until cleared.
    pub fn stopped(&self) -> bool {
        self.out_of_paper || self.jam || self.offline
    }

    /// The conditions as IPP `printer-state-reasons` keywords (RFC 8011 §5.4.12, with the
    /// `-error` and `-warning` suffixes of §5.4.12 and CUPS' `offline-report`), `none` when
    /// there are none.
    pub fn reasons(&self) -> Vec<&'static str> {
        let mut r = Vec::new();
        if self.out_of_paper {
            r.push("media-empty-error");
            r.push("media-needed-error");
        }
        if self.jam {
            r.push("media-jam-error");
        }
        if self.offline {
            r.push("offline-report");
        }
        if self.toner_low {
            r.push("toner-low-warning");
        }
        if r.is_empty() {
            r.push("none");
        }
        r
    }

    /// One line for a person, as a printer's panel shows it.
    pub fn message(&self) -> String {
        let mut parts = Vec::new();
        if self.out_of_paper {
            parts.push("Out of paper");
        }
        if self.jam {
            parts.push("Paper jam");
        }
        if self.offline {
            parts.push("Offline");
        }
        if self.toner_low {
            parts.push("Toner low");
        }
        if parts.is_empty() {
            "Ready".into()
        } else {
            parts.join(", ")
        }
    }
}

/// Where a job is, as IPP's `job-state` (RFC 8011 §5.3.7). A job the printer received while
/// stopped waits in `processing-stopped` until the agent clears the condition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum JobState {
    /// Created (Create-Job) and waiting for its document.
    Pending,
    ProcessingStopped,
    Canceled,
    Aborted,
    Completed,
}

impl JobState {
    /// The `job-state` enum value.
    pub fn ipp(self) -> i32 {
        match self {
            JobState::Pending => 3,
            JobState::ProcessingStopped => 6,
            JobState::Canceled => 7,
            JobState::Aborted => 8,
            JobState::Completed => 9,
        }
    }

    /// Whether the job is over: it will not change again.
    pub fn done(self) -> bool {
        match self {
            JobState::Canceled | JobState::Aborted | JobState::Completed => true,
            JobState::Pending | JobState::ProcessingStopped => false,
        }
    }
}

/// How the job reached the printer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PrintChannel {
    /// An IPP request, over IPP-over-USB or the network.
    Ipp,
    /// Bytes written to the printer's raw (bidirectional) interface: what a driver that talks
    /// to the printer as a stream sends, such as Linux's usblp or Windows' usbprint.
    Raw,
}

/// One job, as `jobs` lists it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PrintJob {
    pub id: u32,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    /// The document's MIME type: as the host named it, or as sniffed from its first bytes when
    /// it named none (`application/octet-stream`) or sent it raw.
    pub format: String,
    /// Pages in the document: counted from a raster's page headers, or from a PDF's page
    /// objects. `None` when they cannot be counted (a PDF whose pages are in compressed object
    /// streams, a format this crate does not read).
    pub pages: Option<u32>,
    /// The document's size in bytes.
    pub bytes: u64,
    pub state: JobState,
    pub channel: PrintChannel,
    /// Whether the document is still held, to be saved. The oldest go first once the printer
    /// holds more than it keeps.
    pub kept: bool,
}

/// A printer: what the host printed on it.
pub trait Printer: Send + Sync {
    /// Every job since the printer was plugged, oldest first.
    fn jobs(&self) -> Vec<PrintJob>;
    /// A job's document as the host sent it, if the printer still holds it.
    fn document(&self, id: u32) -> Option<Arc<Vec<u8>>>;
}

pub const PDF: &str = "application/pdf";
pub const PWG_RASTER: &str = "image/pwg-raster";
pub const URF: &str = "image/urf";
pub const POSTSCRIPT: &str = "application/postscript";
pub const PCL: &str = "application/vnd.hp-pcl";
pub const OCTET_STREAM: &str = "application/octet-stream";

/// The document's format from its first bytes, as a printer's auto-sensing does.
pub fn sniff(data: &[u8]) -> &'static str {
    // A PJL wrapper (`ESC%-12345X@PJL ...`) comes before the language it switches to.
    let body = if data.starts_with(b"\x1b%-12345X") {
        pjl_body(data)
    } else {
        data
    };
    let starts = |p: &[u8]| body.starts_with(p);
    if starts(b"%PDF-") {
        PDF
    } else if starts(b"RaS2") {
        PWG_RASTER
    } else if starts(b"UNIRAST\0") {
        URF
    } else if starts(b"%!") {
        POSTSCRIPT
    } else if starts(b"\x1bE") || starts(b"\x1b%") || starts(b"\x1b&") || starts(b"\x1b*") {
        PCL
    } else {
        OCTET_STREAM
    }
}

/// What follows a PJL job header: the first line that is not a PJL command.
fn pjl_body(data: &[u8]) -> &[u8] {
    let mut rest = &data[9..];
    loop {
        if rest.starts_with(b"@PJL") || rest.starts_with(b"\r") || rest.starts_with(b"\n") {
            match rest.iter().position(|&b| b == b'\n') {
                Some(n) => rest = &rest[n + 1..],
                None => return &[],
            }
        } else {
            return rest;
        }
    }
}

/// The pages in a document, where they can be counted without rendering it.
pub fn count_pages(format: &str, data: &[u8]) -> Option<u32> {
    match format {
        PWG_RASTER | URF => walk(format, data, false, |_| Ok(())).ok(),
        PDF => pdf_pages(data),
        _ => None,
    }
}

/// A PDF's page objects (`/Type /Page`, ISO 32000-1 §7.7.3.3), counted in its uncompressed
/// text. Pages in compressed object streams (§7.5.7) are not seen, so none found is `None`,
/// not 0.
fn pdf_pages(data: &[u8]) -> Option<u32> {
    let mut n = 0u32;
    let mut i = 0;
    while let Some(at) = find(&data[i..], b"/Type") {
        let mut j = i + at + 5;
        while data.get(j).is_some_and(|b| b.is_ascii_whitespace()) {
            j += 1;
        }
        if data[j..].starts_with(b"/Page")
            && !data.get(j + 5).is_some_and(|b| b.is_ascii_alphanumeric())
        {
            n += 1;
        }
        i = j;
    }
    (n > 0).then_some(n)
}

/// One decoded raster page: 8-bit RGB, top row first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RasterPage {
    pub width: u32,
    pub height: u32,
    /// Dots per inch, across and down.
    pub dpi: [u32; 2],
    pub rgb: Vec<u8>,
}

/// The largest page decoded: 600 dpi on A3 (7016 x 9921). A header claiming more is refused
/// rather than allocated.
const MAX_PIXELS: u64 = 7016 * 9921;

/// Decode each page of a PWG Raster or Apple Raster document, in order, handing each to
/// `page`. Returns how many pages there were.
pub fn raster_pages(
    format: &str,
    data: &[u8],
    page: impl FnMut(RasterPage) -> Result<()>,
) -> Result<u32> {
    walk(format, data, true, page)
}

/// How a raster's pixels are laid out.
#[derive(Debug, Clone, Copy)]
struct Layout {
    width: u32,
    height: u32,
    dpi: [u32; 2],
    /// Bits a sample: 1, 8 or 16.
    bits: u32,
    /// Samples a pixel: 1 (gray or black), 3 (RGB) or 4 (CMYK).
    colors: u32,
    space: Space,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Space {
    /// 0 is black.
    White,
    /// 0 is white: ink.
    Black,
    Rgb,
    Cmyk,
}

impl Layout {
    /// Bytes one pixel takes in the compressed stream's units: a whole pixel for 8 and 16
    /// bits; a byte (eight pixels) for 1 bit, as cupsRasterReadPixels counts.
    fn unit(&self) -> usize {
        ((self.bits * self.colors) as usize).div_ceil(8)
    }

    fn line_bytes(&self) -> usize {
        (self.width as usize * (self.bits * self.colors) as usize).div_ceil(8)
    }

    /// The byte that means white, which the 128 code fills the rest of a line with.
    fn white(&self) -> u8 {
        match self.space {
            Space::White | Space::Rgb => 0xFF,
            Space::Black | Space::Cmyk => 0x00,
        }
    }

    fn check(&self, what: &str) -> Result<()> {
        if self.width == 0
            || self.height == 0
            || u64::from(self.width) * u64::from(self.height) > MAX_PIXELS
        {
            return Err(Error::invalid(format!(
                "{what} page of {}x{} pixels is empty or too large",
                self.width, self.height
            )));
        }
        if !matches!(
            (self.bits, self.colors),
            (1, 1) | (8, 1) | (8, 3) | (8, 4) | (16, 1) | (16, 3) | (16, 4)
        ) {
            return Err(Error::invalid(format!(
                "{what} with {} bits for each of {} colors is not decoded",
                self.bits, self.colors
            )));
        }
        Ok(())
    }

    /// One decoded line as 8-bit RGB.
    fn rgb_line(&self, line: &[u8], out: &mut Vec<u8>) {
        let w = self.width as usize;
        let sample = |i: usize| -> u8 {
            match self.bits {
                16 => line[i * 2],
                _ => line[i],
            }
        };
        for x in 0..w {
            let rgb = match (self.bits, self.space) {
                (1, Space::White) => {
                    let v = if line[x / 8] & (0x80 >> (x % 8)) != 0 {
                        0xFF
                    } else {
                        0
                    };
                    [v; 3]
                }
                (1, _) => {
                    let v = if line[x / 8] & (0x80 >> (x % 8)) != 0 {
                        0
                    } else {
                        0xFF
                    };
                    [v; 3]
                }
                (_, Space::White) => [sample(x); 3],
                (_, Space::Black) => [255 - sample(x); 3],
                (_, Space::Rgb) => [sample(x * 3), sample(x * 3 + 1), sample(x * 3 + 2)],
                (_, Space::Cmyk) => {
                    let [c, m, y, k] = [
                        sample(x * 4),
                        sample(x * 4 + 1),
                        sample(x * 4 + 2),
                        sample(x * 4 + 3),
                    ]
                    .map(u32::from);
                    let ch = |v: u32| (255 - (v + k).min(255)) as u8;
                    [ch(c), ch(m), ch(y)]
                }
            };
            out.extend_from_slice(&rgb);
        }
    }
}

fn be32(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

/// The PWG Raster page header's fields this reads (PWG 5102.4 §4.3, the layout of CUPS'
/// `cups_page_header2_t`): HWResolution at 276, cupsWidth 372, cupsHeight 376,
/// cupsBitsPerColor 384, cupsBitsPerPixel 388, cupsBytesPerLine 392, cupsColorOrder 396 and
/// cupsColorSpace 400, big-endian. The header is 1796 bytes.
const PWG_HEADER: usize = 1796;

fn pwg_layout(h: &[u8]) -> Result<Layout> {
    let bits = be32(h, 384);
    let bpp = be32(h, 388);
    if be32(h, 396) != 0 {
        return Err(Error::invalid(
            "PWG raster that is not chunky (cupsColorOrder 0) is not decoded",
        ));
    }
    // cupsColorSpace values (PWG 5102.4 Table 7): 0 W, 1 RGB, 3 K, 6 CMYK, 18 sGray, 19 sRGB,
    // 20 AdobeRGB.
    let space = match be32(h, 400) {
        0 | 18 => Space::White,
        3 => Space::Black,
        1 | 19 | 20 => Space::Rgb,
        6 => Space::Cmyk,
        other => {
            return Err(Error::invalid(format!(
                "PWG raster color space {other} is not decoded"
            )))
        }
    };
    let colors = bpp.checked_div(bits).unwrap_or(0);
    let layout = Layout {
        width: be32(h, 372),
        height: be32(h, 376),
        dpi: [be32(h, 276), be32(h, 280)],
        bits,
        colors,
        space,
    };
    layout.check("a PWG raster")?;
    if be32(h, 392) as usize != layout.line_bytes() {
        return Err(Error::invalid(
            "a PWG raster page's cupsBytesPerLine does not match its width",
        ));
    }
    Ok(layout)
}

/// An Apple Raster page header (32 bytes, big-endian): bits a pixel at 0, color space at 1,
/// duplex 2, quality 3, width at 12, height 16, resolution 20. Color spaces, as CUPS reads
/// them: 0 sGray, 1 sRGB, 2 CIELab, 3 AdobeRGB, 4 W, 5 RGB, 6 CMYK.
const URF_HEADER: usize = 32;

fn urf_layout(h: &[u8]) -> Result<Layout> {
    let bpp = u32::from(h[0]);
    let space = match h[1] {
        0 | 4 => Space::White,
        1 | 3 | 5 => Space::Rgb,
        6 => Space::Cmyk,
        other => {
            return Err(Error::invalid(format!(
                "Apple raster color space {other} is not decoded"
            )))
        }
    };
    let colors = match space {
        Space::White | Space::Black => 1,
        Space::Rgb => 3,
        Space::Cmyk => 4,
    };
    let dpi = be32(h, 20);
    let layout = Layout {
        width: be32(h, 12),
        height: be32(h, 16),
        dpi: [dpi, dpi],
        bits: bpp / colors,
        colors,
        space,
    };
    if layout.bits * colors != bpp {
        return Err(Error::invalid(format!(
            "Apple raster with {bpp} bits a pixel is not decoded"
        )));
    }
    layout.check("an Apple raster")?;
    Ok(layout)
}

/// Walk a raster document page by page, decoding pixels only when `pixels` is set.
fn walk(
    format: &str,
    data: &[u8],
    pixels: bool,
    mut page: impl FnMut(RasterPage) -> Result<()>,
) -> Result<u32> {
    let truncated = || Error::invalid("the raster document ends inside a page");
    type Header = fn(&[u8]) -> Result<Layout>;
    let (mut at, header_len, layout): (usize, usize, Header) = match format {
        // The sync word "RaS2" (PWG 5102.4 §4.2), then pages.
        PWG_RASTER if data.starts_with(b"RaS2") => (4, PWG_HEADER, pwg_layout),
        // "UNIRAST\0" and a 4-byte page count, then pages.
        URF if data.starts_with(b"UNIRAST\0") && data.len() >= 12 => (12, URF_HEADER, urf_layout),
        _ => return Err(Error::invalid(format!("not a {format} document"))),
    };
    let mut pages = 0;
    while at < data.len() {
        let header = data.get(at..at + header_len).ok_or_else(truncated)?;
        let l = layout(header)?;
        at += header_len;
        let mut rgb = Vec::new();
        if pixels {
            rgb.reserve(l.width as usize * l.height as usize * 3);
        }
        at = decode_page(&l, data, at, pixels.then_some(&mut rgb)).ok_or_else(truncated)?;
        pages += 1;
        if pixels {
            page(RasterPage {
                width: l.width,
                height: l.height,
                dpi: l.dpi,
                rgb,
            })?;
        }
    }
    Ok(pages)
}

/// Decode one page's lines, from `at`; the offset after them. Both formats compress alike
/// (PWG 5102.4 §4.4, and CUPS' Apple raster): each group of lines starts with a repeat count
/// (lines - 1); then each run is a byte `n` and pixels: `n` 0..127 repeats the next pixel
/// n + 1 times, 129..255 copies 257 - n pixels, and 128 fills the rest of the line with white.
fn decode_page(
    l: &Layout,
    data: &[u8],
    mut at: usize,
    mut rgb: Option<&mut Vec<u8>>,
) -> Option<usize> {
    let unit = l.unit();
    let line_len = l.line_bytes();
    let mut line = vec![0u8; line_len];
    let mut y = 0u32;
    while y < l.height {
        let repeat = u32::from(*data.get(at)?) + 1;
        at += 1;
        let mut x = 0;
        while x < line_len {
            let n = *data.get(at)?;
            at += 1;
            match n {
                0..=127 => {
                    let px = data.get(at..at + unit)?;
                    at += unit;
                    for _ in 0..=n {
                        let end = (x + unit).min(line_len);
                        line[x..end].copy_from_slice(&px[..end - x]);
                        x = end;
                        if x == line_len {
                            break;
                        }
                    }
                }
                128 => {
                    line[x..].fill(l.white());
                    x = line_len;
                }
                _ => {
                    let len = ((257 - n as usize) * unit).min(line_len - x);
                    // The run's bytes are all in the stream even if the line ends first.
                    let src = data.get(at..at + (257 - n as usize) * unit)?;
                    line[x..x + len].copy_from_slice(&src[..len]);
                    at += src.len();
                    x += len;
                }
            }
        }
        let lines = repeat.min(l.height - y);
        if let Some(out) = rgb.as_deref_mut() {
            let start = out.len();
            l.rgb_line(&line, out);
            for _ in 1..lines {
                out.extend_from_within(start..start + l.width as usize * 3);
            }
        }
        y += lines;
    }
    Some(at)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conditions() {
        let s = PrinterState::default();
        assert!(!s.stopped());
        assert_eq!(s.reasons(), ["none"]);
        let s = s
            .with(&["out-of-paper".into(), "toner-low".into()])
            .unwrap();
        assert!(s.stopped());
        assert_eq!(
            s.reasons(),
            [
                "media-empty-error",
                "media-needed-error",
                "toner-low-warning"
            ]
        );
        assert_eq!(s.message(), "Out of paper, Toner low");
        let s = s.with(&["out-of-paper=off".into()]).unwrap();
        assert!(!s.stopped());
        assert_eq!(s.reasons(), ["toner-low-warning"]);
        assert_eq!(s.with(&["ready".into()]).unwrap(), PrinterState::default());
        assert!(s.with(&["smoke".into()]).is_err());
        assert!(s.with(&[]).is_err());
        let off = s.with(&["ready=off".into()]).unwrap_err();
        assert!(
            off.message.contains("cannot be turned off"),
            "{}",
            off.message
        );
    }

    #[test]
    fn sniffs_formats() {
        assert_eq!(sniff(b"%PDF-1.7\n"), PDF);
        assert_eq!(sniff(b"RaS2...."), PWG_RASTER);
        assert_eq!(sniff(b"UNIRAST\0...."), URF);
        assert_eq!(sniff(b"%!PS-Adobe-3.0"), POSTSCRIPT);
        assert_eq!(
            sniff(b"\x1b%-12345X@PJL JOB\r\n@PJL ENTER LANGUAGE=PDF\r\n%PDF-1.4"),
            PDF
        );
        assert_eq!(sniff(b"\x1bE\x1b&l0O"), PCL);
        assert_eq!(sniff(b"hello"), OCTET_STREAM);
    }

    #[test]
    fn counts_pdf_pages() {
        let pdf = b"%PDF-1.4\n1 0 obj <</Type /Catalog /Pages 2 0 R>> endobj\n2 0 obj <</Type/Pages /Kids [3 0 R 4 0 R] /Count 2>> endobj\n3 0 obj <</Type /Page>> endobj\n4 0 obj <</Type/Page/Parent 2 0 R>> endobj";
        assert_eq!(count_pages(PDF, pdf), Some(2));
        assert_eq!(count_pages(PDF, b"%PDF-1.5 compressed"), None);
    }

    /// A 3x2 sRGB page: a red line, then a line that is one blue pixel and white to the end.
    fn pwg_page() -> Vec<u8> {
        let mut h = vec![0u8; PWG_HEADER];
        h[..9].copy_from_slice(b"PwgRaster");
        let mut put = |at: usize, v: u32| h[at..at + 4].copy_from_slice(&v.to_be_bytes());
        put(276, 300);
        put(280, 300);
        put(372, 3);
        put(376, 2);
        put(384, 8);
        put(388, 24);
        put(392, 9);
        put(400, 19);
        let mut d = h;
        // Line 1, once: one red pixel repeated three times.
        d.extend_from_slice(&[0, 2, 255, 0, 0]);
        // Line 2, once: one blue pixel, then white to the end.
        d.extend_from_slice(&[0, 0, 0, 0, 255, 128]);
        d
    }

    #[test]
    fn decodes_pwg_raster() {
        let mut doc = b"RaS2".to_vec();
        doc.extend(pwg_page());
        doc.extend(pwg_page());
        assert_eq!(count_pages(PWG_RASTER, &doc), Some(2));
        let mut pages = Vec::new();
        assert_eq!(
            raster_pages(PWG_RASTER, &doc, |p| {
                pages.push(p);
                Ok(())
            })
            .unwrap(),
            2
        );
        let p = &pages[0];
        assert_eq!((p.width, p.height, p.dpi), (3, 2, [300, 300]));
        assert_eq!(
            p.rgb,
            [255, 0, 0, 255, 0, 0, 255, 0, 0, 0, 0, 255, 255, 255, 255, 255, 255, 255]
        );
        assert!(
            raster_pages(PWG_RASTER, &doc[..doc.len() - 1], |_| Ok(())).is_err(),
            "truncated"
        );
    }

    #[test]
    fn decodes_urf() {
        // Two 2x3 gray pages: the first line repeated three times.
        let mut doc = b"UNIRAST\0".to_vec();
        doc.extend_from_slice(&2u32.to_be_bytes());
        for _ in 0..2 {
            let mut h = [0u8; URF_HEADER];
            h[0] = 8;
            h[1] = 0;
            h[12..16].copy_from_slice(&2u32.to_be_bytes());
            h[16..20].copy_from_slice(&3u32.to_be_bytes());
            h[20..24].copy_from_slice(&300u32.to_be_bytes());
            doc.extend_from_slice(&h);
            doc.extend_from_slice(&[2, 0xFF, 0x00, 0x80]);
        }
        let mut pages = Vec::new();
        assert_eq!(
            raster_pages(URF, &doc, |p| {
                pages.push(p);
                Ok(())
            })
            .unwrap(),
            2
        );
        assert_eq!(pages[1].rgb, [0, 0, 0, 128, 128, 128].repeat(3));
    }
}
