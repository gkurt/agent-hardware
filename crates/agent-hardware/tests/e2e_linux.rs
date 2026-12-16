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
        Session(format!(
            "e2e-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ))
    }

    fn run(&self, args: &[&str]) -> Value {
        let out = Command::new(env!("CARGO_BIN_EXE_agent-hardware"))
            .args(["--session", &self.0])
            .args(args)
            .output()
            .expect("run agent-hardware");
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "{args:?}: not an envelope ({e}): {}",
                String::from_utf8_lossy(&out.stdout)
            )
        })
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
                let _ = std::fs::remove_file(
                    std::path::Path::new(&dir)
                        .join("agent-hardware")
                        .join(format!("{}.log", self.0)),
                );
            }
        }
    }
}

/// A device's event node, opened once udev has applied the group's read permission.
fn open(data: &Value) -> evdev::Device {
    let path = data["os"]["event_nodes"][0]
        .as_str()
        .unwrap_or_else(|| panic!("no event node: {data:#}"))
        .to_string();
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
                    if e.event_type() == EventType::SYNCHRONIZATION
                        || e.event_type() == EventType::MISC
                    {
                        continue;
                    }
                    seen.push(item);
                    if next < expected.len() && item == expected[next] {
                        next += 1;
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(5))
            }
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
    expect(
        &mut dev,
        &[
            key(K::KEY_LEFTCTRL, 1),
            key(K::KEY_LEFTSHIFT, 1),
            key(K::KEY_T, 1),
            key(K::KEY_T, 0),
            key(K::KEY_LEFTSHIFT, 0),
            key(K::KEY_LEFTCTRL, 0),
        ],
    );

    s.ok(&["type", "kbd1", "Hi!"]);
    expect(
        &mut dev,
        &[
            key(K::KEY_LEFTSHIFT, 1),
            key(K::KEY_H, 1),
            key(K::KEY_H, 0),
            key(K::KEY_LEFTSHIFT, 0),
            key(K::KEY_I, 1),
            key(K::KEY_I, 0),
            key(K::KEY_LEFTSHIFT, 1),
            key(K::KEY_1, 1),
            key(K::KEY_1, 0),
            key(K::KEY_LEFTSHIFT, 0),
        ],
    );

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
    expect(
        &mut dev,
        &[
            rel(RelativeAxisCode::REL_X, 40),
            rel(RelativeAxisCode::REL_Y, -25),
        ],
    );
    s.ok(&["click", "mouse1", "right"]);
    expect(
        &mut dev,
        &[key(KeyCode::BTN_RIGHT, 1), key(KeyCode::BTN_RIGHT, 0)],
    );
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
    expect(
        &mut dev,
        &[key(KeyCode::BTN_SOUTH, 1), key(KeyCode::BTN_SOUTH, 0)],
    );
    s.ok(&["press", "pad1", "x+y"]);
    expect(
        &mut dev,
        &[
            key(KeyCode::BTN_WEST, 1),
            key(KeyCode::BTN_NORTH, 1),
            key(KeyCode::BTN_NORTH, 0),
            key(KeyCode::BTN_WEST, 0),
        ],
    );
    s.ok(&["stick", "pad1", "left", "1", "1"]);
    expect(
        &mut dev,
        &[
            abs(AbsoluteAxisCode::ABS_X, 32767),
            abs(AbsoluteAxisCode::ABS_Y, -32767),
        ],
    );
    s.ok(&["trigger", "pad1", "rt", "1"]);
    expect(&mut dev, &[abs(AbsoluteAxisCode::ABS_RZ, 1023)]);
    s.ok(&["press", "pad1", "up"]);
    expect(
        &mut dev,
        &[
            abs(AbsoluteAxisCode::ABS_HAT0Y, -1),
            abs(AbsoluteAxisCode::ABS_HAT0Y, 0),
        ],
    );
    s.ok(&["release", "pad1"]);
    expect(
        &mut dev,
        &[
            abs(AbsoluteAxisCode::ABS_X, 0),
            abs(AbsoluteAxisCode::ABS_Y, 0),
            abs(AbsoluteAxisCode::ABS_RZ, 0),
        ],
    );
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
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "v4l2",
            "-i",
            node,
        ])
        .args(args)
        .output()
        .expect("camera tests need ffmpeg");
    assert!(
        out.status.success(),
        "ffmpeg: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

/// The RGB of the center pixel of the camera's next frame.
fn center_pixel(node: &str, w: u16, h: u16) -> [u8; 3] {
    let crop = format!("crop=1:1:{}:{}", w / 2, h / 2);
    let out = capture(
        node,
        &[
            "-frames:v",
            "2",
            "-vf",
            &crop,
            "-pix_fmt",
            "rgb24",
            "-f",
            "rawvideo",
            "-",
        ],
    );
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
    let node = data["os"]["video_nodes"][0]
        .as_str()
        .unwrap_or_else(|| panic!("no video node: {data:#}"))
        .to_string();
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
        .args([
            "-nostdin",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "color=c=0x0000ff:s=64x48",
            "-frames:v",
            "1",
        ])
        .arg(&image)
        .status()
        .unwrap();
    assert!(made.success());
    s.ok(&["feed", "cam1", image.to_str().unwrap()]);
    let px = center_pixel(&node, 320, 240);
    assert!(near(px, [0, 0, 255]), "expected blue, got {px:?}");

    // The camera keeps its own frame rate: 15 fps for 2 seconds.
    let out = capture(&node, &["-t", "2", "-f", "framemd5", "-"]);
    let frames = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.starts_with('#'))
        .count();
    assert!(
        (27..=33).contains(&frames),
        "expected ~30 frames in 2 s at 15 fps, got {frames}"
    );
    assert!(
        s.ok(&["get", "cam1"])["observed"]["frames_sent"]
            .as_u64()
            .unwrap()
            >= 30
    );

    let err = s.run(&["feed", "cam1", "/no/such/file.png"]);
    assert_eq!(err["error"]["code"], "INVALID_ARGS");
    let err = s.run(&["press", "cam1", "a"]);
    assert_eq!(err["error"]["code"], "WRONG_KIND");
    let err = s.run(&["plug", "camera", "--via", "uinput"]);
    assert_eq!(err["error"]["code"], "UNSUPPORTED");

    s.ok(&["unplug", "cam1"]);
    let gone = Instant::now();
    while std::path::Path::new(&node).exists() {
        assert!(
            gone.elapsed() < Duration::from_secs(3),
            "{node} outlived its camera"
        );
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
        .args([
            "-nostdin",
            "-loglevel",
            "error",
            "-f",
            "alsa",
            "-channels",
            "1",
            "-sample_rate",
            "48000",
            "-i",
            alsa,
        ])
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
            out.read_exact(&mut rest).map(|_| {
                (
                    first.iter().chain(&rest).copied().collect::<Vec<u8>>(),
                    start.elapsed(),
                )
            })
        });
        let _ = tx.send(read);
    });
    let got = rx.recv_timeout(Duration::from_secs(samples as u64 / 48_000 + 10));
    let _ = child.kill();
    let _ = child.wait();
    let (bytes, took) = got
        .expect("recording timed out")
        .unwrap_or_else(|e| panic!("recording {alsa}: {e}"));
    (
        bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| i16::from_le_bytes(*b))
            .collect(),
        took,
    )
}

fn rising_crossings(samples: &[i16]) -> usize {
    samples.windows(2).filter(|w| w[0] < 0 && w[1] >= 0).count()
}

#[test]
#[ignore = "needs `sudo agent-hardware setup`"]
fn usb_microphone() {
    let s = Session::new();
    let data = s.ok(&["plug", "microphone"]);
    let alsa = data["os"]["alsa_device"]
        .as_str()
        .unwrap_or_else(|| panic!("no ALSA device: {data:#}"))
        .to_string();
    let node = data["os"]["pcm_nodes"][0].as_str().unwrap().to_string();
    assert_eq!(data["state"]["source"], "silence");

    // A tone, recorded through snd-usb-audio: right pitch, right level, in real time.
    s.ok(&["feed", "mic1", "tone:1000"]);
    let (samples, took) = record(&alsa, 96_000);
    assert!(
        took >= Duration::from_millis(1900),
        "2 s of audio arrived in {took:?}"
    );
    let steady = &samples[4800..];
    let hz = rising_crossings(steady) as f64 / (steady.len() as f64 / 48_000.0);
    assert!(
        (995.0..=1005.0).contains(&hz),
        "expected 1 kHz, heard {hz:.1} Hz"
    );
    let peak = steady.iter().copied().max().unwrap();
    assert!(
        (8100..=8200).contains(&peak),
        "expected a -12 dBFS peak (8192), got {peak}"
    );

    // A clip waits for a listener, plays once, then the microphone is silent.
    let dir = std::env::temp_dir().join(format!("ah-e2e-mic-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let clip = dir.join("half-second.wav");
    let made = Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=0.5",
        ])
        .arg(&clip)
        .status()
        .unwrap();
    assert!(made.success());
    let fed = s.ok(&["feed", "mic1", clip.to_str().unwrap()]);
    assert_eq!(fed["observed"]["clip"]["duration_ms"], 500);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        s.ok(&["get", "mic1"])["observed"]["clip"]["played_ms"],
        0,
        "nothing was listening"
    );
    let (samples, _) = record(&alsa, 48_000);
    let (sound, rest) = samples.split_at(24_000);
    assert!(
        rising_crossings(sound) >= 215,
        "expected 0.5 s of 440 Hz first"
    );
    assert!(
        rest[2400..].iter().all(|&v| v == 0),
        "expected silence after the clip"
    );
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
        assert!(
            gone.elapsed() < Duration::from_secs(3),
            "{node} outlived its microphone"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// Play a 1 kHz sine of `secs` through ALSA device `alsa` with ffmpeg; how long it took.
/// ffmpeg upmixes its mono sine to stereo at -3 dB, so the peak is 1/8 × 0.707 of full scale.
fn play(alsa: &str, secs: f32) -> Duration {
    let start = Instant::now();
    let status = Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            &format!("sine=frequency=1000:duration={secs}"),
        ])
        .args([
            "-ac",
            "2",
            "-ar",
            "48000",
            "-sample_fmt",
            "s16",
            "-f",
            "alsa",
            alsa,
        ])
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
    let alsa = data["os"]["alsa_device"]
        .as_str()
        .unwrap_or_else(|| panic!("no ALSA device: {data:#}"))
        .to_string();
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
    let level = live["level_dbfs"]
        .as_f64()
        .unwrap_or_else(|| panic!("no level while playing: {live:#}"));
    assert!(
        (-22.0..=-20.0).contains(&level),
        "expected about -21 dBFS, got {level}"
    );
    assert!(live["recording"]["ms"].as_u64().unwrap() > 0);
    let took = player.join().unwrap();
    assert!(
        took >= Duration::from_millis(950),
        "1 s of audio played in {took:?}"
    );

    let dir = std::env::temp_dir().join(format!("ah-e2e-spk-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let wav = dir.join("played.wav");
    let err = s.run(&[
        "record",
        "spk1",
        "--stop",
        "--out",
        "/nonexistent-ah-dir/x.wav",
    ]);
    assert_eq!(
        err["error"]["code"], "INVALID_ARGS",
        "a bad path must not end the recording"
    );
    let stopped = s.ok(&["record", "spk1", "--stop", "--out", wav.to_str().unwrap()]);
    let r = &stopped["recording"];
    let ms = r["duration_ms"].as_u64().unwrap();
    assert!(
        (990..=1010).contains(&ms),
        "expected 1 s recorded, got {ms} ms: {r:#}"
    );
    let peak = r["peak_dbfs"].as_f64().unwrap();
    assert!((-22.0..=-20.0).contains(&peak), "peak {peak}");
    assert_eq!(
        (r["silent"].clone(), r["channels"].clone()),
        (Value::Bool(false), Value::from(2))
    );
    assert_eq!(stopped["device"]["state"]["recording"], false);

    // The WAV: a 44-byte PCM header, then left/right pairs of the same 1 kHz tone.
    let bytes = std::fs::read(&wav).unwrap();
    assert_eq!(
        (&bytes[0..4], &bytes[8..16]),
        (&b"RIFF"[..], &b"WAVEfmt "[..])
    );
    let samples: Vec<i16> = bytes[44..]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| i16::from_le_bytes(*b))
        .collect();
    assert!(
        samples.chunks(2).all(|f| f[0] == f[1]),
        "left and right differ"
    );
    let left: Vec<i16> = samples.iter().step_by(2).copied().collect();
    let hz = rising_crossings(&left) as f64 / (left.len() as f64 / 48_000.0);
    assert!(
        (995.0..=1005.0).contains(&hz),
        "expected 1 kHz, recorded {hz:.1} Hz"
    );

    // Nothing plays: an empty, silent recording.
    s.ok(&["record", "spk1"]);
    std::thread::sleep(Duration::from_millis(200));
    let quiet = s.ok(&["record", "spk1", "--stop"]);
    assert_eq!(
        (
            quiet["recording"]["duration_ms"].clone(),
            quiet["recording"]["silent"].clone()
        ),
        (Value::from(0), Value::Bool(true))
    );
    assert!(quiet.get("saved").is_none());

    assert_eq!(
        s.run(&["record", "spk1", "--stop"])["error"]["code"],
        "INVALID_ARGS",
        "not recording"
    );
    assert_eq!(
        s.run(&["press", "spk1", "a"])["error"]["code"],
        "WRONG_KIND"
    );
    assert_eq!(
        s.run(&["feed", "spk1", "tone"])["error"]["code"],
        "WRONG_KIND"
    );
    assert_eq!(
        s.run(&["plug", "speaker", "--via", "uinput"])["error"]["code"],
        "UNSUPPORTED"
    );
    s.ok(&["plug", "microphone"]);
    assert_eq!(s.run(&["record", "mic1"])["error"]["code"], "WRONG_KIND");

    s.ok(&["unplug", "spk1"]);
    let gone = Instant::now();
    while std::path::Path::new(&node).exists() {
        assert!(
            gone.elapsed() < Duration::from_secs(3),
            "{node} outlived its speaker"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// A disk's block device, opened read-write once udev has applied the group's permission.
fn open_disk(node: &str) -> std::fs::File {
    let start = Instant::now();
    loop {
        match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(node)
        {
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
    fs.root_dir()
        .open_file(path)
        .unwrap_or_else(|e| panic!("{path}: {e}"))
        .read_to_end(&mut data)
        .unwrap();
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
    let photo: Vec<u8> = (0..300_000u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
        .collect();
    std::fs::write(src.join("photos").join("Holiday picture.bin"), &photo).unwrap();

    let data = s.ok(&["plug", "storage", "--from", src.to_str().unwrap()]);
    let node = data["os"]["block_nodes"][0]
        .as_str()
        .unwrap_or_else(|| panic!("no block device: {data:#}"))
        .to_string();
    let image = data["os"]["image"].as_str().unwrap().to_string();
    let sys = format!("/sys/block/{}", node.trim_start_matches("/dev/"));
    let attr = |name: &str| {
        std::fs::read_to_string(format!("{sys}/{name}"))
            .unwrap()
            .trim()
            .to_string()
    };
    assert_eq!(
        (attr("size"), attr("removable"), attr("ro")),
        ("131072".into(), "1".into(), "0".into()),
        "64 MiB, removable, writable"
    );
    assert_eq!(attr("device/vendor"), "agent-hw");

    // Through the kernel's SCSI disk driver: the files are there, byte for byte...
    let mut disk = open_disk(&node);
    {
        let fs = fatfs::FileSystem::new(&mut disk, fatfs::FsOptions::new())
            .expect("a FAT filesystem on the disk");
        assert_eq!(fs.volume_label().trim_end(), "AGENT HW");
        assert_eq!(read_fat(&fs, "readme.txt"), b"hello from agent-hardware\n");
        assert!(
            read_fat(&fs, "photos/Holiday picture.bin") == photo,
            "the photo came back changed"
        );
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
    assert!(
        entries
            .iter()
            .any(|e| e["path"] == "export/report.csv" && e["size"] == 14),
        "{listing:#}"
    );
    assert_eq!(
        std::fs::read(out.join("export/report.csv")).unwrap(),
        b"id,total\n1,42\n"
    );
    assert!(std::fs::read(out.join("photos/Holiday picture.bin")).unwrap() == photo);
    let observed = s.ok(&["get", "disk1"])["observed"].clone();
    assert!(
        observed["bytes_written"].as_u64().unwrap() > 0
            && observed["bytes_read"].as_u64().unwrap() >= 300_000,
        "{observed:#}"
    );

    // The host's eject (START STOP UNIT) shows up, and the kernel sees no medium.
    let ejected = Command::new("eject")
        .arg(&node)
        .status()
        .expect("run eject");
    assert!(ejected.success(), "eject {node} failed");
    let observed = s.ok(&["get", "disk1"])["observed"].clone();
    assert_eq!(
        (observed["ejected"].clone(), observed["locked"].clone()),
        (Value::Bool(true), Value::Bool(false)),
        "{observed:#}"
    );

    // An existing image, served in place: what the host writes is in the file afterwards.
    let img = dir.join("stick.img");
    {
        let mut f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&img)
            .unwrap();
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
        let mut f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&img)
            .unwrap();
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
        (
            vec!["plug", "storage", "--from", "/nonexistent-ah-dir"],
            "INVALID_ARGS",
        ),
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
        assert!(
            gone.elapsed() < Duration::from_secs(3),
            "{node} or {image} outlived its stick"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
#[ignore = "needs `sudo agent-hardware setup`"]
fn usb_keyboard_leds_round_trip() {
    let s = Session::new();
    s.ok(&["plug", "keyboard", "--via", "usb"]);
    // Caps Lock is one state shared by every keyboard the kernel has, so it may already be on.
    // The kernel's keyboard handler sends that state to a new keyboard once it is configured;
    // give it a moment, then expect each press to flip the LED from wherever it started.
    let caps = |want: Option<bool>, what: &str| -> bool {
        let start = Instant::now();
        loop {
            let got = s.ok(&["get", "kbd1"])["observed"].clone();
            let on = got["leds"]["caps_lock"].as_bool().unwrap();
            match want {
                None if got["configured"] == true => return on,
                Some(w) if on == w => return on,
                _ => {}
            }
            assert!(
                start.elapsed() < Duration::from_secs(3),
                "Caps Lock LED never {what}: {got:#}"
            );
            std::thread::sleep(Duration::from_millis(25));
        }
    };
    caps(None, "got configured");
    std::thread::sleep(Duration::from_millis(300));
    let before = caps(None, "got configured");
    // The kernel's keyboard handler toggles Caps Lock and sets the LED with an output report.
    s.ok(&["press", "kbd1", "capslock"]);
    caps(Some(!before), "toggled");
    s.ok(&["press", "kbd1", "capslock"]);
    caps(Some(before), "toggled back");
}

#[test]
#[ignore = "needs `sudo agent-hardware setup`"]
fn timeline_follows_the_os() {
    let s = Session::new();
    s.ok(&["plug", "keyboard", "--via", "usb"]);
    let port = s.ok(&["plug", "serial", "--via", "pty"]);
    let node = port["os"]["tty_nodes"][0].as_str().unwrap().to_string();
    // Caps Lock is shared by every keyboard, so start from wherever the kernel says it is.
    wait_observed(&s, "kbd1", "configured", |o| o["configured"] == true);
    std::thread::sleep(Duration::from_millis(300));
    let before = s.ok(&["get", "kbd1"])["observed"]["leds"]["caps_lock"]
        .as_bool()
        .unwrap();
    let start = s.ok(&["timeline"])["next"].as_u64().unwrap();

    s.ok(&["press", "kbd1", "capslock"]);
    wait_observed(&s, "kbd1", "the LED toggled", |o| {
        o["leds"]["caps_lock"] == !before
    });
    s.ok(&["press", "kbd1", "capslock"]);
    wait_observed(&s, "kbd1", "the LED back", |o| {
        o["leds"]["caps_lock"] == before
    });
    let tty = open_tty(&node, libc::B115200);
    wait_observed(&s, "serial1", "the port open", |o| o["open"] == true);
    std::thread::sleep(Duration::from_millis(100));
    drop(tty);
    wait_observed(&s, "serial1", "the port closed", |o| o["open"] == false);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(
        s.run(&["press", "kbd1", "nokey"])["error"]["code"],
        "INVALID_ARGS"
    );

    let t = s.ok(&["timeline", "--since", &start.to_string()]);
    let entries = t["entries"].as_array().unwrap();
    let line = |e: &Value| match e["by"].as_str() {
        Some("agent") => format!(
            "{} agent {}",
            e["device"].as_str().unwrap(),
            e["command"].as_str().unwrap()
        ),
        _ => format!(
            "{} os {} {}->{}",
            e["device"].as_str().unwrap(),
            e["path"].as_str().unwrap(),
            e["from"],
            e["to"]
        ),
    };
    let lines: Vec<String> = entries.iter().map(line).collect();
    // Each press comes before the LED it caused; counters never show.
    let caps: Vec<&String> = lines.iter().filter(|l| l.starts_with("kbd1")).collect();
    let (a, b) = (!before, before);
    assert_eq!(
        caps,
        [
            "kbd1 agent press",
            &format!("kbd1 os leds.caps_lock {b}->{a}"),
            "kbd1 agent press",
            &format!("kbd1 os leds.caps_lock {a}->{b}"),
            "kbd1 agent press",
        ],
        "{t:#}"
    );
    assert_eq!(entries.last().unwrap()["error"], "INVALID_ARGS");
    let port: Vec<&String> = lines
        .iter()
        .filter(|l| l.starts_with("serial1 os open "))
        .collect();
    assert_eq!(
        port,
        ["serial1 os open false->true", "serial1 os open true->false"],
        "{t:#}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("serial1 os line ") && l.ends_with("\"115200 8N1\"")),
        "{t:#}"
    );
    assert!(
        !lines
            .iter()
            .any(|l| l.contains("reports_delivered") || l.contains("delivered")),
        "{t:#}"
    );
    let ms: Vec<u64> = entries.iter().map(|e| e["ms"].as_u64().unwrap()).collect();
    assert!(
        ms.windows(2).all(|w| w[0] <= w[1]) && *ms.last().unwrap() <= t["now_ms"].as_u64().unwrap(),
        "{ms:?}"
    );

    // One device's entries; nothing new after `next`; history outlives the device.
    let kbd = s.ok(&["timeline", "kbd1", "--since", &start.to_string()]);
    assert!(kbd["entries"]
        .as_array()
        .unwrap()
        .iter()
        .all(|e| e["device"] == "kbd1"));
    let next = t["next"].as_u64().unwrap().to_string();
    assert!(s.ok(&["timeline", "--since", &next])["entries"]
        .as_array()
        .unwrap()
        .is_empty());
    s.ok(&["unplug", "kbd1"]);
    let gone = s.ok(&["timeline", "kbd1", "--since", &next]);
    assert_eq!(gone["entries"][0]["command"], "unplug", "{gone:#}");
    assert_eq!(
        s.run(&["timeline", "nope1"])["error"]["code"],
        "UNKNOWN_DEVICE"
    );
}

#[test]
#[ignore = "needs `sudo agent-hardware setup`"]
fn batch_wait_and_mcp() {
    use std::io::{BufRead, BufReader, Write};
    use KeyCode as K;
    let s = Session::new();

    // A batch plugs, presses and reads in one call, each envelope in order.
    let done = s.ok(&[
        "batch",
        r#"[["plug", "keyboard", "--via", "usb"], ["press", "kbd1", "capslock"], ["get", "kbd1"]]"#,
    ]);
    let results = done["results"].as_array().unwrap();
    assert_eq!((done["ran"].as_u64(), results.len()), (Some(3), 3));
    assert!(results.iter().all(|r| r["ok"] == true), "{done:#}");
    assert_eq!(
        (
            results[0]["command"].as_str(),
            results[2]["data"]["id"].as_str()
        ),
        (Some("plug"), Some("kbd1"))
    );
    let mut dev = open(&results[0]["data"]);

    // wait follows what the OS tells the device: the kernel sets the Caps Lock LED.
    let waited = s.ok(&[
        "wait",
        "kbd1",
        "--until",
        "observed.leds.caps_lock=true",
        "--timeout-ms",
        "3000",
    ]);
    assert_eq!(waited["value"], true);
    let err = s.run(&[
        "wait",
        "kbd1",
        "--until",
        "observed.leds.caps_lock=false",
        "--timeout-ms",
        "300",
    ]);
    assert_eq!(
        (
            err["error"]["code"].as_str(),
            &err["error"]["details"]["value"]
        ),
        (Some("TIMEOUT"), &Value::Bool(true)),
        "{err:#}"
    );
    assert!(s.ok(&["wait", "50"])["waited_ms"].as_u64().unwrap() >= 50);
    assert_eq!(
        s.run(&["wait", "nope1", "--until", "observed.on"])["error"]["code"],
        "UNKNOWN_DEVICE"
    );
    assert_eq!(s.run(&["wait", "kbd1"])["error"]["code"], "INVALID_ARGS");

    // A failing step: the rest still runs, and the batch fails naming it; --bail stops there.
    let failed = s.run(&[
        "batch",
        r#"[["press", "kbd1", "capslock"], ["press", "kbd1", "nokey"], ["press", "kbd1", "a"]]"#,
    ]);
    assert_eq!(
        (
            failed["ok"].as_bool(),
            failed["error"]["code"].as_str(),
            failed["error"]["details"]["index"].as_u64()
        ),
        (Some(false), Some("INVALID_ARGS"), Some(1)),
        "{failed:#}"
    );
    assert_eq!(failed["data"]["ran"], 3);
    expect(
        &mut dev,
        &[
            key(K::KEY_CAPSLOCK, 1),
            key(K::KEY_CAPSLOCK, 0),
            key(K::KEY_A, 1),
            key(K::KEY_A, 0),
        ],
    );
    let bailed = s.run(&[
        "batch",
        "--bail",
        r#"[["press", "kbd1", "nokey"], ["press", "kbd1", "b"]]"#,
    ]);
    assert_eq!(
        (
            bailed["data"]["ran"].as_u64(),
            bailed["data"]["of"].as_u64()
        ),
        (Some(1), Some(2))
    );
    assert_eq!(
        s.run(&["batch", "[[\"batch\", \"[]\"]]"])["data"]["results"][0]["error"]["code"],
        "INVALID_ARGS"
    );
    assert_eq!(
        s.run(&["batch", "not json"])["error"]["code"],
        "INVALID_ARGS"
    );

    // MCP over stdio: the same session's devices, driven through tools.
    let mut server = Command::new(env!("CARGO_BIN_EXE_agent-hardware"))
        .args(["--session", &s.0, "mcp"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = server.stdin.take().unwrap();
    let mut stdout = BufReader::new(server.stdout.take().unwrap());
    let mut call = |message: Value| -> Value {
        writeln!(stdin, "{message}").unwrap();
        if message.get("id").is_none() {
            return Value::Null; // a notification: no answer
        }
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    };
    let init = call(
        serde_json::json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "e2e", "version": "0" } } }),
    );
    assert_eq!(init["result"]["serverInfo"]["name"], "agent-hardware");
    call(serde_json::json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
    let tools = call(serde_json::json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }));
    assert!(tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["name"] == "vm_exec"));
    let typed = call(
        serde_json::json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "type", "arguments": { "device": "kbd1", "text": "z" } } }),
    );
    assert_eq!(typed["result"]["isError"], false, "{typed:#}");
    expect(&mut dev, &[key(K::KEY_Z, 1), key(K::KEY_Z, 0)]);
    let got = call(
        serde_json::json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": { "name": "get", "arguments": { "device": "kbd1" } } }),
    );
    assert_eq!(
        got["result"]["structuredContent"]["data"]["kind"],
        "keyboard"
    );
    drop(stdin);
    assert!(server.wait().unwrap().success());
    // Caps Lock was pressed twice (the first batch and the failed one), so it is back where it
    // started; another press here would leave it on for every later test.
}

/// A serial port opened as a program would: raw, at `baud` with even parity, non-blocking.
fn open_tty(node: &str, baud: libc::speed_t) -> std::fs::File {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    let start = Instant::now();
    let file = loop {
        match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK)
            .open(node)
        {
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
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "only {} of {len} bytes arrived: {:?}",
            got.len(),
            String::from_utf8_lossy(&got)
        );
        match tty.read(&mut buf) {
            Ok(n) => got.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(5))
            }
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
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "the port took only {at} of {} bytes",
            data.len()
        );
        match tty.write(&data[at..]) {
            Ok(n) => at += n,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(5))
            }
            Err(e) => panic!("writing the port: {e}"),
        }
    }
}

/// The kernel's line-event counts for a port (`struct serial_icounter_struct`,
/// include/uapi/linux/serial.h).
#[repr(C)]
#[derive(Debug, Default)]
struct ICount {
    cts: i32,
    dsr: i32,
    rng: i32,
    dcd: i32,
    rx: i32,
    tx: i32,
    frame: i32,
    overrun: i32,
    parity: i32,
    brk: i32,
    buf_overrun: i32,
    reserved: [i32; 9],
}

/// Poll the port's modem lines (TIOCMGET) and event counts (TIOCGICOUNT) until `check` passes.
fn wait_tty(tty: &std::fs::File, what: &str, check: impl Fn(i32, &ICount) -> bool) -> ICount {
    use std::os::fd::AsRawFd;
    let start = Instant::now();
    loop {
        let (mut bits, mut count) = (0i32, ICount::default());
        // SAFETY: a valid fd, and the int and struct these two ioctls fill in.
        unsafe {
            assert_eq!(libc::ioctl(tty.as_raw_fd(), libc::TIOCMGET, &mut bits), 0);
            assert_eq!(
                libc::ioctl(tty.as_raw_fd(), libc::TIOCGICOUNT, &mut count),
                0
            );
        }
        if check(bits, &count) {
            return count;
        }
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "never saw {what}: lines {bits:#x}, {count:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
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
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "never saw {what}: {observed:#}"
        );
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
    let node = data["os"]["tty_nodes"][0]
        .as_str()
        .unwrap_or_else(|| panic!("no tty node: {data:#}"))
        .to_string();
    assert!(node.starts_with("/dev/ttyACM"), "{node}");

    // A program opens the port: cdc_acm sends its line settings and raises DTR and RTS.
    let mut tty = open_tty(&node, libc::B115200);
    let o = wait_observed(&s, "serial1", "the port open at 115200 8E1", |o| {
        o["open"] == true && o["line"] == "115200 8E1"
    });
    assert_eq!(o["rts"], true);

    // Host to agent, matched by a regex with a group.
    write_tty(&mut tty, b"boot\r\nAT+GMR\r\n");
    let m = s.ok(&[
        "expect",
        "serial1",
        r"AT\+(\w+)\r\n",
        "--regex",
        "--timeout-ms",
        "3000",
    ]);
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
        assert!(
            r["bytes"].as_u64().unwrap() > 0,
            "the host's data stopped at {} bytes",
            got.len()
        );
        got.extend_from_slice(r["text"].as_str().unwrap().as_bytes());
    }
    assert!(got == up, "the host's 200 KB arrived changed");
    let down: String = (0..65_536u32)
        .map(|i| (b'A' + (i * 11 % 26) as u8) as char)
        .collect();
    s.ok(&["send", "serial1", &down]);
    assert!(
        read_tty(&mut tty, down.len()) == down.as_bytes(),
        "the agent's 64 KB arrived changed"
    );

    // A break from the host.
    {
        use std::os::fd::AsRawFd;
        // SAFETY: a valid fd.
        assert_eq!(unsafe { libc::tcsendbreak(tty.as_raw_fd(), 0) }, 0);
    }
    wait_observed(&s, "serial1", "the break", |o| {
        o["breaks"].as_u64() >= Some(1)
    });

    // Modem status from the device, over the notification endpoint (CDC PSTN 1.2 §6.5.4):
    // a program reads the lines with TIOCMGET and counts line events with TIOCGICOUNT.
    let signals = |sig: &[&str]| s.ok(&[&["signal", "serial1"], sig].concat());
    signals(&["dcd", "dsr", "ri"]);
    assert_eq!(
        s.ok(&["get", "serial1"])["state"],
        serde_json::json!({ "kind": "serial", "dcd": true, "dsr": true, "ri": true })
    );
    wait_tty(&tty, "carrier, DSR and ring up", |bits, _| {
        bits & (libc::TIOCM_CD | libc::TIOCM_DSR | libc::TIOCM_RI)
            == libc::TIOCM_CD | libc::TIOCM_DSR | libc::TIOCM_RI
    });
    // Carrier drops; with CLOCAL set the port stays open. Each event is one pulse of its bit.
    let r = signals(&["dcd=off", "ri=off", "break", "framing", "parity", "overrun"]);
    assert_eq!(
        r["events"],
        serde_json::json!(["break", "framing", "parity", "overrun"])
    );
    let count = wait_tty(
        &tty,
        "carrier and ring down, one of each line event",
        |bits, c| {
            bits & (libc::TIOCM_CD | libc::TIOCM_DSR | libc::TIOCM_RI) == libc::TIOCM_DSR
                && (c.brk, c.frame, c.parity, c.overrun) == (1, 1, 1, 1)
        },
    );
    assert_eq!(count.dcd, 2, "carrier rose and fell: {count:?}");
    // cdc_acm hands a reported break to the reader as a 0 byte (raw mode: no IGNBRK, no PARMRK).
    assert_eq!(read_tty(&mut tty, 1), [0]);
    assert_eq!(s.ok(&["get", "serial1"])["observed"]["open"], true);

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
        (vec!["signal", "serial1", "cts"], "INVALID_ARGS"),
        (vec!["signal", "serial1", "dcd=maybe"], "INVALID_ARGS"),
        (vec!["signal", "serial1", "break=on"], "INVALID_ARGS"),
        (vec!["tap", "serial1", "0.5,0.5"], "WRONG_KIND"),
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
        assert!(
            gone.elapsed() < Duration::from_secs(3),
            "{node} outlived its port"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
#[ignore = "needs a Linux host with devpts"]
fn pty_serial() {
    let s = Session::new();
    let data = s.ok(&["plug", "serial", "--via", "pty"]);
    assert_eq!(
        (data["via"].as_str(), data["observed"]["open"].as_bool()),
        (Some("pty"), Some(false))
    );
    let node = data["os"]["tty_nodes"][0]
        .as_str()
        .unwrap_or_else(|| panic!("no tty node: {data:#}"))
        .to_string();
    assert!(node.starts_with("/dev/pts/"), "{node}");

    // A program opens the port at 115200 with even parity. The pty keeps the rate and drops
    // the parity: Linux's pty driver forces 8 data bits and no parity (drivers/tty/pty.c).
    let mut tty = open_tty(&node, libc::B115200);
    wait_observed(&s, "serial1", "the port open at 115200 8N1", |o| {
        o["open"] == true && o["line"] == "115200 8N1"
    });

    // Raw both ways: no echo of what the agent sends, no \r turned into \n.
    write_tty(&mut tty, b"boot\r\nAT+GMR\r\n");
    let m = s.ok(&[
        "expect",
        "serial1",
        r"AT\+(\w+)\r\n",
        "--regex",
        "--timeout-ms",
        "3000",
    ]);
    assert_eq!(
        (m["groups"][0].as_str(), m["before"]["text"].as_str()),
        (Some("GMR"), Some("boot\r\n"))
    );
    s.ok(&["send", "serial1", r"v1.2.3\r\nOK\r\n"]);
    assert_eq!(read_tty(&mut tty, 12), b"v1.2.3\r\nOK\r\n");
    s.ok(&["send", "serial1", "00 ff 7f 80 0d", "--hex"]);
    assert_eq!(read_tty(&mut tty, 5), [0x00, 0xff, 0x7f, 0x80, 0x0d]);
    assert_eq!(
        s.ok(&["read", "serial1"])["bytes"],
        0,
        "the port echoed the agent's bytes"
    );

    // Bulk both ways, byte for byte. The program writes from a thread: a pty buffers only a
    // few KB, so its writes wait for the agent's reads.
    let up: Vec<u8> = (0..200_000u32).map(|i| b'a' + (i * 7 % 26) as u8).collect();
    let writer = {
        let mut tty = tty.try_clone().unwrap();
        let up = up.clone();
        std::thread::spawn(move || write_tty(&mut tty, &up))
    };
    let mut got = Vec::new();
    while got.len() < up.len() {
        let r = s.ok(&["read", "serial1", "--wait-ms", "2000"]);
        assert!(
            r["bytes"].as_u64().unwrap() > 0,
            "the program's data stopped at {} bytes",
            got.len()
        );
        got.extend_from_slice(r["text"].as_str().unwrap().as_bytes());
    }
    writer.join().unwrap();
    assert!(got == up, "the program's 200 KB arrived changed");
    let down: String = (0..65_536u32)
        .map(|i| (b'A' + (i * 11 % 26) as u8) as char)
        .collect();
    s.ok(&["send", "serial1", &down]);
    assert!(
        read_tty(&mut tty, down.len()) == down.as_bytes(),
        "the agent's 64 KB arrived changed"
    );

    // No modem lines on a pty: refused, not ignored.
    let e = s.run(&["signal", "serial1", "dcd"]);
    assert_eq!(e["error"]["code"], "UNSUPPORTED", "{e:#}");

    // What the agent sends while no program has the port waits for the next one.
    drop(tty);
    let o = wait_observed(&s, "serial1", "the port closed", |o| o["open"] == false);
    assert_eq!(
        (o["received"].as_u64(), o["delivered"].as_u64()),
        (Some(14 + 200_000), Some(12 + 5 + 65_536))
    );
    s.ok(&["send", "serial1", "later"]);
    assert_eq!(s.ok(&["get", "serial1"])["observed"]["pending"], 5);
    let mut tty = open_tty(&node, libc::B9600);
    assert_eq!(read_tty(&mut tty, 5), b"later");

    // Unplugged: the node goes, and the program holding it reads end of file.
    s.ok(&["unplug", "serial1"]);
    assert!(
        !std::path::Path::new(&node).exists(),
        "{node} outlived its port"
    );
    let mut buf = [0u8; 8];
    let start = Instant::now();
    loop {
        match std::io::Read::read(&mut tty, &mut buf) {
            Ok(0) => break,
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    && start.elapsed() < Duration::from_secs(3) =>
            {
                std::thread::sleep(Duration::from_millis(10))
            }
            // EIO: the other end hung up.
            Err(e) if e.raw_os_error() == Some(libc::EIO) => break,
            other => panic!("the program still reads from an unplugged port: {other:?}"),
        }
    }
}

/// Record `samples` mono samples from sound-server source `source` with parec.
fn pulse_record(source: &str, samples: usize) -> Vec<i16> {
    use std::io::Read;
    let mut child = Command::new("parec")
        .args([
            &format!("--device={source}"),
            "--raw",
            "--format=s16le",
            "--rate=48000",
            "--channels=1",
            "--latency-msec=10",
        ])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("run parec");
    let mut bytes = vec![0u8; samples * 2];
    let read = child.stdout.take().unwrap().read_exact(&mut bytes);
    let _ = child.kill();
    let _ = child.wait();
    read.unwrap_or_else(|e| panic!("recording {source}: {e}"));
    bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| i16::from_le_bytes(*b))
        .collect()
}

/// The samples from the first sound on: the microphone stays silent until the server tells
/// it someone records.
fn from_first_sound(samples: &[i16]) -> &[i16] {
    &samples[samples
        .iter()
        .position(|&v| v != 0)
        .unwrap_or_else(|| panic!("{} samples of silence", samples.len()))..]
}

#[test]
#[ignore = "needs a sound server (PipeWire's pipewire-pulse or PulseAudio) and pulseaudio-utils"]
fn pulse_microphone() {
    let s = Session::new();
    let data = s.ok(&["plug", "microphone", "--via", "pulse"]);
    let source = data["os"]["pulse_source"]
        .as_str()
        .unwrap_or_else(|| panic!("no source: {data:#}"))
        .to_string();
    let listed = Command::new("pactl")
        .args(["list", "short", "sources"])
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&listed.stdout).contains(&source),
        "{source} is not among the server's sources"
    );

    // A tone, recorded from the source as an app would: right pitch and level.
    s.ok(&["feed", "mic1", "tone:1000"]);
    let samples = pulse_record(&source, 96_000);
    let steady = &from_first_sound(&samples)[4800..];
    let hz = rising_crossings(steady) as f64 / (steady.len() as f64 / 48_000.0);
    assert!(
        (995.0..=1005.0).contains(&hz),
        "expected 1 kHz, heard {hz:.1} Hz"
    );
    let peak = steady.iter().copied().max().unwrap();
    assert!(
        (8100..=8200).contains(&peak),
        "expected a -12 dBFS peak (8192), got {peak}"
    );
    let o = s.ok(&["get", "mic1"])["observed"].clone();
    assert!(o["ms_sent"].as_u64().unwrap() >= 1000, "{o:#}");
    assert_eq!(
        (o["volume_db"].as_f64(), o["muted"].as_bool()),
        (Some(0.0), Some(false)),
        "{o:#}"
    );

    // A clip waits for a listener, plays once, then the microphone is silent.
    let dir = std::env::temp_dir().join(format!("ah-e2e-pulse-mic-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let clip = dir.join("half-second.wav");
    let made = Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=0.5",
        ])
        .arg(&clip)
        .status()
        .unwrap();
    assert!(made.success());
    wait_observed(&s, "mic1", "nobody recording", |o| o["streaming"] == false);
    s.ok(&["feed", "mic1", clip.to_str().unwrap()]);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        s.ok(&["get", "mic1"])["observed"]["clip"]["played_ms"],
        0,
        "nothing was listening"
    );
    let samples = pulse_record(&source, 96_000);
    let (sound, rest) = from_first_sound(&samples).split_at(24_000);
    assert!(
        rising_crossings(sound) >= 215,
        "expected 0.5 s of 440 Hz first"
    );
    assert!(
        rest[2400..].iter().all(|&v| v == 0),
        "expected silence after the clip"
    );
    assert_eq!(s.ok(&["get", "mic1"])["observed"]["clip"]["done"], true);

    assert_eq!(
        s.run(&["press", "mic1", "a"])["error"]["code"],
        "WRONG_KIND"
    );
    s.ok(&["unplug", "mic1"]);
    let listed = Command::new("pactl")
        .args(["list", "short", "modules"])
        .output()
        .unwrap();
    assert!(
        !String::from_utf8_lossy(&listed.stdout).contains(&source),
        "the microphone's modules outlived it"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
#[ignore = "needs a sound server (PipeWire's pipewire-pulse or PulseAudio) and pulseaudio-utils"]
fn pulse_speaker() {
    let s = Session::new();
    let data = s.ok(&["plug", "speaker", "--via", "pulse"]);
    let sink = data["os"]["pulse_sink"]
        .as_str()
        .unwrap_or_else(|| panic!("no sink: {data:#}"))
        .to_string();

    // A second of 1 kHz, played to the sink by an app while recording: the same tone and
    // level as through a USB speaker (stereo at -3 dB from a 1/8 full-scale mono sine).
    let dir = std::env::temp_dir().join(format!("ah-e2e-pulse-spk-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let tone = dir.join("tone.wav");
    let made = Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=1000:duration=1",
        ])
        .args(["-ac", "2", "-ar", "48000", "-sample_fmt", "s16"])
        .arg(&tone)
        .status()
        .unwrap();
    assert!(made.success());
    assert_eq!(s.ok(&["record", "spk1"])["state"]["recording"], true);
    let player = {
        let (sink, tone) = (sink.clone(), tone.clone());
        std::thread::spawn(move || {
            Command::new("paplay")
                .arg(format!("--device={sink}"))
                .arg(&tone)
                .status()
                .unwrap()
        })
    };
    let live = wait_observed(&s, "spk1", "the app playing", |o| {
        o["streaming"] == true && o["level_dbfs"].is_number()
    });
    let level = live["level_dbfs"].as_f64().unwrap();
    assert!(
        (-22.0..=-20.0).contains(&level),
        "expected about -21 dBFS, got {level}"
    );
    assert!(player.join().unwrap().success(), "paplay failed");
    wait_observed(&s, "spk1", "the app done", |o| o["streaming"] == false);

    let wav = dir.join("played.wav");
    let stopped = s.ok(&["record", "spk1", "--stop", "--out", wav.to_str().unwrap()]);
    let r = &stopped["recording"];
    let ms = r["duration_ms"].as_u64().unwrap();
    // The recording follows the app's stream as the server reports it, a few milliseconds
    // either side of its sound.
    assert!(
        (960..=1100).contains(&ms),
        "expected 1 s recorded, got {ms} ms: {r:#}"
    );
    let peak = r["peak_dbfs"].as_f64().unwrap();
    assert!((-22.0..=-20.0).contains(&peak), "peak {peak}");
    let bytes = std::fs::read(&wav).unwrap();
    let samples: Vec<i16> = bytes[44..]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| i16::from_le_bytes(*b))
        .collect();
    assert!(
        samples.chunks(2).all(|f| f[0] == f[1]),
        "left and right differ"
    );
    let left: Vec<i16> = samples.iter().step_by(2).copied().collect();
    let left = from_first_sound(&left);
    let second = &left[..left.len().min(48_000)];
    let hz = rising_crossings(second) as f64 / (second.len() as f64 / 48_000.0);
    assert!(
        (990.0..=1010.0).contains(&hz),
        "expected 1 kHz, recorded {hz:.1} Hz"
    );

    // Nothing plays: an empty recording.
    s.ok(&["record", "spk1"]);
    std::thread::sleep(Duration::from_millis(300));
    let quiet = s.ok(&["record", "spk1", "--stop"]);
    assert_eq!(
        (
            quiet["recording"]["duration_ms"].clone(),
            quiet["recording"]["silent"].clone()
        ),
        (Value::from(0), Value::Bool(true))
    );

    assert_eq!(
        s.run(&["feed", "spk1", "tone"])["error"]["code"],
        "WRONG_KIND"
    );
    s.ok(&["unplug", "spk1"]);
    let listed = Command::new("pactl")
        .args(["list", "short", "sinks"])
        .output()
        .unwrap();
    assert!(
        !String::from_utf8_lossy(&listed.stdout).contains(&sink),
        "{sink} outlived its speaker"
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// A point's axis value on the 0..32767 digitizer scale.
fn c(v: f32) -> i32 {
    (v * 32767.0).round() as i32
}

/// The contacts down after one report: (tracking id, x, y), sorted by position.
type Frame = Vec<(i32, i32, i32)>;

/// A reader's view of a multi-touch (protocol B) device, rebuilt from its events: the kernel
/// sends a slot's values only when they change (Documentation/input/multi-touch-protocol.rst).
struct Contacts {
    slot: usize,
    slots: [(i32, i32, i32); 16],
}

impl Contacts {
    fn new() -> Self {
        Contacts {
            slot: 0,
            slots: [(-1, 0, 0); 16],
        }
    }

    /// Take one event; at the end of a report, the contacts down.
    fn apply(&mut self, e: &evdev::InputEvent) -> Option<Frame> {
        let (kind, code, v) = (e.event_type(), e.code(), e.value());
        if kind == EventType::SYNCHRONIZATION {
            assert_ne!(code, 3, "SYN_DROPPED: the reader fell behind");
            let mut frame: Frame = self.slots.iter().copied().filter(|s| s.0 >= 0).collect();
            frame.sort_by_key(|&(_, x, y)| (x, y));
            return (code == 0).then_some(frame);
        }
        if kind != EventType::ABSOLUTE {
            return None;
        }
        match AbsoluteAxisCode(code) {
            AbsoluteAxisCode::ABS_MT_SLOT => self.slot = v as usize,
            AbsoluteAxisCode::ABS_MT_TRACKING_ID => self.slots[self.slot].0 = v,
            AbsoluteAxisCode::ABS_MT_POSITION_X => self.slots[self.slot].1 = v,
            AbsoluteAxisCode::ABS_MT_POSITION_Y => self.slots[self.slot].2 = v,
            _ => {}
        }
        None
    }
}

/// Run `command` while reading the touchscreen; every report it made, in order. The reading
/// runs alongside, as a gesture's reports can outgrow the event node's buffer.
fn frames_during(
    dev: &mut evdev::Device,
    contacts: &mut Contacts,
    command: impl FnOnce() + Send,
) -> Vec<Frame> {
    let mut frames = Vec::new();
    std::thread::scope(|scope| {
        let job = scope.spawn(command);
        let mut idle_since = None;
        loop {
            match dev.fetch_events() {
                Ok(events) => {
                    frames.extend(events.filter_map(|e| contacts.apply(&e)));
                    idle_since = None;
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if job.is_finished() {
                        // The device's last reports may still be on their way from the bus.
                        if idle_since.get_or_insert_with(Instant::now).elapsed()
                            > Duration::from_millis(200)
                        {
                            break;
                        }
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(e) => panic!("reading events: {e}"),
            }
        }
        if let Err(panic) = job.join() {
            std::panic::resume_unwind(panic);
        }
    });
    frames
}

fn positions(frame: &Frame) -> Vec<(i32, i32)> {
    frame.iter().map(|&(_, x, y)| (x, y)).collect()
}

/// Taps, held fingers and gestures on a plugged touchscreen, read back as a program would.
fn touchscreen(s: &Session, data: &Value) {
    let id = data["id"].as_str().unwrap();
    let mut dev = open(data);
    assert_eq!(dev.name(), Some("agent-hardware Touchscreen"));
    assert!(
        dev.properties().contains(evdev::PropType::DIRECT),
        "a touchscreen, not a touchpad"
    );
    let info: std::collections::HashMap<_, _> = dev.get_absinfo().unwrap().collect();
    assert_eq!(
        info[&AbsoluteAxisCode::ABS_MT_SLOT].maximum(),
        9,
        "ten contacts"
    );
    assert_eq!(info[&AbsoluteAxisCode::ABS_MT_POSITION_X].maximum(), 32767);
    let touch_down =
        |dev: &evdev::Device| dev.get_key_state().unwrap().contains(KeyCode::BTN_TOUCH);
    let mut seen = Contacts::new();

    // A tap: one finger down at the point, then up.
    let frames = frames_during(&mut dev, &mut seen, || {
        s.ok(&["tap", id, "0.25,0.75"]);
    });
    let down: Vec<_> = frames.iter().filter(|f| !f.is_empty()).collect();
    assert!(
        !down.is_empty() && down.iter().all(|f| positions(f) == [(c(0.25), c(0.75))]),
        "{frames:?}"
    );
    assert_eq!(
        frames.last(),
        Some(&vec![]),
        "the finger stayed down: {frames:?}"
    );

    // Two fingers held, each with its own tracking id.
    let frames = frames_during(&mut dev, &mut seen, || {
        s.ok(&["touch", id, "down", "0.2,0.2"]);
        s.ok(&["touch", id, "down", "0.6,0.4", "--finger", "1"]);
    });
    let held = frames.last().unwrap().clone();
    assert_eq!(
        positions(&held),
        [(c(0.2), c(0.2)), (c(0.6), c(0.4))],
        "{frames:?}"
    );
    assert_ne!(held[0].0, held[1].0, "two fingers share a tracking id");
    assert!(touch_down(&dev));
    assert_eq!(
        s.ok(&["get", id])["state"]["contacts"],
        serde_json::json!({ "0": [0.2, 0.2], "1": [0.6, 0.4] })
    );

    // A finger moves and keeps its id; lifting it leaves the other down.
    let frames = frames_during(&mut dev, &mut seen, || {
        s.ok(&["touch", id, "move", "0.3,0.3"]);
    });
    assert_eq!(
        frames.last().unwrap()[0],
        (held[0].0, c(0.3), c(0.3)),
        "{frames:?}"
    );
    let frames = frames_during(&mut dev, &mut seen, || {
        s.ok(&["touch", id, "up"]);
    });
    assert_eq!(frames.last(), Some(&vec![held[1]]), "{frames:?}");
    assert!(touch_down(&dev));
    let frames = frames_during(&mut dev, &mut seen, || {
        s.ok(&["release", id]);
    });
    assert_eq!(frames.last(), Some(&vec![]), "{frames:?}");
    assert!(!touch_down(&dev));

    // A two-finger swipe: side by side, 0.05 apart, left to right.
    let frames = frames_during(&mut dev, &mut seen, || {
        s.ok(&[
            "swipe",
            id,
            "0.2,0.5",
            "0.8,0.5",
            "--fingers",
            "2",
            "--ms",
            "150",
        ]);
    });
    let two: Vec<_> = frames
        .iter()
        .filter(|f| f.len() == 2)
        .map(positions)
        .collect();
    assert!(
        two.len() >= 10,
        "a 150 ms swipe in {} reports: {frames:?}",
        two.len()
    );
    assert_eq!(
        two[0],
        [(c(0.175), c(0.5)), (c(0.225), c(0.5))],
        "{frames:?}"
    );
    assert_eq!(
        two[two.len() - 1],
        [(c(0.775), c(0.5)), (c(0.825), c(0.5))],
        "{frames:?}"
    );
    assert!(
        two.windows(2).all(|w| w[0][0].0 <= w[1][0].0),
        "the swipe went back: {two:?}"
    );
    assert_eq!(frames.last(), Some(&vec![]));

    // A pinch: two fingers about the center, 0.4 apart closing to 0.1.
    let frames = frames_during(&mut dev, &mut seen, || {
        s.ok(&[
            "pinch", id, "0.5,0.5", "--from", "0.4", "--to", "0.1", "--ms", "150",
        ]);
    });
    let two: Vec<_> = frames
        .iter()
        .filter(|f| f.len() == 2)
        .map(positions)
        .collect();
    assert_eq!(two[0], [(c(0.3), c(0.5)), (c(0.7), c(0.5))], "{frames:?}");
    assert_eq!(
        two[two.len() - 1],
        [(c(0.45), c(0.5)), (c(0.55), c(0.5))],
        "{frames:?}"
    );
    assert_eq!(frames.last(), Some(&vec![]));

    for (args, code) in [
        (vec!["tap", id, "1.5,0.5"], "INVALID_ARGS"),
        (vec!["tap", id, "0.5"], "INVALID_ARGS"),
        (vec!["touch", id, "up", "--finger", "3"], "INVALID_ARGS"),
        (
            vec!["touch", id, "down", "0.5,0.5", "--finger", "10"],
            "INVALID_ARGS",
        ),
        (vec!["touch", id, "move"], "INVALID_ARGS"),
        (vec!["touch", id, "poke", "0.5,0.5"], "INVALID_ARGS"),
        (
            vec!["swipe", id, "0.1,0.5", "0.2,0.5", "--fingers", "11"],
            "INVALID_ARGS",
        ),
        (
            vec![
                "swipe",
                id,
                "0.5,0.5",
                "0.6,0.5",
                "--fingers",
                "3",
                "--spacing",
                "0.6",
            ],
            "INVALID_ARGS",
        ),
        (vec!["pinch", id, "0.5,0.5", "--from", "2"], "INVALID_ARGS"),
        (vec!["pen", id, "hover", "0.5,0.5"], "WRONG_KIND"),
        (vec!["press", id, "a"], "WRONG_KIND"),
        (vec!["signal", id, "dcd"], "WRONG_KIND"),
    ] {
        assert_eq!(s.run(&args)["error"]["code"], code, "{args:?}");
    }
}

/// Poll the pen's key and axis state, as the kernel holds it, until it matches.
fn wait_pen(dev: &evdev::Device, keys: &[(KeyCode, bool)], axes: &[(AbsoluteAxisCode, i32)]) {
    let start = Instant::now();
    loop {
        let held = dev.get_key_state().unwrap();
        let abs = dev.get_abs_state().unwrap();
        let wrong_keys: Vec<_> = keys
            .iter()
            .filter(|&&(k, on)| held.contains(k) != on)
            .collect();
        let wrong_axes: Vec<_> = axes
            .iter()
            .filter(|&&(a, v)| abs[a.0 as usize].value != v)
            .map(|&(a, v)| (a, v, abs[a.0 as usize].value))
            .collect();
        if wrong_keys.is_empty() && wrong_axes.is_empty() {
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "pen keys wrong {wrong_keys:?}, axes (want, got) {wrong_axes:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Discard the events queued so far.
fn drain(dev: &mut evdev::Device) {
    while dev.fetch_events().map(|e| e.count() > 0).unwrap_or(false) {}
}

/// Hovering, drawing and erasing with a plugged pen, read back through the kernel.
fn pen(s: &Session, data: &Value) {
    use AbsoluteAxisCode as A;
    use KeyCode as K;
    let id = data["id"].as_str().unwrap();
    let mut dev = open(data);
    assert_eq!(dev.name(), Some("agent-hardware Pen"));
    assert!(
        dev.properties().contains(evdev::PropType::DIRECT),
        "a screen pen, not a tablet"
    );

    s.ok(&["pen", id, "hover", "0.25,0.75"]);
    wait_pen(
        &dev,
        &[
            (K::BTN_TOOL_PEN, true),
            (K::BTN_TOUCH, false),
            (K::BTN_TOOL_RUBBER, false),
        ],
        &[
            (A::ABS_X, c(0.25)),
            (A::ABS_Y, c(0.75)),
            (A::ABS_PRESSURE, 0),
        ],
    );
    // Down where it hovers, pressed and tilted.
    s.ok(&["pen", id, "down", "--pressure", "0.8", "--tilt", "-10,20"]);
    wait_pen(
        &dev,
        &[
            (K::BTN_TOOL_PEN, true),
            (K::BTN_TOUCH, true),
            (K::BTN_STYLUS, false),
        ],
        &[
            (A::ABS_X, c(0.25)),
            (A::ABS_PRESSURE, 3276),
            (A::ABS_TILT_X, -10),
            (A::ABS_TILT_Y, 20),
        ],
    );
    let state = s.ok(&["get", id])["state"].clone();
    assert_eq!(
        (
            state["at"].clone(),
            state["pressure"].clone(),
            state["touching"].clone()
        ),
        (
            serde_json::json!([0.25, 0.75]),
            serde_json::json!(0.8),
            serde_json::json!(true)
        )
    );
    s.ok(&["pen", id, "move", "0.5,0.5", "--barrel", "true"]);
    wait_pen(
        &dev,
        &[(K::BTN_TOUCH, true), (K::BTN_STYLUS, true)],
        &[
            (A::ABS_X, c(0.5)),
            (A::ABS_Y, c(0.5)),
            (A::ABS_PRESSURE, 3276),
        ],
    );
    s.ok(&["pen", id, "up"]);
    wait_pen(
        &dev,
        &[(K::BTN_TOOL_PEN, true), (K::BTN_TOUCH, false)],
        &[(A::ABS_PRESSURE, 0)],
    );

    // The eraser end: the tool changes, and touching the screen erases.
    s.ok(&[
        "pen", id, "hover", "0.5,0.5", "--eraser", "true", "--barrel", "false",
    ]);
    wait_pen(
        &dev,
        &[
            (K::BTN_TOOL_PEN, false),
            (K::BTN_TOOL_RUBBER, true),
            (K::BTN_TOUCH, false),
        ],
        &[],
    );
    // Down with no --pressure: the default half pressure, 2048 of 4095.
    s.ok(&["pen", id, "down"]);
    wait_pen(
        &dev,
        &[(K::BTN_TOOL_RUBBER, true), (K::BTN_TOUCH, true)],
        &[(A::ABS_PRESSURE, 2048)],
    );
    s.ok(&["pen", id, "away"]);
    wait_pen(
        &dev,
        &[
            (K::BTN_TOOL_PEN, false),
            (K::BTN_TOOL_RUBBER, false),
            (K::BTN_TOUCH, false),
        ],
        &[],
    );

    // A stroke: the pen comes in, draws the line and goes away again.
    s.ok(&["pen", id, "hover", "0.1,0.1", "--eraser", "false"]);
    s.ok(&["pen", id, "away"]);
    drain(&mut dev);
    s.ok(&[
        "swipe",
        id,
        "0.1,0.1",
        "0.9,0.9",
        "--ms",
        "100",
        "--pressure",
        "0.25",
    ]);
    expect(
        &mut dev,
        &[
            key(K::BTN_TOOL_PEN, 1),
            key(K::BTN_TOUCH, 1),
            (EventType::ABSOLUTE, A::ABS_X.0, c(0.9)),
            key(K::BTN_TOUCH, 0),
            key(K::BTN_TOOL_PEN, 0),
        ],
    );
    assert_eq!(s.ok(&["get", id])["state"]["at"], Value::Null);

    for (args, code) in [
        (vec!["pen", id, "down"], "INVALID_ARGS"),
        (vec!["pen", id, "move", "0.5,0.5"], "INVALID_ARGS"),
        (vec!["pen", id, "up"], "INVALID_ARGS"),
        (
            vec!["pen", id, "hover", "0.5,0.5", "--pressure", "0.5"],
            "INVALID_ARGS",
        ),
        (
            vec!["pen", id, "down", "0.5,0.5", "--pressure", "1.5"],
            "INVALID_ARGS",
        ),
        (
            vec!["pen", id, "down", "0.5,0.5", "--tilt", "100,0"],
            "INVALID_ARGS",
        ),
        (vec!["pen", id, "jab", "0.5,0.5"], "INVALID_ARGS"),
        (
            vec!["swipe", id, "0.1,0.1", "0.2,0.2", "--fingers", "2"],
            "INVALID_ARGS",
        ),
        (vec!["pinch", id, "0.5,0.5"], "WRONG_KIND"),
        (vec!["touch", id, "down", "0.5,0.5"], "WRONG_KIND"),
    ] {
        assert_eq!(s.run(&args)["error"]["code"], code, "{args:?}");
    }
}

#[test]
#[ignore = "needs `sudo agent-hardware setup`"]
fn uinput_touchscreen() {
    let s = Session::new();
    touchscreen(&s, &s.ok(&["plug", "touchscreen", "--via", "uinput"]));
}

/// A USB touchscreen needs hid-multitouch to be read as one; without it, `auto` picks uinput
/// and an explicit `--via usb` says why it may not be what the agent wants.
#[test]
#[ignore = "needs `sudo agent-hardware setup`"]
fn usb_touchscreen() {
    let s = Session::new();
    let auto = s.ok(&["plug", "touchscreen"]);
    if auto["via"] == "usb" {
        assert!(auto.get("warning").is_none(), "{auto:#}");
        touchscreen(&s, &auto);
        wait_observed(&s, "touch1", "hid-multitouch's input mode", |o| {
            o["input_mode"] == "multi-touch"
        });
        return;
    }
    assert_eq!(auto["via"], "uinput");
    let usb = s.ok(&["plug", "touchscreen", "--via", "usb", "--id", "utouch"]);
    assert!(
        usb["warning"]
            .as_str()
            .is_some_and(|w| w.contains("hid-multitouch")),
        "{usb:#}"
    );
    assert!(
        usb["os"]["event_nodes"][0].as_str().is_some(),
        "the kernel made no input device: {usb:#}"
    );
    assert_eq!(
        usb["observed"]["input_mode"], "unset",
        "hid-generic never sets the input mode"
    );
}

#[test]
#[ignore = "needs `sudo agent-hardware setup`"]
fn uinput_pen() {
    let s = Session::new();
    pen(&s, &s.ok(&["plug", "pen", "--via", "uinput"]));
}

#[test]
#[ignore = "needs `sudo agent-hardware setup`"]
fn usb_pen() {
    let s = Session::new();
    let data = s.ok(&["plug", "pen", "--via", "usb"]);
    assert!(data.get("warning").is_none(), "{data:#}");
    pen(&s, &data);
}

use ciborium::value::Value as Cbor;

/// A FIDO host on a security key's hidraw node, speaking CTAPHID (CTAP 2.0 §8.1) as libfido2
/// and browsers do: 64-byte reports, a channel from INIT, CTAP2 requests in CBOR messages.
struct Ctaphid {
    dev: std::fs::File,
    cid: u32,
}

impl Ctaphid {
    fn open(node: &str) -> Self {
        use std::os::unix::fs::OpenOptionsExt;
        let start = Instant::now();
        let dev = loop {
            match std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(node)
            {
                Ok(f) => break f,
                Err(e) if start.elapsed() > Duration::from_secs(3) => panic!("open {node}: {e}"),
                Err(_) => std::thread::sleep(Duration::from_millis(25)),
            }
        };
        let mut key = Ctaphid {
            dev,
            cid: 0xFFFF_FFFF,
        };
        let nonce = [1, 2, 3, 4, 5, 6, 7, 8];
        key.write(0x06, &nonce);
        let (cmd, reply) = key.read();
        assert_eq!(
            (cmd, &reply[..8]),
            (0x06, &nonce[..]),
            "INIT echoes the nonce"
        );
        key.cid = u32::from_be_bytes([reply[8], reply[9], reply[10], reply[11]]);
        key
    }

    fn write(&mut self, cmd: u8, payload: &[u8]) {
        use std::io::Write;
        let mut chunks = vec![payload[..payload.len().min(57)].to_vec()];
        chunks.extend(payload[chunks[0].len()..].chunks(59).map(<[u8]>::to_vec));
        for (i, chunk) in chunks.iter().enumerate() {
            // hidraw takes the report number first: 0, as the key's reports have none.
            let mut report = vec![0];
            report.extend_from_slice(&self.cid.to_be_bytes());
            if i == 0 {
                report.push(0x80 | cmd);
                report.extend_from_slice(&(payload.len() as u16).to_be_bytes());
            } else {
                report.push(i as u8 - 1);
            }
            report.extend_from_slice(chunk);
            report.resize(65, 0);
            self.dev
                .write_all(&report)
                .expect("writing the key's hidraw node");
        }
    }

    fn packet(&mut self) -> [u8; 64] {
        use std::io::Read;
        let start = Instant::now();
        let mut p = [0u8; 64];
        loop {
            match self.dev.read(&mut p) {
                Ok(64) if u32::from_be_bytes([p[0], p[1], p[2], p[3]]) == self.cid => return p,
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(2))
                }
                Err(e) => panic!("reading the key: {e}"),
            }
            assert!(
                start.elapsed() < Duration::from_secs(40),
                "the key never answered"
            );
        }
    }

    /// The next message on this channel, past any keepalives.
    fn read(&mut self) -> (u8, Vec<u8>) {
        loop {
            let p = self.packet();
            let total = u16::from_be_bytes([p[5], p[6]]) as usize;
            let mut data = p[7..7 + total.min(57)].to_vec();
            while data.len() < total {
                let c = self.packet();
                let take = (total - data.len()).min(59);
                data.extend_from_slice(&c[5..5 + take]);
            }
            if p[4] & 0x7F != 0x3B {
                return (p[4] & 0x7F, data);
            }
        }
    }

    /// A CTAP2 command: the status, and the CBOR reply (null when there is none).
    fn cbor(&mut self, command: u8, params: Option<Cbor>) -> (u8, Cbor) {
        let mut message = vec![command];
        if let Some(p) = params {
            ciborium::into_writer(&p, &mut message).unwrap();
        }
        self.write(0x10, &message);
        let (cmd, reply) = self.read();
        assert_eq!(cmd, 0x10, "a CBOR reply, not CTAPHID error {reply:?}");
        let body = if reply.len() > 1 {
            ciborium::from_reader(&reply[1..]).unwrap()
        } else {
            Cbor::Null
        };
        (reply[0], body)
    }
}

fn cint(v: i64) -> Cbor {
    Cbor::Integer(v.into())
}

fn ctext(s: &str) -> Cbor {
    Cbor::Text(s.into())
}

fn cmap(entries: Vec<(Cbor, Cbor)>) -> Cbor {
    Cbor::Map(entries)
}

/// A value in a CBOR map, by integer or text key.
fn cget<'a>(map: &'a Cbor, key: &Cbor) -> &'a Cbor {
    map.as_map()
        .and_then(|m| m.iter().find(|(k, _)| k == key))
        .map(|(_, v)| v)
        .unwrap_or_else(|| panic!("no {key:?} in {map:?}"))
}

/// authenticatorMakeCredential's parameters, as a browser sends them for ES256.
fn make_credential(rp: &str, user: &str, discoverable: bool, client_data_hash: [u8; 32]) -> Cbor {
    cmap(vec![
        (cint(1), Cbor::Bytes(client_data_hash.to_vec())),
        (
            cint(2),
            cmap(vec![(ctext("id"), ctext(rp)), (ctext("name"), ctext(rp))]),
        ),
        (
            cint(3),
            cmap(vec![
                (ctext("id"), Cbor::Bytes(user.as_bytes().to_vec())),
                (ctext("name"), ctext(user)),
            ]),
        ),
        (
            cint(4),
            Cbor::Array(vec![cmap(vec![
                (ctext("alg"), cint(-7)),
                (ctext("type"), ctext("public-key")),
            ])]),
        ),
        (cint(7), cmap(vec![(ctext("rk"), Cbor::Bool(discoverable))])),
    ])
}

/// The credential id and public key in makeCredential's authenticator data (WebAuthn §6.5.1).
fn attested(auth_data: &[u8]) -> (Vec<u8>, p256::ecdsa::VerifyingKey) {
    assert_eq!(
        auth_data[32] & 0x41,
        0x41,
        "user present, credential attached"
    );
    let len = u16::from_be_bytes([auth_data[53], auth_data[54]]) as usize;
    let id = auth_data[55..55 + len].to_vec();
    let cose: Cbor = ciborium::from_reader(&auth_data[55 + len..]).unwrap();
    let mut sec1 = vec![4];
    sec1.extend_from_slice(cget(&cose, &cint(-2)).as_bytes().unwrap());
    sec1.extend_from_slice(cget(&cose, &cint(-3)).as_bytes().unwrap());
    (
        id,
        p256::ecdsa::VerifyingKey::from_sec1_bytes(&sec1).unwrap(),
    )
}

/// An ES256 signature over authData || clientDataHash, checked as a relying party does.
fn verify_signature(
    key: &p256::ecdsa::VerifyingKey,
    auth_data: &[u8],
    client_data_hash: &[u8],
    signature: &[u8],
) {
    use p256::ecdsa::signature::Verifier;
    let mut signed = auth_data.to_vec();
    signed.extend_from_slice(client_data_hash);
    key.verify(
        &signed,
        &p256::ecdsa::Signature::from_der(signature).unwrap(),
    )
    .expect("the signature verifies");
}

fn hidraw_node(data: &Value) -> String {
    data["os"]["hidraw_nodes"][0]
        .as_str()
        .unwrap_or_else(|| panic!("no hidraw node: {data:#}"))
        .to_string()
}

#[test]
#[ignore = "needs `sudo agent-hardware setup`"]
fn usb_security_key() {
    use sha2::{Digest, Sha256};
    let s = Session::new();
    let data = s.ok(&["plug", "security-key"]);
    assert_eq!(
        (
            data["kind"].as_str(),
            data["via"].as_str(),
            data["id"].as_str()
        ),
        (Some("security-key"), Some("usb"), Some("key1"))
    );
    assert_eq!(data["state"]["presence"], "auto");
    // The kernel sees a HID device in the FIDO Alliance usage page, which is how libfido2
    // and browsers find security keys among hidraw nodes.
    let node = hidraw_node(&data);
    let descriptor = std::fs::read(format!(
        "/sys/class/hidraw/{}/device/report_descriptor",
        node.trim_start_matches("/dev/")
    ))
    .unwrap();
    assert_eq!(&descriptor[..3], &[0x06, 0xD0, 0xF1], "usage page 0xF1D0");

    let mut key = Ctaphid::open(&node);
    let (status, info) = key.cbor(0x04, None);
    assert_eq!(status, 0);
    assert!(
        cget(&info, &cint(1))
            .as_array()
            .unwrap()
            .contains(&ctext("FIDO_2_0")),
        "{info:?}"
    );

    // Register a passkey, then sign in with it, as a browser would; a relying party's checks
    // pass: the rp id hash, the attestation signature, the assertion signature, the counter.
    let (status, made) = key.cbor(
        0x01,
        Some(make_credential("example.com", "alice", true, [7; 32])),
    );
    assert_eq!(status, 0, "makeCredential failed");
    assert_eq!(cget(&made, &cint(1)), &ctext("packed"));
    let auth_data = cget(&made, &cint(2)).as_bytes().unwrap();
    assert_eq!(&auth_data[..32], Sha256::digest(b"example.com").as_slice());
    let (id, public) = attested(auth_data);
    verify_signature(
        &public,
        auth_data,
        &[7; 32],
        cget(cget(&made, &cint(3)), &ctext("sig"))
            .as_bytes()
            .unwrap(),
    );

    let (status, got) = key.cbor(
        0x02,
        Some(cmap(vec![
            (cint(1), ctext("example.com")),
            (cint(2), Cbor::Bytes(vec![9; 32])),
        ])),
    );
    assert_eq!(status, 0, "getAssertion failed");
    let auth_data = cget(&got, &cint(2)).as_bytes().unwrap();
    assert_eq!(
        (auth_data[32] & 1, &auth_data[33..37]),
        (1, &[0, 0, 0, 1][..]),
        "user present, first use"
    );
    verify_signature(
        &public,
        auth_data,
        &[9; 32],
        cget(&got, &cint(3)).as_bytes().unwrap(),
    );
    assert_eq!(
        cget(cget(&got, &cint(1)), &ctext("id")).as_bytes().unwrap(),
        &id
    );
    assert_eq!(
        cget(cget(&got, &cint(4)), &ctext("id")).as_bytes().unwrap(),
        b"alice"
    );
    let (status, _) = key.cbor(
        0x02,
        Some(cmap(vec![
            (cint(1), ctext("example.net")),
            (cint(2), Cbor::Bytes(vec![9; 32])),
        ])),
    );
    assert_eq!(status, 0x2E, "no credentials for another site");

    // The agent sees what the key holds and what was asked of it.
    let o = s.ok(&["get", "key1"])["observed"].clone();
    let c = &o["credentials"][0];
    assert_eq!(
        (
            c["rp"].as_str(),
            c["user"].as_str(),
            c["discoverable"].as_bool(),
            c["sign_count"].as_u64()
        ),
        (Some("example.com"), Some("alice"), Some(true), Some(1)),
        "{o:#}"
    );
    let recent: Vec<_> = o["recent"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["command"].as_str().unwrap(),
                r["status"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        recent,
        [
            ("get_info", "ok"),
            ("make_credential", "ok"),
            ("get_assertion", "ok"),
            ("get_assertion", "no_credentials")
        ]
    );

    // With --presence manual each request waits for the agent's touch; a refusal or a request
    // nobody makes is reported as such.
    let manual = s.ok(&[
        "plug",
        "security-key",
        "--presence",
        "manual",
        "--id",
        "mkey",
    ]);
    assert_eq!(manual["state"]["presence"], "manual");
    let mut mkey = Ctaphid::open(&hidraw_node(&manual));
    for (deny, want) in [(false, 0x00), (true, 0x27)] {
        let status = std::thread::scope(|scope| {
            let job = scope.spawn(|| {
                mkey.cbor(
                    0x01,
                    Some(make_credential("example.org", "bob", false, [1; 32])),
                )
                .0
            });
            let mut args = vec!["approve", "mkey", "--timeout-ms", "5000"];
            if deny {
                args.push("--deny");
            }
            let r = s.ok(&args);
            assert_eq!(
                (r["approved"].as_bool(), r["request"]["rp"].as_str()),
                (Some(!deny), Some("example.org")),
                "{r:#}"
            );
            job.join().unwrap()
        });
        assert_eq!(status, want, "approve --deny={deny}");
    }
    assert_eq!(
        s.run(&["approve", "mkey", "--timeout-ms", "200"])["error"]["code"],
        "TIMEOUT"
    );

    // A key with a PIN makes credentials only for a host that proves it.
    let pinned = s.ok(&["plug", "security-key", "--pin", "1234", "--id", "pkey"]);
    let mut pkey = Ctaphid::open(&hidraw_node(&pinned));
    assert_eq!(
        cget(
            cget(&pkey.cbor(0x04, None).1, &cint(4)),
            &ctext("clientPin")
        ),
        &Cbor::Bool(true)
    );
    assert_eq!(
        pkey.cbor(
            0x01,
            Some(make_credential("example.com", "carol", true, [2; 32]))
        )
        .0,
        0x36,
        "PIN required"
    );
    assert_eq!(s.ok(&["get", "pkey"])["observed"]["pin_set"], true);

    for (args, code) in [
        (vec!["approve", "key1"], "INVALID_ARGS"),
        (vec!["press", "key1", "a"], "WRONG_KIND"),
        (
            vec!["approve", "pkey", "--timeout-ms", "700000"],
            "INVALID_ARGS",
        ),
        (vec!["plug", "security-key", "--pin", "12"], "INVALID_ARGS"),
        (
            vec!["plug", "security-key", "--presence", "sometimes"],
            "INVALID_ARGS",
        ),
        (vec!["plug", "keyboard", "--pin", "1234"], "INVALID_ARGS"),
        (
            vec!["plug", "security-key", "--via", "uinput"],
            "UNSUPPORTED",
        ),
    ] {
        assert_eq!(s.run(&args)["error"]["code"], code, "{args:?}");
    }
    let mut kbd_args = vec!["approve"];
    let kbd = s.ok(&["plug", "keyboard", "--via", "uinput"]);
    kbd_args.push(kbd["id"].as_str().unwrap());
    assert_eq!(s.run(&kbd_args)["error"]["code"], "WRONG_KIND");

    drop(key);
    s.ok(&["unplug", "key1"]);
    let gone = Instant::now();
    while std::path::Path::new(&node).exists() {
        assert!(
            gone.elapsed() < Duration::from_secs(3),
            "{node} outlived its key"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Read NMEA sentences from a GPS receiver's port until one starting `$<kind>,` passes `check`
/// (its fields after the name), or fail.
fn nmea(tty: &mut std::fs::File, kind: &str, check: impl Fn(&[&str]) -> bool) -> Vec<String> {
    use std::io::Read;
    let start = Instant::now();
    let (mut text, mut buf) = (String::new(), [0u8; 1024]);
    let mut last = None;
    loop {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "no {kind} sentence passed; last {last:?}\n{text}"
        );
        match tty.read(&mut buf) {
            Ok(n) => text.push_str(&String::from_utf8_lossy(&buf[..n])),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(20))
            }
            Err(e) => panic!("reading the receiver: {e}"),
        }
        // Split at LF alone: what came before the port was raw had its CR turned into LF.
        while let Some(end) = text.find('\n') {
            let line: String = text.drain(..end + 1).collect();
            // NMEA 0183: $<talker><type>,<fields>*<XOR of everything between $ and *>.
            let Some((body, sum)) = line
                .trim_end()
                .strip_prefix('$')
                .and_then(|l| l.split_once('*'))
            else {
                continue;
            };
            assert_eq!(
                u8::from_str_radix(sum, 16).ok(),
                Some(body.bytes().fold(0, |a, b| a ^ b)),
                "checksum of {line:?}"
            );
            let fields: Vec<&str> = body.split(',').collect();
            if fields[0] == kind {
                if check(&fields[1..]) {
                    return fields[1..].iter().map(|f| f.to_string()).collect();
                }
                last = Some(body.to_string());
            }
        }
    }
}

/// Degrees from an NMEA ddmm.mmmmm field and its hemisphere.
fn nmea_degrees(value: &str, hemisphere: &str) -> f64 {
    let v: f64 = value.parse().unwrap();
    let d = (v / 100.0).trunc() + (v % 100.0) / 60.0;
    if hemisphere == "S" || hemisphere == "W" {
        -d
    } else {
        d
    }
}

#[test]
#[ignore = "needs `sudo agent-hardware setup`"]
fn usb_gps() {
    let s = Session::new();
    let data = s.ok(&["plug", "gps"]);
    assert_eq!(
        (data["kind"].as_str(), data["id"].as_str()),
        (Some("gps"), Some("gps1"))
    );
    let node = data["os"]["tty_nodes"][0]
        .as_str()
        .unwrap_or_else(|| panic!("no tty node: {data:#}"))
        .to_string();
    let mut tty = open_tty(&node, libc::B9600);

    // Before a place is given the receiver has no fix, as one just switched on indoors.
    nmea(&mut tty, "GPRMC", |f| f[1] == "V");
    s.ok(&[
        "position",
        "gps1",
        "51.5007,-0.1246",
        "--alt",
        "12",
        "--satellites",
        "7",
    ]);
    let gga = nmea(&mut tty, "GPGGA", |f| f[5] == "1");
    let (lat, lon) = (
        nmea_degrees(&gga[1], &gga[2]),
        nmea_degrees(&gga[3], &gga[4]),
    );
    assert!(
        (lat - 51.5007).abs() < 1e-6 && (lon + 0.1246).abs() < 1e-6,
        "{gga:?}"
    );
    assert_eq!(
        (gga[6].as_str(), gga[8].as_str()),
        ("07", "12.0"),
        "satellites and altitude: {gga:?}"
    );
    let rmc = nmea(&mut tty, "GPRMC", |f| f[1] == "A");
    assert_eq!(
        rmc[6].parse::<f64>().unwrap(),
        0.0,
        "standing still: {rmc:?}"
    );

    // Along a route at 30 m/s (58.3 knots), heading east: the reported position moves east.
    s.ok(&[
        "position",
        "gps1",
        "51.5007,-0.1246",
        "51.5007,-0.1000",
        "--speed",
        "30",
    ]);
    let rmc = nmea(&mut tty, "GPRMC", |f| {
        f[1] == "A" && f[6].parse::<f64>().is_ok_and(|k| k > 50.0)
    });
    assert!(
        (rmc[6].parse::<f64>().unwrap() - 58.32).abs() < 0.1,
        "knots: {rmc:?}"
    );
    assert!(
        (rmc[7].parse::<f64>().unwrap() - 90.0).abs() < 1.0,
        "course: {rmc:?}"
    );
    let before = nmea_degrees(&rmc[4], &rmc[5]);
    let later = nmea(&mut tty, "GPRMC", |f| {
        f[1] == "A" && nmea_degrees(f[4], f[5]) > before + 0.0003
    });
    assert!(
        nmea_degrees(&later[4], &later[5]) < -0.1000,
        "not past the route's end: {later:?}"
    );
    let o = wait_observed(&s, "gps1", "a program reading", |o| o["open"] == true);
    assert_eq!(o["arrived"], false, "{o:#}");
    assert!(o["epochs"].as_u64().unwrap() >= 3, "{o:#}");

    s.ok(&["position", "gps1", "--lost"]);
    nmea(&mut tty, "GPGGA", |f| f[5] == "0");
    assert_eq!(s.ok(&["get", "gps1"])["observed"]["position"], Value::Null);

    for (args, code) in [
        (vec!["position", "gps1", "91,0"], "INVALID_ARGS"),
        (vec!["position", "gps1", "london"], "INVALID_ARGS"),
        (vec!["position", "gps1", "--alt", "5"], "INVALID_ARGS"),
        (
            vec!["position", "gps1", "1,2", "--satellites", "13"],
            "INVALID_ARGS",
        ),
        (vec!["press", "gps1", "a"], "WRONG_KIND"),
        (vec!["plug", "gps", "--via", "uinput"], "UNSUPPORTED"),
    ] {
        assert_eq!(s.run(&args)["error"]["code"], code, "{args:?}");
    }
}

/// Wait for a hidraw input report whose first byte is `id` and that passes `check`, or fail.
fn hid_input(dev: &mut std::fs::File, id: u8, check: impl Fn(&[u8]) -> bool) -> Vec<u8> {
    use std::io::Read;
    let start = Instant::now();
    let mut buf = [0u8; 64];
    let mut last = None;
    loop {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "no input report {id} passed; last {last:?}"
        );
        match dev.read(&mut buf) {
            Ok(n) if n > 0 && buf[0] == id => {
                if check(&buf[..n]) {
                    return buf[..n].to_vec();
                }
                last = Some(buf[..n].to_vec());
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(5))
            }
            Err(e) => panic!("reading hidraw: {e}"),
        }
    }
}

/// HIDIOCGFEATURE / HIDIOCSFEATURE (include/uapi/linux/hidraw.h): `_IOC(READ|WRITE, 'H', nr,
/// len)`; the buffer starts with the report ID.
fn hid_feature(dev: &std::fs::File, set: bool, buf: &mut [u8]) -> usize {
    use std::os::fd::AsRawFd;
    let request = 0xC000_0000u64
        | ((buf.len() as u64) << 16)
        | (b'H' as u64) << 8
        | if set { 0x06 } else { 0x07 };
    // SAFETY: a valid fd and a buffer of the length the request encodes.
    let n = unsafe { libc::ioctl(dev.as_raw_fd(), request as _, buf.as_mut_ptr()) };
    assert!(
        n >= 0,
        "feature report {}: {}",
        buf[0],
        std::io::Error::last_os_error()
    );
    n as usize
}

fn open_rw(node: &str) -> std::fs::File {
    use std::os::unix::fs::OpenOptionsExt;
    let start = Instant::now();
    loop {
        match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(node)
        {
            Ok(f) => return f,
            Err(e) if start.elapsed() > Duration::from_secs(3) => {
                panic!("open {node}: {e} (rerun `sudo agent-hardware setup`?)")
            }
            Err(_) => std::thread::sleep(Duration::from_millis(25)),
        }
    }
}

fn i32s(report: &[u8], from: usize) -> Vec<i32> {
    report[from..]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| i32::from_le_bytes(*c))
        .collect()
}

#[test]
#[ignore = "needs `sudo agent-hardware setup`"]
fn usb_sensors() {
    let s = Session::new();
    let data = s.ok(&["plug", "sensors"]);
    assert_eq!(
        (data["kind"].as_str(), data["id"].as_str()),
        (Some("sensors"), Some("sensors1"))
    );
    // A sensor hub: the HID Sensor usage page, whatever driver the kernel binds.
    let node = hidraw_node(&data);
    let descriptor = std::fs::read(format!(
        "/sys/class/hidraw/{}/device/report_descriptor",
        node.trim_start_matches("/dev/")
    ))
    .unwrap();
    assert_eq!(&descriptor[..2], &[0x05, 0x20], "usage page 0x20");
    let mut dev = open_rw(&node);

    // Accelerometer report 1, in milli-g: a pose, then raw values in m/s².
    s.ok(&["sensor", "sensors1", "accel", "portrait"]);
    hid_input(&mut dev, 1, |r| i32s(r, 3) == [0, -1000, 0]);
    s.ok(&["sensor", "sensors1", "accel", "4.903325", "0", "-8.4922"]);
    hid_input(&mut dev, 1, |r| i32s(r, 3) == [500, 0, -866]);
    // Gyro report 2 in milli-degrees a second, compass report 3 in milligauss with exponent
    // -3, ambient light report 4 in centilux.
    s.ok(&["sensor", "sensors1", "gyro", "1.5", "0", "-90"]);
    hid_input(&mut dev, 2, |r| i32s(r, 3) == [1500, 0, -90_000]);
    // Then the heading in millidegrees (the field along +x: the top faces west) and the
    // accuracy, which Windows requires of a compass.
    s.ok(&["sensor", "sensors1", "magnet", "20", "0", "-44"]);
    let r = hid_input(&mut dev, 3, |r| i32s(r, 3)[..3] == [200_000, 0, -440_000]);
    assert_eq!(
        (i32s(&r, 3)[3], r[19]),
        (270_000, 3),
        "heading and high accuracy: {r:?}"
    );
    s.ok(&["sensor", "sensors1", "light", "512.5"]);
    hid_input(&mut dev, 4, |r| i32s(r, 3) == [51_250]);
    assert_eq!(s.ok(&["get", "sensors1"])["state"]["light"], 512.5);

    // The host's side, as hid-sensor-hub drives it: properties in feature reports. Turning the
    // light sensor's reporting off stops its reports; the agent sees the host's settings.
    let mut feature = [0u8; 17];
    feature[0] = 4;
    assert_eq!(hid_feature(&dev, false, &mut feature), 17);
    assert_eq!(
        &feature[1..5],
        &[1, 2, 2, 2],
        "integrated, reporting all, D0, ready"
    );
    feature[2] = 1; // reporting: none
    feature[9..13].copy_from_slice(&250u32.to_le_bytes());
    hid_feature(&dev, true, &mut feature);
    let light = wait_observed(&s, "sensors1", "the host's light settings", |o| {
        o["sensors"]["light"]["reporting"] == "none"
    });
    assert_eq!(light["sensors"]["light"]["interval_ms"], 250, "{light:#}");
    s.ok(&["sensor", "sensors1", "light", "3"]);
    s.ok(&["sensor", "sensors1", "accel", "flat"]);
    // The accelerometer's report comes; the light sensor's, which would come first, does not.
    hid_input(&mut dev, 1, |r| i32s(r, 3) == [0, 0, -1000]);
    std::thread::sleep(Duration::from_millis(300));
    let mut buf = [0u8; 64];
    while let Ok(n) = std::io::Read::read(&mut dev, &mut buf) {
        assert!(
            n == 0 || buf[0] != 4 || i32s(&buf[..n], 3) != [300],
            "the light sensor reported while off"
        );
    }

    for (args, code) in [
        (vec!["sensor", "sensors1", "smell", "1"], "INVALID_ARGS"),
        (
            vec!["sensor", "sensors1", "accel", "1", "2"],
            "INVALID_ARGS",
        ),
        (
            vec!["sensor", "sensors1", "accel", "sideways"],
            "INVALID_ARGS",
        ),
        (vec!["sensor", "sensors1", "light", "-1"], "INVALID_ARGS"),
        (vec!["move", "sensors1", "1", "1"], "WRONG_KIND"),
    ] {
        assert_eq!(s.run(&args)["error"]["code"], code, "{args:?}");
    }
}

#[test]
#[ignore = "needs `sudo agent-hardware setup`"]
fn usb_battery() {
    let s = Session::new();
    let data = s.ok(&["plug", "battery"]);
    assert_eq!(
        (data["kind"].as_str(), data["id"].as_str()),
        (Some("battery"), Some("bat1"))
    );
    assert_eq!(
        data["observed"]["status"],
        serde_json::json!(["ac-present", "battery-present"]),
        "full on the charger: {data:#}"
    );
    let node = hidraw_node(&data);
    let descriptor = std::fs::read(format!(
        "/sys/class/hidraw/{}/device/report_descriptor",
        node.trim_start_matches("/dev/")
    ))
    .unwrap();
    assert_eq!(
        &descriptor[..4],
        &[0x05, 0x84, 0x09, 0x04],
        "a UPS in the Power Device page"
    );
    let mut dev = open_rw(&node);

    // Report 2: charge, seconds left, status bits (charging, discharging, AC, present,
    // below the low limit, time expired, replace, shutdown imminent).
    s.ok(&["battery", "bat1", "40", "--unplugged", "--minutes", "90"]);
    let r = hid_input(&mut dev, 2, |r| r[1] == 40);
    assert_eq!(
        (u32::from_le_bytes(r[2..6].try_into().unwrap()), r[6]),
        (5400, 0b0000_1010),
        "{r:?}"
    );
    s.ok(&["battery", "bat1", "3", "--minutes", "4"]);
    let r = hid_input(&mut dev, 2, |r| r[1] == 3);
    assert_eq!(r[6], 0b0001_1010, "below the low limit (5%): {r:?}");
    s.ok(&["battery", "bat1", "--plugged"]);
    let r = hid_input(&mut dev, 2, |r| r[6] & 0b100 != 0);
    assert_eq!((r[1], r[6]), (3, 0b0001_1101), "charging on AC: {r:?}");
    let o = s.ok(&["get", "bat1"]);
    assert_eq!(
        o["observed"]["status"],
        serde_json::json!(["charging", "ac-present", "battery-present", "below-limit"]),
        "{o:#}"
    );

    // The host reads the same report on request, and may set the warning and low limits, as
    // UPS monitors (NUT, apcupsd) do.
    let mut status = [2u8, 0, 0, 0, 0, 0, 0];
    hid_feature(&dev, false, &mut status);
    assert_eq!(status[1], 3);
    // Each limit is its own report (3 warning, 4 low), as Windows writes one at a time.
    let (mut warning, mut low) = ([3u8, 0], [4u8, 0]);
    assert_eq!(
        (
            hid_feature(&dev, false, &mut warning),
            hid_feature(&dev, false, &mut low)
        ),
        (2, 2)
    );
    assert_eq!((warning[1], low[1]), (10, 5), "warning and low limits");
    hid_feature(&dev, true, &mut [3, 20]);
    hid_feature(&dev, true, &mut [4, 2]);
    let o = wait_observed(&s, "bat1", "the new limits", |o| {
        o["warning_level"] == 20 && o["low_level"] == 2
    });
    assert_eq!(
        (
            o["low_level"].as_u64(),
            o["status"].as_array().unwrap().len()
        ),
        (Some(2), 3),
        "no longer below the limit: {o:#}"
    );

    for (args, code) in [
        (vec!["battery", "bat1", "101"], "INVALID_ARGS"),
        (
            vec!["battery", "bat1", "50", "--unplugged", "--charging", "true"],
            "INVALID_ARGS",
        ),
        (vec!["position", "bat1", "1,2"], "WRONG_KIND"),
        (vec!["plug", "battery", "--via", "uinput"], "UNSUPPORTED"),
    ] {
        assert_eq!(s.run(&args)["error"]["code"], code, "{args:?}");
    }
}

/// A CCID host on a reader's usbfs node, as pcscd's libccid is: bulk messages (CCID 1.1 §6)
/// through USBDEVFS ioctls (include/uapi/linux/usbdevice_fs.h).
struct Ccid {
    dev: std::fs::File,
    seq: u8,
}

#[repr(C)]
struct ControlTransfer {
    request_type: u8,
    request: u8,
    value: u16,
    index: u16,
    length: u16,
    timeout: u32,
    data: *mut libc::c_void,
}

/// A control transfer on endpoint 0 through usbfs: the bytes moved, or the errno (EPIPE for a
/// stall).
fn usbfs_control(
    dev: &std::fs::File,
    request_type: u8,
    request: u8,
    value: u16,
    data: &mut [u8],
) -> Result<usize, i32> {
    use std::os::fd::AsRawFd;
    let mut t = ControlTransfer {
        request_type,
        request,
        value,
        index: 0,
        length: data.len() as u16,
        timeout: 3000,
        data: data.as_mut_ptr().cast(),
    };
    // USBDEVFS_CONTROL = _IOWR('U', 0, struct usbdevfs_ctrltransfer).
    let ioctl = 0xC000_0000u64 | (std::mem::size_of::<ControlTransfer>() as u64) << 16 | 0x5500;
    // SAFETY: a valid fd and a transfer whose buffer outlives the call.
    let n = unsafe { libc::ioctl(dev.as_raw_fd(), ioctl as _, &mut t) };
    if n < 0 {
        Err(std::io::Error::last_os_error().raw_os_error().unwrap_or(0))
    } else {
        Ok(n as usize)
    }
}

#[test]
#[ignore = "needs `sudo agent-hardware setup`"]
fn usb_display() {
    let s = Session::new();
    let data = s.ok(&["plug", "display", "--size", "1280x800", "--refresh", "75"]);
    assert_eq!(
        (
            data["kind"].as_str(),
            data["id"].as_str(),
            data["os"]["vendor_id"].as_str()
        ),
        (Some("display"), Some("display1"), Some("1d50"))
    );
    assert_eq!(
        data["state"]["native"],
        serde_json::json!({ "width": 1280, "height": 800, "refresh": 75 })
    );
    let sysfs = data["os"]["sysfs"].as_str().unwrap().to_string();
    if data["warning"].is_null() {
        // This kernel has gud: it took the display, and it is a DRM device.
        assert!(
            !data["os"]["drm_nodes"].as_array().unwrap().is_empty(),
            "{data:#}"
        );
        return;
    }
    assert!(
        data["warning"].as_str().unwrap().contains("no gud driver"),
        "{data:#}"
    );
    // Before the OS sets a mode there is nothing to see.
    let err = s.run(&[
        "screenshot",
        "display1",
        "--out",
        "/tmp/ah-none.png",
        "--timeout-ms",
        "200",
    ]);
    assert_eq!(err["error"]["code"], "TIMEOUT", "{err:#}");

    // Without the driver, this test drives the display as gud does, through usbfs: vendor
    // requests to interface 0 (include/drm/gud.h), pixels on bulk endpoint 1.
    let read = |name: &str| {
        std::fs::read_to_string(format!("{sysfs}/{name}"))
            .unwrap()
            .trim()
            .parse::<u32>()
            .unwrap()
    };
    let node = format!("/dev/bus/usb/{:03}/{:03}", read("busnum"), read("devnum"));
    let gud = Ccid::open(&node).dev;
    let get = |request: u8, len: usize| {
        let mut b = vec![0u8; len];
        let n = usbfs_control(&gud, 0xC1, request, 0, &mut b)
            .unwrap_or_else(|e| panic!("request {request:#x}: errno {e}"));
        b.truncate(n);
        b
    };
    let set = |request: u8, data: &[u8]| usbfs_control(&gud, 0x41, request, 0, &mut data.to_vec());
    let desc = get(0x01, 30);
    assert_eq!(
        (u32::from_le_bytes(desc[0..4].try_into().unwrap()), desc[4]),
        (0x1d50_614d, 1),
        "GUD magic, version 1"
    );
    assert_eq!(
        u32::from_le_bytes(desc[10..14].try_into().unwrap()),
        256 * 1024,
        "strips of at most 256 KiB"
    );
    assert_eq!(get(0x40, 32), [0x80], "XRGB8888 only");
    assert_eq!(get(0x50, 160), [7, 0, 0, 0, 0], "one HDMI connector");
    assert_eq!(get(0x54, 1), [1], "connected");
    let edid = get(0x56, 2048);
    assert_eq!(
        (edid.len(), edid.iter().fold(0u8, |a, b| a.wrapping_add(*b))),
        (128, 0),
        "an EDID block with its checksum"
    );
    let modes = get(0x55, 3072);
    let mode = |m: &[u8]| {
        (
            u16::from_le_bytes([m[4], m[5]]),
            u16::from_le_bytes([m[12], m[13]]),
            u32::from_le_bytes(m[20..24].try_into().unwrap()) & 1 << 10 != 0,
        )
    };
    let list: Vec<_> = modes.chunks(24).map(mode).collect();
    assert_eq!(
        list,
        [(1280, 800, true), (1280, 720, false), (1024, 768, false)],
        "the native mode first, preferred"
    );

    // Set 1280x720 as gud_pipe_update does, then draw a gradient in strips of 40 rows.
    let mut state = modes[24..48].to_vec();
    state.extend_from_slice(&[0x80, 0]);
    set(0x61, &state).unwrap();
    set(0x63, &[1]).unwrap();
    set(0x62, &[]).unwrap();
    set(0x64, &[1]).unwrap();
    let pixel = |x: u32, y: u32| [(x % 256) as u8, (y % 256) as u8, 0x80, 0];
    for top in (0..720).step_by(40) {
        let mut buffer = Vec::new();
        for v in [0u32, top, 1280, 40, 1280 * 40 * 4] {
            buffer.extend_from_slice(&v.to_le_bytes());
        }
        buffer.extend_from_slice(&[0, 0, 0, 0, 0]);
        set(0x60, &buffer).unwrap();
        let mut rows: Vec<u8> = (top..top + 40)
            .flat_map(|y| (0..1280).flat_map(move |x| pixel(x, y)))
            .collect();
        let ccid = Ccid {
            dev: gud.try_clone().unwrap(),
            seq: 0,
        };
        assert_eq!(ccid.bulk(0x01, &mut rows), rows.len());
    }
    let shot = std::env::temp_dir().join(format!("ah-e2e-display-{}.png", std::process::id()));
    let taken = s.ok(&[
        "screenshot",
        "display1",
        "--out",
        shot.to_str().unwrap(),
        "--settle-ms",
        "100",
    ]);
    assert_eq!(
        (
            taken["width"].as_u64(),
            taken["height"].as_u64(),
            taken["updates"].as_u64()
        ),
        (Some(1280), Some(720), Some(18)),
        "{taken:#}"
    );
    let (w, rgb) = read_png(&shot);
    for (x, y) in [(0, 0), (300, 17), (1279, 719), (640, 400)] {
        let [b, g, r, _] = pixel(x as u32, y as u32);
        assert_eq!(
            &rgb[(y * w + x) * 3..(y * w + x) * 3 + 3],
            &[r, g, b],
            "pixel {x},{y}"
        );
    }
    let _ = std::fs::remove_file(&shot);
    let o = s.ok(&["get", "display1"])["observed"].clone();
    assert_eq!(
        (o["mode"].as_str(), o["on"].as_bool(), o["bytes"].as_u64()),
        (Some("1280x720@60"), Some(true), Some(1280 * 720 * 4)),
        "{o:#}"
    );

    // Recording: the gradient, then the OS paints the screen red, then blanks it.
    let video = std::env::temp_dir().join(format!("ah-e2e-display-{}.mp4", std::process::id()));
    let video = video.to_str().unwrap();
    assert_eq!(
        s.ok(&["record", "display1", "--fps", "20"])["state"]["recording"],
        true
    );
    std::thread::sleep(Duration::from_millis(500));
    for top in (0..720).step_by(40) {
        let mut buffer = Vec::new();
        for v in [0u32, top, 1280, 40, 1280 * 40 * 4] {
            buffer.extend_from_slice(&v.to_le_bytes());
        }
        buffer.extend_from_slice(&[0, 0, 0, 0, 0]);
        set(0x60, &buffer).unwrap();
        let mut rows = [0u8, 0, 255, 0].repeat(1280 * 40); // XRGB8888 little-endian: red
        let ccid = Ccid {
            dev: gud.try_clone().unwrap(),
            seq: 0,
        };
        assert_eq!(ccid.bulk(0x01, &mut rows), rows.len());
    }
    std::thread::sleep(Duration::from_millis(500));
    set(0x64, &[0]).unwrap();
    std::thread::sleep(Duration::from_millis(400));
    let done = s.ok(&["record", "display1", "--stop", "--out", video]);
    let r = &done["recording"];
    // The panel's native size, whatever mode the OS drove; the strips were all the updates.
    assert_eq!(
        (
            r["width"].as_u64(),
            r["height"].as_u64(),
            r["fps"].as_u64(),
            r["updates"].as_u64(),
            r["still"].as_bool()
        ),
        (Some(1280), Some(800), Some(20), Some(18), Some(false)),
        "{done:#}"
    );
    let ms = r["duration_ms"].as_u64().unwrap();
    assert!(
        (1300..1900).contains(&ms) && (300..700).contains(&r["blank_ms"].as_u64().unwrap()),
        "{done:#}"
    );
    assert_eq!(
        (
            done["saved"].as_str(),
            done["device"]["state"]["recording"].as_bool()
        ),
        (Some(video), Some(false))
    );
    // Decode it back: 1280x720 letterboxed into 1280x800 is 40 black rows above and below.
    let frame_at = |secs: f64| {
        let out = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-i",
                video,
                "-ss",
                &secs.to_string(),
                "-frames:v",
                "1",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "rgb24",
                "-",
            ])
            .output()
            .unwrap();
        assert_eq!(
            out.stdout.len(),
            1280 * 800 * 3,
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        out.stdout
    };
    let near = |frame: &[u8], x: usize, y: usize, want: [u8; 3]| {
        let got = &frame[(y * 1280 + x) * 3..][..3];
        assert!(
            got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= 24),
            "pixel {x},{y}: {got:?}, not about {want:?}"
        );
    };
    let first = frame_at(0.2);
    near(&first, 640, 20, [0, 0, 0]);
    let [b, g, r_, _] = pixel(300, 17);
    near(&first, 300, 17 + 40, [r_, g, b]);
    let red = frame_at(0.8);
    near(&red, 640, 400, [255, 0, 0]);
    near(&red, 640, 790, [0, 0, 0]);
    near(&frame_at(ms as f64 / 1000.0 - 0.1), 640, 400, [0, 0, 0]);
    let _ = std::fs::remove_file(video);
    // A screen that does not change records as still; a GIF is a GIF.
    let gif = video.replace(".mp4", ".gif");
    s.ok(&["record", "display1", "--fps", "5"]);
    std::thread::sleep(Duration::from_millis(300));
    let still = s.ok(&["record", "display1", "--stop", "--out", &gif]);
    assert_eq!(
        (
            still["recording"]["still"].as_bool(),
            still["recording"]["updates"].as_u64()
        ),
        (Some(true), Some(0)),
        "{still:#}"
    );
    assert!(std::fs::read(&gif).unwrap().starts_with(b"GIF89a"));
    let _ = std::fs::remove_file(&gif);
    for (args, code) in [
        (vec!["record", "display1", "--stop"], "INVALID_ARGS"),
        (vec!["record", "display1", "--fps", "0"], "INVALID_ARGS"),
        (vec!["record", "display1", "--fps", "61"], "INVALID_ARGS"),
    ] {
        assert_eq!(s.run(&args)["error"]["code"], code, "{args:?}");
    }
    // A wrong file name is caught before the recording ends, so it is not lost.
    s.ok(&["record", "display1"]);
    assert_eq!(
        s.run(&["record", "display1", "--stop", "--out", "/tmp/ah-e2e.wav"])["error"]["code"],
        "INVALID_ARGS"
    );
    assert!(
        s.ok(&["record", "display1", "--stop"])["recording"]["frames"]
            .as_u64()
            .unwrap()
            > 0
    );
    set(0x64, &[1]).unwrap();

    // A strip off the screen stalls, and GET_STATUS says why: invalid parameter.
    let mut buffer = Vec::new();
    for v in [1270u32, 0, 20, 1, 80] {
        buffer.extend_from_slice(&v.to_le_bytes());
    }
    buffer.extend_from_slice(&[0, 0, 0, 0, 0]);
    assert_eq!(set(0x60, &buffer), Err(libc::EPIPE));
    assert_eq!(get(0x00, 1), [4]);
    // Blanking: the OS turns the display off.
    set(0x64, &[0]).unwrap();
    assert_eq!(s.ok(&["get", "display1"])["observed"]["on"], false);

    for (args, code) in [
        (vec!["press", "display1", "a"], "WRONG_KIND"),
        (vec!["screenshot", "display1"], "INVALID_ARGS"),
        (
            vec!["plug", "display", "--size", "1366x700x"],
            "INVALID_ARGS",
        ),
        (
            vec!["plug", "display", "--size", "4096x2160"],
            "INVALID_ARGS",
        ),
        (vec!["plug", "display", "--refresh", "200"], "INVALID_ARGS"),
        (vec!["plug", "keyboard", "--refresh", "60"], "INVALID_ARGS"),
    ] {
        assert_eq!(s.run(&args)["error"]["code"], code, "{args:?}");
    }
}

#[repr(C)]
struct BulkTransfer {
    ep: u32,
    len: u32,
    timeout: u32,
    data: *mut libc::c_void,
}

impl Ccid {
    fn open(node: &str) -> Self {
        use std::os::fd::AsRawFd;
        let start = Instant::now();
        let dev = loop {
            match std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(node)
            {
                Ok(f) => break f,
                Err(e) if start.elapsed() > Duration::from_secs(3) => {
                    panic!("open {node}: {e} (rerun `sudo agent-hardware setup`)")
                }
                Err(_) => std::thread::sleep(Duration::from_millis(25)),
            }
        };
        // USBDEVFS_CLAIMINTERFACE = _IOR('U', 15, unsigned int); the reader has no kernel driver.
        let mut interface: u32 = 0;
        // SAFETY: a valid fd and the int the request reads.
        assert_eq!(
            unsafe { libc::ioctl(dev.as_raw_fd(), 0x8004_550F_u64 as _, &mut interface) },
            0,
            "claiming the CCID interface"
        );
        Ccid { dev, seq: 0 }
    }

    fn bulk(&self, ep: u32, data: &mut [u8]) -> usize {
        use std::os::fd::AsRawFd;
        let mut t = BulkTransfer {
            ep,
            len: data.len() as u32,
            timeout: 3000,
            data: data.as_mut_ptr().cast(),
        };
        // USBDEVFS_BULK = _IOWR('U', 2, struct usbdevfs_bulktransfer).
        let request = 0xC000_0000u64 | (std::mem::size_of::<BulkTransfer>() as u64) << 16 | 0x5502;
        // SAFETY: a valid fd and a transfer whose buffer outlives the call.
        let n = unsafe { libc::ioctl(self.dev.as_raw_fd(), request as _, &mut t) };
        assert!(
            n >= 0,
            "bulk transfer on {ep:#x}: {}",
            std::io::Error::last_os_error()
        );
        n as usize
    }

    /// One command message and its response: (message type, status byte, error, data).
    fn message(&mut self, kind: u8, specific: [u8; 3], data: &[u8]) -> (u8, u8, u8, Vec<u8>) {
        self.seq = self.seq.wrapping_add(1);
        let mut out = vec![kind];
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&[0, self.seq]);
        out.extend_from_slice(&specific);
        out.extend_from_slice(data);
        assert_eq!(self.bulk(0x02, &mut out), out.len());
        let mut reply = vec![0u8; 512];
        let n = self.bulk(0x81, &mut reply);
        assert!(
            n >= 10 && reply[6] == self.seq,
            "a response to message {}: {:?}",
            self.seq,
            &reply[..n]
        );
        let len = u32::from_le_bytes(reply[1..5].try_into().unwrap()) as usize;
        (reply[0], reply[7], reply[8], reply[10..10 + len].to_vec())
    }

    /// An APDU through XfrBlock, following 61xx with GET RESPONSE: the data and the status.
    fn apdu(&mut self, command: &[u8]) -> (Vec<u8>, u16) {
        let (mut data, mut command) = (Vec::new(), command.to_vec());
        loop {
            let (kind, status, _, r) = self.message(0x6F, [0, 0, 0], &command);
            assert_eq!(
                (kind, status & 0x43),
                (0x80, 0),
                "a DataBlock with the card active: {r:?}"
            );
            let (body, sw) = r.split_at(r.len() - 2);
            data.extend_from_slice(body);
            let sw = u16::from_be_bytes([sw[0], sw[1]]);
            if sw >> 8 != 0x61 {
                return (data, sw);
            }
            command = vec![0x00, 0xC0, 0x00, 0x00, sw as u8];
        }
    }
}

#[test]
#[ignore = "needs `sudo agent-hardware setup`"]
fn usb_smartcard() {
    use p256::ecdsa::signature::hazmat::PrehashVerifier;
    use sha2::Digest;
    let s = Session::new();
    // A product id libccid does not list, so a running pcscd leaves the reader to this test
    // instead of claiming its interface (pcscd's path is the VM test's).
    let data = s.ok(&[
        "plug",
        "smartcard",
        "--pin",
        "24681357",
        "--product-id",
        "00ff",
    ]);
    assert_eq!(
        (data["kind"].as_str(), data["id"].as_str()),
        (Some("smartcard"), Some("card1"))
    );
    assert_eq!(data["state"]["inserted"], true);
    let node = data["os"]["usb_node"]
        .as_str()
        .unwrap_or_else(|| panic!("no usb node: {data:#}"))
        .to_string();
    // A CCID reader as smart card stacks find one: interface class 0x0B.
    let sysfs = data["os"]["sysfs"].as_str().unwrap().to_string();
    let interface = format!(
        "{sysfs}/{}:1.0/bInterfaceClass",
        sysfs.rsplit('/').next().unwrap()
    );
    assert_eq!(
        std::fs::read_to_string(&interface).unwrap().trim(),
        "0b",
        "{interface}"
    );
    let mut ccid = Ccid::open(&node);

    // Power the card: its ATR (ISO 7816-3 §8) names T=1 and the card.
    let (kind, status, _, atr) = ccid.message(0x62, [0, 0, 0], &[]);
    assert_eq!((kind, status & 3), (0x80, 0), "a powered card");
    assert_eq!(&atr[..2], &[0x3B, 0x8E], "{atr:02x?}");
    assert!(atr.windows(12).any(|w| w == b"agent-hw PIV"), "{atr:02x?}");
    assert_eq!(atr.iter().fold(0, |a, b| a ^ b) ^ atr[0], 0, "TCK");

    // PIV (NIST SP 800-73-4): select the application, read the authentication certificate,
    // prove the PIN, sign a digest, check the signature with the certificate's key.
    let (_, sw) = ccid.apdu(&[
        0x00, 0xA4, 0x04, 0x00, 0x09, 0xA0, 0x00, 0x00, 0x03, 0x08, 0x00, 0x00, 0x10, 0x00, 0x00,
    ]);
    assert_eq!(sw, 0x9000, "select PIV");
    let (cert, sw) = ccid.apdu(&[
        0x00, 0xCB, 0x3F, 0xFF, 0x05, 0x5C, 0x03, 0x5F, 0xC1, 0x05, 0x00,
    ]);
    assert_eq!((sw, cert[0]), (0x9000, 0x53), "certificate object");
    // The certificate's P-256 key: its subjectPublicKey BIT STRING, an uncompressed point.
    let at = cert
        .windows(4)
        .position(|w| w == [0x03, 0x42, 0x00, 0x04])
        .expect("a P-256 public key in the certificate");
    let public = p256::ecdsa::VerifyingKey::from_sec1_bytes(&cert[at + 3..at + 3 + 65]).unwrap();
    let digest = [0x5Au8; 32];
    let mut sign = vec![0x00, 0x87, 0x11, 0x9A, 38, 0x7C, 36, 0x82, 0x00, 0x81, 0x20];
    sign.extend_from_slice(&digest);
    sign.push(0x00);
    assert_eq!(ccid.apdu(&sign).1, 0x6982, "no signature before the PIN");
    let mut verify = vec![0x00, 0x20, 0x00, 0x80, 0x08];
    verify.extend_from_slice(b"12345678");
    assert_eq!(ccid.apdu(&verify).1, 0x63C2, "a wrong PIN: two tries left");
    let mut verify = vec![0x00, 0x20, 0x00, 0x80, 0x08];
    verify.extend_from_slice(b"24681357");
    assert_eq!(ccid.apdu(&verify).1, 0x9000);
    let (template, sw) = ccid.apdu(&sign);
    assert_eq!((sw, &template[..1]), (0x9000, &[0x7C][..]));
    let signature = p256::ecdsa::Signature::from_der(&template[4..]).unwrap();
    public
        .verify_prehash(&digest, &signature)
        .expect("the card's signature verifies");

    let o = s.ok(&["get", "card1"])["observed"].clone();
    assert_eq!(
        (
            o["signatures"].as_u64(),
            o["pin"]["verified"].as_bool(),
            o["pin"]["tries_left"].as_u64()
        ),
        (Some(1), Some(true), Some(3)),
        "{o:#}"
    );
    assert_eq!(o["powered"], true);

    // Taking the card out: the reader says so, and the card forgets the PIN.
    s.ok(&["card", "card1", "remove"]);
    let (_, status, error, _) = ccid.message(0x62, [0, 0, 0], &[]);
    assert_eq!(
        (status & 3, error),
        (2, 0xFE),
        "no card in the reader (ICC_MUTE)"
    );
    s.ok(&["card", "card1", "insert"]);
    ccid.message(0x62, [0, 0, 0], &[]);
    ccid.apdu(&[
        0x00, 0xA4, 0x04, 0x00, 0x09, 0xA0, 0x00, 0x00, 0x03, 0x08, 0x00, 0x00, 0x10, 0x00, 0x00,
    ]);
    assert_eq!(
        ccid.apdu(&sign).1,
        0x6982,
        "the PIN is asked again after a reinsert"
    );

    // An RSA-2048 card, the kind Windows' PIV minidriver uses: its 256-byte challenge goes
    // in chained APDUs (ISO 7816-4 §5.1.1.1) and its signature comes back with GET RESPONSE.
    let data = s.ok(&[
        "plug",
        "smartcard",
        "--algorithm",
        "rsa2048",
        "--product-id",
        "00fe",
    ]);
    assert_eq!(
        data["observed"]["certificate"]["algorithm"], "rsa2048",
        "{data:#}"
    );
    let mut rsa_ccid = Ccid::open(data["os"]["usb_node"].as_str().unwrap());
    rsa_ccid.message(0x62, [0, 0, 0], &[]);
    assert_eq!(
        rsa_ccid
            .apdu(&[
                0x00, 0xA4, 0x04, 0x00, 0x09, 0xA0, 0x00, 0x00, 0x03, 0x08, 0x00, 0x00, 0x10, 0x00,
                0x00
            ])
            .1,
        0x9000
    );
    let (cert, sw) = rsa_ccid.apdu(&[
        0x00, 0xCB, 0x3F, 0xFF, 0x05, 0x5C, 0x03, 0x5F, 0xC1, 0x05, 0x00,
    ]);
    assert_eq!(sw, 0x9000);
    // A 2048-bit rsaEncryption SubjectPublicKeyInfo (RFC 3279 §2.3.1) is 0x126 bytes.
    let head = [
        0x30, 0x82, 0x01, 0x22, 0x30, 0x0D, 0x06, 0x09, 0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01,
        0x01, 0x01, 0x05, 0x00,
    ];
    let at = cert
        .windows(head.len())
        .position(|w| w == head)
        .expect("an RSA-2048 key in the certificate");
    let public = <rsa::RsaPublicKey as rsa::pkcs8::DecodePublicKey>::from_public_key_der(
        &cert[at..at + 4 + 0x122],
    )
    .unwrap();
    let mut verify = vec![0x00, 0x20, 0x00, 0x80, 0x08];
    verify.extend_from_slice(b"123456\xFF\xFF");
    assert_eq!(rsa_ccid.apdu(&verify).1, 0x9000);
    // EMSA-PKCS1-v1_5 (RFC 8017 §9.2) of SHA-256("hello"), padded by the host.
    let hashed: [u8; 32] = sha2::Sha256::digest(b"hello").into();
    let info = [
        &[
            0x30, 0x31, 0x30, 0x0D, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02,
            0x01, 0x05, 0x00, 0x04, 0x20,
        ][..],
        &hashed,
    ]
    .concat();
    let block = [
        &[0x00, 0x01][..],
        &vec![0xFF; 256 - 3 - info.len()],
        &[0x00],
        &info,
    ]
    .concat();
    let template = [
        &[0x7C, 0x82, 0x01, 0x06, 0x82, 0x00, 0x81, 0x82, 0x01, 0x00][..],
        &block,
    ]
    .concat();
    let (first, rest) = template.split_at(255);
    assert_eq!(
        rsa_ccid
            .apdu(&[&[0x10, 0x87, 0x07, 0x9A, 255][..], first].concat())
            .1,
        0x9000,
        "the first part, chained"
    );
    let (response, sw) = rsa_ccid.apdu(
        &[
            &[0x00, 0x87, 0x07, 0x9A, rest.len() as u8][..],
            rest,
            &[0x00],
        ]
        .concat(),
    );
    assert_eq!((sw, &response[..1]), (0x9000, &[0x7C][..]));
    let signature = &response[response.len() - 256..];
    public
        .verify(rsa::Pkcs1v15Sign::new::<sha2::Sha256>(), &hashed, signature)
        .expect("the RSA card's signature verifies");
    assert_eq!(s.ok(&["get", "card2"])["observed"]["signatures"], 1);

    for (args, code) in [
        (vec!["card", "card1", "shuffle"], "INVALID_ARGS"),
        (vec!["plug", "smartcard", "--pin", "12ab56"], "INVALID_ARGS"),
        (
            vec![
                "plug",
                "smartcard",
                "--cert",
                "/nonexistent.pem",
                "--key",
                "/nonexistent.key",
            ],
            "INVALID_ARGS",
        ),
        (
            vec!["plug", "keyboard", "--cert", "/a", "--key", "/b"],
            "INVALID_ARGS",
        ),
        (
            vec!["plug", "smartcard", "--algorithm", "rsa4096"],
            "INVALID_ARGS",
        ),
        (
            vec!["plug", "keyboard", "--algorithm", "rsa2048"],
            "INVALID_ARGS",
        ),
        (vec!["type", "card1", "hi"], "WRONG_KIND"),
    ] {
        assert_eq!(s.run(&args)["error"]["code"], code, "{args:?}");
    }
}

/// The guest image for the VM test: `AGENT_HARDWARE_TEST_IMAGE`, or the Ubuntu minimal cloud
/// image in agent-hardware's cache.
fn test_image() -> Option<String> {
    let path = std::env::var("AGENT_HARDWARE_TEST_IMAGE")
        .ok()
        .unwrap_or_else(|| {
            format!(
                "{}/.cache/agent-hardware/images/noble-minimal.img",
                std::env::var("HOME").unwrap_or_default()
            )
        });
    std::path::Path::new(&path).is_file().then_some(path)
}

/// A PNG's width and its pixels as RGB.
fn read_png(path: &std::path::Path) -> (usize, Vec<u8>) {
    let decoder = png::Decoder::new(std::fs::File::open(path).unwrap());
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).unwrap();
    assert_eq!(info.color_type, png::ColorType::Rgb);
    buf.truncate(info.buffer_size());
    (info.width as usize, buf)
}

/// Run a shell command in the guest (as root: the guest agent runs as root); returns stdout,
/// failing on a non-zero exit.
fn guest(s: &Session, script: &str) -> String {
    let r = s.ok(&[
        "vm",
        "exec",
        "vm1",
        "--timeout-ms",
        "60000",
        "--",
        "sh",
        "-c",
        script,
    ]);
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
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "the guest never showed {what}"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Start a reader in the guest printing each event (type, code, value; reports' SYN left
/// out) of the input device whose name starts with `name`, to the file `out`.
fn guest_reader(s: &Session, name: &str, out: &str) {
    let node = poll_guest(
        s,
        name,
        &format!("grep -l '^{name}' /sys/class/input/event*/device/name | head -1 | cut -d/ -f5"),
    );
    // struct input_event is 24 bytes on x86-64.
    guest(
        s,
        &format!(
            "cat > /tmp/events.py <<'PY'
import struct, sys
f = open(sys.argv[1], 'rb')
while True:
    _, _, kind, code, value = struct.unpack('llHHi', f.read(24))
    if kind != 0:
        print(kind, code, value, flush=True)
PY
timeout 20 python3 /tmp/events.py /dev/input/{node} > {out} 2>&1 &"
        ),
    );
    std::thread::sleep(Duration::from_millis(500));
}

/// The events a `guest_reader` wrote, once all of `wanted` are among them.
fn guest_events(s: &Session, out: &str, wanted: &[(u16, u16, i32)]) -> Vec<(u16, u16, i32)> {
    let start = Instant::now();
    loop {
        let text = guest(s, &format!("cat {out}"));
        let events: Vec<(u16, u16, i32)> = text
            .lines()
            .map(|l| {
                let v: Vec<&str> = l.split(' ').collect();
                (
                    v[0].parse().unwrap(),
                    v[1].parse().unwrap(),
                    v[2].parse().unwrap(),
                )
            })
            .collect();
        if wanted.iter().all(|w| events.contains(w)) {
            return events;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "the guest never saw all of {wanted:?}: {events:?}"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// A guest script printing the tty node of the USB serial port with this vendor:product id.
fn tty(usbid: &str) -> String {
    format!("for d in /sys/class/tty/ttyACM*; do [ \"$(cat $d/device/../idVendor):$(cat $d/device/../idProduct)\" = {usbid} ] && echo /dev/${{d##*/}}; done")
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
    assert_eq!(
        (kbd["via"].as_str(), kbd["vm"].as_str()),
        (Some("vm"), Some("vm1"))
    );
    s.ok(&[
        "plug",
        "storage",
        "--vm",
        "vm1",
        "--from",
        dir.join("src").to_str().unwrap(),
    ]);
    s.ok(&["plug", "serial", "--vm", "vm1"]);
    // Small and slow: the camera's isochronous stream crosses QEMU's xHCI emulation.
    s.ok(&[
        "plug", "camera", "--vm", "vm1", "--size", "320x240", "--fps", "15",
    ]);
    s.ok(&["plug", "microphone", "--vm", "vm1"]);
    s.ok(&["plug", "speaker", "--vm", "vm1"]);
    s.ok(&["plug", "touchscreen", "--vm", "vm1"]);
    s.ok(&["plug", "pen", "--vm", "vm1"]);
    s.ok(&["plug", "security-key", "--vm", "vm1"]);
    s.ok(&["plug", "gps", "--vm", "vm1"]);
    s.ok(&["plug", "sensors", "--vm", "vm1"]);
    s.ok(&["plug", "battery", "--vm", "vm1"]);
    s.ok(&["plug", "smartcard", "--vm", "vm1"]);
    let xbox = s.ok(&["plug", "gamepad", "--xinput", "--vm", "vm1"]);
    assert_eq!(xbox["os"]["protocol"], "xinput");
    let display = s.ok(&["plug", "display", "--vm", "vm1", "--size", "1280x800"]);
    assert_eq!(display["os"]["vendor_id"], "1d50");

    // First boot installs the guest agent (cloud-init), which takes a few minutes.
    let waited = s.run(&["vm", "wait", "vm1", "--timeout-ms", "900000"]);
    assert_eq!(waited["ok"], true, "the guest never came up: {waited:#}");

    // The guest's own USB stack sees all fifteen, from the same ids as on the host.
    let lsusb = guest(&s, "lsusb");
    for pid in [
        "1209:0001",
        "1209:0003",
        "1209:0004",
        "1209:0005",
        "1209:0006",
        "1209:0007",
        "1209:0008",
        "1209:0009",
        "1209:000a",
        "1209:000b",
        "1209:000c",
        "1209:000d",
        "1209:000e",
        "1209:000f",
        "1d50:614d",
    ] {
        assert!(
            lsusb.contains(pid),
            "{pid} missing from the guest's lsusb:\n{lsusb}"
        );
    }

    // Keyboard: the guest kernel's input layer gets the keys.
    let node = guest(&s, "grep -l 'agent-hardware Keyboard' /sys/class/input/event*/device/name | head -1 | cut -d/ -f5");
    let node = node.trim().to_string();
    assert!(
        node.starts_with("event"),
        "no keyboard event node in the guest: {node:?}"
    );
    // A reader in the guest prints each key event (struct input_event, 24 bytes on x86-64).
    guest(
        &s,
        &format!(
            "cat > /tmp/keys.py <<'PY'
import struct
f = open('/dev/input/{node}', 'rb')
while True:
    _, _, kind, code, value = struct.unpack('llHHi', f.read(24))
    if kind == 1:
        print(code, value, flush=True)
PY
timeout 10 python3 /tmp/keys.py > /tmp/keys 2>&1 &"
        ),
    );
    std::thread::sleep(Duration::from_millis(500));
    s.ok(&["press", "kbd1", "shift+a"]);
    let start = Instant::now();
    loop {
        let keys = guest(&s, "cat /tmp/keys");
        if keys.contains("30 0") {
            // KEY_LEFTSHIFT is 42 and KEY_A 30 (input-event-codes.h): press, press, release, release.
            assert_eq!(
                keys.lines().collect::<Vec<_>>(),
                vec!["42 1", "30 1", "30 0", "42 0"],
                "{keys}"
            );
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "the guest got no keys: {keys:?}"
        );
        std::thread::sleep(Duration::from_millis(200));
    }

    // Storage: the guest mounts the stick, reads the host's file and leaves one of its own.
    let out = guest(&s, "set -e; d=$(ls /dev/disk/by-id/usb-agent-hw_Storage_* | head -1); mkdir -p /mnt/stick; \
        mount $d /mnt/stick; cat /mnt/stick/hello.txt; echo 'from the guest' > /mnt/stick/reply.txt; umount /mnt/stick");
    assert_eq!(out, "from the host\n");
    let listing = s.ok(&["files", "disk1"]);
    let names: Vec<_> = listing["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["path"].as_str().unwrap().to_string())
        .collect();
    assert!(
        names.iter().any(|n| n == "reply.txt"),
        "the guest's file is not on the disk: {names:?}"
    );

    // Ubuntu's minimal images leave most USB class drivers (cdc_acm, uvcvideo, snd-usb-audio,
    // hid-multitouch, the HID sensor drivers) to linux-modules-extra; loading a driver binds it
    // to the device already plugged, hid-multitouch taking the touchscreen over from
    // hid-generic, hid-sensor-hub the sensors, gud the display, xpad the Xbox 360
    // controller. The guest also needs programs that open a camera, a sound card, a smart
    // card and a display: v4l-utils, alsa-utils,
    // pcscd with libccid, OpenSC, polkitd, which pcscd asks whether a client may use it
    // (refusing all without it), libdrm's modetest, weston with seatd for a desktop, and
    // mutter (without GNOME's recommends) with gdbus for a desktop on several displays, and
    // xkbcommon's xkbcli with X11's Compose tables to read the keyboard through a layout.
    let modules = "cdc_acm uvcvideo snd-usb-audio hid_multitouch hid_sensor_hub hid_sensor_accel_3d hid_sensor_gyro_3d hid_sensor_magn_3d hid_sensor_als gud xpad";
    let r = s.ok(&["vm", "exec", "vm1", "--timeout-ms", "900000", "--", "sh", "-c", &format!(
        "{{ modprobe -a {modules} && command -v v4l2-ctl && command -v arecord && command -v pkcs11-tool && command -v modetest && command -v weston && command -v mutter && command -v gdbus && command -v xkbcli; }} >/dev/null 2>&1 || \
         {{ DEBIAN_FRONTEND=noninteractive apt-get install -y -q linux-modules-extra-$(uname -r) v4l-utils alsa-utils pcscd libccid opensc polkitd libdrm-tests weston seatd >/dev/null \
           && DEBIAN_FRONTEND=noninteractive apt-get install -y -q --no-install-recommends mutter dbus-user-session libglib2.0-bin libxkbcommon-tools libx11-data >/dev/null \
           && modprobe -a {modules}; }}")]);
    assert_eq!(
        r["exit_code"], 0,
        "no USB class drivers in the guest: {r:#}"
    );

    // Keyboard layouts: the guest's XKB reads the keyboard through each layout, composing
    // dead keys as a desktop does, and must give back every character the layout types.
    for &layout in agent_hardware_core::Layout::ALL {
        let text: String = agent_hardware_core::Keymap::new(layout)
            .all()
            .into_iter()
            .map(|(c, _)| c)
            .filter(|c| !c.is_control())
            .collect();
        guest(&s, &format!(
            "(LC_ALL=en_US.UTF-8 XCOMPOSEFILE=/usr/share/X11/locale/en_US.UTF-8/Compose timeout 30 stdbuf -oL \
              xkbcli interactive-evdev --layout {} --enable-compose > /tmp/xkb 2>&1 &); sleep 1",
            layout.name()
        ));
        s.ok(&[
            "type",
            "kbd1",
            "--layout",
            layout.name(),
            "--delay-ms",
            "2",
            &text,
        ]);
        // A line a key press: `keycode [ AD01 ] keysyms [ at ] unicode [ @ ] layout ...`.
        // Modifiers and a dead key on its own type nothing; the composed character comes
        // with the letter after it.
        let typed = || -> String {
            guest(&s, "cat /tmp/xkb")
                .lines()
                .filter_map(|line| {
                    let keysym = line.split("keysyms [ ").nth(1)?.split_whitespace().next()?;
                    let unicode = line.split("unicode [ ").nth(1)?.split(" ] layout").next()?;
                    let silent = ["Shift_", "ISO_Level3", "dead_", "Alt_"]
                        .iter()
                        .any(|p| keysym.starts_with(p));
                    (!silent).then(|| unicode.to_string())
                })
                .collect()
        };
        let start = Instant::now();
        let mut got = typed();
        while got.chars().count() < text.chars().count()
            && start.elapsed() < Duration::from_secs(10)
        {
            std::thread::sleep(Duration::from_millis(200));
            got = typed();
        }
        guest(&s, "pkill xkbcli; true");
        assert_eq!(got, text, "the {layout} layout typed something else");
    }

    // Xbox 360 controller: xpad takes it by its vendor class (FF/5D/01), whatever its id, as
    // Windows' xusb22 takes it by the XUSB10 compatible id. xpad lights the player LED as it
    // binds, over the OUT endpoint.
    let observed = wait_observed(&s, "pad1", "xpad's player LED", |o| o["led"].is_u64());
    assert!(
        (2..=5).contains(&observed["led"].as_u64().unwrap()),
        "xpad's LED command: {observed:#}"
    );
    guest_reader(&s, "Generic X-Box pad", "/tmp/xbox");
    s.ok(&["press", "pad1", "a"]);
    s.ok(&["stick", "pad1", "left", "1", "1"]);
    s.ok(&["trigger", "pad1", "rt", "1"]);
    // EV_KEY BTN_A, then EV_ABS: X and Y full (xpad turns the report's up-positive Y over,
    // to evdev's down-positive), RZ the right trigger's 0 to 255.
    guest_events(
        &s,
        "/tmp/xbox",
        &[
            (1, 304, 1),
            (1, 304, 0),
            (3, 0, 32767),
            (3, 1, -32768),
            (3, 5, 255),
        ],
    );
    s.ok(&["release", "pad1"]);
    guest_events(&s, "/tmp/xbox", &[(3, 0, 0), (3, 1, -1), (3, 5, 0)]);
    // Rumble: a game's FF_RUMBLE effect reaches the device as the controller's rumble command,
    // each motor's 16-bit strength in its top byte. struct ff_effect is 48 bytes on x86-64,
    // so EVIOCSFF is _IOW('E', 0x80, 48). The effect lasts while its file stays open: closing
    // it erases the effect, and xpad stops the motors.
    let node = poll_guest(
        &s,
        "the pad's event node",
        "grep -l '^Generic X-Box pad' /sys/class/input/event*/device/name | head -1 | cut -d/ -f5",
    );
    guest(&s, &format!(
        "cat > /tmp/rumble.py <<'PY'
import fcntl, os, struct, sys, time
fd = os.open(sys.argv[1], os.O_RDWR)
effect = bytearray(struct.pack('HhHHHHH2xHH', 0x50, -1, 0, 0, 0, 1000, 0, 0x8000, 0x4000).ljust(48, b'\\0'))
fcntl.ioctl(fd, 0x40304580, effect)
effect_id = struct.unpack_from('h', effect, 2)[0]
os.write(fd, struct.pack('llHHi', 0, 0, 0x15, effect_id, 1))
time.sleep(3)
PY
python3 /tmp/rumble.py /dev/input/{node} > /tmp/rumble 2>&1 &"
    ));
    let observed = wait_observed(&s, "pad1", "the rumble", |o| {
        o["rumble"]["left"].as_f64().is_some_and(|l| l > 0.0)
    });
    assert_eq!(
        observed["rumble"],
        serde_json::json!({ "left": 128.0 / 255.0, "right": 64.0 / 255.0 }),
        "{observed:#}"
    );
    let start = Instant::now();
    while s.ok(&["get", "pad1"])["observed"]["rumble"]["left"] != 0.0 {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "the rumble never stopped"
        );
        std::thread::sleep(Duration::from_millis(200));
    }

    // Serial: a conversation with a program in the guest. Its port and the GPS receiver's are
    // both cdc_acm ttys, told apart by product id.
    let serial = poll_guest(&s, "the serial port's tty", &tty("1209:0008"));
    guest(
        &s,
        &format!("stty -F {serial} 115200 raw -echo; printf 'AT\r\n' > {serial}"),
    );
    s.ok(&["expect", "serial1", r"AT\r\n", "--timeout-ms", "5000"]);
    s.ok(&["send", "serial1", r"OK\r\n"]);
    assert_eq!(
        guest(&s, &format!("timeout 5 head -c 4 {serial}")),
        "OK\r\n"
    );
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
    assert_eq!(
        (f[0], f[1]),
        (30.0, 0.0),
        "expected 30 whole 320x240 frames: {cam}"
    );
    // Red in BT.601 studio range is Y 82, U 90, V 240.
    for (got, want) in [(f[2], 82.0), (f[3], 90.0), (f[4], 240.0)] {
        assert!(
            (got - want).abs() <= 8.0,
            "expected red (Y 82 U 90 V 240), got {cam}"
        );
    }
    assert!(f[5] >= 1.7, "30 frames at 15 fps came in {}s", f[5]);
    assert!(
        s.ok(&["get", "cam1"])["observed"]["frames_sent"]
            .as_u64()
            .unwrap()
            >= 30
    );

    // Microphone and speaker: snd-usb-audio makes each a sound card. The guest's mixer sets
    // their volume through the feature unit; at full volume they pass audio unchanged.
    let mic = poll_guest(&s, "the microphone's sound card", &card("1209:0005"));
    let spk = poll_guest(&s, "the speaker's sound card", &card("1209:0006"));
    for c in [&mic, &spk] {
        guest(&s, &format!("amixer -c {c} scontrols | sed \"s/^[^']*'\\([^']*\\)'.*/\\1/\" | while read -r n; do \
            amixer -q -c {c} sset \"$n\" 100% unmute 2>/dev/null; amixer -q -c {c} sset \"$n\" cap 2>/dev/null; done; true"));
    }
    for id in ["mic1", "spk1"] {
        wait_observed(&s, id, "full volume, unmuted", |o| {
            o["volume_db"].as_f64() == Some(0.0) && o["muted"] == false
        });
    }

    // A 1 kHz tone at -12 dBFS (peak 8192), recorded in the guest: two seconds of it.
    s.ok(&["feed", "mic1", "tone:1000"]);
    let heard = guest(
        &s,
        &r#"set -e; a=$(date +%s.%N)
arecord -q -D hw:CARD,0 -f S16_LE -r 48000 -c 1 -t raw -s 96000 /tmp/mic.raw
b=$(date +%s.%N)
python3 - $a $b <<'PY'
import array, sys
s = array.array('h', open('/tmp/mic.raw', 'rb').read())[4800:]
crossings = sum(1 for x, y in zip(s, s[1:]) if x < 0 <= y)
print(len(s) + 4800, crossings / (len(s) / 48000), max(s), float(sys.argv[2]) - float(sys.argv[1]))
PY"#
        .replace("CARD", &mic),
    );
    let m: Vec<f64> = heard
        .split_whitespace()
        .map(|v| v.parse().unwrap())
        .collect();
    assert_eq!(m[0], 96_000.0, "{heard}");
    assert!(
        (995.0..=1005.0).contains(&m[1]),
        "expected 1 kHz, the guest heard {heard}"
    );
    assert!(
        (8100.0..=8200.0).contains(&m[2]),
        "expected a peak of 8192, the guest heard {heard}"
    );
    assert!(m[3] >= 1.9, "2 s of audio arrived in {}s", m[3]);

    // The guest plays one second of 1 kHz at -18 dBFS (peak 4096) to the speaker.
    s.ok(&["record", "spk1"]);
    guest(
        &s,
        &r#"set -e
python3 - <<'PY'
import array, math
frames = (round(4096 * math.sin(2 * math.pi * 1000 * i / 48000)) for i in range(48000))
open('/tmp/tone.raw', 'wb').write(array.array('h', (v for f in frames for v in (f, f))).tobytes())
PY
aplay -q -D hw:CARD,0 -f S16_LE -r 48000 -c 2 -t raw /tmp/tone.raw"#
            .replace("CARD", &spk),
    );
    let r = s.ok(&["record", "spk1", "--stop"])["recording"].clone();
    let ms = r["duration_ms"].as_u64().unwrap();
    // The second of tone, then 120 ms of zeros: when playback ends, snd-usb-audio's queued
    // URBs are already silence, and QEMU's xHCI sends them where vhci-hcd's unlink drops them.
    assert!(
        (990..=1150).contains(&ms),
        "expected 1 s and a little silence recorded, got {ms} ms: {r:#}"
    );
    let peak = r["peak_dbfs"].as_f64().unwrap();
    assert!(
        (-18.5..=-17.5).contains(&peak),
        "expected a -18 dBFS peak: {r:#}"
    );
    assert_eq!(r["silent"], false);

    // Touchscreen: hid-multitouch takes it, switches it to multi-touch mode (the feature report
    // in the device configuration collection) and reads every contact.
    wait_observed(&s, "touch1", "hid-multitouch's input mode", |o| {
        o["input_mode"] == "multi-touch"
    });
    guest_reader(&s, "agent-hardware Touchscreen", "/tmp/touch");
    s.ok(&["tap", "touch1", "0.25,0.75"]);
    s.ok(&["touch", "touch1", "down", "0.2,0.2"]);
    s.ok(&["touch", "touch1", "down", "0.6,0.4", "--finger", "1"]);
    s.ok(&["release", "touch1"]);
    // ABS_MT_POSITION_X 53, _Y 54, ABS_MT_TRACKING_ID 57 (input-event-codes.h).
    let events = guest_events(
        &s,
        "/tmp/touch",
        &[
            (3, 53, c(0.25)),
            (3, 54, c(0.75)),
            (3, 53, c(0.2)),
            (3, 53, c(0.6)),
            (3, 54, c(0.4)),
        ],
    );
    let ids: std::collections::BTreeSet<_> = events
        .iter()
        .filter(|e| e.0 == 3 && e.1 == 57 && e.2 >= 0)
        .map(|e| e.2)
        .collect();
    assert!(
        ids.len() >= 3,
        "the tap and the two held fingers each need a tracking id: {events:?}"
    );
    let lifts = events.iter().filter(|&&e| e == (3, 57, -1)).count();
    assert!(lifts >= 3, "every finger lifts: {events:?}");

    // Pen: hid-generic reads it as a pen on the screen, pressure and all.
    guest_reader(&s, "agent-hardware Pen", "/tmp/pen");
    s.ok(&["pen", "pen1", "down", "0.25,0.75", "--pressure", "0.8"]);
    s.ok(&["pen", "pen1", "away"]);
    // BTN_TOOL_PEN 320, BTN_TOUCH 330, ABS_X 0, ABS_PRESSURE 24.
    guest_events(
        &s,
        "/tmp/pen",
        &[
            (1, 320, 1),
            (1, 330, 1),
            (3, 0, c(0.25)),
            (3, 24, 3276),
            (1, 330, 0),
            (1, 320, 0),
        ],
    );

    // Security key: found as a FIDO hidraw node and answering CTAP2 getInfo over CTAPHID,
    // as libfido2 in the guest would ask it.
    let fido = guest(
        &s,
        r#"python3 - <<'PY'
import glob, os
node = next('/dev/' + os.path.basename(d) for d in glob.glob('/sys/class/hidraw/hidraw*')
            if open(d + '/device/report_descriptor', 'rb').read()[:3] == b'\x06\xd0\xf1')
f = os.open(node, os.O_RDWR)
def send(cid, cmd, data):
    os.write(f, b'\0' + cid + bytes([0x80 | cmd]) + len(data).to_bytes(2, 'big') + data.ljust(57, b'\0'))
def recv():
    p = os.read(f, 64)
    n = int.from_bytes(p[5:7], 'big')
    d = p[7:7 + n]
    while len(d) < n:
        d += os.read(f, 64)[5:]
    return p[4] & 0x7f, d[:n]
send(b'\xff' * 4, 6, b'12345678')
cid = recv()[1][8:12]
send(cid, 0x10, b'\x04')
cmd, r = recv()
print(cmd, r[0], b'FIDO_2_0' in r)
PY"#,
    );
    assert_eq!(
        fido.trim(),
        "16 0 True",
        "getInfo from the guest: CBOR reply, status OK, FIDO_2_0"
    );

    // GPS: a program in the guest reads NMEA from the receiver's tty, as gpsd would.
    let gps = poll_guest(&s, "the GPS receiver's tty", &tty("1209:000c"));
    s.ok(&["position", "gps1", "-33.8568,151.2153", "--alt", "4"]);
    let gga = guest(
        &s,
        &format!("stty -F {gps} raw -echo; timeout 5 grep -a -m1 '^.GPGGA,[0-9.]*,3351' {gps}"),
    );
    assert!(
        gga.contains(",3351.40800,S,15112.91800,E,1,09,0.9,4.0,M"),
        "the guest read {gga:?}"
    );

    // Sensors: hid-sensor-hub makes IIO devices of them, which iio-sensor-proxy and apps read;
    // a raw value read asks the hub for a fresh report.
    s.ok(&["sensor", "sensors1", "accel", "portrait"]);
    s.ok(&["sensor", "sensors1", "light", "512.5"]);
    let iio = |name: &str, channel: &str, shared: &str| {
        let out = poll_guest(&s, name, &format!(
            "for d in /sys/bus/iio/devices/iio:device*; do [ \"$(cat $d/name)\" = {name} ] && \
             python3 -c 'import sys; print((float(sys.argv[1]) + float(sys.argv[3])) * float(sys.argv[2]))' \
             $(cat $d/in_{channel}_raw) $(cat $d/in_{shared}_scale 2>/dev/null || echo 1) \
             $(cat $d/in_{shared}_offset 2>/dev/null || echo 0); done"));
        out.parse::<f64>()
            .unwrap_or_else(|_| panic!("{name} {channel}: {out}"))
    };
    let y = iio("accel_3d", "accel_y", "accel");
    assert!(
        (y + 9.80665).abs() < 0.05,
        "portrait: y is -1 g in m/s², the guest read {y}"
    );
    let lux = iio("als", "illuminance", "illuminance");
    assert!((lux - 512.5).abs() < 1.0, "the guest read {lux} lux");

    // Battery: the guest reads the UPS's charge through hiddev, as UPower and NUT do:
    // HIDIOCGUSAGE (include/uapi/linux/hiddev.h) for RemainingCapacity (0x850066).
    s.ok(&["battery", "bat1", "37", "--unplugged"]);
    let charge = guest(
        &s,
        r#"python3 - <<'PY'
import fcntl, glob, os, struct, time
node = next('/dev/usb/' + os.path.basename(d) for d in glob.glob('/sys/class/usbmisc/hiddev*')
            if open(d + '/device/../idProduct').read().strip() == '000e')
f = os.open(node, os.O_RDONLY)
for _ in range(50):
    # struct hiddev_usage_ref: report type (input), any report, field, usage index, usage, value.
    ref = fcntl.ioctl(f, 0xC018480B, struct.pack('IIIIIi', 1, 0xFFFFFFFF, 0, 0, 0x850066, 0))
    value = struct.unpack('IIIIIi', ref)[5]
    if value == 37:
        break
    time.sleep(0.1)
print(value)
PY"#,
    );
    assert_eq!(charge.trim(), "37", "the charge the guest read");

    // Smart card: pcscd and libccid find the reader once setup's libccid step has listed it,
    // OpenSC the PIV card; a PKCS#11 signature made with the PIN verifies against the card's
    // certificate.
    let setup = s.ok(&["setup", "--print"])["script"]
        .as_str()
        .unwrap()
        .to_string();
    let listing = &setup[setup
        .find("# >>> libccid")
        .expect("setup lists the reader with libccid")
        ..setup.find("# <<< libccid").unwrap()];
    guest(&s, &format!("set -e; {listing}"));
    let signed = guest(
        &s,
        r#"set -e; cd /tmp; m=$(find /usr/lib -name opensc-pkcs11.so | head -1); printf hello > msg
systemctl start pcscd.socket 2>/dev/null || true
for i in $(seq 50); do pkcs11-tool --module $m -T 2>/dev/null | grep -q 'token' && break; sleep 0.2; done
pkcs11-tool --module $m --read-object --type cert --id 01 -o cert.der >/dev/null 2>&1
pkcs11-tool --module $m --login --pin 123456 --sign --mechanism ECDSA-SHA256 --id 01 --signature-format openssl -i msg -o sig >/dev/null 2>&1
openssl x509 -inform der -in cert.der -pubkey -noout > pub.pem
openssl dgst -sha256 -verify pub.pem -signature sig msg"#,
    );
    assert_eq!(signed.trim(), "Verified OK");
    let card = s.ok(&["get", "card1"])["observed"].clone();
    assert_eq!(
        (
            card["signatures"].as_u64(),
            card["pin"]["verified"].as_bool()
        ),
        (Some(1), Some(true)),
        "{card:#}"
    );

    // Display: gud makes it a DRM device with a framebuffer console, which sets the native
    // mode. Pixels written to the framebuffer come back exactly in the screenshot.
    let fb = poll_guest(
        &s,
        "the display's framebuffer",
        "grep -l guddrmfb /sys/class/graphics/fb*/name | cut -d/ -f5",
    );
    guest(
        &s,
        &format!(
            "echo 0 > /sys/class/graphics/fbcon/cursor_blink; python3 -c '
import struct
w, h = 1280, 800
px = lambda c: struct.pack(\"<I\", c)
band = px(0x00FF00) * w
row = px(0xFF0000) * 640 + px(0x0000FF) * 640
open(\"/dev/{fb}\", \"wb\").write(band * 100 + row * (h - 100))
'"
        ),
    );
    let shot = dir.join("display.png");
    let taken = s.ok(&[
        "screenshot",
        "display1",
        "--out",
        shot.to_str().unwrap(),
        "--settle-ms",
        "300",
    ]);
    assert_eq!(
        (
            taken["width"].as_u64(),
            taken["height"].as_u64(),
            taken["on"].as_bool()
        ),
        (Some(1280), Some(800), Some(true)),
        "{taken:#}"
    );
    let (w, rgb) = read_png(&shot);
    let at = |x: usize, y: usize| rgb[(y * w + x) * 3..(y * w + x) * 3 + 3].to_vec();
    assert_eq!(
        (
            at(5, 5),
            at(1279, 99),
            at(10, 100),
            at(639, 799),
            at(640, 400)
        ),
        (
            vec![0, 255, 0],
            vec![0, 255, 0],
            vec![255, 0, 0],
            vec![255, 0, 0],
            vec![0, 0, 255]
        )
    );
    // A DRM client sets a smaller mode of the ones the monitor offers and draws its test
    // pattern; the screenshot follows the mode. modetest holds the mode while its input is open.
    // A recording runs through the change, at the panel's native size throughout.
    s.ok(&["record", "display1", "--fps", "10"]);
    std::thread::sleep(Duration::from_millis(500));
    guest(&s, "c=$(modetest -M gud -c | awk '/\\tconnected\\t/ {print $1; exit}'); r=$(modetest -M gud -p | awk '/^CRTCs/ {getline; getline; print $1; exit}'); \
               (timeout 30 sh -c \"sleep 30 | modetest -M gud -s $c@$r:1024x768\" >/dev/null 2>&1 &)");
    let start = Instant::now();
    while s.ok(&["get", "display1"])["observed"]["mode"] != "1024x768@60" {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "the guest never set 1024x768: {:#}",
            s.ok(&["get", "display1"])
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    let taken = s.ok(&[
        "screenshot",
        "display1",
        "--out",
        shot.to_str().unwrap(),
        "--settle-ms",
        "300",
    ]);
    assert_eq!(
        (taken["width"].as_u64(), taken["height"].as_u64()),
        (Some(1024), Some(768))
    );
    let (w, rgb) = read_png(&shot);
    // modetest's SMPTE bars: grey, yellow, cyan, ... across the top.
    let at = |x: usize, y: usize| rgb[(y * w + x) * 3..(y * w + x) * 3 + 3].to_vec();
    assert_eq!(
        (at(70, 200), at(220, 200)),
        (vec![192, 192, 192], vec![192, 192, 0])
    );
    let video = dir.join("display.mkv");
    let done = s.ok(&[
        "record",
        "display1",
        "--stop",
        "--out",
        video.to_str().unwrap(),
    ]);
    let r = &done["recording"];
    assert_eq!(
        (
            r["width"].as_u64(),
            r["height"].as_u64(),
            r["still"].as_bool()
        ),
        (Some(1280), Some(800), Some(false)),
        "{done:#}"
    );
    let frame_at = |secs: f64| {
        let out = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-i",
                video.to_str().unwrap(),
                "-ss",
                &secs.to_string(),
                "-frames:v",
                "1",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "rgb24",
                "-",
            ])
            .output()
            .unwrap();
        assert_eq!(
            out.stdout.len(),
            1280 * 800 * 3,
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        out.stdout
    };
    let near = |frame: &[u8], x: usize, y: usize, want: [u8; 3]| {
        let got = &frame[(y * 1280 + x) * 3..][..3];
        assert!(
            got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= 24),
            "pixel {x},{y}: {got:?}, not about {want:?}"
        );
    };
    // First the framebuffer's bands; last the bars, 1024x768 scaled to 1066x800 and centred.
    near(&frame_at(0.2), 640, 50, [0, 255, 0]);
    let last = frame_at(r["duration_ms"].as_u64().unwrap() as f64 / 1000.0 - 0.15);
    near(&last, 50, 400, [0, 0, 0]);
    near(
        &last,
        107 + 70 * 1066 / 1024,
        200 * 800 / 768,
        [192, 192, 192],
    );
    near(
        &last,
        107 + 220 * 1066 / 1024,
        200 * 800 / 768,
        [192, 192, 0],
    );
    let observed = s.ok(&["get", "display1"])["observed"].clone();
    assert_eq!(
        (observed["rejected"].as_u64(), observed["native"].as_str()),
        (Some(0), Some("1280x800@60")),
        "{observed:#}"
    );

    // A desktop: weston takes the display at its native mode, and a terminal on it takes
    // the agent's typing from the USB keyboard. Background programs get their standard
    // streams away from the guest agent's pipes, or `vm exec` waits for them to exit.
    guest(&s, "pkill modetest; sleep 1; mkdir -p /run/w; chmod 700 /run/w; \
               setsid -f seatd -g root </dev/null >/tmp/seatd.log 2>&1; sleep 1; \
               XDG_RUNTIME_DIR=/run/w LIBSEAT_BACKEND=seatd setsid -f weston --backend=drm --drm-device=card0 </dev/null >/tmp/weston.log 2>&1");
    let start = Instant::now();
    while s.ok(&["get", "display1"])["observed"]["mode"] != "1280x800@60"
        || !guest(&s, "ls /run/w").contains("wayland-1")
    {
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "weston never took the display: {}",
            guest(&s, "tail -20 /tmp/weston.log")
        );
        std::thread::sleep(Duration::from_millis(200));
    }
    guest(&s, "XDG_RUNTIME_DIR=/run/w WAYLAND_DISPLAY=wayland-1 setsid -f weston-terminal </dev/null >/tmp/term.log 2>&1");
    std::thread::sleep(Duration::from_secs(2));
    s.ok(&["type", "kbd1", "echo typed > /tmp/typed"]);
    s.ok(&["press", "kbd1", "enter"]);
    poll_guest(
        &s,
        "the terminal running what was typed",
        "cat /tmp/typed 2>/dev/null",
    );
    let taken = s.ok(&[
        "screenshot",
        "display1",
        "--out",
        shot.to_str().unwrap(),
        "--settle-ms",
        "300",
    ]);
    assert_eq!(
        (taken["width"].as_u64(), taken["height"].as_u64()),
        (Some(1280), Some(800))
    );
    let (w, rgb) = read_png(&shot);
    // weston's panel along the top, dark grey; the terminal's black page somewhere below it.
    let at = |x: usize, y: usize| rgb[(y * w + x) * 3..(y * w + x) * 3 + 3].to_vec();
    assert!(
        at(640, 10).iter().all(|&c| c < 0x50),
        "no panel: {:?}",
        at(640, 10)
    );
    let black = rgb.chunks(3).filter(|p| p == &[0, 0, 0]).count();
    assert!(black > 100_000, "no terminal window: {black} black pixels");

    // Several displays, laid out by the OS: where each sits, its rotation and which one is
    // primary are the desktop's settings, as with real monitors. Each gud display is a DRM
    // device of its own, and a guest without a GPU leaves wlroots 0.17 and Xorg's
    // modesetting unable to share frames between them; mutter copies to the second with
    // the CPU. It takes the seat from logind, so it runs in an autologin session on tty1.
    let second = s.ok(&["plug", "display", "--vm", "vm1", "--size", "1024x768"]);
    let mouse = s.ok(&["plug", "mouse", "--vm", "vm1"])["id"]
        .as_str()
        .unwrap()
        .to_string();
    guest(
        &s,
        r#"pkill -x weston-terminal; pkill -x weston; pkill -x seatd
for i in $(seq 50); do [ -e /dev/dri/card1 ] && break; sleep 0.2; done
mkdir -p /etc/systemd/system/getty@tty1.service.d
printf '[Service]\nExecStart=\nExecStart=-/sbin/agetty --autologin root --noclear %%I $TERM\n' > /etc/systemd/system/getty@tty1.service.d/autologin.conf
cat >> /root/.profile <<'P'
if [ "$(tty)" = /dev/tty1 ]; then
  exec dbus-run-session -- sh -c 'echo $DBUS_SESSION_BUS_ADDRESS > /run/bus-addr; exec mutter --wayland --no-x11 --display-server' >/tmp/mutter.log 2>&1
fi
P
systemctl daemon-reload; systemctl restart getty@tty1"#,
    );
    // Desktops tell the two apart by the EDID serial, which ends in the device id.
    let tail = |serial: &serde_json::Value| {
        serial
            .as_str()
            .unwrap()
            .chars()
            .rev()
            .take(13)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<String>()
    };
    let (serial1, serial2) = (
        tail(&s.ok(&["get", "display1"])["os"]["serial"]),
        tail(&second["os"]["serial"]),
    );
    let dbus = "DBUS_SESSION_BUS_ADDRESS=$(cat /run/bus-addr) gdbus call --session -d org.gnome.Mutter.DisplayConfig -o /org/gnome/Mutter/DisplayConfig -m org.gnome.Mutter.DisplayConfig";
    let start = Instant::now();
    let state = loop {
        let state = guest(&s, &format!("{dbus}.GetCurrentState 2>/dev/null; true"));
        if state.contains(&serial1) && state.contains(&serial2) {
            break state;
        }
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "mutter never showed both displays: {state}\n{}",
            guest(&s, "tail -20 /tmp/mutter.log")
        );
        std::thread::sleep(Duration::from_millis(500));
    };
    // Each monitor's connector and its first (preferred) mode, found by serial:
    // (('HDMI-1', 'AHW', 'agent-hw', '<serial>'), [('1280x800@59.910', ...
    let monitor = |serial: &str| {
        let pattern = format!("'agent-hw', '{serial}'), [('");
        let at = state
            .find(&pattern)
            .unwrap_or_else(|| panic!("{serial} not in {state}"));
        let connector = state[state[..at].rfind("('").unwrap() + 2..]
            .split('\'')
            .next()
            .unwrap()
            .to_string();
        let mode = state[at + pattern.len()..]
            .split('\'')
            .next()
            .unwrap()
            .to_string();
        (connector, mode)
    };
    let ((c1, m1), (c2, m2)) = (monitor(&serial1), monitor(&serial2));
    // display2 on the left turned a quarter (768 wide, 1024 tall), display1 to its right
    // and 100 pixels lower, primary. Method 1: temporary, not saved to monitors.xml.
    guest(&s, &format!(
        "serial=$({dbus}.GetCurrentState | sed 's/^(uint32 \\([0-9]*\\),.*/\\1/'); \
         {dbus}.ApplyMonitorsConfig $serial 1 \"[(0, 0, 1.0, uint32 1, false, [('{c2}', '{m2}', @a{{sv}} {{}})]), (768, 100, 1.0, 0, true, [('{c1}', '{m1}', {{}})])]\" '{{}}'"
    ));
    std::thread::sleep(Duration::from_secs(1));
    // The pointer shows where each display is: the USB mouse pushed up and left stops at
    // display1's top-left corner (above it, at y < 100, nothing joins the two), then
    // straight left it crosses onto display2 at y = 100, drawn turned on the rotated panel.
    let pointer = |id: &str| {
        s.ok(&[
            "screenshot",
            id,
            "--out",
            shot.to_str().unwrap(),
            "--settle-ms",
            "300",
        ]);
        let (w, rgb) = read_png(&shot);
        // The arrow's white fill; mutter's backgrounds are dark gradients.
        let white: Vec<(usize, usize)> = rgb
            .chunks(3)
            .enumerate()
            .filter(|(_, p)| p.iter().all(|&c| c > 200))
            .map(|(i, _)| (i % w, i / w))
            .collect();
        let (xs, ys) = (white.iter().map(|p| p.0), white.iter().map(|p| p.1));
        (!white.is_empty()).then(|| {
            (
                xs.clone().min().unwrap(),
                ys.clone().min().unwrap(),
                xs.max().unwrap(),
                ys.max().unwrap(),
            )
        })
    };
    s.ok(&["move", &mouse, "--", "-5000", "-5000"]);
    std::thread::sleep(Duration::from_millis(500));
    let (on1, on2) = (pointer("display1"), pointer("display2"));
    let (x0, y0, x1, y1) =
        on1.unwrap_or_else(|| panic!("no pointer on display1 (display2: {on2:?})"));
    assert!(
        x0 < 5 && y0 < 5 && on2.is_none(),
        "pointer at {on1:?} on display1, {on2:?} on display2"
    );
    assert!(
        y1 - y0 > x1 - x0,
        "an upright arrow is taller than wide: {on1:?}"
    );
    s.ok(&["move", &mouse, "--", "-300", "0"]);
    std::thread::sleep(Duration::from_millis(500));
    let (on1, on2) = (pointer("display1"), pointer("display2"));
    let (x0, y0, x1, y1) =
        on2.unwrap_or_else(|| panic!("the pointer never crossed to display2 (display1: {on1:?})"));
    // Turned a quarter, the logical y of 100 runs along the panel's x.
    assert!(
        (95..=110).contains(&x0) && on1.is_none(),
        "pointer at {on2:?} on display2, {on1:?} on display1"
    );
    assert!(
        x1 - x0 > y1 - y0,
        "a turned arrow is wider than tall: {on2:?}"
    );
    for id in ["display1", "display2"] {
        let o = s.ok(&["get", id])["observed"].clone();
        assert_eq!(
            (o["mode"].clone(), o["rejected"].as_u64()),
            (o["native"].clone(), Some(0)),
            "{id}: {o:#}"
        );
    }

    // The screen, as a PNG.
    let png = dir.join("screen.png");
    s.ok(&["vm", "screenshot", "vm1", "--out", png.to_str().unwrap()]);
    assert_eq!(&std::fs::read(&png).unwrap()[..8], b"\x89PNG\r\n\x1a\n");

    // Unplugging takes the device out of the guest.
    s.ok(&["unplug", "kbd1"]);
    let start = Instant::now();
    while guest(&s, "lsusb").contains("1209:0001") {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "the keyboard stayed in the guest"
        );
        std::thread::sleep(Duration::from_millis(200));
    }

    for (args, code) in [
        (vec!["plug", "mouse", "--vm", "nope"], "UNKNOWN_VM"),
        (vec!["vm", "exec", "nope", "--", "true"], "UNKNOWN_VM"),
        (vec!["plug", "mouse", "--via", "vm"], "INVALID_ARGS"),
        (
            vec!["plug", "mouse", "--vm", "vm1", "--via", "uinput"],
            "INVALID_ARGS",
        ),
        (vec!["vm", "start", "/nonexistent-ah.img"], "INVALID_ARGS"),
        (vec!["vm", "start", &image, "--name", "vm1"], "INVALID_ARGS"),
        (
            vec!["screenshot", "serial1", "--out", "/tmp/x.png"],
            "WRONG_KIND",
        ),
    ] {
        assert_eq!(s.run(&args)["error"]["code"], code, "{args:?}");
    }

    // Stopping the VM unplugs what was in it.
    let pid = vm["pid"].as_u64().unwrap();
    assert_eq!(
        s.ok(&["vm", "stop", "vm1"])["stopped"],
        serde_json::json!(["vm1"])
    );
    assert_eq!(s.ok(&["list"])["devices"], serde_json::json!([]));
    assert!(
        !std::path::Path::new(&format!("/proc/{pid}")).exists(),
        "QEMU outlived vm stop"
    );
    let _ = std::fs::remove_dir_all(dir);
}
