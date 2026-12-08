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
        let mut data = json!({ "ran": false, "user": user, "pcsc": pcsc, "script": script });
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
    let status = std::process::Command::new("sh").arg("-c").arg(&script).status();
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

/// Windows: report what each backend needs, and add a com0com pair wired for agent-hardware
/// when com0com is installed and has none.
#[cfg(windows)]
pub fn run(print_only: bool, pcsc: bool) -> Envelope {
    use agent_hardware_windows::setup;
    if pcsc {
        return Envelope::err("setup", Error::invalid("--pcsc is for Linux's pcsc-lite; Windows' smart card service needs no setup"));
    }
    let requirements = setup::requirements();
    let Some(script) = setup::script() else {
        return Envelope::ok("setup", json!({ "ran": false, "script": null, "requirements": requirements }));
    };
    let elevated = agent_hardware_windows::elevated();
    let mut data = json!({ "ran": false, "script": script, "requirements": requirements });
    if print_only {
        return Envelope::ok("setup", data);
    }
    if !elevated {
        data["run"] = json!("agent-hardware setup  (from an elevated PowerShell)");
        return Envelope::err(
            "setup",
            Error::new(ErrorCode::PermissionDenied, "adding a com0com port pair needs an administrator")
                .with_fix("run `agent-hardware setup` from an elevated PowerShell (add --print to review the script first)")
                .with_details(data),
        );
    }
    let status = std::process::Command::new("powershell.exe").args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &script]).status();
    match status {
        Ok(s) if s.success() => {
            data["ran"] = json!(true);
            data["requirements"] = setup::requirements();
            Envelope::ok("setup", data)
        }
        Ok(s) => Envelope::err("setup", Error::internal(format!("the setup script failed ({s})")).with_details(data)),
        Err(e) => Envelope::err("setup", Error::from_io("running powershell.exe", &e)),
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
pub fn run(_print_only: bool, _pcsc: bool) -> Envelope {
    Envelope::err("setup", Error::new(ErrorCode::Unsupported, "setup is only needed, and only implemented, on Linux and Windows so far"))
}
