//! `agent-hardware mcp`: every command as a tool of a Model Context Protocol server, over
//! stdio (JSON-RPC 2.0, one message a line; MCP spec 2025-06-18, "Transports").
//!
//! The tools come from the CLI's own definitions: a tool per subcommand (`vm start` is
//! `vm_start`), a property per argument, so the two never drift apart. A call becomes the
//! command's words again and goes through the same parser and the same `execute`, and its
//! result is the command's envelope.

use crate::cli::Cli;
use clap::{ArgAction, CommandFactory};
use serde_json::{json, Map, Value};
use std::io::{BufRead, Write};

const PROTOCOL: &str = "2025-06-18";

/// Serve until stdin closes; the process's exit code.
pub fn serve(session: &str) -> i32 {
    let tools = tools();
    let stdin = std::io::stdin();
    let mut out = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { return 1 };
        if line.trim().is_empty() {
            continue;
        }
        if let Some(reply) = handle(&tools, session, &line) {
            if writeln!(out, "{reply}").and_then(|_| out.flush()).is_err() {
                return 1;
            }
        }
    }
    0
}

/// The reply to one message, or none for a notification.
fn handle(tools: &[Tool], session: &str, line: &str) -> Option<Value> {
    let message: Value = match serde_json::from_str(line) {
        Ok(m) => m,
        Err(e) => return Some(error(Value::Null, -32700, &format!("parse error: {e}"))),
    };
    // A notification (no id) gets no answer, whatever it is.
    let id = message.get("id")?.clone();
    let params = message.get("params").cloned().unwrap_or(Value::Null);
    let result = match message.get("method").and_then(Value::as_str).unwrap_or("") {
        "initialize" => {
            let asked = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or(PROTOCOL);
            json!({
                "protocolVersion": if ["2025-06-18", "2025-03-26", "2024-11-05"].contains(&asked) { asked } else { PROTOCOL },
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "agent-hardware", "version": env!("CARGO_PKG_VERSION") },
                "instructions": "Virtual hardware the OS treats as real: plug a device, then drive it by its id. \
                                 Call skills_get once for the guide. Every tool returns the command's JSON envelope.",
            })
        }
        "ping" => json!({}),
        "tools/list" => {
            json!({ "tools": tools.iter().map(|t| t.listing.clone()).collect::<Vec<_>>() })
        }
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let Some(tool) = tools.iter().find(|t| t.name == name) else {
                return Some(error(id, -32602, &format!("unknown tool '{name}'")));
            };
            let arguments = params.get("arguments").cloned().unwrap_or(json!({}));
            let envelope = match tool.words(&arguments).and_then(|w| crate::parse_words(&w)) {
                Ok(command) => crate::execute(&command, session, None),
                Err(e) => agent_hardware_core::Envelope::err(&tool.name, e),
            };
            let value = serde_json::to_value(&envelope).unwrap_or(Value::Null);
            json!({
                "content": [{ "type": "text", "text": value.to_string() }],
                "structuredContent": value,
                "isError": !envelope.ok,
            })
        }
        other => return Some(error(id, -32601, &format!("method '{other}' not found"))),
    };
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

fn error(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

/// A tool: its listing, and how its arguments become the command's words.
struct Tool {
    name: String,
    /// The subcommand's words: ["vm", "start"].
    path: Vec<String>,
    params: Vec<Param>,
    listing: Value,
}

struct Param {
    id: String,
    /// The option's name (`--hold-ms`), or none for a positional.
    long: Option<String>,
    /// Positional order.
    index: usize,
    kind: Kind,
    /// Taken after `--`, as `vm exec`'s program.
    last: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Flag,
    Bool,
    Integer,
    Number,
    Text,
    List,
}

/// One tool per subcommand that does something on its own.
fn tools() -> Vec<Tool> {
    let mut tools = Vec::new();
    let root = Cli::command();
    for command in root.get_subcommands() {
        let name = command.get_name();
        if command.is_hide_set() || name == "mcp" || name == "help" {
            continue;
        }
        if command.has_subcommands() {
            for sub in command.get_subcommands().filter(|s| s.get_name() != "help") {
                tools.push(tool(
                    vec![name.to_string(), sub.get_name().to_string()],
                    sub,
                ));
            }
        } else {
            tools.push(tool(vec![name.to_string()], command));
        }
    }
    tools
}

fn tool(path: Vec<String>, command: &clap::Command) -> Tool {
    let name = path.join("_");
    let mut params = Vec::new();
    let (mut properties, mut required) = (Map::new(), Vec::new());
    for arg in command.get_arguments() {
        let id = arg.get_id().as_str();
        // The server's own session, help, and stdin the server doesn't have.
        if arg.is_global_set() || matches!(id, "help" | "version" | "session" | "pretty" | "stdin")
        {
            continue;
        }
        let many = arg.get_num_args().is_some_and(|n| n.max_values() > 1)
            || matches!(arg.get_action(), ArgAction::Append);
        // What the argument parses to, by comparing its parser's output type with clap's own.
        let parser = arg.get_value_parser();
        let parses_as = |other: clap::builder::ValueParser| parser.type_id() == other.type_id();
        let kind = if matches!(arg.get_action(), ArgAction::SetTrue) {
            Kind::Flag
        } else if many {
            Kind::List
        } else if parses_as(clap::builder::ValueParser::bool()) {
            Kind::Bool
        } else if [
            clap::value_parser!(u8).into(),
            clap::value_parser!(u16).into(),
            clap::value_parser!(u32).into(),
            clap::value_parser!(u64).into(),
            clap::value_parser!(i32).into(),
            clap::value_parser!(usize).into(),
        ]
        .into_iter()
        .any(parses_as)
        {
            Kind::Integer
        } else if [
            clap::value_parser!(f32).into(),
            clap::value_parser!(f64).into(),
        ]
        .into_iter()
        .any(parses_as)
        {
            Kind::Number
        } else {
            Kind::Text
        };
        let mut schema = match kind {
            Kind::Flag | Kind::Bool => json!({ "type": "boolean" }),
            Kind::Integer => json!({ "type": "integer" }),
            Kind::Number => json!({ "type": "number" }),
            Kind::Text => json!({ "type": "string" }),
            Kind::List => json!({ "type": "array", "items": { "type": "string" } }),
        };
        let help = arg
            .get_long_help()
            .or(arg.get_help())
            .map(|h| h.to_string())
            .unwrap_or_default();
        if !help.is_empty() {
            schema["description"] = json!(help.split_whitespace().collect::<Vec<_>>().join(" "));
        }
        let defaults: Vec<String> = arg
            .get_default_values()
            .iter()
            .map(|v| v.to_string_lossy().into_owned())
            .collect();
        if let [default] = defaults.as_slice() {
            if kind != Kind::Flag {
                schema["default"] = match kind {
                    Kind::Integer => default
                        .parse::<i64>()
                        .map(Value::from)
                        .unwrap_or(json!(default)),
                    Kind::Number => default
                        .parse::<f64>()
                        .map(Value::from)
                        .unwrap_or(json!(default)),
                    _ => json!(default),
                };
            }
        }
        if arg.is_required_set() {
            required.push(id.to_string());
        }
        properties.insert(id.to_string(), schema);
        params.push(Param {
            id: id.to_string(),
            long: arg.get_long().map(str::to_string),
            index: arg.get_index().unwrap_or(usize::MAX),
            kind,
            last: arg.is_last_set(),
        });
    }
    let about = command
        .get_long_about()
        .or(command.get_about())
        .map(|a| a.to_string())
        .unwrap_or_default();
    let listing = json!({
        "name": name,
        "description": about.split_whitespace().collect::<Vec<_>>().join(" "),
        "inputSchema": { "type": "object", "properties": properties, "required": required, "additionalProperties": false },
    });
    Tool {
        name,
        path,
        params,
        listing,
    }
}

impl Tool {
    /// The command line a call stands for: the subcommand, its options, then its positionals
    /// after `--`, so a value starting with a hyphen (a negative number, a southern
    /// latitude) is never read as an option.
    fn words(&self, arguments: &Value) -> Result<Vec<String>, agent_hardware_core::Error> {
        let invalid = |m: String| agent_hardware_core::Error::invalid(m);
        let arguments = arguments
            .as_object()
            .ok_or_else(|| invalid("arguments must be an object".into()))?;
        if let Some(unknown) = arguments
            .keys()
            .find(|k| !self.params.iter().any(|p| &p.id == *k))
        {
            return Err(invalid(format!(
                "{} takes no argument '{unknown}'",
                self.name
            )));
        }
        let text = |p: &Param, v: &Value| -> Result<String, agent_hardware_core::Error> {
            match v {
                Value::String(s) => Ok(s.clone()),
                Value::Number(n) => Ok(n.to_string()),
                Value::Bool(b) => Ok(b.to_string()),
                _ => Err(invalid(format!("'{}' takes a string or a number", p.id))),
            }
        };
        let mut words = self.path.clone();
        let (mut positionals, mut last) = (Vec::new(), Vec::new());
        let mut ordered: Vec<&Param> = self.params.iter().collect();
        ordered.sort_by_key(|p| p.index);
        for p in ordered {
            let Some(value) = arguments.get(&p.id).filter(|v| !v.is_null()) else {
                continue;
            };
            let values = match (p.kind, value) {
                (Kind::Flag, Value::Bool(true)) => {
                    words.push(format!("--{}", p.long.as_deref().unwrap_or(&p.id)));
                    continue;
                }
                (Kind::Flag, Value::Bool(false)) => continue,
                (Kind::Flag, _) => return Err(invalid(format!("'{}' is true or false", p.id))),
                (Kind::List, Value::Array(items)) => items
                    .iter()
                    .map(|v| text(p, v))
                    .collect::<Result<Vec<_>, _>>()?,
                (_, v) => vec![text(p, v)?],
            };
            match &p.long {
                Some(long) => values
                    .into_iter()
                    .for_each(|v| words.extend([format!("--{long}"), v])),
                None if p.last => last.extend(values),
                None => positionals.extend(values),
            }
        }
        // A program after `--` (`vm exec`) follows the other positionals, outside the `--`.
        if last.is_empty() {
            if !positionals.is_empty() {
                words.push("--".into());
                words.extend(positionals);
            }
        } else {
            words.extend(positionals);
            words.push("--".into());
            words.extend(last);
        }
        Ok(words)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find<'a>(tools: &'a [Tool], name: &str) -> &'a Tool {
        tools
            .iter()
            .find(|t| t.name == name)
            .unwrap_or_else(|| panic!("no tool {name}"))
    }

    #[test]
    fn every_command_is_a_tool_with_typed_arguments() {
        let tools = tools();
        for name in [
            "status",
            "plug",
            "press",
            "type",
            "move",
            "position",
            "vm_start",
            "vm_exec",
            "skills_get",
            "wait",
            "batch",
            "screenshot",
        ] {
            find(&tools, name);
        }
        assert!(!tools
            .iter()
            .any(|t| ["daemon", "mcp", "help", "vm_help"].contains(&t.name.as_str())));
        let press = &find(&tools, "press").listing["inputSchema"];
        assert_eq!(press["required"], json!(["device", "target"]));
        assert_eq!(
            (
                press["properties"]["hold_ms"]["type"].as_str(),
                press["properties"]["hold_ms"]["default"].as_i64()
            ),
            (Some("integer"), Some(30))
        );
        let plug = &find(&tools, "plug").listing["inputSchema"]["properties"];
        assert_eq!(
            (
                plug["read_only"]["type"].as_str(),
                plug["kind"]["type"].as_str()
            ),
            (Some("boolean"), Some("string"))
        );
        assert_eq!(
            find(&tools, "stick").listing["inputSchema"]["properties"]["x"]["type"],
            "number"
        );
        assert_eq!(
            find(&tools, "pen").listing["inputSchema"]["properties"]["barrel"]["type"],
            "boolean"
        );
        assert!(find(&tools, "type").listing["inputSchema"]["properties"]
            .get("stdin")
            .is_none());
    }

    #[test]
    fn calls_become_the_commands_they_stand_for() {
        let tools = tools();
        let parsed = |name: &str, args: Value| {
            crate::parse_words(&find(&tools, name).words(&args).unwrap()).map(|c| format!("{c:?}"))
        };
        let moved = parsed("move", json!({ "device": "mouse1", "dx": -40, "dy": 12 })).unwrap();
        assert!(
            moved.contains("dx: Some(-40)")
                && moved.contains("dy: Some(12)")
                && moved.contains("to: None"),
            "{moved}"
        );
        let moved_to = parsed("move", json!({ "device": "mouse2", "to": "0.5,0.25" })).unwrap();
        assert!(
            moved_to.contains("dx: None") && moved_to.contains("to: Some([0.5, 0.25])"),
            "{moved_to}"
        );
        let position = parsed(
            "position",
            json!({ "device": "gps1", "points": ["-33.86,151.21"], "alt": 4 }),
        )
        .unwrap();
        assert!(
            position.contains("-33.86,151.21") && position.contains("alt: Some(4.0)"),
            "{position}"
        );
        let exec = parsed(
            "vm_exec",
            json!({ "name": "vm1", "command": ["ls", "-la"], "timeout_ms": 5000 }),
        )
        .unwrap();
        assert!(
            exec.contains("\"ls\", \"-la\"") && exec.contains("timeout_ms: 5000"),
            "{exec}"
        );
        let plug = parsed(
            "plug",
            json!({ "kind": "storage", "read_only": true, "size": "32M" }),
        )
        .unwrap();
        assert!(
            plug.contains("read_only: true") && plug.contains("Some(\"32M\")"),
            "{plug}"
        );
        let pen = parsed(
            "pen",
            json!({ "device": "pen1", "action": "down", "barrel": false }),
        )
        .unwrap();
        assert!(pen.contains("barrel: Some(false)"), "{pen}");
        assert!(find(&tools, "press")
            .words(&json!({ "device": "kbd1", "bogus": 1 }))
            .is_err());
        assert!(
            parsed("press", json!({ "device": "kbd1" })).is_err(),
            "a required argument missing"
        );
    }

    #[test]
    fn the_protocol_lists_and_answers() {
        let tools = tools();
        let init = handle(&tools, "x", r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#).unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
        assert!(handle(
            &tools,
            "x",
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#
        )
        .is_none());
        let list = handle(
            &tools,
            "x",
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
        )
        .unwrap();
        assert!(list["result"]["tools"].as_array().unwrap().len() > 30);
        let call = handle(&tools, "x", r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"press","arguments":{"device":"kbd1"}}}"#).unwrap();
        assert_eq!(
            (
                call["result"]["isError"].as_bool(),
                call["result"]["structuredContent"]["error"]["code"].as_str()
            ),
            (Some(true), Some("INVALID_ARGS"))
        );
        let skills = handle(&tools, "x", r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"skills_get","arguments":{}}}"#).unwrap();
        assert_eq!(skills["result"]["isError"], false);
        assert_eq!(
            handle(&tools, "x", r#"{"jsonrpc":"2.0","id":5,"method":"nope"}"#).unwrap()["error"]
                ["code"],
            -32601
        );
        assert_eq!(handle(&tools, "x", "{").unwrap()["error"]["code"], -32700);
    }
}
