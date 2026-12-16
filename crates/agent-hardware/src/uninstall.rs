//! `agent-hardware uninstall [<name>...]`: remove the packages `install` added, and only those.
//!
//! Without names it lists what the [ledger](crate::ledger) says `install` added. With names (or
//! `all`, everything recorded) it removes those packages with the manager that installed them.
//! A requirement the ledger does not name is refused: a package the user had before, or
//! installed some other way, is theirs. Each command is built from core's templates, never read
//! from the ledger, and only for a package that is still one of the requirement's own; one
//! already gone is dropped from the ledger without a command. On Linux the low-level tool
//! removes it (dpkg, rpm, `pacman -R`), which refuses rather than take something that depends
//! on it along. A vendor's download is removed by the vendor's own uninstaller, found where its
//! installer put it.
//!
//! What `setup` changed is `teardown`'s to undo; uninstall leaves it.

use crate::install::{may_run, present, requirements, run_command};
use crate::ledger::{self, Ledger};
use agent_hardware_core::{Envelope, Error, ErrorCode, Install, Manager, DOWNLOAD};
use serde_json::{json, Value};

/// One removal: the packages of one requirement, by one manager, in one command. `manager` is
/// `None` for a download, which the vendor's uninstaller removes.
struct Removal {
    requirement: String,
    manager: Option<Manager>,
    packages: Vec<String>,
    command: Vec<String>,
}

impl Removal {
    fn manager_name(&self) -> &'static str {
        self.manager.map_or(DOWNLOAD, Manager::name)
    }
}

/// Whether a requirement's own check says it is installed.
fn in_place(name: &str) -> bool {
    requirements()
        .iter()
        .any(|r| r.name.eq_ignore_ascii_case(name) && r.installed == Some(true))
}

/// An NSIS uninstaller run in place (`_?=<dir>`, so it can be waited for) cannot delete itself;
/// once it has removed the rest, remove it, and its directory if that is then empty.
fn tidy_in_place_uninstaller(command: &[String]) {
    if !command.iter().any(|a| a.starts_with("_?=")) {
        return;
    }
    let exe = std::path::Path::new(&command[0]);
    if std::fs::remove_file(exe).is_ok() {
        if let Some(dir) = exe.parent() {
            let _ = std::fs::remove_dir(dir);
        }
    }
}

pub fn run(names: &[String], print_only: bool) -> Envelope {
    let path = ledger::path();
    let mut ledger = match Ledger::load(&path) {
        Ok(l) => l,
        Err(e) => return Envelope::err("uninstall", e),
    };
    let recorded = ledger.requirements();
    if names.is_empty() {
        return Envelope::ok(
            "uninstall",
            json!({
                "recorded": ledger.packages,
                "ledger": path,
                "hint": if recorded.is_empty() {
                    "install has recorded nothing it added, so there is nothing to uninstall"
                } else {
                    "agent-hardware uninstall <name>... removes those; `all` removes everything recorded"
                },
            }),
        );
    }

    let mut chosen: Vec<String> = Vec::new();
    for name in names {
        if name == "all" {
            chosen.extend(recorded.iter().cloned());
            continue;
        }
        match recorded.iter().find(|r| r.eq_ignore_ascii_case(name)) {
            Some(r) => chosen.push(r.clone()),
            None => {
                return Envelope::err(
                    "uninstall",
                    Error::invalid(format!("agent-hardware did not install {name:?}, so uninstall leaves it: it removes only what install recorded"))
                        .with_details(json!({ "recorded": recorded, "ledger": path })),
                )
            }
        }
    }
    let mut seen = std::collections::HashSet::new();
    chosen.retain(|r| seen.insert(r.clone()));

    // Decide every removal before anything runs.
    let current = requirements();
    let mut removals: Vec<Removal> = Vec::new();
    let mut gone: Vec<Value> = Vec::new();
    let mut kept: Vec<Value> = Vec::new();
    for name in &chosen {
        let requirement = current.iter().find(|r| r.name.eq_ignore_ascii_case(name));
        if let Some(Install::Download { url, uninstall, .. }) = requirement.map(|r| &r.install) {
            let file = Install::download_name(url);
            for p in ledger
                .packages
                .iter()
                .filter(|p| p.requirement.eq_ignore_ascii_case(name))
            {
                let entry =
                    json!({ "requirement": name, "manager": p.manager, "package": p.package });
                if p.manager != DOWNLOAD || p.package != file {
                    let mut entry = entry;
                    entry["why"] = json!("not the download this agent-hardware installs; remove it yourself if you want it gone");
                    kept.push(entry);
                } else if !in_place(name) {
                    gone.push(entry);
                } else if let Some(command) = uninstall {
                    removals.push(Removal {
                        requirement: name.clone(),
                        manager: None,
                        packages: vec![p.package.clone()],
                        command: command.clone(),
                    });
                } else {
                    let mut entry = entry;
                    entry["why"] = json!("installed, but its uninstaller is not where its installer puts it; remove it from Windows' Installed apps");
                    kept.push(entry);
                }
            }
            continue;
        }
        let own: Option<(Manager, &Vec<String>)> = requirement.and_then(|r| match &r.install {
            Install::Package {
                manager, packages, ..
            } => Manager::named(manager).map(|m| (m, packages)),
            Install::Download { .. } | Install::Setup | Install::Manual { .. } => None,
        });
        let mut by_manager: Vec<(Manager, Vec<String>)> = Vec::new();
        for p in ledger
            .packages
            .iter()
            .filter(|p| p.requirement.eq_ignore_ascii_case(name))
        {
            let manager = Manager::named(&p.manager);
            let theirs = match (own, manager) {
                (Some((m, packages)), Some(recorded)) => {
                    m == recorded && packages.contains(&p.package)
                }
                _ => false,
            };
            let Some(manager) = manager.filter(|_| theirs) else {
                kept.push(json!({
                    "requirement": name, "manager": p.manager, "package": p.package,
                    "why": "no longer one of this requirement's packages for this machine's package manager; remove it yourself if you want it gone",
                }));
                continue;
            };
            if present(manager, &p.package) == Some(false) {
                gone.push(
                    json!({ "requirement": name, "manager": p.manager, "package": p.package }),
                );
                continue;
            }
            match by_manager.iter_mut().find(|(m, _)| *m == manager) {
                Some((_, list)) => list.push(p.package.clone()),
                None => by_manager.push((manager, vec![p.package.clone()])),
            }
        }
        for (manager, packages) in by_manager {
            // winget and dism take one package a command.
            let groups: Vec<Vec<String>> = if manager.uninstall(&packages).is_some() {
                vec![packages]
            } else {
                packages.into_iter().map(|p| vec![p]).collect()
            };
            for packages in groups {
                if let Some(command) = manager.uninstall(&packages) {
                    removals.push(Removal {
                        requirement: name.clone(),
                        manager: Some(manager),
                        packages,
                        command,
                    });
                }
            }
        }
    }

    let plan: Vec<Value> = removals
        .iter()
        .map(|r| json!({ "name": r.requirement, "manager": r.manager_name(), "packages": r.packages, "command": r.command }))
        .collect();
    if print_only {
        return Envelope::ok(
            "uninstall",
            json!({ "ran": false, "plan": plan, "gone_already": gone, "kept": kept, "ledger": path }),
        );
    }
    for r in &removals {
        if let Err(e) = may_run(r.manager_name(), "removing") {
            return Envelope::err("uninstall", e.with_details(json!({ "plan": plan })));
        }
    }

    for g in &gone {
        if let (Some(m), Some(p)) = (g["manager"].as_str(), g["package"].as_str()) {
            ledger.forget_package(m, p);
        }
    }
    let mut results = Vec::new();
    let mut failed = Vec::new();
    for r in &removals {
        let (ok, result) = run_command(&r.requirement, &r.command);
        results.push(result);
        let Some(manager) = r.manager else {
            // A download is gone when its requirement's own check says so.
            if in_place(&r.requirement) {
                failed.push(r.requirement.clone());
            } else {
                tidy_in_place_uninstaller(&r.command);
                for p in &r.packages {
                    ledger.forget_package(DOWNLOAD, p);
                }
            }
            continue;
        };
        // A package the manager no longer has is gone, whatever the exit code said.
        for p in &r.packages {
            if present(manager, p).map_or(ok, |installed| !installed) {
                ledger.forget_package(manager.name(), p);
            } else if !failed.contains(&r.requirement) {
                failed.push(r.requirement.clone());
            }
        }
    }
    let ledger_error = ledger.save(&path).err().map(|e| e.message);

    let mut next = vec!["open a new shell so PATH drops what was removed, and run `agent-hardware stop` so the daemon notices".to_string()];
    if removals.iter().any(|r| r.manager == Some(Manager::AptGet)) {
        next.push("the dependencies the install pulled in stay: `sudo apt-get autoremove` removes the ones nothing needs".into());
    }
    if removals.iter().any(|r| r.manager == Some(Manager::Dnf)) {
        next.push("the dependencies the install pulled in stay: `sudo dnf autoremove` removes the ones nothing needs".into());
    }
    if removals.iter().any(|r| r.manager == Some(Manager::Dism)) {
        next.push("turning a Windows feature off takes effect after a restart".into());
    }
    if !ledger.setup.is_empty() {
        next.push("what setup changed stays; `agent-hardware teardown` undoes it".into());
    }
    let data = json!({
        "ran": !removals.is_empty(),
        "results": results,
        "gone_already": gone,
        "kept": kept,
        "ledger": path,
        "ledger_error": ledger_error,
        "next": next,
    });
    if !failed.is_empty() {
        return Envelope::err(
            "uninstall",
            Error::new(ErrorCode::InstallFailed, format!("removing {} failed; details.results has the output", failed.join(", ")))
                .with_fix("read details.results: a package something else depends on is refused, and stays recorded")
                .with_details(data),
        );
    }
    Envelope::ok("uninstall", data)
}
