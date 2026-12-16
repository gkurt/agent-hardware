//! The pixel formats the source offers, and the conversion behind NV12.
//!
//! Frames arrive as YUY2 (core's `video` module: packed 4:2:2, `Y0 U Y1 V`, top row first).
//! The stream offers NV12 first, because the Frame Server's pipelines and most capture apps
//! prefer it (VCamSample offers it for that reason), then YUY2 unchanged. NV12 is 4:2:0: a
//! full-size Y plane, then one interleaved `U V` plane at half width and half height
//! ("Recommended 8-Bit YUV Formats for Video Rendering", Microsoft Learn). Both are
//! top-down with a positive stride, as every YUV format in Media Foundation is.

use windows::core::GUID;
use windows::Win32::Media::MediaFoundation::{MFVideoFormat_NV12, MFVideoFormat_YUY2};

/// A pixel format the stream offers, in the order it offers them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Subtype {
    Nv12,
    Yuy2,
}

impl Subtype {
    pub const ALL: [Subtype; 2] = [Subtype::Nv12, Subtype::Yuy2];

    pub fn guid(self) -> GUID {
        match self {
            Subtype::Nv12 => MFVideoFormat_NV12,
            Subtype::Yuy2 => MFVideoFormat_YUY2,
        }
    }

    pub fn from_guid(guid: &GUID) -> Option<Self> {
        Subtype::ALL.into_iter().find(|s| s.guid() == *guid)
    }

    pub fn name(self) -> &'static str {
        match self {
            Subtype::Nv12 => "NV12",
            Subtype::Yuy2 => "YUY2",
        }
    }

    /// How the section records it ([`crate::section`]); zero is "none yet".
    pub fn code(self) -> u32 {
        match self {
            Subtype::Nv12 => 1,
            Subtype::Yuy2 => 2,
        }
    }

    pub fn from_code(code: u32) -> Option<Self> {
        Subtype::ALL.into_iter().find(|s| s.code() == code)
    }

    /// Whether frames of this size can be carried. NV12 subsamples rows in pairs, so it needs
    /// an even height; core only guarantees an even width.
    pub fn fits(self, width: u32, height: u32) -> bool {
        match self {
            Subtype::Nv12 => width % 2 == 0 && height % 2 == 0,
            Subtype::Yuy2 => width % 2 == 0,
        }
    }

    /// Bytes in one row of the first plane, which is also `MF_MT_DEFAULT_STRIDE`.
    pub fn stride(self, width: u32) -> u32 {
        match self {
            Subtype::Nv12 => width,
            Subtype::Yuy2 => width * 2,
        }
    }

    /// Bytes in one frame.
    pub fn frame_bytes(self, width: u32, height: u32) -> usize {
        let pixels = width as usize * height as usize;
        match self {
            Subtype::Nv12 => pixels + pixels / 2,
            Subtype::Yuy2 => pixels * 2,
        }
    }
}

/// Write one YUY2 frame into `out` as `subtype`. `yuy2` is exactly `width * height * 2`
/// bytes and `out` exactly `subtype.frame_bytes(width, height)`; anything else is a caller
/// bug and leaves `out` untouched.
pub fn write(subtype: Subtype, yuy2: &[u8], width: u32, height: u32, out: &mut [u8]) {
    if yuy2.len() != Subtype::Yuy2.frame_bytes(width, height)
        || out.len() != subtype.frame_bytes(width, height)
    {
        return;
    }
    match subtype {
        Subtype::Yuy2 => out.copy_from_slice(yuy2),
        Subtype::Nv12 => yuy2_to_nv12(yuy2, width as usize, height as usize, out),
    }
}

/// YUY2 to NV12. Luma is copied; each output chroma sample is the rounded mean of the two
/// rows' samples it covers, the usual 4:2:2 to 4:2:0 vertical decimation (a box filter,
/// which keeps a flat color exact).
fn yuy2_to_nv12(yuy2: &[u8], width: usize, height: usize, out: &mut [u8]) {
    let (luma, chroma) = out.split_at_mut(width * height);
    for (row, dst) in yuy2
        .chunks_exact(width * 2)
        .zip(luma.chunks_exact_mut(width))
    {
        for (pair, y) in row.chunks_exact(4).zip(dst.chunks_exact_mut(2)) {
            y[0] = pair[0];
            y[1] = pair[2];
        }
    }
    for (rows, dst) in yuy2
        .chunks_exact(width * 4)
        .zip(chroma.chunks_exact_mut(width))
    {
        let (top, bottom) = rows.split_at(width * 2);
        for ((a, b), uv) in top
            .chunks_exact(4)
            .zip(bottom.chunks_exact(4))
            .zip(dst.chunks_exact_mut(2))
        {
            uv[0] = (a[1] as u16 + b[1] as u16).div_ceil(2) as u8;
            uv[1] = (a[3] as u16 + b[3] as u16).div_ceil(2) as u8;
        }
    }
}

/// A black YUY2 frame (BT.601 limited range: Y 16, U and V 128), what the source shows
/// when no daemon is feeding it.
pub fn black_yuy2(width: u32, height: u32) -> Vec<u8> {
    [16, 128, 16, 128].repeat(width as usize * height as usize / 2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_and_strides() {
        assert_eq!(Subtype::Nv12.frame_bytes(640, 480), 640 * 480 * 3 / 2);
        assert_eq!(Subtype::Yuy2.frame_bytes(640, 480), 640 * 480 * 2);
        assert_eq!(Subtype::Nv12.stride(640), 640);
        assert_eq!(Subtype::Yuy2.stride(640), 1280);
        assert!(!Subtype::Nv12.fits(640, 481));
        assert!(Subtype::Yuy2.fits(640, 481));
        for s in Subtype::ALL {
            assert_eq!(Subtype::from_code(s.code()), Some(s));
            assert_eq!(Subtype::from_guid(&s.guid()), Some(s));
        }
        assert_eq!(Subtype::from_code(0), None);
    }

    #[test]
    fn nv12_planes_from_yuy2() {
        // 4x2: two rows of two pixel pairs each, with distinct chroma per row.
        let yuy2 = [
            10, 100, 11, 200, 12, 50, 13, 60, //
            20, 102, 21, 203, 22, 51, 23, 61,
        ];
        let mut out = [0u8; 12];
        write(Subtype::Nv12, &yuy2, 4, 2, &mut out);
        assert_eq!(
            &out[..8],
            &[10, 11, 12, 13, 20, 21, 22, 23],
            "luma copied in order"
        );
        // (100+102+1)/2 = 101, (200+203+1)/2 = 202, (50+51+1)/2 = 51, (60+61+1)/2 = 61.
        assert_eq!(
            &out[8..],
            &[101, 202, 51, 61],
            "chroma averaged over the row pair"
        );
    }

    #[test]
    fn flat_colors_stay_exact() {
        let (w, h) = (16, 6);
        let frame = [81, 90, 81, 240].repeat(w * h / 2);
        let mut out = vec![0u8; Subtype::Nv12.frame_bytes(w as u32, h as u32)];
        write(Subtype::Nv12, &frame, w as u32, h as u32, &mut out);
        assert!(out[..w * h].iter().all(|&y| y == 81));
        assert!(out[w * h..].chunks_exact(2).all(|uv| uv == [90, 240]));
    }

    #[test]
    fn wrong_sizes_are_ignored() {
        let mut out = vec![7u8; 12];
        write(Subtype::Nv12, &[0u8; 15], 4, 2, &mut out);
        assert!(out.iter().all(|&b| b == 7));
        let mut copy = vec![0u8; 16];
        write(Subtype::Yuy2, &black_yuy2(4, 2), 4, 2, &mut copy);
        assert_eq!(copy, black_yuy2(4, 2));
    }
}
