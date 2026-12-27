//! Microphones and speakers in the desktop's sound server, with no sound card behind them:
//! PipeWire (through pipewire-pulse) or PulseAudio, both spoken to over the PulseAudio
//! protocol with `pactl`, `pacat` and `parec` (pulseaudio-utils). Audio crosses the server's
//! socket, never a shared file, so it works where the server runs elsewhere (WSLg's runs in
//! its own system distro).
//!
//! - A microphone is a null sink the daemon plays into with `pacat`, whose monitor
//!   `module-remap-source` turns into a source of its own: apps see "agent-hardware
//!   Microphone" among their inputs. The null sink, "... (feed)", shows among outputs too,
//!   as any virtual source made this way does.
//! - A speaker is a null sink; `parec` reads its monitor, which carries what apps play
//!   after the server applied the sink's volume, as a speaker's amplifier would.
//!
//! `pactl subscribe` tells when an app starts or stops recording from the microphone or
//! playing to the speaker: a clip waits for a listener, and a recording holds only what
//! apps played, as over USB. Every module carries the daemon's pid in a node property, and a
//! plug unloads any left by a daemon that died. The node names hold the device's serial,
//! which stays the same from one daemon to the next, so they cannot say whose a module is.

use agent_hardware_core::{
    dbfs, AudioSink, Backend, BackendStatus, Device, DeviceKind, Error, ErrorCode, InputEvent,
    Player, PlugSpec, Recorder, Recording, Result, Sound, State, Tape, Via, SAMPLE_RATE,
    SPEAKER_CHANNELS,
};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

const FIX: &str = "run PipeWire with pipewire-pulse (or PulseAudio), and install pactl, pacat and parec: \
                   `sudo agent-hardware install pulse` (pulseaudio-utils, or your distribution's equivalent)";
/// Samples a chunk: 10 ms.
const CHUNK: usize = SAMPLE_RATE as usize / 100;
/// Chunks the speaker's level is the peak of: 100 ms.
const LEVEL_WINDOW: usize = 10;
/// Node names start with this, then the device's serial (`AH<hash>-<id>`).
const PREFIX: &str = "agent-hardware.";
/// The node property naming the daemon that loaded a module, by pid.
const OWNER: &str = "agent_hardware.daemon";

pub struct PulseBackend;

/// Run `pactl` and return its stdout, or why it failed.
fn pactl(args: &[&str]) -> std::result::Result<String, String> {
    let out = Command::new("pactl")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("running pactl: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "pactl {}: {}",
            args.first().unwrap_or(&""),
            err.trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn failed(what: &str, why: String) -> Error {
    Error::new(ErrorCode::BackendUnavailable, format!("{what}: {why}")).with_fix(FIX)
}

impl Backend for PulseBackend {
    fn via(&self) -> Via {
        Via::Pulse
    }

    fn kinds(&self) -> &'static [DeviceKind] {
        &[DeviceKind::Microphone, DeviceKind::Speaker]
    }

    fn status(&self) -> BackendStatus {
        let reason = match pactl(&["info"]) {
            Ok(_) => None,
            Err(e) if e.starts_with("running pactl") => {
                Some("pactl is not installed (pulseaudio-utils)".to_string())
            }
            Err(_) => Some(
                "no sound server answers (PipeWire's pipewire-pulse or PulseAudio)".to_string(),
            ),
        };
        BackendStatus {
            via: Via::Pulse,
            available: reason.is_none(),
            kinds: self.kinds().to_vec(),
            fix: reason.is_some().then(|| FIX.to_string()),
            reason,
        }
    }

    fn plug(&self, spec: &PlugSpec) -> Result<Box<dyn Device>> {
        let status = self.status();
        if !status.available {
            return Err(Error::new(
                ErrorCode::BackendUnavailable,
                status.reason.unwrap_or_default(),
            )
            .with_fix(FIX));
        }
        unload_orphans();
        let name = format!("{PREFIX}{}", spec.serial);
        // The description goes inside quotes inside a module argument; quotes and
        // backslashes in it would end them.
        let description: String = spec
            .name
            .chars()
            .filter(|c| !matches!(c, '\'' | '"' | '\\'))
            .collect();
        let device = PulseDevice {
            kind: spec.kind,
            name,
            modules: Mutex::new(Vec::new()),
            children: Mutex::new(Vec::new()),
            shared: Arc::new(Shared::default()),
            volume: Mutex::new(None),
        };
        let result = match spec.kind {
            DeviceKind::Microphone => device.start_microphone(&description),
            DeviceKind::Speaker => device.start_speaker(&description),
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
            | DeviceKind::Ble => Err(Error::new(ErrorCode::Unsupported, format!("a sound server cannot make a {}", spec.kind.name()))),
            // A null sink and a remapped source would carry the sound, but no call controls.
            DeviceKind::Headset => Err(Error::new(ErrorCode::Unsupported, "a sound server has no call controls; plug a headset --via usb, or a microphone and a speaker --via pulse")),
        };
        if let Err(e) = result {
            let _ = device.unplug();
            return Err(e);
        }
        Ok(Box::new(device))
    }
}

/// The pid in a module's arguments, if an agent-hardware daemon loaded it.
fn owner(args: &str) -> Option<&str> {
    let at = args.find(&format!("{OWNER}="))? + OWNER.len() + 1;
    let digits = args[at..]
        .find(|c: char| !c.is_ascii_digit())
        .map_or(&args[at..], |end| &args[at..at + end]);
    (!digits.is_empty()).then_some(digits)
}

/// The properties of a node this daemon makes, for a module's `*_properties` argument.
fn properties(description: &str) -> String {
    format!(
        "'device.description=\"{description}\" {OWNER}={}'",
        std::process::id()
    )
}

/// Unload modules a daemon that is gone left behind.
fn unload_orphans() {
    let Ok(modules) = pactl(&["list", "short", "modules"]) else {
        return;
    };
    for line in modules.lines() {
        let mut cols = line.split('\t');
        let (Some(index), Some(_), Some(args)) = (cols.next(), cols.next(), cols.next()) else {
            continue;
        };
        if let Some(pid) = owner(args) {
            if !std::path::Path::new(&format!("/proc/{pid}")).exists() {
                let _ = pactl(&["unload-module", index]);
            }
        }
    }
}

/// The server's index of the sink or source named `name`.
fn index_of(what: &str, name: &str) -> Option<String> {
    let list = pactl(&["list", "short", what]).ok()?;
    list.lines().find_map(|l| {
        let mut cols = l.split('\t');
        let index = cols.next()?;
        (cols.next()? == name).then(|| index.to_string())
    })
}

/// Whether any stream of `streams` (sink-inputs, source-outputs) is on node `index`.
fn connected(streams: &str, index: &str) -> bool {
    pactl(&["list", "short", streams])
        .map(|list| list.lines().any(|l| l.split('\t').nth(1) == Some(index)))
        .unwrap_or(false)
}

/// What the server and the agent's side share, behind one lock.
#[derive(Default)]
struct Shared {
    inner: Mutex<Inner>,
    stop: AtomicBool,
}

#[derive(Default)]
struct Inner {
    /// An app records from the microphone, or plays to the speaker.
    streaming: bool,
    player: Player,
    ms_sent: u64,
    tape: Tape,
    ms_received: u64,
    peaks: VecDeque<u16>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

struct PulseDevice {
    kind: DeviceKind,
    /// The source (microphone) or sink (speaker) apps use.
    name: String,
    /// Loaded modules, last loaded last.
    modules: Mutex<Vec<String>>,
    children: Mutex<Vec<Child>>,
    shared: Arc<Shared>,
    /// The last volume and mute read, and when: `observed` is sampled 50 times a second for
    /// the timeline, and each read is two `pactl` runs.
    volume: Mutex<Option<(std::time::Instant, Volume)>>,
}

type Volume = (Option<f64>, Option<bool>);
/// How long a volume read stands: a person turning a slider is not quicker.
const VOLUME_FRESH: std::time::Duration = std::time::Duration::from_millis(250);

impl PulseDevice {
    fn load(&self, args: &[&str]) -> Result<()> {
        let index = pactl(&[&["load-module"], args].concat())
            .map_err(|e| failed(&format!("loading {}", args[0]), e))?;
        self.modules
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(index.trim().to_string());
        Ok(())
    }

    fn spawn(&self, command: &mut Command) -> Result<Child> {
        command
            .spawn()
            .map_err(|e| failed("starting a pulseaudio-utils client", e.to_string()))
    }

    fn keep(&self, child: Child) {
        self.children
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(child);
    }

    fn start_microphone(&self, description: &str) -> Result<()> {
        let feed = format!("{}-feed", self.name);
        self.load(&[
            "module-null-sink",
            &format!("sink_name={feed}"),
            "format=s16le",
            "rate=48000",
            "channels=1",
            &format!(
                "sink_properties={}",
                properties(&format!("{description} (feed)"))
            ),
        ])?;
        self.load(&[
            "module-remap-source",
            &format!("master={feed}.monitor"),
            &format!("source_name={}", self.name),
            &format!("source_properties={}", properties(description)),
        ])?;
        let source = index_of("sources", &self.name)
            .ok_or_else(|| Error::internal(format!("the server made no source {}", self.name)))?;

        // pacat plays what the agent feeds into the null sink, which consumes it in real time:
        // its blocking stdin paces the writer. A one-page pipe keeps a new sound's delay to
        // about 40 ms.
        let mut pacat = self.spawn(
            Command::new("pacat")
                .args([
                    "--playback",
                    &format!("--device={feed}"),
                    "--raw",
                    "--format=s16le",
                    "--rate=48000",
                    "--channels=1",
                ])
                .args([
                    "--latency-msec=20",
                    "--client-name=agent-hardware",
                    "--stream-name=microphone",
                ])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null()),
        )?;
        let mut stdin = pacat.stdin.take().expect("piped");
        // SAFETY: F_SETPIPE_SZ on a pipe this process owns; failure leaves the default.
        unsafe { libc::fcntl(stdin.as_raw_fd(), libc::F_SETPIPE_SZ, 4096) };
        self.keep(pacat);
        let shared = Arc::clone(&self.shared);
        std::thread::spawn(move || {
            let mut chunk = [0i16; CHUNK];
            let mut bytes = [0u8; CHUNK * 2];
            while !shared.stop.load(Ordering::Relaxed) {
                {
                    let mut s = shared.lock();
                    // Like a USB microphone, which sends only while the host reads: nothing
                    // recording, the sound waits.
                    if s.streaming {
                        s.player.fill(&mut chunk);
                        s.ms_sent += 10;
                    } else {
                        chunk.fill(0);
                    }
                }
                for (b, s) in bytes.chunks_exact_mut(2).zip(chunk) {
                    b.copy_from_slice(&s.to_le_bytes());
                }
                if stdin.write_all(&bytes).is_err() {
                    break;
                }
            }
        });
        self.watch("source-output", source)
    }

    fn start_speaker(&self, description: &str) -> Result<()> {
        self.load(&[
            "module-null-sink",
            &format!("sink_name={}", self.name),
            "format=s16le",
            "rate=48000",
            &format!("channels={SPEAKER_CHANNELS}"),
            &format!("sink_properties={}", properties(description)),
        ])?;
        let sink = index_of("sinks", &self.name)
            .ok_or_else(|| Error::internal(format!("the server made no sink {}", self.name)))?;
        let mut parec = self.spawn(
            Command::new("parec")
                .args([
                    &format!("--device={}.monitor", self.name),
                    "--raw",
                    "--format=s16le",
                    "--rate=48000",
                ])
                .args([
                    &format!("--channels={SPEAKER_CHANNELS}"),
                    "--latency-msec=10",
                    "--client-name=agent-hardware",
                    "--stream-name=speaker",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null()),
        )?;
        let mut stdout = parec.stdout.take().expect("piped");
        self.keep(parec);
        let shared = Arc::clone(&self.shared);
        std::thread::spawn(move || {
            let frame = SPEAKER_CHANNELS as usize * 2;
            let mut buf = vec![0u8; CHUNK * frame];
            while !shared.stop.load(Ordering::Relaxed) {
                if stdout.read_exact(&mut buf).is_err() {
                    break;
                }
                let samples: Vec<i16> = buf
                    .chunks_exact(2)
                    .map(|b| i16::from_le_bytes([b[0], b[1]]))
                    .collect();
                let mut s = shared.lock();
                // The monitor carries silence while nothing plays; only what apps play counts.
                if !s.streaming {
                    continue;
                }
                s.ms_received += 10;
                s.tape.push(&samples);
                let peak = samples.iter().map(|v| v.unsigned_abs()).max().unwrap_or(0);
                if s.peaks.len() == LEVEL_WINDOW {
                    s.peaks.pop_front();
                }
                s.peaks.push_back(peak);
            }
        });
        self.watch("sink-input", sink)
    }

    /// Follow the server's events, keeping `streaming` true while any `streams` (sink-input,
    /// source-output) is on node `index`.
    fn watch(&self, stream: &'static str, index: String) -> Result<()> {
        let mut subscribe = self.spawn(
            Command::new("pactl")
                .arg("subscribe")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null()),
        )?;
        let stdout = subscribe.stdout.take().expect("piped");
        self.keep(subscribe);
        let streams = format!("{stream}s");
        let refresh = {
            let shared = Arc::clone(&self.shared);
            move || {
                let on = connected(&streams, &index);
                let mut s = shared.lock();
                if s.streaming != on {
                    s.peaks.clear();
                }
                s.streaming = on;
            }
        };
        refresh();
        let shared = Arc::clone(&self.shared);
        std::thread::spawn(move || {
            // `Event 'new' on sink-input #45`: any change to the streams may be ours. 'change'
            // counts too: PipeWire creates a stream first and links it to its node after, as
            // the session manager decides.
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if shared.stop.load(Ordering::Relaxed) {
                    break;
                }
                if line.contains(stream) {
                    refresh();
                }
            }
        });
        Ok(())
    }

    /// The node's volume in dB and mute, as the server holds them.
    fn volume(&self) -> Volume {
        let mut cached = self.volume.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, v)) = *cached {
            if at.elapsed() < VOLUME_FRESH {
                return v;
            }
        }
        let v = self.read_volume();
        *cached = Some((std::time::Instant::now(), v));
        v
    }

    fn read_volume(&self) -> Volume {
        let what = if self.kind == DeviceKind::Speaker {
            "sink"
        } else {
            "source"
        };
        // `Volume: front-left: 65536 / 100% / 0.00 dB, ...`; `Mute: no`.
        let db = pactl(&[&format!("get-{what}-volume"), &self.name])
            .ok()
            .and_then(|v| {
                let field = v
                    .split(" dB")
                    .next()?
                    .rsplit("/ ")
                    .next()?
                    .trim()
                    .to_string();
                if field == "-inf" {
                    Some(f64::NEG_INFINITY)
                } else {
                    field.parse().ok()
                }
            });
        let muted = pactl(&[&format!("get-{what}-mute"), &self.name])
            .ok()
            .map(|m| m.contains("yes"));
        (db.filter(|d| d.is_finite()), muted)
    }
}

impl AudioSink for PulseDevice {
    fn play(&self, sound: Sound) {
        self.shared.lock().player.play(sound);
    }
}

impl Recorder for PulseDevice {
    fn start(&self) {
        self.shared.lock().tape.start(SPEAKER_CHANNELS);
    }

    fn stop(&self) -> Option<Recording> {
        self.shared.lock().tape.stop()
    }
}

impl Device for PulseDevice {
    fn send(&self, _event: &InputEvent, _state: &State) -> Result<()> {
        Err(Error::new(
            ErrorCode::WrongKind,
            format!("a {} takes no input events", self.kind.name()),
        ))
    }

    fn details(&self) -> Value {
        let server = pactl(&["info"]).ok().and_then(|i| {
            i.lines()
                .find_map(|l| l.strip_prefix("Server Name: "))
                .map(|s| s.trim().to_string())
        });
        let node = if self.kind == DeviceKind::Speaker {
            "pulse_sink"
        } else {
            "pulse_source"
        };
        json!({ node: self.name, "sound_server": server })
    }

    fn observed(&self) -> Value {
        let (volume_db, muted) = self.volume();
        let s = self.shared.lock();
        match self.kind {
            DeviceKind::Speaker => {
                let peak = s.peaks.iter().copied().max().unwrap_or(0);
                let mut o = json!({
                    "streaming": s.streaming,
                    "muted": muted,
                    "volume_db": volume_db,
                    "ms_received": s.ms_received,
                    "level_dbfs": if s.streaming { dbfs(peak as f64) } else { None },
                });
                if let Some(r) = s.tape.recording() {
                    o["recording"] = json!({ "ms": r.frames() * 1000 / SAMPLE_RATE as u64, "truncated": r.truncated });
                }
                o
            }
            _ => json!({
                "streaming": s.streaming,
                "muted": muted,
                "volume_db": volume_db,
                "ms_sent": s.ms_sent,
                "clip": s.player.progress(),
            }),
        }
    }

    fn audio(&self) -> Option<&dyn AudioSink> {
        (self.kind == DeviceKind::Microphone).then_some(self as &dyn AudioSink)
    }

    fn recorder(&self) -> Option<&dyn Recorder> {
        (self.kind == DeviceKind::Speaker).then_some(self as &dyn Recorder)
    }

    /// The source (microphone) or sink (speaker) apps pick. A microphone's feed sink is not
    /// it: that one only carries what the agent plays in.
    fn audio_endpoint(&self) -> Option<String> {
        Some(self.name.clone())
    }

    fn unplug(&self) -> Result<()> {
        self.shared.stop.store(true, Ordering::Relaxed);
        for mut child in self
            .children
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
        {
            let _ = child.kill();
            let _ = child.wait();
        }
        // Last loaded first: the remap source before the null sink it reads.
        let modules: Vec<String> = self
            .modules
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
            .rev()
            .collect();
        for index in modules {
            pactl(&["unload-module", &index])
                .map_err(|e| Error::internal(format!("unloading module {index}: {e}")))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_module_says_whose_it_is() {
        let args = "sink_name=agent-hardware.AH59A9BCFE-mic1-feed format=s16le rate=48000 channels=1 \
                    sink_properties='device.description=\"agent-hardware Microphone (feed)\" agent_hardware.daemon=1178'";
        assert_eq!(owner(args), Some("1178"));
        // The serial's hash is no pid, though it may start with digits.
        assert_eq!(owner("sink_name=agent-hardware.AH59A9BCFE-spk1"), None);
        assert_eq!(owner("source_properties='agent_hardware.daemon='"), None);
    }
}
