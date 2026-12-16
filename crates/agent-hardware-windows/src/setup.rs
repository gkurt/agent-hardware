//! `agent-hardware setup`, `teardown` and `install` on Windows: what each backend needs, which
//! of it this machine has, and the machine-wide steps agent-hardware makes for its own parts
//! ([`steps`]) and takes back ([`teardown_steps`]).
//!
//! Two kinds of thing stand under the Windows backends. Other people's software (usbip-win2,
//! com0com, a virtual audio cable, QEMU, ffmpeg) is listed by [`requirements`], and `install`
//! fetches what has a package, downloads com0com from its project with pinned hashes, and says
//! where the rest comes from (VB-CABLE's licence forbids another program installing it).
//! agent-hardware's own parts
//! need one elevated step each, which [`steps`] plans and setup runs:
//!
//! - `com0com-pair`: com0com's default pairs tie DCD and DSR together and keep RI off, so
//!   `signal` could not set them one by one; setup adds a pair wired for agent-hardware.
//! - `mf-camera`: the Frame Server loads the mf camera's source DLL by CLSID from HKLM and
//!   cannot read a user's profile, so the DLL is copied under Program Files and registered
//!   (`crates/agent-hardware-mfcam/register.ps1`).
//! - `idd-driver`: the display driver is test-signed and put in the driver store
//!   (`drivers/idd/install.ps1`), its test certificate trusted in Root and TrustedPublisher.
//!   Test signing stays off: a user-mode driver loads without it.
//! - `broker`: the [broker](crate::broker) service, which attaches USB devices and creates
//!   displays for the users setup names (the one running it), so their daemons run
//!   unelevated. Its executable is copied under Program Files, since the service runs it as
//!   SYSTEM and nobody but an administrator may be able to replace it.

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
        Step {
            name,
            does,
            run: true,
            skipped: None,
            fix: None,
            script,
        }
    }

    fn skip(name: &'static str, does: &str, why: impl Into<String>, fix: Option<String>) -> Self {
        Step {
            name,
            does: does.into(),
            run: false,
            skipped: Some(why.into()),
            fix,
            script: String::new(),
        }
    }
}

/// The steps setup would take on this machine now.
pub fn steps() -> Vec<Step> {
    let idd = idd_driver();
    let display_driver = idd.run || crate::idd::driver_installed();
    vec![
        com0com_pair(),
        mf_camera(),
        idd,
        broker_service(display_driver),
    ]
}

/// A PowerShell single-quoted string of any text.
fn ps(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// `display_driver`: the display driver is installed, or this setup installs it.
fn broker_service(display_driver: bool) -> Step {
    const DOES: &str = "install the agent-hardware-broker service (LocalSystem, from a copy of agent-hardware.exe under Program Files), which attaches USB devices \
                        and creates displays for this user's daemons, so they need no administrator";
    let (Some(exe), Some(target), Some(sid)) = (
        std::env::current_exe().ok(),
        crate::broker::installed_exe(),
        sys::user_sid(),
    ) else {
        return Step::skip(
            "broker",
            DOES,
            "this executable, Program Files or this user's SID could not be found",
            None,
        );
    };
    // A service running as SYSTEM is worth having only for something it serves.
    if !crate::broker::registered() && !display_driver && crate::usb::controller().is_err() {
        return Step::skip(
            "broker",
            DOES,
            "nothing it serves is installed: neither usbip-win2 nor the display driver",
            Some("install usbip-win2 (`agent-hardware install usbip-win2`) or build the display driver, then rerun setup".into()),
        );
    }
    let serves = crate::broker::users()
        .iter()
        .any(|u| u.eq_ignore_ascii_case(&sid));
    let current = same_file_contents(&exe, &target);
    if crate::broker::registered() && crate::broker::running() && serves && current {
        return Step::skip(
            "broker",
            DOES,
            format!("installed, running and serving this user ({sid})"),
            None,
        );
    }
    let mut does = format!("{DOES}; it serves {sid}");
    if crate::broker::running() {
        does.push_str("; restarting it removes the devices it holds for running daemons");
    }
    Step::run("broker", does, broker_install_script(&exe, &target, &sid))
}

/// Stop the service if it runs, copy the executable, register the service if it is not, add
/// `sid` to the users it serves, and start it.
fn broker_install_script(exe: &Path, target: &Path, sid: &str) -> String {
    let service = crate::broker::SERVICE;
    let parameters = format!(r"HKLM:\{}", crate::broker::PARAMETERS);
    let dir = target.parent().unwrap_or(target);
    format!(
        "$service = Get-Service {name} -ErrorAction SilentlyContinue\r\n\
         if ($service -and $service.Status -ne 'Stopped') {{ Stop-Service {name} -Force; $service.WaitForStatus('Stopped', '00:00:30') }}\r\n\
         New-Item -ItemType Directory -Force {dir} | Out-Null\r\n\
         Copy-Item -LiteralPath {exe} -Destination {target} -Force\r\n\
         if (-not $service) {{\r\n  \
           New-Service -Name {name} -BinaryPathName {bin} -DisplayName 'agent-hardware broker' -StartupType Automatic \
             -Description 'Attaches USB devices and creates displays for the agent-hardware daemons of the users agent-hardware setup named.' | Out-Null\r\n\
         }}\r\n\
         if (-not (Test-Path {key})) {{ New-Item -Path {key} | Out-Null }}\r\n\
         $users = @((Get-ItemProperty -Path {key} -Name Users -ErrorAction SilentlyContinue).Users | Where-Object {{ $_ }})\r\n\
         if ($users -notcontains {sid}) {{ $users += {sid} }}\r\n\
         New-ItemProperty -Path {key} -Name Users -PropertyType MultiString -Value ([string[]]$users) -Force | Out-Null\r\n\
         Start-Service {name}\r\n",
        name = ps(service),
        dir = ps(&dir.display().to_string()),
        exe = ps(&exe.display().to_string()),
        target = ps(&target.display().to_string()),
        bin = ps(&format!("\"{}\" broker", target.display())),
        key = ps(&parameters),
        sid = ps(sid),
    )
}

/// Stop and delete the service, and delete its executable's directory.
fn broker_remove_script() -> String {
    let service = crate::broker::SERVICE;
    format!(
        "if (Get-Service {name} -ErrorAction SilentlyContinue) {{\r\n  \
           Stop-Service {name} -Force -ErrorAction SilentlyContinue\r\n  \
           sc.exe delete {name} | Out-Null\r\n  \
           if ($LASTEXITCODE) {{ throw \"sc delete {service} failed ($LASTEXITCODE)\" }}\r\n\
         }}\r\n\
         $dir = Join-Path $env:ProgramFiles 'agent-hardware\\broker'\r\n\
         if (Test-Path $dir) {{ Remove-Item -Recurse -Force $dir }}\r\n\
         $parent = Join-Path $env:ProgramFiles 'agent-hardware'\r\n\
         if ((Test-Path $parent) -and -not (Get-ChildItem $parent -Force)) {{ Remove-Item $parent }}\r\n",
        name = ps(service),
    )
}

fn remove_broker_service() -> Step {
    const DOES: &str = "stop and delete the agent-hardware-broker service and its copy of agent-hardware.exe (the devices it holds go with it)";
    let dir_exists = crate::broker::installed_exe()
        .and_then(|e| e.parent().map(Path::is_dir))
        .unwrap_or(false);
    if !crate::broker::registered() && !dir_exists {
        return Step::skip("broker", DOES, "not installed", None);
    }
    Step::run("broker", DOES.into(), broker_remove_script())
}

/// The PowerShell that runs the steps marked to run, or `None` when none is.
pub fn script(steps: &[Step]) -> Option<String> {
    let parts: Vec<&str> = steps
        .iter()
        .filter(|s| s.run)
        .map(|s| s.script.as_str())
        .collect();
    (!parts.is_empty())
        .then(|| format!("$ErrorActionPreference = 'Stop'\r\n{}", parts.join("\r\n")))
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
    [
        std::env::var_os("ProgramFiles(x86)"),
        std::env::var_os("ProgramW6432"),
        std::env::var_os("ProgramFiles"),
    ]
    .into_iter()
    .flatten()
    .map(|base| PathBuf::from(base).join("com0com").join("setupc.exe"))
    .find(|f| f.is_file())
}

/// The numbers `n` of the com0com pairs (CNCA<n>/CNCB<n>) wired as setup wires one: no other
/// wiring routes the A end's DCD from the B end's OUT1.
pub fn wired_pairs() -> Vec<u32> {
    let mut pairs: Vec<u32> = sys::instance_ids("COM0COM")
        .iter()
        .filter_map(|id| {
            id.to_ascii_uppercase()
                .strip_prefix(r"COM0COM\PORT\CNCA")
                .and_then(|n| n.parse().ok())
        })
        .filter(|n| {
            crate::com0com::pin_setting(&format!("CNCA{n}"), "dcd")
                .is_some_and(|v| v.eq_ignore_ascii_case("rout1"))
        })
        .collect();
    pairs.sort_unstable();
    pairs.dedup();
    pairs
}

/// Whether some com0com pair is already wired as setup wires one.
fn wired_pair_exists() -> bool {
    !wired_pairs().is_empty()
}

fn com0com_pair() -> Step {
    const DOES: &str =
        "add a com0com port pair whose modem lines agent-hardware can set one by one";
    let Some(setupc) = setupc() else {
        return Step::skip("com0com-pair", DOES, "com0com is not installed", Some("run `agent-hardware install com0com` from an elevated PowerShell, then rerun setup".into()));
    };
    if wired_pair_exists() {
        return Step::skip(
            "com0com-pair",
            DOES,
            "a pair wired for agent-hardware exists",
            None,
        );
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
    let dir = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(Path::to_path_buf));
    let repo = dir.as_ref().and_then(|d| {
        d.ancestors()
            .find(|a| a.join("Cargo.toml").is_file() && a.join("drivers").is_dir())
            .map(Path::to_path_buf)
    });
    (dir, repo)
}

/// The mf camera's source DLL this build ships: beside the exe, or in its `deps\` (where
/// `cargo build -p agent-hardware` leaves it).
fn mf_dll() -> Option<PathBuf> {
    let (dir, _) = exe_dir_and_repo();
    let dir = dir?;
    [dir.join(MF_DLL), dir.join("deps").join(MF_DLL)]
        .into_iter()
        .find(|p| p.is_file())
}

fn same_file_contents(a: &Path, b: &Path) -> bool {
    matches!((std::fs::read(a), std::fs::read(b)), (Ok(x), Ok(y)) if x == y)
}

fn mf_camera() -> Step {
    const DOES: &str = "copy the mf camera's source DLL under Program Files and register it for the Frame Server (HKLM)";
    if !crate::mf::windows_11() {
        return Step::skip(
            "mf-camera",
            DOES,
            "Media Foundation virtual cameras need Windows 11",
            None,
        );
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
            return Step::skip(
                "mf-camera",
                DOES,
                format!("registered already ({})", registered.display()),
                None,
            );
        }
    }
    let script = block(REGISTER_MF, &format!("-Dll {}", quoted(&dll)));
    Step::run(
        "mf-camera",
        format!("{DOES}, from {}", dll.display()),
        script,
    )
}

/// The built display driver: `idd\` beside the exe (a release), or `drivers\idd\out` of the
/// repository this was built in.
fn idd_build() -> Option<PathBuf> {
    let (dir, repo) = exe_dir_and_repo();
    [
        dir.map(|d| d.join("idd")),
        repo.map(|r| r.join("drivers").join("idd").join("out")),
    ]
    .into_iter()
    .flatten()
    .find(|d| d.join(IDD_DLL).is_file() && d.join(IDD_INF).is_file())
}

/// Whether the WDK's Inf2Cat and the SDK's signtool are installed, which test-signing the
/// driver needs (`Windows Kits\10\bin\<version>\<arch>\`).
fn signing_tools() -> bool {
    let Some(base) = std::env::var_os("ProgramFiles(x86)") else {
        return false;
    };
    let bin = PathBuf::from(base).join(r"Windows Kits\10\bin");
    let mut inf2cat = false;
    let mut signtool = false;
    for version in std::fs::read_dir(&bin).into_iter().flatten().flatten() {
        for arch in std::fs::read_dir(version.path())
            .into_iter()
            .flatten()
            .flatten()
        {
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
    let rebuilt = match (
        modified(&out.join(IDD_DLL)),
        modified(&out.join("package").join(IDD_DLL)),
    ) {
        (Some(built), Some(signed)) => built > signed,
        _ => true,
    };
    if crate::idd::driver_installed() && !rebuilt {
        return Step::skip("idd-driver", DOES, "installed already", None);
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
    Step::run(
        "idd-driver",
        format!("{DOES}, from {}", out.display()),
        script,
    )
}

/// The steps teardown would take on this machine now: setup's, backwards. `pairs` are the
/// com0com pairs the ledger says setup made; without a record, every pair wired as setup
/// wires one is taken for setup's. `idd_recorded` says setup installed the display driver,
/// so teardown removes its test certificate even when the driver itself is gone.
pub fn teardown_steps(pairs: Option<&[u32]>, idd_recorded: bool) -> Vec<Step> {
    // The broker first: the devices it holds go before the drivers under them.
    vec![
        remove_broker_service(),
        remove_com0com_pairs(pairs),
        unregister_mf_camera(),
        remove_idd_driver(idd_recorded),
    ]
}

fn remove_com0com_pairs(recorded: Option<&[u32]>) -> Step {
    const DOES: &str = "remove the com0com port pairs setup added";
    let wired = wired_pairs();
    let pairs: Vec<u32> = match recorded {
        // A recorded pair that is gone, or that someone rewired since, is not touched.
        Some(recorded) => wired
            .iter()
            .copied()
            .filter(|n| recorded.contains(n))
            .collect(),
        None => wired,
    };
    if pairs.is_empty() {
        return Step::skip("com0com-pair", DOES, "no pair setup added is here", None);
    }
    let Some(dir) = setupc().and_then(|s| s.parent().map(Path::to_path_buf)) else {
        return Step::skip(
            "com0com-pair",
            DOES,
            "com0com's setupc.exe is not where its installer puts it",
            Some("remove the pair with com0com's own setup".into()),
        );
    };
    let names: Vec<String> = pairs.iter().map(|n| format!("CNCA{n}/CNCB{n}")).collect();
    let mut step = Step::run(
        "com0com-pair",
        format!("{DOES}: {}", names.join(", ")),
        remove_pairs_script(&dir, &pairs),
    );
    if recorded.is_none() {
        step.does
            .push_str(" (no ledger: every pair wired for agent-hardware)");
    }
    step
}

/// `setupc remove <n>` for each pair, from com0com's directory (where setupc finds its INF).
fn remove_pairs_script(dir: &Path, pairs: &[u32]) -> String {
    let removes: String = pairs
        .iter()
        .map(|n| format!("  & '.\\setupc.exe' --silent remove {n}; if ($LASTEXITCODE) {{ throw \"setupc remove {n} failed ($LASTEXITCODE)\" }}\r\n"))
        .collect();
    format!(
        "Push-Location {}\r\ntry {{\r\n{removes}}}\r\nfinally {{ Pop-Location }}\r\n",
        quoted(dir)
    )
}

/// register.ps1 -Unregister, then the directories it leaves when they are empty; a copy the
/// Frame Server still has loaded stays, and the script says so.
fn unregister_mf_script() -> String {
    let tidy = "foreach ($d in @((Join-Path $env:ProgramFiles 'agent-hardware\\mfcam'), (Join-Path $env:ProgramFiles 'agent-hardware'), \
                (Join-Path $env:ProgramData 'agent-hardware\\mfcam'), (Join-Path $env:ProgramData 'agent-hardware'))) {\r\n  \
                if ((Test-Path $d) -and -not (Get-ChildItem $d -Force)) { Remove-Item $d }\r\n}\r\n";
    format!("{}{tidy}", block(REGISTER_MF, "-Unregister"))
}

fn unregister_mf_camera() -> Step {
    const DOES: &str =
        "unregister the mf camera's source DLL and delete its copies under Program Files";
    let program_files = std::env::var_os("ProgramFiles").map(PathBuf::from);
    let copies = program_files
        .as_ref()
        .and_then(|p| std::fs::read_dir(p.join(r"agent-hardware\mfcam")).ok())
        .is_some_and(|mut d| {
            d.any(|e| e.is_ok_and(|e| e.file_name().to_string_lossy().ends_with(".dll")))
        });
    if crate::mf::registered_dll().is_none() && !copies {
        return Step::skip("mf-camera", DOES, "not registered", None);
    }
    Step::run("mf-camera", DOES.into(), unregister_mf_script())
}

/// Whether this boot has test signing on, for teardown's word on what it left.
pub fn test_signing() -> bool {
    crate::idd::test_signing()
}

fn remove_idd_driver(recorded: bool) -> Step {
    const DOES: &str = "remove agent-hardware's display devices, its driver package and its test certificate (test signing stays as it is)";
    if !crate::idd::driver_installed() && !recorded {
        return Step::skip("idd-driver", DOES, "not installed", None);
    }
    Step::run("idd-driver", DOES.into(), block(INSTALL_IDD, "-Remove"))
}

fn on_path(exe: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(exe).is_file()))
}

fn winget(id: &str) -> Install {
    Install::package("winget", vec![id.to_string()]).expect("winget takes one id")
}

/// com0com 3.0.0.0, the last signed build, from its SourceForge project. The hashes are of the
/// files as published there (zip downloaded and checked 2026-12-08; the x64 installer inside
/// carries a valid Authenticode signature by CyberCircuits). Its installer is NSIS: `/S` is
/// silent. NSIS's uninstaller copies itself away and returns at once unless `_?=` names the
/// install directory, so `uninstall` passes it, to wait for the removal.
fn com0com_download() -> Install {
    let uninstall = setupc()
        .and_then(|s| s.parent().map(Path::to_path_buf))
        .and_then(|dir| {
            let exe = dir.join("uninstall.exe");
            exe.is_file().then(|| {
                vec![
                    exe.display().to_string(),
                    "/S".into(),
                    format!("_?={}", dir.display()),
                ]
            })
        });
    Install::Download {
        url: "https://downloads.sourceforge.net/project/com0com/com0com/3.0.0.0/com0com-3.0.0.0-i386-and-x64-signed.zip",
        sha256: "6e5d4359865277430d4ae88c73fb7e648a0ed8e81aea5002478179cfcb0bb0e1",
        installer: "Setup_com0com_v3.0.0.0_W7_x64_signed.exe",
        installer_sha256: "26486b28604b49a9008c54feb11b9ece0008a8287ee5caf0bcf2a62f4317128f",
        args: &["/S"],
        uninstall,
    }
}

/// What the Windows backends and commands need, and whether this machine has it.
pub fn requirements() -> Vec<Requirement> {
    let usbip = !sys::instances_with_hardware_id("ROOT", crate::usb::CONTROLLER).is_empty();
    let qemu = on_path("qemu-system-x86_64.exe")
        || std::env::var_os("ProgramFiles").is_some_and(|b| {
            PathBuf::from(b)
                .join(r"qemu\qemu-system-x86_64.exe")
                .is_file()
        });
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
            needs: "com0com (the signed 3.0.0.0 build); setup then adds a pair wired for agent-hardware".into(),
            installed: Some(setupc().is_some()),
            install: com0com_download(),
            note: Some(if setupc().is_some() && !wired_pair_exists() {
                "installed, with no pair wired for agent-hardware yet: run `agent-hardware setup` elevated".into()
            } else {
                "installs a kernel driver signed by CyberCircuits (the 2017 3.0.0.0 build), and com0com's own CNCA0/CNCB0 pair; needs an elevated shell".into()
            }),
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
            // Not downloaded like com0com: VB-CABLE's licence (readme.txt in its pack) does not
            // allow integrating the package in another software's installation procedure.
            note: Some("one cable carries one microphone or speaker; VB-Audio's licence leaves installing it to you".into()),
        },
        Requirement {
            name: "idd-driver",
            purpose: "--via idd: displays",
            needs: "agent-hardware's display driver, built and test-signed".into(),
            installed: Some(crate::idd::driver_installed()),
            install: Install::Setup,
            note: None,
        },
        Requirement {
            name: "broker",
            purpose: "--via usb and --via idd without an administrator",
            needs: "the agent-hardware-broker service, running and serving this user".into(),
            installed: Some(crate::broker::unavailable().is_none()),
            install: Install::Setup,
            note: (!crate::broker::registered()).then(|| "without it, plugging those needs agent-hardware run elevated".into()),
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
            install: Install::package("dism", vec!["HypervisorPlatform".into()]).expect("dism takes one feature"),
            note: Some("needs an administrator, and a restart before it works".into()),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// PowerShell's own parser on `script`: its syntax errors, without running any of it.
    fn parse_errors(script: &str) -> String {
        let file = std::env::temp_dir().join(format!(
            "agent-hardware-parse-{}-{}.ps1",
            std::process::id(),
            script.len()
        ));
        std::fs::write(&file, script).unwrap();
        let check = format!(
            "$e = $null; [void][System.Management.Automation.Language.Parser]::ParseFile('{}', [ref]$null, [ref]$e); $e | ForEach-Object {{ $_.Message }}",
            file.display()
        );
        let out = std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", &check])
            .output()
            .unwrap();
        let _ = std::fs::remove_file(&file);
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[test]
    fn teardown_scripts_parse() {
        let steps = [
            Step::run(
                "com0com-pair",
                String::new(),
                remove_pairs_script(Path::new(r"C:\Program Files (x86)\com0com"), &[3, 7]),
            ),
            Step::run("mf-camera", String::new(), unregister_mf_script()),
            Step::run("idd-driver", String::new(), block(INSTALL_IDD, "-Remove")),
            Step::run("broker", String::new(), broker_remove_script()),
        ];
        let script = script(&steps).unwrap();
        assert_eq!(parse_errors(&script), "", "{script}");
        assert!(script.contains("--silent remove 3") && script.contains("--silent remove 7"));
    }

    #[test]
    fn the_broker_install_script_parses_and_quotes_its_paths() {
        let script = broker_install_script(
            Path::new(r"S:\it's here\agent-hardware.exe"),
            Path::new(r"C:\Program Files\agent-hardware\broker\agent-hardware.exe"),
            "S-1-5-21-1-2-3-1001",
        );
        assert_eq!(parse_errors(&script), "", "{script}");
        assert!(script.contains(r"'S:\it''s here\agent-hardware.exe'"));
        assert!(script
            .contains(r#"'"C:\Program Files\agent-hardware\broker\agent-hardware.exe" broker'"#));
    }

    #[test]
    fn a_script_with_an_error_is_caught() {
        assert_ne!(parse_errors("& { if ( }"), "");
    }
}
