//! The browser the page runs in: a real Chrome-family browser with a throwaway profile, so
//! it sees the machine's real devices. Never `--use-fake-device-for-media-stream`, which
//! would replace them with Chrome's own test pattern.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

/// The browser to use: `explicit`, else `AGENT_HARDWARE_PROBE_BROWSER`, else the first
/// Chrome, Chromium or Edge found where this OS installs them.
pub fn find(explicit: Option<PathBuf>) -> Option<PathBuf> {
    if let Some(p) = explicit.or_else(|| std::env::var_os("AGENT_HARDWARE_PROBE_BROWSER").map(PathBuf::from)) {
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
                [r.join(r"Google\Chrome\Application\chrome.exe"), r.join(r"Chromium\Application\chrome.exe"), r.join(r"Microsoft\Edge\Application\msedge.exe")]
            })
            .collect()
    } else if cfg!(target_os = "macos") {
        ["Google Chrome.app/Contents/MacOS/Google Chrome", "Chromium.app/Contents/MacOS/Chromium", "Microsoft Edge.app/Contents/MacOS/Microsoft Edge"]
            .iter()
            .map(|app| Path::new("/Applications").join(app))
            .collect()
    } else {
        let path = std::env::var_os("PATH").unwrap_or_default();
        ["google-chrome", "google-chrome-stable", "chromium", "chromium-browser", "microsoft-edge"]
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
        let profile = std::env::temp_dir().join(format!("agent-hardware-probe-{}", std::process::id()));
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
                "--enable-features=GenericSensorExtraClasses",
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
        Ok(Browser { child, profile })
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        // The renderers outlive the browser process for a moment and hold profile files.
        for _ in 0..20 {
            if std::fs::remove_dir_all(&self.profile).is_ok() || !self.profile.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
    }
}
