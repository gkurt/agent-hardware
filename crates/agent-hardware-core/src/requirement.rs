//! What a backend or command needs from the machine beyond agent-hardware itself, for
//! `install` (which installs it), `uninstall` (which removes what `install` put there) and
//! `setup --print` (which lists it).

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
    /// Packages of the OS's package manager. Made only by [`Install::package`], so the
    /// commands always come from [`Manager`]'s templates.
    Package {
        /// The package manager (`winget`, `apt-get`, `dnf`, `pacman`, `dism`, `brew`).
        manager: &'static str,
        /// The package ids (a Windows feature's name for dism).
        packages: Vec<String>,
        /// The command line `install` runs.
        command: Vec<String>,
        /// The command line `uninstall` runs, for the packages `install` added.
        uninstall: Vec<String>,
    },
    /// A vendor's installer that no package manager carries: a zip downloaded from `url`, checked
    /// against `sha256` before anything in it runs, and `installer` from inside it, checked
    /// against its own hash and run unattended with `args`. Pinning both hashes means a changed
    /// file at the same address is refused, never run: a new release is a new pin, here.
    Download {
        url: &'static str,
        /// SHA-256 of the zip at `url`, lower-case hex.
        sha256: &'static str,
        /// The installer's path inside the zip.
        installer: &'static str,
        /// SHA-256 of the installer, lower-case hex.
        installer_sha256: &'static str,
        /// The installer's arguments for an unattended install.
        args: &'static [&'static str],
        /// The command `uninstall` runs: the vendor's own uninstaller, when it is on this
        /// machine (read from where the vendor's installer put it, never from the ledger).
        uninstall: Option<Vec<String>>,
    },
    /// Nothing to download: `agent-hardware setup` does it.
    Setup,
    /// No package for it: the user installs it from `url` by hand.
    Manual {
        url: &'static str,
        steps: &'static str,
    },
}

impl Install {
    /// The packages `packages` of `manager`, or `None` for a manager agent-hardware does not
    /// know or a list it cannot take (winget and dism take one id per command).
    pub fn package(manager: &str, packages: Vec<String>) -> Option<Install> {
        let m = Manager::named(manager)?;
        Some(Install::Package {
            manager: m.name(),
            command: m.install(&packages)?,
            uninstall: m.uninstall(&packages)?,
            packages,
        })
    }

    /// The file name a download is recorded under in the ledger: the last part of its url.
    pub fn download_name(url: &str) -> &str {
        url.rsplit('/').next().unwrap_or(url)
    }
}

/// What the ledger names as the manager of a requirement [`Install::Download`] installed.
pub const DOWNLOAD: &str = "download";

/// A package manager `install` and `uninstall` drive, with the commands for each. The commands
/// are unattended: the install is the user's explicit request, and an agent's shell cannot
/// answer prompts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Manager {
    AptGet,
    Dnf,
    Pacman,
    Winget,
    Dism,
    Brew,
}

impl Manager {
    pub const ALL: &'static [Manager] = &[
        Manager::AptGet,
        Manager::Dnf,
        Manager::Pacman,
        Manager::Winget,
        Manager::Dism,
        Manager::Brew,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Manager::AptGet => "apt-get",
            Manager::Dnf => "dnf",
            Manager::Pacman => "pacman",
            Manager::Winget => "winget",
            Manager::Dism => "dism",
            Manager::Brew => "brew",
        }
    }

    pub fn named(name: &str) -> Option<Manager> {
        Manager::ALL.iter().copied().find(|m| m.name() == name)
    }

    /// Whether a command takes one package only.
    fn single(self) -> bool {
        match self {
            Manager::Winget | Manager::Dism => true,
            Manager::AptGet | Manager::Dnf | Manager::Pacman | Manager::Brew => false,
        }
    }

    fn with(base: &[&str], packages: &[String]) -> Vec<String> {
        base.iter()
            .map(|s| s.to_string())
            .chain(packages.iter().cloned())
            .collect()
    }

    /// The command that installs `packages`.
    pub fn install(self, packages: &[String]) -> Option<Vec<String>> {
        if packages.is_empty() || (self.single() && packages.len() != 1) {
            return None;
        }
        Some(match self {
            Manager::AptGet => Self::with(&["apt-get", "install", "-y"], packages),
            Manager::Dnf => Self::with(&["dnf", "install", "-y"], packages),
            Manager::Pacman => Self::with(&["pacman", "-S", "--needed", "--noconfirm"], packages),
            // Machine-wide installers still raise their own UAC prompt.
            Manager::Winget => Self::with(
                &[
                    "winget",
                    "install",
                    "--accept-package-agreements",
                    "--accept-source-agreements",
                    "--disable-interactivity",
                    "--exact",
                    "--id",
                ],
                packages,
            ),
            Manager::Dism => vec![
                "dism.exe".into(),
                "/online".into(),
                "/enable-feature".into(),
                format!("/featurename:{}", packages[0]),
                "/all".into(),
                "/norestart".into(),
            ],
            Manager::Brew => Self::with(&["brew", "install"], packages),
        })
    }

    /// The command that removes `packages`. On Linux it is the low-level tool, not the
    /// resolver: dpkg, rpm and `pacman -R` refuse to remove a package something else depends
    /// on, where `apt-get remove` and `dnf remove` would remove the dependents too, unasked.
    /// The dependencies the install pulled in stay (`apt-get autoremove` and the like take them).
    pub fn uninstall(self, packages: &[String]) -> Option<Vec<String>> {
        if packages.is_empty() || (self.single() && packages.len() != 1) {
            return None;
        }
        Some(match self {
            Manager::AptGet => Self::with(&["dpkg", "--remove"], packages),
            Manager::Dnf => Self::with(&["rpm", "--erase"], packages),
            Manager::Pacman => Self::with(&["pacman", "-R", "--noconfirm"], packages),
            Manager::Winget => Self::with(
                &[
                    "winget",
                    "uninstall",
                    "--accept-source-agreements",
                    "--disable-interactivity",
                    "--exact",
                    "--id",
                ],
                packages,
            ),
            Manager::Dism => vec![
                "dism.exe".into(),
                "/online".into(),
                "/disable-feature".into(),
                format!("/featurename:{}", packages[0]),
                "/norestart".into(),
            ],
            // Refuses, as dpkg does, to remove a formula another installed one depends on.
            Manager::Brew => Self::with(&["brew", "uninstall"], packages),
        })
    }

    /// The command whose success says `package` is installed, or `None` when the manager has
    /// none that runs without an administrator (dism): the requirement's own check stands in.
    pub fn query(self, package: &str) -> Option<Vec<String>> {
        let p = package.to_string();
        Some(match self {
            // dpkg-query succeeds for a removed package whose config files remain, so the
            // status is printed and checked; see [`Manager::installed`].
            Manager::AptGet => vec![
                "dpkg-query".into(),
                "--show".into(),
                "--showformat=${Status}".into(),
                p,
            ],
            Manager::Dnf => vec!["rpm".into(), "--query".into(), p],
            Manager::Pacman => vec!["pacman".into(), "-Q".into(), p],
            Manager::Winget => vec![
                "winget".into(),
                "list".into(),
                "--accept-source-agreements".into(),
                "--disable-interactivity".into(),
                "--exact".into(),
                "--id".into(),
                p,
            ],
            Manager::Dism => return None,
            Manager::Brew => vec!["brew".into(), "list".into(), "--versions".into(), p],
        })
    }

    /// Whether [`Manager::query`]'s run says the package is installed.
    pub fn installed(self, success: bool, stdout: &str) -> bool {
        match self {
            Manager::AptGet => {
                success
                    && stdout.trim_end().ends_with(" installed")
                    && stdout.contains("install ok")
            }
            // `brew list --versions` of a formula that is not installed prints nothing, and
            // some versions of it still succeed.
            Manager::Brew => success && !stdout.trim().is_empty(),
            Manager::Dnf | Manager::Pacman | Manager::Winget | Manager::Dism => success,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn linux_removes_with_the_tool_that_refuses_to_take_dependents() {
        let p = s(&["pcscd", "libccid"]);
        assert_eq!(
            Manager::AptGet.uninstall(&p).unwrap(),
            s(&["dpkg", "--remove", "pcscd", "libccid"])
        );
        assert_eq!(
            Manager::Dnf.uninstall(&p).unwrap(),
            s(&["rpm", "--erase", "pcscd", "libccid"])
        );
        assert_eq!(
            Manager::Pacman.uninstall(&p).unwrap(),
            s(&["pacman", "-R", "--noconfirm", "pcscd", "libccid"])
        );
    }

    #[test]
    fn winget_and_dism_take_one_package() {
        assert!(Install::package("winget", s(&["a", "b"])).is_none());
        assert!(Install::package("dism", s(&[])).is_none());
        let Some(Install::Package {
            command, uninstall, ..
        }) = Install::package("dism", s(&["HypervisorPlatform"]))
        else {
            panic!()
        };
        assert!(
            command.contains(&"/enable-feature".to_string())
                && command.contains(&"/featurename:HypervisorPlatform".to_string())
        );
        assert!(
            uninstall.contains(&"/disable-feature".to_string())
                && uninstall.contains(&"/featurename:HypervisorPlatform".to_string())
        );
        assert_eq!(
            Manager::Winget
                .uninstall(&s(&["Gyan.FFmpeg"]))
                .unwrap()
                .last()
                .unwrap(),
            "Gyan.FFmpeg"
        );
    }

    #[test]
    fn unknown_managers_have_no_commands() {
        assert!(Install::package("port", s(&["ffmpeg"])).is_none());
    }

    #[test]
    fn homebrew_installs_unattended_and_must_list_a_version() {
        let Some(Install::Package {
            command, uninstall, ..
        }) = Install::package("brew", s(&["ffmpeg"]))
        else {
            panic!()
        };
        assert_eq!(command, s(&["brew", "install", "ffmpeg"]));
        assert_eq!(uninstall, s(&["brew", "uninstall", "ffmpeg"]));
        assert!(Manager::Brew.installed(true, "ffmpeg 8.0_1\n"));
        assert!(!Manager::Brew.installed(true, ""));
        assert!(!Manager::Brew.installed(false, ""));
    }

    #[test]
    fn dpkg_status_must_say_installed() {
        assert!(Manager::AptGet.installed(true, "install ok installed"));
        assert!(!Manager::AptGet.installed(true, "deinstall ok config-files"));
        assert!(!Manager::AptGet.installed(false, ""));
    }
}
