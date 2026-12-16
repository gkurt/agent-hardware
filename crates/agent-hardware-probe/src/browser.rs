//! The browser the page runs in: a real Chrome-family browser with a throwaway profile, so
//! it sees the machine's real devices. Never `--use-fake-device-for-media-stream`, which
//! would replace them with Chrome's own test pattern.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;

/// The browser running now, for closing it when the probe is stopped by a signal, which
/// skips `Drop`: its process id and profile.
static RUNNING: Mutex<Option<(u32, PathBuf)>> = Mutex::new(None);

/// Close the running browser and remove its profile when the probe is interrupted (Ctrl-C),
/// terminated or hung up, then exit as the signal would have: a stopped `serve` otherwise
/// leaves its browser open on a throwaway profile. The handler only wakes a thread, through
/// a pipe (a handler may do little else); blocking the signals instead would leave them
/// blocked in every process the probe starts.
#[cfg(unix)]
pub fn close_on_signals() {
    use std::io::Read;
    use std::os::fd::FromRawFd;
    use std::sync::atomic::{AtomicI32, Ordering};
    static WAKE: AtomicI32 = AtomicI32::new(-1);
    extern "C" fn on_signal(sig: libc::c_int) {
        let byte = sig as u8;
        // SAFETY: write(2) is async-signal-safe; the fd is the pipe's write end.
        unsafe { libc::write(WAKE.load(Ordering::Relaxed), (&byte as *const u8).cast(), 1) };
    }
    let mut fds = [0; 2];
    // SAFETY: an array of two fds for pipe(2) to fill.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return;
    }
    WAKE.store(fds[1], Ordering::Relaxed);
    // SAFETY: the read end is ours alone from here.
    let mut read = unsafe { std::fs::File::from_raw_fd(fds[0]) };
    let _ = std::thread::Builder::new()
        .name("signals".into())
        .spawn(move || {
            let mut sig = [0u8];
            if read.read_exact(&mut sig).is_ok() {
                close_running();
                std::process::exit(128 + i32::from(sig[0]));
            }
        });
    for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: installing a handler that only writes a byte.
        unsafe {
            libc::signal(
                sig,
                on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t,
            )
        };
    }
}

#[cfg(not(unix))]
pub fn close_on_signals() {}

/// Kill the running browser, if any, and remove its profile.
#[cfg(unix)]
fn close_running() {
    let running = RUNNING.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some((pid, profile)) = running {
        // SAFETY: signalling a process the probe started.
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGKILL);
        }
        remove_profile(&profile);
    }
}

/// Remove a profile, waiting for the renderers, which outlive the browser process for a
/// moment and hold its files.
fn remove_profile(profile: &Path) {
    for _ in 0..20 {
        if std::fs::remove_dir_all(profile).is_ok() || !profile.exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
}

/// The browser to use: `explicit`, else `AGENT_HARDWARE_PROBE_BROWSER`, else the first
/// Chrome, Chromium or Edge found where this OS installs them.
pub fn find(explicit: Option<PathBuf>) -> Option<PathBuf> {
    if let Some(p) =
        explicit.or_else(|| std::env::var_os("AGENT_HARDWARE_PROBE_BROWSER").map(PathBuf::from))
    {
        return Some(p);
    }
    let candidates: Vec<PathBuf> = if cfg!(windows) {
        let mut roots = Vec::new();
        for var in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
            if let Some(root) = std::env::var_os(var) {
                roots.push(PathBuf::from(root));
            }
        }
        roots
            .iter()
            .flat_map(|r| {
                [
                    r.join(r"Google\Chrome\Application\chrome.exe"),
                    r.join(r"Chromium\Application\chrome.exe"),
                    r.join(r"Microsoft\Edge\Application\msedge.exe"),
                ]
            })
            .collect()
    } else if cfg!(target_os = "macos") {
        [
            "Google Chrome.app/Contents/MacOS/Google Chrome",
            "Chromium.app/Contents/MacOS/Chromium",
            "Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
        ]
        .iter()
        .map(|app| Path::new("/Applications").join(app))
        .collect()
    } else {
        let path = std::env::var_os("PATH").unwrap_or_default();
        [
            "google-chrome",
            "google-chrome-stable",
            "chromium",
            "chromium-browser",
            "microsoft-edge",
        ]
        .iter()
        .flat_map(|name| std::env::split_paths(&path).map(move |dir| dir.join(name)))
        .collect()
    };
    candidates.into_iter().find(|p| p.is_file())
}

/// A running browser showing the page; closed, with its profile, when dropped.
pub struct Browser {
    child: Child,
    profile: PathBuf,
}

impl Browser {
    pub fn launch(exe: &Path, url: &str) -> std::io::Result<Browser> {
        let profile =
            std::env::temp_dir().join(format!("agent-hardware-probe-{}", std::process::id()));
        grant_midi(&profile, url)?;
        let child = Command::new(exe)
            .arg(format!("--user-data-dir={}", profile.display()))
            .args([
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-sync",
                "--disable-extensions",
                // Grant camera and microphone without a prompt; the devices stay real.
                "--use-fake-ui-for-media-stream",
                // An AudioContext runs without a click.
                "--autoplay-policy=no-user-gesture-required",
                // Magnetometer and AmbientLightSensor (chrome://flags "Generic Sensor
                // Extra Classes"): Blink's switch makes the classes, the browser's feature
                // lets them connect.
                "--enable-blink-features=SensorExtraClasses",
                // MidiManagerWinrt: Web MIDI through WinRT on Windows, where Edge 159 finds no
                // ports through WinMM. Elsewhere it does nothing. One switch has every feature,
                // because a second one would replace the first.
                "--enable-features=GenericSensorExtraClasses,MidiManagerWinrt",
                // Keep polling the gamepad and sampling frames when another window covers it.
                "--disable-background-timer-throttling",
                "--disable-renderer-backgrounding",
                "--disable-backgrounding-occluded-windows",
                "--window-size=1000,760",
                "--window-position=40,40",
            ])
            .arg(format!("--app={url}"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        *RUNNING.lock().unwrap_or_else(|e| e.into_inner()) = Some((child.id(), profile.clone()));
        Ok(Browser { child, profile })
    }
}

/// Allow the page Web MIDI, SysEx included, as a person would at its prompt: Chrome asks for
/// any MIDI access since version 124, and no switch answers for it, so the profile starts with
/// the page's origin allowed. Content settings are plain preferences (Chromium's
/// `profile.content_settings.exceptions.<type>`, an origin pattern each, 1 for allow).
fn grant_midi(profile: &Path, url: &str) -> std::io::Result<()> {
    let origin = url.split('/').take(3).collect::<Vec<_>>().join("/");
    let allow = serde_json::json!({ format!("{origin},*"): { "setting": 1 } });
    let prefs = serde_json::json!({ "profile": { "content_settings": { "exceptions": { "midi": allow, "midi_sysex": allow } } } });
    let dir = profile.join("Default");
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join("Preferences"), prefs.to_string())
}

impl Drop for Browser {
    fn drop(&mut self) {
        let mut running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
        if running
            .as_ref()
            .is_some_and(|(pid, _)| *pid == self.child.id())
        {
            *running = None;
        }
        drop(running);
        let _ = self.child.kill();
        let _ = self.child.wait();
        remove_profile(&self.profile);
    }
}
