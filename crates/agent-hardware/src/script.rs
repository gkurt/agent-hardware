//! `wait` and `batch`: commands the CLI carries out itself, out of the daemon's requests.

use crate::cli::Command;
use crate::client;
use agent_hardware_core::{Envelope, Error, ErrorCode, Request};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

/// The longest `wait` takes, as for the daemon's own waits: an agent that wants longer
/// waits again.
const MAX_WAIT_MS: u64 = 600_000;

/// `wait <ms>`, or `wait <device> --until <condition>`, looking at `get` every `interval_ms`.
pub fn wait(
    session: &str,
    target: &str,
    until: Option<&str>,
    timeout_ms: u64,
    interval_ms: u64,
) -> Envelope {
    let started = Instant::now();
    let envelope = |data: Value| Envelope::ok("wait", data);
    let fail = |e: Error| Envelope::err("wait", e);
    if timeout_ms > MAX_WAIT_MS {
        return fail(Error::invalid(format!(
            "--timeout-ms is at most {MAX_WAIT_MS}"
        )));
    }
    let Some(until) = until else {
        return match target.parse::<u64>() {
            Ok(ms) if ms <= MAX_WAIT_MS => {
                std::thread::sleep(Duration::from_millis(ms));
                envelope(json!({ "waited_ms": started.elapsed().as_millis() as u64 }))
            }
            Ok(_) => fail(Error::invalid(format!("a wait is at most {MAX_WAIT_MS} ms"))),
            Err(_) => fail(Error::invalid(format!("'{target}' is neither milliseconds nor, without --until, something to wait for"))
                .with_fix(format!("wait {target} --until <path>[=value], e.g. --until observed.on"))),
        };
    };
    let condition = match Condition::parse(until) {
        Ok(c) => c,
        Err(e) => return fail(e),
    };
    let last = loop {
        let got = client::send(
            session,
            &Request::Get {
                device: target.to_string(),
            },
        );
        let Some(data) = got.data.filter(|_| got.ok) else {
            return fail(
                got.error
                    .unwrap_or_else(|| Error::internal("get returned nothing")),
            );
        };
        let value = condition.lookup(&data).cloned().unwrap_or(Value::Null);
        if condition.holds(&value) {
            return envelope(
                json!({ "device": target, "until": until, "value": value, "waited_ms": started.elapsed().as_millis() as u64 }),
            );
        }
        if started.elapsed() >= Duration::from_millis(timeout_ms) {
            break value;
        }
        std::thread::sleep(Duration::from_millis(interval_ms.clamp(10, 10_000)));
    };
    fail(
        Error::new(
            ErrorCode::Timeout,
            format!(
                "{target}'s {} never became {until} in {timeout_ms} ms",
                condition.path.join(".")
            ),
        )
        .with_details(json!({ "value": last })),
    )
}

/// `path`, `path=value` or `path!=value`, over what `get` returns.
struct Condition {
    path: Vec<String>,
    test: Test,
}

enum Test {
    Set,
    Is(String),
    IsNot(String),
}

impl Condition {
    fn parse(text: &str) -> Result<Condition, Error> {
        let (path, test) = if let Some((p, v)) = text.split_once("!=") {
            (p, Test::IsNot(v.to_string()))
        } else if let Some((p, v)) = text.split_once('=') {
            (p, Test::Is(v.to_string()))
        } else {
            (text, Test::Set)
        };
        let path: Vec<String> = path.trim().split('.').map(str::to_string).collect();
        if path.iter().any(String::is_empty) {
            return Err(Error::invalid(format!("'{text}' is not a condition: a path like observed.mode, then =value or !=value if wanted")));
        }
        Ok(Condition { path, test })
    }

    /// The value at the path: object keys, and array indexes as numbers.
    fn lookup<'a>(&self, mut value: &'a Value) -> Option<&'a Value> {
        for step in &self.path {
            value = match value {
                Value::Array(items) => items.get(step.parse::<usize>().ok()?)?,
                other => other.get(step)?,
            };
        }
        Some(value)
    }

    fn holds(&self, value: &Value) -> bool {
        // A string compares as itself, anything else as its JSON (true, 3, null).
        let text = || match value {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        match &self.test {
            Test::Set => match value {
                Value::Null => false,
                Value::Bool(b) => *b,
                Value::Number(n) => n.as_f64() != Some(0.0),
                Value::String(s) => !s.is_empty(),
                Value::Array(a) => !a.is_empty(),
                Value::Object(o) => !o.is_empty(),
            },
            Test::Is(want) => text() == *want,
            Test::IsNot(want) => text() != *want,
        }
    }
}

/// Run each command of a JSON array, in order; with `bail`, stop at the first failure.
pub fn batch(session: &str, json: &str, bail: bool) -> Envelope {
    let commands: Vec<Vec<String>> =
        match serde_json::from_str(json) {
            Ok(c) => c,
            Err(e) => return Envelope::err(
                "batch",
                Error::invalid(format!(
                    "batch takes a JSON array of commands, each an array of words: {e}"
                ))
                .with_details(
                    json!({ "example": [["press", "kbd1", "ctrl+l"], ["type", "kbd1", "hello"]] }),
                ),
            ),
        };
    let mut results = Vec::new();
    let mut failed = None;
    for (i, words) in commands.iter().enumerate() {
        let envelope = match crate::parse_words(words) {
            Ok(Command::Batch { .. } | Command::Mcp | Command::Daemon) => Envelope::err(
                "batch",
                Error::invalid("a batch holds device commands, not batch, mcp or daemon"),
            ),
            Ok(Command::Type { stdin: true, .. }) => Envelope::err(
                "type",
                Error::invalid("type --stdin has no stdin in a batch: give the text"),
            ),
            Ok(command) => crate::execute(&command, session, None),
            Err(e) => Envelope::err(words.first().map(String::as_str).unwrap_or("batch"), e),
        };
        let ok = envelope.ok;
        if !ok && failed.is_none() {
            failed = Some((i, envelope.error.clone()));
        }
        results.push(envelope);
        if !ok && bail {
            break;
        }
    }
    let data = json!({ "results": results, "ran": results.len(), "of": commands.len() });
    match failed {
        None => Envelope::ok("batch", data),
        Some((i, error)) => {
            let first =
                error.unwrap_or_else(|| Error::internal("a command failed without an error"));
            let mut envelope = Envelope::err(
                "batch",
                Error::new(
                    first.code,
                    format!(
                        "command {} of {} failed: {}",
                        i + 1,
                        commands.len(),
                        first.message
                    ),
                )
                .with_details(json!({ "index": i })),
            );
            envelope.data = Some(data);
            envelope
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conditions_read_what_get_returns() {
        let got = json!({ "observed": { "mode": "1280x800@60", "on": true, "updates": 0, "leds": [false, true] }, "os": { "bound": null } });
        let holds = |text: &str| {
            let c = Condition::parse(text).unwrap();
            c.holds(&c.lookup(&got).cloned().unwrap_or(Value::Null))
        };
        assert!(
            holds("observed.mode=1280x800@60")
                && holds("observed.on")
                && holds("observed.on=true")
                && holds("observed.leds.1")
        );
        assert!(
            !holds("observed.updates")
                && !holds("os.bound")
                && !holds("observed.missing")
                && !holds("observed.leds.0")
        );
        assert!(
            holds("observed.mode!=1024x768@60")
                && holds("observed.updates=0")
                && !holds("observed.on!=true")
        );
        assert!(Condition::parse("observed..mode").is_err() && Condition::parse("=x").is_err());
    }
}
