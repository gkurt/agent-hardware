//! The ledger: what `install` and `setup` changed on this machine, so `uninstall` removes only
//! the packages agent-hardware added (never one the user had before) and `teardown` knows which
//! of its own parts it made.
//!
//! It lives where the user who runs `install` can write and nobody else can:
//! `/var/lib/agent-hardware/ledger.json` on Linux, where install and setup run as root, and
//! `%LOCALAPPDATA%\agent-hardware\ledger.json` on Windows, where winget installs unelevated and
//! setup runs as the same user elevated. It holds names only, never commands: `uninstall`
//! builds each command from core's templates, and only for a package that is still one of
//! the requirement's own, so a ledger edited by hand can at most name a removal `--print`
//! shows first.

use agent_hardware_core::{Error, ErrorCode, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq)]
pub struct Ledger {
    /// Packages `install` added that were not on the machine before.
    #[serde(default)]
    pub packages: Vec<Package>,
    /// `setup` steps that changed the machine, newest per step.
    #[serde(default)]
    pub setup: Vec<SetupRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Package {
    /// The requirement it was installed for: `ffmpeg`, `usbip-win2`, ...
    pub requirement: String,
    /// The package manager that installed it.
    pub manager: String,
    /// Its id in that manager.
    pub package: String,
    /// When, in seconds since the Unix epoch.
    pub installed_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SetupRecord {
    /// The step: `com0com-pair`, `mf-camera`, `idd-driver`, or `linux` for Linux's one script.
    pub step: String,
    /// What the step made that teardown needs to find again (the com0com pair numbers).
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub detail: Value,
    pub at: u64,
}

pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Where the ledger lives on this OS.
pub fn path() -> PathBuf {
    #[cfg(windows)]
    {
        let base = std::env::var_os("LOCALAPPDATA")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        base.join("agent-hardware").join("ledger.json")
    }
    // Homebrew installs as the user, never as root, so the ledger is the user's too.
    #[cfg(target_os = "macos")]
    {
        let home = std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        home.join("Library/Application Support/agent-hardware/ledger.json")
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        PathBuf::from("/var/lib/agent-hardware/ledger.json")
    }
}

impl Ledger {
    /// The ledger at `path`; an empty one when there is none.
    pub fn load(path: &Path) -> Result<Ledger> {
        match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| {
                Error::new(ErrorCode::Internal, format!("the ledger {} is not valid ({e})", path.display()))
                    .with_fix("fix or delete it; uninstall then removes nothing it does not name, and teardown finds agent-hardware's parts by name")
                    .with_details(json!({ "ledger": path }))
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Ledger::default()),
            Err(e) => Err(Error::from_io(&format!("reading the ledger {}", path.display()), &e)),
        }
    }

    /// Write it to `path` (by rename, so a reader never sees half of it), or delete the file
    /// when nothing is left in it.
    pub fn save(&self, path: &Path) -> Result<()> {
        if self.packages.is_empty() && self.setup.is_empty() {
            return match std::fs::remove_file(path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(Error::from_io(
                    &format!("deleting the ledger {}", path.display()),
                    &e,
                )),
                _ => Ok(()),
            };
        }
        let io = |what: &str, e: std::io::Error| {
            Error::from_io(&format!("{what} the ledger {}", path.display()), &e)
        };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| io("making the directory of", e))?;
        }
        let temporary = path.with_extension("json.new");
        let text = serde_json::to_vec_pretty(self)
            .map_err(|e| Error::internal(format!("serializing the ledger: {e}")))?;
        std::fs::write(&temporary, text).map_err(|e| io("writing", e))?;
        std::fs::rename(&temporary, path).map_err(|e| io("replacing", e))
    }

    pub fn record_package(&mut self, requirement: &str, manager: &str, package: &str) {
        self.forget_package(manager, package);
        self.packages.push(Package {
            requirement: requirement.into(),
            manager: manager.into(),
            package: package.into(),
            installed_at: now(),
        });
    }

    pub fn forget_package(&mut self, manager: &str, package: &str) {
        self.packages
            .retain(|p| !(p.manager == manager && p.package == package));
    }

    /// The requirement names with recorded packages, in the order they were first installed.
    pub fn requirements(&self) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        for p in &self.packages {
            if !names.iter().any(|n| n.eq_ignore_ascii_case(&p.requirement)) {
                names.push(p.requirement.clone());
            }
        }
        names
    }

    // macOS's setup records nothing: teardown finds the drivers by their paths and the readers by their markers.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub fn record_setup(&mut self, step: &str, detail: Value) {
        self.setup.retain(|s| s.step != step);
        self.setup.push(SetupRecord {
            step: step.into(),
            detail,
            at: now(),
        });
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn setup_record(&self, step: &str) -> Option<&SetupRecord> {
        self.setup.iter().find(|s| s.step == step)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "agent-hardware-ledger-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("nested").join("ledger.json")
    }

    #[test]
    fn a_missing_ledger_is_empty() {
        assert_eq!(Ledger::load(&temp("missing")).unwrap(), Ledger::default());
    }

    #[test]
    fn it_round_trips_and_an_empty_one_is_deleted() {
        let path = temp("round");
        let mut ledger = Ledger::default();
        ledger.record_package("pcscd", "apt-get", "pcscd");
        ledger.record_package("pcscd", "apt-get", "libccid");
        ledger.record_package("ffmpeg", "apt-get", "ffmpeg");
        ledger.record_package("pcscd", "apt-get", "pcscd");
        ledger.record_setup("com0com-pair", json!({ "pairs": [3] }));
        ledger.save(&path).unwrap();
        let read = Ledger::load(&path).unwrap();
        assert_eq!(read, ledger);
        assert_eq!(
            read.packages.len(),
            3,
            "recording a package twice keeps one entry"
        );
        assert_eq!(read.requirements(), vec!["pcscd", "ffmpeg"]);
        assert_eq!(
            read.setup_record("com0com-pair").unwrap().detail["pairs"][0],
            3
        );

        let mut emptied = read;
        for p in emptied.packages.clone() {
            emptied.forget_package(&p.manager, &p.package);
        }
        emptied.setup.clear();
        emptied.save(&path).unwrap();
        assert!(!path.exists());
        emptied.save(&path).unwrap();
    }

    #[test]
    fn a_damaged_ledger_says_so() {
        let path = temp("damaged");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"{ not json").unwrap();
        let e = Ledger::load(&path).unwrap_err();
        assert!(e.fix.is_some());
    }
}
