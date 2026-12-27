//! The session's timeline: what the OS did to each device and what the agent did, in order,
//! with times. `get` shows a device's state now; the timeline shows how it got there, so a
//! rumble that started and stopped between two `get`s, or the moment an app opened a port
//! after a keypress, is still there to see.
//!
//! The OS's side is sampled, not hooked: every [`PERIOD`] the daemon reads each device's
//! `observed` (the same view `get` shows, for every backend alike) and logs each value that
//! changed. A change that comes and goes within one period can be missed. Values that only
//! count progress (bytes, frames, reports) change all the time and say nothing new, so they
//! are left out; `get` has them.

use agent_hardware_core::{Request, Result};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// How often the OS's side is sampled.
pub const PERIOD: Duration = Duration::from_millis(20);
/// Entries kept; older ones are dropped first.
const CAPACITY: usize = 10_000;
/// Longest string kept in an agent entry's arguments (a long `type` or `send`).
const MAX_TEXT: usize = 200;

/// Keys of `observed` left out, at any depth: ones that count progress rather than say what
/// the OS did (counters, levels and clocks that move while a device simply works, and the GPS
/// fix, which moves along the route the agent gave it), and `line_coding`, which `line` says
/// in one value.
const LEFT_OUT: &[&str] = &[
    "reports_delivered",
    "frames_sent",
    "ms_sent",
    "ms_received",
    "level_dbfs",
    "played_ms",
    "recording",
    "bytes_read",
    "bytes_written",
    "received",
    "unread",
    "dropped",
    "delivered",
    "pending",
    "notices_pending",
    "updates",
    "bytes",
    "ms_since_update",
    "last_update_rect",
    "epochs",
    "position",
    "polls",
    "messages",
    "apdus",
    "recent",
    "line_coding",
    "requests",
    // A network adapter's frame and byte counts, and the connections open at the moment.
    "traffic",
    "connections",
    // A Bluetooth adapter's count of HCI commands.
    "commands",
    // A 3D printer's temperatures, head and what its print has come to: they move all the time
    // it works. Its states and targets are logged.
    "celsius",
    "head",
    "progress",
    "lines",
    "layers",
    "size_mm",
    "filament_mm",
    "seconds",
    "not_laid",
    "clipped_moves",
];

pub struct Timeline {
    start: Instant,
    start_unix_ms: u64,
    entries: VecDeque<Value>,
    next: u64,
    /// The last sample of each device's `observed`, flattened to paths.
    last: HashMap<String, BTreeMap<String, Value>>,
}

impl Default for Timeline {
    fn default() -> Self {
        Timeline {
            start: Instant::now(),
            start_unix_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0),
            entries: VecDeque::new(),
            next: 1,
            last: HashMap::new(),
        }
    }
}

/// `observed` as `path -> value` for its leaves, without the progress keys. Arrays are leaves.
fn flatten(v: &Value) -> BTreeMap<String, Value> {
    fn walk(v: &Value, prefix: &str, out: &mut BTreeMap<String, Value>) {
        match v {
            Value::Object(map) => {
                for (k, v) in map {
                    if LEFT_OUT.contains(&k.as_str()) {
                        continue;
                    }
                    let path = if prefix.is_empty() {
                        k.clone()
                    } else {
                        format!("{prefix}.{k}")
                    };
                    walk(v, &path, out);
                }
            }
            _ if prefix.is_empty() => {}
            leaf => {
                out.insert(prefix.to_string(), leaf.clone());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(v, "", &mut out);
    out
}

/// Shorten long strings, so one `type` of a page of text doesn't fill the timeline.
fn clip(v: Value) -> Value {
    match v {
        Value::String(s) if s.chars().count() > MAX_TEXT => {
            Value::String(format!("{}…", s.chars().take(MAX_TEXT).collect::<String>()))
        }
        Value::Array(a) => Value::Array(a.into_iter().map(clip).collect()),
        Value::Object(m) => Value::Object(m.into_iter().map(|(k, v)| (k, clip(v))).collect()),
        other => other,
    }
}

/// The device an agent's request acts on, if it is one the timeline logs: commands that
/// change what a device does or reports, not the ones that only read it. Plug is logged once
/// it has an id.
pub fn acts_on(request: &Request) -> Option<&str> {
    match request {
        Request::Unplug { device, .. } => device.as_deref(),
        Request::Press { device, .. }
        | Request::Hold { device, .. }
        | Request::Release { device, .. }
        | Request::Type { device, .. }
        | Request::Move { device, .. }
        | Request::Scroll { device, .. }
        | Request::Stick { device, .. }
        | Request::Trigger { device, .. }
        | Request::Feed { device, .. }
        | Request::Record { device, .. }
        | Request::Send { device, .. }
        | Request::Signal { device, .. }
        | Request::Approve { device, .. }
        | Request::Tap { device, .. }
        | Request::Swipe { device, .. }
        | Request::Pinch { device, .. }
        | Request::Touch { device, .. }
        | Request::Pen { device, .. }
        | Request::Position { device, .. }
        | Request::Sensor { device, .. }
        | Request::Battery { device, .. }
        | Request::Wear { device, .. }
        | Request::Card { device, .. }
        | Request::Printer { device, .. }
        | Request::Printer3d { device, .. }
        | Request::Midi { device, .. }
        | Request::Play { device, .. }
        | Request::Scanner { device, .. }
        | Request::Network { device, .. }
        | Request::Ble { device, .. }
        | Request::Load { device, .. }
        | Request::Configure { device, .. } => Some(device),
        Request::Status
        | Request::Plug { .. }
        | Request::List
        | Request::Get { .. }
        | Request::Files { .. }
        | Request::Jobs { .. }
        | Request::Scans { .. }
        | Request::Read { .. }
        | Request::Expect { .. }
        | Request::Screenshot { .. }
        | Request::Timeline { .. }
        | Request::VmStart { .. }
        | Request::VmStop { .. }
        | Request::VmList
        | Request::VmGet { .. }
        | Request::VmWait { .. }
        | Request::VmExec { .. }
        | Request::VmScreenshot { .. }
        | Request::HostAudio
        | Request::HostDisplays
        | Request::Stop => None,
    }
}

impl Timeline {
    fn now_ms(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }

    fn push(&mut self, mut entry: Value) -> u64 {
        let seq = self.next;
        self.next += 1;
        entry["seq"] = json!(seq);
        if entry.get("ms").is_none() {
            entry["ms"] = json!(self.now_ms());
        }
        self.entries.push_back(entry);
        while self.entries.len() > CAPACITY {
            self.entries.pop_front();
        }
        seq
    }

    /// Log an agent's command as it starts, so what the OS does in answer comes after it.
    /// Returns its seq, for [`Timeline::finished`].
    pub fn agent(&mut self, device: &str, request: &Request) -> u64 {
        let mut args = match serde_json::to_value(request) {
            Ok(Value::Object(m)) => m,
            _ => Map::new(),
        };
        let command = args.remove("command").unwrap_or(Value::Null);
        args.remove("device");
        // Options left unset say nothing.
        args.retain(|_, v| !matches!(v, Value::Null | Value::Bool(false)));
        self.push(json!({ "device": device, "by": "agent", "command": command, "args": clip(Value::Object(args)) }))
    }

    /// Mark an agent's command as failed: it was logged as it started.
    pub fn finished(&mut self, seq: u64, result: &Result<Value>) {
        let Err(e) = result else { return };
        let front = self
            .entries
            .front()
            .and_then(|e| e["seq"].as_u64())
            .unwrap_or(seq);
        if let Some(entry) = seq
            .checked_sub(front)
            .and_then(|i| self.entries.get_mut(i as usize))
        {
            entry["error"] = json!(e.code);
        }
    }

    /// Log a plug once it has an id, and take what the OS had done by then as the device's
    /// starting point.
    pub fn plugged(&mut self, request: &Request, described: &Value) {
        let Some(id) = described["id"].as_str() else {
            return;
        };
        let mut args = match serde_json::to_value(request) {
            Ok(Value::Object(m)) => m,
            _ => Map::new(),
        };
        args.remove("command");
        args.retain(|_, v| !matches!(v, Value::Null | Value::Bool(false)));
        self.push(json!({ "device": id, "by": "agent", "command": "plug", "args": clip(Value::Object(args)) }));
        self.last
            .entry(id.to_string())
            .or_insert_with(|| flatten(&described["observed"]));
    }

    /// Compare each device's `observed` with its last sample and log what changed. Devices
    /// seen for the first time are only noted; devices gone are forgotten.
    pub fn sample(&mut self, devices: Vec<(String, Value)>) {
        let ms = self.now_ms();
        let present: Vec<String> = devices.iter().map(|(id, _)| id.clone()).collect();
        self.last.retain(|id, _| present.contains(id));
        for (id, observed) in devices {
            let now = flatten(&observed);
            let Some(before) = self.last.get(&id) else {
                self.last.insert(id, now);
                continue;
            };
            let paths: std::collections::BTreeSet<&String> =
                before.keys().chain(now.keys()).collect();
            let changes: Vec<Value> = paths
                .into_iter()
                .filter_map(|p| {
                    let (from, to) = (before.get(p).unwrap_or(&Value::Null), now.get(p).unwrap_or(&Value::Null));
                    (from != to).then(|| json!({ "device": id, "by": "os", "ms": ms, "path": p, "from": from, "to": to }))
                })
                .collect();
            for c in changes {
                self.push(c);
            }
            self.last.insert(id, now);
        }
    }

    /// Entries after `since` (a seq; 0 for all), for one device or all.
    pub fn read(&self, device: Option<&str>, since: u64) -> Value {
        let oldest = self
            .entries
            .front()
            .and_then(|e| e["seq"].as_u64())
            .unwrap_or(self.next);
        let entries: Vec<&Value> = self
            .entries
            .iter()
            .filter(|e| e["seq"].as_u64() > Some(since) && device.is_none_or(|d| e["device"] == d))
            .collect();
        let mut v = json!({
            "entries": entries,
            // Pass as --since to get only what comes after.
            "next": self.next - 1,
            "now_ms": self.now_ms(),
            "start_unix_ms": self.start_unix_ms,
        });
        if since + 1 < oldest {
            // Entries after `since` that were dropped to keep the newest.
            v["dropped"] = json!(oldest - since - 1);
        }
        v
    }

    /// Whether the timeline has anything about `device`, plugged or not.
    pub fn knows(&self, device: &str) -> bool {
        self.last.contains_key(device) || self.entries.iter().any(|e| e["device"] == device)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_hardware_core::Error;

    #[test]
    fn changes_are_logged_and_progress_is_not() {
        let mut t = Timeline::default();
        let obs = |caps: bool, reports: u64, rumble: Value| json!({ "configured": true, "reports_delivered": reports, "leds": { "caps_lock": caps }, "rumble": rumble });
        t.sample(vec![("kbd1".into(), obs(false, 0, Value::Null))]);
        assert!(
            t.read(None, 0)["entries"].as_array().unwrap().is_empty(),
            "the first sample is the starting point"
        );
        t.sample(vec![("kbd1".into(), obs(false, 5, Value::Null))]);
        assert!(
            t.read(None, 0)["entries"].as_array().unwrap().is_empty(),
            "a counter moving is not news"
        );
        t.sample(vec![(
            "kbd1".into(),
            obs(true, 9, json!({ "left": 0.5, "right": 0.25 })),
        )]);
        let got = t.read(None, 0);
        let entries = got["entries"].as_array().unwrap();
        let paths: Vec<_> = entries
            .iter()
            .map(|e| {
                (
                    e["path"].as_str().unwrap(),
                    e["from"].clone(),
                    e["to"].clone(),
                )
            })
            .collect();
        assert_eq!(
            paths,
            [
                ("leds.caps_lock", json!(false), json!(true)),
                ("rumble.left", Value::Null, json!(0.5)),
                ("rumble.right", Value::Null, json!(0.25))
            ]
        );
        assert_eq!(
            (entries[0]["by"].as_str(), got["next"].as_u64()),
            (Some("os"), Some(3))
        );
        assert!(t.read(None, 3)["entries"].as_array().unwrap().is_empty());
        // A device that goes is forgotten; one that comes back starts afresh.
        t.sample(vec![]);
        t.sample(vec![("kbd1".into(), obs(false, 0, Value::Null))]);
        assert_eq!(t.read(None, 3)["entries"].as_array().unwrap().len(), 0);
    }

    #[test]
    fn agent_commands_are_logged_as_they_start() {
        let mut t = Timeline::default();
        let press: Request = serde_json::from_value(json!({ "command": "press", "device": "kbd1", "target": "capslock", "hold_ms": 50, "count": 1 })).unwrap();
        assert_eq!(acts_on(&press), Some("kbd1"));
        let seq = t.agent("kbd1", &press);
        t.finished(seq, &Err(Error::invalid("no")));
        let e = &t.read(Some("kbd1"), 0)["entries"][0];
        assert_eq!(
            (
                e["command"].as_str(),
                e["args"]["target"].as_str(),
                e["error"].as_str()
            ),
            (Some("press"), Some("capslock"), Some("INVALID_ARGS"))
        );
        assert!(e["args"].get("device").is_none());
        assert!(t.read(Some("mouse1"), 0)["entries"]
            .as_array()
            .unwrap()
            .is_empty());
    }

    #[test]
    fn the_oldest_entries_make_way() {
        let mut t = Timeline::default();
        for i in 0..CAPACITY + 5 {
            t.sample(vec![("pad1".into(), json!({ "led": i }))]);
        }
        let got = t.read(None, 0);
        assert_eq!(
            (
                got["entries"].as_array().unwrap().len(),
                got["dropped"].as_u64()
            ),
            (CAPACITY, Some(4))
        );
    }
}
