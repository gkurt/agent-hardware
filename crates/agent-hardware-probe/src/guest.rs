//! Scenarios in a Windows guest. `guest` runs on the VM's host: it boots a throwaway guest from
//! an image, copies a Windows build of the probe into it, and has that probe run each scenario
//! there. The devices are plugged with `--vm`, so nothing touches the computer itself.
//!
//! The probe in the guest has no CLI beside it. It sends each command to the host through a
//! [`Relay`], plain HTTP to the host's loopback, which QEMU's user network has at 10.0.2.2. The
//! path starts with a token made for the run, so no other program on the host can use it.

use crate::runner::Cli;
use crate::scenario::{self, Scenario};
use crate::server;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

/// The session and the VM of a run.
const SESSION: &str = "probe-guest";
const VM: &str = "guest";
/// Where the probe goes in the guest, and the scheduled task that starts it.
const FOLDER: &str = r"C:\agent-hardware-probe";
const TASK: &str = "agent-hardware-probe";
/// The host's loopback, as QEMU's user network shows it to the guest.
const HOST: &str = "10.0.2.2";

/// Windows' first boot of an image is slow, and slower where nothing accelerates it.
const BOOT: Duration = Duration::from_secs(900);
const SIGNED_IN: Duration = Duration::from_secs(300);
/// The longest scenario takes about two minutes.
const SCENARIO: Duration = Duration::from_secs(360);
/// How often to ask whether the guest still answers.
const ALIVE: Duration = Duration::from_secs(20);

#[derive(clap::Args)]
pub struct Args {
    /// A Windows disk image with the QEMU guest agent, as `vm start --guest-agent` installs.
    /// It is not changed.
    image: PathBuf,
    /// The probe to run in the guest: a Windows build with a static C runtime (default: this
    /// program, on Windows).
    #[arg(long)]
    probe: Option<PathBuf>,
    /// Only scenarios with these names (repeatable).
    #[arg(long)]
    only: Vec<String>,
    /// The agent-hardware binary on this computer (default: beside this one, else on PATH).
    #[arg(long)]
    cli: Option<PathBuf>,
}

/// Boot the guest, run the scenarios and stop it. Returns the report.
pub fn run(args: Args) -> Result<Value, String> {
    let scenarios = scenario::select(scenario::all()?, &args.only)?;
    let probe = guest_probe(args.probe)?;
    let cli = Cli::find(args.cli, SESSION.to_string());
    let image = args.image.display().to_string();
    // A run that was killed left its guest.
    let _ = cli.envelope(&words(&["stop"]));
    let result = in_guest(&cli, &image, &scenarios, probe);
    let _ = cli.envelope(&words(&["stop"]));
    result
}

fn words(args: &[&str]) -> Vec<String> {
    args.iter().map(|a| a.to_string()).collect()
}

/// The probe for the guest. A new Windows has no Visual C++ runtime, so a build that loads it
/// would not start there, and would not say why.
fn guest_probe(explicit: Option<PathBuf>) -> Result<Vec<u8>, String> {
    const BUILD: &str = "build one on Windows with RUSTFLAGS=\"-C target-feature=+crt-static\" cargo build -p agent-hardware-probe --target-dir target/static";
    let path = match explicit {
        Some(p) => p,
        None if cfg!(windows) => std::env::current_exe().map_err(|e| e.to_string())?,
        None => {
            return Err(format!(
                "--probe is needed: the guest runs a Windows build of the probe; {BUILD}"
            ))
        }
    };
    let exe = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !exe.starts_with(b"MZ") {
        return Err(format!(
            "{} is not a Windows program; {BUILD}",
            path.display()
        ));
    }
    // The import table names the DLLs a program loads in plain ASCII, this one in capitals. It is
    // in small letters here, or the search would find itself in this program.
    let runtime = "vcruntime140".to_uppercase();
    if exe.windows(runtime.len()).any(|w| w == runtime.as_bytes()) {
        return Err(format!(
            "{} needs the Visual C++ runtime, which a new Windows does not have; {BUILD}",
            path.display()
        ));
    }
    Ok(exe)
}

/// Start the guest, wait until its user is signed in, and copy the probe into it from `address`.
fn boot(cli: &Cli, image: &str, address: &str) -> Result<(), String> {
    eprintln!("starting a guest from {image}");
    cli.ok(&words(&[
        "vm", "start", image, "--os", "windows", "--name", VM, "--cpus", "4",
    ]))?;
    cli.ok(&words(&[
        "vm",
        "wait",
        VM,
        "--timeout-ms",
        &BOOT.as_millis().to_string(),
    ]))?;
    // The agent answers before anyone is signed in, and a browser needs a desktop.
    let start = Instant::now();
    while exec(
        cli,
        "if (-not (Get-Process explorer -ErrorAction SilentlyContinue)) { exit 1 }",
    )
    .is_err()
    {
        if start.elapsed() > SIGNED_IN {
            return Err(format!("nobody signed in to the guest within {SIGNED_IN:?}; the image must sign its user in by itself, as `vm start`'s answer file sets up"));
        }
        std::thread::sleep(Duration::from_secs(2));
    }
    exec(cli, NO_WELCOME)?;
    exec(cli, NO_GAME_BAR)?;
    exec(cli, &format!("New-Item -ItemType Directory -Force {FOLDER} | Out-Null; curl.exe -sSf -o {FOLDER}\\probe.exe {address}/probe.exe; exit $LASTEXITCODE"))?;
    Ok(())
}

fn in_guest(
    cli: &Cli,
    image: &str,
    scenarios: &[Scenario],
    probe: Vec<u8>,
) -> Result<Value, String> {
    let (reports, reported) = mpsc::channel();
    let address = serve(cli.with_session(SESSION.to_string()), probe, reports)?;
    boot(cli, image, &address)?;

    let mut results = Vec::new();
    let mut about = json!({});
    let mut stuck = false;
    for s in scenarios {
        // A guest that froze or crashed would fail every scenario after the one it did so in.
        if stuck {
            let _ = cli.envelope(&words(&["vm", "stop", VM]));
            boot(cli, image, &address)?;
        }
        let start = Instant::now();
        let report = one(cli, s, &address, &reported);
        // The report of a scenario has its backends, so one result each, or why it ran on none.
        stuck = report.is_err() && !answers(cli);
        let frozen = if stuck {
            "; the next scenario gets a new guest"
        } else {
            ""
        };
        let mut runs = match report {
            Ok(r) => {
                about = json!({ "environment": r["environment"], "browser": if r["browser"].is_null() { about["browser"].clone() } else { r["browser"].clone() } });
                r["results"].as_array().cloned().unwrap_or_default()
            }
            Err(e) => vec![
                json!({ "scenario": s.name, "via": null, "result": "fail", "reason": format!("{e}{frozen}"), "ms": start.elapsed().as_millis() as u64 }),
            ],
        };
        for r in &runs {
            let reason = r["reason"]
                .as_str()
                .map(|r| format!(": {r}"))
                .unwrap_or_default();
            eprintln!(
                "{} {} ({} ms){reason}",
                r["result"].as_str().unwrap_or("?").to_uppercase(),
                s.name,
                r["ms"].as_u64().unwrap_or(0)
            );
        }
        results.append(&mut runs);
    }
    let failed = results.iter().filter(|r| r["result"] == "fail").count();
    Ok(
        json!({ "ok": failed == 0, "environment": about["environment"], "browser": about["browser"], "results": results }),
    )
}

/// Run one scenario in a probe of its own: the browser of a probe that has run others does not
/// always get the focus, and one that hangs takes no other with it.
fn one(
    cli: &Cli,
    s: &Scenario,
    address: &str,
    reported: &mpsc::Receiver<Value>,
) -> Result<Value, String> {
    if s.only_network {
        exec(cli, OWN_NETWORK_OFF)?;
    }
    // One that came after its scenario was given up is not this one's.
    while reported.try_recv().is_ok() {}
    let report = exec(
        cli,
        &start_probe(&format!("run --relay {address} --only {}", s.name)),
    )
    .and_then(|_| wait_for(cli, reported).map_err(|e| format!("{e}{}", screen(cli, &s.name))));
    if report.is_err() {
        let _ = exec(
            cli,
            "Stop-Process -Name probe -Force -ErrorAction SilentlyContinue",
        );
        let _ = cli.envelope(&words(&["unplug", "--all"]));
    }
    let restored = if s.only_network {
        exec(cli, OWN_NETWORK_ON).map(|_| ())
    } else {
        Ok(())
    };
    let report = report?;
    restored?;
    match report["error"].as_str() {
        Some(e) => Err(e.to_string()),
        None => Ok(report),
    }
}

/// Wait for the report of the scenario that runs. A guest that froze sends none, so ask now and
/// then whether it still answers.
fn wait_for(cli: &Cli, reported: &mpsc::Receiver<Value>) -> Result<Value, String> {
    let start = Instant::now();
    while start.elapsed() < SCENARIO {
        if let Ok(report) = reported.recv_timeout(ALIVE) {
            return Ok(report);
        }
        if !answers(cli) && !answers(cli) {
            return Err("the guest froze or crashed".to_string());
        }
    }
    Err(format!(
        "the probe in the guest gave no report within {SCENARIO:?}"
    ))
}

fn answers(cli: &Cli) -> bool {
    exec(cli, "exit 0").is_ok()
}

/// Windows opens its own Edge on a captive portal's page, and on a new Windows Edge's welcome
/// screens cover the page. This is Edge's policy against them.
const NO_WELCOME: &str = "$k = 'HKLM:\\SOFTWARE\\Policies\\Microsoft\\Edge'; \
    New-Item -Path $k -Force | Out-Null; \
    Set-ItemProperty -Path $k -Name HideFirstRunExperience -Value 1 -Type DWord";

/// Windows opens its Game Bar when an Xbox controller comes. Windows LTSC has none, and says so in
/// a dialog that takes the focus from the probe's page. A program that does nothing gets the link.
const NO_GAME_BAR: &str = "foreach ($link in 'ms-gamebar', 'ms-gamebarservices') { \
    $k = \"HKLM:\\SOFTWARE\\Classes\\$link\"; \
    New-Item -Path \"$k\\shell\\open\\command\" -Force | Out-Null; \
    Set-ItemProperty -Path $k -Name '(default)' -Value \"URL:$link\"; \
    Set-ItemProperty -Path $k -Name 'URL Protocol' -Value ''; \
    Set-ItemProperty -Path \"$k\\shell\\open\\command\" -Name '(default)' -Value \"$env:SystemRoot\\System32\\systray.exe\" }";

/// Take the internet away from the guest's own network card: no route, no DNS and no IPv6. Its
/// address stays, because the relay is on its subnet.
const OWN_NETWORK_OFF: &str = "$c = Get-NetIPConfiguration | Where-Object { $_.IPv4DefaultGateway.NextHop -eq '10.0.2.2' }; \
    Disable-NetAdapterBinding -Name $c.InterfaceAlias -ComponentID ms_tcpip6; \
    netsh interface ipv4 set address $c.InterfaceAlias static $c.IPv4Address.IPAddress 255.255.255.0 none; \
    netsh interface ipv4 set dnsservers $c.InterfaceAlias static none; \
    Start-Sleep 5";
/// Give it back, and close the browser that Windows opened meanwhile.
const OWN_NETWORK_ON: &str = "$a = (Get-NetIPAddress -AddressFamily IPv4 | Where-Object { $_.IPAddress -like '10.0.2.*' }).InterfaceAlias; \
    Enable-NetAdapterBinding -Name $a -ComponentID ms_tcpip6; \
    netsh interface ipv4 set address $a dhcp; \
    netsh interface ipv4 set dnsservers $a dhcp; \
    Stop-Process -Name msedge -Force -ErrorAction SilentlyContinue; \
    Start-Sleep 5";

/// PowerShell that starts the probe in the signed-in user's desktop. The guest agent is a
/// service, whose programs have no desktop, and a scheduled task can have the user's. By default
/// a task does not start on battery power, and stops when it begins, as `plug battery` makes it.
fn start_probe(arguments: &str) -> String {
    format!(
        "$ErrorActionPreference = 'Stop'; \
         $user = (Get-CimInstance Win32_ComputerSystem).UserName; \
         $action = New-ScheduledTaskAction -Execute '{FOLDER}\\probe.exe' -Argument '{arguments}'; \
         $who = New-ScheduledTaskPrincipal -UserId $user -LogonType Interactive; \
         $set = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries; \
         Register-ScheduledTask -TaskName {TASK} -Action $action -Principal $who -Settings $set -Force | Out-Null; \
         Start-ScheduledTask -TaskName {TASK}"
    )
}

/// Run PowerShell in the guest as SYSTEM, and return what it printed.
fn exec(cli: &Cli, script: &str) -> Result<String, String> {
    let reply = cli.envelope(&words(&[
        "vm",
        "exec",
        VM,
        "--timeout-ms",
        "120000",
        "--",
        "powershell.exe",
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        script,
    ]))?;
    if reply["ok"] != true {
        return Err(format!(
            "the guest ran nothing: {}",
            reply["error"]["message"]
                .as_str()
                .unwrap_or("no reason given")
        ));
    }
    let done = &reply["data"];
    if done["exit_code"] != 0 {
        return Err(format!(
            "in the guest, `{script}` exited with {}: {}{}",
            done["exit_code"],
            done["stdout"].as_str().unwrap_or(""),
            done["stderr"].as_str().unwrap_or("")
        ));
    }
    Ok(done["stdout"].as_str().unwrap_or("").to_string())
}

/// Save the guest's screen, and say where: what a probe that does not answer is stuck at.
fn screen(cli: &Cli, scenario: &str) -> String {
    let path = std::env::temp_dir().join(format!("agent-hardware-probe-{scenario}.png"));
    match cli.ok(&words(&[
        "vm",
        "screenshot",
        VM,
        "--out",
        &path.display().to_string(),
    ])) {
        Ok(_) => format!("; its screen is in {}", path.display()),
        Err(e) => format!("; {e}"),
    }
}

/// Serve the guest's probe until this program ends: `GET probe.exe`, `POST cli` with a command's
/// words, and `POST report` with a run's report. Returns the address the guest has for it.
fn serve(cli: Cli, probe: Vec<u8>, reports: mpsc::Sender<Value>) -> Result<String, String> {
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .map_err(|e| format!("cannot listen on 127.0.0.1: {e}"))?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let token = token();
    let address = format!("http://{HOST}:{port}/{token}");
    let shared = Arc::new((cli, probe, token));
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (shared, reports) = (shared.clone(), reports.clone());
            std::thread::spawn(move || {
                let (cli, probe, token) = &*shared;
                let _ = answer(stream, cli, probe, token, &reports);
            });
        }
    });
    Ok(address)
}

/// 128 bits nobody can guess, from the keys std's hash maps take from the OS's random source.
fn token() -> String {
    use std::hash::{BuildHasher, RandomState};
    format!(
        "{:016x}{:016x}",
        RandomState::new().hash_one(0),
        RandomState::new().hash_one(1)
    )
}

fn answer(
    stream: TcpStream,
    cli: &Cli,
    probe: &[u8],
    token: &str,
    reports: &mpsc::Sender<Value>,
) -> std::io::Result<()> {
    let Some(request) = server::Request::read(&stream)? else {
        return server::respond(&mut &stream, 413, "text/plain", b"too large");
    };
    let path = request
        .target
        .strip_prefix('/')
        .and_then(|p| p.strip_prefix(token))
        .unwrap_or("");
    match (request.method.as_str(), path) {
        ("GET", "/probe.exe") => {
            server::respond(&mut &stream, 200, "application/octet-stream", probe)
        }
        ("POST", "/report") => {
            let _ = reports.send(serde_json::from_slice(&request.body)?);
            server::respond(&mut &stream, 200, "application/json", b"{}")
        }
        ("POST", "/cli") => {
            let envelope = on_host(cli, serde_json::from_slice(&request.body)?);
            let envelope = envelope.unwrap_or_else(
                |e| json!({ "ok": false, "error": { "code": "INTERNAL", "message": e } }),
            );
            server::respond(
                &mut &stream,
                200,
                "application/json",
                envelope.to_string().as_bytes(),
            )
        }
        _ => server::respond(&mut &stream, 404, "text/plain", b"not found"),
    }
}

/// Run a command of the guest's probe here, where it means the guest: `plug` plugs into it,
/// `status` offers what `--vm` takes, and `stop` unplugs the devices but leaves the guest on.
fn on_host(cli: &Cli, mut args: Vec<String>) -> Result<Value, String> {
    match args.first().map(String::as_str) {
        Some("stop") => return cli.envelope(&words(&["unplug", "--all"])),
        Some("plug") => into_guest(&mut args),
        _ => {}
    }
    let mut envelope = cli.envelope(&args)?;
    let Some(data) = envelope.get_mut("data") else {
        return Ok(envelope);
    };
    match args.first().map_or("", String::as_str) {
        "status" => {
            let mut kinds: Vec<Value> = Vec::new();
            for kind in data["backends"]
                .as_array()
                .into_iter()
                .flatten()
                .flat_map(|b| b["kinds"].as_array().cloned().unwrap_or_default())
            {
                if !kinds.contains(&kind) {
                    kinds.push(kind);
                }
            }
            data["backends"] = json!([{ "via": "usb", "available": true, "kinds": kinds }]);
        }
        // On Linux a controller has a name (hci0). Windows has one radio, so any name does.
        "plug" if data["kind"] == "bluetooth" => data["os"]["controllers"] = json!([VM]),
        _ => {}
    }
    Ok(envelope)
}

/// Make a `plug` one into the guest. A peripheral of the Bluetooth adapter stays as it is: it
/// is in the guest through the adapter.
fn into_guest(args: &mut Vec<String>) {
    if let Some(at) = args.iter().position(|a| a == "--via") {
        if args.get(at + 1).is_some_and(|via| via == "bluetooth") {
            return;
        }
        args.drain(at..(at + 2).min(args.len()));
    }
    if args.get(1).is_some_and(|kind| kind == "ble") {
        return;
    }
    args.extend(words(&["--vm", VM]));
}

/// The guest's side: the way to the CLI on the host.
#[derive(Clone)]
pub struct Relay {
    /// `10.0.2.2:<port>`
    host: String,
    token: String,
}

impl Relay {
    pub fn parse(url: &str) -> Result<Relay, String> {
        let (host, token) = url
            .strip_prefix("http://")
            .and_then(|r| r.split_once('/'))
            .ok_or_else(|| format!("{url:?} is not a relay's address"))?;
        Ok(Relay {
            host: host.to_string(),
            token: token.to_string(),
        })
    }

    /// Run a command on the host and return its envelope, with what only the guest knows of the
    /// devices in it.
    pub fn envelope(&self, args: &[String]) -> Result<Value, String> {
        let mut envelope = self.post("cli", &json!(args))?;
        let wait = (args.first().is_some_and(|a| a == "plug")).then_some(BOUND);
        let Some(data) = envelope.get_mut("data") else {
            return Ok(envelope);
        };
        match data.get_mut("devices").and_then(Value::as_array_mut) {
            Some(devices) => devices.iter_mut().for_each(|d| describe(d, None)),
            None => describe(data, wait),
        }
        Ok(envelope)
    }

    /// Give the host this run's report.
    pub fn report(&self, report: &Value) -> Result<(), String> {
        self.post("report", report).map(|_| ())
    }

    fn post(&self, what: &str, body: &Value) -> Result<Value, String> {
        let failed = |e: std::io::Error| format!("the VM's host at {}: {e}", self.host);
        let mut stream = TcpStream::connect(&self.host).map_err(failed)?;
        let body = body.to_string();
        let head = format!("POST /{}/{what} HTTP/1.1\r\nHost: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", self.token, self.host, body.len());
        stream
            .write_all(head.as_bytes())
            .and_then(|_| stream.write_all(body.as_bytes()))
            .map_err(failed)?;
        let mut reply = Vec::new();
        stream.read_to_end(&mut reply).map_err(failed)?;
        let at = reply
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .ok_or("the VM's host sent no answer")?;
        serde_json::from_slice(&reply[at + 4..]).map_err(|e| {
            format!(
                "the VM's host answered {:?}: {e}",
                String::from_utf8_lossy(&reply)
            )
        })
    }
}

/// How long the guest's class driver has to bind a device just plugged: longer than a host's,
/// because a new guest installs each driver the first time.
const BOUND: Duration = Duration::from_secs(40);

#[cfg(windows)]
fn describe(device: &mut Value, wait: Option<Duration>) {
    let Ok(kind) = serde_json::from_value(device["kind"].clone()) else {
        return;
    };
    agent_hardware_windows::describe_in_guest(kind, &mut device["os"], wait);
}

#[cfg(not(windows))]
fn describe(_: &mut Value, _: Option<Duration>) {}

#[cfg(test)]
mod tests {
    use super::*;

    fn plugged(args: &[&str]) -> String {
        let mut args = words(args);
        into_guest(&mut args);
        args.join(" ")
    }

    #[test]
    fn plugs_go_into_the_guest() {
        assert_eq!(
            plugged(&["plug", "camera", "--via", "usb", "--id", "c"]),
            "plug camera --id c --vm guest"
        );
        assert_eq!(plugged(&["plug", "keyboard"]), "plug keyboard --vm guest");
        assert_eq!(
            plugged(&["plug", "keyboard", "--via", "bluetooth"]),
            "plug keyboard --via bluetooth"
        );
        assert_eq!(
            plugged(&["plug", "ble", "--gatt", "uart"]),
            "plug ble --gatt uart"
        );
    }

    #[test]
    fn a_probe_that_needs_the_c_runtime_is_refused() {
        let dir =
            std::env::temp_dir().join(format!("agent-hardware-probe-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let check = |body: &[u8]| {
            let path = dir.join("probe.exe");
            std::fs::write(&path, body).unwrap();
            guest_probe(Some(path))
        };
        assert!(check(b"MZ static").is_ok());
        assert!(check(b"MZ .. VCRUNTIME140.dll")
            .unwrap_err()
            .contains("Visual C++ runtime"));
        assert!(check(b"\x7fELF")
            .unwrap_err()
            .contains("not a Windows program"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_the_token_reaches_the_relay() {
        let (reports, reported) = mpsc::channel();
        let address = serve(
            Cli::find(Some(PathBuf::from("no-such-cli")), SESSION.into()),
            b"MZ".to_vec(),
            reports,
        )
        .unwrap();
        let relay = Relay::parse(&address.replace(HOST, "127.0.0.1")).unwrap();
        relay.report(&json!({ "ok": true })).unwrap();
        assert_eq!(reported.recv().unwrap(), json!({ "ok": true }));
        let stranger = Relay {
            token: "guess".into(),
            ..relay.clone()
        };
        assert!(stranger.report(&json!({})).is_err());
        let envelope = relay.envelope(&words(&["list"])).unwrap();
        assert_eq!(
            envelope["ok"], false,
            "a CLI that does not run is an error in the envelope: {envelope}"
        );
    }
}
