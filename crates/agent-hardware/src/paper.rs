//! Paper for scanners: what `load` puts on the glass or in the feeder, decoded from the files
//! the agent names into [`ScanPage`]s.
//!
//! PNG (`png`), JPEG (`zune-jpeg`) and PDF (`hayro`, a PDF rasterizer) are decoded here, in
//! the daemon, so the device crates hold pixels only and stay small enough for wasm32. All
//! three are pure Rust, so the static musl builds need no C library.

use agent_hardware_core::{Error, Result, ScanPage, MAX_PAGE_PIXELS, SCAN_UNITS_PER_INCH};
use std::path::Path;

/// The resolution PDF pages are rendered at: enough for text to scan sharply up to 300 dpi
/// (sampling averages the pixels under each dot), small enough that a 50-page stack is a few
/// hundred megabytes, not gigabytes.
const PDF_DPI: f32 = 200.0;

/// The pages `sources` stand for, in order: `test-page`, `blank`, or an absolute path to a
/// PNG, JPEG or PDF (every page of it).
pub fn pages(sources: &[String]) -> Result<Vec<ScanPage>> {
    let mut pages = Vec::new();
    for source in sources {
        match source.as_str() {
            "test-page" | "test" => pages.push(ScanPage::test_page()),
            "blank" | "white" => pages.push(ScanPage::blank()),
            path => pages.extend(file(Path::new(path))?),
        }
    }
    Ok(pages)
}

fn file(path: &Path) -> Result<Vec<ScanPage>> {
    let shown = path.display().to_string();
    if !path.is_absolute() {
        return Err(Error::invalid(format!("'{shown}' is not test-page, blank or an absolute path")));
    }
    let data = std::fs::read(path).map_err(|e| Error::from_io(&format!("reading {shown}"), &e))?;
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        Ok(vec![png(&data, &shown)?])
    } else if data.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Ok(vec![jpeg(&data, &shown)?])
    } else if data.starts_with(b"%PDF-") {
        pdf(data, &shown)
    } else {
        Err(Error::invalid(format!("{shown} is not a PNG, JPEG or PDF")))
    }
}

/// Composite `alpha` over white, as a transparent picture looks on paper.
fn over_white(v: u8, alpha: u8) -> u8 {
    ((u32::from(v) * u32::from(alpha) + 255 * (255 - u32::from(alpha)) + 127) / 255) as u8
}

fn png(data: &[u8], shown: &str) -> Result<ScanPage> {
    let bad = |e: png::DecodingError| Error::invalid(format!("{shown}: {e}"));
    let mut decoder = png::Decoder::new(std::io::Cursor::new(data));
    // Palettes and low bit depths expanded, 16-bit samples cut to 8: every picture arrives as
    // 8-bit grey or RGB, with or without alpha.
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().map_err(bad)?;
    let (width, height) = (reader.info().width, reader.info().height);
    if u64::from(width) * u64::from(height) > MAX_PAGE_PIXELS {
        return Err(Error::invalid(format!("{shown} is {width}x{height}: a page holds at most {MAX_PAGE_PIXELS} pixels; scale it down")));
    }
    let mut buf = vec![0; reader.output_buffer_size()];
    let frame = reader.next_frame(&mut buf).map_err(bad)?;
    let buf = &buf[..frame.buffer_size()];
    let rgb: Vec<u8> = match frame.color_type {
        png::ColorType::Rgb => buf.to_vec(),
        png::ColorType::Rgba => buf.as_chunks::<4>().0.iter().flat_map(|p| [over_white(p[0], p[3]), over_white(p[1], p[3]), over_white(p[2], p[3])]).collect(),
        png::ColorType::Grayscale => buf.iter().flat_map(|v| [*v; 3]).collect(),
        png::ColorType::GrayscaleAlpha => buf.as_chunks::<2>().0.iter().flat_map(|p| [over_white(p[0], p[1]); 3]).collect(),
        // EXPAND turns a palette into RGB or RGBA.
        png::ColorType::Indexed => return Err(Error::invalid(format!("{shown}: a palette PNG that did not expand"))),
    };
    ScanPage::picture(width, height, rgb, shown)
}

fn jpeg(data: &[u8], shown: &str) -> Result<ScanPage> {
    use zune_jpeg::zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions};
    let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGB).set_max_width(1 << 16).set_max_height(1 << 16);
    let mut decoder = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(data), options);
    decoder.decode_headers().map_err(|e| Error::invalid(format!("{shown}: {e:?}")))?;
    let (width, height) = decoder.dimensions().ok_or_else(|| Error::invalid(format!("{shown}: no picture size")))?;
    if (width as u64) * (height as u64) > MAX_PAGE_PIXELS {
        return Err(Error::invalid(format!("{shown} is {width}x{height}: a page holds at most {MAX_PAGE_PIXELS} pixels; scale it down")));
    }
    let rgb = decoder.decode().map_err(|e| Error::invalid(format!("{shown}: {e:?}")))?;
    ScanPage::picture(width as u32, height as u32, rgb, shown)
}

/// Every page of a PDF, rendered on white at [`PDF_DPI`], each with its own paper size.
fn pdf(data: Vec<u8>, shown: &str) -> Result<Vec<ScanPage>> {
    use hayro::hayro_interpret::InterpreterSettings;
    use hayro::hayro_syntax::Pdf;
    use hayro::vello_cpu::color::palette::css::WHITE;
    use hayro::{PixmapSettings, RenderCache, RenderSettings};
    let pdf = Pdf::new(data).map_err(|e| Error::invalid(format!("{shown} is not a PDF this can read: {e:?}")))?;
    let cache = RenderCache::new();
    let interpreter = InterpreterSettings::default();
    let scale = PDF_DPI / 72.0;
    let pixmap = PixmapSettings { x_scale: scale, y_scale: scale, bg_color: WHITE };
    let mut pages = Vec::new();
    for (n, page) in pdf.pages().iter().enumerate() {
        let (w, h) = page.render_dimensions();
        // Points are 1/72 inch; the glass counts 1/300.
        let size = [(w * SCAN_UNITS_PER_INCH as f32 / 72.0).round() as u32, (h * SCAN_UNITS_PER_INCH as f32 / 72.0).round() as u32];
        let rendered = hayro::render(page, &cache, &interpreter, &RenderSettings::default(), &pixmap);
        let (pw, ph) = (u32::from(rendered.width()), u32::from(rendered.height()));
        // Premultiplied RGBA on an opaque white background: the alpha is always full.
        let rgb: Vec<u8> = rendered.data_as_u8_slice().as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();
        pages.push(ScanPage::sized(pw, ph, rgb, size, &format!("{shown}#{}", n + 1))?);
    }
    if pages.is_empty() {
        return Err(Error::invalid(format!("{shown} has no pages")));
    }
    Ok(pages)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str, data: &[u8]) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("agent-hardware-paper-{}-{name}", std::process::id()));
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
        let both = pages(&[path.display().to_string(), "blank".into()]).unwrap();
        assert_eq!((both[0].width, both[0].height), (2, 1));
        assert_eq!(both[0].rgb, [0, 0, 0, 255, 255, 255], "transparent is white paper");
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

        assert!(pages(&["relative.png".into()]).is_err());
        let path = temp("a.txt", b"hello");
        assert!(pages(&[path.display().to_string()]).is_err());
        std::fs::remove_file(path).unwrap();
    }

    fn pages_of(path: &Path) -> Vec<ScanPage> {
        pages(&[path.display().to_string()]).unwrap()
    }

    #[test]
    fn renders_pdf_pages() {
        // The scanner's own PDF of a grey page, read back: one page, its size, its grey.
        let mut s = agent_hardware_usb::escl::Settings::parse("<scan:DocumentFormat>application/pdf</scan:DocumentFormat>").unwrap();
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
