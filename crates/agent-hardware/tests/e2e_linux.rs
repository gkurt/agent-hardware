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
