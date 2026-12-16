//! What a camera shows and a microphone hears. Patterns and sounds are built in; files are
//! decoded by `ffmpeg`, into YUYV frames at the camera's exact size (letterboxed to keep the
//! aspect ratio) or into 48 kHz mono samples, so no codec lives in this binary.

use agent_hardware_core::{Error, ErrorCode, Result, VideoFormat, VideoSink};
use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

const IMAGE_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "bmp", "webp", "tif", "tiff", "ppm", "pgm",
];
const STDERR_KEEP: usize = 4096;

/// A running video decoder. Dropping it stops the decoder.
pub struct Feeding {
    child: Child,
}

impl Drop for Feeding {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub fn is_image(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| IMAGE_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

fn filter(f: VideoFormat) -> String {
    let (w, h) = (f.width, f.height);
    format!("scale={w}:{h}:force_original_aspect_ratio=decrease,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2,setsar=1")
}

fn ffmpeg(args: &[&str]) -> Result<Child> {
    Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error"])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => Error::new(ErrorCode::Unsupported, "feeding files needs ffmpeg, which is not installed")
                .with_fix("`agent-hardware install ffmpeg` (sudo on Linux), or feed a built-in source: bars or color:<color> to a camera, silence, tone or noise to a microphone"),
            _ => Error::from_io("starting ffmpeg", &e),
        })
}

/// Keep the tail of a child's stderr, draining it so the child never blocks on a full pipe.
fn drain_stderr(child: &mut Child) -> Arc<Mutex<Vec<u8>>> {
    let tail = Arc::new(Mutex::new(Vec::new()));
    if let Some(mut err) = child.stderr.take() {
        let tail = tail.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 1024];
            while let Ok(n) = err.read(&mut buf) {
                if n == 0 {
                    break;
                }
                let mut t = tail.lock().unwrap_or_else(|e| e.into_inner());
                t.extend_from_slice(&buf[..n]);
                let excess = t.len().saturating_sub(STDERR_KEEP);
                t.drain(..excess);
            }
        });
    }
    tail
}

fn decode_failed(path: &Path, stderr: &Mutex<Vec<u8>>) -> Error {
    let text = String::from_utf8_lossy(&stderr.lock().unwrap_or_else(|e| e.into_inner()))
        .trim()
        .to_string();
    Error::invalid(format!("ffmpeg could not decode {}", path.display()))
        .with_details(serde_json::json!({ "ffmpeg": text }))
}

/// Decode one still image to a frame.
pub fn image(path: &Path, format: VideoFormat) -> Result<Vec<u8>> {
    let vf = filter(format);
    let input = path.to_string_lossy();
    let mut child = ffmpeg(&[
        "-i",
        &input,
        "-frames:v",
        "1",
        "-vf",
        &vf,
        "-pix_fmt",
        "yuyv422",
        "-f",
        "rawvideo",
        "-",
    ])?;
    let stderr = drain_stderr(&mut child);
    let mut frame = Vec::new();
    child
        .stdout
        .take()
        .expect("piped")
        .read_to_end(&mut frame)
        .map_err(|e| Error::from_io("reading ffmpeg", &e))?;
    let _ = child.wait();
    if frame.len() != format.frame_len() {
        return Err(decode_failed(path, &stderr));
    }
    Ok(frame)
}

/// Decode a video in real time, looping, handing each frame to `show`. Returns once the first
/// frame is out, so a file that can't be decoded fails the command rather than the stream.
pub fn video(
    path: &Path,
    sink: Arc<dyn Fn(Vec<u8>) + Send + Sync>,
    format: VideoFormat,
) -> Result<Feeding> {
    let vf = format!("{},fps={}", filter(format), format.fps);
    let input = path.to_string_lossy();
    let mut child = ffmpeg(&[
        "-re",
        "-stream_loop",
        "-1",
        "-i",
        &input,
        "-vf",
        &vf,
        "-pix_fmt",
        "yuyv422",
        "-f",
        "rawvideo",
        "-",
    ])?;
    let stderr = drain_stderr(&mut child);
    let mut out = child.stdout.take().expect("piped");
    let (first_tx, first_rx) = mpsc::channel::<bool>();
    let len = format.frame_len();
    std::thread::spawn(move || {
        let mut first = Some(first_tx);
        loop {
            let mut frame = vec![0u8; len];
            if out.read_exact(&mut frame).is_err() {
                // Ended: killed by a new feed or unplug, or the file stopped decoding.
                if let Some(tx) = first.take() {
                    let _ = tx.send(false);
                }
                return;
            }
            sink(frame);
            if let Some(tx) = first.take() {
                let _ = tx.send(true);
            }
        }
    });
    let feeding = Feeding { child };
    match first_rx.recv_timeout(Duration::from_secs(10)) {
        Ok(true) => Ok(feeding),
        Ok(false) | Err(mpsc::RecvTimeoutError::Disconnected) => Err(decode_failed(path, &stderr)),
        Err(mpsc::RecvTimeoutError::Timeout) => Err(Error::internal(format!(
            "ffmpeg produced no frame of {} within 10 s",
            path.display()
        ))),
    }
}

/// The sink as a frame callback a decoder thread can own.
pub fn frames_to(device: Arc<dyn AsVideo>) -> Arc<dyn Fn(Vec<u8>) + Send + Sync> {
    Arc::new(move |frame| {
        if let Some(sink) = device.as_video() {
            sink.show_frame(Arc::new(frame));
        }
    })
}

/// Something that may hold a camera (a plugged device slot).
pub trait AsVideo: Send + Sync {
    fn as_video(&self) -> Option<&dyn VideoSink>;
}

/// Longest audio file a microphone takes, so a mistaken feed can't fill memory (ten minutes
/// is 55 MB of samples).
const MAX_AUDIO_SECONDS: u32 = 600;

/// Decode an audio file (or a video's soundtrack) to 48 kHz mono samples, the whole file at
/// once: the microphone plays it at its own pace, and a decode failure fails the command.
pub fn audio(path: &Path) -> Result<Vec<i16>> {
    let input = path.to_string_lossy();
    let rate = agent_hardware_core::SAMPLE_RATE.to_string();
    let limit = MAX_AUDIO_SECONDS.to_string();
    let mut child = ffmpeg(&[
        "-i", &input, "-t", &limit, "-vn", "-ac", "1", "-ar", &rate, "-f", "s16le", "-",
    ])?;
    let stderr = drain_stderr(&mut child);
    let mut raw = Vec::new();
    child
        .stdout
        .take()
        .expect("piped")
        .read_to_end(&mut raw)
        .map_err(|e| Error::from_io("reading ffmpeg", &e))?;
    let status = child
        .wait()
        .map_err(|e| Error::from_io("waiting for ffmpeg", &e))?;
    if !status.success() || raw.len() < 2 {
        return Err(decode_failed(path, &stderr));
    }
    Ok(raw
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| i16::from_le_bytes(*b))
        .collect())
}
