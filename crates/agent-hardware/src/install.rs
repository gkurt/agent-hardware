//! `agent-hardware install [<name>...]`: install what backends and commands stand on, with the
//! OS's package manager.
//!
//! Without names it lists every requirement, whether this machine has it, and how it would be
//! installed. With names (or `all`, every missing one) it runs each package manager command in
//! turn and reports each. Software no package manager carries is either downloaded from its
//! vendor, checked against pinned hashes and its installer run unattended ([`crate::download`];
//! com0com), or, where its licence does not allow another program to install it (VB-CABLE),
//! named with where to get it. agent-hardware's own machine-wide steps are `setup`'s. Nothing
//! is installed without being named.
//!
//! Each package is checked before and after: one that was missing and then is present goes
//! into the [ledger](crate::ledger), and only those are what `uninstall` will remove. A package
//! the user had already is never recorded. A download is recorded the same way, by the
//! requirement's own check, under the manager name `download`.

use crate::ledger::{self, Ledger};
use agent_hardware_core::{Envelope, Error, ErrorCode, Install, Manager, Requirement, DOWNLOAD};
use serde_json::json;

/// The last lines of a command's output, for an envelope: enough to see why it failed.
pub fn tail(stdout: &[u8], stderr: &[u8]) -> Vec<String> {
    const LINES: usize = 30;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(stdout),
        String::from_utf8_lossy(stderr)
    );
    let lines: Vec<String> = text
        .lines()
        // winget and dism draw progress with carriage returns; keep each line's last state.
        .filter_map(|l| l.rsplit('\r').map(str::trim).find(|p| !p.is_empty()))
        .map(str::to_string)
        .collect();
    lines[lines.len().saturating_sub(LINES)..].to_vec()
}

#[cfg(target_os = "linux")]
pub fn requirements() -> Vec<Requirement> {
    agent_hardware_linux::requirements()
}

#[cfg(windows)]
pub fn requirements() -> Vec<Requirement> {
    agent_hardware_windows::setup::requirements()
}

#[cfg(target_os = "macos")]
pub fn requirements() -> Vec<Requirement> {
    agent_hardware_macos::setup::requirements()
}

#[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
pub fn requirements() -> Vec<Requirement> {
    Vec::new()
}

/// Whether package managers on this OS need the administrator, and whether we are one.
/// `doing` is `installing` or `removing`.
#[cfg(target_os = "linux")]
pub fn may_run(manager: &str, doing: &str) -> Result<(), Error> {
    let _ = manager;
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        return Ok(());
    }
    Err(Error::new(
        ErrorCode::PermissionDenied,
        format!("{doing} packages needs root"),
    )
    .with_fix("rerun it with sudo"))
}

#[cfg(windows)]
pub fn may_run(manager: &str, doing: &str) -> Result<(), Error> {
    // winget raises a UAC prompt itself for a machine-wide installer; dism cannot, and a
    // downloaded installer is run only from a directory only an administrator can write.
    if (manager == "dism" || manager == DOWNLOAD) && !agent_hardware_windows::elevated() {
        let what = match (manager == "dism", doing == "installing") {
            (true, true) => "turning on a Windows feature",
            (true, false) => "turning off a Windows feature",
            (false, true) => "running a downloaded installer",
            (false, false) => "running a vendor's uninstaller",
        };
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            format!("{what} needs an administrator"),
        )
        .with_fix("rerun it from an elevated PowerShell"));
    }
    Ok(())
}

/// Homebrew refuses to run as root, so on macOS it is the other way round.
#[cfg(target_os = "macos")]
pub fn may_run(manager: &str, doing: &str) -> Result<(), Error> {
    let _ = manager;
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } != 0 {
        return Ok(());
    }
    Err(Error::new(
        ErrorCode::PermissionDenied,
        format!("Homebrew refuses {doing} packages as root"),
    )
    .with_fix("rerun it without sudo"))
}

#[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
pub fn may_run(_manager: &str, _doing: &str) -> Result<(), Error> {
    Ok(())
}

/// Whether `package` of `manager` is installed, by the manager's own query; `None` when the
/// manager has no query anyone may run (dism) or the query could not run.
pub fn present(manager: Manager, package: &str) -> Option<bool> {
    let query = manager.query(package)?;
    let out = std::process::Command::new(&query[0])
        .args(&query[1..])
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    Some(manager.installed(out.status.success(), &String::from_utf8_lossy(&out.stdout)))
}

/// Run a command line, captured (stdout carries exactly one envelope), into a result entry.
pub fn run_command(name: &str, command: &[String]) -> (bool, serde_json::Value) {
    match std::process::Command::new(&command[0])
        .args(&command[1..])
        .stdin(std::process::Stdio::null())
        .output()
    {
        Ok(out) => {
            let ok = out.status.success();
            (
                ok,
                json!({ "name": name, "command": command, "ok": ok, "exit": out.status.code(), "output": tail(&out.stdout, &out.stderr) }),
            )
        }
        Err(e) => (
            false,
            json!({ "name": name, "command": command, "ok": false, "error": e.to_string() }),
        ),
    }
}

pub fn run(names: &[String], print_only: bool) -> Envelope {
    let all = requirements();
    if all.is_empty() {
        return Envelope::err(
            "install",
            Error::new(
                ErrorCode::Unsupported,
                "install knows no requirements on this OS yet",
            ),
        );
    }
    let ledger_path = ledger::path();
    if names.is_empty() {
        let recorded = Ledger::load(&ledger_path).map(|l| l.packages);
        return Envelope::ok(
            "install",
            json!({
                "requirements": all,
                "installed_by_agent_hardware": recorded.as_ref().ok(),
                "ledger": ledger_path,
                "hint": "agent-hardware install <name>... installs those with a package; `all` installs every missing one; `uninstall` removes what install added",
            }),
        );
    }

    let mut chosen: Vec<&Requirement> = Vec::new();
    for name in names {
        if name == "all" {
            chosen.extend(all.iter().filter(|r| {
                r.installed != Some(true)
                    && matches!(
                        r.install,
                        Install::Package { .. } | Install::Download { .. }
                    )
            }));
            continue;
        }
        match all.iter().find(|r| r.name.eq_ignore_ascii_case(name)) {
            Some(r) => chosen.push(r),
            None => {
                let valid: Vec<&str> = all.iter().map(|r| r.name).chain(["all"]).collect();
                return Envelope::err(
                    "install",
                    Error::invalid(format!("no requirement named {name:?}"))
                        .with_details(json!({ "valid": valid })),
                );
            }
        }
    }
    let mut seen = std::collections::HashSet::new();
    chosen.retain(|r| seen.insert(r.name));

    // What would happen to each, decided before anything runs.
    let mut plan = Vec::new();
    for r in &chosen {
        let (action, command) = match (&r.install, r.installed) {
            (_, Some(true)) => ("installed already", None),
            (Install::Package { command, .. }, _) => ("run", Some(command.clone())),
            (
                Install::Download {
                    installer, args, ..
                },
                _,
            ) => (
                "download, check both pinned hashes, run",
                Some(
                    std::iter::once(installer.to_string())
                        .chain(args.iter().map(|a| a.to_string()))
                        .collect(),
                ),
            ),
            (Install::Setup, _) => ("run `agent-hardware setup`", None),
            (Install::Manual { .. }, _) => ("install it by hand", None),
        };
        plan.push(json!({ "name": r.name, "action": action, "command": command, "install": r.install, "note": r.note }));
    }
    if print_only {
        return Envelope::ok(
            "install",
            json!({ "ran": false, "plan": plan, "ledger": ledger_path }),
        );
    }

    let runnable: Vec<(&Requirement, Manager, &Vec<String>, &Vec<String>)> = chosen
        .iter()
        .filter(|r| r.installed != Some(true))
        .filter_map(|r| match &r.install {
            Install::Package {
                manager,
                packages,
                command,
                ..
            } => Manager::named(manager).map(|m| (*r, m, packages, command)),
            Install::Download { .. } | Install::Setup | Install::Manual { .. } => None,
        })
        .collect();
    let downloads: Vec<&Requirement> = chosen
        .iter()
        .copied()
        .filter(|r| r.installed != Some(true) && matches!(r.install, Install::Download { .. }))
        .collect();
    let managers = runnable
        .iter()
        .map(|(_, m, _, _)| m.name())
        .chain(downloads.iter().map(|_| DOWNLOAD));
    for manager in managers {
        if let Err(e) = may_run(manager, "installing") {
            return Envelope::err("install", e.with_details(json!({ "plan": plan })));
        }
    }
    // A damaged ledger stops nothing being installed, but nothing is recorded in it either.
    let mut ledger = Ledger::load(&ledger_path);

    let mut results = Vec::new();
    let mut failed = Vec::new();
    let mut recorded = Vec::new();
    for (r, manager, packages, command) in &runnable {
        // By the manager's own query; where it has none (dism), the requirement's own check
        // stands, which said missing or this would not be runnable, and the command's success
        // says present. A query that could not run says nothing, and nothing is recorded.
        let has_query = manager.query("").is_some();
        let state = |p: &str, otherwise: bool| {
            if has_query {
                present(*manager, p)
            } else {
                Some(otherwise)
            }
        };
        let missing: Vec<&String> = packages
            .iter()
            .filter(|p| state(p, false) == Some(false))
            .collect();
        let (ok, result) = run_command(r.name, command);
        if !ok {
            failed.push(r.name);
        }
        results.push(result);
        if let Ok(ledger) = ledger.as_mut() {
            for p in missing {
                if state(p, ok) == Some(true) {
                    ledger.record_package(r.name, manager.name(), p);
                    recorded.push(
                        json!({ "requirement": r.name, "manager": manager.name(), "package": p }),
                    );
                }
            }
        }
    }
    for r in &downloads {
        let Install::Download {
            url,
            sha256,
            installer,
            installer_sha256,
            args,
            ..
        } = &r.install
        else {
            continue;
        };
        let pinned = crate::download::Pinned {
            name: r.name,
            url,
            sha256,
            installer,
            installer_sha256,
            args,
        };
        let (ok, result) = crate::download::install(&pinned);
        results.push(result);
        // The requirement's own check says whether it is there now; it said missing before.
        let present = requirements()
            .iter()
            .any(|n| n.name == r.name && n.installed == Some(true));
        if !ok || !present {
            failed.push(r.name);
        }
        if let (true, Ok(ledger)) = (present, ledger.as_mut()) {
            let file = Install::download_name(url);
            ledger.record_package(r.name, DOWNLOAD, file);
            recorded.push(json!({ "requirement": r.name, "manager": DOWNLOAD, "package": file }));
        }
    }
    let ledger_note = match &ledger {
        Ok(l) => l.save(&ledger_path).err().map(|e| e.message),
        Err(e) => Some(e.message.clone()),
    };

    let by_hand: Vec<&Requirement> = chosen
        .iter()
        .copied()
        .filter(|r| r.installed != Some(true) && matches!(r.install, Install::Manual { .. }))
        .collect();
    let by_setup: Vec<&str> = chosen
        .iter()
        .filter(|r| r.installed != Some(true) && matches!(r.install, Install::Setup))
        .map(|r| r.name)
        .collect();
    let after: Vec<Requirement> = requirements()
        .into_iter()
        .filter(|r| chosen.iter().any(|c| c.name == r.name))
        .collect();
    let data = json!({
        "ran": !runnable.is_empty() || !downloads.is_empty(),
        "results": results,
        "recorded": recorded,
        "ledger": ledger_path,
        "ledger_error": ledger_note,
        "by_hand": by_hand,
        "by_setup": by_setup,
        "after": after,
        "next": "open a new shell so PATH has new tools; then `agent-hardware setup` (elevated on Windows, sudo on Linux) and `agent-hardware stop`, so the daemon restarts and sees them",
    });
    if !failed.is_empty() {
        return Envelope::err(
            "install",
            Error::new(
                ErrorCode::InstallFailed,
                format!(
                    "installing {} failed; details.results has the output",
                    failed.join(", ")
                ),
            )
            .with_details(data),
        );
    }
    if !by_hand.is_empty() {
        let names: Vec<&str> = by_hand.iter().map(|r| r.name).collect();
        return Envelope::err(
            "install",
            Error::new(
                ErrorCode::Unsupported,
                format!(
                    "{} has no package to install; details.by_hand says where it comes from",
                    names.join(", ")
                ),
            )
            .with_fix(
                "install it from the url in details.by_hand, then rerun `agent-hardware setup`",
            )
            .with_details(data),
        );
    }
    Envelope::ok("install", data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_keeps_the_last_state_of_progress_lines() {
        let out = b"Downloading\r  10%\r 100%\nInstalled\n\n";
        assert_eq!(
            tail(out, b"warning\n"),
            vec!["100%", "Installed", "warning"]
        );
    }

    #[test]
    fn tail_keeps_only_the_last_lines() {
        let out: String = (0..100).map(|i| format!("line {i}\n")).collect();
        let lines = tail(out.as_bytes(), b"");
        assert_eq!(lines.len(), 30);
        assert_eq!(lines[29], "line 99");
    }
}
