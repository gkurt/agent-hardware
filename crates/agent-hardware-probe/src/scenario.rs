//! Scenarios: what to plug and drive, and what the page must then report. They are data
//! (`scenarios/*.json`, built into the binary) so every platform runs the same ones.

use serde::Deserialize;
use serde_json::{Map, Value};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scenario {
    pub name: String,
    pub about: String,
    /// The device kind under test. The scenario runs once per available backend (`--via`)
    /// for this kind, unless `via` narrows them.
    pub kind: String,
    #[serde(default)]
    pub via: Vec<String>,
    /// Environments where the scenario cannot work, with why: `windows`, `linux`, `macos`,
    /// `wsl`, `guest`, `host`, or one of those and a backend (`wsl:usb`) where only that backend
    /// cannot.
    #[serde(default)]
    pub skip: Map<String, Value>,
    /// The device must be the only way to the internet: `guest` turns the guest's own network
    /// card off for it. Nothing does that to a computer, so such a scenario skips `host`.
    #[serde(default)]
    pub only_network: bool,
    pub steps: Vec<Step>,
}

/// One step: exactly one of `plug`, `run`, `page`, `native`, `expect` or `restart_browser`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    /// Plug a device of this kind; the kind under test gets the run's `--via`.
    pub plug: Option<String>,
    /// The name later steps use for what this step returned: for `plug`, `$name` is the
    /// device's id and `$name.a.b` a field of what `plug` returned; for `run`, `$name.a.b`
    /// is a field of the command's data; for `page`, of the page's `done` event
    /// (`$name.result.x`).
    #[serde(rename = "as")]
    pub alias: Option<String>,
    /// More arguments for `plug`; `{run}` in one becomes a word unique to the run.
    #[serde(default)]
    pub args: Vec<String>,
    /// An agent-hardware command, without `--session`.
    pub run: Option<Vec<Value>>,
    /// For a `run` or `native`: a pattern what it returned must match.
    pub check: Option<Value>,
    /// A command for the page (`{"do": ...}`); the step waits for the page to finish it.
    pub page: Option<Value>,
    /// A check from a native app's side (`{"do": ...}`, see native.rs), run in this process.
    pub native: Option<Value>,
    /// A pattern an event from the page must match, after the last plug, run or page step.
    pub expect: Option<Value>,
    /// Close the browser and open a new one, saying why: for state a browser takes in once
    /// (devices it found at start) or keeps from an earlier scenario.
    pub restart_browser: Option<String>,
    pub timeout_ms: Option<u64>,
    /// What a failure of this step most likely means, added to its message.
    pub hint: Option<String>,
    /// For an `expect`: how many times to try, re-running the last `run` step before each
    /// retry; for a `run` or `native` step, how many times to run it until its `check`
    /// matches (default 1).
    pub tries: Option<u32>,
    /// Do this step only where one of these environment tags applies (`linux`, or a tag
    /// and a backend: `linux:usb`), for a workaround one platform needs and another is
    /// harmed by; elsewhere the step is passed over.
    #[serde(default)]
    pub only: Vec<String>,
}

macro_rules! scenarios {
    ($($file:literal),* $(,)?) => {
        &[$(($file, include_str!(concat!("../scenarios/", $file)))),*]
    };
}

const FILES: &[(&str, &str)] = scenarios![
    "keyboard-text.json",
    "keyboard-modifiers.json",
    "mouse.json",
    "mouse-absolute.json",
    "gamepad.json",
    "gamepad-xinput.json",
    "gamepad-xinput-native.json",
    "gamepad-xbox-series.json",
    "gamepad-dualsense.json",
    "camera.json",
    "microphone.json",
    "speaker.json",
    "headset.json",
    "touchscreen.json",
    "pen.json",
    "sensors.json",
    "battery.json",
    "battery-native.json",
    "security-key.json",
    "serial.json",
    "serial-lines.json",
    "gps.json",
    "storage.json",
    "smartcard.json",
    "printer.json",
    "printer3d.json",
    "printer3d-network.json",
    "midi.json",
    "scanner.json",
    "network.json",
    "network-portal.json",
    "network-portal-window.json",
    "ble.json",
    "ble-hid.json",
    "display.json",
];

/// The built-in scenarios.
impl Scenario {
    /// Whether it needs the page: a browser is launched only for those that do.
    pub fn uses_page(&self) -> bool {
        self.steps
            .iter()
            .any(|s| s.page.is_some() || s.expect.is_some() || s.restart_browser.is_some())
    }
}

/// The built-in scenarios.
pub fn all() -> Result<Vec<Scenario>, String> {
    FILES.iter().map(|(file, text)| parse(file, text)).collect()
}

/// The scenarios named in `only`, or all of them if it names none.
pub fn select(mut all: Vec<Scenario>, only: &[String]) -> Result<Vec<Scenario>, String> {
    if only.is_empty() {
        return Ok(all);
    }
    let unknown: Vec<&String> = only
        .iter()
        .filter(|o| !all.iter().any(|s| &s.name == *o))
        .collect();
    if !unknown.is_empty() {
        return Err(format!(
            "no scenario named {unknown:?}; `agent-hardware-probe list` lists them"
        ));
    }
    all.retain(|s| only.contains(&s.name));
    Ok(all)
}

/// A scenario from a file, for writing a new one without rebuilding.
pub fn load(path: &std::path::Path) -> Result<Scenario, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    parse(&path.display().to_string(), &text)
}

fn parse(file: &str, text: &str) -> Result<Scenario, String> {
    let s: Scenario = serde_json::from_str(text).map_err(|e| format!("{file}: {e}"))?;
    for (i, step) in s.steps.iter().enumerate() {
        let set = [
            step.plug.is_some(),
            step.run.is_some(),
            step.page.is_some(),
            step.native.is_some(),
            step.expect.is_some(),
            step.restart_browser.is_some(),
        ];
        if set.iter().filter(|b| **b).count() != 1 {
            return Err(format!("{file}: step {} must have exactly one of plug, run, page, native, expect, restart_browser", i + 1));
        }
    }
    Ok(s)
}

/// Replace `$alias` and `$alias.path` strings with the plugged device's id or field.
/// `$alias.path|other.path` is the first of the device's fields that is there, for what
/// backends report in different places (a reader's name: `$card.os.reader|name`). A missing
/// field becomes null; a string naming no alias stays as it is.
pub fn substitute(value: &Value, devices: &Map<String, Value>) -> Value {
    match value {
        Value::String(s) => {
            let Some(rest) = s.strip_prefix('$') else {
                return value.clone();
            };
            let (alias, paths) = rest
                .split_once('.')
                .map_or((rest, None), |(a, p)| (a, Some(p)));
            let Some(device) = devices.get(alias) else {
                return value.clone();
            };
            let Some(paths) = paths else {
                return device["id"].clone();
            };
            paths
                .split('|')
                .map(|path| field(device, path))
                .find(|v| !v.is_null())
                .unwrap_or(Value::Null)
        }
        Value::Array(items) => Value::Array(items.iter().map(|v| substitute(v, devices)).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), substitute(v, devices)))
                .collect(),
        ),
        _ => value.clone(),
    }
}

/// A device's field by its dotted path; a number picks an array's element:
/// `$disk.os.disks.0`.
fn field(device: &Value, path: &str) -> Value {
    let mut at = device;
    for key in path.split('.') {
        at = match (key.parse::<usize>(), at) {
            (Ok(i), Value::Array(items)) => items.get(i),
            _ => at.get(key),
        }
        .unwrap_or(&Value::Null);
    }
    at.clone()
}

/// Whether `value` matches `pattern`. An object matches when every key of the pattern
/// matches (other keys are ignored); an array element-wise. Operators, as a one-key object:
/// `$gt`/`$lt` (numbers), `$near: [target, tolerance]`, `$contains` (a substring, or an
/// array element matching), `$any: [patterns]`.
pub fn matches(pattern: &Value, value: &Value) -> bool {
    if let Value::Object(p) = pattern {
        if p.len() == 1 {
            let (op, arg) = p.iter().next().unwrap();
            let num = value.as_f64();
            match op.as_str() {
                "$gt" => return matches!((num, arg.as_f64()), (Some(v), Some(a)) if v > a),
                "$lt" => return matches!((num, arg.as_f64()), (Some(v), Some(a)) if v < a),
                "$near" => {
                    let (t, tol) = (
                        arg.get(0).and_then(Value::as_f64),
                        arg.get(1).and_then(Value::as_f64),
                    );
                    return matches!((num, t, tol), (Some(v), Some(t), Some(tol)) if (v - t).abs() <= tol);
                }
                "$contains" => {
                    return match (value, arg) {
                        (Value::String(v), Value::String(a)) => {
                            v.to_lowercase().contains(&a.to_lowercase())
                        }
                        (Value::Array(items), _) => items.iter().any(|item| matches(arg, item)),
                        _ => false,
                    };
                }
                "$any" => {
                    return arg
                        .as_array()
                        .is_some_and(|alts| alts.iter().any(|alt| matches(alt, value)))
                }
                _ => {}
            }
        }
        let Value::Object(v) = value else {
            return false;
        };
        return p
            .iter()
            .all(|(k, pv)| v.get(k).is_some_and(|vv| matches(pv, vv)));
    }
    match (pattern, value) {
        (Value::Array(p), Value::Array(v)) => {
            p.len() == v.len() && p.iter().zip(v).all(|(p, v)| matches(p, v))
        }
        (Value::Number(p), Value::Number(v)) => p.as_f64() == v.as_f64(),
        _ => pattern == value,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn every_scenario_parses() {
        let all = all().unwrap();
        assert_eq!(all.len(), FILES.len());
        for s in all.iter().filter(|s| s.only_network) {
            assert!(
                s.skip.contains_key("host"),
                "{} would leave this computer's own network on",
                s.name
            );
        }
    }

    #[test]
    fn patterns() {
        let ev = json!({"type": "gamepad", "id": "agent-hardware (Vendor: 1209)", "pressed": [0, 3], "axes": [0.99, -1.0], "n": 5});
        assert!(matches(&json!({"type": "gamepad"}), &ev));
        assert!(matches(&json!({"id": {"$contains": "VENDOR: 1209"}}), &ev));
        assert!(matches(&json!({"pressed": {"$contains": 3}}), &ev));
        assert!(matches(
            &json!({"axes": [{"$near": [1, 0.05]}, {"$lt": -0.9}]}),
            &ev
        ));
        assert!(matches(&json!({"n": 5.0}), &ev));
        assert!(matches(&json!({"n": {"$any": [1, {"$gt": 4}]}}), &ev));
        assert!(!matches(&json!({"pressed": [0]}), &ev));
        assert!(!matches(&json!({"missing": null}), &ev));
        assert!(!matches(&json!({"n": {"$gt": 5}}), &ev));
    }

    #[test]
    fn substitution() {
        let mut devices = Map::new();
        devices.insert(
            "kbd".into(),
            json!({"id": "kbd1", "name": "agent-hardware Keyboard", "os": {"serial": "AH1"}}),
        );
        let step = json!([
            "type",
            "$kbd",
            "$kbd.os.serial",
            "$kbd.os.none",
            "$other",
            "plain"
        ]);
        assert_eq!(
            substitute(&step, &devices),
            json!(["type", "kbd1", "AH1", null, "$other", "plain"])
        );
        // The first field there: the name where os has no reader.
        assert_eq!(
            substitute(&json!("$kbd.os.reader|name"), &devices),
            json!("agent-hardware Keyboard")
        );
        assert_eq!(
            substitute(&json!("$kbd.os.serial|name"), &devices),
            json!("AH1")
        );
    }
}
