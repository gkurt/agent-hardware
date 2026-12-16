//! The media source, driven in this process with no registration: a frame file written as
//! the daemon writes it, the source built on it through the rlib, and Media Foundation's own
//! source reader (`MFCreateSourceReaderFromMediaSource`) pulling samples from it, so the
//! source's events, stream states, media types, pacing and pixels all go through MF's code.
//! What this cannot reach is the Frame Server: its activation, session 0 and LocalService.
#![cfg(windows)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use agent_hardware_mfcam::convert::Subtype;
use agent_hardware_mfcam::section::{self, Geometry, Writer};
use agent_hardware_mfcam::source;
use windows::core::Interface;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

const STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

fn start_mf() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_FULL).unwrap();
    }
}

fn dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "agent-hardware-mfcam-it-{}-{tag}",
        std::process::id()
    ));
    section::ensure_dir(&dir).unwrap();
    dir
}

/// A YUY2 frame of one color: `[y, u, v]`.
fn flat(g: Geometry, [y, u, v]: [u8; 3]) -> Vec<u8> {
    [y, u, y, v].repeat(g.width as usize * g.height as usize / 2)
}

/// Publishes the color `colors[which]` at the camera's rate until stopped, as the daemon's
/// thread does.
struct Publisher {
    which: Arc<AtomicU8>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<Writer>>,
}

impl Publisher {
    fn start(writer: Writer, colors: [[u8; 3]; 2]) -> Self {
        let which = Arc::new(AtomicU8::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let (w, s) = (which.clone(), stop.clone());
        let thread = std::thread::spawn(move || {
            let g = writer.geometry();
            let frames = colors.map(|c| flat(g, c));
            while !s.load(Ordering::Acquire) {
                writer.publish(&frames[w.load(Ordering::Acquire) as usize]);
                std::thread::sleep(Duration::from_millis(1000 / g.fps as u64));
            }
            writer
        });
        Publisher {
            which,
            stop,
            thread: Some(thread),
        }
    }

    /// Stop publishing, keeping the file: the daemon frozen, or gone with a source still
    /// mapping its file.
    fn halt(&mut self) -> Writer {
        self.stop.store(true, Ordering::Release);
        self.thread.take().unwrap().join().unwrap()
    }
}

fn reader_for(source: &IMFMediaSource) -> IMFSourceReader {
    unsafe {
        let mut attributes = None;
        MFCreateAttributes(&mut attributes, 1).unwrap();
        let attributes = attributes.unwrap();
        // The source's own types, untouched, so what is checked is what the source wrote.
        attributes
            .SetUINT32(&MF_READWRITE_DISABLE_CONVERTERS, 1)
            .unwrap();
        MFCreateSourceReaderFromMediaSource(source, &attributes).unwrap()
    }
}

fn native_subtypes(reader: &IMFSourceReader) -> Vec<(Subtype, u64, u64)> {
    let mut out = Vec::new();
    for i in 0.. {
        let Ok(t) = (unsafe { reader.GetNativeMediaType(STREAM, i) }) else {
            break;
        };
        unsafe {
            let subtype =
                Subtype::from_guid(&t.GetGUID(&MF_MT_SUBTYPE).unwrap()).expect("one of ours");
            out.push((
                subtype,
                t.GetUINT64(&MF_MT_FRAME_SIZE).unwrap(),
                t.GetUINT64(&MF_MT_FRAME_RATE).unwrap(),
            ));
        }
    }
    out
}

fn select(reader: &IMFSourceReader, want: Subtype) {
    for i in 0.. {
        let t = unsafe { reader.GetNativeMediaType(STREAM, i) }.expect("the subtype is offered");
        if unsafe { t.GetGUID(&MF_MT_SUBTYPE) }.unwrap() == want.guid() {
            unsafe { reader.SetCurrentMediaType(STREAM, None, &t) }.unwrap();
            return;
        }
    }
}

/// One sample's bytes, and its time.
fn read(reader: &IMFSourceReader) -> (Vec<u8>, i64) {
    unsafe {
        loop {
            let (mut flags, mut time, mut sample) = (0u32, 0i64, None);
            reader
                .ReadSample(
                    STREAM,
                    0,
                    None,
                    Some(&mut flags),
                    Some(&mut time),
                    Some(&mut sample),
                )
                .unwrap();
            assert_eq!(flags & MF_SOURCE_READERF_ERROR.0 as u32, 0, "stream error");
            let Some(sample) = sample else { continue };
            let buffer = sample.ConvertToContiguousBuffer().unwrap();
            let (mut data, mut len) = (std::ptr::null_mut(), 0u32);
            buffer.Lock(&mut data, None, Some(&mut len)).unwrap();
            let bytes = std::slice::from_raw_parts(data, len as usize).to_vec();
            buffer.Unlock().unwrap();
            return (bytes, time);
        }
    }
}

/// `[y, u, v]` of an NV12 frame that is one flat color, or `None` if it is not flat.
fn nv12_color(g: Geometry, frame: &[u8]) -> Option<[u8; 3]> {
    let luma = g.width as usize * g.height as usize;
    assert_eq!(frame.len(), luma * 3 / 2);
    let y = frame[0];
    let (u, v) = (frame[luma], frame[luma + 1]);
    let flat = frame[..luma].iter().all(|&p| p == y)
        && frame[luma..].chunks_exact(2).all(|uv| uv == [u, v]);
    flat.then_some([y, u, v])
}

const RED: [u8; 3] = [81, 90, 240];
const BLUE: [u8; 3] = [41, 240, 110];
const BLACK: [u8; 3] = [16, 128, 128];

#[test]
fn source_reader_pulls_nv12_at_the_camera_rate_and_follows_the_feed() {
    start_mf();
    let g = Geometry {
        width: 64,
        height: 48,
        fps: 30,
    };
    let writer = Writer::create(&section::slot_path(&dir("nv12"), 0), g).unwrap();
    let path = writer.path().to_path_buf();
    let mut publisher = Publisher::start(writer, [RED, BLUE]);
    std::thread::sleep(Duration::from_millis(100));

    let source = source::create(Some(path)).unwrap();
    let reader = reader_for(&source);
    let size = (64u64 << 32) | 48;
    let rate = (30u64 << 32) | 1;
    assert_eq!(
        native_subtypes(&reader),
        vec![(Subtype::Nv12, size, rate), (Subtype::Yuy2, size, rate)],
        "NV12 first, at the plugged size and rate"
    );
    select(&reader, Subtype::Nv12);

    // The first sample comes at once; thirty more take a second at 30 fps.
    let (first, mut last_time) = read(&reader);
    assert_eq!(nv12_color(g, &first), Some(RED));
    let started = Instant::now();
    for _ in 0..30 {
        let (frame, time) = read(&reader);
        assert_eq!(nv12_color(g, &frame), Some(RED));
        assert!(time > last_time, "times rise");
        last_time = time;
    }
    let took = started.elapsed();
    assert!(
        took >= Duration::from_millis(900) && took <= Duration::from_millis(1500),
        "30 frames at 30 fps took {took:?}"
    );

    publisher.which.store(1, Ordering::Release);
    std::thread::sleep(Duration::from_millis(100));
    let (frame, _) = read(&reader);
    let (frame2, _) = read(&reader);
    assert!(
        nv12_color(g, &frame) == Some(BLUE) || nv12_color(g, &frame2) == Some(BLUE),
        "the newest frame is shown"
    );

    // What the daemon reads back while the stream runs.
    let writer = publisher.halt();
    let seen = writer.observed();
    assert!(seen.streaming, "{seen:?}");
    assert_eq!(seen.subtype, Some(Subtype::Nv12));
    assert_eq!(seen.source_pid, std::process::id());
    assert!(seen.delivered >= 33, "{seen:?}");

    // The daemon stopped publishing: within about a second the camera goes black.
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let (frame, _) = read(&reader);
        if nv12_color(g, &frame) == Some(BLACK) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "never went black after the feed stopped"
        );
    }

    // Releasing the reader shuts the source down (the reader owns it by default), which
    // takes the stream off the daemon's feedback.
    drop(reader);
    unsafe {
        let _ = source.Shutdown();
    }
    assert!(!writer.observed().streaming);
}

#[test]
fn source_reader_pulls_yuy2_unchanged() {
    start_mf();
    let g = Geometry {
        width: 32,
        height: 16,
        fps: 15,
    };
    let writer = Writer::create(&section::slot_path(&dir("yuy2"), 0), g).unwrap();
    let path = writer.path().to_path_buf();
    let frame: Vec<u8> = (0..g.yuy2_bytes()).map(|i| (i * 7 % 251) as u8).collect();
    writer.publish(&frame);
    let keep = Arc::new(AtomicBool::new(true));
    let k = keep.clone();
    let expected = frame.clone();
    let feeder = std::thread::spawn(move || {
        while k.load(Ordering::Acquire) {
            writer.publish(&frame);
            std::thread::sleep(Duration::from_millis(30));
        }
        writer
    });

    let source = source::create(Some(path)).unwrap();
    let reader = reader_for(&source);
    select(&reader, Subtype::Yuy2);
    for _ in 0..3 {
        let (got, _) = read(&reader);
        assert_eq!(got, expected, "YUY2 passes through byte for byte");
    }
    drop(reader);
    unsafe {
        let _ = source.Shutdown();
    }
    keep.store(false, Ordering::Release);
    let writer = feeder.join().unwrap();
    assert_eq!(writer.observed().subtype, Some(Subtype::Yuy2));
}

#[test]
fn a_source_with_no_feed_offers_the_default_format_in_black() {
    start_mf();
    let source = source::create(None).unwrap();
    let reader = reader_for(&source);
    let types = native_subtypes(&reader);
    assert_eq!(
        types[0],
        (Subtype::Nv12, (640u64 << 32) | 480, (30u64 << 32) | 1)
    );
    select(&reader, Subtype::Nv12);
    let (frame, _) = read(&reader);
    assert_eq!(nv12_color(Geometry::default(), &frame), Some(BLACK));
    // The interfaces the Frame Server asks a custom source for.
    assert!(source.cast::<IMFMediaSourceEx>().is_ok());
    assert!(source.cast::<IMFGetService>().is_ok());
    assert!(source
        .cast::<windows::Win32::Media::KernelStreaming::IKsControl>()
        .is_ok());
    drop(reader);
    unsafe {
        let _ = source.Shutdown();
    }
}

#[test]
fn odd_heights_offer_yuy2_only() {
    start_mf();
    let g = Geometry {
        width: 32,
        height: 17,
        fps: 10,
    };
    let writer = Writer::create(&section::slot_path(&dir("odd"), 0), g).unwrap();
    let source = source::create(Some(writer.path().to_path_buf())).unwrap();
    let reader = reader_for(&source);
    assert_eq!(
        native_subtypes(&reader),
        vec![(Subtype::Yuy2, (32u64 << 32) | 17, (10u64 << 32) | 1)]
    );
    drop(reader);
    unsafe {
        let _ = source.Shutdown();
    }
}
