//! Recording what a display shows, as video. The device keeps only the picture the OS last
//! sent; a thread samples it at a fixed frame rate, as a capture card on the monitor's input
//! would, and pipes the frames to `ffmpeg`, so no codec lives in this binary.
//!
//! Frames are the monitor's native size whatever mode the OS drives: a smaller mode is scaled
//! up to fit and letterboxed, as a panel shows it, so one recording survives mode changes. With
//! no mode set or the screen turned off, the panel is black, and so is the recording.
//!
//! While recording, frames go to an H.264 Matroska file in the temporary directory (MPEG-4
//! part 2 where ffmpeg has no libx264): fast enough to keep up, and a stream that `--stop`
//! can copy into mp4, mkv or mov without encoding again. webm and gif are encoded at stop.

use agent_hardware_core::{DisplayMode, Error, ErrorCode, Picture, Result};
use serde::Serialize;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub const DEFAULT_FPS: u32 = 30;
pub const MAX_FPS: u32 = 60;
/// A recording someone forgot keeps its first hour; later frames are dropped.
const MAX_SECS: u64 = 3600;
/// The formats `--out` can name, by extension.
pub const FORMATS: &[&str] = &["mp4", "mkv", "mov", "webm", "gif"];
const STDERR_KEEP: usize = 4096;

/// Where frames come from: the display's picture now.
pub type Source = Box<dyn Fn() -> Option<Picture> + Send>;

/// What a recording holds, for the `record --stop` reply.
#[derive(Debug, Clone, Serialize)]
pub struct Summary {
    pub duration_ms: u64,
    pub frames: u64,
    pub fps: u32,
    pub width: u32,
    pub height: u32,
    /// Screen updates the OS sent while recording.
    pub updates: u64,
    /// The OS sent nothing while recording: the screen did not change.
    pub still: bool,
    /// Time the screen was black: no mode set, or turned off.
    pub blank_ms: u64,
    /// Frames repeated because sampling fell more than a second behind (a busy machine);
    /// the video keeps real time, holding the frame before.
    pub late_frames: u64,
    /// It reached an hour and later frames were dropped.
    pub truncated: bool,
}

/// A running recording. Dropping it ends the recording and throws it away.
pub struct Filming {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<Result<Summary>>>,
    file: PathBuf,
}

/// A stopped recording, waiting to be saved. Dropping it deletes the temporary file.
pub struct Take {
    pub summary: Summary,
    file: PathBuf,
}

impl Drop for Filming {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        let _ = std::fs::remove_file(&self.file);
    }
}

impl Drop for Take {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.file);
    }
}

fn ffmpeg_missing(e: std::io::Error, what: &str) -> Error {
    match e.kind() {
        std::io::ErrorKind::NotFound => Error::new(
            ErrorCode::Unsupported,
            format!("{what} needs ffmpeg, which is not installed"),
        )
        .with_fix("`agent-hardware install ffmpeg` (sudo on Linux); screenshot needs none"),
        _ => Error::from_io("starting ffmpeg", &e),
    }
}

/// The video encoders this ffmpeg has, asked once.
fn encoders() -> &'static str {
    static LIST: OnceLock<String> = OnceLock::new();
    LIST.get_or_init(|| {
        Command::new("ffmpeg")
            .args(["-hide_banner", "-encoders"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default()
    })
}

fn has_encoder(name: &str) -> bool {
    encoders().split_whitespace().any(|w| w == name)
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
                let over = t.len().saturating_sub(STDERR_KEEP);
                t.drain(..over);
            }
        });
    }
    tail
}

fn stderr_text(tail: &Mutex<Vec<u8>>) -> String {
    String::from_utf8_lossy(&tail.lock().unwrap_or_else(|e| e.into_inner()))
        .trim()
        .to_string()
}

/// Start filming a display whose panel is `native`, `fps` frames a second.
pub fn start(native: DisplayMode, fps: u32, source: Source) -> Result<Filming> {
    if !(1..=MAX_FPS).contains(&fps) {
        return Err(Error::invalid(format!("--fps must be 1 to {MAX_FPS}")));
    }
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let file = std::env::temp_dir().join(format!(
        "agent-hardware-{}-{}.mkv",
        std::process::id(),
        COUNT.fetch_add(1, Ordering::Relaxed)
    ));
    let (w, h) = (native.width, native.height);
    let (size, rate, gop) = (format!("{w}x{h}"), fps.to_string(), (fps * 2).to_string());
    // H.264 in 4:2:0 needs even sides; a mode's height may be odd.
    let pad = "pad=ceil(iw/2)*2:ceil(ih/2)*2";
    let mut args: Vec<&str> = vec![
        "-f", "rawvideo", "-pix_fmt", "rgb24", "-s", &size, "-r", &rate, "-i", "-", "-vf", pad,
    ];
    // ultrafast keeps up with a 4K screen on one core; a keyframe every 2 s keeps it seekable.
    if has_encoder("libx264") {
        args.extend([
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-crf",
            "20",
            "-g",
            &gop,
            "-pix_fmt",
            "yuv420p",
        ]);
    } else {
        args.extend([
            "-c:v", "mpeg4", "-q:v", "3", "-g", &gop, "-pix_fmt", "yuv420p",
        ]);
    }
    let out = file.to_string_lossy().into_owned();
    args.extend(["-y", &out]);
    let mut child = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error"])
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| ffmpeg_missing(e, "recording a display"))?;
    let stdin = child.stdin.take().expect("piped");
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let thread = std::thread::Builder::new()
        .name("display-recording".into())
        .spawn(move || film(native, fps, source, child, stdin, &flag))
        .map_err(|e| Error::internal(format!("starting the recording thread: {e}")))?;
    Ok(Filming {
        stop,
        thread: Some(thread),
        file,
    })
}

impl Filming {
    /// End the recording, finishing the file.
    pub fn stop(mut self) -> Result<Take> {
        self.stop.store(true, Ordering::Relaxed);
        let thread = self.thread.take().expect("running");
        let summary = thread
            .join()
            .map_err(|_| Error::internal("the recording thread panicked"))??;
        // Hand the file to the take, which deletes it in its turn.
        let file = std::mem::take(&mut self.file);
        Ok(Take { summary, file })
    }
}

/// Sample the picture on the frame clock and write each frame to ffmpeg until stopped.
fn film(
    native: DisplayMode,
    fps: u32,
    source: Source,
    mut child: Child,
    mut stdin: ChildStdin,
    stop: &AtomicBool,
) -> Result<Summary> {
    let tail = drain_stderr(&mut child);
    let (w, h) = (native.width, native.height);
    let mut frame = vec![0u8; (w * h * 3) as usize];
    let start = Instant::now();
    let period = Duration::from_secs_f64(1.0 / fps as f64);
    let max_frames = MAX_SECS * fps as u64;
    let (mut written, mut blank, mut late, mut updates) = (0u64, 0u64, 0u64, 0u64);
    // The update count of the picture last drawn into `frame`; None while it is black.
    let mut drawn: Option<(u64, u32, u32)> = None;
    // The count the OS's updates are measured from: what it had sent before recording began.
    let mut seen: Option<u64> = source().map(|p| p.updates);
    let mut failed = None;
    loop {
        let stopping = stop.load(Ordering::Relaxed);
        let picture = source();
        let showing = match &picture {
            Some(p) if p.on => Some(p),
            _ => None,
        };
        match &picture {
            // A new mode starts its count again; every update in it came while recording.
            Some(p) => {
                updates += match seen {
                    Some(s) if p.updates >= s => p.updates - s,
                    _ => p.updates,
                };
                seen = Some(p.updates);
            }
            None => seen = None,
        }
        match showing {
            Some(p) if drawn != Some((p.updates, p.width, p.height)) => {
                fit(p, w, h, &mut frame);
                drawn = Some((p.updates, p.width, p.height));
            }
            Some(_) => {}
            None if drawn.is_some() => {
                frame.fill(0);
                drawn = None;
            }
            None => {}
        }
        // Every frame due by now: the video runs on the wall clock, holding a frame when the
        // screen is still. Fallen more than a second behind, skip to now rather than replay.
        let due = ((start.elapsed().as_secs_f64() * fps as f64) as u64 + 1).min(max_frames);
        if due > written + fps as u64 {
            late += due - written - 1;
            written = due - 1;
        }
        while written < due {
            if let Err(e) = stdin.write_all(&frame) {
                failed = Some(e);
                break;
            }
            written += 1;
            if showing.is_none() {
                blank += 1;
            }
        }
        if failed.is_some() || stopping {
            break;
        }
        let next = start + period.mul_f64(written as f64);
        std::thread::sleep(
            next.saturating_duration_since(Instant::now())
                .max(Duration::from_millis(1)),
        );
    }
    drop(stdin);
    let status = child
        .wait()
        .map_err(|e| Error::from_io("waiting for ffmpeg", &e))?;
    if failed.is_some() || !status.success() {
        return Err(Error::internal("ffmpeg stopped encoding the recording")
            .with_details(serde_json::json!({ "ffmpeg": stderr_text(&tail) })));
    }
    let ms = |frames: u64| frames * 1000 / fps as u64;
    Ok(Summary {
        duration_ms: ms(written),
        frames: written,
        fps,
        width: w,
        height: h,
        updates,
        still: updates == 0,
        blank_ms: ms(blank),
        late_frames: late,
        truncated: written >= max_frames,
    })
}

/// Draw `p` into a `w`x`h` RGB frame: as it is if it is that size, else scaled to fit with its
/// aspect ratio kept and black bars, nearest pixel, as a panel scales a mode below its own.
fn fit(p: &Picture, w: u32, h: u32, out: &mut [u8]) {
    let (pw, ph) = (p.width as usize, p.height as usize);
    if p.rgb.len() != pw * ph * 3 || pw == 0 || ph == 0 {
        out.fill(0);
        return;
    }
    if (p.width, p.height) == (w, h) {
        out.copy_from_slice(&p.rgb);
        return;
    }
    out.fill(0);
    let (w, h) = (w as usize, h as usize);
    // The larger of the two fits that stays inside the frame.
    let (dw, dh) = if pw * h <= ph * w {
        ((pw * h / ph).max(1), h)
    } else {
        (w, (ph * w / pw).max(1))
    };
    let (ox, oy) = ((w - dw) / 2, (h - dh) / 2);
    let xs: Vec<usize> = (0..dw).map(|x| x * pw / dw).collect();
    for y in 0..dh {
        let src = &p.rgb[(y * ph / dh) * pw * 3..][..pw * 3];
        let dst = &mut out[((oy + y) * w + ox) * 3..][..dw * 3];
        for (d, &sx) in dst.as_chunks_mut::<3>().0.iter_mut().zip(&xs) {
            d.copy_from_slice(&src[sx * 3..sx * 3 + 3]);
        }
    }
}

/// Check `path` names a format a recording can be saved as, before the recording is ended.
pub fn check_out(path: &Path) -> Result<()> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if !FORMATS.contains(&ext.as_str()) {
        return Err(Error::invalid(format!(
            "{} is not a video file: end it in .{}",
            path.display(),
            FORMATS.join(", .")
        )));
    }
    if ext == "webm" && !has_encoder("libvpx-vp9") {
        return Err(Error::new(
            ErrorCode::Unsupported,
            "this ffmpeg has no VP9 encoder (libvpx-vp9) for webm",
        )
        .with_fix("save as .mp4, .mkv or .mov"));
    }
    Ok(())
}

impl Take {
    /// Save the recording as `path`, in the format its extension names.
    pub fn save(&self, path: &Path) -> Result<()> {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        let src = self.file.to_string_lossy().into_owned();
        let dst = path.to_string_lossy().into_owned();
        // GIF has 256 colours a frame and no inter-frame compression: a palette made from the
        // recording itself, and at most 15 frames a second, keep it legible and small.
        let gif = format!(
            "fps={},split[a][b];[a]palettegen=stats_mode=diff[p];[b][p]paletteuse=dither=none:diff_mode=rectangle",
            self.summary.fps.min(15)
        );
        let codec: Vec<&str> = match ext.as_str() {
            "mkv" => vec!["-c", "copy"],
            // faststart puts the index first, so a browser plays it before it has it all.
            "mp4" | "mov" => vec!["-c", "copy", "-movflags", "+faststart"],
            "webm" => vec![
                "-c:v",
                "libvpx-vp9",
                "-deadline",
                "realtime",
                "-cpu-used",
                "8",
                "-row-mt",
                "1",
                "-crf",
                "32",
                "-b:v",
                "0",
            ],
            "gif" => vec!["-filter_complex", &gif, "-loop", "0"],
            _ => return check_out(path),
        };
        let mut child = Command::new("ffmpeg")
            .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i", &src])
            .args(&codec)
            .args(["-y", &dst])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| ffmpeg_missing(e, "saving a recording"))?;
        let tail = drain_stderr(&mut child);
        let status = child
            .wait()
            .map_err(|e| Error::from_io("waiting for ffmpeg", &e))?;
        if !status.success() {
            return Err(Error::internal(format!("ffmpeg could not write {dst}"))
                .with_details(serde_json::json!({ "ffmpeg": stderr_text(&tail) })));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(width: u32, height: u32, rgb: Vec<u8>) -> Picture {
        Picture {
            width,
            height,
            rgb,
            updates: 1,
            since_update: None,
            last_rect: None,
            on: true,
        }
    }

    #[test]
    fn a_smaller_mode_is_letterboxed() {
        // 2x1 red|green into 4x4: scaled to 4x2, with a black bar above and below.
        let p = picture(2, 1, vec![255, 0, 0, 0, 255, 0]);
        let mut out = vec![9u8; 4 * 4 * 3];
        fit(&p, 4, 4, &mut out);
        let px = |x: usize, y: usize| &out[(y * 4 + x) * 3..(y * 4 + x) * 3 + 3];
        assert_eq!((px(0, 0), px(3, 3)), (&[0, 0, 0][..], &[0, 0, 0][..]));
        assert_eq!(
            (px(0, 1), px(1, 2), px(2, 1), px(3, 2)),
            (
                &[255, 0, 0][..],
                &[255, 0, 0][..],
                &[0, 255, 0][..],
                &[0, 255, 0][..]
            )
        );
    }

    #[test]
    fn the_native_mode_is_copied() {
        let rgb: Vec<u8> = (0..2 * 2 * 3).collect();
        let mut out = vec![0u8; rgb.len()];
        fit(&picture(2, 2, rgb.clone()), 2, 2, &mut out);
        assert_eq!(out, rgb);
    }

    #[test]
    fn only_video_formats_are_taken() {
        assert!(check_out(Path::new("/tmp/a.mp4")).is_ok());
        assert!(check_out(Path::new("/tmp/a.MKV")).is_ok());
        assert!(check_out(Path::new("/tmp/a.wav")).is_err());
        assert!(check_out(Path::new("/tmp/a")).is_err());
    }
}
