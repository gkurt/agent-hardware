//! Runs scenarios: drives the agent-hardware CLI as an agent would and checks what the page
//! reports. Each run gets its own daemon session, stopped afterwards, so a failed run never
//! leaves devices plugged in for the next.

use crate::guest::Relay;
use crate::native::Native;
use crate::scenario::{self, Scenario, Step};
use crate::server::Shared;
use serde_json::{json, Map, Value};
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);
const PAGE_TIMEOUT: Duration = Duration::from_secs(20);

/// One scenario on one backend.
pub struct Run<'a> {
    pub scenario: &'a Scenario,
    pub via: Option<String>,
}

pub struct Cli {
    at: At,
    session: String,
}

/// Where the CLI runs.
#[derive(Clone)]
enum At {
    Here(PathBuf),
    /// On the host of the VM this probe is in.
    Host(Relay),
}

impl Cli {
    /// The CLI to drive: `explicit`, else `AGENT_HARDWARE`, else the one built beside this
    /// binary, else `agent-hardware` on PATH.
    pub fn find(explicit: Option<PathBuf>, session: String) -> Cli {
        let name = format!("agent-hardware{}", std::env::consts::EXE_SUFFIX);
        let exe = explicit
            .or_else(|| std::env::var_os("AGENT_HARDWARE").map(PathBuf::from))
            .or_else(|| {
                let sibling = std::env::current_exe().ok()?.with_file_name(&name);
                sibling.is_file().then_some(sibling)
            })
            .unwrap_or_else(|| PathBuf::from(name));
        Cli {
            at: At::Here(exe),
            session,
        }
    }

    /// The CLI on the host of the VM this probe is in. The relay gives every command the
    /// session of the VM.
    pub fn on_host(relay: Relay, session: String) -> Cli {
        Cli {
            at: At::Host(relay),
            session,
        }
    }

    pub fn name(&self) -> String {
        match &self.at {
            At::Here(exe) => exe.display().to_string(),
            At::Host(_) => "agent-hardware on the VM's host".to_string(),
        }
    }

    /// Tags naming this environment, matched against a scenario's `skip`. `guest` is a VM whose
    /// host runs the CLI, and `host` is anywhere else.
    pub fn environment(&self) -> Vec<&'static str> {
        let mut tags = environment();
        tags.push(match self.at {
            At::Here(_) => "host",
            At::Host(_) => "guest",
        });
        tags
    }

    pub fn with_session(&self, session: String) -> Cli {
        Cli {
            at: self.at.clone(),
            session,
        }
    }

    /// Run a command and return its envelope.
    pub fn envelope(&self, args: &[String]) -> Result<Value, String> {
        let exe = match &self.at {
            At::Here(exe) => exe,
            At::Host(relay) => return relay.envelope(args),
        };
        let out = Command::new(exe)
            .args(["--session", &self.session])
            .args(args)
            .output()
            .map_err(|e| format!("cannot run {}: {e}", exe.display()))?;
        serde_json::from_slice(&out.stdout).map_err(|e| {
            format!(
                "`{}` printed no envelope ({e}): {}{}",
                args.join(" "),
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
        })
    }

    /// Run a command; its `data` if it succeeded, its error otherwise.
    pub fn ok(&self, args: &[String]) -> Result<Value, String> {
        let env = self.envelope(args)?;
        if env["ok"] == true {
            Ok(env["data"].clone())
        } else {
            Err(format!("`{}` failed: {}", args.join(" "), env["error"]))
        }
    }
}

/// The tags of this computer itself.
fn environment() -> Vec<&'static str> {
    let mut tags = vec![std::env::consts::OS];
    if cfg!(target_os = "linux") {
        let release = std::fs::read_to_string("/proc/sys/kernel/osrelease")
            .unwrap_or_default()
            .to_lowercase();
        if release.contains("microsoft") || release.contains("wsl") {
            tags.push("wsl");
        }
        // Linux prints to a USB printer and scans from a USB scanner through user-space
        // packages a machine may not have (WSL and CI runners come without them); a scenario
        // skips on these rather than fail on what is missing.
        let ipp_usb = installed("ipp-usb");
        if !(ipp_usb && installed("lp")) {
            tags.push("no-print");
        }
        if !(ipp_usb
            && installed("scanimage")
            && std::path::Path::new("/etc/sane.d/airscan.conf").exists())
        {
            tags.push("no-scan");
        }
        // An X11 session (not Wayland, where XWayland lists its own devices, not the
        // kernel's), with xinput to ask X about its devices.
        if std::env::var_os("DISPLAY").is_some()
            && std::env::var_os("WAYLAND_DISPLAY").is_none()
            && installed("xinput")
        {
            tags.push("x11");
        }
    }
    // A CI runner: no desktop session, so nothing a session starts (udisks' automount).
    if std::env::var_os("GITHUB_ACTIONS").is_some()
        || std::env::var("CI").is_ok_and(|v| v == "true")
    {
        tags.push("ci");
    }
    tags
}

/// A program in the system's bin directories, where a package installs it (ipp-usb is in
/// sbin, which a user's PATH may leave out).
fn installed(program: &str) -> bool {
    ["/usr/bin", "/usr/sbin", "/bin", "/sbin", "/usr/local/bin"]
        .iter()
        .any(|d| std::path::Path::new(d).join(program).is_file())
}

/// Whether a step's `only` list lets it run here: one of its tags applies (or it has only
/// `!` tags), and none of its `!tag`s does.
fn runs_here(only: &[String], env: &[&str], via: Option<&str>) -> bool {
    let (not, yes): (Vec<&String>, Vec<&String>) = only.iter().partition(|t| t.starts_with('!'));
    (yes.is_empty() || yes.iter().any(|t| applies(t, env, via)))
        && !not.iter().any(|t| applies(&t[1..], env, via))
}

/// Whether a tag (`linux`, or `linux:usb` with a backend) names this environment and run.
fn applies(tag: &str, env: &[&str], via: Option<&str>) -> bool {
    match tag.split_once(':') {
        Some((e, v)) => env.contains(&e) && via == Some(v),
        None => env.contains(&tag),
    }
}

/// Expand scenarios into runs, one per backend `status` reports for the kind under test.
/// Returns the runs and the scenarios skipped, with why.
pub fn plan<'a>(
    scenarios: &'a [Scenario],
    status: &Value,
    env: &[&str],
    only_via: &[String],
) -> (Vec<Run<'a>>, Vec<(&'a Scenario, String)>) {
    let mut runs = Vec::new();
    let mut skipped = Vec::new();
    let backends = status["backends"].as_array().cloned().unwrap_or_default();
    'scenarios: for s in scenarios {
        for tag in env {
            if let Some(reason) = s.skip.get(*tag) {
                skipped.push((
                    s,
                    format!("{tag}: {}", reason.as_str().unwrap_or("skipped here")),
                ));
                continue 'scenarios;
            }
        }
        let mut unavailable = Vec::new();
        let mut vias = Vec::new();
        for b in &backends {
            let serves = b["kinds"]
                .as_array()
                .is_some_and(|k| k.iter().any(|k| k == s.kind.as_str()));
            let Some(via) = b["via"].as_str() else {
                continue;
            };
            if !serves
                || (!s.via.is_empty() && !s.via.iter().any(|v| v == via))
                || (!only_via.is_empty() && !only_via.iter().any(|v| v == via))
            {
                continue;
            }
            if let Some((tag, reason)) = env
                .iter()
                .find_map(|t| s.skip.get(&format!("{t}:{via}")).map(|r| (t, r)))
            {
                skipped.push((
                    s,
                    format!("{tag}:{via}: {}", reason.as_str().unwrap_or("skipped here")),
                ));
            } else if b["available"] == true {
                vias.push(via.to_string());
            } else {
                unavailable.push(format!(
                    "{via}: {}",
                    b.get("reason").or(b.get("fix")).unwrap_or(&Value::Null)
                ));
            }
        }
        if vias.is_empty()
            && !skipped
                .last()
                .is_some_and(|(last, _)| std::ptr::eq(*last, s))
        {
            let why = if unavailable.is_empty() {
                "no backend here plugs it".to_string()
            } else {
                unavailable.join("; ")
            };
            skipped.push((s, format!("no available backend for {}: {why}", s.kind)));
        }
        runs.extend(vias.into_iter().map(|via| Run {
            scenario: s,
            via: Some(via),
        }));
    }
    (runs, skipped)
}

fn arg_string(v: &Value) -> Result<String, String> {
    match v {
        Value::String(s) => Ok(s.clone()),
        Value::Number(n) => Ok(n.to_string()),
        Value::Bool(b) => Ok(b.to_string()),
        other => Err(format!(
            "argument {other} is not a word (a missing device field?)"
        )),
    }
}

/// Confirms the dialogs Windows shows around the registration of `account`'s passkey, until it is
/// dropped (`consent.ps1`). Other systems' browsers show none that wait.
struct Consent(Option<std::process::Child>);

impl Consent {
    fn give(account: &str) -> Consent {
        if !cfg!(windows) {
            return Consent(None);
        }
        let script = format!(
            "& {{ {} }} -Account '{}'",
            include_str!("consent.ps1"),
            account.replace('\'', "''")
        );
        let child = std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .spawn();
        if let Err(e) = &child {
            eprintln!("cannot confirm Windows' security key dialogs: {e}");
        }
        Consent(child.ok())
    }
}

impl Drop for Consent {
    fn drop(&mut self) {
        if let Some(child) = &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Ask the page to do something and wait until it has.
pub fn page(shared: &Shared, command: Value, timeout: Duration) -> Result<Value, String> {
    let mark = shared.last_event();
    let seq = shared.push_command(command.clone());
    let done = shared
        .wait_event(mark, timeout, |e| e["type"] == "done" && e["cmd"] == seq)
        .ok_or_else(|| format!("the page did not finish {command} within {timeout:?}"))?;
    if done["ok"] == true {
        Ok(done)
    } else {
        Err(format!("the page failed {command}: {}", done["error"]))
    }
}

/// Run one scenario on one backend. The page is reset and the session stopped afterwards,
/// whatever happened.
pub fn execute(
    run: &Run,
    cli: &Cli,
    shared: &Shared,
    restart: &mut dyn FnMut() -> Result<(), String>,
    verbose: bool,
) -> Result<(), String> {
    // The session's name repeats between invocations, so a probe killed mid-run left its daemon
    // and devices under it: stop that first, so the run starts with nothing plugged.
    let _ = cli.envelope(&["stop".to_string()]);
    #[cfg(target_os = "linux")]
    RECORDED.lock().unwrap_or_else(|e| e.into_inner()).clear();
    // A failure says what the devices and the OS had at that moment, before the session
    // unplugs them: what a CI log needs when the run cannot be watched.
    let result = steps(run, cli, shared, restart, verbose).map_err(|e| {
        format!(
            "{e}{}",
            state_at_failure(cli, run.scenario.uses_page().then_some(shared))
        )
    });
    if run.scenario.uses_page() {
        let _ = page(shared, json!({"do": "reset"}), PAGE_TIMEOUT);
    }
    let _ = cli.envelope(&["stop".to_string()]);
    result
}

/// The page's focus and pads, the session's devices as `list` reports them (what each
/// observed, its OS nodes), and on Linux each joystick's state as the kernel has it, what the
/// kernel gave since each pad was plugged, and the input and hidraw nodes the browser has open.
fn state_at_failure(cli: &Cli, page_of: Option<&Shared>) -> String {
    let mut out = String::new();
    if let Some(shared) = page_of {
        let now =
            page(shared, json!({"do": "state"}), PAGE_TIMEOUT).map(|done| done["result"].clone());
        out.push_str(&format!(
            "\n      page now: {}",
            now.unwrap_or_else(|e| json!(e))
        ));
    }
    if let Ok(data) = cli.ok(&["list".to_string()]) {
        for d in data["devices"].as_array().into_iter().flatten() {
            out.push_str(&format!(
                "\n      device {}: observed {} os {}",
                d["id"], d["observed"], d["os"]
            ));
            #[cfg(target_os = "linux")]
            for event in d["os"]["event_nodes"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|e| e.as_str())
            {
                out.push_str(&joystick_state(event));
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        let recorded = RECORDED.lock().unwrap_or_else(|e| e.into_inner());
        if !recorded.is_empty() {
            out.push_str("\n      the kernel gave since the pad was plugged:");
            for line in recorded.iter().take(80) {
                out.push_str(&format!("\n        {line}"));
            }
        }
    }
    if cfg!(target_os = "linux") {
        out.push_str(&format!(
            "\n      browser has open: {}",
            browser_nodes().join(" ")
        ));
    }
    out
}

/// The joystick node beside an event node, as `js0`, where the event node's input device
/// has one.
#[cfg(target_os = "linux")]
fn js_beside(event: &str) -> Option<String> {
    let name = event.rsplit('/').next().unwrap_or_default();
    std::fs::read_dir(format!("/sys/class/input/{name}/device"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .find(|n| n.starts_with("js"))
}

/// What the kernel gave a reader of each plugged pad's hidraw and first event nodes since
/// the plug, for a failed run's report: every input report the HID core took, before the
/// driver parses it, and every key event the driver made of them. A report that reached
/// hidraw with no key event after it is one the driver dropped; a press the device sent that
/// is not here never reached the HID core. hid-playstation holds its pad open from probe, so
/// these readers do not change how the kernel polls it.
#[cfg(target_os = "linux")]
static RECORDED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

#[cfg(target_os = "linux")]
fn record_pad(plugged: &Value) {
    use std::io::Read;
    let start = Instant::now();
    let note = move |line: String| {
        RECORDED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(format!("+{} ms {line}", start.elapsed().as_millis()));
    };
    let hidraw = plugged["os"]["hidraw_nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| n.as_str())
        .map(|n| (n.to_string(), true));
    let event = plugged["os"]["event_nodes"][0]
        .as_str()
        .map(|n| (n.to_string(), false));
    for (node, is_hidraw) in hidraw.chain(event) {
        std::thread::spawn(move || {
            // udev grants access a moment after the node appears.
            let mut file = None;
            for _ in 0..40 {
                match std::fs::File::open(&node) {
                    Ok(f) => {
                        file = Some(f);
                        break;
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(50)),
                }
            }
            let Some(mut file) = file else {
                return note(format!("{node}: could not open it"));
            };
            note(format!("{node}: reading"));
            let mut buf = [0u8; 4096];
            // Reads end when the device goes (ENODEV).
            while let Ok(n) = file.read(&mut buf) {
                if n == 0 {
                    break;
                }
                if is_hidraw {
                    let hex: Vec<String> = buf[..n.min(12)]
                        .iter()
                        .map(|b| format!("{b:02x}"))
                        .collect();
                    note(format!("{node}: report of {n} bytes {}", hex.join(" ")));
                    continue;
                }
                // struct input_event (linux/input.h) on 64-bit: two 8-byte time fields, then
                // u16 type, u16 code, s32 value. Key events only: type 1.
                for e in buf[..n].chunks_exact(24) {
                    let kind = u16::from_le_bytes([e[16], e[17]]);
                    if kind == 1 {
                        let code = u16::from_le_bytes([e[18], e[19]]);
                        let value = i32::from_le_bytes([e[20], e[21], e[22], e[23]]);
                        note(format!(
                            "{node}: key {code} {}",
                            if value == 0 { "up" } else { "down" }
                        ));
                    }
                }
            }
        });
    }
}

/// The kernel's state of the joystick node beside an event node, as joydev replays it to a
/// reader that opens it: the buttons held and the axes. A press the kernel took shows here
/// even when the browser missed it.
#[cfg(target_os = "linux")]
fn joystick_state(event: &str) -> String {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let name = event.rsplit('/').next().unwrap_or_default();
    let Some(js) = js_beside(event) else {
        return String::new();
    };
    // O_NONBLOCK, and read a second after opening: joydev replays the state as of the first
    // read, and a driver that polls the device only while it is open (hid-generic) has its
    // first report by then (about a second over USB/IP in WSL).
    let mut file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(0o4000)
        .open(format!("/dev/input/{js}"))
    {
        Ok(f) => f,
        Err(e) => return format!("\n      /dev/input/{js}: {e}"),
    };
    std::thread::sleep(std::time::Duration::from_millis(1000));
    let mut events = Vec::new();
    let mut buf = [0u8; 4096];
    while let Ok(n) = file.read(&mut buf) {
        if n == 0 {
            break;
        }
        events.extend_from_slice(&buf[..n]);
    }
    // struct js_event (linux/joystick.h): u32 time, s16 value, u8 type, u8 number; the
    // replay first (type | 0x80), then changes, applied in order.
    let (mut buttons, mut axes) = (
        std::collections::BTreeMap::new(),
        std::collections::BTreeMap::new(),
    );
    for e in events.chunks_exact(8) {
        let value = i16::from_le_bytes([e[4], e[5]]);
        match e[6] & 0x7f {
            1 => {
                buttons.insert(e[7], value != 0);
            }
            2 => {
                axes.insert(e[7], value);
            }
            _ => {}
        }
    }
    let held: Vec<u8> = buttons
        .iter()
        .filter(|(_, down)| **down)
        .map(|(n, _)| *n)
        .collect();
    let axes: Vec<i16> = axes.into_values().collect();
    format!("\n      /dev/input/{js} (beside {name}), as the kernel has it: buttons held {held:?}, axes {axes:?}")
}

/// The `/dev/input` and `/dev/hidraw` nodes that Chrome, Chromium or Edge processes have
/// open, each once: a pad the browser does not read shows here as a node it lacks.
fn browser_nodes() -> Vec<String> {
    let mut nodes = std::collections::BTreeSet::new();
    for proc in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let comm = std::fs::read_to_string(proc.path().join("comm")).unwrap_or_default();
        if !["chrome", "chromium", "msedge"]
            .iter()
            .any(|b| comm.trim().starts_with(b))
        {
            continue;
        }
        for fd in std::fs::read_dir(proc.path().join("fd"))
            .into_iter()
            .flatten()
            .flatten()
        {
            if let Ok(target) = std::fs::read_link(fd.path()) {
                let t = target.to_string_lossy();
                if t.starts_with("/dev/input/") || t.starts_with("/dev/hidraw") {
                    nodes.insert(t.into_owned());
                }
            }
        }
    }
    nodes.into_iter().collect()
}

fn steps(
    run: &Run,
    cli: &Cli,
    shared: &Shared,
    restart: &mut dyn FnMut() -> Result<(), String>,
    verbose: bool,
) -> Result<(), String> {
    if run.scenario.uses_page() {
        page(shared, json!({"do": "reset"}), PAGE_TIMEOUT)?;
    }
    // Ports it opens close when the run ends, before the session unplugs the devices.
    let mut native = Native::default();
    let mut devices = Map::new();
    let mut mark = shared.last_event();
    let mut last_run: Option<Vec<String>> = None;
    let env = cli.environment();
    for (i, step) in run.scenario.steps.iter().enumerate() {
        let n = i + 1;
        let fail = |e: String| match &step.hint {
            Some(hint) => format!("step {n}: {e}\n      hint: {hint}"),
            None => format!("step {n}: {e}"),
        };
        let Step {
            plug,
            alias,
            args,
            run: command,
            check,
            page: page_cmd,
            native: native_cmd,
            expect,
            restart_browser,
            timeout_ms,
            hint,
            tries,
            only,
        } = step;
        if !runs_here(only, &env, run.via.as_deref()) {
            if verbose {
                eprintln!("    step {n}: only on {}", only.join(", "));
            }
            continue;
        }
        if verbose {
            eprintln!("    step {n}");
        }
        if let Some(why) = restart_browser {
            if verbose {
                eprintln!("    restart browser: {why}");
            }
            restart().map_err(fail)?;
            mark = shared.last_event();
        } else if let Some(kind) = plug {
            mark = shared.last_event();
            let mut words = vec!["plug".to_string(), kind.clone()];
            if *kind == run.scenario.kind {
                if let Some(via) = &run.via {
                    words.extend(["--via".to_string(), via.clone()]);
                }
            }
            // A name unique to the run, so the page cannot pick up a device an earlier run
            // unplugged that the browser still lists.
            words.extend(args.iter().map(|a| a.replace("{run}", &cli.session)));
            let data = cli.ok(&words).map_err(fail)?;
            #[cfg(target_os = "linux")]
            if kind == "gamepad" {
                record_pad(&data);
            }
            devices.insert(alias.clone().unwrap_or_else(|| kind.clone()), data);
        } else if let Some(command) = command {
            mark = shared.last_event();
            let words = scenario::substitute(&Value::Array(command.clone()), &devices);
            let words = words
                .as_array()
                .unwrap()
                .iter()
                .map(arg_string)
                .collect::<Result<Vec<_>, _>>()
                .map_err(fail)?;
            // `tries`: run it again while what it returns does not match `check`, for state
            // that reaches the device a moment later (what the OS writes to it).
            let tries = tries.unwrap_or(1).max(1);
            let mut data = Value::Null;
            for attempt in 1..=tries {
                data = cli.ok(&words).map_err(fail)?;
                let Some(pattern) = check else { break };
                let pattern = scenario::substitute(pattern, &devices);
                if scenario::matches(&pattern, &data) {
                    break;
                }
                if attempt == tries {
                    return Err(fail(format!(
                        "`{}` returned {data}, which does not match {pattern}",
                        words.join(" ")
                    )));
                }
                std::thread::sleep(Duration::from_millis(300));
            }
            if let Some(name) = alias {
                devices.insert(name.clone(), data);
            }
            last_run = Some(words);
        } else if let Some(cmd) = page_cmd {
            mark = shared.last_event();
            let timeout = timeout_ms
                .map(Duration::from_millis)
                .unwrap_or(PAGE_TIMEOUT);
            let mut cmd = scenario::substitute(cmd, &devices);
            // The account has the run's name, by which its dialogs are told from another site's.
            let _consent = (cmd["do"] == "webauthn-create").then(|| {
                cmd["account"] = json!(cli.session);
                Consent::give(&cli.session)
            });
            let done = page(shared, cmd.clone(), timeout).map_err(fail)?;
            if let Some(pattern) = check {
                let pattern = scenario::substitute(pattern, &devices);
                if !scenario::matches(&pattern, &done["result"]) {
                    return Err(fail(format!(
                        "the page's {cmd} returned {}, which does not match {pattern}",
                        done["result"]
                    )));
                }
            }
            if let Some(name) = alias {
                devices.insert(name.clone(), done);
            }
        } else if let Some(cmd) = native_cmd {
            mark = shared.last_event();
            let cmd = scenario::substitute(cmd, &devices);
            // `tries`: run it again while it fails or what it returns does not match `check`,
            // for state that takes a moment to reach the OS (a GPS's next epoch, a device
            // UPower has yet to add).
            let tries = tries.unwrap_or(1).max(1);
            let mut data = Value::Null;
            for attempt in 1..=tries {
                data = match native.run(&cmd) {
                    Ok(data) => data,
                    Err(e) if attempt == tries => return Err(fail(e)),
                    Err(_) => {
                        std::thread::sleep(Duration::from_millis(300));
                        continue;
                    }
                };
                let Some(pattern) = check else { break };
                let pattern = scenario::substitute(pattern, &devices);
                if scenario::matches(&pattern, &data) {
                    break;
                }
                if attempt == tries {
                    return Err(fail(format!(
                        "{cmd} returned {data}, which does not match {pattern}"
                    )));
                }
                std::thread::sleep(Duration::from_millis(300));
            }
            if let Some(name) = alias {
                devices.insert(name.clone(), data);
            }
        } else if let Some(pattern) = expect {
            let pattern = scenario::substitute(pattern, &devices);
            let timeout = timeout_ms
                .map(Duration::from_millis)
                .unwrap_or(DEFAULT_TIMEOUT);
            let tries = tries.unwrap_or(1).max(1);
            let mut seen = false;
            for attempt in 1..=tries {
                if attempt > 1 {
                    if let Some(hint) = hint {
                        eprintln!("    try {attempt} of {tries}: {hint}");
                    }
                    mark = shared.last_event();
                    if let Some(words) = &last_run {
                        cli.ok(words).map_err(fail)?;
                    }
                }
                if shared
                    .wait_event(mark, timeout, |e| scenario::matches(&pattern, e))
                    .is_some()
                {
                    seen = true;
                    break;
                }
            }
            if !seen {
                return Err(fail(format!(
                    "no event matching {pattern} within {timeout:?}{}",
                    recent(shared, mark, &pattern)
                )));
            }
        }
    }
    Ok(())
}

/// What the page did report since `mark`, to say why an expectation failed: the last few
/// events of the type expected, or of any type if there were none.
fn recent(shared: &Shared, mark: u64, pattern: &Value) -> String {
    let events = shared.events_since(mark);
    let same: Vec<&Value> = match pattern.get("type") {
        Some(t) => events.iter().filter(|e| e.get("type") == Some(t)).collect(),
        None => Vec::new(),
    };
    let pick: Vec<&Value> = if same.is_empty() {
        events.iter().collect()
    } else {
        same
    };
    if pick.is_empty() {
        return "; the page reported nothing".to_string();
    }
    let tail: Vec<String> = pick
        .iter()
        .rev()
        .take(6)
        .rev()
        .map(|e| format!("\n      {e}"))
        .collect();
    format!("; last reported:{}", tail.concat())
}

/// Wait for a page to connect: a `ready` event newer than `mark`.
pub fn wait_ready(shared: &Shared, mark: u64, timeout: Duration) -> Option<Value> {
    shared.wait_event(mark, timeout, |e| e["type"] == "ready")
}

pub struct Report {
    pub results: Vec<Value>,
    pub failed: usize,
}

/// A run's daemon session: its scenario and backend, the same on every probe invocation. The
/// daemon makes a device's serial from the session (`usb_serial`), and Windows keeps a device
/// node for every serial it has seen, so a session named per invocation (by pid, as it was)
/// left a new display adapter and monitor in Device Manager on every run. Unique within an
/// invocation, as a scenario runs once per backend, so `{run}` names still tell runs apart.
/// Two probes at once would share sessions; they would fight over the foreground window anyway.
fn session_name(run: &Run) -> String {
    let name = format!(
        "probe-{}-{}",
        run.scenario.name,
        run.via.as_deref().unwrap_or("default")
    );
    // The daemon takes 1-64 letters, digits, '-' or '_' (`validate_session`).
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .take(64)
        .collect()
}

/// Run every planned run, printing a line per run on stderr. `restart` relaunches the
/// browser, for `restart_browser` steps.
pub fn run_all(
    runs: &[Run],
    skipped: &[(&Scenario, String)],
    cli: &Cli,
    shared: &Arc<Shared>,
    restart: &mut dyn FnMut() -> Result<(), String>,
    verbose: bool,
) -> Report {
    let mut results = Vec::new();
    let mut failed = 0;
    for (s, why) in skipped {
        eprintln!("SKIP {} : {why}", s.name);
        results.push(json!({"scenario": s.name, "via": null, "result": "skip", "reason": why}));
    }
    for run in runs {
        let label = format!(
            "{} [{}]",
            run.scenario.name,
            run.via.as_deref().unwrap_or("default")
        );
        let session = cli.with_session(session_name(run));
        let start = Instant::now();
        let outcome = execute(run, &session, shared, restart, verbose);
        let ms = start.elapsed().as_millis() as u64;
        let (result, reason) = match outcome {
            Ok(()) => ("pass", None),
            Err(e) => ("fail", Some(e)),
        };
        match &reason {
            Some(r) => {
                failed += 1;
                eprintln!("FAIL {label} ({ms} ms): {r}");
            }
            None => eprintln!("PASS {label} ({ms} ms)"),
        }
        results.push(json!({"scenario": run.scenario.name, "via": run.via, "result": result, "reason": reason, "ms": ms}));
    }
    Report { results, failed }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_tags_name_the_environment_and_backend() {
        let env = ["linux", "ci"];
        assert!(applies("linux", &env, Some("usb")));
        assert!(applies("linux:usb", &env, Some("usb")));
        assert!(!applies("linux:uinput", &env, Some("usb")));
        assert!(!applies("windows", &env, Some("usb")));
        assert!(!applies("ci:usb", &env, None));
        let tags = |t: &[&str]| t.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(runs_here(&[], &env, Some("usb")));
        assert!(runs_here(&tags(&["!linux:uinput"]), &env, Some("usb")));
        assert!(!runs_here(&tags(&["!linux:usb"]), &env, Some("usb")));
        assert!(!runs_here(&tags(&["linux", "!ci"]), &env, Some("usb")));
        assert!(runs_here(&tags(&["windows", "linux"]), &env, Some("usb")));
    }

    #[test]
    fn sessions_are_named_by_scenario_and_backend() {
        let scenarios: Vec<Scenario> = serde_json::from_value(json!([
            {"name": "mouse-absolute", "about": "", "kind": "mouse", "steps": []},
            {"name": "x".repeat(80), "about": "", "kind": "mouse", "steps": []},
        ]))
        .unwrap();
        let run = |s, via: Option<&str>| {
            session_name(&Run {
                scenario: &scenarios[s],
                via: via.map(str::to_string),
            })
        };
        assert_eq!(
            run(0, Some("sendinput")),
            "probe-mouse-absolute-sendinput",
            "the same on every invocation"
        );
        assert_eq!(run(0, None), "probe-mouse-absolute-default");
        assert_eq!(run(0, Some("a.b")), "probe-mouse-absolute-a-b");
        assert_eq!(run(1, Some("usb")).len(), 64);
    }

    #[test]
    fn ble_scenarios_skip_on_the_ci_runner_kernel_only() {
        // The runner's kernel has no btusb, so nothing takes the adapter there.
        let ble: Vec<Scenario> = crate::scenario::all()
            .unwrap()
            .into_iter()
            .filter(|s| s.name.starts_with("ble"))
            .collect();
        assert_eq!(ble.len(), 2);
        let status = json!({"backends": [
            {"via": "usb", "available": true, "kinds": ["bluetooth"]},
        ]});
        let (runs, skipped) = plan(&ble, &status, &["linux", "ci"], &[]);
        assert!(runs.is_empty(), "ran {} on CI", runs.len());
        assert_eq!(skipped.len(), 2);
        let (runs, _) = plan(&ble, &status, &["linux"], &[]);
        assert_eq!(runs.len(), 2, "both run on a Linux desktop");
    }

    #[test]
    fn plan_expands_per_available_backend_and_says_why_not() {
        let scenarios: Vec<Scenario> = serde_json::from_value(json!([
            {"name": "cam", "about": "", "kind": "camera", "steps": []},
            {"name": "pad", "about": "", "kind": "gamepad", "steps": [], "skip": {"wsl": "no"}},
            {"name": "mic", "about": "", "kind": "microphone", "steps": []},
        ]))
        .unwrap();
        let status = json!({"backends": [
            {"via": "usb", "available": true, "kinds": ["camera", "gamepad"]},
            {"via": "mf", "available": true, "kinds": ["camera"]},
            {"via": "cable", "available": false, "kinds": ["microphone"], "reason": "no cable"},
        ]});
        let (runs, skipped) = plan(&scenarios, &status, &["linux", "wsl"], &[]);
        let runs: Vec<_> = runs
            .iter()
            .map(|r| (r.scenario.name.as_str(), r.via.as_deref().unwrap()))
            .collect();
        assert_eq!(runs, [("cam", "usb"), ("cam", "mf")]);
        assert_eq!(skipped.len(), 2);
        assert!(skipped[1].1.contains("no cable"), "{}", skipped[1].1);

        let (runs, _) = plan(&scenarios, &status, &["windows"], &["mf".to_string()]);
        assert_eq!(runs.len(), 1);

        let only_cam: Vec<Scenario> = serde_json::from_value(json!([
            {"name": "cam", "about": "", "kind": "camera", "steps": [], "skip": {"windows:mf": "no frame server"}},
        ]))
        .unwrap();
        let (runs, skipped) = plan(&only_cam, &status, &["windows"], &[]);
        assert_eq!(
            runs.iter()
                .map(|r| r.via.as_deref().unwrap())
                .collect::<Vec<_>>(),
            ["usb"]
        );
        assert_eq!(
            skipped.len(),
            1,
            "one line for the skipped backend, none for the scenario"
        );
        assert!(
            skipped[0].1.starts_with("windows:mf: no frame server"),
            "{}",
            skipped[0].1
        );
    }
}
