//! GNOME's Mutter: `org.gnome.Mutter.DisplayConfig` on the session bus (Mutter's
//! `org.gnome.Mutter.DisplayConfig.xml`), spoken through systemd's `busctl`, whose `--json`
//! output this reads, as the `pulse` backend speaks to the sound server through `pactl`.
//!
//! `GetCurrentState` gives the monitors (each with its modes and the scales each supports)
//! and the logical monitors (a place, scale, transform and primary flag over one monitor, or
//! several that mirror each other). `ApplyMonitorsConfig` takes the whole set of logical
//! monitors back, with method 1, temporary: Mutter applies it without asking the user to
//! keep it, and writes nothing to `monitors.xml`. Mutter refuses a layout whose top-left
//! corner is not 0,0 or whose monitors do not touch.

use super::{edid, Output};
use agent_hardware_core::{Arrangement, Error, ErrorCode, Result};
use serde_json::Value;
use std::process::{Command, Stdio};

const DEST: &str = "org.gnome.Mutter.DisplayConfig";
const PATH: &str = "/org/gnome/Mutter/DisplayConfig";
/// `ApplyMonitorsConfig`'s method: 0 verify, 1 temporary, 2 persistent.
const TEMPORARY: &str = "1";
/// `layout-mode`: 1 logical (sizes divided by the scale), 2 physical.
const LOGICAL: u64 = 1;

fn busctl(args: &[&str]) -> std::result::Result<Value, String> {
    let out = Command::new("busctl")
        .args(["--user", "--json=short", "call"])
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("running busctl (systemd): {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "busctl {}: {}",
            args.get(3).unwrap_or(&""),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    if text.trim().is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(&text).map_err(|e| format!("busctl's output: {e}"))
}

fn failed(why: String) -> Error {
    Error::new(ErrorCode::BackendUnavailable, format!("mutter: {why}"))
}

/// Whether Mutter's DisplayConfig is on the session bus.
pub(super) fn present() -> bool {
    busctl(&[
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "NameHasOwner",
        "s",
        DEST,
    ])
    .is_ok_and(|v| v["data"][0].as_bool() == Some(true))
}

/// Whether Mutter lays monitors out in logical pixels, so a scale changes their size.
pub(super) fn logical_layout() -> bool {
    state().is_ok_and(|s| s.layout_mode == LOGICAL)
}

#[derive(Debug, Clone, PartialEq)]
struct MutterMode {
    id: String,
    width: u32,
    height: u32,
    refresh: f64,
    scales: Vec<f64>,
    current: bool,
}

#[derive(Debug, Clone, PartialEq)]
struct Monitor {
    connector: String,
    vendor: String,
    product: String,
    serial: String,
    display_name: Option<String>,
    modes: Vec<MutterMode>,
}

#[derive(Debug, Clone, PartialEq)]
struct Logical {
    x: i32,
    y: i32,
    scale: f64,
    transform: u32,
    primary: bool,
    /// Connectors.
    monitors: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
struct State {
    serial: u64,
    monitors: Vec<Monitor>,
    logical: Vec<Logical>,
    layout_mode: u64,
    /// The layout mode may be passed back (Mutter refuses it otherwise).
    can_change_layout_mode: bool,
}

/// A variant in busctl's JSON: `{"type": "b", "data": true}`.
fn variant<'a>(dict: &'a Value, key: &str) -> Option<&'a Value> {
    dict.get(key).map(|v| &v["data"])
}

/// Parse `GetCurrentState`'s reply, `(ua((ssss)a(siiddada{sv})a{sv})a(iiduba(ssss)a{sv})a{sv})`,
/// as busctl's JSON has it: structs as arrays, dictionaries as objects.
fn parse_state(reply: &Value) -> std::result::Result<State, String> {
    let bad = |what: &str| format!("GetCurrentState's reply has no {what}");
    let data = reply["data"].as_array().ok_or_else(|| bad("data"))?;
    let [serial, monitors, logical, properties] = data.as_slice() else {
        return Err(bad("four values"));
    };
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let mut all = Vec::new();
    for m in monitors.as_array().ok_or_else(|| bad("monitors"))? {
        let spec = &m[0];
        let modes = m[1]
            .as_array()
            .ok_or_else(|| bad("modes"))?
            .iter()
            .map(|mode| MutterMode {
                id: text(&mode[0]),
                width: mode[1].as_u64().unwrap_or_default() as u32,
                height: mode[2].as_u64().unwrap_or_default() as u32,
                refresh: mode[3].as_f64().unwrap_or_default(),
                scales: mode[5]
                    .as_array()
                    .map(|s| s.iter().filter_map(Value::as_f64).collect())
                    .unwrap_or_default(),
                current: variant(&mode[6], "is-current").and_then(Value::as_bool) == Some(true),
            })
            .collect();
        all.push(Monitor {
            connector: text(&spec[0]),
            vendor: text(&spec[1]),
            product: text(&spec[2]),
            serial: text(&spec[3]),
            display_name: variant(&m[2], "display-name")
                .and_then(Value::as_str)
                .map(str::to_string),
            modes,
        });
    }
    let logical = logical
        .as_array()
        .ok_or_else(|| bad("logical monitors"))?
        .iter()
        .map(|l| Logical {
            x: l[0].as_i64().unwrap_or_default() as i32,
            y: l[1].as_i64().unwrap_or_default() as i32,
            scale: l[2].as_f64().unwrap_or(1.0),
            transform: l[3].as_u64().unwrap_or_default() as u32,
            primary: l[4].as_bool() == Some(true),
            monitors: l[5]
                .as_array()
                .map(|s| s.iter().map(|spec| text(&spec[0])).collect())
                .unwrap_or_default(),
        })
        .collect();
    Ok(State {
        serial: serial.as_u64().ok_or_else(|| bad("serial"))?,
        monitors: all,
        logical,
        layout_mode: variant(properties, "layout-mode")
            .and_then(Value::as_u64)
            .unwrap_or(LOGICAL),
        can_change_layout_mode: variant(properties, "supports-changing-layout-mode")
            .and_then(Value::as_bool)
            == Some(true),
    })
}

fn state() -> Result<State> {
    let reply = busctl(&[DEST, PATH, DEST, "GetCurrentState"]).map_err(failed)?;
    parse_state(&reply).map_err(failed)
}

/// Every monitor in a logical monitor, as the model has it: the first of each has the place,
/// the others mirror it. Monitors in no logical monitor are off, and left out.
fn model(state: &State) -> Vec<Output> {
    let logical = state.layout_mode == LOGICAL;
    let mut outputs = Vec::new();
    for l in &state.logical {
        for (k, connector) in l.monitors.iter().enumerate() {
            let Some(m) = state.monitors.iter().find(|m| m.connector == *connector) else {
                continue;
            };
            outputs.push(Output {
                id: m.connector.clone(),
                name: m
                    .display_name
                    .clone()
                    .unwrap_or_else(|| format!("{} {}", m.vendor, m.product)),
                position: [l.x, l.y],
                transform: l.transform,
                scale: l.scale,
                logical,
                current: m.modes.iter().position(|mode| mode.current),
                modes: m
                    .modes
                    .iter()
                    .map(|mode| super::Mode {
                        width: mode.width,
                        height: mode.height,
                        refresh: mode.refresh,
                        scales: mode.scales.clone(),
                    })
                    .collect(),
                primary: l.primary,
                mirrors: (k > 0).then(|| l.monitors[0].clone()),
                identity: edid::Identity::serial(&m.serial),
            });
        }
    }
    outputs
}

pub(super) fn outputs() -> Result<Vec<Output>> {
    Ok(model(&state()?))
}

/// `ApplyMonitorsConfig`'s arguments for busctl: its signature
/// `uua(iiduba(ssa{sv}))a{sv}`, then each value, an array as its length and its items, a
/// struct as its fields (busctl(1), "call").
fn apply_args(state: &State, arrangement: &Arrangement) -> Result<Vec<String>> {
    let outputs = model(state);
    let targets = super::targets(&outputs, arrangement, true)?;
    let mut args = vec![
        "uua(iiduba(ssa{sv}))a{sv}".to_string(),
        state.serial.to_string(),
        TEMPORARY.to_string(),
    ];
    args.push(state.logical.len().to_string());
    for l in &state.logical {
        let lead = outputs
            .iter()
            .position(|o| Some(&o.id) == l.monitors.first());
        let t = lead.and_then(|i| targets.iter().find(|t| t.output == i));
        let (x, y, scale, transform, primary) = match t {
            Some(t) => (
                t.position[0],
                t.position[1],
                t.scale,
                t.transform,
                t.primary,
            ),
            None => (l.x, l.y, l.scale, l.transform, l.primary),
        };
        args.extend([
            x.to_string(),
            y.to_string(),
            scale.to_string(),
            transform.to_string(),
            primary.to_string(),
        ]);
        args.push(l.monitors.len().to_string());
        for connector in &l.monitors {
            let m = state
                .monitors
                .iter()
                .find(|m| m.connector == *connector)
                .ok_or_else(|| Error::internal(format!("monitor {connector} is gone")))?;
            // The lead monitor's mode is its target's; a mirror keeps its own.
            let mode = match t {
                Some(t) if Some(connector) == l.monitors.first() => {
                    t.mode.and_then(|i| m.modes.get(i))
                }
                _ => m.modes.iter().find(|mode| mode.current),
            }
            .ok_or_else(|| Error::internal(format!("monitor {connector} has no current mode")))?;
            args.extend([connector.clone(), mode.id.clone(), "0".to_string()]);
        }
    }
    if state.can_change_layout_mode {
        args.extend([
            "1".into(),
            "layout-mode".into(),
            "u".into(),
            state.layout_mode.to_string(),
        ]);
    } else {
        args.push("0".into());
    }
    Ok(args)
}

pub(super) fn arrange(arrangement: &Arrangement) -> Result<()> {
    let state = state()?;
    let args = apply_args(&state, arrangement)?;
    let mut all = vec![DEST, PATH, DEST, "ApplyMonitorsConfig"];
    all.extend(args.iter().map(String::as_str));
    busctl(&all)
        .map(|_| ())
        .map_err(|e| Error::internal(format!("mutter refused the arrangement: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_hardware_core::HostMode;

    /// GetCurrentState from GNOME 46, trimmed, as `busctl --json=short` prints it: a laptop
    /// panel at 1.25 and a GUD display of ours right of it, the panel primary.
    const STATE: &str = r#"{"type":"ua((ssss)a(siiddada{sv})a{sv})a(iiduba(ssss)a{sv})a{sv}","data":[7,[
        [["eDP-1","BOE","0x0a1f","0x00000000"],[["2256x1504@59.999",2256,1504,59.999,1.25,[1.0,1.25,1.5,2.0],{"is-current":{"type":"b","data":true},"is-preferred":{"type":"b","data":true}}]],{"is-builtin":{"type":"b","data":true},"display-name":{"type":"s","data":"Built-in display"}}],
        [["HDMI-1","AHW","0x0001","2768-display1"],[["1920x1080@59.934",1920,1080,59.934,1.0,[1.0,1.25,1.5],{"is-current":{"type":"b","data":true}}],["1280x720@59.855",1280,720,59.855,1.0,[1.0,1.25],{}]],{"display-name":{"type":"s","data":"agent-hw"}}]
      ],[
        [0,0,1.25,0,true,[["eDP-1","BOE","0x0a1f","0x00000000"]],{}],
        [1805,0,1.0,0,false,[["HDMI-1","AHW","0x0001","2768-display1"]],{}]
      ],{"layout-mode":{"type":"u","data":1},"supports-changing-layout-mode":{"type":"b","data":false},"global-scale-required":{"type":"b","data":false}}]}"#;

    fn parsed() -> State {
        parse_state(&serde_json::from_str(STATE).unwrap()).unwrap()
    }

    #[test]
    fn reads_the_current_state() {
        let s = parsed();
        assert_eq!(
            (s.serial, s.layout_mode, s.can_change_layout_mode),
            (7, 1, false)
        );
        assert_eq!(s.monitors[1].serial, "2768-display1");
        assert_eq!(s.logical[0].monitors, ["eDP-1"]);
        let outs = model(&s);
        let panel = outs[0].host_display(&[]);
        assert_eq!(
            (panel.bounds, panel.primary, panel.name.as_str()),
            ([0, 0, 1805, 1203], true, "Built-in display")
        );
        let ours = outs[1].host_display(&["HDMI-1".into()]);
        assert_eq!(ours.bounds, [1805, 0, 1920, 1080]);
        assert_eq!(ours.modes.len(), 5, "each mode at each scale it supports");
        assert!(edid::is_ours("AH2412768-display1", &outs[1].identity));
    }

    #[test]
    fn builds_the_temporary_configuration() {
        let s = parsed();
        // Ours left of the panel, at 1280x720 and 1.25, turned, and the primary.
        let mode = HostMode {
            width: 1280,
            height: 720,
            points: [1024, 576],
            refresh: 59.855,
        };
        let a = Arrangement {
            origins: vec![("eDP-1".into(), [0, 0]), ("HDMI-1".into(), [-576, 0])],
            primary: "HDMI-1".into(),
            mode: Some(("HDMI-1".into(), mode)),
            rotation: Some(("HDMI-1".into(), 90)),
        };
        let args = apply_args(&s, &a).unwrap();
        // The panel moves right, as the top-left corner must be 0,0.
        assert_eq!(
            args.join(" "),
            "uua(iiduba(ssa{sv}))a{sv} 7 1 2 \
             576 0 1.25 0 false 1 eDP-1 2256x1504@59.999 0 \
             0 0 1.25 1 true 1 HDMI-1 1280x720@59.855 0 \
             0"
        );
    }

    #[test]
    fn a_mirror_follows_its_lead() {
        let mut s = parsed();
        s.logical.truncate(1);
        s.logical[0].monitors.push("HDMI-1".into());
        let outs = model(&s);
        assert_eq!(outs[1].mirrors.as_deref(), Some("eDP-1"));
        let a = Arrangement {
            origins: vec![("eDP-1".into(), [0, 0])],
            primary: "eDP-1".into(),
            mode: None,
            rotation: None,
        };
        let args = apply_args(&s, &a).unwrap().join(" ");
        assert!(
            args.ends_with(
                "0 0 1.25 0 true 2 eDP-1 2256x1504@59.999 0 HDMI-1 1920x1080@59.934 0 0"
            ),
            "{args}"
        );
    }
}
