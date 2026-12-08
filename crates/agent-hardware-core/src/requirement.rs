//! What a backend or command needs from the machine beyond agent-hardware itself, for
//! `install` (which installs it) and `setup --print` (which lists it).

use serde::Serialize;

/// One thing a backend or command stands on.
#[derive(Debug, Clone, Serialize)]
pub struct Requirement {
    /// The name `install` takes: `ffmpeg`, `qemu`, `usbip-win2`, ...
    pub name: &'static str,
    /// What it is for, in words: `--via usb`, `vm start`, ...
    #[serde(rename = "for")]
    pub purpose: &'static str,
    /// What exactly is needed.
    pub needs: String,
    /// Whether this machine has it; `None` when that cannot be told without trying.
    pub installed: Option<bool>,
    /// How `install` gets it.
    pub install: Install,
    /// Anything to know before or after installing it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// How a requirement is installed.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "method", rename_all = "snake_case")]
pub enum Install {
    /// A package of the OS's package manager, run as the given command.
    Package {
        /// The package manager (`winget`, `apt-get`, `dnf`, `pacman`).
        manager: &'static str,
        /// The command line `install` runs.
        command: Vec<String>,
    },
    /// Nothing to download: `agent-hardware setup` does it.
    Setup,
    /// No package for it: the user installs it from `url` by hand.
    Manual { url: &'static str, steps: &'static str },
}
