//! agent-hardware-probe: checks agent-hardware's devices from an app's side. A web page
//! reports what a browser sees (key events, pointer motion, the Gamepad API, camera frames,
//! microphone levels); the runner plugs and drives devices through the CLI, as an agent
//! would, and checks those reports against each scenario. The page is plain HTML and
//! JavaScript, so the same checks run on Linux, Windows and macOS.

mod browser;
mod native;
mod runner;
mod scenario;
mod server;

use clap::{Parser, Subcommand};
use serde_json::json;
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

#[derive(Parser)]
#[command(name = "agent-hardware-probe", version, about = "End-to-end checks for agent-hardware, from a browser's side")]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run scenarios: plug and drive devices, check what the page sees. Prints a line per
    /// run on stderr and a JSON report on stdout; exits 1 if any run failed.
    Run(RunArgs),
    /// Serve the page and print what it observes as JSON lines, to look at devices by hand.
    Serve {
        #[arg(long, default_value_t = 0)]
        port: u16,
        /// Also launch a browser on the page.
        #[arg(long)]
        open: bool,
        #[arg(long)]
        browser: Option<PathBuf>,
    },
    /// List the scenarios.
    List,
}

#[derive(clap::Args)]
struct RunArgs {
    /// Only scenarios with these names (repeatable).
    #[arg(long)]
    only: Vec<String>,
    /// Only these backends for the kind under test (repeatable), e.g. --via dshow.
    #[arg(long)]
    via: Vec<String>,
    /// The agent-hardware binary (default: beside this one, else on PATH).
    #[arg(long)]
    cli: Option<PathBuf>,
    /// The browser to launch (default: Chrome, Chromium or Edge).
    #[arg(long)]
    browser: Option<PathBuf>,
    /// Launch no browser: print the page's address and wait for one to open it.
    #[arg(long)]
    no_browser: bool,
    /// Port for the page (default: any free one).
    #[arg(long, default_value_t = 0)]
    port: u16,
    /// Scenario files to run instead of the built-in ones (repeatable).
    #[arg(long)]
    file: Vec<PathBuf>,
    /// Print each step as it runs.
    #[arg(long, short)]
    verbose: bool,
}

fn main() {
    browser::close_on_signals();
    let code = match Cli::parse().command {
        Cmd::List => list(),
        Cmd::Serve { port, open, browser } => serve(port, open, browser),
        Cmd::Run(args) => run(args),
    };
    std::process::exit(code);
}

fn list() -> i32 {
    match scenario::all() {
        Ok(all) => {
            for s in all {
                println!("{:<20} {:<11} {}", s.name, s.kind, s.about);
            }
            0
        }
        Err(e) => {
            eprintln!("{e}");
            2
        }
    }
}

fn listen(port: u16) -> Result<(Arc<server::Shared>, String, TcpListener), String> {
    let listener = TcpListener::bind(("127.0.0.1", port)).map_err(|e| format!("cannot listen on 127.0.0.1:{port}: {e}"))?;
    // localhost, not 127.0.0.1: WebAuthn takes no IP address as a site's id. Chrome resolves
    // localhost to loopback itself, trying 127.0.0.1 when ::1 refuses.
    let url = format!("http://localhost:{}/", listener.local_addr().map_err(|e| e.to_string())?.port());
    Ok((Arc::new(server::Shared::default()), url, listener))
}

fn serve(port: u16, open: bool, browser_path: Option<PathBuf>) -> i32 {
    let (shared, url, listener) = match listen(port) {
        Ok(x) => x,
        Err(e) => return fail(&e),
    };
    server::spawn(listener, shared, true);
    eprintln!("serving {url}");
    let _browser = if open {
        match browser::find(browser_path) {
            Some(exe) => match browser::Browser::launch(&exe, &url) {
                Ok(b) => Some(b),
                Err(e) => return fail(&format!("cannot launch {}: {e}", exe.display())),
            },
            None => return fail("no Chrome, Chromium or Edge found; pass --browser"),
        }
    } else {
        None
    };
    loop {
        std::thread::park();
    }
}

fn run(args: RunArgs) -> i32 {
    let RunArgs { only, via, cli, browser: browser_path, no_browser, port, file, verbose } = args;
    let loaded = if file.is_empty() { scenario::all() } else { file.iter().map(|f| scenario::load(f)).collect() };
    let mut scenarios = match loaded {
        Ok(all) => all,
        Err(e) => return fail(&e),
    };
    if !only.is_empty() {
        let unknown: Vec<&String> = only.iter().filter(|o| !scenarios.iter().any(|s| &s.name == *o)).collect();
        if !unknown.is_empty() {
            return fail(&format!("no scenario named {unknown:?}; `agent-hardware-probe list` lists them"));
        }
        scenarios.retain(|s| only.contains(&s.name));
    }

    let cli = runner::Cli::find(cli, format!("probe-{}", std::process::id()));
    let status = match cli.ok(&["status".to_string()]) {
        Ok(s) => s,
        Err(e) => return fail(&format!("{} status: {e}", cli.exe().display())),
    };
    let _ = cli.envelope(&["stop".to_string()]);
    let env = runner::environment();
    let (runs, skipped) = runner::plan(&scenarios, &status, &env, &via);

    let (shared, url, listener) = match listen(port) {
        Ok(x) => x,
        Err(e) => return fail(&e),
    };
    server::spawn(listener, shared.clone(), false);
    // Native-only scenarios (serial, storage, ...) need no browser.
    let needs_page = runs.iter().any(|r| r.scenario.uses_page());
    let exe = if no_browser || !needs_page {
        None
    } else {
        match browser::find(browser_path) {
            Some(exe) => Some(exe),
            None => return fail("no Chrome, Chromium or Edge found; pass --browser, or --no-browser and open the page yourself"),
        }
    };
    // (Re)launch the browser and wait for its page; with --no-browser, wait for someone to
    // open the page.
    let mut browser: Option<browser::Browser> = None;
    let launch = |browser: &mut Option<browser::Browser>| -> Result<serde_json::Value, String> {
        *browser = None; // the old one closes first
        let mark = shared.last_event();
        let wait = match &exe {
            Some(exe) => {
                *browser = Some(browser::Browser::launch(exe, &url).map_err(|e| format!("cannot launch {}: {e}", exe.display()))?);
                Duration::from_secs(60)
            }
            None => {
                eprintln!("open {url} in a browser on this machine");
                Duration::from_secs(600)
            }
        };
        runner::wait_ready(&shared, mark, wait).ok_or_else(|| format!("no page connected to {url} within {wait:?}"))
    };
    let page = if !needs_page {
        None
    } else {
        match launch(&mut browser) {
            Ok(p) => Some(p),
            Err(e) => return fail(&e),
        }
    };
    if let Some(p) = &page {
        eprintln!("page: {}", p["ua"].as_str().unwrap_or("?"));
        eprintln!("page: device pixel ratio {}, keyboard layout {}", p["device_pixel_ratio"], p["keyboard_layout"]);
    }

    let mut restart = || launch(&mut browser).map(|_| ());
    let report = runner::run_all(&runs, &skipped, &cli, &shared, &mut restart, verbose);
    let summary = json!({
        "ok": report.failed == 0,
        "environment": env,
        "platform": status["platform"],
        "browser": page.as_ref().map(|p| p["ua"].clone()),
        "results": report.results,
    });
    println!("{}", serde_json::to_string_pretty(&summary).unwrap());
    if report.failed == 0 { 0 } else { 1 }
}

fn fail(message: &str) -> i32 {
    eprintln!("agent-hardware-probe: {message}");
    2
}
