//! `agent-hardware setup` and `install` on Windows: what each backend needs, which of it this
//! machine has, and the machine-wide steps agent-hardware makes for its own parts.
//!
//! Two kinds of thing stand under the Windows backends. Other people's software (usbip-win2,
//! com0com, a virtual audio cable, QEMU, ffmpeg) is listed by [`requirements`], and `install`
//! fetches what has a package; the rest says where it comes from. agent-hardware's own parts
//! need one elevated step each, which [`steps`] plans and setup runs:
//!
//! - `com0com-pair`: com0com's default pairs tie DCD and DSR together and keep RI off, so
//!   `signal` could not set them one by one; setup adds a pair wired for agent-hardware.
//! - `mf-camera`: the Frame Server loads the mf camera's source DLL by CLSID from HKLM and
//!   cannot read a user's profile, so the DLL is copied under Program Files and registered
//!   (`crates/agent-hardware-mfcam/register.ps1`).
//! - `idd-driver`: the display driver is test-signed and put in the driver store
//!   (`drivers/idd/install.ps1`). Turning test signing on is a decision about the machine's
//!   security, so setup never does it: without it the step is skipped, with the command.

use crate::sys;
use agent_hardware_core::{Install, Requirement};
use serde::Serialize;
use std::path::{Path, PathBuf};

/// The pair's wiring (com0com's `ReadMe.txt`, `setupc help`). On the program's end (A): DCD
/// follows the daemon's OUT1, DSR its DTR, RI its OUT2. On the daemon's end (B): DCD follows
/// whether a program has the A end open; DSR and CTS keep com0com's defaults (the program's
/// DTR and RTS).
const PAIR_A: &str = "PortName=COM#,dcd=rout1,dsr=rdtr,ri=rout2";
const PAIR_B: &str = "PortName=-,dcd=ropen";

/// The scripts of agent-hardware's own parts, built into the binary so a release without the
/// source tree can still run them. Each is run as a script block with its own parameters.
const REGISTER_MF: &str = include_str!("../../agent-hardware-mfcam/register.ps1");
const INSTALL_IDD: &str = include_str!("../../../drivers/idd/install.ps1");

const MF_DLL: &str = "agent_hardware_mfcam.dll";
const IDD_DLL: &str = "agent-hardware-idd.dll";
const IDD_INF: &str = "agent-hardware-idd.inf";

/// One machine-wide step of setup.
#[derive(Debug, Clone, Serialize)]
pub struct Step {
    pub name: &'static str,
    /// What it does, in words.
    pub does: String,
    /// Whether setup runs it: false when it is done already or cannot be done yet.
    pub run: bool,
    /// Why it does not run, when it does not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped: Option<String>,
    /// What would let it run, when something is missing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
    /// The PowerShell it runs.
    #[serde(skip)]
    script: String,
}

impl Step {
    fn run(name: &'static str, does: String, script: String) -> Self {
        Step { name, does, run: true, skipped: None, fix: None, script }
    }

    fn skip(name: &'static str, does: &str, why: impl Into<String>, fix: Option<String>) -> Self {
        Step { name, does: does.into(), run: false, skipped: Some(why.into()), fix, script: String::new() }
    }
}

/// The steps setup would take on this machine now.
pub fn steps() -> Vec<Step> {
    vec![com0com_pair(), mf_camera(), idd_driver()]
}

/// The PowerShell that runs the steps marked to run, or `None` when none is.
pub fn script(steps: &[Step]) -> Option<String> {
    let parts: Vec<&str> = steps.iter().filter(|s| s.run).map(|s| s.script.as_str()).collect();
    (!parts.is_empty()).then(|| format!("$ErrorActionPreference = 'Stop'\r\n{}", parts.join("\r\n")))
}

/// A single-quoted PowerShell string.
fn quoted(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "''"))
}

/// `script` as a script block called with `args`, so its `param()` block and `return`s stay
/// its own.
fn block(script: &str, args: &str) -> String {
    format!("& {{\r\n{script}\r\n}} {args}\r\n")
}

/// com0com's `setupc.exe`, where its installer puts it.
pub fn setupc() -> Option<PathBuf> {
    [std::env::var_os("ProgramFiles(x86)"), std::env::var_os("ProgramW6432"), std::env::var_os("ProgramFiles")]
        .into_iter()
        .flatten()
        .map(|base| PathBuf::from(base).join("com0com").join("setupc.exe"))
        .find(|f| f.is_file())
}

/// Whether some com0com pair is already wired as setup wires one.
fn wired_pair_exists() -> bool {
    sys::instance_ids("COM0COM").iter().filter_map(|id| id.to_ascii_uppercase().strip_prefix(r"COM0COM\PORT\CNCA").map(str::to_string)).any(|n| {
        let key = format!(r"SYSTEM\CurrentControlSet\Services\com0com\Parameters\CNCA{n}");
        sys::reg_string(&key, "dcd").is_some_and(|v| v.eq_ignore_ascii_case("rout1"))
    })
}

fn com0com_pair() -> Step {
    const DOES: &str = "add a com0com port pair whose modem lines agent-hardware can set one by one";
    let Some(setupc) = setupc() else {
        return Step::skip("com0com-pair", DOES, "com0com is not installed", Some("install com0com (`agent-hardware install com0com` says where), then rerun setup".into()));
    };
    if wired_pair_exists() {
        return Step::skip("com0com-pair", DOES, "a pair wired for agent-hardware exists", None);
    }
    let Some(dir) = setupc.parent() else {
        return Step::skip("com0com-pair", DOES, "setupc.exe has no directory", None);
    };
    // setupc finds com0com's INF in its working directory.
    let script = format!(
        "Push-Location {}\r\n\
         try {{ & '.\\setupc.exe' --silent install '{PAIR_A}' '{PAIR_B}'; if ($LASTEXITCODE) {{ throw \"setupc failed ($LASTEXITCODE)\" }} }}\r\n\
         finally {{ Pop-Location }}\r\n",
        quoted(dir)
    );
    Step::run("com0com-pair", DOES.into(), script)
}

/// The directory of this executable and, for a development build, the repository it was
/// built in (the nearest ancestor holding a `Cargo.toml` and `drivers`).
fn exe_dir_and_repo() -> (Option<PathBuf>, Option<PathBuf>) {
    let dir = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf));
    let repo = dir.as_ref().and_then(|d| d.ancestors().find(|a| a.join("Cargo.toml").is_file() && a.join("drivers").is_dir()).map(Path::to_path_buf));
    (dir, repo)
}

/// The mf camera's source DLL this build ships: beside the exe, or in its `deps\` (where
/// `cargo build -p agent-hardware` leaves it).
fn mf_dll() -> Option<PathBuf> {
    let (dir, _) = exe_dir_and_repo();
    let dir = dir?;
    [dir.join(MF_DLL), dir.join("deps").join(MF_DLL)].into_iter().find(|p| p.is_file())
}

fn same_file_contents(a: &Path, b: &Path) -> bool {
    matches!((std::fs::read(a), std::fs::read(b)), (Ok(x), Ok(y)) if x == y)
}

fn mf_camera() -> Step {
    const DOES: &str = "copy the mf camera's source DLL under Program Files and register it for the Frame Server (HKLM)";
    if !crate::mf::windows_11() {
        return Step::skip("mf-camera", DOES, "Media Foundation virtual cameras need Windows 11", None);
    }
    let Some(dll) = mf_dll() else {
        return Step::skip(
            "mf-camera",
            DOES,
            format!("{MF_DLL} is not beside agent-hardware.exe"),
            Some(format!("build the workspace (cargo build), or put {MF_DLL} from the release beside agent-hardware.exe")),
        );
    };
    if let Some(registered) = crate::mf::registered_dll() {
        if same_file_contents(&registered, &dll) {
            return Step::skip("mf-camera", DOES, format!("registered already ({})", registered.display()), None);
        }
    }
    let script = block(REGISTER_MF, &format!("-Dll {}", quoted(&dll)));
    Step::run("mf-camera", format!("{DOES}, from {}", dll.display()), script)
}

/// The built display driver: `idd\` beside the exe (a release), or `drivers\idd\out` of the
/// repository this was built in.
fn idd_build() -> Option<PathBuf> {
    let (dir, repo) = exe_dir_and_repo();
    [dir.map(|d| d.join("idd")), repo.map(|r| r.join("drivers").join("idd").join("out"))]
        .into_iter()
        .flatten()
        .find(|d| d.join(IDD_DLL).is_file() && d.join(IDD_INF).is_file())
}

/// Whether the WDK's Inf2Cat and the SDK's signtool are installed, which test-signing the
/// driver needs (`Windows Kits\10\bin\<version>\<arch>\`).
fn signing_tools() -> bool {
    let Some(base) = std::env::var_os("ProgramFiles(x86)") else { return false };
    let bin = PathBuf::from(base).join(r"Windows Kits\10\bin");
    let mut inf2cat = false;
    let mut signtool = false;
    for version in std::fs::read_dir(&bin).into_iter().flatten().flatten() {
        for arch in std::fs::read_dir(version.path()).into_iter().flatten().flatten() {
            inf2cat |= arch.path().join("Inf2Cat.exe").is_file();
            signtool |= arch.path().join("signtool.exe").is_file();
        }
    }
    inf2cat && signtool
}

fn modified(path: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

fn idd_driver() -> Step {
    const DOES: &str = "test-sign agent-hardware's display driver and add it to the driver store (its test certificate goes into the machine's Root and TrustedPublisher stores)";
    let Some(out) = idd_build() else {
        return Step::skip(
            "idd-driver",
            DOES,
            "the display driver is not built",
            Some(r"build it with drivers\idd\build.ps1 (Visual Studio's C++ tools and the WDK), then rerun setup".into()),
        );
    };
    // install.ps1 signs a copy in out\package; a build newer than that copy is not installed.
    let rebuilt = match (modified(&out.join(IDD_DLL)), modified(&out.join("package").join(IDD_DLL))) {
        (Some(built), Some(signed)) => built > signed,
        _ => true,
    };
    if crate::idd::driver_installed() && !rebuilt {
        return Step::skip("idd-driver", DOES, "installed already", None);
    }
    if !crate::idd::test_signing() {
        return Step::skip(
            "idd-driver",
            DOES,
            "test signing is off, so Windows would refuse to load the driver",
            Some("turn test signing on yourself if you accept what it means for this machine: Secure Boot off in the firmware, then `bcdedit /set testsigning on` (elevated) and a restart; then rerun setup".into()),
        );
    }
    if !signing_tools() {
        return Step::skip(
            "idd-driver",
            DOES,
            "signing the driver needs the WDK's Inf2Cat and the SDK's signtool",
            Some("install the Windows Driver Kit (https://learn.microsoft.com/windows-hardware/drivers/download-the-wdk), then rerun setup".into()),
        );
    }
    let script = block(INSTALL_IDD, &format!("-Out {}", quoted(&out)));
    Step::run("idd-driver", format!("{DOES}, from {}", out.display()), script)
}

fn on_path(exe: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(exe).is_file()))
}

fn winget(id: &str) -> Install {
    // Unattended: the install is the user's explicit request, and an agent's shell cannot
    // answer winget's prompts. Machine-wide installers still raise their own UAC prompt.
    Install::Package {
        manager: "winget",
        command: ["winget", "install", "--exact", "--id", id, "--accept-package-agreements", "--accept-source-agreements", "--disable-interactivity"]
            .map(String::from)
            .to_vec(),
    }
}

/// What the Windows backends and commands need, and whether this machine has it.
pub fn requirements() -> Vec<Requirement> {
    let usbip = sys::instance_ids("ROOT").iter().any(|id| id.to_ascii_uppercase().starts_with(r"ROOT\USBIP_WIN2"));
    let com0com = !sys::instance_ids("COM0COM").is_empty();
    let qemu = on_path("qemu-system-x86_64.exe")
        || std::env::var_os("ProgramFiles").is_some_and(|b| PathBuf::from(b).join(r"qemu\qemu-system-x86_64.exe").is_file());
    vec![
        Requirement {
            name: "usbip-win2",
            purpose: "--via usb: every device kind as a standard USB device",
            needs: "usbip-win2's virtual host controller and usbip.exe".into(),
            installed: Some(usbip),
            install: winget("vadimgrn.usbip-win2"),
            note: Some("installs a kernel driver; read its README on driver signing first: https://github.com/vadimgrn/usbip-win2".into()),
        },
        Requirement {
            name: "mf-camera",
            purpose: "--via mf: cameras every app sees (Windows 11)",
            needs: "agent-hardware's camera source registered for the Frame Server".into(),
            installed: Some(crate::mf::registered()),
            install: Install::Setup,
            note: None,
        },
        Requirement {
            name: "com0com",
            purpose: "--via com0com: serial ports and GPS receivers",
            needs: "com0com (the signed 3.0.0.0 build), and a pair setup wires".into(),
            installed: Some(com0com && wired_pair_exists()),
            install: Install::Manual {
                url: "https://sourceforge.net/projects/com0com/files/com0com/3.0.0.0/",
                steps: "run the signed x64 installer as administrator, then `agent-hardware setup` elevated",
            },
            note: None,
        },
        Requirement {
            name: "vb-cable",
            purpose: "--via cable: microphones and speakers",
            needs: "a virtual audio cable (VB-CABLE, or Virtual Audio Cable)".into(),
            installed: Some(crate::cable::present()),
            install: Install::Manual {
                url: "https://vb-audio.com/Cable/",
                steps: "unzip, run VBCABLE_Setup_x64.exe as administrator, restart Windows; it makes itself the default playback device, so set yours back",
            },
            note: None,
        },
        Requirement {
            name: "idd-driver",
            purpose: "--via idd: displays",
            needs: "agent-hardware's display driver, built and test-signed, with test signing on".into(),
            installed: Some(crate::idd::driver_installed()),
            install: Install::Setup,
            note: Some(format!("test signing is {}", if crate::idd::test_signing() { "on" } else { "off" })),
        },
        Requirement {
            name: "ffmpeg",
            purpose: "feeding files to cameras and microphones, recording displays",
            needs: "ffmpeg on PATH".into(),
            installed: Some(on_path("ffmpeg.exe")),
            install: winget("Gyan.FFmpeg"),
            note: Some("open a new shell afterwards, so PATH has it".into()),
        },
        Requirement {
            name: "qemu",
            purpose: "vm start",
            needs: "QEMU".into(),
            installed: Some(qemu),
            install: winget("SoftwareFreedomConservancy.QEMU"),
            note: None,
        },
        Requirement {
            name: "whpx",
            purpose: "vm start at native speed",
            needs: "the Windows Hypervisor Platform".into(),
            installed: Some(sys::whpx()),
            install: Install::Package {
                manager: "dism",
                command: ["dism.exe", "/online", "/enable-feature", "/featurename:HypervisorPlatform", "/all", "/norestart"].map(String::from).to_vec(),
            },
            note: Some("needs an administrator, and a restart before it works".into()),
        },
    ]
}
