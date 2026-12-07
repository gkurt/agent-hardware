//! `agent-hardware setup`: the one step that needs root. Everything after it runs as the user.

use agent_hardware_core::{Envelope, Error, ErrorCode};
#[cfg(target_os = "linux")]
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

#[cfg(not(target_os = "linux"))]
pub fn run(_print_only: bool, _pcsc: bool) -> Envelope {
    Envelope::err("setup", Error::new(ErrorCode::Unsupported, "setup is only needed, and only implemented, on Linux so far"))
}
