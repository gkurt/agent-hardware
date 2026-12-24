//! `agent-hardware setup`: the one step that needs root (Windows: an administrator).
//! Everything after it runs as the user. `agent-hardware teardown` undoes it.
//!
//! Setup records what it changed in the [ledger](crate::ledger); teardown removes what it
//! finds of agent-hardware's own (files, a group, registrations, a driver, all by their
//! names), and uses the record where a name is not enough: which com0com pairs setup added.
//! Neither touches what `install` added, nor test signing.

#[cfg(any(target_os = "linux", windows))]
use crate::ledger::{self, Ledger};
use agent_hardware_core::{Envelope, Error, ErrorCode};
#[cfg(any(target_os = "linux", windows, target_os = "macos"))]
use serde_json::json;

/// Record a finished setup step, or clear setup's records, in the ledger; the error's message
/// when the ledger could not be read or written, which the envelope reports without failing.
#[cfg(any(target_os = "linux", windows))]
fn update_ledger(change: impl FnOnce(&mut Ledger)) -> Option<String> {
    let path = ledger::path();
    let result = Ledger::load(&path).and_then(|mut l| {
        change(&mut l);
        l.save(&path)
    });
    result.err().map(|e| e.message)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn root() -> bool {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() == 0 }
}

#[cfg(target_os = "linux")]
pub fn run(print_only: bool, pcsc: bool) -> Envelope {
    let root = root();
    let user = std::env::var("SUDO_USER")
        .ok()
        .or_else(|| (!root).then(|| std::env::var("USER").ok()).flatten());
    let script = agent_hardware_linux::setup_script(user.as_deref(), pcsc);
    // A kernel that cannot load modules keeps only what is built into it: setup can grant
    // access to a module it has, but cannot add one it lacks.
    let out_of_reach = agent_hardware_linux::modules_out_of_reach();
    let unavailable = (!out_of_reach.is_empty()).then(|| {
        format!(
            "this kernel cannot load modules and has no {} built in",
            out_of_reach.join(" or ")
        )
    });
    if out_of_reach.len() == 2 && !print_only {
        // Nothing setup grants would make a device: refuse before changing anything.
        return Envelope::err(
            "setup",
            Error::new(
                ErrorCode::BackendUnavailable,
                format!(
                    "{}, so setup cannot enable --via usb or --via uinput",
                    unavailable.unwrap_or_default()
                ),
            )
            .with_fix(agent_hardware_linux::NO_MODULES_FIX)
            .with_details(json!({ "ran": false, "missing": out_of_reach })),
        );
    }
    if print_only || !root {
        let mut data = json!({ "ran": false, "user": user, "pcsc": pcsc, "script": script, "requirements": agent_hardware_linux::requirements(), "unavailable": unavailable });
        if !root && !print_only {
            let run = if pcsc {
                "sudo agent-hardware setup --pcsc"
            } else {
                "sudo agent-hardware setup"
            };
            data["run"] = json!(run);
            return Envelope::err(
                "setup",
                Error::new(
                    ErrorCode::PermissionDenied,
                    "setup changes system configuration and must run as root",
                )
                .with_fix(format!("{run}  (add --print to review the script first)"))
                .with_details(data),
            );
        }
        return Envelope::ok("setup", data);
    }
    // The script's own output goes to stderr: stdout carries exactly one envelope.
    let status = std::process::Command::new("sh")
        .arg("-c")
        .arg(&script)
        .stdout(std::io::stderr())
        .status();
    match status {
        Ok(s) if s.success() => {
            let ledger_error =
                update_ledger(|l| l.record_setup("linux", json!({ "user": user, "pcsc": pcsc })));
            Envelope::ok(
                "setup",
                json!({
                    "ran": true,
                    "user": user,
                    "pcsc": pcsc,
                    "ledger": ledger::path(),
                    "ledger_error": ledger_error,
                    "unavailable": unavailable,
                    "next": "Group membership applies to new logins: open a new shell (on WSL, `wsl --terminate <distro>` from Windows), then run `agent-hardware stop` so the daemon restarts with it.",
                }),
            )
        }
        Ok(s) => Envelope::err(
            "setup",
            Error::internal(format!("the setup script failed ({s})"))
                .with_details(json!({ "script": script })),
        ),
        Err(e) => Envelope::err("setup", Error::from_io("running sh", &e)),
    }
}

/// Linux: remove the udev rules, the modules list, the polkit rule, the group and libccid's
/// entry for agent-hardware's reader.
#[cfg(target_os = "linux")]
pub fn teardown(print_only: bool) -> Envelope {
    let found = agent_hardware_linux::teardown_found();
    let script = agent_hardware_linux::teardown_script();
    let root = root();
    if print_only || !root || found.is_empty() {
        let mut data = json!({ "ran": false, "found": found, "script": script });
        if found.is_empty() {
            data["note"] = json!("setup left nothing here");
            if root && !print_only {
                data["ledger_error"] = json!(update_ledger(|l| l.setup.clear()));
            }
        } else if !root && !print_only {
            data["run"] = json!("sudo agent-hardware teardown");
            return Envelope::err(
                "teardown",
                Error::new(
                    ErrorCode::PermissionDenied,
                    "teardown changes system configuration and must run as root",
                )
                .with_fix("sudo agent-hardware teardown  (add --print to review the script first)")
                .with_details(data),
            );
        }
        return Envelope::ok("teardown", data);
    }
    let status = std::process::Command::new("sh")
        .arg("-c")
        .arg(&script)
        .stdout(std::io::stderr())
        .status();
    match status {
        Ok(s) if s.success() => {
            let ledger_error = update_ledger(|l| l.setup.clear());
            Envelope::ok(
                "teardown",
                json!({
                    "ran": true,
                    "removed": found,
                    "left": agent_hardware_linux::teardown_found(),
                    "ledger_error": ledger_error,
                    "next": "uinput and vhci-hcd stay loaded until the next boot; a shell opened while in the group keeps its access until it ends. Packages install added stay: `agent-hardware uninstall` lists them.",
                }),
            )
        }
        Ok(s) => Envelope::err(
            "teardown",
            Error::internal(format!(
                "the teardown script failed ({s}); its output went to stderr"
            ))
            .unsafe_retry()
            .with_details(
                json!({ "script": script, "left": agent_hardware_linux::teardown_found() }),
            ),
        ),
        Err(e) => Envelope::err("teardown", Error::from_io("running sh", &e)),
    }
}

/// Run a PowerShell script elevated steps make, captured: its exit status and last lines.
#[cfg(windows)]
fn powershell(script: &str, what: &str) -> Result<(bool, Vec<String>), Error> {
    // A file, not -Command: the steps carry whole scripts, past the command line's length limit.
    let file =
        std::env::temp_dir().join(format!("agent-hardware-{what}-{}.ps1", std::process::id()));
    std::fs::write(&file, script.as_bytes())
        .map_err(|e| Error::from_io(&format!("writing the {what} script"), &e))?;
    // Windows PowerShell 5.1 by its own path: this runs elevated, and a powershell.exe found on
    // PATH could be anyone's. Without the parent's PSModulePath: a PowerShell 7 parent's lists
    // 7's modules first, and 5.1 then loads 7's Microsoft.PowerShell.Utility, which leaves
    // cmdlets such as Get-FileHash missing (seen on a real elevated run); without the
    // variable, 5.1 builds its own default.
    let system = std::env::var_os("SystemRoot")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| r"C:\Windows".into());
    // Captured, not inherited: stdout carries exactly one envelope.
    let output =
        std::process::Command::new(system.join(r"System32\WindowsPowerShell\v1.0\powershell.exe"))
            .env_remove("PSModulePath")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
            ])
            .arg(&file)
            .stdin(std::process::Stdio::null())
            .output();
    let _ = std::fs::remove_file(&file);
    let out = output.map_err(|e| Error::from_io("running powershell.exe", &e))?;
    Ok((
        out.status.success(),
        crate::install::tail(&out.stdout, &out.stderr),
    ))
}

#[cfg(windows)]
fn not_elevated(command: &str, data: serde_json::Value) -> Envelope {
    Envelope::err(
        command,
        Error::new(ErrorCode::PermissionDenied, format!("{command} changes machine-wide configuration and needs an administrator"))
            .with_fix(format!("run `agent-hardware {command}` from an elevated PowerShell (add --print to review the steps and script first)"))
            .with_details(data),
    )
}

/// The com0com pairs the ledger says setup added, if it says.
#[cfg(windows)]
fn recorded_pairs(ledger: &Ledger) -> Option<Vec<u32>> {
    let pairs = ledger
        .setup_record("com0com-pair")?
        .detail
        .get("pairs")?
        .as_array()?;
    Some(
        pairs
            .iter()
            .filter_map(|n| n.as_u64().and_then(|n| u32::try_from(n).ok()))
            .collect(),
    )
}

/// Whether a requirement setup provides is in place now.
#[cfg(windows)]
fn in_place(name: &str) -> bool {
    agent_hardware_windows::setup::requirements()
        .iter()
        .any(|r| r.name == name && r.installed == Some(true))
}

/// Windows: the machine-wide steps for agent-hardware's own parts (a com0com pair wired for
/// it, the mf camera's registration, the display driver), each run only when it is due and
/// possible, and what every backend needs.
#[cfg(windows)]
pub fn run(print_only: bool, pcsc: bool) -> Envelope {
    use agent_hardware_windows::setup;
    if pcsc {
        return Envelope::err(
            "setup",
            Error::invalid(
                "--pcsc is for Linux's pcsc-lite; Windows' smart card service needs no setup",
            ),
        );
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
        return not_elevated("setup", data);
    }
    let pairs_before = setup::wired_pairs();
    let result = powershell(&script, "setup");
    // What the steps that ran left in place, whether or not the script got to its end.
    let ledger_error = update_ledger(|l| {
        for step in steps.iter().filter(|s| s.run) {
            match step.name {
                "com0com-pair" => {
                    let added: Vec<u32> = setup::wired_pairs()
                        .into_iter()
                        .filter(|n| !pairs_before.contains(n))
                        .collect();
                    if !added.is_empty() {
                        let mut pairs = recorded_pairs(l).unwrap_or_default();
                        pairs.extend(added);
                        l.record_setup("com0com-pair", json!({ "pairs": pairs }));
                    }
                }
                name => {
                    if in_place(name) {
                        l.record_setup(name, serde_json::Value::Null);
                    }
                }
            }
        }
    });
    data["ledger"] = json!(ledger::path());
    data["ledger_error"] = json!(ledger_error);
    match result {
        Ok((true, log)) => Envelope::ok(
            "setup",
            json!({ "ran": true, "steps": steps, "output": log, "after": setup::steps(), "requirements": setup::requirements(), "ledger": ledger::path(), "ledger_error": ledger_error }),
        ),
        Ok((false, log)) => {
            data["output"] = json!(log);
            Envelope::err(
                "setup",
                Error::new(
                    ErrorCode::Internal,
                    "the setup script failed; details.output has its last lines",
                )
                .unsafe_retry()
                .with_details(data),
            )
        }
        Err(e) => Envelope::err("setup", e),
    }
}

/// Windows: setup's steps backwards: remove the com0com pairs it added, unregister the mf
/// camera, and remove the display driver and its test certificate.
#[cfg(windows)]
pub fn teardown(print_only: bool) -> Envelope {
    use agent_hardware_windows::setup;
    let path = ledger::path();
    let (ledger, ledger_error) = match Ledger::load(&path) {
        Ok(l) => (l, None),
        Err(e) => (Ledger::default(), Some(e.message)),
    };
    let pairs = recorded_pairs(&ledger);
    let steps = setup::teardown_steps(
        pairs.as_deref(),
        ledger.setup_record("idd-driver").is_some(),
    );
    let script = setup::script(&steps);
    let mut data = json!({ "ran": false, "steps": steps, "script": script, "ledger": path, "ledger_error": ledger_error });
    let Some(script) = script else {
        data["note"] = json!("setup left nothing here");
        if !print_only
            && ledger_error.is_none()
            && !ledger.setup.is_empty()
            && agent_hardware_windows::elevated()
        {
            data["ledger_error"] = json!(update_ledger(|l| l.setup.clear()));
        }
        return Envelope::ok("teardown", data);
    };
    if print_only {
        return Envelope::ok("teardown", data);
    }
    if !agent_hardware_windows::elevated() {
        data["run"] = json!("agent-hardware teardown  (from an elevated PowerShell)");
        return not_elevated("teardown", data);
    }
    let result = powershell(&script, "teardown");
    // Forget what is gone now, whether or not the script got to its end.
    let wired = setup::wired_pairs();
    let ledger_error = update_ledger(|l| {
        if let Some(pairs) = recorded_pairs(l) {
            let left: Vec<u32> = pairs.into_iter().filter(|n| wired.contains(n)).collect();
            if left.is_empty() {
                l.setup.retain(|s| s.step != "com0com-pair");
            } else {
                l.record_setup("com0com-pair", json!({ "pairs": left }));
            }
        }
        for name in ["mf-camera", "idd-driver", "broker"] {
            if !in_place(name) {
                l.setup.retain(|s| s.step != name);
            }
        }
    });
    let mut next =
        vec!["packages install added stay: `agent-hardware uninstall` lists them".to_string()];
    if setup::test_signing() {
        next.push("test signing is still on, and agent-hardware does not need it; turning it off is yours to decide: `bcdedit /set testsigning off` (elevated), then a restart".into());
    }
    match result {
        Ok((true, log)) => Envelope::ok(
            "teardown",
            json!({ "ran": true, "steps": steps, "output": log, "after": setup::teardown_steps(None, false), "ledger": path, "ledger_error": ledger_error, "next": next }),
        ),
        Ok((false, log)) => {
            data["output"] = json!(log);
            data["after"] = json!(setup::teardown_steps(None, false));
            Envelope::err(
                "teardown",
                Error::new(ErrorCode::Internal, "the teardown script failed; details.output has its last lines, details.after what is left").unsafe_retry().with_details(data),
            )
        }
        Err(e) => Envelope::err("teardown", e),
    }
}

/// macOS: install the audio plug-in into coreaudiod and the smart card reader driver into
/// the reader service. They are written out of this binary into a directory only root can
/// read, and the script installs them from there.
#[cfg(target_os = "macos")]
pub fn run(print_only: bool, pcsc: bool) -> Envelope {
    use agent_hardware_macos::setup;
    if pcsc {
        return Envelope::err(
            "setup",
            Error::new(
                ErrorCode::Unsupported,
                "--pcsc is Linux's: on macOS setup always installs the smart card reader driver",
            ),
        );
    }
    let root = root();
    if print_only || !root {
        let script = setup::setup_script("<a directory setup writes the drivers to>");
        let mut data =
            json!({ "ran": false, "script": script, "requirements": setup::requirements() });
        if let Some(app) = agent_hardware_macos::sysext::app_bundle() {
            use agent_hardware_macos::sysext::{embedded, Extension};
            for which in Extension::ALL {
                if let Some(id) = embedded(which) {
                    data[envelope_key(which)] = json!(format!(
                        "then copies {} to {} and, from that copy, asks macOS to activate {id} as the user who ran sudo",
                        app.display(),
                        agent_hardware_macos::sysext::APPLICATIONS
                    ));
                }
            }
        }
        if !root && !print_only {
            data["run"] = json!("sudo agent-hardware setup");
            return Envelope::err(
                "setup",
                Error::new(ErrorCode::PermissionDenied, "setup installs a sound driver and a smart card reader driver, and must run as root")
                    .with_fix("sudo agent-hardware setup  (add --print to review the script first)")
                    .with_details(data),
            );
        }
        return Envelope::ok("setup", data);
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let staged = std::path::Path::new("/private/var/tmp").join(format!(
        "agent-hardware-setup-{}-{nanos}",
        std::process::id()
    ));
    let made = {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&staged)
            .and_then(|()| setup::stage(&staged))
    };
    if let Err(e) = made {
        let _ = std::fs::remove_dir_all(&staged);
        return Envelope::err("setup", Error::from_io("writing out the drivers", &e));
    }
    let script = setup::setup_script(&staged.to_string_lossy());
    // The script's own output goes to stderr: stdout carries exactly one envelope.
    let status = std::process::Command::new("sh")
        .arg("-c")
        .arg(&script)
        .stdout(std::io::stderr())
        .status();
    let _ = std::fs::remove_dir_all(&staged);
    match status {
        Ok(s) if s.success() => {
            let extensions = system_extensions("activate");
            let (camera, network, ethernet) = (
                &extensions["camera_extension"],
                &extensions["network_extension"],
                &extensions["ethernet_driver"],
            );
            let card_readers = setup::wait_for_readers(std::time::Duration::from_secs(20));
            let mut next = "coreaudiod loads the audio driver within a few seconds; `agent-hardware status` then shows `hal` available. A daemon already running picks the drivers up without a restart.".to_string();
            if !card_readers {
                next.push_str(" macOS's smart card reader service has not loaded agent-hardware's readers, so `plug smartcard` fails for now: restart the Mac if it still does in a minute.");
            }
            if camera["outcome"] == "needs_approval" {
                next.push_str(" Allow agent-hardware's camera extension in System Settings > General > Login Items & Extensions; its cameras appear then.");
            } else if camera["cameras"] == false {
                next.push_str(" macOS activated the camera extension but has not started it: restart the Mac, or run setup from a newer build (packaging/macos/build-app.sh), and its cameras appear.");
            }
            if network["outcome"] == "needs_approval" {
                next.push_str(" Allow agent-hardware's network extension in System Settings > General > Login Items & Extensions > Network Extensions; `--via tunnel` is available then.");
            }
            if network["extension"].is_string() {
                next.push_str(" The first `plug network --via tunnel` asks once to add agent-hardware's VPN configuration: allow it.");
            }
            if ethernet["outcome"] == "needs_approval" {
                next.push_str(" Allow agent-hardware's Ethernet driver in System Settings > General > Login Items & Extensions > Driver Extensions; `--via dext` is available then.");
            }
            let mut data = json!({ "ran": true, "installed": setup::teardown_found(), "card_readers_listening": card_readers, "next": next });
            for (key, value) in extensions {
                data[key] = value;
            }
            Envelope::ok("setup", data)
        }
        Ok(s) => Envelope::err(
            "setup",
            Error::internal(format!(
                "the setup script failed ({s}); its output went to stderr"
            ))
            .with_details(json!({ "script": script })),
        ),
        Err(e) => Envelope::err("setup", Error::from_io("running sh", &e)),
    }
}

/// The envelope's key for what happened to the extension `which`.
#[cfg(target_os = "macos")]
fn envelope_key(which: agent_hardware_macos::sysext::Extension) -> &'static str {
    use agent_hardware_macos::sysext::Extension;
    match which {
        Extension::Camera => "camera_extension",
        Extension::Tunnel => "network_extension",
        Extension::Ethernet => "ethernet_driver",
    }
}

/// macOS: activate or deactivate the system extensions this app bundle carries (the camera's,
/// the network's and the Ethernet driver), as the user who ran sudo (agent_hardware_macos::sysext
/// says why). macOS activates them only from /Applications, so activating first copies the app
/// there, wherever it was built or unpacked; deactivating asks from that copy and then removes
/// it, once each extension has gone. What happened to each, for the envelope, by
/// [`envelope_key`].
#[cfg(target_os = "macos")]
fn system_extensions(action: &str) -> serde_json::Map<String, serde_json::Value> {
    use agent_hardware_macos::sysext::{self, Extension};
    use std::path::Path;
    let missing = |which: Extension| {
        match which {
        Extension::Camera => "this AgentHardware.app was built without the camera extension",
        Extension::Tunnel => "this AgentHardware.app was built without the network extension: packaging/macos/build-app.sh adds it with --tunnel-profile, a provisioning profile granting Network Extensions for the app's id + \".tunnel\"",
        Extension::Ethernet => "this AgentHardware.app was built without the Ethernet driver: packaging/macos/build-app.sh adds it with --ethernet-profile, a provisioning profile granting DriverKit networking for the app's id + \".ethernet\"",
    }
    };
    let all = |value: serde_json::Value| {
        Extension::ALL
            .into_iter()
            .map(|e| (envelope_key(e).to_string(), value.clone()))
            .collect()
    };
    let Some(bundle) = sysext::app_bundle().filter(|_| {
        Extension::ALL
            .into_iter()
            .any(|e| sysext::embedded(e).is_some())
    }) else {
        return all(json!({
            "outcome": "not_in_this_build",
            "message": "this agent-hardware is not in AgentHardware.app, which carries the camera and network extensions: cameras and `--via tunnel` need packaging/macos/build-app.sh's signed app",
        }));
    };
    let Some(user) = std::env::var("SUDO_USER").ok().filter(|u| u != "root") else {
        return all(
            json!({ "outcome": "skipped", "message": "run setup with sudo from the logged-in user: macOS activates the extensions for that user's app" }),
        );
    };
    let applications = Path::new(sysext::APPLICATIONS);
    if action == "activate" {
        let installed = match sysext::install_app(&bundle, applications) {
            Ok(i) => i,
            Err(e) => return all(json!({ "outcome": "failed", "message": e })),
        };
        let each = |which: Extension| {
            let Some(id) = sysext::embedded(which) else {
                return json!({ "outcome": "not_in_this_build", "message": missing(which) });
            };
            let outcome = sysext::run_as(&installed.executable(), &user, action, which);
            let activated = outcome == sysext::Outcome::Activated;
            let mut v = serde_json::to_value(outcome).unwrap_or_default();
            v["extension"] = json!(id);
            v["app"] = json!(installed.app);
            v["copied_from"] = json!(installed.copied.then_some(&bundle));
            if activated && which == Extension::Camera {
                // Activated is not started: replacing an earlier version, macOS stops the old
                // extension and launchd can refuse the new one while the old one's job is still
                // going ("Submit job failed ... 37: Operation already in progress", seen on macOS
                // 27), leaving it enabled with no cameras until a restart. So look for them. (The
                // network extension runs only while a tunnel does, so there is nothing to see;
                // the Ethernet driver's `status` says whether it runs.)
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
                let found = loop {
                    if agent_hardware_macos::cmio::probe()
                        .is_ok_and(|p| p.slots.iter().any(|s| s.sink))
                    {
                        break true;
                    }
                    if std::time::Instant::now() >= deadline {
                        break false;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(500));
                };
                v["cameras"] = json!(found);
                if !found {
                    v["message"] = json!(
                        "macOS activated the extension but has not started it (it can fail to when replacing an earlier version): restart the Mac, or run setup from a newer build of AgentHardware.app (an upgrade of an extension that is not running starts it)"
                    );
                }
            }
            v
        };
        return Extension::ALL
            .into_iter()
            .map(|e| (envelope_key(e).to_string(), each(e)))
            .collect();
    }
    let name = bundle
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let app_id = sysext::app_id().unwrap_or_default();
    let mut copy = None;
    let mut failed = false;
    let mut each = |which: Extension| {
        // The installed copy's extensions, asked about from that copy, since it can be another
        // build; else this build's, from here.
        let (installed, id) = match sysext::installed_app(applications, &name, which, &app_id) {
            Some((installed, id)) => (Some(installed), id),
            None => match sysext::embedded(which) {
                Some(id) => (None, id),
                None => return json!({ "outcome": "not_in_this_build", "message": missing(which) }),
            },
        };
        let exe = installed.as_ref().map_or_else(
            || bundle.join("Contents/MacOS/agent-hardware"),
            |i| i.executable(),
        );
        let outcome = sysext::run_as(&exe, &user, action, which);
        failed |= matches!(outcome, sysext::Outcome::Failed(_));
        copy = copy.take().or(installed);
        let mut v = serde_json::to_value(outcome).unwrap_or_default();
        v["extension"] = json!(id);
        v
    };
    let mut done: serde_json::Map<String, serde_json::Value> = Extension::ALL
        .into_iter()
        .map(|e| (envelope_key(e).to_string(), each(e)))
        .collect();
    // The copy goes once macOS has let go of its extensions; kept, a failed deactivation can be
    // retried from it.
    if let Some(i) = copy.filter(|_| !failed) {
        let removed = match std::fs::remove_dir_all(&i.app) {
            Ok(()) => json!(i.app),
            Err(e) => json!(format!("{} stays: {e}", i.app.display())),
        };
        done.insert("removed_app".into(), removed);
    }
    done
}

/// What macOS kept of the Ethernet adapters that are gone (their network services and
/// interface records), forgotten after the driver is deactivated, or with `apply` false, only
/// named. A failure is reported, not fatal: the rest of teardown has run.
#[cfg(target_os = "macos")]
fn ethernet_services(apply: bool) -> serde_json::Value {
    agent_hardware_macos::netprefs::forget_ethernet(apply)
        .unwrap_or_else(|e| json!({ "failed": e }))
}

/// macOS: remove the audio plug-in and the reader driver, and restart their services without
/// them; deactivate the camera and network extensions and the Ethernet driver, and forget the
/// network services of the Ethernet adapters.
#[cfg(target_os = "macos")]
pub fn teardown(print_only: bool) -> Envelope {
    use agent_hardware_macos::setup;
    let found = setup::teardown_found();
    let script = setup::teardown_script();
    let root = root();
    if print_only || !root || found.is_empty() {
        let mut data = json!({ "ran": false, "found": found, "script": script });
        if root && !print_only && agent_hardware_macos::sysext::app_bundle().is_some() {
            for (key, value) in system_extensions("deactivate") {
                data[key] = value;
            }
        }
        data["ethernet_services"] = ethernet_services(root && !print_only);
        if found.is_empty() {
            data["note"] = json!("setup left nothing here");
        } else if !root && !print_only {
            data["run"] = json!("sudo agent-hardware teardown");
            return Envelope::err(
                "teardown",
                Error::new(ErrorCode::PermissionDenied, "teardown removes a sound driver and a smart card reader driver, and must run as root")
                    .with_fix("sudo agent-hardware teardown  (add --print to review the script first)")
                    .with_details(data),
            );
        }
        return Envelope::ok("teardown", data);
    }
    let status = std::process::Command::new("sh")
        .arg("-c")
        .arg(&script)
        .stdout(std::io::stderr())
        .status();
    match status {
        Ok(s) if s.success() => {
            let mut data = json!({
                "ran": true,
                "removed": found,
                "left": setup::teardown_found(),
                "next": "Packages install added stay: `agent-hardware uninstall` lists them.",
            });
            // Each extension's outcome, or null outside an app bundle, which carries none.
            for which in agent_hardware_macos::sysext::Extension::ALL {
                data[envelope_key(which)] = serde_json::Value::Null;
            }
            if agent_hardware_macos::sysext::app_bundle().is_some() {
                for (key, value) in system_extensions("deactivate") {
                    data[key] = value;
                }
            }
            data["ethernet_services"] = ethernet_services(true);
            Envelope::ok("teardown", data)
        }
        Ok(s) => Envelope::err(
            "teardown",
            Error::internal(format!(
                "the teardown script failed ({s}); its output went to stderr"
            ))
            .unsafe_retry()
            .with_details(json!({ "script": script, "left": setup::teardown_found() })),
        ),
        Err(e) => Envelope::err("teardown", Error::from_io("running sh", &e)),
    }
}

#[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
pub fn run(_print_only: bool, _pcsc: bool) -> Envelope {
    Envelope::err(
        "setup",
        Error::new(
            ErrorCode::Unsupported,
            "setup is only implemented on Linux, Windows and macOS",
        ),
    )
}

#[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
pub fn teardown(_print_only: bool) -> Envelope {
    Envelope::err(
        "teardown",
        Error::new(
            ErrorCode::Unsupported,
            "teardown is only implemented on Linux, Windows and macOS",
        ),
    )
}
