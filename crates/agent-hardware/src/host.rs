//! Host settings in the daemon: which OS implementation changes them, and the record that
//! lets the next daemon put them back if this one dies (docs/DESIGN.md, "Host settings").
//!
//! The record is a file per session in the state directory, not the runtime directory: the
//! settings it is about outlive a logout and a reboot (WirePlumber and Windows both keep the
//! default devices on disk), so the record must too. It names the daemon by pid and start
//! time, as the camera registrations do, so a live daemon's record is never taken for an
//! orphan.

use crate::paths;
use agent_hardware_core::{
    plan_layout_restore, plan_restore, AudioDefaultChange, DisplayChange, HostSettings, Restore,
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;

/// This OS's host settings, if it has any yet.
pub fn settings() -> Option<Arc<dyn HostSettings>> {
    #[cfg(target_os = "linux")]
    {
        Some(Arc::from(agent_hardware_linux::host_settings()))
    }
    #[cfg(windows)]
    {
        Some(Arc::from(agent_hardware_windows::host_settings()))
    }
    #[cfg(target_os = "macos")]
    {
        Some(Arc::from(agent_hardware_macos::host_settings()))
    }
    #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
    {
        None
    }
}

/// What a daemon changed and has not put back yet.
#[derive(Debug, Serialize, Deserialize)]
struct Record {
    pid: u32,
    started: String,
    session: String,
    audio_defaults: Vec<AudioDefaultChange>,
    /// Where placing displays put the user's, and where they were.
    #[serde(default)]
    display_layouts: Vec<DisplayChange>,
}

fn record_path(session: &str) -> PathBuf {
    paths::state_dir().join(format!("host-{session}.json"))
}

/// Write the session's record, or remove it when nothing is left to put back. Written to a
/// temporary file and renamed over the old one, so a crash mid-write leaves the old record
/// whole rather than half a new one.
pub fn save(session: &str, changes: &[AudioDefaultChange], layouts: &[DisplayChange]) {
    let path = record_path(session);
    if changes.is_empty() && layouts.is_empty() {
        let _ = std::fs::remove_file(&path);
        return;
    }
    let Some(started) = started(std::process::id()) else {
        eprintln!(
            "cannot read this process's start time; host settings are not recorded for a crash"
        );
        return;
    };
    let record = Record {
        pid: std::process::id(),
        started,
        session: session.to_string(),
        audio_defaults: changes.to_vec(),
        display_layouts: layouts.to_vec(),
    };
    let result = (|| -> std::io::Result<()> {
        paths::private_dir(&paths::state_dir(), true)?;
        let tmp = path.with_extension("json.tmp");
        let mut file = paths::private_file()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp)?;
        std::io::Write::write_all(
            &mut file,
            &serde_json::to_vec_pretty(&record).unwrap_or_default(),
        )?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, &path)
    })();
    if let Err(e) = result {
        eprintln!("recording host settings in {}: {e}", path.display());
    }
}

/// Put back what daemons that are gone changed, and forget their records. Run at daemon
/// start, before any request. Returns what was done, for the log.
pub fn recover(settings: &dyn HostSettings) -> Vec<String> {
    let mut done = Vec::new();
    let Ok(dir) = std::fs::read_dir(paths::state_dir()) else {
        return done;
    };
    for entry in dir.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if !(name.starts_with("host-") && name.ends_with(".json")) {
            continue;
        }
        let record: Record = match std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
        {
            Some(r) => r,
            None => {
                done.push(format!("{name}: unreadable, removed"));
                let _ = std::fs::remove_file(&path);
                continue;
            }
        };
        if record.pid != std::process::id() && alive(record.pid, &record.started) {
            continue;
        }
        for change in record.audio_defaults.iter().rev() {
            let current = settings
                .default_endpoint(change.direction, change.role)
                .ok()
                .flatten();
            let what = format!(
                "session {}'s default {} {}",
                record.session,
                change.direction.name(),
                change.role.name()
            );
            match plan_restore(change, current.as_deref(), &record.audio_defaults, |e| {
                settings.exists(change.direction, e)
            }) {
                Restore::Put(to) => {
                    match settings.set_default_endpoint(change.direction, change.role, &to) {
                        Ok(()) => done.push(format!("{what}: back to {to}")),
                        Err(e) => {
                            done.push(format!("{what}: putting back {to} failed: {}", e.message))
                        }
                    }
                }
                Restore::Leave(reason) => done.push(format!("{what}: {reason}")),
            }
        }
        // The dead daemon's displays went with it; the user's go back where they were.
        for change in record.display_layouts.iter().rev() {
            let what = format!("session {}'s display {}", record.session, change.display);
            let displays = match settings.displays(&[]) {
                Ok(d) => d,
                Err(e) => {
                    done.push(format!(
                        "{what}: reading the displays failed: {}",
                        e.message
                    ));
                    continue;
                }
            };
            match plan_layout_restore(change, &displays, &settings.display_status()) {
                Restore::Put(arrangement) => match settings.arrange(&arrangement) {
                    Ok(()) => done.push(format!(
                        "{what}: the other displays are back where they were"
                    )),
                    Err(e) => done.push(format!(
                        "{what}: putting the displays back failed: {}",
                        e.message
                    )),
                },
                Restore::Leave(reason) if reason.is_empty() => {}
                Restore::Leave(reason) => done.push(format!("{what}: {reason}")),
            }
        }
        let _ = std::fs::remove_file(&path);
    }
    done
}

/// A process's start time, as a token that tells it from a later process with its pid: on
/// Linux the boot's id and the start time in clock ticks since boot (proc(5), `stat` field
/// 22), on Windows the creation time, on macOS the start time in microseconds.
fn started(pid: u32) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // The command name (field 2) is in parentheses and may hold spaces; fields count on
        // from the last ')', which is followed by field 3.
        let ticks = stat
            .rsplit_once(')')?
            .1
            .split_whitespace()
            .nth(22 - 3)?
            .to_string();
        let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
        Some(format!("{}:{ticks}", boot.trim()))
    }
    #[cfg(windows)]
    {
        agent_hardware_windows::process_started(pid).map(|t| t.to_string())
    }
    #[cfg(target_os = "macos")]
    {
        agent_hardware_macos::process_started(pid)
    }
    #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
    {
        let _ = pid;
        None
    }
}

fn alive(pid: u32, token: &str) -> bool {
    started(pid).as_deref() == Some(token)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(any(target_os = "linux", windows, target_os = "macos"))]
    fn this_process_is_alive_and_a_changed_token_is_not() {
        let me = std::process::id();
        let token = started(me).expect("own start time");
        assert!(alive(me, &token));
        assert!(!alive(me, &format!("{token}0")));
    }
}
