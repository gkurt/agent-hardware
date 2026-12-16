//! The DirectShow camera end to end, through a real consumer: plug cameras with the
//! backend, then have ffmpeg list them and capture from them as any DirectShow app would.
//!
//! Writes (then removes) this user's own HKCU registrations, and needs no administrator.
//! The capture test needs `ffmpeg` on PATH and is skipped, saying so, without it.
#![cfg(windows)]

use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use agent_hardware_core::{
    yuv, Backend, CardSpec, DeviceKind, DisplayMode, GamepadModel, KeySpec, Pattern, PlugSpec, Via,
    VideoFormat,
};
use agent_hardware_vcam::format::Geometry;
use agent_hardware_vcam::registry::{self, Registration};

const W: u16 = 320;
const H: u16 = 240;
const RED: [u8; 3] = [255, 0, 0];
const BLUE: [u8; 3] = [0, 0, 255];
const GREEN: [u8; 3] = [0, 255, 0];

fn backend() -> Box<dyn Backend> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let all = agent_hardware_windows::backends(rt.handle().clone());
    let dshow = all
        .into_iter()
        .find(|b| b.via() == Via::Dshow)
        .expect("the dshow backend");
    let status = dshow.status();
    assert!(status.available, "dshow unavailable: {status:?}");
    dshow
}

fn spec(tag: &str) -> PlugSpec {
    PlugSpec {
        id: format!("cam{tag}"),
        kind: DeviceKind::Camera,
        name: format!("agent-hardware Test Camera {tag} {}", std::process::id()),
        vendor_id: 0x1209,
        product_id: 0x0003,
        serial: format!("AH{}-test{tag}", std::process::id()),
        video: VideoFormat {
            width: W,
            height: H,
            fps: 15,
        },
        disk: None,
        key: KeySpec::default(),
        card: CardSpec::default(),
        display: DisplayMode::default(),
        model: GamepadModel::Generic,
        absolute: false,
        battery: false,
        ports: 1,
        scanner: false,
        network: agent_hardware_core::NetworkSpec::default(),
    }
}

/// A YUY2 frame whose top half is `top` and bottom half `bottom`, so a capture shows both
/// the color and which way up the rows arrived.
fn split(top: [u8; 3], bottom: [u8; 3]) -> Vec<u8> {
    let (w, h) = (W as usize, H as usize);
    let mut out = Vec::with_capacity(w * h * 2);
    for row in 0..h {
        let [y, u, v] = yuv(if row < h / 2 { top } else { bottom });
        out.extend([y, u, y, v].repeat(w / 2));
    }
    out
}

fn has_ffmpeg() -> bool {
    Command::new("ffmpeg")
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok()
}

fn listed() -> String {
    let out = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-f",
            "dshow",
            "-list_devices",
            "true",
            "-i",
            "dummy",
        ])
        .output()
        .expect("ffmpeg on PATH");
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn is_listed(name: &str) -> bool {
    listed().contains(&format!("\"{name}\""))
}

fn ffmpeg_capture(name: &str, pixel_format: &str, frames: u32) -> Command {
    let mut cmd = Command::new("ffmpeg");
    cmd.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "dshow",
        "-pixel_format",
        pixel_format,
        "-video_size",
        &format!("{W}x{H}"),
    ])
    .arg("-i")
    .arg(format!("video={name}"))
    .args([
        "-frames:v",
        &frames.to_string(),
        "-f",
        "rawvideo",
        "-pix_fmt",
        "rgb24",
        "-",
    ]);
    cmd
}

/// Capture `frames` frames as `pixel_format` and return the last one, RGB24 top-down.
fn capture(name: &str, pixel_format: &str, frames: u32) -> Vec<u8> {
    let out = ffmpeg_capture(name, pixel_format, frames)
        .output()
        .expect("ffmpeg on PATH");
    assert!(
        out.status.success(),
        "ffmpeg -pixel_format {pixel_format} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let size = W as usize * H as usize * 3;
    assert_eq!(
        out.stdout.len(),
        size * frames as usize,
        "{pixel_format}: {frames} whole frames"
    );
    out.stdout[out.stdout.len() - size..].to_vec()
}

fn pixel(frame: &[u8], x: usize, y: usize) -> [u8; 3] {
    let at = (y * W as usize + x) * 3;
    [frame[at], frame[at + 1], frame[at + 2]]
}

fn assert_near(got: [u8; 3], want: [u8; 3], what: &str) {
    let close = got
        .iter()
        .zip(want)
        .all(|(g, w)| (*g as i32 - w as i32).abs() <= 24);
    assert!(close, "{what}: got {got:?}, want {want:?}");
}

fn assert_split(frame: &[u8], top: [u8; 3], bottom: [u8; 3], what: &str) {
    let (w, h) = (W as usize, H as usize);
    assert_near(pixel(frame, w / 2, h / 4), top, &format!("{what}, top"));
    assert_near(
        pixel(frame, w / 2, h * 3 / 4),
        bottom,
        &format!("{what}, bottom"),
    );
}

#[test]
fn ffmpeg_lists_streams_and_loses_two_cameras() {
    if !has_ffmpeg() {
        eprintln!("skipped: ffmpeg is not on PATH");
        return;
    }
    let backend = backend();
    let a_spec = spec("A");
    let b_spec = spec("B");
    let a = backend.plug(&a_spec).expect("plug A");
    a.video().unwrap().show_frame(Arc::new(split(RED, BLUE)));
    let details = a.details();
    assert_eq!(details["friendly_name"], a_spec.name.as_str());
    assert!(std::path::Path::new(details["dll"].as_str().unwrap()).is_file());

    assert!(is_listed(&a_spec.name), "A is not listed:\n{}", listed());

    // Every offered type, converted by the filter, arrives right way up and in color.
    for pixel_format in ["yuyv422", "bgr0", "bgr24"] {
        let frame = capture(&a_spec.name, pixel_format, 5);
        assert_split(&frame, RED, BLUE, pixel_format);
    }

    // While an app pulls, the device sees it and what it negotiated.
    let mut running = ffmpeg_capture(&a_spec.name, "bgr24", 45)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut seen = serde_json::Value::Null;
    for _ in 0..40 {
        std::thread::sleep(Duration::from_millis(100));
        seen = a.observed();
        if seen["streaming"] == true {
            break;
        }
    }
    assert_eq!(seen["streaming"], true, "{seen}");
    assert_eq!(seen["format"], format!("RGB24 {W}x{H}@15"), "{seen}");
    assert_eq!(seen["viewers"][0]["pid"], running.id(), "{seen}");
    assert!(seen["frames_delivered"].as_u64().unwrap() > 0, "{seen}");
    assert!(running.wait().unwrap().success());

    // A second camera beside the first, each with its own picture.
    let b = backend.plug(&b_spec).expect("plug B");
    b.video().unwrap().show_pattern(Pattern::Color(GREEN));
    let names = listed();
    assert!(
        names.contains(&a_spec.name) && names.contains(&b_spec.name),
        "both should be listed:\n{names}"
    );
    assert_ne!(a.details()["clsid"], b.details()["clsid"]);
    assert_split(&capture(&b_spec.name, "yuyv422", 5), GREEN, GREEN, "B");
    assert_split(
        &capture(&a_spec.name, "yuyv422", 5),
        RED,
        BLUE,
        "A beside B",
    );

    // A new feed shows in the next capture.
    a.video().unwrap().show_pattern(Pattern::Color(BLUE));
    std::thread::sleep(Duration::from_millis(200));
    assert_split(&capture(&a_spec.name, "bgr24", 3), BLUE, BLUE, "A refed");

    a.unplug().unwrap();
    drop(a);
    let names = listed();
    assert!(
        !names.contains(&a_spec.name),
        "A is still listed after unplug:\n{names}"
    );
    assert!(names.contains(&b_spec.name), "B went with A:\n{names}");
    drop(b);
    assert!(!is_listed(&b_spec.name), "B is still listed after drop");
}

/// A registration whose daemon died is swept by the next backend start.
#[test]
fn a_dead_daemons_camera_is_swept() {
    let mut child = Command::new("cmd").args(["/c", "exit"]).spawn().unwrap();
    let pid = child.id();
    child.wait().unwrap();
    let clsid = agent_hardware_vcam::clsid_for(&format!("AH{pid}-stale"));
    let name = format!("agent-hardware Stale Camera {}", std::process::id());
    registry::register(&Registration {
        clsid,
        name: name.clone(),
        dll: std::env::temp_dir().join("agent_hardware_vcam-missing.dll"),
        section: registry::section_name(&clsid, pid, 0),
        geometry: Geometry {
            width: 64,
            height: 48,
            fps: 30,
        },
        owner_pid: pid,
        owner_started: 1,
    })
    .unwrap();
    assert!(registry::config(&clsid).is_some());
    let _backend = backend();
    assert!(
        registry::config(&clsid).is_none(),
        "the stale registration survived"
    );
    // That DirectShow apps no longer list it, where ffmpeg is here to ask.
    if has_ffmpeg() {
        assert!(!is_listed(&name));
    } else {
        eprintln!("not checked: ffmpeg is not on PATH to list DirectShow devices");
    }
}
