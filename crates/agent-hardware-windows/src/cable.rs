//! Microphones and speakers on a virtual audio cable the user installed: VB-Audio's
//! VB-CABLE (and its A-D and Hi-Fi siblings) or Virtual Audio Cable. A cable is a render
//! endpoint wired to a capture endpoint: what is played into the one comes out of the other.
//! Windows has no API that makes a microphone or speaker endpoint without a kernel audio
//! driver, so a cable someone already installed is the driver-free way to give apps one.
//!
//! - A microphone: the daemon plays the fed sound into the cable's render half over WASAPI,
//!   and apps record the capture half ("CABLE Output") as their microphone.
//! - A speaker: apps play into the render half ("CABLE Input"), and the daemon records the
//!   capture half over WASAPI.
//!
//! As with `--via pulse` on Linux, sound is pulled: a clip advances only while an app records
//! from the capture half, and a recording holds only what apps played into the render half.
//! Who is using an endpoint comes from its audio sessions (an *active* session is a started
//! stream). The daemon's own stream is always on the other half, so every active session on
//! the half it watches is an app's.
//!
//! One cable carries one device: a microphone and a speaker on the same cable would hear
//! each other. A cable is claimed with a named mutex, so two daemons (two sessions, or two
//! users) cannot both take it, and a daemon that dies releases it with its handles.
//!
//! Levels are Windows': the audio engine applies the endpoint volume and mute the user set
//! (in software, or the driver in hardware) before the sound reaches the other half, as the
//! sound server does for `--via pulse`. The daemon reports them and never changes them, nor
//! the system's default devices.

pub(crate) mod wasapi;

use agent_hardware_core::{
    dbfs, AudioSink, Backend, BackendStatus, Device, DeviceKind, Error, ErrorCode, InputEvent,
    Player, PlugSpec, Recorder, Recording, Result, Sound, State, Tape, Via, SAMPLE_RATE,
    SPEAKER_CHANNELS,
};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use wasapi::{Apartment, Endpoint};
use windows::core::HSTRING;
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE};
use windows::Win32::System::Threading::CreateMutexW;

/// VB-Audio's own page: a driver is the worst thing to have someone find through a search
/// engine, where copies of a popular free download can outrank the vendor.
const CABLE_PAGE: &str = "https://vb-audio.com/Cable/";
/// The vendor's steps, each one a place this otherwise silently does nothing (an installer
/// run without administrator cannot add a driver; the endpoints appear only after a
/// restart), and the step it leaves out: VB-CABLE makes itself the default playback device
/// as it installs, so the computer's sound goes into the cable until it is set back.
const FIX: &str = "install VB-CABLE from its official page, https://vb-audio.com/Cable/ (run the installer as administrator, then \
                   restart Windows), then set your speakers back as the default playback device in Sound settings: VB-CABLE makes \
                   itself the default as it installs";

/// The microphone keeps this much sound queued in the cable: enough to ride out a late
/// wakeup of the daemon's thread, short enough that a new `feed` is heard soon.
const MIC_QUEUE_MS: u32 = 30;
/// WASAPI buffer asked for, both directions.
const BUFFER_MS: u32 = 50;
/// Chunks the speaker's level is the peak of: about 100 ms of 10 ms packets.
const LEVEL_WINDOW: usize = 10;
/// The cable and both audio engines delay what an app plays by tens of milliseconds, so a
/// sound reaches the capture half a little after its stream started and ends a little after
/// it stopped. For this long after an app starts playing, quiet before its sound is the
/// delay, and is dropped; for this long after the last app stops, the speaker still takes
/// sound from the cable, up to the last of it.
const LATENCY: Duration = Duration::from_millis(250);
/// What counts as quiet in those windows: -60 dBFS, the core's threshold of a silent
/// recording. An idle cable is not digital silence: the engine's conversion to 16 bits
/// leaves its least significant bit flickering.
const QUIET: u16 = 33;
/// How often the endpoint volume is read: a person turning a slider is not quicker.
const VOLUME_EVERY: Duration = Duration::from_millis(250);

/// A cable product, as the endpoint names its driver gives Windows.
struct Model {
    product: &'static str,
    /// The capture half: what apps record from.
    capture: &'static str,
    /// The render halves wired to it, the one to play into first.
    render: &'static [&'static str],
}

/// The cables recognized, in the order a free one is taken. Names are the full friendly
/// names Windows shows (endpoint name, then the device's), compared case-insensitively and
/// whole: "CABLE Input" alone would also match "Hi-Fi Cable Input". They are also what the
/// user picks in the other app's device menu, so `details` names them.
///
/// VoiceMeeter is left out on purpose: its capture half is a mixing bus whose contents the
/// user routes, not a wire, so neither a clip nor a recording would be what was played.
const MODELS: &[Model] = &[
    // VB-CABLE's newer drivers add a 16-channel render endpoint feeding the same output.
    Model {
        product: "VB-CABLE",
        capture: "CABLE Output (VB-Audio Virtual Cable)",
        render: &[
            "CABLE Input (VB-Audio Virtual Cable)",
            "CABLE In 16ch (VB-Audio Virtual Cable)",
        ],
    },
    Model {
        product: "VB-CABLE A",
        capture: "CABLE-A Output (VB-Audio Cable A)",
        render: &[
            "CABLE-A Input (VB-Audio Cable A)",
            "CABLE-A In 16ch (VB-Audio Cable A)",
        ],
    },
    Model {
        product: "VB-CABLE B",
        capture: "CABLE-B Output (VB-Audio Cable B)",
        render: &[
            "CABLE-B Input (VB-Audio Cable B)",
            "CABLE-B In 16ch (VB-Audio Cable B)",
        ],
    },
    Model {
        product: "VB-CABLE C",
        capture: "CABLE-C Output (VB-Audio Cable C)",
        render: &[
            "CABLE-C Input (VB-Audio Cable C)",
            "CABLE-C In 16ch (VB-Audio Cable C)",
        ],
    },
    Model {
        product: "VB-CABLE D",
        capture: "CABLE-D Output (VB-Audio Cable D)",
        render: &[
            "CABLE-D Input (VB-Audio Cable D)",
            "CABLE-D In 16ch (VB-Audio Cable D)",
        ],
    },
    // Both halves of a Virtual Audio Cable line carry one name; the data flow tells them
    // apart. Lines past the first are made in VAC's control panel.
    Model {
        product: "Virtual Audio Cable",
        capture: "Line 1 (Virtual Audio Cable)",
        render: &["Line 1 (Virtual Audio Cable)"],
    },
    Model {
        product: "Virtual Audio Cable",
        capture: "Line 2 (Virtual Audio Cable)",
        render: &["Line 2 (Virtual Audio Cable)"],
    },
    Model {
        product: "Virtual Audio Cable",
        capture: "Line 3 (Virtual Audio Cable)",
        render: &["Line 3 (Virtual Audio Cable)"],
    },
    Model {
        product: "Virtual Audio Cable",
        capture: "Line 4 (Virtual Audio Cable)",
        render: &["Line 4 (Virtual Audio Cable)"],
    },
    // Hi-Fi Cable passes sound only while both halves are set to one sample rate, which is
    // the user's to set and no endpoint reports; last, so a plain cable is taken first.
    Model {
        product: "Hi-Fi Cable",
        capture: "Hi-Fi Cable Output (VB-Audio Hi-Fi Cable)",
        render: &["Hi-Fi Cable Input (VB-Audio Hi-Fi Cable)"],
    },
];

/// A recognized cable both of whose halves are active on this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Cable {
    product: &'static str,
    capture: Endpoint,
    /// At least one; the first is the one a microphone plays into.
    render: Vec<Endpoint>,
}

/// The cables in two endpoint lists, in [`MODELS`] order. Pure, so the table is tested
/// without a cable installed.
fn recognize(render: &[Endpoint], capture: &[Endpoint]) -> Vec<Cable> {
    let named = |list: &[Endpoint], name: &str| {
        list.iter()
            .find(|e| e.name.eq_ignore_ascii_case(name))
            .cloned()
    };
    MODELS
        .iter()
        .filter_map(|m| {
            let capture = named(capture, m.capture)?;
            let render: Vec<Endpoint> = m.render.iter().filter_map(|n| named(render, n)).collect();
            (!render.is_empty()).then_some(Cable {
                product: m.product,
                capture,
                render,
            })
        })
        .collect()
}

/// Whether a virtual audio cable is installed.
pub(crate) fn present() -> bool {
    !cables().is_empty()
}

fn cables() -> Vec<Cable> {
    let _com = Apartment::enter();
    recognize(&wasapi::render_endpoints(), &wasapi::capture_endpoints())
}

/// A cable held for one device, until dropped: a named mutex per capture endpoint, which
/// the OS releases with the process if the daemon dies.
struct Claim(HANDLE);

// SAFETY: a mutex handle is a process-wide kernel handle, usable from any thread; it is only
// closed, once, in Drop.
unsafe impl Send for Claim {}
unsafe impl Sync for Claim {}

impl Claim {
    fn take(cable: &Cable) -> Option<Claim> {
        // Global, so daemons in other logon sessions see it too: the endpoints are the
        // machine's. Mutex names may hold any character but a backslash, which ids lack.
        let name = HSTRING::from(format!(
            "Global\\agent-hardware.cable.{}",
            cable.capture.id.replace('\\', "_")
        ));
        // SAFETY: creating or opening a named mutex; the last error is read right after.
        // Another user's mutex fails with access denied, which also means taken.
        let handle = unsafe { CreateMutexW(None, false, &name) }.ok()?;
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            // SAFETY: closing the handle just opened.
            unsafe {
                let _ = CloseHandle(handle);
            }
            return None;
        }
        Some(Claim(handle))
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        // SAFETY: the handle is ours and closed once.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

pub struct CableBackend;

impl CableBackend {
    pub fn new() -> Self {
        CableBackend
    }
}

impl Default for CableBackend {
    fn default() -> Self {
        CableBackend::new()
    }
}

impl Backend for CableBackend {
    fn via(&self) -> Via {
        Via::Cable
    }

    fn kinds(&self) -> &'static [DeviceKind] {
        &[DeviceKind::Microphone, DeviceKind::Speaker]
    }

    fn status(&self) -> BackendStatus {
        let found = !cables().is_empty();
        BackendStatus {
            via: Via::Cable,
            available: found,
            kinds: self.kinds().to_vec(),
            reason: (!found).then(|| "no virtual audio cable is installed (VB-CABLE, or Virtual Audio Cable), or one half of it is disabled".into()),
            fix: (!found).then(|| FIX.into()),
        }
    }

    fn plug(&self, spec: &PlugSpec) -> Result<Box<dyn Device>> {
        match spec.kind {
            DeviceKind::Microphone | DeviceKind::Speaker => {}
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
            | DeviceKind::Headset
            | DeviceKind::Printer
            | DeviceKind::Midi
            | DeviceKind::Scanner
            | DeviceKind::Printer3d
            | DeviceKind::Network
            | DeviceKind::Bluetooth
            | DeviceKind::Ble => {
                return Err(Error::new(
                    ErrorCode::Unsupported,
                    format!("an audio cable cannot make a {}", spec.kind.name()),
                ))
            }
        }
        let all = cables();
        if all.is_empty() {
            return Err(Error::new(
                ErrorCode::BackendUnavailable,
                "no virtual audio cable is installed",
            )
            .with_fix(FIX));
        }
        let Some((cable, claim)) = all
            .iter()
            .find_map(|c| Claim::take(c).map(|claim| (c.clone(), claim)))
        else {
            return Err(Error::new(
                ErrorCode::BackendUnavailable,
                format!("every virtual audio cable here already carries a device ({} of them); one cable carries one microphone or speaker", all.len()),
            )
            .with_fix(format!("unplug the microphone or speaker on a cable, or install another cable (VB-CABLE A+B, from {CABLE_PAGE})"))
            .with_details(json!({ "cables": all.iter().map(|c| c.capture.name.clone()).collect::<Vec<_>>() })));
        };
        CableDevice::start(spec.kind, cable, claim).map(|d| Box::new(d) as Box<dyn Device>)
    }
}

/// What the audio thread and the agent's side share, behind one lock.
#[derive(Default)]
struct Shared {
    inner: Mutex<Inner>,
    stop: AtomicBool,
}

#[derive(Default)]
struct Inner {
    /// An app records from the microphone's capture half, or plays into the speaker's
    /// render half.
    streaming: bool,
    player: Player,
    frames_sent: u64,
    tape: Tape,
    frames_received: u64,
    peaks: VecDeque<u16>,
    /// The endpoint's volume in dB and its mute, as Windows last reported them.
    volume_db: Option<f32>,
    muted: Option<bool>,
    /// Why the audio thread stopped, if it did (the cable was disabled, say).
    failed: Option<String>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

struct CableDevice {
    kind: DeviceKind,
    cable: Cable,
    shared: Arc<Shared>,
    thread: Mutex<Option<JoinHandle<()>>>,
    claim: Mutex<Option<Claim>>,
}

fn ms(frames: u64) -> u64 {
    frames * 1000 / SAMPLE_RATE as u64
}

impl CableDevice {
    /// Start the device's audio thread and wait until its streams are open. WASAPI objects
    /// stay on the thread that made them, in its multithreaded apartment.
    fn start(kind: DeviceKind, cable: Cable, claim: Claim) -> Result<Self> {
        let shared = Arc::new(Shared::default());
        let (ready, opened) = mpsc::channel();
        let thread = {
            let (shared, cable) = (Arc::clone(&shared), cable.clone());
            std::thread::Builder::new()
                .name(format!("cable-{}", kind.name()))
                .spawn(move || {
                    let _com = Apartment::enter();
                    let result = match kind {
                        DeviceKind::Speaker => run_speaker(&cable, &shared, &ready),
                        _ => run_microphone(&cable, &shared, &ready),
                    };
                    if let Err(e) = result {
                        shared.lock().failed = Some(e.message.clone());
                        let _ = ready.send(Err(e));
                    }
                })
                .map_err(|e| Error::internal(format!("starting the audio thread: {e}")))?
        };
        match opened.recv_timeout(Duration::from_secs(10)) {
            Ok(Ok(())) => Ok(CableDevice {
                kind,
                cable,
                shared,
                thread: Mutex::new(Some(thread)),
                claim: Mutex::new(Some(claim)),
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                shared.stop.store(true, Ordering::Relaxed);
                Err(Error::internal(
                    "the Windows audio service did not open the cable within 10 s",
                ))
            }
        }
    }
}

/// Read the endpoint's volume into `shared` if it is time to.
fn sample_volume(volume: &wasapi::Volume, last: &mut Option<Instant>, shared: &Shared) {
    if last.is_some_and(|at| at.elapsed() < VOLUME_EVERY) {
        return;
    }
    *last = Some(Instant::now());
    let (db, muted) = volume.read();
    let mut s = shared.lock();
    s.volume_db = db;
    s.muted = muted;
}

/// Play the fed sound into the render half while an app records from the capture half, and
/// silence while none does, so the clip waits for a listener.
fn run_microphone(cable: &Cable, shared: &Shared, ready: &mpsc::Sender<Result<()>>) -> Result<()> {
    let render =
        wasapi::Stream::open(&wasapi::device(&cable.render[0].id)?, 1, BUFFER_MS)?.render()?;
    let capture = wasapi::device(&cable.capture.id)?;
    let listeners = wasapi::Sessions::open(&capture)?;
    let volume = wasapi::Volume::open(&capture)?;
    let queue = (SAMPLE_RATE * MIC_QUEUE_MS / 1000).min(render.stream.buffer_frames);
    // Start on silence, so the engine has something to play before the first period.
    render.write(queue, |out| out.fill(0))?;
    render.stream.start()?;
    // Read before `plug` returns, so its reply already reports the levels.
    let mut volume_at = None;
    sample_volume(&volume, &mut volume_at, shared);
    let _ = ready.send(Ok(()));
    while !shared.stop.load(Ordering::Relaxed) {
        render.stream.wait(BUFFER_MS);
        let listening = listeners.active();
        sample_volume(&volume, &mut volume_at, shared);
        let frames = queue.saturating_sub(render.queued()?);
        let mut s = shared.lock();
        s.streaming = listening;
        render.write(frames, |out| {
            // Like a USB microphone, which sends only while the host reads: nobody
            // recording, the sound waits.
            if listening {
                s.player.fill(out);
                s.frames_sent += frames as u64;
            } else {
                out.fill(0);
            }
        })?;
    }
    Ok(())
}

/// The speaker's view of the capture half: what apps played, without the cable idling
/// before and after it.
struct Take<'a> {
    shared: &'a Shared,
    /// When an app started playing, while quiet before its sound is still dropped.
    started: Option<Instant>,
    /// When the last app stopped playing, while the tail is still being taken.
    stopped: Option<Instant>,
    /// Sound taken since then, kept until it is known whether more is coming.
    tail: Vec<i16>,
}

/// Frames are interleaved samples, `SPEAKER_CHANNELS` at a time.
fn loud_frame(frame: &[i16]) -> bool {
    frame.iter().any(|v| v.unsigned_abs() > QUIET)
}

impl Take<'_> {
    fn new(shared: &Shared) -> Take<'_> {
        Take {
            shared,
            started: None,
            stopped: None,
            tail: Vec::new(),
        }
    }

    fn push(&self, samples: &[i16]) {
        if samples.is_empty() {
            return;
        }
        let mut s = self.shared.lock();
        s.frames_received += (samples.len() / SPEAKER_CHANNELS as usize) as u64;
        s.tape.push(samples);
        let peak = samples.iter().map(|v| v.unsigned_abs()).max().unwrap_or(0);
        if s.peaks.len() == LEVEL_WINDOW {
            s.peaks.pop_front();
        }
        s.peaks.push_back(peak);
    }

    /// Keep the tail up to its last sound: the quiet after it is the cable idling after the
    /// app stopped, not something it played.
    fn flush_tail(&mut self) {
        let channels = SPEAKER_CHANNELS as usize;
        let frames = self
            .tail
            .chunks_exact(channels)
            .rposition(loud_frame)
            .map_or(0, |i| i + 1);
        let tail = std::mem::take(&mut self.tail);
        self.push(&tail[..frames * channels]);
    }

    fn packet(&mut self, playing: bool, samples: &[i16]) {
        match (playing, self.stopped) {
            (true, _) => {
                if self.stopped.take().is_some() {
                    self.flush_tail();
                }
                let mut samples = samples;
                if self.started.is_some_and(|at| at.elapsed() < LATENCY) {
                    let channels = SPEAKER_CHANNELS as usize;
                    match samples.chunks_exact(channels).position(loud_frame) {
                        Some(first) => {
                            samples = &samples[first * channels..];
                            self.started = None;
                        }
                        None => return,
                    }
                } else {
                    self.started = None;
                }
                self.push(samples);
            }
            (false, Some(at)) if at.elapsed() < LATENCY => self.tail.extend_from_slice(samples),
            (false, Some(_)) => {
                self.stopped = None;
                self.flush_tail();
            }
            (false, None) => {}
        }
    }

    /// Apps started or stopped playing.
    fn playing(&mut self, playing: bool) {
        let now = Some(Instant::now());
        if playing {
            self.started = now;
        } else {
            self.stopped = now;
        }
    }
}

/// Record the capture half, keeping only what arrives while an app plays into a render half
/// (and the end of it the cable delivers after).
fn run_speaker(cable: &Cable, shared: &Shared, ready: &mpsc::Sender<Result<()>>) -> Result<()> {
    let capture = wasapi::Stream::open(
        &wasapi::device(&cable.capture.id)?,
        SPEAKER_CHANNELS,
        BUFFER_MS,
    )?
    .capture()?;
    let mut players = Vec::new();
    for e in &cable.render {
        players.push(wasapi::Sessions::open(&wasapi::device(&e.id)?)?);
    }
    let volume = wasapi::Volume::open(&wasapi::device(&cable.render[0].id)?)?;
    capture.stream.start()?;
    // Read before `plug` returns, so its reply already reports the levels.
    let mut volume_at = None;
    sample_volume(&volume, &mut volume_at, shared);
    let _ = ready.send(Ok(()));
    let mut take = Take::new(shared);
    let mut was_playing = false;
    while !shared.stop.load(Ordering::Relaxed) {
        capture.stream.wait(BUFFER_MS);
        let playing = players.iter().any(|p| p.active());
        sample_volume(&volume, &mut volume_at, shared);
        if was_playing != playing {
            take.playing(playing);
            let mut s = shared.lock();
            s.streaming = playing;
            s.peaks.clear();
        }
        was_playing = playing;
        capture.drain(|samples| take.packet(playing, samples))?;
    }
    Ok(())
}

impl AudioSink for CableDevice {
    fn play(&self, sound: Sound) {
        self.shared.lock().player.play(sound);
    }
}

impl Recorder for CableDevice {
    fn start(&self) {
        self.shared.lock().tape.start(SPEAKER_CHANNELS);
    }

    fn stop(&self) -> Option<Recording> {
        self.shared.lock().tape.stop()
    }
}

fn endpoint_json(e: &Endpoint) -> Value {
    json!({ "name": e.name, "id": e.id })
}

impl Device for CableDevice {
    fn send(&self, _event: &InputEvent, _state: &State) -> Result<()> {
        Err(Error::new(
            ErrorCode::WrongKind,
            format!("a {} takes no input events", self.kind.name()),
        ))
    }

    fn details(&self) -> Value {
        // `select` is the endpoint apps pick: the capture half for a microphone, the render
        // half for a speaker. The device's name cannot be shown: the endpoints are named by
        // the cable's driver, and renaming them would change the user's system.
        let select = match self.kind {
            DeviceKind::Speaker => &self.cable.render[0].name,
            _ => &self.cable.capture.name,
        };
        json!({
            "cable": self.cable.product,
            "render": self.cable.render.iter().map(endpoint_json).collect::<Vec<_>>(),
            "capture": endpoint_json(&self.cable.capture),
            "select": select,
        })
    }

    fn observed(&self) -> Value {
        let s = self.shared.lock();
        let mut o = match self.kind {
            DeviceKind::Speaker => {
                let peak = s.peaks.iter().copied().max().unwrap_or(0);
                let mut o = json!({
                    "streaming": s.streaming,
                    "muted": s.muted,
                    "volume_db": s.volume_db,
                    "ms_received": ms(s.frames_received),
                    "level_dbfs": if s.streaming { dbfs(peak as f64) } else { None },
                });
                if let Some(r) = s.tape.recording() {
                    o["recording"] = json!({ "ms": ms(r.frames()), "truncated": r.truncated });
                }
                o
            }
            _ => json!({
                "streaming": s.streaming,
                "muted": s.muted,
                "volume_db": s.volume_db,
                "ms_sent": ms(s.frames_sent),
                "clip": s.player.progress(),
            }),
        };
        if let Some(why) = &s.failed {
            o["error"] = json!(why);
        }
        o
    }

    fn audio(&self) -> Option<&dyn AudioSink> {
        (self.kind == DeviceKind::Microphone).then_some(self as &dyn AudioSink)
    }

    /// The endpoint apps pick: the capture half for a microphone, the render half for a
    /// speaker, as `select` in `details` says.
    fn audio_endpoint(&self) -> Option<String> {
        Some(match self.kind {
            DeviceKind::Speaker => self.cable.render[0].id.clone(),
            _ => self.cable.capture.id.clone(),
        })
    }

    fn recorder(&self) -> Option<&dyn Recorder> {
        (self.kind == DeviceKind::Speaker).then_some(self as &dyn Recorder)
    }

    fn unplug(&self) -> Result<()> {
        self.shared.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = thread.join();
        }
        // The cable is free once the streams on it are closed.
        self.claim.lock().unwrap_or_else(|e| e.into_inner()).take();
        Ok(())
    }
}

impl Drop for CableDevice {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn endpoint(id: &str, name: &str) -> Endpoint {
        Endpoint {
            id: id.into(),
            name: name.into(),
        }
    }

    #[test]
    fn a_cable_is_found_by_both_halves_with_every_render_half() {
        let found = recognize(
            &[
                endpoint("r0", "Speakers (Realtek USB Audio)"),
                endpoint("r16", "CABLE In 16ch (VB-Audio Virtual Cable)"),
                endpoint("r1", "CABLE Input (VB-Audio Virtual Cable)"),
            ],
            &[
                endpoint("c0", "Microphone (HD Pro Webcam C920)"),
                endpoint("c1", "CABLE Output (VB-Audio Virtual Cable)"),
            ],
        );
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].capture.id, "c1");
        let render: Vec<_> = found[0].render.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(
            render,
            ["r1", "r16"],
            "the plain input first: a microphone plays into it"
        );
    }

    #[test]
    fn half_a_cable_is_no_cable() {
        assert!(recognize(
            &[endpoint("r1", "CABLE Input (VB-Audio Virtual Cable)")],
            &[endpoint("c0", "Microphone (C920)")]
        )
        .is_empty());
        assert!(recognize(
            &[],
            &[endpoint("c1", "CABLE Output (VB-Audio Virtual Cable)")]
        )
        .is_empty());
    }

    #[test]
    fn one_cable_is_never_mistaken_for_another() {
        // "CABLE Input (VB-Audio Virtual Cable)" is not a Hi-Fi Cable's input, nor the reverse.
        let found = recognize(
            &[endpoint("r1", "Hi-Fi Cable Input (VB-Audio Hi-Fi Cable)")],
            &[
                endpoint("c1", "Hi-Fi Cable Output (VB-Audio Hi-Fi Cable)"),
                endpoint("c2", "CABLE Output (VB-Audio Virtual Cable)"),
            ],
        );
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].product, "Hi-Fi Cable");
    }

    #[test]
    fn a_mixing_bus_and_unrelated_loopbacks_are_not_cables() {
        assert!(recognize(
            &[
                endpoint("r0", "VoiceMeeter Input (VB-Audio VoiceMeeter VAIO)"),
                endpoint("r1", "Speakers (Steam Streaming Speakers)")
            ],
            &[
                endpoint("c0", "VoiceMeeter Output (VB-Audio VoiceMeeter VAIO)"),
                endpoint("c1", "Microphone (Steam Streaming Microphone)")
            ],
        )
        .is_empty());
    }

    #[test]
    fn the_speaker_keeps_what_played_and_drops_the_idle_cable() {
        let shared = Shared::default();
        shared.lock().tape.start(SPEAKER_CHANNELS);
        let mut take = Take::new(&shared);
        take.packet(false, &[100; 8]);
        // An app starts: the cable's delay arrives first, quiet but not digital silence.
        take.playing(true);
        take.packet(true, &[0, 1, -1, 0]);
        take.packet(true, &[1, 0, 500, 500, 0, 0]);
        // The app stopped; the cable still delivers the end of its sound, then idles.
        take.playing(false);
        take.packet(false, &[600, 600, 0, 700, 1, -1, 0, 0]);
        take.stopped = Some(Instant::now() - LATENCY);
        take.packet(false, &[900, 900]);
        let r = shared.lock().tape.stop().unwrap();
        assert_eq!(
            r.samples,
            [500, 500, 0, 0, 600, 600, 0, 700],
            "from the first loud frame to the last, whole frames"
        );
    }

    #[test]
    fn quiet_well_into_a_sound_is_kept() {
        let shared = Shared::default();
        shared.lock().tape.start(SPEAKER_CHANNELS);
        let mut take = Take::new(&shared);
        take.playing(true);
        take.started = Some(Instant::now() - LATENCY);
        take.packet(true, &[0, 0, 1, 1]);
        assert_eq!(shared.lock().tape.stop().unwrap().samples, [0, 0, 1, 1]);
    }
}
