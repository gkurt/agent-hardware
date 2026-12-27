//! `--via hal`: microphones and speakers made by agent-hardware's Audio Server Plug-in
//! (drivers/macos-audio), which `agent-hardware setup` installs into coreaudiod.
//!
//! Each device is a pump thread talking to the plug-in through custom properties: a
//! microphone's sound is made by its [`Player`] only while some app reads the device, and
//! queued a little ahead of the reader; a speaker's sound is drained from the plug-in and
//! recorded while a recording runs. Both call the plug-in every [`TICK`], which is also what
//! keeps the device alive there: a daemon that dies takes its devices with it within seconds.
//!
//! A headset is the sound half of one: a microphone and a speaker of the same name, which
//! apps list among inputs and outputs as they list a USB headset's two sides. Its call
//! buttons and battery are HID: a HID device of the same name beside them, with the USB
//! headset's reports ([`crate::iohid::HidSide`]). macOS makes one only for an entitled
//! process, so without the entitlement the headset is its sound alone; `plug` says so (the
//! backend's caveat), and `get` too.

use crate::coreaudio::{self, AudioObjectID, PLUGIN_VERSION};
use crate::iohid::{self, HidSide};
use agent_hardware_core::{
    dbfs, AudioSink, Backend, BackendStatus, Device, DeviceKind, Error, ErrorCode, InputEvent,
    Player, PlugSpec, Recorder, Recording, Result, Sound, State, Tape, Via, SAMPLE_RATE,
};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const TICK: Duration = Duration::from_millis(20);
/// How far ahead of the reader a microphone's sound is queued: three ticks, so one late
/// tick does not starve it.
const MIC_AHEAD_FRAMES: u64 = SAMPLE_RATE as u64 * 60 / 1000;
const SPEAKER_CHANNELS: u16 = 2;
/// Peaks kept for a speaker's level: the last 200 ms of ticks.
const LEVEL_WINDOW: usize = 10;
const FIX: &str = "sudo agent-hardware setup";
/// Where `setup` installs the plug-in.
pub const BUNDLE: &str = "/Library/Audio/Plug-Ins/HAL/AgentHardwareAudio.driver";

pub struct HalBackend;

impl HalBackend {
    /// The plug-in coreaudiod has loaded, if it is the version this build speaks; otherwise
    /// why not, and the fix.
    fn plugin(&self) -> std::result::Result<AudioObjectID, (String, &'static str)> {
        if crate::setup::PLUGIN_BINARY.is_empty() {
            return Err((
                "this agent-hardware was built without the macOS SDK, so it carries no audio plug-in".into(),
                "xcode-select --install, then rebuild agent-hardware",
            ));
        }
        let Some(plugin) = coreaudio::plugin() else {
            return Err(if std::path::Path::new(BUNDLE).exists() {
                (
                    "the audio plug-in is installed but coreaudiod has not loaded it".into(),
                    "sudo killall coreaudiod",
                )
            } else {
                (
                    "agent-hardware's audio plug-in is not installed".into(),
                    FIX,
                )
            });
        };
        match coreaudio::plugin_version(plugin) {
            Some(v) if v == PLUGIN_VERSION => Ok(plugin),
            v => Err((
                format!(
                    "the installed audio plug-in is version {}, this agent-hardware needs {PLUGIN_VERSION}",
                    v.as_deref().unwrap_or("unknown")
                ),
                FIX,
            )),
        }
    }
}

impl Backend for HalBackend {
    fn via(&self) -> Via {
        Via::Hal
    }

    fn kinds(&self) -> &'static [DeviceKind] {
        &[
            DeviceKind::Microphone,
            DeviceKind::Speaker,
            DeviceKind::Headset,
        ]
    }

    fn caveat(&self, kind: DeviceKind) -> Option<String> {
        (kind == DeviceKind::Headset && !iohid::entitled()).then(|| HEADSET_HALF.to_string())
    }

    /// The headset's HID device reports it, where macOS makes one.
    fn battery(&self, kind: DeviceKind) -> bool {
        kind == DeviceKind::Headset && iohid::entitled()
    }

    fn status(&self) -> BackendStatus {
        let problem = self.plugin().err();
        BackendStatus {
            via: Via::Hal,
            available: problem.is_none(),
            kinds: self.kinds().to_vec(),
            fix: problem.as_ref().map(|(_, fix)| fix.to_string()),
            reason: problem.map(|(reason, _)| reason),
        }
    }

    fn plug(&self, spec: &PlugSpec) -> Result<Box<dyn Device>> {
        match spec.kind {
            DeviceKind::Microphone | DeviceKind::Speaker => {
                Ok(Box::new(self.make(spec, spec.kind, "")?))
            }
            DeviceKind::Headset => {
                // The microphone first: if the speaker fails, the microphone drops with it.
                let microphone = self.make(spec, DeviceKind::Microphone, ".mic")?;
                let speaker = self.make(spec, DeviceKind::Speaker, ".spk")?;
                let controls = iohid::entitled().then(|| HidSide::new(spec)).transpose()?;
                Ok(Box::new(HalHeadset {
                    microphone,
                    speaker,
                    controls,
                }))
            }
            DeviceKind::Keyboard
            | DeviceKind::Mouse
            | DeviceKind::Gamepad
            | DeviceKind::Camera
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
            | DeviceKind::Printer
            | DeviceKind::Midi
            | DeviceKind::Scanner
            | DeviceKind::Printer3d
            | DeviceKind::Network
            | DeviceKind::Bluetooth
            | DeviceKind::Ble => Err(Error::new(
                ErrorCode::Unsupported,
                format!("the audio plug-in cannot make a {}", spec.kind.name()),
            )),
        }
    }
}

impl HalBackend {
    /// A microphone or speaker (`kind`) of the plug-in, named as `spec` says; `suffix` tells
    /// a headset's two apart in their UIDs.
    fn make(&self, spec: &PlugSpec, kind: DeviceKind, suffix: &str) -> Result<HalDevice> {
        let input = kind == DeviceKind::Microphone;
        let plugin = self.plugin().map_err(|(reason, fix)| {
            Error::new(ErrorCode::BackendUnavailable, reason).with_fix(fix)
        })?;
        // The UID names the daemon, so two sessions' devices never collide, and is what the
        // OS's default-device settings remember the device by.
        let uid = format!(
            "dev.agent-hardware.{}.{}{suffix}",
            std::process::id(),
            spec.serial
        );
        let device = add(plugin, &uid, &spec.name, input)?;
        let shared = Arc::new(Mutex::new(Shared::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let object = Arc::new(AtomicU32::new(device));
        let pump = Pump {
            uid: uid.clone(),
            name: spec.name.clone(),
            input,
            shared: Arc::clone(&shared),
            stop: Arc::clone(&stop),
            object: Arc::clone(&object),
        };
        let thread = std::thread::Builder::new()
            .name(format!("hal-{}", spec.id))
            .spawn(move || pump.run())
            .map_err(|e| Error::internal(format!("starting the audio thread: {e}")))?;
        Ok(HalDevice {
            kind,
            uid,
            name: spec.name.clone(),
            shared,
            stop,
            object,
            thread: Mutex::new(Some(thread)),
        })
    }
}

/// What a `hal` headset lacks without the HID entitlement, which `plug` warns of and `get`
/// repeats.
const HEADSET_HALF: &str = "on macOS a headset is its sound only, a microphone and a speaker of its name: its call buttons and battery are HID, \
     which macOS makes only for a process signed with the HID entitlement, as a release is, so it has neither, and `press` on it fails";
/// What sets a `hal` headset apart from a USB one, for `get`.
const HEADSET_APART: &str = "on macOS a headset is three devices of its name: a microphone, a speaker, and a HID device with its call buttons and battery";

/// A headset: a microphone and a speaker of one name, and where macOS makes HID devices, one
/// with its call buttons and battery.
pub struct HalHeadset {
    microphone: HalDevice,
    speaker: HalDevice,
    controls: Option<HidSide>,
}

impl HalHeadset {
    fn controls(&self) -> Result<&HidSide> {
        self.controls
            .as_ref()
            .ok_or_else(|| Error::new(ErrorCode::Unsupported, HEADSET_HALF))
    }
}

impl Device for HalHeadset {
    fn send(&self, event: &InputEvent, state: &State) -> Result<()> {
        self.controls()?.function.send(event, state)
    }

    fn report(&self, state: &State) -> Result<()> {
        self.controls()?.function.report(state)
    }

    fn details(&self) -> Value {
        let (buttons, note) = match &self.controls {
            Some(c) => {
                let mut d = c.function.details();
                d["transport"] = json!("IOHIDUserDevice");
                (d, HEADSET_APART)
            }
            None => (Value::Null, HEADSET_HALF),
        };
        json!({ "microphone": self.microphone.details(), "speaker": self.speaker.details(), "buttons": buttons, "note": note })
    }

    fn observed(&self) -> Value {
        let mut o =
            json!({ "microphone": self.microphone.observed(), "speaker": self.speaker.observed() });
        if let Some(c) = &self.controls {
            o["leds"] = c.function.observed()["leds"].take();
            o["reports_sent"] = json!(c.sent());
        }
        o
    }

    fn audio(&self) -> Option<&dyn AudioSink> {
        self.microphone.audio()
    }

    fn recorder(&self) -> Option<&dyn Recorder> {
        self.speaker.recorder()
    }

    fn unplug(&self) -> Result<()> {
        if let Some(controls) = &self.controls {
            controls.unplug();
        }
        let microphone = self.microphone.unplug();
        self.speaker.unplug().and(microphone)
    }
}

/// Add a device to the plug-in and wait for the HAL to list it.
fn add(plugin: AudioObjectID, uid: &str, name: &str, input: bool) -> Result<AudioObjectID> {
    coreaudio::plug(plugin, uid, name, input)?;
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if let Some(id) = coreaudio::device_by_uid(uid) {
            return Ok(id);
        }
        if Instant::now() > deadline {
            let _ = coreaudio::unplug(plugin, uid);
            return Err(Error::new(
                ErrorCode::Timeout,
                "the audio plug-in added the device but CoreAudio never listed it",
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[derive(Debug, Default)]
struct Shared {
    player: Player,
    tape: Tape,
    /// Some app reads the microphone or plays to the speaker.
    streaming: bool,
    frames_sent: u64,
    frames_received: u64,
    /// The plug-in's counts: frames a reading microphone had nothing queued for, frames a
    /// speaker played faster than the daemon drained them.
    starved: u64,
    dropped: u64,
    peaks: VecDeque<u16>,
    /// The last error talking to the plug-in, while it lasts.
    error: Option<String>,
    /// Times the device was added again after coreaudiod restarted.
    readded: u32,
}

struct Pump {
    uid: String,
    name: String,
    input: bool,
    shared: Arc<Mutex<Shared>>,
    stop: Arc<AtomicBool>,
    object: Arc<AtomicU32>,
}

fn ms(frames: u64) -> u64 {
    frames * 1000 / SAMPLE_RATE as u64
}

impl Pump {
    fn lock(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn run(self) {
        let mut next = Instant::now();
        let mut lost_since: Option<Instant> = None;
        // The system defaults the device is, looked at every second: coreaudiod starts again
        // without the device and picks other defaults, so the device claims these back once
        // it is re-added, as it had them (the user's choice, or `default`'s).
        let mut defaults: Vec<u32> = Vec::new();
        let mut ticks: u32 = 0;
        while !self.stop.load(Ordering::Relaxed) {
            let device = self.object.load(Ordering::Relaxed);
            match coreaudio::status(device) {
                Ok(status) => {
                    lost_since = None;
                    if ticks % 50 == 0 {
                        defaults = coreaudio::defaults_of(device);
                    }
                    ticks = ticks.wrapping_add(1);
                    self.tick(device, status);
                }
                Err(code) => {
                    // coreaudiod restarted (setup, a crash, `killall coreaudiod`): the plug-in
                    // came back empty. Add the device again once it is there, under the same
                    // UID, so apps and the default-device settings find it as before.
                    let since = *lost_since.get_or_insert_with(Instant::now);
                    {
                        let mut s = self.lock();
                        s.streaming = false;
                        s.error = Some(format!(
                            "the audio plug-in stopped answering (CoreAudio error {code})"
                        ));
                    }
                    if since.elapsed() > Duration::from_millis(500) {
                        if let Some(plugin) = coreaudio::plugin() {
                            if let Ok(id) = add(plugin, &self.uid, &self.name, self.input) {
                                self.object.store(id, Ordering::Relaxed);
                                for selector in &defaults {
                                    let _ = coreaudio::make_default(*selector, id);
                                }
                                let mut s = self.lock();
                                s.error = None;
                                s.readded += 1;
                            }
                        }
                        lost_since = Some(Instant::now());
                    }
                }
            }
            next += TICK;
            let now = Instant::now();
            if next > now {
                std::thread::sleep(next - now);
            } else {
                next = now;
            }
        }
    }

    fn tick(&self, device: AudioObjectID, status: coreaudio::Status) {
        let mut s = self.lock();
        s.error = None;
        if s.streaming != status.running {
            s.peaks.clear();
        }
        s.streaming = status.running;
        s.starved = status.starved;
        s.dropped = status.dropped;
        if self.input {
            // Made only while read, so a clip plays from its start for whoever opens the
            // microphone, as the other backends do it.
            let need = MIC_AHEAD_FRAMES.saturating_sub(status.queued);
            if !status.running || need == 0 {
                return;
            }
            let mut samples = vec![0i16; need as usize];
            s.player.fill(&mut samples);
            s.frames_sent += need;
            drop(s);
            let floats: Vec<f32> = samples.iter().map(|&v| v as f32 / 32768.0).collect();
            if let Err(code) = coreaudio::mic_samples(device, &floats) {
                self.lock().error = Some(format!(
                    "sending the microphone's sound failed (CoreAudio error {code})"
                ));
            }
        } else if !status.played.is_empty() {
            let samples: Vec<i16> = status
                .played
                .iter()
                .map(|&v| (v.clamp(-1.0, 1.0) * 32767.0).round() as i16)
                .collect();
            s.frames_received += samples.len() as u64 / SPEAKER_CHANNELS as u64;
            s.tape.push(&samples);
            let peak = samples.iter().map(|v| v.unsigned_abs()).max().unwrap_or(0);
            if s.peaks.len() == LEVEL_WINDOW {
                s.peaks.pop_front();
            }
            s.peaks.push_back(peak);
        }
    }
}

pub struct HalDevice {
    kind: DeviceKind,
    uid: String,
    name: String,
    shared: Arc<Mutex<Shared>>,
    stop: Arc<AtomicBool>,
    object: Arc<AtomicU32>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl HalDevice {
    fn lock(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Stop the pump and remove the device from the plug-in; once.
    fn remove(&self) -> Result<()> {
        let Some(thread) = self.thread.lock().unwrap_or_else(|p| p.into_inner()).take() else {
            return Ok(());
        };
        self.stop.store(true, Ordering::Relaxed);
        let _ = thread.join();
        match coreaudio::plugin() {
            Some(plugin) => coreaudio::unplug(plugin, &self.uid),
            // coreaudiod is gone or restarting: the device went with it.
            None => Ok(()),
        }
    }
}

impl Drop for HalDevice {
    fn drop(&mut self) {
        let _ = self.remove();
    }
}

impl Device for HalDevice {
    fn send(&self, _event: &InputEvent, _state: &State) -> Result<()> {
        Err(Error::new(
            ErrorCode::WrongKind,
            format!("a {} takes no input events", self.kind.name()),
        ))
    }

    fn details(&self) -> Value {
        json!({ "uid": self.uid, "name": self.name, "audio_object_id": self.object.load(Ordering::Relaxed) })
    }

    fn observed(&self) -> Value {
        let s = self.lock();
        let mut o = if self.kind == DeviceKind::Speaker {
            let peak = s.peaks.iter().copied().max().unwrap_or(0);
            let mut o = json!({
                "streaming": s.streaming,
                "ms_received": ms(s.frames_received),
                "ms_dropped": ms(s.dropped),
                "level_dbfs": if s.streaming { dbfs(peak as f64) } else { None },
            });
            if let Some(r) = s.tape.recording() {
                o["recording"] = json!({ "ms": r.frames() * 1000 / SAMPLE_RATE as u64, "truncated": r.truncated });
            }
            o
        } else {
            json!({
                "streaming": s.streaming,
                "ms_sent": ms(s.frames_sent),
                "ms_starved": ms(s.starved),
                "clip": s.player.progress(),
            })
        };
        if let Some(e) = &s.error {
            o["error"] = json!(e);
        }
        if s.readded > 0 {
            o["readded"] = json!(s.readded);
        }
        o
    }

    fn audio(&self) -> Option<&dyn AudioSink> {
        (self.kind == DeviceKind::Microphone).then_some(self as &dyn AudioSink)
    }

    fn recorder(&self) -> Option<&dyn Recorder> {
        (self.kind == DeviceKind::Speaker).then_some(self as &dyn Recorder)
    }

    fn audio_endpoint(&self) -> Option<String> {
        Some(self.uid.clone())
    }

    fn unplug(&self) -> Result<()> {
        self.remove()
    }
}

impl AudioSink for HalDevice {
    fn play(&self, sound: Sound) {
        self.lock().player.play(sound);
    }
}

impl Recorder for HalDevice {
    fn start(&self) {
        self.lock().tape.start(SPEAKER_CHANNELS);
    }

    fn stop(&self) -> Option<Recording> {
        self.lock().tape.stop()
    }
}
