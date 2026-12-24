//! Reading the frame section the driver writes: what Windows drew on the monitor, and the mode
//! it drives. The layout, and why the driver creates the section with the DACL it has, are in
//! `drivers/idd/src/section.h`; the offsets here are that header's, checked by its
//! `static_assert`s on the C++ side and by the tests below on this one.
//!
//! The reader is pull-only: a picture is taken when the daemon asks for one (a screenshot, or a
//! recording's frame clock), from the slot the driver completed last, under that slot's seqlock.

use agent_hardware_core::Picture;
use std::sync::atomic::{fence, AtomicU32, AtomicU64, Ordering};
use std::time::Duration;

pub const MAGIC: u32 = 0x4449_4841; // "AHID"
pub const VERSION: u32 = 1;
pub const NO_SLOT: u32 = u32::MAX;
const FLAG_ACTIVE: u32 = 1;
const FLAG_ON: u32 = 2;

// SectionHeader offsets (section.h).
const MAGIC_AT: usize = 0;
const VERSION_AT: usize = 4;
const HEADER_BYTES_AT: usize = 8;
const SLOT_COUNT_AT: usize = 12;
const SLOT_BYTES_AT: usize = 16;
const MAX_WIDTH_AT: usize = 20;
const MAX_HEIGHT_AT: usize = 24;
const FLAGS_AT: usize = 28;
const MODE_AT: usize = 32;
const REFRESH_AT: usize = 40;
const MODESETS_AT: usize = 48;
const FRAMES_AT: usize = 56;
const UPDATES_AT: usize = 64;
const UPDATES_AT_MODESET_AT: usize = 72;
const LATEST_AT: usize = 80;
const LAST_ERROR_AT: usize = 84;
const ADAPTER_LUID_AT: usize = 88;
const TARGET_ID_AT: usize = 96;
const SLOTS_AT: usize = 128;
const SLOT_HEADER: usize = 64;
// SlotHeader offsets.
const SEQUENCE: usize = 0;
const WIDTH: usize = 8;
const HEIGHT: usize = 12;
const STRIDE: usize = 16;
const FORMAT: usize = 20;
const UPDATE: usize = 24;
const QPC: usize = 32;
const RECT: usize = 40;

/// DXGI_FORMAT_B8G8R8A8_UNORM and its sRGB twin: the formats IddCx surfaces come in.
const FORMAT_BGRA: u32 = 87;
const FORMAT_BGRA_SRGB: u32 = 91;

/// How often a read is retried when the driver rewrote the slot under it. The driver alternates
/// two slots, so a retry only happens when it wrote twice during one copy.
const RETRIES: usize = 8;

/// A mapped section, as raw memory another process writes. Reads of the fields the driver
/// changes go through atomics; pixels are copied and then validated by the slot's sequence.
pub struct View {
    base: *const u8,
    len: usize,
}

/// The header's state at one moment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    pub slot_count: u32,
    pub slot_bytes: u32,
    pub max_width: u32,
    pub max_height: u32,
    /// The OS committed a mode on an active path.
    pub active: bool,
    /// The OS assigned a swapchain: it composes the desktop for this monitor.
    pub on: bool,
    /// The mode the OS drives, while a path is active.
    pub mode: Option<(u32, u32)>,
    /// Its refresh rate, numerator and denominator.
    pub refresh: (u32, u32),
    pub modesets: u64,
    pub frames: u64,
    pub updates: u64,
    pub updates_at_modeset: u64,
    pub latest: u32,
    pub last_error: i32,
    pub adapter_luid: u64,
    pub target_id: u32,
}

impl Header {
    /// Updates since the mode was last set, as `Picture::updates` counts them.
    pub fn updates_since_modeset(&self) -> u64 {
        self.updates.saturating_sub(self.updates_at_modeset)
    }

    /// The refresh rate in Hz, if a mode is set.
    pub fn refresh_hz(&self) -> Option<f64> {
        (self.refresh.1 != 0).then_some(self.refresh.0 as f64 / self.refresh.1 as f64)
    }
}

/// One completed frame, copied out of its slot.
#[derive(Debug, Clone)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub format: u32,
    /// Which update this was (the header's `updates` count when it was written).
    pub update: u64,
    pub qpc: i64,
    pub rect: [u32; 4],
    /// `stride * height` bytes of BGRA.
    pub pixels: Vec<u8>,
}

// SAFETY: the view is plain memory; every read of it is either atomic or a copy validated by a
// sequence, so sharing it between threads is no different from sharing it with the driver.
unsafe impl Send for View {}
unsafe impl Sync for View {}

impl View {
    /// # Safety
    /// `base` must be valid for reads of `len` bytes for the life of the view, and aligned to 8.
    pub unsafe fn new(base: *const u8, len: usize) -> Self {
        View { base, len }
    }

    fn u32_at(&self, at: usize) -> u32 {
        assert!(at + 4 <= self.len && at % 4 == 0);
        // SAFETY: in bounds and aligned, per the assert and `new`'s contract.
        unsafe { (*(self.base.add(at) as *const AtomicU32)).load(Ordering::Acquire) }
    }

    fn u64_at(&self, at: usize) -> u64 {
        assert!(at + 8 <= self.len && at % 8 == 0);
        // SAFETY: as above.
        unsafe { (*(self.base.add(at) as *const AtomicU64)).load(Ordering::Acquire) }
    }

    /// The header, if the driver finished writing it and it fits the mapping.
    pub fn header(&self) -> Option<Header> {
        if self.len < SLOTS_AT + 2 * SLOT_HEADER
            || self.u32_at(MAGIC_AT) != MAGIC
            || self.u32_at(VERSION_AT) != VERSION
        {
            return None;
        }
        let (header_bytes, slot_count, slot_bytes) = (
            self.u32_at(HEADER_BYTES_AT),
            self.u32_at(SLOT_COUNT_AT),
            self.u32_at(SLOT_BYTES_AT),
        );
        let (max_width, max_height) = (self.u32_at(MAX_WIDTH_AT), self.u32_at(MAX_HEIGHT_AT));
        let needed = header_bytes as u64 + slot_count as u64 * slot_bytes as u64;
        if slot_count != 2
            || (header_bytes as usize) < SLOTS_AT + 2 * SLOT_HEADER
            || needed > self.len as u64
            || (max_width as u64 * max_height as u64 * 4) > slot_bytes as u64
        {
            return None;
        }
        let flags = self.u32_at(FLAGS_AT);
        let mode = self.u64_at(MODE_AT);
        let refresh = self.u64_at(REFRESH_AT);
        let (w, h) = (mode as u32, (mode >> 32) as u32);
        Some(Header {
            slot_count,
            slot_bytes,
            max_width,
            max_height,
            active: flags & FLAG_ACTIVE != 0,
            on: flags & FLAG_ON != 0,
            mode: (flags & FLAG_ACTIVE != 0 && w != 0 && h != 0).then_some((w, h)),
            refresh: (refresh as u32, (refresh >> 32) as u32),
            modesets: self.u64_at(MODESETS_AT),
            frames: self.u64_at(FRAMES_AT),
            updates: self.u64_at(UPDATES_AT),
            updates_at_modeset: self.u64_at(UPDATES_AT_MODESET_AT),
            latest: self.u32_at(LATEST_AT),
            last_error: self.u32_at(LAST_ERROR_AT) as i32,
            adapter_luid: self.u64_at(ADAPTER_LUID_AT),
            target_id: self.u32_at(TARGET_ID_AT),
        })
    }

    /// The frame the driver completed last, or `None` before the first, or if the driver kept
    /// rewriting it through every retry.
    pub fn latest_frame(&self, header: &Header) -> Option<Frame> {
        for _ in 0..RETRIES {
            let slot = self.u32_at(LATEST_AT);
            if slot == NO_SLOT || slot >= header.slot_count {
                return None;
            }
            let at = SLOTS_AT + slot as usize * SLOT_HEADER;
            let before = self.u64_at(at + SEQUENCE);
            if before % 2 == 1 {
                std::thread::yield_now();
                continue;
            }
            let (width, height, stride) = (
                self.u32_at(at + WIDTH),
                self.u32_at(at + HEIGHT),
                self.u32_at(at + STRIDE),
            );
            let bytes = stride as u64 * height as u64;
            if width > header.max_width
                || height > header.max_height
                || (stride as u64) < width as u64 * 4
                || bytes > header.slot_bytes as u64
            {
                // Read mid-write: the sequence check below would reject it anyway.
                std::thread::yield_now();
                continue;
            }
            let mut pixels = vec![0u8; bytes as usize];
            let offset =
                self.u32_at(HEADER_BYTES_AT) as usize + slot as usize * header.slot_bytes as usize;
            // SAFETY: `header()` checked that both slots lie inside the mapping, and `bytes` is
            // within one slot. A concurrent write makes the copy torn, never out of bounds, and
            // the sequence check discards a torn copy.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    self.base.add(offset),
                    pixels.as_mut_ptr(),
                    pixels.len(),
                )
            };
            let frame = Frame {
                width,
                height,
                stride,
                format: self.u32_at(at + FORMAT),
                update: self.u64_at(at + UPDATE),
                qpc: self.u64_at(at + QPC) as i64,
                rect: [0, 1, 2, 3].map(|i| self.u32_at(at + RECT + 4 * i)),
                pixels,
            };
            // The copy's reads must not move past the second sequence read.
            fence(Ordering::Acquire);
            if self.u64_at(at + SEQUENCE) == before {
                return Some(frame);
            }
        }
        None
    }
}

/// BGRA rows, `stride` bytes apart, to tightly packed RGB: what `Picture::rgb` holds. The alpha
/// byte is dropped: the desktop image is opaque, and IddCx does not promise what it holds.
pub fn bgra_to_rgb(bgra: &[u8], width: u32, height: u32, stride: u32) -> Vec<u8> {
    let (w, stride) = (width as usize, stride as usize);
    let mut rgb = Vec::with_capacity(w * height as usize * 3);
    for row in bgra.chunks(stride).take(height as usize) {
        for p in row[..w * 4].chunks_exact(4) {
            rgb.extend_from_slice(&[p[2], p[1], p[0]]);
        }
    }
    rgb
}

/// The picture now, as `Monitor::picture` defines it: `None` while no mode is set; black at the
/// mode's size until the first frame drawn in that mode arrives, as a monitor shows nothing
/// until it is drawn on; otherwise the last frame. `now_qpc` and `qpc_hz` are this machine's
/// QueryPerformanceCounter and frequency, which the driver stamped the frame with.
pub fn picture(view: &View, now_qpc: i64, qpc_hz: i64) -> Option<Picture> {
    let header = view.header()?;
    let (width, height) = header.mode?;
    let frame = view.latest_frame(&header).filter(|f| {
        (f.width, f.height) == (width, height)
            && f.update > header.updates_at_modeset
            && matches!(f.format, FORMAT_BGRA | FORMAT_BGRA_SRGB)
    });
    let Some(frame) = frame else {
        return Some(Picture {
            width,
            height,
            rgb: vec![0; width as usize * height as usize * 3],
            updates: 0,
            since_update: None,
            last_rect: None,
            on: header.on,
        });
    };
    let since = (qpc_hz > 0 && now_qpc >= frame.qpc)
        .then(|| Duration::from_secs_f64((now_qpc - frame.qpc) as f64 / qpc_hz as f64));
    Some(Picture {
        width,
        height,
        rgb: bgra_to_rgb(&frame.pixels, frame.width, frame.height, frame.stride),
        updates: header.updates_since_modeset(),
        since_update: since,
        last_rect: Some(frame.rect),
        on: header.on,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A section as the driver lays it out (CreateFrameSection, Publish and
    /// EvtAdapterCommitModes in drivers/idd/src), in 8-aligned memory.
    pub struct FakeSection {
        pub words: Vec<u64>,
    }

    impl FakeSection {
        pub fn new(max_width: u32, max_height: u32) -> Self {
            let slot_bytes = max_width * max_height * 4;
            let len = 4096 + 2 * slot_bytes as usize;
            let mut s = FakeSection {
                words: vec![0; len.div_ceil(8)],
            };
            for (at, v) in [
                (VERSION_AT, VERSION),
                (HEADER_BYTES_AT, 4096),
                (SLOT_COUNT_AT, 2),
                (SLOT_BYTES_AT, slot_bytes),
                (MAX_WIDTH_AT, max_width),
                (MAX_HEIGHT_AT, max_height),
                (LATEST_AT, NO_SLOT),
                (MAGIC_AT, MAGIC),
            ] {
                s.put32(at, v);
            }
            s
        }

        fn bytes(&mut self) -> &mut [u8] {
            // SAFETY: a u64 buffer viewed as its bytes.
            unsafe {
                std::slice::from_raw_parts_mut(
                    self.words.as_mut_ptr() as *mut u8,
                    self.words.len() * 8,
                )
            }
        }

        pub fn put32(&mut self, at: usize, v: u32) {
            self.bytes()[at..at + 4].copy_from_slice(&v.to_le_bytes());
        }

        pub fn put64(&mut self, at: usize, v: u64) {
            self.bytes()[at..at + 8].copy_from_slice(&v.to_le_bytes());
        }

        fn get64(&mut self, at: usize) -> u64 {
            u64::from_le_bytes(self.bytes()[at..at + 8].try_into().unwrap())
        }

        pub fn commit(&mut self, width: u32, height: u32, refresh: (u32, u32)) {
            let updates = self.get64(UPDATES_AT);
            self.put64(MODE_AT, width as u64 | (height as u64) << 32);
            self.put64(REFRESH_AT, refresh.0 as u64 | (refresh.1 as u64) << 32);
            self.put64(UPDATES_AT_MODESET_AT, updates);
            let modesets = self.get64(MODESETS_AT);
            self.put64(MODESETS_AT, modesets + 1);
            self.put32(FLAGS_AT, FLAG_ACTIVE | FLAG_ON);
        }

        /// Writes a frame as Publish does: into the slot after the latest, then publishes it.
        pub fn publish(
            &mut self,
            width: u32,
            height: u32,
            pixel: impl Fn(u32, u32) -> [u8; 4],
            qpc: i64,
            rect: [u32; 4],
        ) {
            let latest =
                u32::from_le_bytes(self.bytes()[LATEST_AT..LATEST_AT + 4].try_into().unwrap());
            let slot = if latest == 0 { 1 } else { 0 };
            let at = SLOTS_AT + slot * SLOT_HEADER;
            let seq = self.get64(at);
            self.put64(at, seq + 1);
            let slot_bytes = u32::from_le_bytes(
                self.bytes()[SLOT_BYTES_AT..SLOT_BYTES_AT + 4]
                    .try_into()
                    .unwrap(),
            ) as usize;
            let base = 4096 + slot * slot_bytes;
            for y in 0..height {
                for x in 0..width {
                    let o = base + ((y * width + x) * 4) as usize;
                    self.bytes()[o..o + 4].copy_from_slice(&pixel(x, y));
                }
            }
            let updates = self.get64(UPDATES_AT) + 1;
            self.put64(UPDATES_AT, updates);
            let frames = self.get64(FRAMES_AT) + 1;
            self.put64(FRAMES_AT, frames);
            for (o, v) in [
                (WIDTH, width),
                (HEIGHT, height),
                (STRIDE, width * 4),
                (FORMAT, FORMAT_BGRA),
            ] {
                self.put32(at + o, v);
            }
            self.put64(at + UPDATE, updates);
            self.put64(at + QPC, qpc as u64);
            for (i, v) in rect.iter().enumerate() {
                self.put32(at + RECT + 4 * i, *v);
            }
            self.put64(at, seq + 2);
            self.put32(LATEST_AT, slot as u32);
        }

        pub fn view(&self) -> View {
            // SAFETY: the buffer outlives every view in these tests and is 8-aligned.
            unsafe { View::new(self.words.as_ptr() as *const u8, self.words.len() * 8) }
        }
    }

    #[test]
    fn bgra_rows_become_rgb() {
        // Two rows of two pixels with a padded stride of 12 bytes.
        let bgra = [
            1, 2, 3, 255, 4, 5, 6, 255, 9, 9, 9, 9, 10, 20, 30, 0, 40, 50, 60, 0, 9, 9, 9, 9,
        ];
        assert_eq!(
            bgra_to_rgb(&bgra, 2, 2, 12),
            [3, 2, 1, 6, 5, 4, 30, 20, 10, 60, 50, 40]
        );
    }

    #[test]
    fn a_header_parses_and_a_bad_one_does_not() {
        let mut s = FakeSection::new(1280, 800);
        let h = s.view().header().unwrap();
        assert_eq!(
            (h.max_width, h.max_height, h.slot_bytes, h.latest),
            (1280, 800, 1280 * 800 * 4, NO_SLOT)
        );
        assert_eq!(
            (h.active, h.on, h.mode, h.refresh_hz()),
            (false, false, None, None)
        );
        assert!(picture(&s.view(), 0, 1).is_none(), "no mode, no picture");

        s.commit(1280, 720, (71_000_000, 1440 * 823));
        let h = s.view().header().unwrap();
        assert_eq!(h.mode, Some((1280, 720)));
        assert!((h.refresh_hz().unwrap() - 59.91).abs() < 0.01);
        assert_eq!(h.modesets, 1);

        let mut wrong = FakeSection::new(640, 480);
        wrong.put32(VERSION_AT, 2);
        assert!(wrong.view().header().is_none(), "another layout version");
        let mut short = FakeSection::new(640, 480);
        short.put32(SLOT_BYTES_AT, 1 << 30);
        assert!(short.view().header().is_none(), "slots past the mapping");
        let mut blank = FakeSection::new(640, 480);
        blank.put32(MAGIC_AT, 0);
        assert!(blank.view().header().is_none(), "not yet written");
    }

    #[test]
    fn pictures_come_from_the_latest_slot() {
        let mut s = FakeSection::new(1280, 800);
        s.commit(640, 480, (60, 1));
        let p = picture(&s.view(), 0, 1).unwrap();
        assert_eq!(
            (p.width, p.height, p.updates, p.since_update, p.on),
            (640, 480, 0, None, true)
        );
        assert!(p.rgb.iter().all(|&b| b == 0), "black until drawn");

        // Red, then a blue frame on the other slot: the blue one is the picture.
        s.publish(640, 480, |_, _| [0, 0, 255, 255], 1_000, [0, 0, 640, 480]);
        s.publish(
            640,
            480,
            |x, _| {
                if x < 10 {
                    [255, 0, 0, 255]
                } else {
                    [0, 255, 0, 255]
                }
            },
            3_000,
            [0, 0, 10, 480],
        );
        let p = picture(&s.view(), 13_000, 10_000).unwrap();
        assert_eq!(p.updates, 2);
        assert_eq!(p.last_rect, Some([0, 0, 10, 480]));
        assert_eq!(p.since_update, Some(Duration::from_secs(1)));
        assert_eq!(&p.rgb[..3], &[0, 0, 255], "blue at the left");
        assert_eq!(&p.rgb[30..33], &[0, 255, 0], "green from x=10");
        assert_eq!(p.rgb.len(), 640 * 480 * 3);

        // A new mode: black at its size until a frame of that size comes.
        s.commit(1280, 800, (60, 1));
        let p = picture(&s.view(), 0, 1).unwrap();
        assert_eq!((p.width, p.height, p.updates), (1280, 800, 0));
        assert!(p.rgb.iter().all(|&b| b == 0));
        s.publish(1280, 800, |_, _| [1, 2, 3, 0], 5, [0, 0, 1280, 800]);
        let p = picture(&s.view(), 5, 1).unwrap();
        assert_eq!((p.updates, &p.rgb[..3]), (1, &[3u8, 2, 1][..]));
    }

    #[test]
    fn a_slot_being_written_is_not_read() {
        let mut s = FakeSection::new(640, 480);
        s.commit(640, 480, (60, 1));
        s.publish(640, 480, |_, _| [9, 9, 9, 9], 0, [0, 0, 640, 480]);
        // The driver is mid-write on the latest slot (odd sequence): no frame, never a torn one.
        let at = SLOTS_AT; // slot 0 was the first one written
        s.put64(at + SEQUENCE, 3);
        let view = s.view();
        let header = view.header().unwrap();
        assert!(view.latest_frame(&header).is_none());
        let p = picture(&view, 0, 1).unwrap();
        assert_eq!(p.updates, 0, "shown as not yet drawn");
        s.put64(at + SEQUENCE, 4);
        assert!(s.view().latest_frame(&header).is_some());
    }

    #[test]
    fn layout_matches_section_h() {
        // section.h's static_asserts, restated: the two sides agree on every offset.
        assert_eq!(
            (
                FLAGS_AT,
                MODE_AT,
                UPDATES_AT_MODESET_AT,
                LATEST_AT,
                ADAPTER_LUID_AT,
                TARGET_ID_AT,
                SLOTS_AT
            ),
            (28, 32, 72, 80, 88, 96, 128)
        );
        assert_eq!(SLOTS_AT + 2 * SLOT_HEADER, 256);
        assert_eq!(
            (SEQUENCE, WIDTH, STRIDE, FORMAT, UPDATE, QPC, RECT),
            (0, 8, 16, 20, 24, 32, 40)
        );
        assert_eq!(&MAGIC.to_le_bytes(), b"AHID");
    }
}
