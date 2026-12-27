//! `--via dshow`: a camera as a DirectShow capture source registered for this user.
//!
//! No driver, no signature, no administrator: `agent-hardware-vcam`'s filter DLL is
//! registered as a COM server under `HKCU\Software\Classes` and listed in the video-input
//! category, and apps that list cameras through DirectShow (browsers, Zoom, Teams, OBS,
//! ffmpeg) load it into their own process. Media Foundation-only apps (the Camera app,
//! Store apps) do not enumerate DirectShow filters and do not see it.
//!
//! Each camera gets its own CLSID, derived from its serial ([`agent_hardware_vcam::clsid_for`]),
//! and its own named section. A thread here publishes the newest frame into the section at
//! the camera's frame rate, repeating a still picture as a camera pointed at a still scene
//! does; that steady publishing is also how the filter knows the daemon is alive. The
//! filter offers the frames as YUY2 unchanged, or as RGB32 or RGB24 converted from them.
//!
//! The registration names the daemon's pid and start time. Unplug and drop remove it; one
//! left by a daemon that died is removed by the next backend start or plug.
//!
//! The DLL: a release ships `agent_hardware_vcam.dll` beside `agent-hardware.exe`, a dev
//! build finds cargo's copy in `target\<profile>\deps`, and `AGENT_HARDWARE_VCAM_DLL`
//! overrides both ([`agent_hardware_vcam::install`]). What COM loads is a copy in
//! `%LOCALAPPDATA%\agent-hardware\vcam` named after its contents, so an app holding the
//! DLL loaded never blocks a rebuild or an upgrade.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use agent_hardware_core::{
    Backend, BackendStatus, Device, DeviceKind, Error, ErrorCode, Frame, InputEvent, Pattern,
    PlugSpec, Result, State, Via, VideoFormat, VideoSink,
};
use agent_hardware_vcam::channel::Writer;
use agent_hardware_vcam::format::Geometry;
use agent_hardware_vcam::install;
use agent_hardware_vcam::registry::{self, Registration};
use serde_json::{json, Value};
use windows::core::GUID;

/// Distinguishes the sections of successive plugs in one daemon, so a replug with another
/// size never meets a section an app still maps from the last one.
static PLUGS: AtomicU32 = AtomicU32::new(0);

pub struct DshowBackend;

impl DshowBackend {
    pub fn new() -> Self {
        // A daemon that died left its cameras listed; nothing else will ever remove them.
        registry::sweep_stale();
        sweep_copies();
        DshowBackend
    }
}

impl Backend for DshowBackend {
    fn via(&self) -> Via {
        Via::Dshow
    }

    fn kinds(&self) -> &'static [DeviceKind] {
        &[DeviceKind::Camera]
    }

    fn status(&self) -> BackendStatus {
        let (available, reason, fix) = match install::shipped() {
            Ok(_) => (true, None, None),
            Err(looked) => (false, Some(missing(&looked)), Some(FIX.to_string())),
        };
        BackendStatus {
            via: Via::Dshow,
            available,
            kinds: self.kinds().to_vec(),
            reason,
            fix,
        }
    }

    fn plug(&self, spec: &PlugSpec) -> Result<Box<dyn Device>> {
        match spec.kind {
            DeviceKind::Camera => Ok(Box::new(DshowCamera::plug(spec)?)),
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
                format!("a DirectShow source cannot be a {}", spec.kind.name()),
            )),
        }
    }
}

const FIX: &str = "put agent_hardware_vcam.dll beside agent-hardware.exe (release builds ship it there; \
                   `cargo build -p agent-hardware-vcam` makes it), or set AGENT_HARDWARE_VCAM_DLL to its path";

fn missing(looked: &[PathBuf]) -> String {
    let places: Vec<String> = looked.iter().map(|p| p.display().to_string()).collect();
    format!(
        "the camera filter {} was not found (looked in {})",
        install::DLL_NAME,
        places.join(", ")
    )
}

/// Delete installed DLL copies that no registration names.
fn sweep_copies() {
    let keep: Vec<PathBuf> = registry::ours()
        .into_iter()
        .filter_map(|(_, r)| r.map(|r| r.dll))
        .collect();
    install::sweep(&keep);
}

/// What the camera shows.
enum Source {
    Pattern(Pattern),
    Frame(Frame),
}

/// What the publishing thread and the device share.
struct Shared {
    format: VideoFormat,
    source: Mutex<Source>,
    stop: AtomicBool,
}

impl Shared {
    fn source(&self) -> MutexGuard<'_, Source> {
        self.source.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub struct DshowCamera {
    clsid: GUID,
    registration: Registration,
    shared: Arc<Shared>,
    writer: Arc<Writer>,
    thread: Mutex<Option<JoinHandle<()>>>,
    unplugged: AtomicBool,
}

impl DshowCamera {
    fn plug(spec: &PlugSpec) -> Result<Self> {
        registry::sweep_stale();
        let clsid = agent_hardware_vcam::clsid_for(&spec.serial);
        if registry::config(&clsid).is_some() {
            // The sweep left it, so its owner lives: another daemon holds this serial.
            return Err(Error::new(
                ErrorCode::Internal,
                format!(
                    "camera {} is already registered by a running daemon",
                    registry::braced(&clsid)
                ),
            ));
        }
        let shipped = install::shipped().map_err(|looked| {
            Error::new(ErrorCode::BackendUnavailable, missing(&looked)).with_fix(FIX)
        })?;
        let dll = install::install(&shipped)
            .map_err(|e| Error::from_io("install the camera filter", &e))?;

        let pid = std::process::id();
        let owner_started = registry::process_started(pid)
            .ok_or_else(|| Error::internal("cannot read this process's start time"))?;
        let f = spec.video;
        let geometry = Geometry {
            width: f.width as u32,
            height: f.height as u32,
            fps: f.fps as u32,
        };
        let section = registry::section_name(&clsid, pid, PLUGS.fetch_add(1, Ordering::Relaxed));
        let writer = Writer::create(&section, geometry.width, geometry.height, geometry.fps)
            .map_err(|e| Error::internal(format!("create the camera's frame section: {e}")))?;
        let writer = Arc::new(writer);

        let shared = Arc::new(Shared {
            format: f,
            source: Mutex::new(Source::Pattern(Pattern::Bars)),
            stop: AtomicBool::new(false),
        });
        let thread = {
            let (shared, writer) = (shared.clone(), writer.clone());
            std::thread::Builder::new()
                .name(format!("dshow-{}", spec.id))
                .spawn(move || publish(&shared, &writer))
                .map_err(|e| Error::from_io("start the camera's frame thread", &e))?
        };
        let registration = Registration {
            clsid,
            name: spec.name.clone(),
            dll,
            section,
            geometry,
            owner_pid: pid,
            owner_started,
        };
        let camera = DshowCamera {
            clsid,
            registration,
            shared,
            writer,
            thread: Mutex::new(Some(thread)),
            unplugged: AtomicBool::new(false),
        };
        // Registered last: an app that lists the camera finds frames already flowing.
        registry::register(&camera.registration)
            .map_err(|e| Error::internal(format!("register the camera under HKCU: {e}")))?;
        Ok(camera)
    }

    fn stop(&self) {
        if self.unplugged.swap(true, Ordering::AcqRel) {
            return;
        }
        // The listing goes first, so no app finds the camera after its frames stop.
        registry::unregister(&self.clsid);
        self.shared.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = thread.join();
        }
        sweep_copies();
    }
}

/// Publish the newest frame at the camera's rate until stopped. A pattern renders frame
/// `n` (so `bars` moves); a still frame or flat color is published again unchanged, which
/// is what tells the filter the daemon is still here.
fn publish(shared: &Shared, writer: &Writer) {
    let format = shared.format;
    let fps = format.fps.max(1) as u64;
    let started = Instant::now();
    let mut cached: Option<(Pattern, Frame)> = None;
    let mut n = 0u64;
    while !shared.stop.load(Ordering::Acquire) {
        let frame = match &*shared.source() {
            Source::Frame(frame) => frame.clone(),
            Source::Pattern(Pattern::Bars) => Arc::new(Pattern::Bars.render(format, n)),
            Source::Pattern(p @ Pattern::Color(_)) => match &cached {
                Some((q, frame)) if q == p => frame.clone(),
                _ => {
                    let frame = Arc::new(p.render(format, n));
                    cached = Some((*p, frame.clone()));
                    frame
                }
            },
        };
        writer.publish(&frame);
        n += 1;
        if let Some(nap) =
            Duration::from_nanos(n * 1_000_000_000 / fps).checked_sub(started.elapsed())
        {
            std::thread::sleep(nap);
        }
    }
}

impl VideoSink for DshowCamera {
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

impl Device for DshowCamera {
    fn send(&self, _event: &InputEvent, _state: &State) -> Result<()> {
        Err(Error::new(
            ErrorCode::WrongKind,
            "this device takes no input events",
        ))
    }

    fn details(&self) -> Value {
        let r = &self.registration;
        json!({
            "clsid": registry::braced(&r.clsid),
            "friendly_name": r.name,
            "dll": r.dll.display().to_string(),
            "section": r.section,
        })
    }

    fn observed(&self) -> Value {
        let viewers = self.writer.viewers();
        let g = self.registration.geometry;
        let format = |s: Option<agent_hardware_vcam::format::Subtype>| {
            s.map(|s| format!("{} {}x{}@{}", s.name(), g.width, g.height, g.fps))
        };
        json!({
            "streaming": !viewers.is_empty(),
            "viewers": viewers.iter().map(|v| json!({ "pid": v.pid, "format": format(v.subtype) })).collect::<Vec<_>>(),
            "format": viewers.first().and_then(|v| format(v.subtype)),
            "frames_delivered": self.writer.delivered(),
            "frames_published": self.writer.published(),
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

impl Drop for DshowCamera {
    fn drop(&mut self) {
        self.stop();
    }
}
