//! The daemon <-> filter channel: one named section per plugged camera.
//!
//! The filter runs inside whatever application opened the camera, so frames have to cross
//! a process boundary neither side chose; a named section is the cheapest crossing Windows
//! has. The section carries both directions:
//!
//! - **frames**, daemon to filter: three slots of packed YUY2 (core's `VideoFormat`
//!   layout, top row first), each behind a seqlock. The writer publishes into the slot
//!   after the one it published last, bumping that slot's sequence to odd before the copy
//!   and back to even after; a reader takes the published index, reads the sequence, copies,
//!   and reads the sequence again. Three slots mean the writer must lap a reader within one
//!   copy for a retry to happen at all.
//! - **seats**, filter to daemon: each streaming filter instance claims a seat and stamps
//!   it on every frame it pushes, with its process id and the media type it negotiated, and
//!   counts every frame delivered. A seat whose stamp stops moving belongs to an app that
//!   stopped pulling (or crashed, which says nothing), so the daemon counts only fresh ones.
//!
//! The daemon publishes at the camera's own frame rate even when the picture is still, so
//! `published` moving is also the liveness signal: a filter that sees it stand still knows
//! the daemon is gone and shows black, without any handle telling it.
//!
//! Layout, every block on its own 64-byte line so a writer's stores never share a line a
//! reader is copying from:
//!
//! ```text
//! line 0          Header   magic "AHC1", version, width, height, fps, slots, frame bytes,
//!                          owner pid, latest slot, published count
//! line 1          Feedback frames delivered, seat claims
//! lines 2..2+8    Seat x8  cookie (0 = free), last stamp (GetTickCount64 ms), pid, subtype
//! then x3         Slot     sequence on its own line, then the frame, padded to a line
//! ```

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use windows::core::{Error, Result};
use windows::Win32::Foundation::E_FAIL;
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::System::Threading::GetCurrentProcessId;

use crate::format::Subtype;
use crate::section::View;

/// "AHC1" in the order the bytes land, so a hex dump of the section identifies itself.
const MAGIC: u32 = u32::from_le_bytes(*b"AHC1");
const VERSION: u32 = 1;
const SLOTS: usize = 3;
/// More than anyone opens one camera in at once; an app that finds every seat taken still
/// gets frames, it just goes uncounted.
pub const SEATS: usize = 8;
/// A reader gives up rather than spinning: a caller that misses one frame asks again on
/// its next frame.
const RETRIES: u32 = 4;

const LINE: usize = 64;
const SEATS_AT: usize = 2 * LINE;
const SLOTS_AT: usize = SEATS_AT + SEATS * LINE;

#[repr(C)]
struct Header {
    magic: u32,
    version: u32,
    width: u32,
    height: u32,
    fps: u32,
    slots: u32,
    frame_bytes: u32,
    owner_pid: u32,
    /// The slot most recently finished.
    latest: AtomicU32,
    _pad: u32,
    /// Frames published since the daemon created the section.
    published: AtomicU64,
}

#[repr(C)]
struct Feedback {
    /// Frames all filters together have handed to apps.
    delivered: AtomicU64,
    /// Bumped per claim, so no two live seats ever carry the same cookie.
    claims: AtomicU64,
}

#[repr(C)]
struct Cell {
    /// Which claim holds this seat. Zero is free, so a cookie is never zero.
    cookie: AtomicU64,
    /// GetTickCount64 when the holder last pushed a frame.
    beat: AtomicU64,
    pid: AtomicU32,
    /// `Subtype::code` of the media type the holder's app negotiated.
    subtype: AtomicU32,
}

const _: () = assert!(std::mem::size_of::<Header>() <= LINE);
const _: () = assert!(std::mem::size_of::<Feedback>() <= LINE);
const _: () = assert!(std::mem::size_of::<Cell>() <= LINE);

fn slot_stride(frame_bytes: usize) -> usize {
    LINE + frame_bytes.div_ceil(LINE) * LINE
}

/// Bytes a section for frames of `frame_bytes` needs.
pub fn section_bytes(frame_bytes: usize) -> usize {
    SLOTS_AT + SLOTS * slot_stride(frame_bytes)
}

fn header(view: &View) -> &Header {
    unsafe { &*(view.base() as *const Header) }
}

fn feedback(view: &View) -> &Feedback {
    unsafe { &*(view.base().add(LINE) as *const Feedback) }
}

fn cell(view: &View, index: usize) -> &Cell {
    unsafe { &*(view.base().add(SEATS_AT + index * LINE) as *const Cell) }
}

fn slot(view: &View, frame_bytes: usize, index: usize) -> (&AtomicU32, *mut u8) {
    let at = unsafe { view.base().add(SLOTS_AT + index * slot_stride(frame_bytes)) };
    (unsafe { &*(at as *const AtomicU32) }, unsafe {
        at.add(LINE)
    })
}

/// How long a seat's stamp may stand still and still count: a second, or three frames at
/// a slow rate, so an app that merely stuttered keeps its seat.
fn fresh_ms(fps: u32) -> u64 {
    (3000 / fps.max(1) as u64).max(1000)
}

/// An app pulling frames, as its seat describes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Viewer {
    pub pid: u32,
    /// What the app negotiated, if the filter recorded a type we know.
    pub subtype: Option<Subtype>,
}

/// The daemon's end.
pub struct Writer {
    view: View,
    frame_bytes: usize,
    fps: u32,
}

impl Writer {
    /// Create the section and describe the frames that will arrive in it. The header is
    /// written before anything is published and never again, so a reader that checks it
    /// once can trust it.
    pub fn create(name: &str, width: u32, height: u32, fps: u32) -> Result<Self> {
        let frame_bytes = width as usize * height as usize * 2;
        let view = View::create(name, section_bytes(frame_bytes))?;
        unsafe {
            let raw = view.base() as *mut Header;
            (*raw).magic = MAGIC;
            (*raw).version = VERSION;
            (*raw).width = width;
            (*raw).height = height;
            (*raw).fps = fps;
            (*raw).slots = SLOTS as u32;
            (*raw).frame_bytes = frame_bytes as u32;
            (*raw).owner_pid = GetCurrentProcessId();
        }
        Ok(Self {
            view,
            frame_bytes,
            fps,
        })
    }

    /// Publish one YUY2 frame of exactly the section's size, top row first. Never blocks: a
    /// frame written before the last one was read is simply the one no reader sees. A
    /// frame of the wrong size is dropped.
    pub fn publish(&self, frame: &[u8]) {
        if frame.len() != self.frame_bytes {
            return;
        }
        let header = header(&self.view);
        let index = (header.published.load(Ordering::Relaxed) % SLOTS as u64) as usize;
        let (seq, pixels) = slot(&self.view, self.frame_bytes, index);
        seq.fetch_add(1, Ordering::AcqRel);
        unsafe { std::ptr::copy_nonoverlapping(frame.as_ptr(), pixels, self.frame_bytes) };
        seq.fetch_add(1, Ordering::AcqRel);
        header.latest.store(index as u32, Ordering::Release);
        header.published.fetch_add(1, Ordering::AcqRel);
    }

    pub fn published(&self) -> u64 {
        header(&self.view).published.load(Ordering::Acquire)
    }

    /// Frames all filters have handed to apps, repeats included.
    pub fn delivered(&self) -> u64 {
        feedback(&self.view).delivered.load(Ordering::Acquire)
    }

    /// The apps pulling frames now, freeing the seats of any that stopped without saying
    /// so (a crash says nothing).
    pub fn viewers(&self) -> Vec<Viewer> {
        let now = unsafe { GetTickCount64() };
        let fresh = fresh_ms(self.fps);
        let mut out = Vec::new();
        for index in 0..SEATS {
            let cell = cell(&self.view, index);
            let cookie = cell.cookie.load(Ordering::Acquire);
            if cookie == 0 {
                continue;
            }
            if now.saturating_sub(cell.beat.load(Ordering::Acquire)) <= fresh {
                out.push(Viewer {
                    pid: cell.pid.load(Ordering::Acquire),
                    subtype: Subtype::from_code(cell.subtype.load(Ordering::Acquire)),
                });
            } else {
                // Compared, not stored: the holder may have re-claimed between the loads.
                let _ =
                    cell.cookie
                        .compare_exchange(cookie, 0, Ordering::AcqRel, Ordering::Relaxed);
            }
        }
        out
    }
}

/// The filter's end of one section.
pub struct Reader {
    view: View,
    width: u32,
    height: u32,
    frame_bytes: usize,
}

/// A seat a [`Reader`] holds for its filter: which cell, and the cookie that proves it.
pub struct Seat {
    index: usize,
    cookie: u64,
}

impl Reader {
    /// Open a section, or fail because its daemon is gone or it is not a section of ours.
    /// The header's geometry is checked against what the mapping really holds before a
    /// byte of a slot is trusted.
    pub fn open(name: &str) -> Result<Self> {
        let view = View::open(name)?;
        if view.len() < LINE {
            return Err(Error::from(E_FAIL));
        }
        let h = header(&view);
        let frame_bytes = h.width as usize * h.height as usize * 2;
        if h.magic != MAGIC
            || h.version != VERSION
            || h.slots as usize != SLOTS
            || h.frame_bytes as usize != frame_bytes
            || view.len() < section_bytes(frame_bytes)
        {
            return Err(Error::from(E_FAIL));
        }
        let (width, height) = (h.width, h.height);
        Ok(Self {
            view,
            width,
            height,
            frame_bytes,
        })
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Copy the newest published frame into `out` (exactly one frame's bytes), returning
    /// the publish count it was taken at, or `None` if nothing is published yet or every
    /// attempt was overtaken. The count is how a caller tells a fresh frame from a repeat.
    pub fn read_into(&self, out: &mut [u8]) -> Option<u64> {
        if out.len() != self.frame_bytes {
            return None;
        }
        let header = header(&self.view);
        if header.published.load(Ordering::Acquire) == 0 {
            return None;
        }
        for _ in 0..RETRIES {
            let index = header.latest.load(Ordering::Acquire) as usize;
            if index >= SLOTS {
                return None;
            }
            let (seq, pixels) = slot(&self.view, self.frame_bytes, index);
            let before = seq.load(Ordering::Acquire);
            if before % 2 == 1 {
                continue;
            }
            let published = header.published.load(Ordering::Acquire);
            unsafe {
                std::ptr::copy_nonoverlapping(
                    pixels as *const u8,
                    out.as_mut_ptr(),
                    self.frame_bytes,
                )
            };
            if seq.load(Ordering::Acquire) == before {
                return Some(published);
            }
        }
        None
    }

    /// Take the first free seat for this process and the type it streams, or `None` when
    /// every one is held.
    pub fn claim(&self, subtype: Subtype) -> Option<Seat> {
        let now = unsafe { GetTickCount64() };
        let cookie = feedback(&self.view).claims.fetch_add(1, Ordering::AcqRel) + 1;
        let pid = unsafe { GetCurrentProcessId() };
        for index in 0..SEATS {
            let cell = cell(&self.view, index);
            if cell.cookie.load(Ordering::Acquire) != 0 {
                continue;
            }
            // Stamped before the cookie is published, so the daemon never sees a held seat
            // carrying its last holder's stamp and frees it again on the spot.
            cell.beat.store(now, Ordering::Release);
            cell.pid.store(pid, Ordering::Release);
            cell.subtype.store(subtype.code(), Ordering::Release);
            if cell
                .cookie
                .compare_exchange(0, cookie, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
            {
                return Some(Seat { index, cookie });
            }
        }
        None
    }

    /// Say this filter pushed another frame. `false` if the daemon freed the seat in the
    /// meantime (the app stalled past the freshness window); the caller claims again.
    pub fn beat(&self, seat: &Seat) -> bool {
        let cell = cell(&self.view, seat.index);
        // Checked before the stamp: a freed seat may already have a new holder.
        if cell.cookie.load(Ordering::Acquire) != seat.cookie {
            return false;
        }
        cell.beat
            .store(unsafe { GetTickCount64() }, Ordering::Release);
        feedback(&self.view)
            .delivered
            .fetch_add(1, Ordering::AcqRel);
        true
    }

    pub fn release(&self, seat: Seat) {
        let _ = cell(&self.view, seat.index).cookie.compare_exchange(
            seat.cookie,
            0,
            Ordering::AcqRel,
            Ordering::Relaxed,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(tag: &str) -> String {
        format!(
            r"Local\agent-hardware-camera-test-{}-{tag}",
            std::process::id()
        )
    }

    #[test]
    fn frames_cross_and_seats_count() {
        let name = name("cross");
        let writer = Writer::create(&name, 16, 4, 30).unwrap();
        let reader = Reader::open(&name).unwrap();
        assert_eq!(reader.size(), (16, 4));
        let mut out = vec![0u8; 16 * 4 * 2];
        assert_eq!(reader.read_into(&mut out), None, "nothing published yet");
        let frame: Vec<u8> = (0..128u8).collect();
        writer.publish(&frame);
        writer.publish(&frame[..10]);
        assert_eq!(reader.read_into(&mut out), Some(1));
        assert_eq!(out, frame);

        assert!(writer.viewers().is_empty());
        let seat = reader.claim(Subtype::Rgb24).unwrap();
        assert!(reader.beat(&seat));
        let viewers = writer.viewers();
        assert_eq!(
            viewers,
            vec![Viewer {
                pid: std::process::id(),
                subtype: Some(Subtype::Rgb24)
            }]
        );
        assert_eq!(writer.delivered(), 1);
        reader.release(seat);
        assert!(writer.viewers().is_empty());
    }

    #[test]
    fn a_name_is_never_shared_by_two_writers() {
        let name = name("twice");
        let _first = Writer::create(&name, 16, 4, 30).unwrap();
        assert!(Writer::create(&name, 16, 4, 30).is_err());
    }
}
