//! The daemon <-> media source channel: one file-backed section per plugged camera.
//!
//! ## Who creates it, and where
//!
//! The daemon is a normal user's process in the interactive session; the source runs in the
//! Frame Server, a LocalService svchost in session 0 ("Frame Server Custom Media Source":
//! "runs as Local Service", "runs in Session 0"). A named section cannot join them cheaply:
//!
//! - `Local\` names resolve per session, so the two ends would never meet;
//! - a `Global\` *file mapping* made outside session 0 needs SeCreateGlobalPrivilege
//!   ("Kernel Object Namespaces"), which a standard user lacks, so the daemon cannot create one;
//! - the service could create the `Global\` section, but it exists only while an app has the
//!   camera open, it would need to know which user to grant, and the daemon would have to
//!   poll for it.
//!
//! So the section is backed by a **file the daemon creates**, in the directory the elevated
//! registration made for it (`%ProgramData%\agent-hardware\mfcam`, recorded in HKLM so both
//! ends read the same path, see [`crate::registration`]). Views of one file are coherent
//! across processes, whatever mapping object they came through ("Creating a File Mapping
//! Object": file views backed by the same file are coherent, remote files excepted), so the
//! pages are the same memory on both sides; `FILE_ATTRIBUTE_TEMPORARY` keeps the cache
//! manager from writing them to disk while memory allows.
//!
//! - **Claim**: a slot is free when `slot-<n>.frames` does not exist. `CREATE_NEW` is the
//!   claim, atomic in the file system, so two daemons (even in different sessions or of
//!   different users) never share a slot.
//! - **Release**: the daemon opens the file `FILE_FLAG_DELETE_ON_CLOSE`. Unplug, or the
//!   daemon dying, closes the handle and the file goes; a source still mapping it keeps the
//!   pages until it lets go, and while it does the name is delete-pending, so neither a new
//!   claim nor a new source can meet the dead camera's file.
//! - **Security**: the file carries an explicit, protected DACL ([`FILE_SDDL`]): full access
//!   for its owner (the daemon's user) and SYSTEM, read and write for LocalService (the Frame
//!   Server's account; its service SID type is unrestricted, so the account's ACE is what
//!   counts). Other users get nothing. The source writes back into the section (who is
//!   streaming, frames delivered), hence write.
//!
//! ## Layout
//!
//! Frames, daemon to source: three slots of packed YUY2 (core's `VideoFormat` layout, top row
//! first), each behind a seqlock, as `agent-hardware-vcam`'s channel does: the writer bumps a
//! slot's sequence to odd, copies, bumps it to even, then publishes the slot index; a reader
//! takes the index, reads the sequence, copies, and checks the sequence again. The daemon
//! publishes at the camera's frame rate even when the picture is still, so `published`
//! standing still tells the source the daemon is gone and it shows black. There is no event:
//! the source runs on its own frame clock, as a sensor does, and takes the newest frame.
//!
//! Feedback, source to daemon: whether a stream is running, the subtype it negotiated, the
//! source's pid, frames delivered and when the last one went (GetTickCount64, which is
//! machine-wide, so both sessions read the same clock).
//!
//! Every block starts a 64-byte line, so a writer's stores never share a line a reader is
//! copying from:
//!
//! ```text
//! line 0      Header    magic "AHM1", version, width, height, fps, frame bytes, owner pid,
//!                       latest slot, published count
//! line 1      Feedback  delivered, beat, streams running, subtype, source pid
//! then x3     Slot      sequence on its own line, then the frame, padded to a line
//! ```

use std::fs;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, LocalFree, ERROR_ACCESS_DENIED, ERROR_FILE_EXISTS, GENERIC_READ, GENERIC_WRITE,
    HANDLE, HLOCAL,
};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, CREATE_NEW, FILE_ATTRIBUTE_TEMPORARY, FILE_FLAG_DELETE_ON_CLOSE,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::Memory::{
    CreateFileMappingW, MapViewOfFile, UnmapViewOfFile, VirtualQuery, FILE_MAP_READ,
    FILE_MAP_WRITE, MEMORY_BASIC_INFORMATION, MEMORY_MAPPED_VIEW_ADDRESS, PAGE_READWRITE,
};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::System::Threading::GetCurrentProcessId;

use crate::convert::Subtype;

/// "AHM1" in the order the bytes land, so a hex dump of the file identifies itself.
const MAGIC: u32 = u32::from_le_bytes(*b"AHM1");
/// Bumped whenever the layout changes: a source from another build then refuses the file
/// and shows black rather than misreading it.
pub const VERSION: u32 = 1;
const SLOTS: usize = 3;
/// A reader gives up rather than spinning: it shows the frame it had and tries next frame.
const RETRIES: u32 = 4;

const LINE: usize = 64;
const FEEDBACK_AT: usize = LINE;
const SLOTS_AT: usize = 2 * LINE;

/// The frame file's DACL, in SDDL: protected (`P`, nothing inherited), full access for
/// SYSTEM and the owner (`OW`, owner rights: the daemon's user), generic read and write for
/// LocalService (`LS`), where the Frame Server runs.
pub const FILE_SDDL: &str = "D:P(A;;FA;;;SY)(A;;FA;;;OW)(A;;FRFW;;;LS)";

#[repr(C)]
struct Header {
    magic: u32,
    version: u32,
    width: u32,
    height: u32,
    fps: u32,
    frame_bytes: u32,
    owner_pid: u32,
    /// The slot most recently finished.
    latest: AtomicU32,
    /// Frames published since the daemon created the file.
    published: AtomicU64,
}

#[repr(C)]
struct Feedback {
    /// Frames every source instance together has handed to the pipeline.
    delivered: AtomicU64,
    /// GetTickCount64 when the last of them went.
    beat: AtomicU64,
    /// Streams started and not yet stopped, over every source instance.
    running: AtomicU32,
    /// `Subtype::code` of the type the most recently started stream negotiated.
    subtype: AtomicU32,
    /// The process the most recently started stream runs in (the Frame Server's svchost).
    source_pid: AtomicU32,
}

const _: () = assert!(std::mem::size_of::<Header>() <= LINE);
const _: () = assert!(std::mem::size_of::<Feedback>() <= LINE);

/// The frames' size and rate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Geometry {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
}

impl Geometry {
    /// Bytes of one YUY2 frame.
    pub fn yuy2_bytes(&self) -> usize {
        self.width as usize * self.height as usize * 2
    }

    /// One frame's time in Media Foundation's 100 ns units.
    pub fn frame_duration(&self) -> i64 {
        10_000_000 / self.fps.max(1) as i64
    }
}

impl Default for Geometry {
    /// What a source with no frame file offers: core's default camera format.
    fn default() -> Self {
        Geometry {
            width: 640,
            height: 480,
            fps: 30,
        }
    }
}

fn slot_stride(frame_bytes: usize) -> usize {
    LINE + frame_bytes.div_ceil(LINE) * LINE
}

/// Bytes a file for frames of `frame_bytes` needs.
pub fn section_bytes(frame_bytes: usize) -> usize {
    SLOTS_AT + SLOTS * slot_stride(frame_bytes)
}

/// The frame file of `slot` in the registered directory.
pub fn slot_path(dir: &Path, slot: u32) -> PathBuf {
    dir.join(format!("slot-{slot}.frames"))
}

/// How long the source's last delivery may lie in the past and still count as streaming:
/// a second, or three frames at a slow rate.
fn fresh_ms(fps: u32) -> u64 {
    (3000 / fps.max(1) as u64).max(1000)
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// A security descriptor parsed from SDDL, freed on drop.
pub(crate) struct Security(PSECURITY_DESCRIPTOR);

impl Security {
    pub(crate) fn parse(sddl: &str) -> io::Result<Self> {
        let text: Vec<u16> = sddl.encode_utf16().chain(std::iter::once(0)).collect();
        let mut sd = PSECURITY_DESCRIPTOR::default();
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(text.as_ptr()),
                SDDL_REVISION_1,
                &mut sd,
                None,
            )
        }
        .map_err(io::Error::other)?;
        Ok(Self(sd))
    }

    pub(crate) fn descriptor(&self) -> PSECURITY_DESCRIPTOR {
        self.0
    }

    pub(crate) fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0 .0,
            bInheritHandle: false.into(),
        }
    }
}

impl Drop for Security {
    fn drop(&mut self) {
        unsafe {
            let _ = LocalFree(HLOCAL(self.0 .0));
        }
    }
}

/// A file, its mapping and one view of all of it.
struct Mapped {
    file: HANDLE,
    mapping: HANDLE,
    base: *mut u8,
    len: usize,
}

// Shared memory by construction; every access goes through atomics or the seqlock, from
// whichever thread the caller runs on.
unsafe impl Send for Mapped {}
unsafe impl Sync for Mapped {}

impl Mapped {
    /// Map `file` read-write, growing it to `bytes` first if `bytes` is not zero (a mapping
    /// larger than its file extends the file). Takes ownership of `file`.
    fn map(file: HANDLE, bytes: usize) -> io::Result<Self> {
        let mapping = match unsafe {
            CreateFileMappingW(
                file,
                None,
                PAGE_READWRITE,
                (bytes as u64 >> 32) as u32,
                bytes as u32,
                PCWSTR::null(),
            )
        } {
            Ok(mapping) => mapping,
            Err(e) => {
                unsafe {
                    let _ = CloseHandle(file);
                }
                return Err(io::Error::other(e));
            }
        };
        let address = unsafe { MapViewOfFile(mapping, FILE_MAP_READ | FILE_MAP_WRITE, 0, 0, 0) };
        if address.Value.is_null() {
            let error = io::Error::last_os_error();
            unsafe {
                let _ = CloseHandle(mapping);
                let _ = CloseHandle(file);
            }
            return Err(error);
        }
        let mut info = MEMORY_BASIC_INFORMATION::default();
        let got = unsafe {
            VirtualQuery(
                Some(address.Value),
                &mut info,
                std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        let len = if got == 0 { bytes } else { info.RegionSize };
        Ok(Self {
            file,
            mapping,
            base: address.Value as *mut u8,
            len,
        })
    }

    fn header(&self) -> &Header {
        unsafe { &*(self.base as *const Header) }
    }

    fn feedback(&self) -> &Feedback {
        unsafe { &*(self.base.add(FEEDBACK_AT) as *const Feedback) }
    }

    fn slot(&self, frame_bytes: usize, index: usize) -> (&AtomicU32, *mut u8) {
        let at = unsafe { self.base.add(SLOTS_AT + index * slot_stride(frame_bytes)) };
        (unsafe { &*(at as *const AtomicU32) }, unsafe {
            at.add(LINE)
        })
    }
}

impl Drop for Mapped {
    fn drop(&mut self) {
        unsafe {
            let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: self.base as *mut _,
            });
            let _ = CloseHandle(self.mapping);
            let _ = CloseHandle(self.file);
        }
    }
}

/// What the source has reported, as the daemon reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Observed {
    /// A stream is running and delivered a frame within the freshness window. A source in a
    /// process that died leaves `running` raised; the stale beat is what tells.
    pub streaming: bool,
    /// The type the most recently started stream negotiated.
    pub subtype: Option<Subtype>,
    /// The process that stream runs in, zero if none has started.
    pub source_pid: u32,
    pub delivered: u64,
}

/// The daemon's end: it owns the file.
pub struct Writer {
    map: Mapped,
    path: PathBuf,
    geometry: Geometry,
}

impl Writer {
    /// Create the frame file at `path`, failing with `AlreadyExists` if a file is there
    /// (another camera's, or a dead one's a source still maps), and describe the frames that
    /// will arrive in it. The header is written before anything is published and never
    /// again, so a reader that checks it once can trust it.
    pub fn create(path: &Path, geometry: Geometry) -> io::Result<Self> {
        let security = Security::parse(FILE_SDDL)?;
        let attributes = security.attributes();
        let name = wide(path);
        let file = unsafe {
            CreateFileW(
                PCWSTR(name.as_ptr()),
                (GENERIC_READ | GENERIC_WRITE).0,
                // The source maps it too; DELETE so the delete-on-close handle allows that.
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                Some(&attributes),
                CREATE_NEW,
                FILE_ATTRIBUTE_TEMPORARY | FILE_FLAG_DELETE_ON_CLOSE,
                HANDLE::default(),
            )
        };
        let file = match file {
            Ok(file) => file,
            // A delete-pending file refuses opens with access denied: a dead camera's file a
            // source still maps, which is as taken as a live one.
            Err(e)
                if e.code() == ERROR_FILE_EXISTS.to_hresult()
                    || e.code() == ERROR_ACCESS_DENIED.to_hresult() =>
            {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("{} is taken", path.display()),
                ));
            }
            Err(e) => return Err(io::Error::other(e)),
        };
        let frame_bytes = geometry.yuy2_bytes();
        let map = Mapped::map(file, section_bytes(frame_bytes))?;
        unsafe {
            let raw = map.base as *mut Header;
            (*raw).magic = MAGIC;
            (*raw).version = VERSION;
            (*raw).width = geometry.width;
            (*raw).height = geometry.height;
            (*raw).fps = geometry.fps;
            (*raw).frame_bytes = frame_bytes as u32;
            (*raw).owner_pid = GetCurrentProcessId();
        }
        Ok(Self {
            map,
            path: path.to_path_buf(),
            geometry,
        })
    }

    /// Claim the first free slot in `dir`, `0..slots`, and create its file.
    pub fn claim(dir: &Path, slots: u32, geometry: Geometry) -> io::Result<(u32, Self)> {
        for slot in 0..slots {
            match Self::create(&slot_path(dir, slot), geometry) {
                Ok(writer) => return Ok((slot, writer)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("all {slots} camera slots in {} are taken", dir.display()),
        ))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn geometry(&self) -> Geometry {
        self.geometry
    }

    /// Publish one YUY2 frame of exactly the file's size, top row first. Never blocks; a
    /// frame of the wrong size is dropped.
    pub fn publish(&self, frame: &[u8]) {
        let frame_bytes = self.geometry.yuy2_bytes();
        if frame.len() != frame_bytes {
            return;
        }
        let header = self.map.header();
        let index = (header.published.load(Ordering::Relaxed) % SLOTS as u64) as usize;
        let (seq, pixels) = self.map.slot(frame_bytes, index);
        seq.fetch_add(1, Ordering::AcqRel);
        unsafe { std::ptr::copy_nonoverlapping(frame.as_ptr(), pixels, frame_bytes) };
        seq.fetch_add(1, Ordering::AcqRel);
        header.latest.store(index as u32, Ordering::Release);
        header.published.fetch_add(1, Ordering::AcqRel);
    }

    pub fn published(&self) -> u64 {
        self.map.header().published.load(Ordering::Acquire)
    }

    pub fn observed(&self) -> Observed {
        let f = self.map.feedback();
        let beat = f.beat.load(Ordering::Acquire);
        let now = unsafe { GetTickCount64() };
        let running = f.running.load(Ordering::Acquire) > 0;
        Observed {
            streaming: running
                && beat != 0
                && now.saturating_sub(beat) <= fresh_ms(self.geometry.fps),
            subtype: Subtype::from_code(f.subtype.load(Ordering::Acquire)),
            source_pid: f.source_pid.load(Ordering::Acquire),
            delivered: f.delivered.load(Ordering::Acquire),
        }
    }
}

/// The source's end of one file.
pub struct Reader {
    map: Mapped,
    geometry: Geometry,
}

impl Reader {
    /// Open a frame file, or fail because its camera is gone (no file, or delete-pending)
    /// or it is not one of ours. The header's geometry is checked against what the mapping
    /// really holds before a byte of a slot is trusted.
    pub fn open(path: &Path) -> io::Result<Self> {
        let name = wide(path);
        let file = unsafe {
            CreateFileW(
                PCWSTR(name.as_ptr()),
                (GENERIC_READ | GENERIC_WRITE).0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_TEMPORARY,
                HANDLE::default(),
            )
        }
        .map_err(io::Error::other)?;
        let map = Mapped::map(file, 0)?;
        let bad = || {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "not an agent-hardware frame file of this version",
            )
        };
        if map.len < SLOTS_AT {
            return Err(bad());
        }
        let h = map.header();
        let geometry = Geometry {
            width: h.width,
            height: h.height,
            fps: h.fps,
        };
        let frame_bytes = geometry.yuy2_bytes();
        if h.magic != MAGIC
            || h.version != VERSION
            || h.frame_bytes as usize != frame_bytes
            || geometry.width == 0
            || geometry.height == 0
            || geometry.fps == 0
            || map.len < section_bytes(frame_bytes)
        {
            return Err(bad());
        }
        Ok(Self { map, geometry })
    }

    pub fn geometry(&self) -> Geometry {
        self.geometry
    }

    pub fn published(&self) -> u64 {
        self.map.header().published.load(Ordering::Acquire)
    }

    /// Copy the newest published frame into `out` (exactly one YUY2 frame), returning the
    /// publish count it was taken at, or `None` if nothing is published yet or every attempt
    /// was overtaken.
    pub fn read_into(&self, out: &mut [u8]) -> Option<u64> {
        let frame_bytes = self.geometry.yuy2_bytes();
        if out.len() != frame_bytes {
            return None;
        }
        let header = self.map.header();
        if header.published.load(Ordering::Acquire) == 0 {
            return None;
        }
        for _ in 0..RETRIES {
            let index = header.latest.load(Ordering::Acquire) as usize;
            if index >= SLOTS {
                return None;
            }
            let (seq, pixels) = self.map.slot(frame_bytes, index);
            let before = seq.load(Ordering::Acquire);
            if before % 2 == 1 {
                continue;
            }
            let published = header.published.load(Ordering::Acquire);
            unsafe {
                std::ptr::copy_nonoverlapping(pixels as *const u8, out.as_mut_ptr(), frame_bytes)
            };
            if seq.load(Ordering::Acquire) == before {
                return Some(published);
            }
        }
        None
    }

    /// A stream started streaming `subtype` in this process.
    pub fn started(&self, subtype: Subtype) {
        let f = self.map.feedback();
        f.subtype.store(subtype.code(), Ordering::Release);
        f.source_pid
            .store(unsafe { GetCurrentProcessId() }, Ordering::Release);
        f.running.fetch_add(1, Ordering::AcqRel);
    }

    /// A stream that [`started`](Self::started) stopped.
    pub fn stopped(&self) {
        // One less, never below zero. A compare-exchange loop rather than fetch_update, which
        // newer Rust deprecates for try_update, a name the workspace's rust-version lacks.
        let running = &self.map.feedback().running;
        let mut n = running.load(Ordering::Acquire);
        while n > 0 {
            match running.compare_exchange_weak(n, n - 1, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => break,
                Err(now) => n = now,
            }
        }
    }

    /// A frame went to the pipeline.
    pub fn delivered(&self) {
        let f = self.map.feedback();
        f.beat.store(unsafe { GetTickCount64() }, Ordering::Release);
        f.delivered.fetch_add(1, Ordering::AcqRel);
    }
}

/// Make `dir` if it is missing (the registration made the real one; this is for tests).
pub fn ensure_dir(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "agent-hardware-mfcam-test-{}-{tag}",
            std::process::id()
        ));
        ensure_dir(&dir).unwrap();
        dir
    }

    #[test]
    fn layout_is_line_aligned() {
        assert_eq!(std::mem::offset_of!(Header, published), 32);
        assert_eq!(std::mem::offset_of!(Feedback, source_pid), 24);
        assert_eq!(slot_stride(1), 2 * LINE);
        assert_eq!(slot_stride(64), 2 * LINE);
        assert_eq!(
            section_bytes(640 * 480 * 2),
            2 * LINE + 3 * (LINE + 640 * 480 * 2)
        );
    }

    #[test]
    fn frames_cross_and_feedback_returns() {
        let dir = dir("cross");
        let g = Geometry {
            width: 16,
            height: 4,
            fps: 30,
        };
        let (slot, writer) = Writer::claim(&dir, 4, g).unwrap();
        assert_eq!(slot, 0);
        let reader = Reader::open(writer.path()).unwrap();
        assert_eq!(reader.geometry(), g);
        let mut out = vec![0u8; g.yuy2_bytes()];
        assert_eq!(reader.read_into(&mut out), None, "nothing published yet");
        let frame: Vec<u8> = (0..128u8).collect();
        writer.publish(&frame);
        writer.publish(&frame[..10]);
        assert_eq!(reader.read_into(&mut out), Some(1));
        assert_eq!(out, frame);

        assert!(!writer.observed().streaming);
        reader.started(Subtype::Nv12);
        reader.delivered();
        let seen = writer.observed();
        assert!(seen.streaming);
        assert_eq!(seen.subtype, Some(Subtype::Nv12));
        assert_eq!(seen.source_pid, std::process::id());
        assert_eq!(seen.delivered, 1);
        reader.stopped();
        reader.stopped();
        assert!(
            !writer.observed().streaming,
            "a stray stop does not underflow"
        );
    }

    #[test]
    fn slots_are_exclusive_and_freed_on_drop() {
        let dir = dir("claim");
        let g = Geometry {
            width: 16,
            height: 2,
            fps: 5,
        };
        let (a, first) = Writer::claim(&dir, 2, g).unwrap();
        let (b, _second) = Writer::claim(&dir, 2, g).unwrap();
        assert_eq!((a, b), (0, 1));
        assert_eq!(
            Writer::claim(&dir, 2, g).err().map(|e| e.kind()),
            Some(io::ErrorKind::AlreadyExists)
        );
        let path = first.path().to_path_buf();
        drop(first);
        assert!(!path.exists(), "delete on close");
        assert!(Reader::open(&path).is_err());
        assert_eq!(
            Writer::claim(&dir, 2, g).unwrap().0,
            0,
            "the freed slot is reused"
        );
    }

    #[test]
    fn a_mapped_file_stays_taken_until_its_reader_lets_go() {
        let dir = dir("pending");
        let g = Geometry {
            width: 16,
            height: 2,
            fps: 5,
        };
        let writer = Writer::create(&slot_path(&dir, 0), g).unwrap();
        let reader = Reader::open(writer.path()).unwrap();
        writer.publish(&vec![9u8; g.yuy2_bytes()]);
        drop(writer);
        let mut out = vec![0u8; g.yuy2_bytes()];
        assert_eq!(
            reader.read_into(&mut out),
            Some(1),
            "the pages outlive the owner"
        );
        assert!(
            Writer::create(&slot_path(&dir, 0), g).is_err(),
            "delete-pending is taken"
        );
        drop(reader);
        assert!(Writer::create(&slot_path(&dir, 0), g).is_ok());
    }

    #[test]
    fn foreign_files_are_refused() {
        let dir = dir("foreign");
        let path = dir.join("junk.frames");
        fs::write(&path, vec![0u8; 4096]).unwrap();
        assert_eq!(
            Reader::open(&path).err().map(|e| e.kind()),
            Some(io::ErrorKind::InvalidData)
        );
        fs::remove_file(&path).unwrap();
    }
}
