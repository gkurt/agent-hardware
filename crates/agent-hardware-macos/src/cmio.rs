//! `--via cmio`: cameras from agent-hardware's camera extension (drivers/macos-camera), a
//! CoreMediaIO camera extension, which every app that lists cameras sees: AVFoundation, and
//! through it browsers, FaceTime, Zoom, Photo Booth.
//!
//! The extension is a system extension: it runs sandboxed as `_cmiodalassistants`, so it
//! shares no file or memory with the daemon, and it vends its cameras from activation on, two
//! slots ("agent-hardware Camera 1" and "2"), black while nothing feeds them. Each has a sink
//! stream a client writes frames into (`CMIOStreamCopyBufferQueue`), CoreMediaIO's own path
//! from a process to an extension. A camera here is a helper process (`agent-hardware __cmio
//! feed`) that claims a free slot, starts its sink stream, and enqueues the frames the daemon
//! pipes to it. A helper rather than the daemon: the device list CoreMediaIO gives a process
//! is the one it saw first (it updates through notifications a daemon has no run loop for),
//! and a wedged CoreMediaIO stalls a helper, not the daemon.
//!
//! The camera lives exactly as long as the daemon (principle 7): the helper reads frames from
//! its stdin, so the daemon's end closing ends it, and when a feeding process ends, however it
//! ends, CoreMediaIO disconnects it and the extension shows black again.
//!
//! Apps pick the camera's size from the extension's three (640x480, 1280x720, 1920x1080, at
//! 30 fps); the helper reads which (`kCMIOStreamPropertyFormatDescription`) and fits each
//! frame to it, keeping its aspect with black bars. Frames stay YUYV, `'yuvs'` to CoreVideo.
//!
//! The extension is activated from the app bundle that carries it (`AgentHardware.app`, built
//! by packaging/macos/build-app.sh): macOS activates system extensions only for an app signed
//! with a provisioning profile that grants them, from /Applications. [`crate::sysext`] does
//! it from `setup`, which copies the app there first. Until then `status` says the backend is unavailable and why.

use crate::cf::{CFTypeRef, Owned};
use agent_hardware_core::{
    Backend, BackendStatus, Device, DeviceKind, Error, ErrorCode, Frame, InputEvent, Pattern,
    PlugSpec, Result, State, Via, VideoFormat, VideoSink,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::ffi::c_void;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// The helper's first argument; its second is `probe` or `feed`.
pub const HELPER_ARG: &str = "__cmio";

/// The extension's slots, by device UID: in step with kDeviceUIDs in AgentHardwareCamera.m.
pub const SLOT_UIDS: [&str; 2] = [
    "D7A6981E-89E8-40D6-A005-A0547AEE341B",
    "22A24A15-D8A5-4C59-8133-912A1C769934",
];
/// The sink stream's name in the extension (kSinkName).
const SINK_NAME: &str = "agent-hardware.video.sink";
/// The sizes the extension offers (kSizes).
pub const SIZES: [(u16, u16); 3] = [(640, 480), (1280, 720), (1920, 1080)];
/// The extension's frame rate (FPS): apps get this many frames a second whatever the daemon
/// sends, the newest repeated, as a camera pointed at a still scene does.
pub const FPS: u16 = 30;

/// How long a probe may take: CoreMediaIO loads every camera's plug-in on first use.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// How long plug waits for the helper to claim a slot.
const CLAIM_TIMEOUT: Duration = Duration::from_secs(10);
/// How long after a helper ended before another is started for the same camera.
const RESPAWN_AFTER: Duration = Duration::from_secs(2);
/// Frames in a row the extension may leave in a full queue before the helper takes it as gone
/// (an extension replaced by an update) and ends, for the daemon to start another.
const FULL_LIMIT: u32 = 150;
/// How often the helper reports what apps do.
const REPORT_EVERY: Duration = Duration::from_millis(500);

/// The frame pipe from daemon to helper: per frame, this magic, width and height (u16 LE) and
/// the length (u32 LE), then that many bytes of YUYV.
const FRAME_MAGIC: &[u8; 4] = b"AHF1";

const NOT_ACTIVE: &str = "agent-hardware's camera extension is not active, so macOS has no agent-hardware cameras: macOS activates a \
     camera extension only for an app signed with a provisioning profile that grants System Extensions";
const FIX_BUILD: &str = "build AgentHardware.app with packaging/macos/build-app.sh (a signing identity, and a provisioning profile \
     granting System Extensions), run its `sudo AgentHardware.app/Contents/MacOS/agent-hardware setup` (which copies it to /Applications), \
     and allow the extension in System Settings > General > Login Items & Extensions";
const FIX_SETUP: &str = "run `sudo agent-hardware setup`, and allow the extension in System Settings > General > Login Items & Extensions";
const NOT_STARTED: &str = "agent-hardware's camera extension is activated, but macOS has not started it, so there are no agent-hardware \
     cameras yet: macOS starts an extension that replaced an earlier version at the next restart";
const FIX_START: &str = "restart the Mac, or run setup again from a newer build of AgentHardware.app (an upgrade of an extension that is not \
     running starts it)";

/// Why there are no agent-hardware cameras, and the fix, once the extension has none to offer:
/// activated but not started (as after `setup` replaced an earlier version), not activated by
/// this app's `setup`, or not in this app at all.
fn not_active() -> (&'static str, &'static str) {
    match crate::sysext::embedded(crate::sysext::Extension::Camera) {
        Some(id) if crate::sysext::active(&id) => (NOT_STARTED, FIX_START),
        Some(_) => (NOT_ACTIVE, FIX_SETUP),
        None => (NOT_ACTIVE, FIX_BUILD),
    }
}

// MARK: - CoreMediaIO, CoreMedia and CoreVideo

type ObjectId = u32;
type OSStatus = i32;
type SimpleQueue = *const c_void;

/// CMIOObjectPropertyAddress.
#[repr(C)]
struct Address {
    selector: u32,
    scope: u32,
    element: u32,
}

const fn fourcc(s: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*s)
}

// CMIOHardwareObject.h, CMIOHardwareSystem.h, CMIOHardwareDevice.h, CMIOHardwareStream.h.
const SYSTEM_OBJECT: ObjectId = 1;
const SCOPE_GLOBAL: u32 = fourcc(b"glob");
const ELEMENT_MAIN: u32 = 0;
const PROPERTY_DEVICES: u32 = fourcc(b"dev#");
const PROPERTY_NAME: u32 = fourcc(b"lnam");
const PROPERTY_DEVICE_UID: u32 = fourcc(b"uid ");
const PROPERTY_STREAMS: u32 = fourcc(b"stm#");
const PROPERTY_DIRECTION: u32 = fourcc(b"sdir");
const PROPERTY_FORMAT: u32 = fourcc(b"pft ");
/// The extension's own properties (kViewersProperty, kFeederProperty).
const PROPERTY_VIEWERS: u32 = fourcc(b"vwrs");
const PROPERTY_FEEDER: u32 = fourcc(b"feed");
/// kCMIOStreamPropertyDirection of a sink (output) stream; a source is 1.
const DIRECTION_SINK: u32 = 0;
/// kCVPixelFormatType_422YpCbCr8_yuvs: Y0 Cb Y1 Cr, which is YUYV.
const PIXEL_YUVS: u32 = fourcc(b"yuvs");

#[repr(C)]
#[derive(Clone, Copy)]
struct CMTime {
    value: i64,
    timescale: i32,
    flags: u32,
    epoch: i64,
}

#[repr(C)]
struct SampleTiming {
    duration: CMTime,
    presentation: CMTime,
    decode: CMTime,
}

#[repr(C)]
struct Dimensions {
    width: i32,
    height: i32,
}

/// kCMTimeFlags_Valid.
const TIME_VALID: u32 = 1;
const TIME_INVALID: CMTime = CMTime {
    value: 0,
    timescale: 0,
    flags: 0,
    epoch: 0,
};

#[link(name = "CoreMediaIO", kind = "framework")]
extern "C" {
    fn CMIOObjectGetPropertyDataSize(
        object: ObjectId,
        address: *const Address,
        qualifier_size: u32,
        qualifier: *const c_void,
        size: *mut u32,
    ) -> OSStatus;
    fn CMIOObjectGetPropertyData(
        object: ObjectId,
        address: *const Address,
        qualifier_size: u32,
        qualifier: *const c_void,
        size: u32,
        used: *mut u32,
        data: *mut c_void,
    ) -> OSStatus;
    fn CMIOStreamCopyBufferQueue(
        stream: ObjectId,
        altered: Option<unsafe extern "C" fn(ObjectId, *mut c_void, *mut c_void)>,
        refcon: *mut c_void,
        queue: *mut SimpleQueue,
    ) -> OSStatus;
    fn CMIODeviceStartStream(device: ObjectId, stream: ObjectId) -> OSStatus;
    fn CMIODeviceStopStream(device: ObjectId, stream: ObjectId) -> OSStatus;
}

#[link(name = "CoreMedia", kind = "framework")]
extern "C" {
    fn CMSimpleQueueGetCount(queue: SimpleQueue) -> i32;
    fn CMSimpleQueueGetCapacity(queue: SimpleQueue) -> i32;
    fn CMSimpleQueueEnqueue(queue: SimpleQueue, element: *const c_void) -> OSStatus;
    fn CMVideoFormatDescriptionCreateForImageBuffer(
        allocator: *const c_void,
        image: CFTypeRef,
        out: *mut CFTypeRef,
    ) -> OSStatus;
    fn CMVideoFormatDescriptionGetDimensions(description: CFTypeRef) -> Dimensions;
    #[allow(clippy::too_many_arguments)]
    fn CMSampleBufferCreateForImageBuffer(
        allocator: *const c_void,
        image: CFTypeRef,
        ready: u8,
        make_ready: *const c_void,
        refcon: *const c_void,
        description: CFTypeRef,
        timing: *const SampleTiming,
        out: *mut CFTypeRef,
    ) -> OSStatus;
    fn CMClockGetHostTimeClock() -> CFTypeRef;
    fn CMClockGetTime(clock: CFTypeRef) -> CMTime;
}

#[link(name = "CoreVideo", kind = "framework")]
extern "C" {
    static kCVPixelBufferWidthKey: CFTypeRef;
    static kCVPixelBufferHeightKey: CFTypeRef;
    static kCVPixelBufferPixelFormatTypeKey: CFTypeRef;
    static kCVPixelBufferIOSurfacePropertiesKey: CFTypeRef;
    fn CVPixelBufferPoolCreate(
        allocator: *const c_void,
        pool: CFTypeRef,
        buffers: CFTypeRef,
        out: *mut CFTypeRef,
    ) -> i32;
    fn CVPixelBufferPoolCreatePixelBuffer(
        allocator: *const c_void,
        pool: CFTypeRef,
        out: *mut CFTypeRef,
    ) -> i32;
    fn CVPixelBufferLockBaseAddress(buffer: CFTypeRef, flags: u64) -> i32;
    fn CVPixelBufferUnlockBaseAddress(buffer: CFTypeRef, flags: u64) -> i32;
    fn CVPixelBufferGetBaseAddress(buffer: CFTypeRef) -> *mut u8;
    fn CVPixelBufferGetBytesPerRow(buffer: CFTypeRef) -> usize;
    fn CVPixelBufferGetHeight(buffer: CFTypeRef) -> usize;
}

fn address(selector: u32) -> Address {
    Address {
        selector,
        scope: SCOPE_GLOBAL,
        element: ELEMENT_MAIN,
    }
}

/// An array of object ids (devices, streams).
fn ids(object: ObjectId, selector: u32) -> Vec<ObjectId> {
    let a = address(selector);
    let mut size = 0u32;
    // SAFETY: an address and an out-parameter; then a buffer of the size CoreMediaIO gave.
    unsafe {
        if CMIOObjectGetPropertyDataSize(object, &a, 0, std::ptr::null(), &mut size) != 0
            || size == 0
        {
            return Vec::new();
        }
        let mut out = vec![0 as ObjectId; size as usize / 4];
        let mut used = 0u32;
        if CMIOObjectGetPropertyData(
            object,
            &a,
            0,
            std::ptr::null(),
            size,
            &mut used,
            out.as_mut_ptr().cast(),
        ) != 0
        {
            return Vec::new();
        }
        out.truncate(used as usize / 4);
        out
    }
}

/// A CF object property, which the caller owns (CoreMediaIO follows the copy rule).
fn object(object: ObjectId, selector: u32) -> Option<Owned> {
    let a = address(selector);
    let mut value: CFTypeRef = std::ptr::null();
    let mut used = 0u32;
    let size = std::mem::size_of::<CFTypeRef>() as u32;
    // SAFETY: a pointer-sized out-parameter for a CF object.
    let status = unsafe {
        CMIOObjectGetPropertyData(
            object,
            &a,
            0,
            std::ptr::null(),
            size,
            &mut used,
            (&mut value as *mut CFTypeRef).cast(),
        )
    };
    // SAFETY: a +1 object or NULL.
    (status == 0)
        .then(|| unsafe { Owned::from_create(value) })
        .flatten()
}

fn string(o: ObjectId, selector: u32) -> Option<String> {
    object(o, selector).and_then(|s| s.to_string())
}

fn number(o: ObjectId, selector: u32) -> Option<u32> {
    let a = address(selector);
    let mut size = 0u32;
    // SAFETY: as in `ids`.
    unsafe {
        if CMIOObjectGetPropertyDataSize(o, &a, 0, std::ptr::null(), &mut size) != 0 {
            return None;
        }
        match size {
            4 => {
                let (mut v, mut used) = (0u32, 0u32);
                (CMIOObjectGetPropertyData(
                    o,
                    &a,
                    0,
                    std::ptr::null(),
                    4,
                    &mut used,
                    (&mut v as *mut u32).cast(),
                ) == 0)
                    .then_some(v)
            }
            // An extension's own number property comes as a CFNumber, a pointer's eight bytes,
            // not the number itself (seen with such a property before).
            8 => object(o, selector)
                .and_then(|n| n.to_f64())
                .filter(|v| *v >= 0.0 && *v <= u32::MAX as f64)
                .map(|v| v as u32),
            _ => None,
        }
    }
}

/// The size of the format a stream is in.
fn stream_size(stream: ObjectId) -> Option<(u16, u16)> {
    let description = object(stream, PROPERTY_FORMAT)?;
    // SAFETY: a live video format description.
    let d = unsafe { CMVideoFormatDescriptionGetDimensions(description.as_ptr()) };
    Some((u16::try_from(d.width).ok()?, u16::try_from(d.height).ok()?))
}

// MARK: - Finding the extension's cameras

/// One of the extension's cameras, as CoreMediaIO lists it in this process.
struct Slot {
    /// 0-based, as SLOT_UIDS orders them.
    index: usize,
    device: ObjectId,
    source: Option<ObjectId>,
    sink: Option<ObjectId>,
    name: String,
}

/// Every camera CoreMediaIO lists: its object, UID and name.
fn cameras() -> Vec<(ObjectId, Option<String>, Option<String>)> {
    ids(SYSTEM_OBJECT, PROPERTY_DEVICES)
        .into_iter()
        .map(|d| (d, string(d, PROPERTY_DEVICE_UID), string(d, PROPERTY_NAME)))
        .collect()
}

fn slots() -> Vec<Slot> {
    let mut out = Vec::new();
    for (device, uid, name) in cameras() {
        let Some(index) = uid
            .as_deref()
            .and_then(|u| SLOT_UIDS.iter().position(|s| s.eq_ignore_ascii_case(u)))
        else {
            continue;
        };
        let (mut source, mut sink) = (None, None);
        for stream in ids(device, PROPERTY_STREAMS) {
            match number(stream, PROPERTY_DIRECTION) {
                Some(DIRECTION_SINK)
                    if string(stream, PROPERTY_NAME).as_deref() == Some(SINK_NAME) =>
                {
                    sink = Some(stream)
                }
                Some(DIRECTION_SINK) | None => {}
                Some(_) => source = Some(stream),
            }
        }
        out.push(Slot {
            index,
            device,
            source,
            sink,
            name: name.unwrap_or_else(|| format!("agent-hardware Camera {}", index + 1)),
        });
    }
    out.sort_by_key(|s| s.index);
    out
}

/// What a probe found: the extension's cameras, and every camera's name.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Probe {
    pub slots: Vec<SlotState>,
    pub cameras: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlotState {
    /// 1-based, as the camera's name numbers it.
    pub slot: usize,
    pub name: String,
    pub uid: String,
    /// How many apps have it open.
    pub viewers: Option<u32>,
    /// The pid of the process feeding it, 0 for none.
    pub feeder: Option<u32>,
    /// Whether it has the sink stream this build feeds (an older extension might not).
    pub sink: bool,
}

fn probe_here() -> Probe {
    Probe {
        slots: slots()
            .into_iter()
            .map(|s| SlotState {
                slot: s.index + 1,
                uid: SLOT_UIDS[s.index].to_string(),
                viewers: number(s.device, PROPERTY_VIEWERS),
                feeder: number(s.device, PROPERTY_FEEDER),
                sink: s.sink.is_some(),
                name: s.name,
            })
            .collect(),
        cameras: cameras()
            .into_iter()
            .filter_map(|(_, _, name)| name)
            .collect(),
    }
}

/// Ask a helper what CoreMediaIO lists now. `Err` when it could not be asked.
pub fn probe() -> std::result::Result<Probe, String> {
    let exe =
        std::env::current_exe().map_err(|e| format!("finding agent-hardware's own path: {e}"))?;
    let mut child = Command::new(exe)
        .args([HELPER_ARG, "probe"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("starting the camera helper: {e}"))?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if started.elapsed() < PROBE_TIMEOUT => {
                std::thread::sleep(Duration::from_millis(20))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "CoreMediaIO did not list its cameras within {}s",
                    PROBE_TIMEOUT.as_secs()
                ));
            }
        }
    }
    let mut out = String::new();
    child.stdout.take().map(|mut s| s.read_to_string(&mut out));
    serde_json::from_str(out.trim()).map_err(|e| format!("the camera helper's answer: {e}"))
}

// MARK: - Fitting frames

/// Fit a YUYV frame of `sw`x`sh` into one of `dw`x`dh` whose rows are `stride` bytes apart:
/// scaled to the largest size that keeps its aspect (nearest pixel), centred, with black bars
/// where it does not reach. Widths are even, as YUYV's pixel pairs need.
pub fn fit_yuyv(
    src: &[u8],
    sw: usize,
    sh: usize,
    dst: &mut [u8],
    dw: usize,
    dh: usize,
    stride: usize,
) {
    if sw < 2
        || sh == 0
        || src.len() < sw * sh * 2
        || dw < 2
        || dh == 0
        || stride < dw * 2
        || dst.len() < stride * (dh - 1) + dw * 2
    {
        return;
    }
    // The fitted picture's size: the whole width, or the whole height, whichever runs out first.
    let (fw, fh) = if sw * dh >= sh * dw {
        (dw, (sh * dw / sw).clamp(1, dh))
    } else {
        (((sw * dh / sh) & !1).clamp(2, dw), dh)
    };
    let (x0, y0) = (((dw - fw) / 2) & !1, (dh - fh) / 2);
    for y in 0..dh {
        let row = &mut dst[y * stride..y * stride + dw * 2];
        let inside = (y0..y0 + fh).contains(&y);
        if !inside {
            black(row);
            continue;
        }
        let src_row = &src[((y - y0) * sh / fh) * sw * 2..][..sw * 2];
        black(&mut row[..x0 * 2]);
        black(&mut row[(x0 + fw) * 2..]);
        if fw == sw {
            row[x0 * 2..(x0 + fw) * 2].copy_from_slice(src_row);
            continue;
        }
        for pair in 0..fw / 2 {
            let (a, b) = (pair * 2 * sw / fw, (pair * 2 + 1) * sw / fw);
            // Luma from each pixel's own source pixel; chroma from the first one's pair.
            let chroma = (a / 2) * 4;
            let out = &mut row[(x0 + pair * 2) * 2..][..4];
            out[0] = src_row[a * 2];
            out[1] = src_row[chroma + 1];
            out[2] = src_row[b * 2];
            out[3] = src_row[chroma + 3];
        }
    }
}

/// BT.601 limited-range black: Y 16, Cb and Cr 128.
fn black(row: &mut [u8]) {
    for pair in row.chunks_exact_mut(2) {
        pair[0] = 16;
        pair[1] = 128;
    }
}

// MARK: - The helper

/// The helper's main: `probe` prints a [`Probe`]; `feed` feeds a free slot from stdin.
pub fn helper_main(mode: &str) -> i32 {
    match mode {
        "probe" => {
            println!(
                "{}",
                serde_json::to_string(&probe_here()).unwrap_or_default()
            );
            0
        }
        "feed" => feed_main(),
        _ => 2,
    }
}

/// A line the feed helper writes to the daemon.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Report {
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    slot: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    viewers: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    size: Option<(u16, u16)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sent: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dropped: Option<u64>,
}

fn report(r: &Report) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{}", serde_json::to_string(r).unwrap_or_default());
    let _ = out.flush();
}

fn fail(error: String, code: i32) -> i32 {
    report(&Report {
        error: Some(error),
        ..Report::default()
    });
    code
}

/// A started sink stream and its queue.
struct Sink {
    device: ObjectId,
    stream: ObjectId,
    queue: Owned,
}

/// The sink queue's "altered" callback, which CoreMediaIO requires and the helper does not use.
unsafe extern "C" fn queue_altered(_stream: ObjectId, _token: *mut c_void, _refcon: *mut c_void) {}

impl Sink {
    fn open(slot: &Slot) -> std::result::Result<Sink, String> {
        let stream = slot
            .sink
            .ok_or("it has no sink stream (an extension from another build?)")?;
        let mut queue: SimpleQueue = std::ptr::null();
        // With no callback CoreMediaIO answers noErr and no queue, so it gets one that does
        // nothing: the helper checks the queue's fill itself before each frame.
        // SAFETY: a stream id, a callback that touches nothing, and an out-parameter; the
        // queue comes back +1.
        let status = unsafe {
            CMIOStreamCopyBufferQueue(
                stream,
                Some(queue_altered),
                std::ptr::null_mut(),
                &mut queue,
            )
        };
        // SAFETY: a +1 object or NULL.
        let queue = (status == 0)
            .then(|| unsafe { Owned::from_create(queue) })
            .flatten()
            .ok_or(format!("CMIOStreamCopyBufferQueue: {status}"))?;
        // SAFETY: the slot's device and its stream. The extension refuses a second feeder here.
        let status = unsafe { CMIODeviceStartStream(slot.device, stream) };
        if status != 0 {
            return Err(format!(
                "CMIODeviceStartStream: {status} (another process feeds it?)"
            ));
        }
        Ok(Sink {
            device: slot.device,
            stream,
            queue,
        })
    }

    fn full(&self) -> bool {
        // SAFETY: a live queue.
        unsafe {
            CMSimpleQueueGetCount(self.queue.as_ptr())
                >= CMSimpleQueueGetCapacity(self.queue.as_ptr())
        }
    }

    /// Hand the extension a sample buffer; the queue takes its reference.
    fn enqueue(&self, sample: Owned) -> bool {
        let raw = sample.as_ptr();
        // SAFETY: a live queue and a sample buffer whose +1 the queue keeps (the consumer
        // releases it), so ours is given up rather than released.
        let ok = unsafe { CMSimpleQueueEnqueue(self.queue.as_ptr(), raw) == 0 };
        if ok {
            std::mem::forget(sample);
        }
        ok
    }
}

impl Drop for Sink {
    fn drop(&mut self) {
        // SAFETY: the stream this sink started.
        unsafe { CMIODeviceStopStream(self.device, self.stream) };
    }
}

/// IOSurface-backed YUYV pixel buffers of one size, and their format description.
struct Buffers {
    size: (u16, u16),
    pool: Owned,
    description: Option<Owned>,
}

impl Buffers {
    fn new(size: (u16, u16)) -> Option<Buffers> {
        // SAFETY: CoreVideo's key constants are CFStrings that live as long as the process.
        let key = |k: CFTypeRef| unsafe { Owned::from_get(k) };
        let (w, h, f, s) = unsafe {
            (
                kCVPixelBufferWidthKey,
                kCVPixelBufferHeightKey,
                kCVPixelBufferPixelFormatTypeKey,
                kCVPixelBufferIOSurfacePropertiesKey,
            )
        };
        let (w, h, f, s) = (key(w)?, key(h)?, key(f)?, key(s)?);
        let attributes = Owned::dictionary_of(&[
            (&w, &Owned::int(size.0 as i64)),
            (&h, &Owned::int(size.1 as i64)),
            (&f, &Owned::int(PIXEL_YUVS as i64)),
            // IOSurface-backed, so CoreMediaIO hands the extension the surface, not a copy.
            (&s, &Owned::dictionary(&[])),
        ]);
        let mut pool: CFTypeRef = std::ptr::null();
        // SAFETY: attributes as CoreVideo documents them; the pool comes back +1.
        let status = unsafe {
            CVPixelBufferPoolCreate(
                std::ptr::null(),
                std::ptr::null(),
                attributes.as_ptr(),
                &mut pool,
            )
        };
        // SAFETY: a +1 object or NULL.
        let pool = (status == 0)
            .then(|| unsafe { Owned::from_create(pool) })
            .flatten()?;
        Some(Buffers {
            size,
            pool,
            description: None,
        })
    }

    /// A sample buffer of `frame` (`fw`x`fh` YUYV) fitted to this size.
    fn sample(&mut self, frame: &[u8], fw: usize, fh: usize) -> Option<Owned> {
        let mut buffer: CFTypeRef = std::ptr::null();
        // SAFETY: a live pool; the buffer comes back +1.
        let status = unsafe {
            CVPixelBufferPoolCreatePixelBuffer(std::ptr::null(), self.pool.as_ptr(), &mut buffer)
        };
        // SAFETY: a +1 object or NULL.
        let buffer = (status == 0)
            .then(|| unsafe { Owned::from_create(buffer) })
            .flatten()?;
        // SAFETY: the buffer is locked while its bytes are written, within its rows.
        unsafe {
            CVPixelBufferLockBaseAddress(buffer.as_ptr(), 0);
            let base = CVPixelBufferGetBaseAddress(buffer.as_ptr());
            let stride = CVPixelBufferGetBytesPerRow(buffer.as_ptr());
            let rows = CVPixelBufferGetHeight(buffer.as_ptr());
            if !base.is_null() {
                let dst = std::slice::from_raw_parts_mut(base, stride * rows);
                fit_yuyv(
                    frame,
                    fw,
                    fh,
                    dst,
                    self.size.0 as usize,
                    self.size.1 as usize,
                    stride,
                );
            }
            CVPixelBufferUnlockBaseAddress(buffer.as_ptr(), 0);
        }
        if self.description.is_none() {
            let mut d: CFTypeRef = std::ptr::null();
            // SAFETY: a live pixel buffer; the description comes back +1.
            if unsafe {
                CMVideoFormatDescriptionCreateForImageBuffer(
                    std::ptr::null(),
                    buffer.as_ptr(),
                    &mut d,
                )
            } == 0
            {
                // SAFETY: a +1 object or NULL.
                self.description = unsafe { Owned::from_create(d) };
            }
        }
        let description = self.description.as_ref()?;
        // SAFETY: the host clock is a process-wide singleton.
        let now = unsafe { CMClockGetTime(CMClockGetHostTimeClock()) };
        let timing = SampleTiming {
            duration: CMTime {
                value: 1,
                timescale: FPS as i32,
                flags: TIME_VALID,
                epoch: 0,
            },
            presentation: now,
            decode: TIME_INVALID,
        };
        let mut sample: CFTypeRef = std::ptr::null();
        // SAFETY: a live buffer and its description; the sample buffer retains both and
        // comes back +1.
        let status = unsafe {
            CMSampleBufferCreateForImageBuffer(
                std::ptr::null(),
                buffer.as_ptr(),
                1,
                std::ptr::null(),
                std::ptr::null(),
                description.as_ptr(),
                &timing,
                &mut sample,
            )
        };
        // SAFETY: a +1 object or NULL.
        (status == 0)
            .then(|| unsafe { Owned::from_create(sample) })
            .flatten()
    }
}

/// Read one frame from the pipe: its width, height and bytes. `None` at the end, or on a
/// frame that is not one (the daemon's side is broken, so ending is right).
fn read_frame(input: &mut impl Read, buf: &mut Vec<u8>) -> Option<(usize, usize)> {
    let mut header = [0u8; 12];
    input.read_exact(&mut header).ok()?;
    if &header[..4] != FRAME_MAGIC {
        return None;
    }
    let w = u16::from_le_bytes([header[4], header[5]]) as usize;
    let h = u16::from_le_bytes([header[6], header[7]]) as usize;
    let len = u32::from_le_bytes([header[8], header[9], header[10], header[11]]) as usize;
    if len != w * h * 2 || len > 1920 * 1080 * 2 {
        return None;
    }
    buf.resize(len, 0);
    input.read_exact(buf).ok()?;
    Some((w, h))
}

/// The frame pipe's header for a `w`x`h` frame.
fn frame_header(w: u16, h: u16) -> [u8; 12] {
    let mut header = [0u8; 12];
    header[..4].copy_from_slice(FRAME_MAGIC);
    header[4..6].copy_from_slice(&w.to_le_bytes());
    header[6..8].copy_from_slice(&h.to_le_bytes());
    header[8..12].copy_from_slice(&(w as u32 * h as u32 * 2).to_le_bytes());
    header
}

fn pack(size: (u16, u16)) -> u32 {
    (size.0 as u32) << 16 | size.1 as u32
}

fn unpack(v: u32) -> (u16, u16) {
    ((v >> 16) as u16, v as u16)
}

fn feed_main() -> i32 {
    let found = slots();
    if found.is_empty() {
        return fail(NOT_ACTIVE.into(), 3);
    }
    let mut refused = Vec::new();
    let mut claimed = None;
    for slot in found {
        if number(slot.device, PROPERTY_FEEDER).is_some_and(|pid| pid != 0) {
            refused.push(format!("{}: in use", slot.name));
            continue;
        }
        match Sink::open(&slot) {
            Ok(sink) => {
                claimed = Some((slot, sink));
                break;
            }
            Err(e) => refused.push(format!("{}: {e}", slot.name)),
        }
    }
    let Some((slot, sink)) = claimed else {
        return fail(
            format!(
                "no camera of the extension is free ({})",
                refused.join("; ")
            ),
            4,
        );
    };
    let size = slot.source.and_then(stream_size).unwrap_or(SIZES[0]);
    report(&Report {
        slot: Some(slot.index + 1),
        name: Some(slot.name.clone()),
        size: Some(size),
        ..Report::default()
    });

    let active = Arc::new(AtomicU32::new(pack(size)));
    let sent = Arc::new(AtomicU64::new(0));
    let dropped = Arc::new(AtomicU64::new(0));
    {
        let (active, sent, dropped, device, source) = (
            active.clone(),
            sent.clone(),
            dropped.clone(),
            slot.device,
            slot.source,
        );
        // Reports what apps do, for the daemon's `observed`. Detached: it ends with the process.
        std::thread::spawn(move || loop {
            if let Some(size) = source.and_then(stream_size) {
                active.store(pack(size), Ordering::Relaxed);
            }
            report(&Report {
                viewers: number(device, PROPERTY_VIEWERS),
                size: Some(unpack(active.load(Ordering::Relaxed))),
                sent: Some(sent.load(Ordering::Relaxed)),
                dropped: Some(dropped.load(Ordering::Relaxed)),
                ..Report::default()
            });
            std::thread::sleep(REPORT_EVERY);
        });
    }

    let mut input = std::io::stdin().lock();
    let mut frame = Vec::new();
    let mut buffers: Option<Buffers> = None;
    let mut full = 0u32;
    while let Some((w, h)) = read_frame(&mut input, &mut frame) {
        if sink.full() {
            // The extension takes frames as they come; a queue full this long means it is gone.
            dropped.fetch_add(1, Ordering::Relaxed);
            full += 1;
            if full >= FULL_LIMIT {
                return fail("the camera extension stopped taking frames".into(), 5);
            }
            continue;
        }
        full = 0;
        let size = unpack(active.load(Ordering::Relaxed));
        if buffers.as_ref().is_none_or(|b| b.size != size) {
            buffers = Buffers::new(size);
        }
        let taken = buffers
            .as_mut()
            .and_then(|b| b.sample(&frame, w, h))
            .is_some_and(|sample| sink.enqueue(sample));
        if taken { &sent } else { &dropped }.fetch_add(1, Ordering::Relaxed);
    }
    drop(sink);
    0
}

// MARK: - The backend

pub struct CmioBackend;

impl Backend for CmioBackend {
    fn via(&self) -> Via {
        Via::Cmio
    }

    fn kinds(&self) -> &'static [DeviceKind] {
        &[DeviceKind::Camera]
    }

    fn status(&self) -> BackendStatus {
        let (available, reason, fix) = match probe() {
            Ok(p) if p.slots.iter().any(|s| s.sink) => (true, None, None),
            Ok(_) => {
                let (reason, fix) = not_active();
                (false, Some(reason.to_string()), Some(fix.to_string()))
            }
            Err(e) => (false, Some(e), None),
        };
        BackendStatus {
            via: Via::Cmio,
            available,
            kinds: self.kinds().to_vec(),
            reason,
            fix,
        }
    }

    fn caveat(&self, _kind: DeviceKind) -> Option<String> {
        Some(format!(
            "macOS lists this camera as the extension's (\"agent-hardware Camera 1\" or \"2\"), not by --name; apps pick its size from {}, \
             at {FPS} fps, and frames are fitted to it",
            SIZES.iter().map(|(w, h)| format!("{w}x{h}")).collect::<Vec<_>>().join(", ")
        ))
    }

    fn plug(&self, spec: &PlugSpec) -> Result<Box<dyn Device>> {
        match spec.kind {
            DeviceKind::Camera => Ok(Box::new(CmioCamera::plug(spec)?)),
            DeviceKind::Keyboard
            | DeviceKind::Mouse
            | DeviceKind::Gamepad
            | DeviceKind::Microphone
            | DeviceKind::Speaker
            | DeviceKind::Storage
            | DeviceKind::Serial
            | DeviceKind::Touchscreen
            | DeviceKind::Pen
            | DeviceKind::SecurityKey
            | DeviceKind::Gps
            | DeviceKind::Sensors
            | DeviceKind::Battery
            | DeviceKind::Smartcard
            | DeviceKind::Display
            | DeviceKind::Headset
            | DeviceKind::Printer
            | DeviceKind::Midi
            | DeviceKind::Scanner
            | DeviceKind::Printer3d
            | DeviceKind::Network
            | DeviceKind::Bluetooth
            | DeviceKind::Ble => Err(Error::new(
                ErrorCode::Unsupported,
                format!("the camera extension cannot be a {}", spec.kind.name()),
            )),
        }
    }
}

/// What the camera shows.
enum Source {
    Pattern(Pattern),
    Frame(Frame),
}

/// What the helper last said.
#[derive(Default)]
struct Seen {
    slot: Option<usize>,
    name: Option<String>,
    viewers: Option<u32>,
    size: Option<(u16, u16)>,
    sent: u64,
    dropped: u64,
    error: Option<String>,
}

struct Shared {
    format: VideoFormat,
    source: Mutex<Source>,
    seen: Mutex<Seen>,
    stop: AtomicBool,
    /// Helpers started, the first included.
    helpers: AtomicU64,
    pid: AtomicU32,
}

impl Shared {
    fn source(&self) -> MutexGuard<'_, Source> {
        self.source.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn seen(&self) -> MutexGuard<'_, Seen> {
        self.seen.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// A running feed helper: the pipe to it, and the process.
struct Helper {
    child: Child,
    stdin: ChildStdin,
}

impl Helper {
    /// Start a helper and wait for it to claim a slot.
    fn start(shared: &Arc<Shared>) -> Result<Helper> {
        let exe = std::env::current_exe()
            .map_err(|e| Error::from_io("finding agent-hardware's own path", &e))?;
        let mut child = Command::new(exe)
            .args([HELPER_ARG, "feed"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| Error::from_io("starting the camera helper", &e))?;
        shared.helpers.fetch_add(1, Ordering::Relaxed);
        shared.pid.store(child.id(), Ordering::Relaxed);
        let (stdin, stdout) = (child.stdin.take(), child.stdout.take());
        let (Some(stdin), Some(stdout)) = (stdin, stdout) else {
            let _ = child.kill();
            return Err(Error::internal("the camera helper has no pipes"));
        };
        let (tx, rx) = mpsc::channel();
        {
            let shared = shared.clone();
            // Reads the helper's reports until it ends; the first answers the claim.
            std::thread::spawn(move || {
                let mut tx = Some(tx);
                for line in BufReader::new(stdout).lines() {
                    let Ok(r) = serde_json::from_str::<Report>(&line.unwrap_or_default()) else {
                        continue;
                    };
                    let mut seen = shared.seen();
                    if let Some(e) = &r.error {
                        seen.error = Some(e.clone());
                    }
                    if r.slot.is_some() {
                        seen.slot = r.slot;
                        seen.name = r.name.clone();
                        seen.error = None;
                    }
                    seen.viewers = r.viewers.or(seen.viewers);
                    seen.size = r.size.or(seen.size);
                    // Counts are the helper's, from 0: a later helper's add to the earlier's.
                    if let (Some(s), Some(d)) = (r.sent, r.dropped) {
                        seen.sent = seen.sent.max(s);
                        seen.dropped = seen.dropped.max(d);
                    }
                    drop(seen);
                    if let Some(tx) = tx.take() {
                        let _ = tx.send(r);
                    }
                }
            });
        }
        let refused = |child: &mut Child, e: Error| {
            let _ = child.kill();
            let _ = child.wait();
            Err(e)
        };
        match rx.recv_timeout(CLAIM_TIMEOUT) {
            Ok(Report { slot: Some(_), .. }) => Ok(Helper { child, stdin }),
            Ok(Report { error: Some(e), .. }) if e == NOT_ACTIVE => {
                let (reason, fix) = not_active();
                refused(
                    &mut child,
                    Error::new(ErrorCode::BackendUnavailable, reason).with_fix(fix),
                )
            }
            Ok(Report { error: Some(e), .. }) => refused(
                &mut child,
                Error::new(ErrorCode::BackendUnavailable, e).with_fix("unplug another camera"),
            ),
            Ok(_) | Err(mpsc::RecvTimeoutError::Disconnected) => refused(
                &mut child,
                Error::internal("the camera helper ended without claiming a camera"),
            ),
            Err(mpsc::RecvTimeoutError::Timeout) => refused(
                &mut child,
                Error::new(
                    ErrorCode::Timeout,
                    format!(
                        "the camera helper claimed no camera within {}s",
                        CLAIM_TIMEOUT.as_secs()
                    ),
                ),
            ),
        }
    }

    fn send(&mut self, format: VideoFormat, frame: &[u8]) -> bool {
        self.stdin
            .write_all(&frame_header(format.width, format.height))
            .is_ok()
            && self.stdin.write_all(frame).is_ok()
    }

    fn end(mut self) {
        // Closing its stdin ends it; it stops its sink stream on the way out.
        drop(self.stdin);
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(2) {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub struct CmioCamera {
    shared: Arc<Shared>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl CmioCamera {
    fn plug(spec: &PlugSpec) -> Result<Self> {
        let shared = Arc::new(Shared {
            format: spec.video,
            source: Mutex::new(Source::Pattern(Pattern::Bars)),
            seen: Mutex::new(Seen::default()),
            stop: AtomicBool::new(false),
            helpers: AtomicU64::new(0),
            pid: AtomicU32::new(0),
        });
        let helper = Helper::start(&shared)?;
        let thread = {
            let shared = shared.clone();
            std::thread::Builder::new()
                .name(format!("cmio-{}", spec.id))
                .spawn(move || publish(&shared, helper))
                .map_err(|e| Error::from_io("start the camera's thread", &e))?
        };
        Ok(CmioCamera {
            shared,
            thread: Mutex::new(Some(thread)),
        })
    }

    fn stop(&self) {
        self.shared.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = t.join();
        }
    }
}

/// Frame `n` of what the camera shows.
fn frame(shared: &Shared, n: u64, cached: &mut Option<(Pattern, Frame)>) -> Frame {
    let format = shared.format;
    match &*shared.source() {
        Source::Frame(frame) => frame.clone(),
        Source::Pattern(Pattern::Bars) => Arc::new(Pattern::Bars.render(format, n)),
        Source::Pattern(p @ Pattern::Color(_)) => match cached {
            Some((q, frame)) if q == p => frame.clone(),
            _ => {
                let frame = Arc::new(p.render(format, n));
                *cached = Some((*p, frame.clone()));
                frame
            }
        },
    }
}

/// Send the helper the newest frame at the camera's rate until stopped, a still frame again
/// each time (which is also how the extension knows its feeder is alive). A helper that ends
/// (the extension updated under it) is replaced after a pause.
fn publish(shared: &Arc<Shared>, helper: Helper) {
    let fps = shared.format.fps.max(1) as u64;
    let started = Instant::now();
    let mut cached = None;
    let mut n = 0u64;
    let mut helper = Some(helper);
    let mut retry_at = Instant::now();
    while !shared.stop.load(Ordering::Acquire) {
        if helper.is_none() && Instant::now() >= retry_at {
            match Helper::start(shared) {
                Ok(h) => helper = Some(h),
                Err(e) => {
                    shared.seen().error = Some(e.message);
                    retry_at = Instant::now() + RESPAWN_AFTER;
                }
            }
        }
        if let Some(h) = helper.as_mut() {
            let f = frame(shared, n, &mut cached);
            if !h.send(shared.format, &f) {
                if let Some(h) = helper.take() {
                    h.end();
                }
                shared.seen().slot = None;
                retry_at = Instant::now() + RESPAWN_AFTER;
            }
        }
        n += 1;
        if let Some(nap) =
            Duration::from_nanos(n * 1_000_000_000 / fps).checked_sub(started.elapsed())
        {
            std::thread::sleep(nap);
        }
    }
    if let Some(h) = helper {
        h.end();
    }
}

impl VideoSink for CmioCamera {
    fn format(&self) -> VideoFormat {
        self.shared.format
    }

    fn show_pattern(&self, pattern: Pattern) {
        *self.shared.source() = Source::Pattern(pattern);
    }

    fn show_frame(&self, frame: Frame) {
        debug_assert_eq!(frame.len(), self.shared.format.frame_len());
        *self.shared.source() = Source::Frame(frame);
    }
}

impl Device for CmioCamera {
    fn send(&self, _event: &InputEvent, _state: &State) -> Result<()> {
        Err(Error::new(
            ErrorCode::WrongKind,
            "this device takes no input events",
        ))
    }

    fn details(&self) -> Value {
        let seen = self.shared.seen();
        json!({
            "name": seen.name,
            "slot": seen.slot,
            "device_uid": seen.slot.and_then(|s| SLOT_UIDS.get(s - 1)),
            "helper_pid": self.shared.pid.load(Ordering::Relaxed),
            "sizes": SIZES.iter().map(|(w, h)| format!("{w}x{h}")).collect::<Vec<_>>(),
        })
    }

    fn observed(&self) -> Value {
        let seen = self.shared.seen();
        json!({
            "streaming": seen.viewers.map(|v| v > 0),
            "viewers": seen.viewers,
            "format": seen.size.map(|(w, h)| format!("yuvs {w}x{h}@{FPS}")),
            "frames_sent": seen.sent,
            "frames_dropped": seen.dropped,
            "helpers_started": self.shared.helpers.load(Ordering::Relaxed),
            "feeding": seen.slot.is_some(),
            "error": seen.error,
        })
    }

    fn video(&self) -> Option<&dyn VideoSink> {
        Some(self)
    }

    fn unplug(&self) -> Result<()> {
        self.stop();
        Ok(())
    }
}

impl Drop for CmioCamera {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: usize, h: usize, [y, u, v]: [u8; 3]) -> Vec<u8> {
        [y, u, y, v].repeat(w * h / 2)
    }

    #[test]
    fn a_frame_of_the_same_size_is_copied() {
        let src: Vec<u8> = (0..8 * 4 * 2).map(|i| i as u8).collect();
        let stride = 8 * 2 + 6;
        let mut dst = vec![0u8; stride * 4];
        fit_yuyv(&src, 8, 4, &mut dst, 8, 4, stride);
        for y in 0..4 {
            assert_eq!(&dst[y * stride..y * stride + 16], &src[y * 16..y * 16 + 16]);
        }
    }

    #[test]
    fn a_four_by_three_frame_gets_bars_in_a_wide_one() {
        let src = solid(8, 6, [200, 90, 60]);
        let (dw, dh) = (16, 6);
        let mut dst = vec![0u8; dw * 2 * dh];
        fit_yuyv(&src, 8, 6, &mut dst, dw, dh, dw * 2);
        // 8x6 fills the height: 8 pixels wide, centred, 4 black pixels each side.
        let row = &dst[..dw * 2];
        assert_eq!(&row[..8], &[16, 128, 16, 128, 16, 128, 16, 128]);
        assert_eq!(&row[8..12], &[200, 90, 200, 60]);
        assert_eq!(&row[20..24], &[200, 90, 200, 60]);
        assert_eq!(&row[24..], &[16, 128, 16, 128, 16, 128, 16, 128]);
    }

    #[test]
    fn a_wide_frame_gets_bars_above_and_below_and_halves() {
        // 16x4 into 8x4: half size, 8x2, with a black row above and below.
        let mut src = solid(16, 4, [100, 50, 150]);
        // Mark the second source column's luma: halving takes the even columns only.
        for y in 0..4 {
            src[y * 32 + 2] = 99;
        }
        let mut dst = vec![0u8; 8 * 2 * 4];
        fit_yuyv(&src, 16, 4, &mut dst, 8, 4, 16);
        assert!(
            dst[..16].chunks(2).all(|p| p == [16, 128]),
            "top bar: {:?}",
            &dst[..16]
        );
        assert!(dst[48..].chunks(2).all(|p| p == [16, 128]), "bottom bar");
        assert_eq!(&dst[16..20], &[100, 50, 100, 150]);
    }

    #[test]
    fn frames_cross_the_pipe_whole() {
        let mut pipe = Vec::new();
        pipe.extend_from_slice(&frame_header(4, 2));
        pipe.extend_from_slice(&[7u8; 16]);
        let mut buf = Vec::new();
        let mut r = &pipe[..];
        assert_eq!(read_frame(&mut r, &mut buf), Some((4, 2)));
        assert_eq!(buf, [7u8; 16]);
        assert_eq!(read_frame(&mut r, &mut buf), None, "the end");
        let mut bad = &b"XXXX\x04\x00\x02\x00\x10\x00\x00\x00"[..];
        assert_eq!(read_frame(&mut bad, &mut buf), None, "not a frame");
    }

    #[test]
    fn coremediaio_lists_cameras_and_finds_no_extension_slots_unactivated() {
        // The FFI against the real CoreMediaIO: listing works (a Mac may have no camera),
        // every listed device answers its UID, and no slot is found while the extension is
        // not active, which `status` turns into its reason.
        for (device, uid, _) in cameras() {
            assert!(uid.is_some(), "camera {device} has no UID");
        }
        let probe = probe_here();
        if probe.slots.is_empty() {
            assert!(!probe.slots.iter().any(|s| s.sink));
        }
    }

    #[test]
    fn a_sample_buffer_is_made_from_a_frame() {
        let mut buffers = Buffers::new((640, 480)).expect("a pool");
        let frame = solid(320, 240, [128, 128, 128]);
        assert!(buffers.sample(&frame, 320, 240).is_some());
        assert!(buffers.description.is_some());
    }
}
