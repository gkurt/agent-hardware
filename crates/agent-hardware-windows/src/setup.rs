//! `agent-hardware setup` on Windows: what each backend needs, which of it this machine has,
//! and the one configuration step agent-hardware makes itself.
//!
//! Every Windows backend stands on a driver someone else ships (usbip-win2, com0com,
//! VB-CABLE) or on agent-hardware's own test-signed display driver. Installing a driver is
//! the administrator's decision, and each of these comes with its own installer, so setup
//! does not download or install any of them: it says what is missing and where it comes
//! from. What it does do, elevated, is add a com0com pair wired for agent-hardware: com0com's
//! default pairs tie DCD and DSR together and keep RI off, so `signal` could not set them
//! one by one.

use crate::sys;
use serde_json::{json, Value};
use std::path::PathBuf;

/// The pair's wiring (com0com's `ReadMe.txt`, `setupc help`). On the program's end (A): DCD
/// follows the daemon's OUT1, DSR its DTR, RI its OUT2. On the daemon's end (B): DCD follows
/// whether a program has the A end open; DSR and CTS keep com0com's defaults (the program's
/// DTR and RTS).
const PAIR_A: &str = "PortName=COM#,dcd=rout1,dsr=rdtr,ri=rout2";
const PAIR_B: &str = "PortName=-,dcd=ropen";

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

/// The PowerShell script setup runs elevated, or `None` if there is nothing to do.
pub fn script() -> Option<String> {
    let setupc = setupc()?;
    if wired_pair_exists() {
        return None;
    }
    let dir = setupc.parent()?.display().to_string();
    // setupc finds com0com's INF in its working directory.
    Some(format!(
        "$ErrorActionPreference = 'Stop'\r\n\
         Push-Location '{dir}'\r\n\
         try {{ & '.\\setupc.exe' --silent install '{PAIR_A}' '{PAIR_B}'; if ($LASTEXITCODE) {{ throw \"setupc failed ($LASTEXITCODE)\" }} }}\r\n\
         finally {{ Pop-Location }}\r\n"
    ))
}

/// What each backend needs and whether this machine has it.
pub fn requirements() -> Value {
    let installed = |exe: &str| std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(exe).is_file()));
    let usbip = sys::instance_ids("ROOT").iter().any(|id| id.to_ascii_uppercase().starts_with(r"ROOT\USBIP_WIN2"));
    let com0com = !sys::instance_ids("COM0COM").is_empty();
    json!([
        {
            "for": "--via usb: every device kind as a standard USB device",
            "needs": "usbip-win2",
            "installed": usbip,
            "get": "https://github.com/vadimgrn/usbip-win2/releases (installer, administrator; read its README on driver signing)",
        },
        {
            "for": "--via mf: cameras every app sees (Windows 11)",
            "needs": "agent-hardware-mfcam.dll registered for the Frame Server (HKLM, once per machine)",
            "installed": crate::mf::registered(),
            "get": "elevated, from agent-hardware's source after a build: powershell -ExecutionPolicy Bypass -File crates/agent-hardware-mfcam/register.ps1",
        },
        {
            "for": "--via com0com: serial ports",
            "needs": "com0com",
            "installed": com0com,
            "wired_pair": com0com && wired_pair_exists(),
            "get": "https://sourceforge.net/projects/com0com/ (the signed 3.0.0.0 build; administrator), then `agent-hardware setup` elevated",
        },
        {
            "for": "--via cable: microphones and speakers",
            "needs": "a virtual audio cable (VB-CABLE, or Virtual Audio Cable)",
            "get": "https://vb-audio.com/Cable/ (administrator, then restart Windows); `agent-hardware status` says whether one is found",
        },
        {
            "for": "--via idd: displays",
            "needs": "agent-hardware's IddCx display driver, which loads only with test signing on",
            "installed": crate::idd::driver_installed(),
            "test_signing": crate::idd::test_signing(),
            "get": "drivers/idd in agent-hardware's source: build.ps1, then install.ps1 elevated; test signing needs Secure Boot off and `bcdedit /set testsigning on` (elevated), then a restart",
        },
        {
            "for": "camera, display recording and video feeds",
            "needs": "ffmpeg on PATH",
            "installed": installed("ffmpeg.exe"),
            "get": "winget install Gyan.FFmpeg",
        },
        {
            "for": "vm start",
            "needs": "QEMU, and the Windows Hypervisor Platform for speed",
            "installed": installed("qemu-system-x86_64.exe") || [std::env::var_os("ProgramFiles")].into_iter().flatten().any(|b| PathBuf::from(b).join("qemu").join("qemu-system-x86_64.exe").is_file()),
            "get": "winget install SoftwareFreedomConservancy.QEMU; elevated: Enable-WindowsOptionalFeature -Online -FeatureName HypervisorPlatform",
        },
    ])
}
