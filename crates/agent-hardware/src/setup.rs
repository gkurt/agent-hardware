//! `agent-hardware setup`: the one step that needs root (Windows: an administrator).
//! Everything after it runs as the user.

use agent_hardware_core::{Envelope, Error, ErrorCode};
#[cfg(any(target_os = "linux", windows))]
use serde_json::json;

#[cfg(target_os = "linux")]
pub fn run(print_only: bool, pcsc: bool) -> Envelope {
    // SAFETY: geteuid has no preconditions.
    let root = unsafe { libc::geteuid() } == 0;
    let user = std::env::var("SUDO_USER").ok().or_else(|| (!root).then(|| std::env::var("USER").ok()).flatten());
    let script = agent_hardware_linux::setup_script(user.as_deref(), pcsc);
    if print_only || !root {
        let mut data = json!({ "ran": false, "user": user, "pcsc": pcsc, "script": script, "requirements": agent_hardware_linux::requirements() });
        if !root && !print_only {
            let run = if pcsc { "sudo agent-hardware setup --pcsc" } else { "sudo agent-hardware setup" };
            data["run"] = json!(run);
            return Envelope::err(
                "setup",
                Error::new(ErrorCode::PermissionDenied, "setup changes system configuration and must run as root")
                    .with_fix(format!("{run}  (add --print to review the script first)"))
                    .with_details(data),
            );
        }
        return Envelope::ok("setup", data);
    }
    // The script's own output goes to stderr: stdout carries exactly one envelope.
    let status = std::process::Command::new("sh").arg("-c").arg(&script).stdout(std::io::stderr()).status();
    match status {
        Ok(s) if s.success() => Envelope::ok(
            "setup",
            json!({
                "ran": true,
                "user": user,
                "pcsc": pcsc,
                "next": "Group membership applies to new logins: open a new shell (on WSL, `wsl --terminate <distro>` from Windows), then run `agent-hardware stop` so the daemon restarts with it.",
            }),
        ),
        Ok(s) => Envelope::err("setup", Error::internal(format!("the setup script failed ({s})")).with_details(json!({ "script": script }))),
        Err(e) => Envelope::err("setup", Error::from_io("running sh", &e)),
    }
}

/// Windows: the machine-wide steps for agent-hardware's own parts (a com0com pair wired for
/// it, the mf camera's registration, the display driver), each run only when it is due and
/// possible, and what every backend needs.
#[cfg(windows)]
pub fn run(print_only: bool, pcsc: bool) -> Envelope {
    use agent_hardware_windows::setup;
    if pcsc {
        return Envelope::err("setup", Error::invalid("--pcsc is for Linux's pcsc-lite; Windows' smart card service needs no setup"));
    }
    let steps = setup::steps();
    let script = setup::script(&steps);
    let mut data = json!({ "ran": false, "steps": steps, "script": script, "requirements": setup::requirements() });
    let Some(script) = script else {
        return Envelope::ok("setup", data);
    };
    if print_only {
        return Envelope::ok("setup", data);
    }
    if !agent_hardware_windows::elevated() {
        data["run"] = json!("agent-hardware setup  (from an elevated PowerShell)");
        return Envelope::err(
            "setup",
            Error::new(ErrorCode::PermissionDenied, "setup changes machine-wide configuration and needs an administrator")
                .with_fix("run `agent-hardware setup` from an elevated PowerShell (add --print to review the steps and script first)")
                .with_details(data),
        );
    }
    // A file, not -Command: the steps carry whole scripts, past the command line's length limit.
    let file = std::env::temp_dir().join(format!("agent-hardware-setup-{}.ps1", std::process::id()));
    if let Err(e) = std::fs::write(&file, script.as_bytes()) {
        return Envelope::err("setup", Error::from_io("writing the setup script", &e));
    }
    // Captured, not inherited: stdout carries exactly one envelope.
    let output = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&file)
        .stdin(std::process::Stdio::null())
        .output();
    let _ = std::fs::remove_file(&file);
    match output {
        Ok(out) => {
            let log = crate::install::tail(&out.stdout, &out.stderr);
            if out.status.success() {
                Envelope::ok("setup", json!({ "ran": true, "steps": steps, "output": log, "after": setup::steps(), "requirements": setup::requirements() }))
            } else {
                data["output"] = json!(log);
                Envelope::err(
                    "setup",
                    Error::new(ErrorCode::Internal, format!("the setup script failed ({}); details.output has its last lines", out.status))
                        .unsafe_retry()
                        .with_details(data),
                )
            }
        }
        Err(e) => Envelope::err("setup", Error::from_io("running powershell.exe", &e)),
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
pub fn run(_print_only: bool, _pcsc: bool) -> Envelope {
    Envelope::err("setup", Error::new(ErrorCode::Unsupported, "setup is only needed, and only implemented, on Linux and Windows so far"))
}
