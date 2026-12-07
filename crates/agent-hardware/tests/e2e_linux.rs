//! End to end through the real kernel: drive the CLI, read what the kernel delivered on the
//! device's own event node. Needs a machine after `sudo agent-hardware setup`, so the tests are
//! ignored by default:
//!
//! ```sh
//! cargo test -p agent-hardware --test e2e_linux -- --ignored --test-threads=1
//! ```
#![cfg(target_os = "linux")]

use evdev::{AbsoluteAxisCode, EventType, KeyCode, RelativeAxisCode};
use serde_json::Value;
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

struct Session(String);

impl Session {
    fn new() -> Self {
        static N: AtomicU32 = AtomicU32::new(0);
        Session(format!("e2e-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)))
    }

    fn run(&self, args: &[&str]) -> Value {
        let out = Command::new(env!("CARGO_BIN_EXE_agent-hardware"))
            .args(["--session", &self.0])
            .args(args)
            .output()
            .expect("run agent-hardware");
        serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|e| panic!("{args:?}: not an envelope ({e}): {}", String::from_utf8_lossy(&out.stdout)))
    }

    fn ok(&self, args: &[&str]) -> Value {
        let env = self.run(args);
        assert_eq!(env["ok"], true, "{args:?} failed: {env:#}");
        env["data"].clone()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.run(&["stop"]);
        // Keep the daemon log of a failed test; drop the rest.
        if !std::thread::panicking() {
            if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR") {
                let _ = std::fs::remove_file(std::path::Path::new(&dir).join("agent-hardware").join(format!("{}.log", self.0)));
            }
        }
    }
}

/// A device's event node, opened once udev has applied the group's read permission.
fn open(data: &Value) -> evdev::Device {
    let path = data["os"]["event_nodes"][0].as_str().unwrap_or_else(|| panic!("no event node: {data:#}")).to_string();
    let start = Instant::now();
    loop {
        match evdev::Device::open(&path) {
            Ok(d) => {
                d.set_nonblocking(true).unwrap();
                return d;
            }
            Err(e) if start.elapsed() > Duration::from_secs(3) => panic!("open {path}: {e}"),
            Err(_) => std::thread::sleep(Duration::from_millis(25)),
        }
    }
}

/// Read events until `expected` has appeared in order (other events may interleave), or fail.
fn expect(dev: &mut evdev::Device, expected: &[(EventType, u16, i32)]) {
    let mut seen = Vec::new();
    let mut next = 0;
    let start = Instant::now();
    while next < expected.len() {
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "timed out waiting for {:?}\nmatched {next}, saw {seen:?}",
            &expected[next..]
        );
        match dev.fetch_events() {
            Ok(events) => {
                for e in events {
                    let item = (e.event_type(), e.code(), e.value());
                    if e.event_type() == EventType::SYNCHRONIZATION || e.event_type() == EventType::MISC {
                        continue;
                    }
                    seen.push(item);
                    if next < expected.len() && item == expected[next] {
                        next += 1;
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(5)),
            Err(e) => panic!("reading events: {e}"),
        }
    }
}

fn key(code: KeyCode, value: i32) -> (EventType, u16, i32) {
    (EventType::KEY, code.0, value)
}

fn keyboard(via: &str) {
    let s = Session::new();
    let data = s.ok(&["plug", "keyboard", "--via", via]);
    assert_eq!(data["via"], via);
    let mut dev = open(&data);
    assert_eq!(dev.name(), Some("agent-hardware Keyboard"));

    s.ok(&["press", "kbd1", "ctrl+shift+t"]);
    use KeyCode as K;
    expect(&mut dev, &[
        key(K::KEY_LEFTCTRL, 1), key(K::KEY_LEFTSHIFT, 1), key(K::KEY_T, 1),
        key(K::KEY_T, 0), key(K::KEY_LEFTSHIFT, 0), key(K::KEY_LEFTCTRL, 0),
    ]);

    s.ok(&["type", "kbd1", "Hi!"]);
    expect(&mut dev, &[
        key(K::KEY_LEFTSHIFT, 1), key(K::KEY_H, 1), key(K::KEY_H, 0), key(K::KEY_LEFTSHIFT, 0),
        key(K::KEY_I, 1), key(K::KEY_I, 0),
        key(K::KEY_LEFTSHIFT, 1), key(K::KEY_1, 1), key(K::KEY_1, 0), key(K::KEY_LEFTSHIFT, 0),
    ]);

    s.ok(&["hold", "kbd1", "alt"]);
    expect(&mut dev, &[key(K::KEY_LEFTALT, 1)]);
    let held = s.ok(&["get", "kbd1"]);
    assert_eq!(held["state"]["held"], serde_json::json!(["alt"]));
    s.ok(&["release", "kbd1"]);
    expect(&mut dev, &[key(K::KEY_LEFTALT, 0)]);

    let err = s.run(&["type", "kbd1", "é"]);
    assert_eq!(err["error"]["code"], "INVALID_ARGS");
    let err = s.run(&["stick", "kbd1", "left", "0", "0"]);
    assert_eq!(err["error"]["code"], "WRONG_KIND");

    s.ok(&["unplug", "kbd1"]);
    assert_eq!(s.ok(&["list"])["devices"], serde_json::json!([]));
}

fn mouse(via: &str) {
    let s = Session::new();
    let data = s.ok(&["plug", "mouse", "--via", via]);
    let mut dev = open(&data);
    let rel = |code: RelativeAxisCode, v: i32| (EventType::RELATIVE, code.0, v);

    s.ok(&["move", "mouse1", "40", "-25"]);
    expect(&mut dev, &[rel(RelativeAxisCode::REL_X, 40), rel(RelativeAxisCode::REL_Y, -25)]);
    s.ok(&["click", "mouse1", "right"]);
    expect(&mut dev, &[key(KeyCode::BTN_RIGHT, 1), key(KeyCode::BTN_RIGHT, 0)]);
    s.ok(&["scroll", "mouse1", "2"]);
    expect(&mut dev, &[rel(RelativeAxisCode::REL_WHEEL, -2)]);
    s.ok(&["scroll", "mouse1", "0", "--dx", "-1"]);
    expect(&mut dev, &[rel(RelativeAxisCode::REL_HWHEEL, -1)]);
}

fn gamepad(via: &str) {
    let s = Session::new();
    let data = s.ok(&["plug", "gamepad", "--via", via]);
    let mut dev = open(&data);
    let abs = |code: AbsoluteAxisCode, v: i32| (EventType::ABSOLUTE, code.0, v);

    s.ok(&["press", "pad1", "a"]);
    expect(&mut dev, &[key(KeyCode::BTN_SOUTH, 1), key(KeyCode::BTN_SOUTH, 0)]);
    s.ok(&["press", "pad1", "x+y"]);
    expect(&mut dev, &[
        key(KeyCode::BTN_WEST, 1), key(KeyCode::BTN_NORTH, 1),
        key(KeyCode::BTN_NORTH, 0), key(KeyCode::BTN_WEST, 0),
    ]);
    s.ok(&["stick", "pad1", "left", "1", "1"]);
    expect(&mut dev, &[abs(AbsoluteAxisCode::ABS_X, 32767), abs(AbsoluteAxisCode::ABS_Y, -32767)]);
    s.ok(&["trigger", "pad1", "rt", "1"]);
    expect(&mut dev, &[abs(AbsoluteAxisCode::ABS_RZ, 1023)]);
    s.ok(&["press", "pad1", "up"]);
    expect(&mut dev, &[abs(AbsoluteAxisCode::ABS_HAT0Y, -1), abs(AbsoluteAxisCode::ABS_HAT0Y, 0)]);
    s.ok(&["release", "pad1"]);
    expect(&mut dev, &[abs(AbsoluteAxisCode::ABS_X, 0), abs(AbsoluteAxisCode::ABS_Y, 0), abs(AbsoluteAxisCode::ABS_RZ, 0)]);
}

#[test]
#[ignore = "needs `sudo agent-hardware setup`"]
fn usb_keyboard() {
    keyboard("usb");
}

#[test]
#[ignore = "needs `sudo agent-hardware setup`"]
fn usb_mouse() {
    mouse("usb");
}

#[test]
#[ignore = "needs `sudo agent-hardware setup`"]
fn usb_gamepad() {
    gamepad("usb");
}

#[test]
#[ignore = "needs `sudo agent-hardware setup`"]
fn uinput_keyboard() {
    keyboard("uinput");
}

#[test]
#[ignore = "needs `sudo agent-hardware setup`"]
fn uinput_mouse() {
    mouse("uinput");
}

#[test]
#[ignore = "needs `sudo agent-hardware setup`"]
fn uinput_gamepad() {
    gamepad("uinput");
}

/// Capture frames from a V4L2 node with ffmpeg, as an application would open the camera.
fn capture(node: &str, args: &[&str]) -> std::process::Output {
    let out = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-f", "v4l2", "-i", node])
        .args(args)
        .output()
        .expect("camera tests need ffmpeg");
    assert!(out.status.success(), "ffmpeg: {}", String::from_utf8_lossy(&out.stderr));
    out
}

/// The RGB of the center pixel of the camera's next frame.
fn center_pixel(node: &str, w: u16, h: u16) -> [u8; 3] {
    let crop = format!("crop=1:1:{}:{}", w / 2, h / 2);
    let out = capture(node, &["-frames:v", "2", "-vf", &crop, "-pix_fmt", "rgb24", "-f", "rawvideo", "-"]);
    let px = &out.stdout[out.stdout.len() - 3..];
    [px[0], px[1], px[2]]
}

fn near(a: [u8; 3], b: [u8; 3]) -> bool {
    a.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= 8)
}

#[test]
#[ignore = "needs `sudo agent-hardware setup` and ffmpeg"]
fn usb_camera() {
    let s = Session::new();
    let data = s.ok(&["plug", "camera", "--size", "320x240", "--fps", "15"]);
    let node = data["os"]["video_nodes"][0].as_str().unwrap_or_else(|| panic!("no video node: {data:#}")).to_string();
    assert_eq!(data["state"]["source"], "bars");
    assert_eq!(data["observed"]["streaming"], false);

    // A pattern, read back through uvcvideo.
    s.ok(&["feed", "cam1", "color:#ff0000"]);
    let px = center_pixel(&node, 320, 240);
    assert!(near(px, [255, 0, 0]), "expected red, got {px:?}");

    // An image file, decoded by ffmpeg and letterboxed to the camera's size.
    let dir = std::env::temp_dir().join(format!("ah-e2e-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let image = dir.join("blue.png");
    let made = Command::new("ffmpeg")
        .args(["-nostdin", "-loglevel", "error", "-y", "-f", "lavfi", "-i", "color=c=0x0000ff:s=64x48", "-frames:v", "1"])
        .arg(&image)
        .status()
        .unwrap();
    assert!(made.success());
    s.ok(&["feed", "cam1", image.to_str().unwrap()]);
    let px = center_pixel(&node, 320, 240);
    assert!(near(px, [0, 0, 255]), "expected blue, got {px:?}");

    // The camera keeps its own frame rate: 15 fps for 2 seconds.
    let out = capture(&node, &["-t", "2", "-f", "framemd5", "-"]);
    let frames = String::from_utf8_lossy(&out.stdout).lines().filter(|l| !l.starts_with('#')).count();
    assert!((27..=33).contains(&frames), "expected ~30 frames in 2 s at 15 fps, got {frames}");
    assert!(s.ok(&["get", "cam1"])["observed"]["frames_sent"].as_u64().unwrap() >= 30);

    let err = s.run(&["feed", "cam1", "/no/such/file.png"]);
    assert_eq!(err["error"]["code"], "INVALID_ARGS");
    let err = s.run(&["press", "cam1", "a"]);
    assert_eq!(err["error"]["code"], "WRONG_KIND");
    let err = s.run(&["plug", "camera", "--via", "uinput"]);
    assert_eq!(err["error"]["code"], "UNSUPPORTED");

    s.ok(&["unplug", "cam1"]);
    let gone = Instant::now();
    while std::path::Path::new(&node).exists() {
        assert!(gone.elapsed() < Duration::from_secs(3), "{node} outlived its camera");
        std::thread::sleep(Duration::from_millis(25));
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// Record exactly `samples` 48 kHz mono samples from an ALSA device through ffmpeg; returns
/// them and how long they took to arrive, first byte to last.
///
/// Counted, not timed with `-t`: ffmpeg's ALSA input stamps packets from the wall clock and
/// smooths the stamps, and under WSL that estimate sometimes runs ahead, ending a `-t`
/// recording early. Its exit can also lag the last sample by a second or more. Neither says
/// anything about the device.
fn record(alsa: &str, samples: usize) -> (Vec<i16>, Duration) {
    use std::io::Read;
    let mut child = Command::new("ffmpeg")
        .args(["-nostdin", "-loglevel", "error", "-f", "alsa", "-channels", "1", "-sample_rate", "48000", "-i", alsa])
        .args(["-f", "s16le", "-"])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("run ffmpeg");
    let mut out = child.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut first = [0u8; 2];
        let read = out.read_exact(&mut first).and_then(|_| {
            let start = Instant::now();
            let mut rest = vec![0u8; samples * 2 - 2];
            out.read_exact(&mut rest).map(|_| (first.iter().chain(&rest).copied().collect::<Vec<u8>>(), start.elapsed()))
        });
        let _ = tx.send(read);
    });
    let got = rx.recv_timeout(Duration::from_secs(samples as u64 / 48_000 + 10));
    let _ = child.kill();
    let _ = child.wait();
    let (bytes, took) = got.expect("recording timed out").unwrap_or_else(|e| panic!("recording {alsa}: {e}"));
    (bytes.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect(), took)
}

fn rising_crossings(samples: &[i16]) -> usize {
    samples.windows(2).filter(|w| w[0] < 0 && w[1] >= 0).count()
}

#[test]
#[ignore = "needs `sudo agent-hardware setup`"]
fn usb_microphone() {
    let s = Session::new();
    let data = s.ok(&["plug", "microphone"]);
    let alsa = data["os"]["alsa_device"].as_str().unwrap_or_else(|| panic!("no ALSA device: {data:#}")).to_string();
    let node = data["os"]["pcm_nodes"][0].as_str().unwrap().to_string();
    assert_eq!(data["state"]["source"], "silence");

    // A tone, recorded through snd-usb-audio: right pitch, right level, in real time.
    s.ok(&["feed", "mic1", "tone:1000"]);
    let (samples, took) = record(&alsa, 96_000);
    assert!(took >= Duration::from_millis(1900), "2 s of audio arrived in {took:?}");
    let steady = &samples[4800..];
    let hz = rising_crossings(steady) as f64 / (steady.len() as f64 / 48_000.0);
    assert!((995.0..=1005.0).contains(&hz), "expected 1 kHz, heard {hz:.1} Hz");
    let peak = steady.iter().copied().max().unwrap();
    assert!((8100..=8200).contains(&peak), "expected a -12 dBFS peak (8192), got {peak}");

    // A clip waits for a listener, plays once, then the microphone is silent.
    let dir = std::env::temp_dir().join(format!("ah-e2e-mic-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let clip = dir.join("half-second.wav");
    let made = Command::new("ffmpeg")
        .args(["-nostdin", "-loglevel", "error", "-y", "-f", "lavfi", "-i", "sine=frequency=440:duration=0.5"])
        .arg(&clip)
        .status()
        .unwrap();
    assert!(made.success());
    let fed = s.ok(&["feed", "mic1", clip.to_str().unwrap()]);
    assert_eq!(fed["observed"]["clip"]["duration_ms"], 500);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(s.ok(&["get", "mic1"])["observed"]["clip"]["played_ms"], 0, "nothing was listening");
    let (samples, _) = record(&alsa, 48_000);
    let (sound, rest) = samples.split_at(24_000);
    assert!(rising_crossings(sound) >= 215, "expected 0.5 s of 440 Hz first");
    assert!(rest[2400..].iter().all(|&v| v == 0), "expected silence after the clip");
    assert_eq!(s.ok(&["get", "mic1"])["observed"]["clip"]["done"], true);

    let err = s.run(&["feed", "mic1", "tone:5"]);
    assert_eq!(err["error"]["code"], "INVALID_ARGS");
    let err = s.run(&["press", "mic1", "a"]);
    assert_eq!(err["error"]["code"], "WRONG_KIND");
    let err = s.run(&["plug", "microphone", "--via", "uinput"]);
    assert_eq!(err["error"]["code"], "UNSUPPORTED");

    s.ok(&["unplug", "mic1"]);
    let gone = Instant::now();
    while std::path::Path::new(&node).exists() {
        assert!(gone.elapsed() < Duration::from_secs(3), "{node} outlived its microphone");
        std::thread::sleep(Duration::from_millis(25));
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// Play a 1 kHz sine of `secs` through ALSA device `alsa` with ffmpeg; how long it took.
/// ffmpeg upmixes its mono sine to stereo at -3 dB, so the peak is 1/8 × 0.707 of full scale.
fn play(alsa: &str, secs: f32) -> Duration {
    let start = Instant::now();
    let status = Command::new("ffmpeg")
        .args(["-nostdin", "-loglevel", "error", "-f", "lavfi", "-i", &format!("sine=frequency=1000:duration={secs}")])
        .args(["-ac", "2", "-ar", "48000", "-sample_fmt", "s16", "-f", "alsa", alsa])
        .status()
        .expect("run ffmpeg");
    assert!(status.success(), "ffmpeg could not play to {alsa}");
    start.elapsed()
}

#[test]
#[ignore = "needs `sudo agent-hardware setup`"]
fn usb_speaker() {
    let s = Session::new();
    let data = s.ok(&["plug", "speaker"]);
    let alsa = data["os"]["alsa_device"].as_str().unwrap_or_else(|| panic!("no ALSA device: {data:#}")).to_string();
    let node = data["os"]["pcm_nodes"][0].as_str().unwrap().to_string();
    assert!(node.ends_with('p'), "{node} is not a playback node");
    assert_eq!(data["state"]["recording"], false);

    // Play a second of tone through snd-usb-audio while recording: it plays in real time,
    // `get` sees it streaming, and the recording holds exactly that tone.
    assert_eq!(s.ok(&["record", "spk1"])["state"]["recording"], true);
    let player = {
        let alsa = alsa.clone();
        std::thread::spawn(move || play(&alsa, 1.0))
    };
    std::thread::sleep(Duration::from_millis(500));
    let live = s.ok(&["get", "spk1"])["observed"].clone();
    assert_eq!(live["streaming"], true, "{live:#}");
    let level = live["level_dbfs"].as_f64().unwrap_or_else(|| panic!("no level while playing: {live:#}"));
    assert!((-22.0..=-20.0).contains(&level), "expected about -21 dBFS, got {level}");
    assert!(live["recording"]["ms"].as_u64().unwrap() > 0);
    let took = player.join().unwrap();
    assert!(took >= Duration::from_millis(950), "1 s of audio played in {took:?}");

    let dir = std::env::temp_dir().join(format!("ah-e2e-spk-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let wav = dir.join("played.wav");
    let err = s.run(&["record", "spk1", "--stop", "--out", "/nonexistent-ah-dir/x.wav"]);
    assert_eq!(err["error"]["code"], "INVALID_ARGS", "a bad path must not end the recording");
    let stopped = s.ok(&["record", "spk1", "--stop", "--out", wav.to_str().unwrap()]);
    let r = &stopped["recording"];
    let ms = r["duration_ms"].as_u64().unwrap();
    assert!((990..=1010).contains(&ms), "expected 1 s recorded, got {ms} ms: {r:#}");
    let peak = r["peak_dbfs"].as_f64().unwrap();
    assert!((-22.0..=-20.0).contains(&peak), "peak {peak}");
    assert_eq!((r["silent"].clone(), r["channels"].clone()), (Value::Bool(false), Value::from(2)));
    assert_eq!(stopped["device"]["state"]["recording"], false);

    // The WAV: a 44-byte PCM header, then left/right pairs of the same 1 kHz tone.
    let bytes = std::fs::read(&wav).unwrap();
    assert_eq!((&bytes[0..4], &bytes[8..16]), (&b"RIFF"[..], &b"WAVEfmt "[..]));
    let samples: Vec<i16> = bytes[44..].chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
    assert!(samples.chunks(2).all(|f| f[0] == f[1]), "left and right differ");
    let left: Vec<i16> = samples.iter().step_by(2).copied().collect();
    let hz = rising_crossings(&left) as f64 / (left.len() as f64 / 48_000.0);
    assert!((995.0..=1005.0).contains(&hz), "expected 1 kHz, recorded {hz:.1} Hz");

    // Nothing plays: an empty, silent recording.
    s.ok(&["record", "spk1"]);
    std::thread::sleep(Duration::from_millis(200));
    let quiet = s.ok(&["record", "spk1", "--stop"]);
    assert_eq!((quiet["recording"]["duration_ms"].clone(), quiet["recording"]["silent"].clone()), (Value::from(0), Value::Bool(true)));
    assert!(quiet.get("saved").is_none());

    assert_eq!(s.run(&["record", "spk1", "--stop"])["error"]["code"], "INVALID_ARGS", "not recording");
    assert_eq!(s.run(&["press", "spk1", "a"])["error"]["code"], "WRONG_KIND");
    assert_eq!(s.run(&["feed", "spk1", "tone"])["error"]["code"], "WRONG_KIND");
    assert_eq!(s.run(&["plug", "speaker", "--via", "uinput"])["error"]["code"], "UNSUPPORTED");
    s.ok(&["plug", "microphone"]);
    assert_eq!(s.run(&["record", "mic1"])["error"]["code"], "WRONG_KIND");

    s.ok(&["unplug", "spk1"]);
    let gone = Instant::now();
    while std::path::Path::new(&node).exists() {
        assert!(gone.elapsed() < Duration::from_secs(3), "{node} outlived its speaker");
        std::thread::sleep(Duration::from_millis(25));
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// A disk's block device, opened read-write once udev has applied the group's permission.
fn open_disk(node: &str) -> std::fs::File {
    let start = Instant::now();
    loop {
        match std::fs::OpenOptions::new().read(true).write(true).open(node) {
            Ok(f) => return f,
            Err(e) if start.elapsed() > Duration::from_secs(3) => {
                panic!("opening {node}: {e} (rerun `sudo agent-hardware setup` for the block device rule)")
            }
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

fn read_fat(fs: &fatfs::FileSystem<&mut std::fs::File>, path: &str) -> Vec<u8> {
    use std::io::Read;
    let mut data = Vec::new();
    fs.root_dir().open_file(path).unwrap_or_else(|e| panic!("{path}: {e}")).read_to_end(&mut data).unwrap();
    data
}

fn write_fat(fs: &fatfs::FileSystem<&mut std::fs::File>, path: &str, data: &[u8]) {
    use std::io::Write;
    let mut f = fs.root_dir().create_file(path).unwrap();
    f.truncate().unwrap();
    f.write_all(data).unwrap();
}

#[test]
#[ignore = "needs `sudo agent-hardware setup`"]
fn usb_storage() {
    let s = Session::new();
    let dir = std::env::temp_dir().join(format!("ah-e2e-disk-{}", std::process::id()));
    let src = dir.join("src");
    std::fs::create_dir_all(src.join("photos")).unwrap();
    std::fs::write(src.join("readme.txt"), b"hello from agent-hardware\n").unwrap();
    let photo: Vec<u8> = (0..300_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
    std::fs::write(src.join("photos").join("Holiday picture.bin"), &photo).unwrap();

    let data = s.ok(&["plug", "storage", "--from", src.to_str().unwrap()]);
    let node = data["os"]["block_nodes"][0].as_str().unwrap_or_else(|| panic!("no block device: {data:#}")).to_string();
    let image = data["os"]["image"].as_str().unwrap().to_string();
    let sys = format!("/sys/block/{}", node.trim_start_matches("/dev/"));
    let attr = |name: &str| std::fs::read_to_string(format!("{sys}/{name}")).unwrap().trim().to_string();
    assert_eq!((attr("size"), attr("removable"), attr("ro")), ("131072".into(), "1".into(), "0".into()), "64 MiB, removable, writable");
    assert_eq!(attr("device/vendor"), "agent-hw");

    // Through the kernel's SCSI disk driver: the files are there, byte for byte...
    let mut disk = open_disk(&node);
    {
        let fs = fatfs::FileSystem::new(&mut disk, fatfs::FsOptions::new()).expect("a FAT filesystem on the disk");
        assert_eq!(fs.volume_label().trim_end(), "AGENT HW");
        assert_eq!(read_fat(&fs, "readme.txt"), b"hello from agent-hardware\n");
        assert!(read_fat(&fs, "photos/Holiday picture.bin") == photo, "the photo came back changed");
        // ...and what the host writes lands on the device's disk.
        fs.root_dir().create_dir("export").unwrap();
        write_fat(&fs, "export/report.csv", b"id,total\n1,42\n");
        fs.unmount().unwrap();
    }
    disk.sync_all().unwrap();
    drop(disk);
    let out = dir.join("out");
    let listing = s.ok(&["files", "disk1", "--out", out.to_str().unwrap()]);
    let entries = listing["entries"].as_array().unwrap();
    assert!(entries.iter().any(|e| e["path"] == "export/report.csv" && e["size"] == 14), "{listing:#}");
    assert_eq!(std::fs::read(out.join("export/report.csv")).unwrap(), b"id,total\n1,42\n");
    assert!(std::fs::read(out.join("photos/Holiday picture.bin")).unwrap() == photo);
    let observed = s.ok(&["get", "disk1"])["observed"].clone();
    assert!(observed["bytes_written"].as_u64().unwrap() > 0 && observed["bytes_read"].as_u64().unwrap() >= 300_000, "{observed:#}");

    // The host's eject (START STOP UNIT) shows up, and the kernel sees no medium.
    let ejected = Command::new("eject").arg(&node).status().expect("run eject");
    assert!(ejected.success(), "eject {node} failed");
    let observed = s.ok(&["get", "disk1"])["observed"].clone();
    assert_eq!((observed["ejected"].clone(), observed["locked"].clone()), (Value::Bool(true), Value::Bool(false)), "{observed:#}");

    // An existing image, served in place: what the host writes is in the file afterwards.
    let img = dir.join("stick.img");
    {
        let mut f = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&img).unwrap();
        f.set_len(8 << 20).unwrap();
        fatfs::format_volume(&mut f, fatfs::FormatVolumeOptions::new()).unwrap();
    }
    let data = s.ok(&["plug", "storage", "--image", img.to_str().unwrap()]);
    assert_eq!(data["state"]["source"], img.to_str().unwrap());
    let node2 = data["os"]["block_nodes"][0].as_str().unwrap().to_string();
    let mut disk = open_disk(&node2);
    {
        let fs = fatfs::FileSystem::new(&mut disk, fatfs::FsOptions::new()).unwrap();
        write_fat(&fs, "saved.txt", b"kept");
        fs.unmount().unwrap();
    }
    disk.sync_all().unwrap();
    drop(disk);
    s.ok(&["unplug", "disk2"]);
    {
        let mut f = std::fs::OpenOptions::new().read(true).write(true).open(&img).unwrap();
        let fs = fatfs::FileSystem::new(&mut f, fatfs::FsOptions::new()).unwrap();
        assert_eq!(read_fat(&fs, "saved.txt"), b"kept");
    }
    assert!(img.exists(), "an --image file is the user's: it stays");

    // Read-only: the kernel sees write protection and will not open it for writing.
    let data = s.ok(&["plug", "storage", "--size", "8M", "--read-only"]);
    let node3 = data["os"]["block_nodes"][0].as_str().unwrap().to_string();
    let ro = format!("/sys/block/{}/ro", node3.trim_start_matches("/dev/"));
    assert_eq!(std::fs::read_to_string(ro).unwrap().trim(), "1");
    assert_eq!(data["state"]["read_only"], true);

    for (args, code) in [
        (vec!["plug", "storage", "--from", "/nonexistent-ah-dir"], "INVALID_ARGS"),
        (vec!["plug", "storage", "--size", "1K"], "INVALID_ARGS"),
        (vec!["plug", "keyboard", "--size", "64M"], "INVALID_ARGS"),
        (vec!["plug", "storage", "--via", "uinput"], "UNSUPPORTED"),
        (vec!["press", "disk1", "a"], "WRONG_KIND"),
        (vec!["files", "disk9"], "UNKNOWN_DEVICE"),
    ] {
        assert_eq!(s.run(&args)["error"]["code"], code, "{args:?}");
    }

    s.ok(&["unplug", "--all"]);
    let gone = Instant::now();
    while std::path::Path::new(&node).exists() || std::path::Path::new(&image).exists() {
        assert!(gone.elapsed() < Duration::from_secs(3), "{node} or {image} outlived its stick");
        std::thread::sleep(Duration::from_millis(25));
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
#[ignore = "needs `sudo agent-hardware setup`"]
fn usb_keyboard_leds_round_trip() {
    let s = Session::new();
    s.ok(&["plug", "keyboard", "--via", "usb"]);
    // The kernel's keyboard handler toggles Caps Lock and sets the LED with an output report.
    s.ok(&["press", "kbd1", "capslock"]);
    let start = Instant::now();
    loop {
        let leds = s.ok(&["get", "kbd1"])["observed"]["leds"]["caps_lock"].clone();
        if leds == true {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(3), "Caps Lock LED never came on");
        std::thread::sleep(Duration::from_millis(25));
    }
    s.ok(&["press", "kbd1", "capslock"]);
}

/// A serial port opened as a program would: raw, at `baud` with even parity, non-blocking.
fn open_tty(node: &str, baud: libc::speed_t) -> std::fs::File {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    let start = Instant::now();
    let file = loop {
        match std::fs::OpenOptions::new().read(true).write(true).custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK).open(node) {
            Ok(f) => break f,
            Err(e) if start.elapsed() > Duration::from_secs(3) => {
                panic!("opening {node}: {e} (rerun `sudo agent-hardware setup` for the serial port rule)")
            }
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    };
    // SAFETY: a valid fd and a termios the calls fill in.
    unsafe {
        let mut t: libc::termios = std::mem::zeroed();
        assert_eq!(libc::tcgetattr(file.as_raw_fd(), &mut t), 0);
        libc::cfmakeraw(&mut t);
        t.c_cflag |= libc::PARENB | libc::CLOCAL | libc::CREAD;
        libc::cfsetispeed(&mut t, baud);
        libc::cfsetospeed(&mut t, baud);
        assert_eq!(libc::tcsetattr(file.as_raw_fd(), libc::TCSANOW, &t), 0);
    }
    file
}

/// Read from the port until `len` bytes have come, or fail.
fn read_tty(tty: &mut std::fs::File, len: usize) -> Vec<u8> {
    use std::io::Read;
    let mut got = Vec::new();
    let start = Instant::now();
    let mut buf = [0u8; 4096];
    while got.len() < len {
        assert!(start.elapsed() < Duration::from_secs(5), "only {} of {len} bytes arrived: {:?}", got.len(), String::from_utf8_lossy(&got));
        match tty.read(&mut buf) {
            Ok(n) => got.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(5)),
            Err(e) => panic!("reading the port: {e}"),
        }
    }
    got
}

fn write_tty(tty: &mut std::fs::File, data: &[u8]) {
    use std::io::Write;
    let mut at = 0;
    let start = Instant::now();
    while at < data.len() {
        assert!(start.elapsed() < Duration::from_secs(5), "the port took only {at} of {} bytes", data.len());
        match tty.write(&data[at..]) {
            Ok(n) => at += n,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(5)),
            Err(e) => panic!("writing the port: {e}"),
        }
    }
}

/// Poll `get` until `check` passes on the device's `observed`, or fail.
fn wait_observed(s: &Session, id: &str, what: &str, check: impl Fn(&Value) -> bool) -> Value {
    let start = Instant::now();
    loop {
        let observed = s.ok(&["get", id])["observed"].clone();
        if check(&observed) {
            return observed;
        }
        assert!(start.elapsed() < Duration::from_secs(3), "never saw {what}: {observed:#}");
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
#[ignore = "needs `sudo agent-hardware setup`"]
fn usb_serial() {
    let s = Session::new();
    let data = s.ok(&["plug", "serial"]);
    assert_eq!(data["kind"], "serial");
    assert_eq!(data["observed"]["open"], false);
    let node = data["os"]["tty_nodes"][0].as_str().unwrap_or_else(|| panic!("no tty node: {data:#}")).to_string();
    assert!(node.starts_with("/dev/ttyACM"), "{node}");

    // A program opens the port: cdc_acm sends its line settings and raises DTR and RTS.
    let mut tty = open_tty(&node, libc::B115200);
    let o = wait_observed(&s, "serial1", "the port open at 115200 8E1", |o| o["open"] == true && o["line"] == "115200 8E1");
    assert_eq!(o["rts"], true);

    // Host to agent, matched by a regex with a group.
    write_tty(&mut tty, b"boot\r\nAT+GMR\r\n");
    let m = s.ok(&["expect", "serial1", r"AT\+(\w+)\r\n", "--regex", "--timeout-ms", "3000"]);
    assert_eq!(m["groups"][0], "GMR");
    assert_eq!(m["before"]["text"], "boot\r\n");
    assert_eq!(m["remaining"], 0);

    // Agent to host: text with escapes, then binary as hex.
    assert_eq!(s.ok(&["send", "serial1", r"v1.2.3\r\nOK\r\n"])["sent"], 12);
    assert_eq!(read_tty(&mut tty, 12), b"v1.2.3\r\nOK\r\n");
    s.ok(&["send", "serial1", "00 ff 7f 80 0d", "--hex"]);
    assert_eq!(read_tty(&mut tty, 5), [0x00, 0xff, 0x7f, 0x80, 0x0d]);

    // Bulk both ways, byte for byte: 200 KB from the host, 64 KB from the agent.
    let up: Vec<u8> = (0..200_000u32).map(|i| b'a' + (i * 7 % 26) as u8).collect();
    write_tty(&mut tty, &up);
    let mut got = Vec::new();
    while got.len() < up.len() {
        let r = s.ok(&["read", "serial1", "--wait-ms", "2000"]);
        assert!(r["bytes"].as_u64().unwrap() > 0, "the host's data stopped at {} bytes", got.len());
        got.extend_from_slice(r["text"].as_str().unwrap().as_bytes());
    }
    assert!(got == up, "the host's 200 KB arrived changed");
    let down: String = (0..65_536u32).map(|i| (b'A' + (i * 11 % 26) as u8) as char).collect();
    s.ok(&["send", "serial1", &down]);
    assert!(read_tty(&mut tty, down.len()) == down.as_bytes(), "the agent's 64 KB arrived changed");

    // A break from the host.
    {
        use std::os::fd::AsRawFd;
        // SAFETY: a valid fd.
        assert_eq!(unsafe { libc::tcsendbreak(tty.as_raw_fd(), 0) }, 0);
    }
    wait_observed(&s, "serial1", "the break", |o| o["breaks"].as_u64() >= Some(1));

    // A wait that runs out reports what did come, and consumes none of it.
    write_tty(&mut tty, b"partial");
    let e = s.run(&["expect", "serial1", "never", "--timeout-ms", "300"]);
    assert_eq!(e["error"]["code"], "TIMEOUT", "{e:#}");
    assert_eq!(e["error"]["details"]["unread"]["text"], "partial");
    assert_eq!(s.ok(&["read", "serial1"])["text"], "partial");
    assert_eq!(s.ok(&["read", "serial1"])["bytes"], 0);

    // The program closes the port: DTR drops.
    drop(tty);
    let o = wait_observed(&s, "serial1", "the port closed", |o| o["open"] == false);
    assert_eq!(o["received"].as_u64(), Some(14 + 200_000 + 7));
    assert_eq!(o["delivered"].as_u64(), Some(12 + 5 + 65_536));

    for (args, code) in [
        (vec!["send", "serial1", r"\q"], "INVALID_ARGS"),
        (vec!["send", "serial1", "zz", "--hex"], "INVALID_ARGS"),
        (vec!["expect", "serial1", "(", "--regex"], "INVALID_ARGS"),
        (vec!["press", "serial1", "a"], "WRONG_KIND"),
        (vec!["files", "serial1"], "WRONG_KIND"),
        (vec!["plug", "serial", "--via", "uinput"], "UNSUPPORTED"),
        (vec!["send", "serial9", "x"], "UNKNOWN_DEVICE"),
    ] {
        assert_eq!(s.run(&args)["error"]["code"], code, "{args:?}");
    }

    s.ok(&["unplug", "serial1"]);
    let gone = Instant::now();
    while std::path::Path::new(&node).exists() {
        assert!(gone.elapsed() < Duration::from_secs(3), "{node} outlived its port");
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// The guest image for the VM test: `AGENT_HARDWARE_TEST_IMAGE`, or the Ubuntu minimal cloud
/// image in agent-hardware's cache.
fn test_image() -> Option<String> {
    let path = std::env::var("AGENT_HARDWARE_TEST_IMAGE").ok().unwrap_or_else(|| {
        format!("{}/.cache/agent-hardware/images/noble-minimal.img", std::env::var("HOME").unwrap_or_default())
    });
    std::path::Path::new(&path).is_file().then_some(path)
}

/// Run a shell command in the guest (as root: the guest agent runs as root); returns stdout,
/// failing on a non-zero exit.
fn guest(s: &Session, script: &str) -> String {
    let r = s.ok(&["vm", "exec", "vm1", "--timeout-ms", "60000", "--", "sh", "-c", script]);
    assert_eq!(r["exit_code"], 0, "guest `{script}` failed: {r:#}");
    r["stdout"].as_str().unwrap().to_string()
}

/// Run `script` in the guest until it prints something (a driver binding takes a moment);
/// returns that, trimmed.
fn poll_guest(s: &Session, what: &str, script: &str) -> String {
    let start = Instant::now();
    loop {
        let out = guest(s, &format!("{script}; true"));
        if !out.trim().is_empty() {
            return out.trim().to_string();
        }
        assert!(start.elapsed() < Duration::from_secs(10), "the guest never showed {what}");
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// A guest script printing the number of the ALSA card with this USB vendor:product id.
fn card(usbid: &str) -> String {
    format!("for c in /proc/asound/card[0-9]*; do [ \"$(cat $c/usbid 2>/dev/null)\" = {usbid} ] && echo ${{c#/proc/asound/card}}; done")
}

#[test]
#[ignore = "needs `sudo agent-hardware setup`, QEMU and a cloud image (see test_image)"]
fn vm_guest_devices() {
    let Some(image) = test_image() else {
        panic!("no guest image: download the Ubuntu minimal cloud image to ~/.cache/agent-hardware/images/noble-minimal.img or set AGENT_HARDWARE_TEST_IMAGE")
    };
    let s = Session::new();
    let vm = s.ok(&["vm", "start", &image, "--name", "vm1", "--cpus", "4"]);
    assert_eq!(vm["running"], true);
    assert_eq!(vm["persist"], false);

    // Devices plugged while the guest boots are enumerated when its USB stack comes up.
    let dir = std::env::temp_dir().join(format!("ah-e2e-vm-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("src").join("hello.txt"), b"from the host\n").unwrap();
    let kbd = s.ok(&["plug", "keyboard", "--vm", "vm1"]);
    assert_eq!((kbd["via"].as_str(), kbd["vm"].as_str()), (Some("vm"), Some("vm1")));
    s.ok(&["plug", "storage", "--vm", "vm1", "--from", dir.join("src").to_str().unwrap()]);
    s.ok(&["plug", "serial", "--vm", "vm1"]);
    // Small and slow: the camera's isochronous stream crosses QEMU's xHCI emulation.
    s.ok(&["plug", "camera", "--vm", "vm1", "--size", "320x240", "--fps", "15"]);
    s.ok(&["plug", "microphone", "--vm", "vm1"]);
    s.ok(&["plug", "speaker", "--vm", "vm1"]);

    // First boot installs the guest agent (cloud-init), which takes a few minutes.
    let waited = s.run(&["vm", "wait", "vm1", "--timeout-ms", "900000"]);
    assert_eq!(waited["ok"], true, "the guest never came up: {waited:#}");

    // The guest's own USB stack sees all six, from the same ids as on the host.
    let lsusb = guest(&s, "lsusb");
    for pid in ["1209:0001", "1209:0004", "1209:0005", "1209:0006", "1209:0007", "1209:0008"] {
        assert!(lsusb.contains(pid), "{pid} missing from the guest's lsusb:\n{lsusb}");
    }

    // Keyboard: the guest kernel's input layer gets the keys.
    let node = guest(&s, "grep -l 'agent-hardware Keyboard' /sys/class/input/event*/device/name | head -1 | cut -d/ -f5");
    let node = node.trim().to_string();
    assert!(node.starts_with("event"), "no keyboard event node in the guest: {node:?}");
    // A reader in the guest prints each key event (struct input_event, 24 bytes on x86-64).
    guest(&s, &format!(
        "cat > /tmp/keys.py <<'PY'
import struct
f = open('/dev/input/{node}', 'rb')
while True:
    _, _, kind, code, value = struct.unpack('llHHi', f.read(24))
    if kind == 1:
        print(code, value, flush=True)
PY
timeout 10 python3 /tmp/keys.py > /tmp/keys 2>&1 &"
    ));
    std::thread::sleep(Duration::from_millis(500));
    s.ok(&["press", "kbd1", "shift+a"]);
    let start = Instant::now();
    loop {
        let keys = guest(&s, "cat /tmp/keys");
        if keys.contains("30 0") {
            // KEY_LEFTSHIFT is 42 and KEY_A 30 (input-event-codes.h): press, press, release, release.
            assert_eq!(keys.lines().collect::<Vec<_>>(), vec!["42 1", "30 1", "30 0", "42 0"], "{keys}");
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "the guest got no keys: {keys:?}");
        std::thread::sleep(Duration::from_millis(200));
    }

    // Storage: the guest mounts the stick, reads the host's file and leaves one of its own.
    let out = guest(&s, "set -e; d=$(ls /dev/disk/by-id/usb-agent-hw_Storage_* | head -1); mkdir -p /mnt/stick; \
        mount $d /mnt/stick; cat /mnt/stick/hello.txt; echo 'from the guest' > /mnt/stick/reply.txt; umount /mnt/stick");
    assert_eq!(out, "from the host\n");
    let listing = s.ok(&["files", "disk1"]);
    let names: Vec<_> = listing["entries"].as_array().unwrap().iter().map(|e| e["path"].as_str().unwrap().to_string()).collect();
    assert!(names.iter().any(|n| n == "reply.txt"), "the guest's file is not on the disk: {names:?}");

    // Ubuntu's minimal images leave most USB class drivers (cdc_acm, uvcvideo, snd-usb-audio)
    // to linux-modules-extra; loading a driver binds it to the device already plugged. The
    // guest also needs programs that open a camera and a sound card: v4l-utils, alsa-utils.
    let r = s.ok(&["vm", "exec", "vm1", "--timeout-ms", "900000", "--", "sh", "-c",
        "{ modprobe -a cdc_acm uvcvideo snd-usb-audio && command -v v4l2-ctl && command -v arecord; } >/dev/null 2>&1 || \
         { DEBIAN_FRONTEND=noninteractive apt-get install -y -q linux-modules-extra-$(uname -r) v4l-utils alsa-utils >/dev/null \
           && modprobe -a cdc_acm uvcvideo snd-usb-audio; }"]);
    assert_eq!(r["exit_code"], 0, "no USB class drivers in the guest: {r:#}");

    // Serial: a conversation with a program in the guest.
    guest(&s, "for i in $(seq 50); do [ -c /dev/ttyACM0 ] && exit 0; sleep 0.1; done; exit 1");
    guest(&s,"stty -F /dev/ttyACM0 115200 raw -echo; printf 'AT\r\n' > /dev/ttyACM0");
    s.ok(&["expect", "serial1", r"AT\r\n", "--timeout-ms", "5000"]);
    s.ok(&["send", "serial1", r"OK\r\n"]);
    assert_eq!(guest(&s, "timeout 5 head -c 4 /dev/ttyACM0"), "OK\r\n");
    assert_eq!(s.ok(&["get", "serial1"])["observed"]["line"], "115200 8N1");

    // Camera: uvcvideo streams it in the guest, at the camera's own rate, in the fed color.
    // It makes two nodes, capture (index 0) and metadata; found by the USB device above them.
    let dev = poll_guest(&s, "the camera's video node",
        "for d in /sys/class/video4linux/video*; do [ \"$(cat $d/device/../idVendor):$(cat $d/device/../idProduct):$(cat $d/index)\" = 1209:0004:0 ] \
         && echo /dev/${d##*/}; done");
    s.ok(&["feed", "cam1", "color:#ff0000"]);
    let cam = guest(&s, &r#"set -e; a=$(date +%s.%N)
v4l2-ctl -d DEV --set-fmt-video=width=320,height=240,pixelformat=YUYV --stream-mmap --stream-count=30 --stream-to=/tmp/cam.raw
b=$(date +%s.%N)
python3 - $a $b <<'PY'
import sys
data = open('/tmp/cam.raw', 'rb').read()
size = 320 * 240 * 2
center = data[-size:][(120 * 320 + 160) * 2:]
print(len(data) // size, len(data) % size, center[0], center[1], center[3], float(sys.argv[2]) - float(sys.argv[1]))
PY"#.replace("DEV", &dev));
    let f: Vec<f64> = cam.split_whitespace().map(|v| v.parse().unwrap()).collect();
    assert_eq!((f[0], f[1]), (30.0, 0.0), "expected 30 whole 320x240 frames: {cam}");
    // Red in BT.601 studio range is Y 82, U 90, V 240.
    for (got, want) in [(f[2], 82.0), (f[3], 90.0), (f[4], 240.0)] {
        assert!((got - want).abs() <= 8.0, "expected red (Y 82 U 90 V 240), got {cam}");
    }
    assert!(f[5] >= 1.7, "30 frames at 15 fps came in {}s", f[5]);
    assert!(s.ok(&["get", "cam1"])["observed"]["frames_sent"].as_u64().unwrap() >= 30);

    // Microphone and speaker: snd-usb-audio makes each a sound card. The guest's mixer sets
    // their volume through the feature unit; at full volume they pass audio unchanged.
    let mic = poll_guest(&s, "the microphone's sound card", &card("1209:0005"));
    let spk = poll_guest(&s, "the speaker's sound card", &card("1209:0006"));
    for c in [&mic, &spk] {
        guest(&s, &format!("amixer -c {c} scontrols | sed \"s/^[^']*'\\([^']*\\)'.*/\\1/\" | while read -r n; do \
            amixer -q -c {c} sset \"$n\" 100% unmute 2>/dev/null; amixer -q -c {c} sset \"$n\" cap 2>/dev/null; done; true"));
    }
    for id in ["mic1", "spk1"] {
        wait_observed(&s, id, "full volume, unmuted", |o| o["volume_db"].as_f64() == Some(0.0) && o["muted"] == false);
    }

    // A 1 kHz tone at -12 dBFS (peak 8192), recorded in the guest: two seconds of it.
    s.ok(&["feed", "mic1", "tone:1000"]);
    let heard = guest(&s, &r#"set -e; a=$(date +%s.%N)
arecord -q -D hw:CARD,0 -f S16_LE -r 48000 -c 1 -t raw -s 96000 /tmp/mic.raw
b=$(date +%s.%N)
python3 - $a $b <<'PY'
import array, sys
s = array.array('h', open('/tmp/mic.raw', 'rb').read())[4800:]
crossings = sum(1 for x, y in zip(s, s[1:]) if x < 0 <= y)
print(len(s) + 4800, crossings / (len(s) / 48000), max(s), float(sys.argv[2]) - float(sys.argv[1]))
PY"#.replace("CARD", &mic));
    let m: Vec<f64> = heard.split_whitespace().map(|v| v.parse().unwrap()).collect();
    assert_eq!(m[0], 96_000.0, "{heard}");
    assert!((995.0..=1005.0).contains(&m[1]), "expected 1 kHz, the guest heard {heard}");
    assert!((8100.0..=8200.0).contains(&m[2]), "expected a peak of 8192, the guest heard {heard}");
    assert!(m[3] >= 1.9, "2 s of audio arrived in {}s", m[3]);

    // The guest plays one second of 1 kHz at -18 dBFS (peak 4096) to the speaker.
    s.ok(&["record", "spk1"]);
    guest(&s, &r#"set -e
python3 - <<'PY'
import array, math
frames = (round(4096 * math.sin(2 * math.pi * 1000 * i / 48000)) for i in range(48000))
open('/tmp/tone.raw', 'wb').write(array.array('h', (v for f in frames for v in (f, f))).tobytes())
PY
aplay -q -D hw:CARD,0 -f S16_LE -r 48000 -c 2 -t raw /tmp/tone.raw"#.replace("CARD", &spk));
    let r = s.ok(&["record", "spk1", "--stop"])["recording"].clone();
    let ms = r["duration_ms"].as_u64().unwrap();
    // The second of tone, then 120 ms of zeros: when playback ends, snd-usb-audio's queued
    // URBs are already silence, and QEMU's xHCI sends them where vhci-hcd's unlink drops them.
    assert!((990..=1150).contains(&ms), "expected 1 s and a little silence recorded, got {ms} ms: {r:#}");
    let peak = r["peak_dbfs"].as_f64().unwrap();
    assert!((-18.5..=-17.5).contains(&peak), "expected a -18 dBFS peak: {r:#}");
    assert_eq!(r["silent"], false);

    // The screen, as a PNG.
    let png = dir.join("screen.png");
    s.ok(&["vm", "screenshot", "vm1", "--out", png.to_str().unwrap()]);
    assert_eq!(&std::fs::read(&png).unwrap()[..8], b"\x89PNG\r\n\x1a\n");

    // Unplugging takes the device out of the guest.
    s.ok(&["unplug", "kbd1"]);
    let start = Instant::now();
    while guest(&s, "lsusb").contains("1209:0001") {
        assert!(start.elapsed() < Duration::from_secs(5), "the keyboard stayed in the guest");
        std::thread::sleep(Duration::from_millis(200));
    }

    for (args, code) in [
        (vec!["plug", "mouse", "--vm", "nope"], "UNKNOWN_VM"),
        (vec!["vm", "exec", "nope", "--", "true"], "UNKNOWN_VM"),
        (vec!["plug", "mouse", "--via", "vm"], "INVALID_ARGS"),
        (vec!["plug", "mouse", "--vm", "vm1", "--via", "uinput"], "INVALID_ARGS"),
        (vec!["vm", "start", "/nonexistent-ah.img"], "INVALID_ARGS"),
        (vec!["vm", "start", &image, "--name", "vm1"], "INVALID_ARGS"),
    ] {
        assert_eq!(s.run(&args)["error"]["code"], code, "{args:?}");
    }

    // Stopping the VM unplugs what was in it.
    let pid = vm["pid"].as_u64().unwrap();
    assert_eq!(s.ok(&["vm", "stop", "vm1"])["stopped"], serde_json::json!(["vm1"]));
    assert_eq!(s.ok(&["list"])["devices"], serde_json::json!([]));
    assert!(!std::path::Path::new(&format!("/proc/{pid}")).exists(), "QEMU outlived vm stop");
    let _ = std::fs::remove_dir_all(dir);
}
