//! Paper for scanners: what `load` puts on the glass or in the feeder, decoded from the files
//! the agent names into [`ScanPage`]s.
//!
//! PNG (`png`), JPEG (`zune-jpeg`) and PDF (`hayro`, a PDF rasterizer) are decoded here, in
//! the daemon, so the device crates hold pixels only and stay small enough for wasm32. All
//! three are pure Rust, so the static musl builds need no C library.

use agent_hardware_core::{
    Error, Result, ScanPage, Tray, FEEDER_CAPACITY, MAX_PAGE_PIXELS, SCAN_BED, SCAN_UNITS_PER_INCH,
};
use std::path::Path;

/// The resolution PDF pages are rendered at: enough for text to scan sharply up to 300 dpi
/// (sampling averages the pixels under each dot), small enough that a 50-page stack is a few
/// hundred megabytes, not gigabytes.
const PDF_DPI: f32 = 200.0;

/// The most pixels one `load` keeps in all: 256 million, 768 MB as RGB. Fifty PDF pages are a
/// fifth of it; fifty 64-megapixel photos would be ten gigabytes.
const MAX_LOAD_PIXELS: u64 = 256_000_000;

/// What is left of one load's room: pages for the tray, and pixels. Each page is counted
/// before it is decoded or rendered, so a file that would not fit is refused before it costs
/// any memory.
struct Budget {
    tray: Tray,
    pages: usize,
    pixels: u64,
}

impl Budget {
    fn new(tray: Tray) -> Budget {
        Budget {
            tray,
            pages: 0,
            pixels: 0,
        }
    }

    /// Room for `n` more pages from `shown`.
    fn take_pages(&mut self, n: usize, shown: &str) -> Result<()> {
        self.pages += n;
        match self.tray {
            Tray::Platen if self.pages > 1 => Err(Error::invalid(format!(
                "the glass holds one page, and {shown} makes {}: load --adf stacks several in the feeder",
                self.pages
            ))),
            Tray::Feeder if self.pages > FEEDER_CAPACITY => {
                Err(Error::invalid(format!("the feeder holds {FEEDER_CAPACITY} sheets, and {shown} makes {}", self.pages)))
            }
            Tray::Platen | Tray::Feeder => Ok(()),
        }
    }

    /// Room for a `width` x `height` page from `shown`.
    fn take_pixels(&mut self, width: u64, height: u64, shown: &str) -> Result<()> {
        let pixels = width.saturating_mul(height);
        if pixels > MAX_PAGE_PIXELS {
            return Err(Error::invalid(format!("{shown} is {width}x{height}: a page holds at most {MAX_PAGE_PIXELS} pixels; scale it down")));
        }
        self.pixels += pixels;
        if self.pixels > MAX_LOAD_PIXELS {
            return Err(Error::invalid(format!("{shown}: the pages loaded at once hold at most {MAX_LOAD_PIXELS} pixels; load fewer or smaller")));
        }
        Ok(())
    }
}

/// The pages `sources` stand for, in order, for `tray`: `test-page`, `blank`, or an absolute
/// path to a PNG, JPEG or PDF (every page of it). More than the tray holds is refused before
/// the extra pages are read.
pub fn pages(sources: &[String], tray: Tray) -> Result<Vec<ScanPage>> {
    let mut budget = Budget::new(tray);
    let mut pages = Vec::new();
    for source in sources {
        match source.as_str() {
            "test-page" | "test" | "blank" | "white" => {
                budget.take_pages(1, source)?;
                let page = if source.starts_with('t') {
                    ScanPage::test_page()
                } else {
                    ScanPage::blank()
                };
                budget.take_pixels(page.width.into(), page.height.into(), source)?;
                pages.push(page);
            }
            path => pages.extend(file(Path::new(path), &mut budget)?),
        }
    }
    Ok(pages)
}

fn file(path: &Path, budget: &mut Budget) -> Result<Vec<ScanPage>> {
    let shown = path.display().to_string();
    if !path.is_absolute() {
        return Err(Error::invalid(format!(
            "'{shown}' is not test-page, blank or an absolute path"
        )));
    }
    let data = std::fs::read(path).map_err(|e| Error::from_io(&format!("reading {shown}"), &e))?;
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        budget.take_pages(1, &shown)?;
        Ok(vec![png(&data, &shown, budget)?])
    } else if data.starts_with(&[0xFF, 0xD8, 0xFF]) {
        budget.take_pages(1, &shown)?;
        Ok(vec![jpeg(&data, &shown, budget)?])
    } else if data.starts_with(b"%PDF-") {
        pdf(data, &shown, budget)
    } else {
        Err(Error::invalid(format!("{shown} is not a PNG, JPEG or PDF")))
    }
}

/// Composite `alpha` over white, as a transparent picture looks on paper.
fn over_white(v: u8, alpha: u8) -> u8 {
    ((u32::from(v) * u32::from(alpha) + 255 * (255 - u32::from(alpha)) + 127) / 255) as u8
}

fn png(data: &[u8], shown: &str, budget: &mut Budget) -> Result<ScanPage> {
    let bad = |e: png::DecodingError| Error::invalid(format!("{shown}: {e}"));
    let mut decoder = png::Decoder::new(std::io::Cursor::new(data));
    // Palettes and low bit depths expanded, 16-bit samples cut to 8: every picture arrives as
    // 8-bit grey or RGB, with or without alpha.
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().map_err(bad)?;
    let (width, height) = (reader.info().width, reader.info().height);
    budget.take_pixels(width.into(), height.into(), shown)?;
    let mut buf = vec![0; reader.output_buffer_size()];
    let frame = reader.next_frame(&mut buf).map_err(bad)?;
    let buf = &buf[..frame.buffer_size()];
    let rgb: Vec<u8> = match frame.color_type {
        png::ColorType::Rgb => buf.to_vec(),
        png::ColorType::Rgba => buf
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|p| {
                [
                    over_white(p[0], p[3]),
                    over_white(p[1], p[3]),
                    over_white(p[2], p[3]),
                ]
            })
            .collect(),
        png::ColorType::Grayscale => buf.iter().flat_map(|v| [*v; 3]).collect(),
        png::ColorType::GrayscaleAlpha => buf
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|p| [over_white(p[0], p[1]); 3])
            .collect(),
        // EXPAND turns a palette into RGB or RGBA.
        png::ColorType::Indexed => {
            return Err(Error::invalid(format!(
                "{shown}: a palette PNG that did not expand"
            )))
        }
    };
    ScanPage::picture(width, height, rgb, shown)
}

fn jpeg(data: &[u8], shown: &str, budget: &mut Budget) -> Result<ScanPage> {
    use zune_jpeg::zune_core::{
        bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions,
    };
    let options = DecoderOptions::default()
        .jpeg_set_out_colorspace(ColorSpace::RGB)
        .set_max_width(1 << 16)
        .set_max_height(1 << 16);
    let mut decoder = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(data), options);
    decoder
        .decode_headers()
        .map_err(|e| Error::invalid(format!("{shown}: {e:?}")))?;
    let (width, height) = decoder
        .dimensions()
        .ok_or_else(|| Error::invalid(format!("{shown}: no picture size")))?;
    budget.take_pixels(width as u64, height as u64, shown)?;
    let rgb = decoder
        .decode()
        .map_err(|e| Error::invalid(format!("{shown}: {e:?}")))?;
    ScanPage::picture(width as u32, height as u32, rgb, shown)
}

/// The scale a PDF page of `w` x `h` points is rendered at: [`PDF_DPI`], or less for a page
/// larger than the glass, which [`ScanPage::sized`] shrinks to fit it anyway. So a page is at
/// most the glass at [`PDF_DPI`], 1700 x 2338 pixels, whatever its MediaBox says.
fn pdf_scale(w: f32, h: f32) -> f32 {
    let points = |units: u32| units as f32 * 72.0 / SCAN_UNITS_PER_INCH as f32;
    let fit = (points(SCAN_BED[0]) / w)
        .min(points(SCAN_BED[1]) / h)
        .min(1.0);
    PDF_DPI / 72.0 * fit
}

/// Every page of a PDF, rendered on white at [`pdf_scale`], each with its own paper size.
fn pdf(data: Vec<u8>, shown: &str, budget: &mut Budget) -> Result<Vec<ScanPage>> {
    use hayro::hayro_interpret::InterpreterSettings;
    use hayro::hayro_syntax::Pdf;
    use hayro::vello_cpu::color::palette::css::WHITE;
    use hayro::{PixmapSettings, RenderCache, RenderSettings};
    let pdf = Pdf::new(data)
        .map_err(|e| Error::invalid(format!("{shown} is not a PDF this can read: {e:?}")))?;
    let count = pdf.pages().len();
    if count == 0 {
        return Err(Error::invalid(format!("{shown} has no pages")));
    }
    // All its pages, counted before the first is rendered.
    budget.take_pages(count, shown)?;
    let cache = RenderCache::new();
    let interpreter = InterpreterSettings::default();
    let mut pages = Vec::new();
    for (n, page) in pdf.pages().iter().enumerate() {
        let name = format!("{shown}#{}", n + 1);
        let (w, h) = page.render_dimensions();
        if !(w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0) {
            return Err(Error::invalid(format!("{name} has no size")));
        }
        let scale = pdf_scale(w, h);
        // hayro's pixmap: each side scaled and rounded up, at least one pixel.
        let side = |v: f32| ((v * scale).ceil() as u64).max(1);
        budget.take_pixels(side(w), side(h), &name)?;
        // Points are 1/72 inch; the glass counts 1/300.
        let size = [
            (w * SCAN_UNITS_PER_INCH as f32 / 72.0).round() as u32,
            (h * SCAN_UNITS_PER_INCH as f32 / 72.0).round() as u32,
        ];
        let pixmap = PixmapSettings {
            x_scale: scale,
            y_scale: scale,
            bg_color: WHITE,
        };
        let rendered = hayro::render(
            page,
            &cache,
            &interpreter,
            &RenderSettings::default(),
            &pixmap,
        );
        let (pw, ph) = (u32::from(rendered.width()), u32::from(rendered.height()));
        // Premultiplied RGBA on an opaque white background: the alpha is always full.
        let rgb: Vec<u8> = rendered
            .data_as_u8_slice()
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2]])
            .collect();
        pages.push(ScanPage::sized(pw, ph, rgb, size, &name)?);
    }
    Ok(pages)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str, data: &[u8]) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!(
            "agent-hardware-paper-{}-{name}",
            std::process::id()
        ));
        std::fs::write(&path, data).unwrap();
        path
    }

    #[test]
    fn decodes_png_and_jpeg() {
        // A 2x1 PNG, grey with alpha: one black opaque pixel, one transparent.
        let mut png_bytes = Vec::new();
        {
            let mut e = png::Encoder::new(&mut png_bytes, 2, 1);
            e.set_color(png::ColorType::GrayscaleAlpha);
            let mut w = e.write_header().unwrap();
            w.write_image_data(&[0, 255, 0, 0]).unwrap();
        }
        let path = temp("a.png", &png_bytes);
        let both = pages(&[path.display().to_string(), "blank".into()], Tray::Feeder).unwrap();
        assert_eq!((both[0].width, both[0].height), (2, 1));
        assert_eq!(
            both[0].rgb,
            [0, 0, 0, 255, 255, 255],
            "transparent is white paper"
        );
        assert_eq!(both[1].source, "blank");
        std::fs::remove_file(path).unwrap();

        let jpeg = agent_hardware_usb::escl::encode(
            &agent_hardware_usb::escl::Settings::parse("<x/>").unwrap(),
            16,
            8,
            &[200; 16 * 8 * 3],
        );
        let path = temp("a.jpg", &jpeg);
        let page = &pages_of(&path)[0];
        assert_eq!((page.width, page.height), (16, 8));
        assert!(page.rgb.iter().all(|v| v.abs_diff(200) < 4));
        std::fs::remove_file(path).unwrap();

        assert!(pages(&["relative.png".into()], Tray::Platen).is_err());
        let path = temp("a.txt", b"hello");
        assert!(pages(&[path.display().to_string()], Tray::Platen).is_err());
        std::fs::remove_file(path).unwrap();
    }

    fn pages_of(path: &Path) -> Vec<ScanPage> {
        pages(&[path.display().to_string()], Tray::Feeder).unwrap()
    }

    /// A PDF of blank pages, each `size` points, with its cross-reference table.
    fn blank_pdf(sizes: &[[u32; 2]]) -> Vec<u8> {
        let n = sizes.len();
        let mut objects = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            format!(
                "<< /Type /Pages /Kids [{}] /Count {n} >>",
                (0..n)
                    .map(|i| format!("{} 0 R", i + 3))
                    .collect::<Vec<_>>()
                    .join(" ")
            ),
        ];
        for [w, h] in sizes {
            objects.push(format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] >>"
            ));
        }
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (i, o) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend(format!("{} 0 obj\n{o}\nendobj\n", i + 1).bytes());
        }
        let xref = out.len();
        out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).bytes());
        for o in offsets {
            out.extend(format!("{o:010} 00000 n \n").bytes());
        }
        out.extend(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                objects.len() + 1
            )
            .bytes(),
        );
        out
    }

    #[test]
    fn huge_pdf_pages_render_no_larger_than_the_glass() {
        // 20000 points square is 278 inches: at 200 dpi, 55556 pixels a side and 12 GB.
        let path = temp("huge.pdf", &blank_pdf(&[[20000, 20000], [612, 792]]));
        let pages = pages_of(&path);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(pages.len(), 2);
        // Shrunk to the glass's width, which is the tighter fit for a square: 8.5 in at 200 dpi.
        assert!(
            pages[0].width <= 1700 && pages[0].height <= 1700,
            "{}x{}",
            pages[0].width,
            pages[0].height
        );
        assert_eq!(pages[0].size, [2550, 2550]);
        // A Letter page keeps 200 dpi (612 points times 200/72 rounds to 1699 or 1700) and its size.
        assert!(
            (1699..=1700).contains(&pages[1].width) && pages[1].height == 2200,
            "{}x{}",
            pages[1].width,
            pages[1].height
        );
        assert_eq!(pages[1].size, [2550, 3300]);
    }

    #[test]
    fn a_tray_takes_no_more_than_it_holds() {
        let path = temp("three.pdf", &blank_pdf(&[[612, 792]; 3]));
        let one = path.display().to_string();
        let glass = pages(std::slice::from_ref(&one), Tray::Platen).unwrap_err();
        assert!(
            glass.to_string().contains("the glass holds one page"),
            "{glass}"
        );
        assert_eq!(pages(&[one], Tray::Feeder).unwrap().len(), 3);
        std::fs::remove_file(&path).unwrap();
        // 51 pages: refused before the first is rendered.
        let path = temp("long.pdf", &blank_pdf(&[[612, 792]; 51]));
        let feeder = pages(&[path.display().to_string()], Tray::Feeder).unwrap_err();
        std::fs::remove_file(&path).unwrap();
        assert!(
            feeder.to_string().contains("the feeder holds 50 sheets"),
            "{feeder}"
        );
    }

    #[test]
    fn a_load_holds_a_bounded_number_of_pixels() {
        let mut budget = Budget::new(Tray::Feeder);
        for _ in 0..4 {
            budget.take_pixels(8000, 8000, "photo").unwrap();
        }
        assert!(budget
            .take_pixels(8000, 8000, "photo")
            .unwrap_err()
            .to_string()
            .contains("load fewer or smaller"));
        assert!(Budget::new(Tray::Feeder)
            .take_pixels(9000, 9000, "photo")
            .unwrap_err()
            .to_string()
            .contains("at most"));
    }

    #[test]
    fn renders_pdf_pages() {
        // The scanner's own PDF of a grey page, read back: one page, its size, its grey.
        let mut s = agent_hardware_usb::escl::Settings::parse(
            "<scan:DocumentFormat>application/pdf</scan:DocumentFormat>",
        )
        .unwrap();
        s.resolution = [100, 100];
        let pdf = agent_hardware_usb::escl::encode(&s, 300, 200, &[100; 300 * 200 * 3]);
        let path = temp("a.pdf", &pdf);
        let pages = pages_of(&path);
        assert_eq!(pages.len(), 1);
        // 3 x 2 inches.
        assert_eq!(pages[0].size, [900, 600]);
        let mid = ((pages[0].height / 2 * pages[0].width + pages[0].width / 2) * 3) as usize;
        assert!(pages[0].rgb[mid].abs_diff(100) < 6, "{}", pages[0].rgb[mid]);
        assert!(pages[0].source.ends_with("#1"));
        std::fs::remove_file(path).unwrap();
    }
}
