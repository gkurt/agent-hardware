//! The media types the filter offers, and the conversions behind them.
//!
//! Frames arrive as YUY2, the format core's cameras speak, at one size and rate fixed at
//! plug time. The pin offers YUY2 first, unchanged, then RGB32 and RGB24 converted from it
//! for apps that do not take YUV. RGB in DirectShow means a bottom-up DIB (a positive
//! `biHeight`), and that is the order the RGB types are vended in: ffmpeg honours the sign,
//! but Chrome reads RGB bottom-up whatever it says, so
//! bottom-up is the one order both read alike. YUY2 is top-down whatever the sign (the
//! "Top-Down vs. Bottom-Up DIBs" rule for YUV), which is the order core's frames are in.

use std::mem::{size_of, ManuallyDrop};

use windows::core::{Error, Result, GUID};
use windows::Win32::Foundation::{BOOL, E_OUTOFMEMORY, FALSE, TRUE};
use windows::Win32::Graphics::Gdi::{BITMAPINFOHEADER, BI_RGB};
use windows::Win32::Media::MediaFoundation::{
    FORMAT_VideoInfo, MEDIASUBTYPE_RGB24, MEDIASUBTYPE_RGB32, MEDIASUBTYPE_YUY2, MEDIATYPE_Video, AM_MEDIA_TYPE, VIDEOINFOHEADER,
};
use windows::Win32::System::Com::{CoTaskMemAlloc, CoTaskMemFree};

/// `BI_RGB`'s numeric value is 0; YUY2's biCompression is its FOURCC.
const FOURCC_YUY2: u32 = u32::from_le_bytes(*b"YUY2");

/// A pixel format the pin offers, in the order it offers them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Subtype {
    Yuy2,
    Rgb32,
    Rgb24,
}

impl Subtype {
    pub const ALL: [Subtype; 3] = [Subtype::Yuy2, Subtype::Rgb32, Subtype::Rgb24];

    pub fn guid(self) -> GUID {
        match self {
            Subtype::Yuy2 => MEDIASUBTYPE_YUY2,
            Subtype::Rgb32 => MEDIASUBTYPE_RGB32,
            Subtype::Rgb24 => MEDIASUBTYPE_RGB24,
        }
    }

    pub fn from_guid(guid: &GUID) -> Option<Self> {
        Subtype::ALL.into_iter().find(|s| s.guid() == *guid)
    }

    pub fn name(self) -> &'static str {
        match self {
            Subtype::Yuy2 => "YUY2",
            Subtype::Rgb32 => "RGB32",
            Subtype::Rgb24 => "RGB24",
        }
    }

    /// How a seat records it in the section (`channel`); zero is "unknown".
    pub fn code(self) -> u32 {
        match self {
            Subtype::Yuy2 => 1,
            Subtype::Rgb32 => 2,
            Subtype::Rgb24 => 3,
        }
    }

    pub fn from_code(code: u32) -> Option<Self> {
        Subtype::ALL.into_iter().find(|s| s.code() == code)
    }

    fn bits(self) -> u16 {
        match self {
            Subtype::Yuy2 => 16,
            Subtype::Rgb32 => 32,
            Subtype::Rgb24 => 24,
        }
    }

    fn compression(self) -> u32 {
        match self {
            Subtype::Yuy2 => FOURCC_YUY2,
            Subtype::Rgb32 | Subtype::Rgb24 => BI_RGB.0,
        }
    }
}

/// The frames' size and rate, from the camera's registration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Geometry {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
}

impl Geometry {
    /// A row's bytes. DIB rows are padded to a 4-byte boundary (BITMAPINFOHEADER's
    /// biSizeImage rule), which only RGB24 at some widths ever needs.
    pub fn stride(&self, subtype: Subtype) -> usize {
        (self.width as usize * subtype.bits() as usize / 8).div_ceil(4) * 4
    }

    pub fn image_bytes(&self, subtype: Subtype) -> usize {
        self.stride(subtype) * self.height as usize
    }

    /// Bytes of the YUY2 frames the section carries.
    pub fn yuy2_bytes(&self) -> usize {
        self.width as usize * self.height as usize * 2
    }

    /// One frame's time in DirectShow's 100 ns reference units.
    pub fn frame_duration(&self) -> i64 {
        10_000_000 / self.fps.max(1) as i64
    }
}

/// Fill a caller-owned `AM_MEDIA_TYPE`, task-allocating only its format block.
///
/// # Safety
/// `mt` must be writable and hold no format block of its own; this overwrites the pointer.
pub unsafe fn fill(mt: &mut AM_MEDIA_TYPE, subtype: Subtype, g: Geometry) -> Result<()> {
    let format = CoTaskMemAlloc(size_of::<VIDEOINFOHEADER>()) as *mut VIDEOINFOHEADER;
    if format.is_null() {
        return Err(Error::from(E_OUTOFMEMORY));
    }
    let bytes = g.image_bytes(subtype) as u32;
    std::ptr::write(
        format,
        VIDEOINFOHEADER {
            rcSource: Default::default(),
            rcTarget: Default::default(),
            dwBitRate: bytes.saturating_mul(8).saturating_mul(g.fps),
            dwBitErrorRate: 0,
            AvgTimePerFrame: g.frame_duration(),
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: g.width as i32,
                // Positive for all three: bottom-up for RGB (see the module doc), and
                // top-down for YUY2, whose sign means nothing.
                biHeight: g.height as i32,
                biPlanes: 1,
                biBitCount: subtype.bits(),
                biCompression: subtype.compression(),
                biSizeImage: bytes,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
        },
    );
    mt.majortype = MEDIATYPE_Video;
    mt.subtype = subtype.guid();
    mt.bFixedSizeSamples = TRUE;
    mt.bTemporalCompression = FALSE;
    mt.lSampleSize = bytes;
    mt.formattype = FORMAT_VideoInfo;
    mt.pUnk = ManuallyDrop::new(None);
    mt.cbFormat = size_of::<VIDEOINFOHEADER>() as u32;
    mt.pbFormat = format as *mut u8;
    Ok(())
}

/// A media type whose `pbFormat` is task-allocated too, for handing across the COM
/// boundary. The caller owns both blocks; DirectShow frees them with `DeleteMediaType`.
///
/// # Safety
/// The result must be released by the COM caller, or by [`free_media_type`].
pub unsafe fn alloc_media_type(subtype: Subtype, g: Geometry) -> *mut AM_MEDIA_TYPE {
    let mt = CoTaskMemAlloc(size_of::<AM_MEDIA_TYPE>()) as *mut AM_MEDIA_TYPE;
    if mt.is_null() {
        return mt;
    }
    std::ptr::write(mt, blank());
    if fill(&mut *mt, subtype, g).is_err() {
        CoTaskMemFree(Some(mt as *const _));
        return std::ptr::null_mut();
    }
    mt
}

/// Free only the format block of a type [`fill`] filled.
///
/// # Safety
/// `mt.pbFormat` must be null or task-allocated and owned by nothing else.
pub unsafe fn free_format(mt: &mut AM_MEDIA_TYPE) {
    if !mt.pbFormat.is_null() {
        CoTaskMemFree(Some(mt.pbFormat as *const _));
        mt.pbFormat = std::ptr::null_mut();
        mt.cbFormat = 0;
    }
}

/// Release a media type's format block and the type itself.
///
/// # Safety
/// `mt` must be null, or a type from [`alloc_media_type`] that nothing else still holds.
pub unsafe fn free_media_type(mt: *mut AM_MEDIA_TYPE) {
    if mt.is_null() {
        return;
    }
    free_format(&mut *mt);
    CoTaskMemFree(Some(mt as *const _));
}

pub fn blank() -> AM_MEDIA_TYPE {
    AM_MEDIA_TYPE {
        majortype: GUID::zeroed(),
        subtype: GUID::zeroed(),
        bFixedSizeSamples: BOOL(0),
        bTemporalCompression: BOOL(0),
        lSampleSize: 0,
        formattype: GUID::zeroed(),
        pUnk: ManuallyDrop::new(None),
        cbFormat: 0,
        pbFormat: std::ptr::null_mut(),
    }
}

/// The offered types a proposed one matches, in offer order. A proposal may leave the
/// major type, subtype or format block out (GUID_NULL, no block) to mean "any", as
/// `IPin::Connect` and `IAMStreamConfig::SetFormat` callers do; what it does give must
/// match exactly. A top-down RGB proposal is refused rather than accepted and ignored:
/// every RGB sample this pin delivers is bottom-up.
///
/// # Safety
/// `mt` must be null or a valid `AM_MEDIA_TYPE` whose `cbFormat` describes its `pbFormat`.
pub unsafe fn matches(mt: *const AM_MEDIA_TYPE, g: Geometry) -> Vec<Subtype> {
    if mt.is_null() {
        return Subtype::ALL.to_vec();
    }
    let mt = &*mt;
    if mt.majortype != GUID::zeroed() && mt.majortype != MEDIATYPE_Video {
        return Vec::new();
    }
    let candidates: Vec<Subtype> = if mt.subtype == GUID::zeroed() {
        Subtype::ALL.to_vec()
    } else {
        Subtype::from_guid(&mt.subtype).into_iter().collect()
    };
    if mt.formattype == GUID::zeroed() || mt.pbFormat.is_null() {
        return candidates;
    }
    if mt.formattype != FORMAT_VideoInfo || (mt.cbFormat as usize) < size_of::<VIDEOINFOHEADER>() {
        return Vec::new();
    }
    let vih = &*(mt.pbFormat as *const VIDEOINFOHEADER);
    let bmi = &vih.bmiHeader;
    let time_ok = vih.AvgTimePerFrame == 0 || vih.AvgTimePerFrame == g.frame_duration();
    candidates
        .into_iter()
        .filter(|s| {
            let height_ok = match s {
                Subtype::Yuy2 => bmi.biHeight.unsigned_abs() == g.height,
                Subtype::Rgb32 | Subtype::Rgb24 => bmi.biHeight == g.height as i32,
            };
            bmi.biWidth == g.width as i32 && height_ok && bmi.biBitCount == s.bits() && time_ok
        })
        .collect()
}

/// Fill a sample with black in `subtype`, for while no daemon is publishing.
pub fn black(subtype: Subtype, out: &mut [u8]) {
    match subtype {
        // BT.601 limited range: Y 16, U and V 128.
        Subtype::Yuy2 => {
            for pair in out.chunks_exact_mut(4) {
                pair.copy_from_slice(&[16, 128, 16, 128]);
            }
        }
        Subtype::Rgb32 | Subtype::Rgb24 => out.fill(0),
    }
}

/// Convert one top-down YUY2 frame into `out` in `subtype`. RGB rows are written
/// bottom-up, BGR(X) order (a DIB's byte order), alpha opaque.
pub fn convert(yuy2: &[u8], g: Geometry, subtype: Subtype, out: &mut [u8]) {
    let (w, h) = (g.width as usize, g.height as usize);
    if yuy2.len() < w * h * 2 || out.len() < g.image_bytes(subtype) {
        return;
    }
    let stride = g.stride(subtype);
    match subtype {
        Subtype::Yuy2 => out[..w * h * 2].copy_from_slice(&yuy2[..w * h * 2]),
        Subtype::Rgb32 | Subtype::Rgb24 => {
            let px = if subtype == Subtype::Rgb32 { 4 } else { 3 };
            for row in 0..h {
                let src = &yuy2[row * w * 2..(row + 1) * w * 2];
                let dst = &mut out[(h - 1 - row) * stride..(h - 1 - row) * stride + w * px];
                for (pair, quad) in src.chunks_exact(4).enumerate() {
                    let [y0, u, y1, v] = [quad[0], quad[1], quad[2], quad[3]];
                    for (k, y) in [y0, y1].into_iter().enumerate() {
                        let [r, g, b] = rgb([y, u, v]);
                        let at = (pair * 2 + k) * px;
                        dst[at] = b;
                        dst[at + 1] = g;
                        dst[at + 2] = r;
                        if px == 4 {
                            dst[at + 3] = 0xff;
                        }
                    }
                }
            }
        }
    }
}

/// BT.601 limited-range YUV to RGB, the inverse of core's `video::yuv`, in 8.8 fixed
/// point: R = 1.164(Y-16) + 1.596(V-128), G = 1.164(Y-16) - 0.391(U-128) - 0.813(V-128),
/// B = 1.164(Y-16) + 2.018(U-128).
pub fn rgb([y, u, v]: [u8; 3]) -> [u8; 3] {
    let c = 298 * (y as i32 - 16);
    let d = u as i32 - 128;
    let e = v as i32 - 128;
    let clamp = |x: i32| ((x + 128) >> 8).clamp(0, 255) as u8;
    [clamp(c + 409 * e), clamp(c - 100 * d - 208 * e), clamp(c + 516 * d)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primaries_round_trip_through_bt601() {
        // core's forward transform of red, green, blue, white and black.
        let cases: [([u8; 3], [u8; 3]); 5] = [
            ([82, 90, 240], [255, 0, 0]),
            ([144, 54, 34], [0, 255, 0]),
            ([41, 240, 110], [0, 0, 255]),
            ([235, 128, 128], [255, 255, 255]),
            ([16, 128, 128], [0, 0, 0]),
        ];
        for (yuv, rgb_want) in cases {
            let got = rgb(yuv);
            for c in 0..3 {
                assert!((got[c] as i32 - rgb_want[c] as i32).abs() <= 3, "{yuv:?} -> {got:?}, want {rgb_want:?}");
            }
        }
    }

    #[test]
    fn rgb_is_bottom_up_and_padded() {
        // 6x2: the top row white, the bottom row black. RGB24 rows are 18 bytes, padded to 20.
        let g = Geometry { width: 6, height: 2, fps: 30 };
        let mut yuy2 = [235u8, 128, 235, 128].repeat(3);
        yuy2.extend([16u8, 128, 16, 128].repeat(3));
        let mut out = vec![7u8; g.image_bytes(Subtype::Rgb24)];
        assert_eq!(out.len(), 40);
        convert(&yuy2, g, Subtype::Rgb24, &mut out);
        assert_eq!(&out[..18], &[0u8; 18], "the first DIB row is the picture's bottom");
        assert_eq!(&out[20..38], &[255u8; 18]);
        let mut out = vec![0u8; g.image_bytes(Subtype::Rgb32)];
        convert(&yuy2, g, Subtype::Rgb32, &mut out);
        assert_eq!(&out[24..28], &[255, 255, 255, 255]);
    }
}
