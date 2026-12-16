//! The `agent-hardware` command. It is a thin client: every device command is a [`Request`]
//! sent to the session's daemon (started on first use), which owns the devices, since a
//! virtual device lives exactly as long as the process holding it.
//!
//! [`Request`]: agent_hardware_core::Request

#[cfg(any(unix, windows))]
mod ble;
#[cfg(any(unix, windows))]
mod capture;
mod cli;
#[cfg(any(unix, windows))]
mod client;
#[cfg(any(unix, windows))]
mod daemon;
#[cfg(any(unix, windows))]
mod disk;
mod download;
#[cfg(any(unix, windows))]
mod feed;
#[cfg(any(unix, windows))]
mod gesture;
#[cfg(any(unix, windows))]
mod host;
mod install;
mod ledger;
mod mcp;
#[cfg(any(unix, windows))]
mod midi;
#[cfg(any(unix, windows))]
mod nat;
mod net;
#[cfg(any(unix, windows))]
mod paper;
#[cfg(any(unix, windows))]
mod paths;
#[cfg(any(unix, windows))]
mod script;
#[cfg(any(unix, windows))]
mod serial;
mod setup;
#[cfg(any(unix, windows))]
mod timeline;
mod uninstall;
#[cfg(any(unix, windows))]
mod vm;

use agent_hardware_core::{Envelope, Error};
use clap::Parser;
use cli::{Cli, Command, SkillsAction};
use std::io::{IsTerminal, Read, Write};

const GUIDE: &str = include_str!("../../../skills/agent-hardware/SKILL.md");
/// The guide's references, `skills get <topic>`: the files beside SKILL.md, for agents that
/// have only the binary.
const REFERENCES: [(&str, &str); 4] = [
    (
        "devices",
        include_str!("../../../skills/agent-hardware/references/devices.md"),
    ),
    (
        "backends",
        include_str!("../../../skills/agent-hardware/references/backends.md"),
    ),
    (
        "commands",
        include_str!("../../../skills/agent-hardware/references/commands.md"),
    ),
    (
        "development-builds",
        include_str!("../../../skills/agent-hardware/references/development-builds.md"),
    ),
];

fn main() {
    // The daemon's helpers for display configurations and modes (agent_hardware_macos::cg)
    // and cameras (agent_hardware_macos::cmio): not commands, so not in the CLI.
    #[cfg(target_os = "macos")]
    {
        let args: Vec<String> = std::env::args().collect();
        if args.len() == 3 && args[1] == agent_hardware_macos::cg::HELPER_ARG {
            std::process::exit(agent_hardware_macos::cg::helper_main(&args[2]));
        }
        if args.len() == 3 && args[1] == agent_hardware_macos::cg::MODES_ARG {
            std::process::exit(agent_hardware_macos::cg::modes_main(&args[2]));
        }
        if args.len() == 3 && args[1] == agent_hardware_macos::cmio::HELPER_ARG {
            std::process::exit(agent_hardware_macos::cmio::helper_main(&args[2]));
        }
        if args.len() == 2 && args[1] == agent_hardware_macos::netprefs::HELPER_ARG {
            std::process::exit(agent_hardware_macos::netprefs::helper_main());
        }
        if args.len() == 4 && args[1] == agent_hardware_macos::sysext::HELPER_ARG {
            std::process::exit(agent_hardware_macos::sysext::helper_main(
                &args[2], &args[3],
            ));
        }
    }
    let cli = match Cli::try_parse_from(cli::points_last(std::env::args_os().collect())) {
        Ok(cli) => cli,
        Err(e) => {
            use clap::error::ErrorKind;
            if matches!(
                e.kind(),
                ErrorKind::DisplayHelp
                    | ErrorKind::DisplayVersion
                    | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
            ) {
                e.exit();
            }
            print(
                &Envelope::err("cli", usage_error(&e)),
                std::io::stdout().is_terminal(),
            );
            std::process::exit(2);
        }
    };
    let pretty = cli.pretty || std::io::stdout().is_terminal();

    if matches!(cli.command, Command::Mcp) {
        std::process::exit(mcp::serve(&cli.session));
    }
    if matches!(cli.command, Command::Daemon) {
        #[cfg(any(unix, windows))]
        std::process::exit(daemon::run(&cli.session));
        #[cfg(not(any(unix, windows)))]
        std::process::exit(1);
    }
    if matches!(cli.command, Command::Broker) {
        // Returns when the service stops; an envelope only for a start by hand.
        #[cfg(windows)]
        let result = agent_hardware_windows::broker::run_service();
        #[cfg(not(windows))]
        let result: agent_hardware_core::Result<()> = Err(Error::new(
            agent_hardware_core::ErrorCode::Unsupported,
            "the broker is Windows' way to plug without an administrator; Linux has setup's group",
        ));
        if let Err(e) = result {
            print(&Envelope::err("broker", e), pretty);
            std::process::exit(1);
        }
        std::process::exit(0);
    }

    let envelope = run(&cli);
    print(&envelope, pretty);
    std::process::exit(if envelope.ok { 0 } else { 1 });
}

fn run(cli: &Cli) -> Envelope {
    let stdin_text = match &cli.command {
        Command::Type { stdin: true, .. } | Command::Batch { commands: None, .. } => {
            let mut text = String::new();
            if let Err(e) = std::io::stdin().read_to_string(&mut text) {
                return Envelope::err(cli.command.name(), Error::from_io("reading stdin", &e));
            }
            Some(text)
        }
        _ => None,
    };
    execute(&cli.command, &cli.session, stdin_text)
}

/// A clap error as an INVALID_ARGS error: its first line, and the whole as `usage`.
fn usage_error(e: &clap::Error) -> Error {
    let message = e.to_string();
    let first = message
        .lines()
        .next()
        .unwrap_or("invalid arguments")
        .trim_start_matches("error: ")
        .to_string();
    Error::invalid(first).with_details(serde_json::json!({ "usage": message }))
}

/// One command from its words as on the command line, without the program name
/// (`["press", "kbd1", "enter"]`), for `batch` and `mcp`.
pub fn parse_words(words: &[String]) -> Result<Command, Error> {
    let mut args: Vec<std::ffi::OsString> = vec!["agent-hardware".into()];
    args.extend(words.iter().map(Into::into));
    Cli::try_parse_from(cli::points_last(args))
        .map(|cli| cli.command)
        .map_err(|e| usage_error(&e))
}

/// Carry out one command in `session` and return its envelope. `stdin_text` is the text of
/// `type --stdin`, or the commands of a `batch` given none.
pub fn execute(command: &Command, session: &str, stdin_text: Option<String>) -> Envelope {
    let name = command.name();
    match command {
        Command::Setup { print, pcsc } => return setup::run(*print, *pcsc),
        Command::Install { names, print } => return install::run(names, *print),
        Command::Teardown { print } => return setup::teardown(*print),
        Command::Uninstall { names, print } => return uninstall::run(names, *print),
        Command::Skills {
            action: SkillsAction::Get { topic },
        } => {
            let Some(topic) = topic else {
                let topics: Vec<&str> = REFERENCES.iter().map(|(t, _)| *t).collect();
                return Envelope::ok(
                    name,
                    serde_json::json!({ "name": "agent-hardware", "content": GUIDE, "topics": topics }),
                );
            };
            // clap admits only the topics REFERENCES has.
            let content = REFERENCES
                .iter()
                .find(|(t, _)| t == topic)
                .map_or("", |(_, c)| *c);
            return Envelope::ok(
                name,
                serde_json::json!({ "name": "agent-hardware", "topic": topic, "content": content }),
            );
        }
        Command::Mcp | Command::Daemon | Command::Broker => {
            return Envelope::err(
                name,
                Error::invalid(format!(
                    "`{name}` is a server of its own, not a step of another command"
                )),
            );
        }
        _ => {}
    }

    #[cfg(any(unix, windows))]
    {
        match command {
            Command::Wait {
                target,
                until,
                timeout_ms,
                interval_ms,
            } => {
                return script::wait(session, target, until.as_deref(), *timeout_ms, *interval_ms);
            }
            Command::Batch { commands, bail } => {
                return match commands.clone().or(stdin_text) {
                    Some(json) => script::batch(session, &json, *bail),
                    None => Envelope::err(
                        name,
                        Error::invalid(
                            "batch needs a JSON array of commands, as an argument or on stdin",
                        ),
                    ),
                };
            }
            _ => {}
        }
        let Some(request) = command.request(stdin_text) else {
            return Envelope::err(name, Error::internal("command has no request"));
        };
        let mut envelope = client::send(session, &request);
        envelope.command = name.to_string();
        envelope
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (session, stdin_text);
        Envelope::err(
            name,
            Error::new(agent_hardware_core::ErrorCode::Unsupported, "agent-hardware does not support this OS yet; Linux is first, then Windows and macOS")
                .with_fix("Run it inside WSL2 or a Linux VM for now"),
        )
    }
}

fn print(envelope: &Envelope, pretty: bool) {
    let json = if pretty {
        serde_json::to_string_pretty(envelope)
    } else {
        serde_json::to_string(envelope)
    };
    let mut out = std::io::stdout().lock();
    let _ = writeln!(
        out,
        "{}",
        json.unwrap_or_else(|e| format!(r#"{{"ok":false,"error":"{e}"}}"#))
    );
}
