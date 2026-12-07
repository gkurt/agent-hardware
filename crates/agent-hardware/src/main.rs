//! The `agent-hardware` command. It is a thin client: every device command is a [`Request`]
//! sent to the session's daemon (started on first use), which owns the devices, since a
//! virtual device lives exactly as long as the process holding it.
//!
//! [`Request`]: agent_hardware_core::Request

mod cli;
#[cfg(unix)]
mod client;
#[cfg(unix)]
mod daemon;
#[cfg(unix)]
mod disk;
#[cfg(unix)]
mod feed;
#[cfg(unix)]
mod gesture;
#[cfg(unix)]
mod paths;
#[cfg(unix)]
mod serial;
#[cfg(unix)]
mod vm;
mod setup;

use agent_hardware_core::{Envelope, Error};
use clap::Parser;
use cli::{Cli, Command, SkillsAction};
use std::io::{IsTerminal, Read, Write};

const GUIDE: &str = include_str!("../../../skills/agent-hardware/SKILL.md");

fn main() {
    let cli = match Cli::try_parse_from(cli::points_last(std::env::args_os().collect())) {
        Ok(cli) => cli,
        Err(e) => {
            use clap::error::ErrorKind;
            if matches!(e.kind(), ErrorKind::DisplayHelp | ErrorKind::DisplayVersion | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand) {
                e.exit();
            }
            let message = e.to_string();
            let first = message.lines().next().unwrap_or("invalid arguments").trim_start_matches("error: ").to_string();
            let error = Error::invalid(first).with_details(serde_json::json!({ "usage": message }));
            print(&Envelope::err("cli", error), std::io::stdout().is_terminal());
            std::process::exit(2);
        }
    };
    let pretty = cli.pretty || std::io::stdout().is_terminal();

    if matches!(cli.command, Command::Daemon) {
        #[cfg(unix)]
        std::process::exit(daemon::run(&cli.session));
        #[cfg(not(unix))]
        std::process::exit(1);
    }

    let envelope = run(&cli);
    print(&envelope, pretty);
    std::process::exit(if envelope.ok { 0 } else { 1 });
}

fn run(cli: &Cli) -> Envelope {
    let name = cli.command.name();
    match &cli.command {
        Command::Setup { print, pcsc } => return setup::run(*print, *pcsc),
        Command::Skills { action: SkillsAction::Get } => {
            return Envelope::ok(name, serde_json::json!({ "name": "agent-hardware", "content": GUIDE }));
        }
        _ => {}
    }

    let stdin_text = match &cli.command {
        Command::Type { stdin: true, .. } => {
            let mut text = String::new();
            if let Err(e) = std::io::stdin().read_to_string(&mut text) {
                return Envelope::err(name, Error::from_io("reading stdin", &e));
            }
            Some(text)
        }
        _ => None,
    };
    let Some(request) = cli.command.request(stdin_text) else {
        return Envelope::err(name, Error::internal("command has no request"));
    };

    #[cfg(unix)]
    {
        let mut envelope = client::send(&cli.session, &request);
        envelope.command = name.to_string();
        envelope
    }
    #[cfg(not(unix))]
    {
        let _ = request;
        Envelope::err(
            name,
            Error::new(agent_hardware_core::ErrorCode::Unsupported,"agent-hardware does not support this OS yet; Linux is first, then Windows and macOS")
                .with_fix("Run it inside WSL2 or a Linux VM for now"),
        )
    }
}

fn print(envelope: &Envelope, pretty: bool) {
    let json = if pretty { serde_json::to_string_pretty(envelope) } else { serde_json::to_string(envelope) };
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{}", json.unwrap_or_else(|e| format!(r#"{{"ok":false,"error":"{e}"}}"#)));
}
