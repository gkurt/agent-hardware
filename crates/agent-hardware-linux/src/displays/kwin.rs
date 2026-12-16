//! KDE Plasma's KWin: `kde_output_device_v2` (one global per output, with its modes, place,
//! transform, scale and EDID) and `kde_output_management_v2` (a configuration of changes to
//! any of them, applied whole: the protocol the `kscreen-doctor` tool speaks). The primary is
//! the output first in `kde_output_order_v1`, set through the configuration's `set_priority`
//! (version 3; `set_primary_output` before it). KWin wants the layout's top-left corner at
//! 0,0 and no gaps ("position" in kde-output-management-v2.xml). A configuration applied here
//! is not written to KWin's saved output configuration until KScreen saves one of its own.

use super::{edid, Output, SCALES};
use agent_hardware_core::{Arrangement, Error, ErrorCode, Result};
use std::collections::HashMap;
use wayland_client::backend::ObjectId;
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::wl_registry::WlRegistry;
use wayland_client::{event_created_child, Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols_plasma::output_device::v2::client::{
    kde_output_device_mode_v2::{self, KdeOutputDeviceModeV2},
    kde_output_device_v2::{self, KdeOutputDeviceV2},
};
use wayland_protocols_plasma::output_management::v2::client::{
    kde_output_configuration_v2::{self, KdeOutputConfigurationV2},
    kde_output_management_v2::KdeOutputManagementV2,
};
use wayland_protocols_plasma::output_order::v1::client::kde_output_order_v1::{
    self, KdeOutputOrderV1,
};

fn failed(e: impl std::fmt::Display) -> Error {
    Error::new(ErrorCode::BackendUnavailable, format!("kwin: {e}"))
}

#[derive(Debug, Default)]
struct ModeInfo {
    width: i32,
    height: i32,
    /// mHz.
    refresh: i32,
}

struct Device {
    proxy: KdeOutputDeviceV2,
    name: String,
    make: String,
    model: String,
    serial: String,
    edid: Option<Vec<u8>>,
    enabled: bool,
    position: [i32; 2],
    transform: u32,
    scale: f64,
    modes: Vec<KdeOutputDeviceModeV2>,
    current: Option<ObjectId>,
}

#[derive(Default)]
struct State {
    devices: Vec<Device>,
    modes: HashMap<ObjectId, ModeInfo>,
    /// Output names, highest priority first; the order being sent, and the last whole one.
    order_next: Vec<String>,
    order: Vec<String>,
    result: Option<std::result::Result<(), String>>,
    reason: Option<String>,
}

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: <WlRegistry as Proxy>::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<KdeOutputDeviceV2, ()> for State {
    fn event(
        state: &mut Self,
        proxy: &KdeOutputDeviceV2,
        event: kde_output_device_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let kde_output_device_v2::Event::Mode { mode } = &event {
            state.modes.insert(mode.id(), ModeInfo::default());
        }
        let Some(d) = state
            .devices
            .iter_mut()
            .find(|d| d.proxy.id() == proxy.id())
        else {
            return;
        };
        match event {
            kde_output_device_v2::Event::Geometry {
                x,
                y,
                make,
                model,
                transform,
                ..
            } => {
                (d.position, d.make, d.model, d.transform) =
                    ([x, y], make, model, transform.max(0) as u32);
            }
            kde_output_device_v2::Event::CurrentMode { mode } => d.current = Some(mode.id()),
            kde_output_device_v2::Event::Mode { mode } => d.modes.push(mode),
            kde_output_device_v2::Event::Scale { factor } => d.scale = factor,
            kde_output_device_v2::Event::Edid { raw } => {
                d.edid = edid::base64(&raw).filter(|e| !e.is_empty())
            }
            kde_output_device_v2::Event::Enabled { enabled } => d.enabled = enabled != 0,
            kde_output_device_v2::Event::SerialNumber {
                serialNumber: serial,
            } => d.serial = serial,
            kde_output_device_v2::Event::Name { name } => d.name = name,
            _ => {}
        }
    }

    event_created_child!(State, KdeOutputDeviceV2, [
        kde_output_device_v2::EVT_MODE_OPCODE => (KdeOutputDeviceModeV2, ()),
    ]);
}

impl Dispatch<KdeOutputDeviceModeV2, ()> for State {
    fn event(
        state: &mut Self,
        proxy: &KdeOutputDeviceModeV2,
        event: kde_output_device_mode_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            kde_output_device_mode_v2::Event::Size { width, height } => {
                let m = state.modes.entry(proxy.id()).or_default();
                (m.width, m.height) = (width, height);
            }
            kde_output_device_mode_v2::Event::Refresh { refresh } => {
                state.modes.entry(proxy.id()).or_default().refresh = refresh
            }
            kde_output_device_mode_v2::Event::Removed => {
                state.modes.remove(&proxy.id());
                for d in &mut state.devices {
                    d.modes.retain(|m| m.id() != proxy.id());
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<KdeOutputManagementV2, ()> for State {
    fn event(
        _: &mut Self,
        _: &KdeOutputManagementV2,
        _: <KdeOutputManagementV2 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<KdeOutputConfigurationV2, ()> for State {
    fn event(
        state: &mut Self,
        _: &KdeOutputConfigurationV2,
        event: kde_output_configuration_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            kde_output_configuration_v2::Event::Applied => state.result = Some(Ok(())),
            kde_output_configuration_v2::Event::Failed => {
                state.result = Some(Err(state
                    .reason
                    .take()
                    .unwrap_or_else(|| "KWin refused the arrangement".into())));
            }
            // Version 12: sent before `failed`.
            kde_output_configuration_v2::Event::FailureReason { reason } => {
                state.reason = Some(reason)
            }
            _ => {}
        }
    }
}

impl Dispatch<KdeOutputOrderV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &KdeOutputOrderV1,
        event: kde_output_order_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            kde_output_order_v1::Event::Output { output_name } => {
                state.order_next.push(output_name)
            }
            kde_output_order_v1::Event::Done => state.order = std::mem::take(&mut state.order_next),
            _ => {}
        }
    }
}

struct Session {
    queue: wayland_client::EventQueue<State>,
    management: KdeOutputManagementV2,
    state: State,
}

/// The highest version of each interface this crate's protocol files know.
const DEVICE_VERSION: u32 = 11;
const MANAGEMENT_VERSION: u32 = 12;

fn open() -> Result<Session> {
    let conn = Connection::connect_to_env().map_err(failed)?;
    let (globals, mut queue) = registry_queue_init::<State>(&conn).map_err(failed)?;
    let qh = queue.handle();
    let management: KdeOutputManagementV2 = globals
        .bind(&qh, 1..=MANAGEMENT_VERSION, ())
        .map_err(failed)?;
    let mut state = State::default();
    // The order is optional: without it there is no primary to read.
    let _order: Option<KdeOutputOrderV1> = globals.bind(&qh, 1..=1, ()).ok();
    globals.contents().with_list(|list| {
        for g in list
            .iter()
            .filter(|g| g.interface == "kde_output_device_v2")
        {
            // Version 2 adds the name, the connector the output is known by.
            let proxy: KdeOutputDeviceV2 =
                globals
                    .registry()
                    .bind(g.name, g.version.min(DEVICE_VERSION), &qh, ());
            state.devices.push(Device {
                proxy,
                name: String::new(),
                make: String::new(),
                model: String::new(),
                serial: String::new(),
                edid: None,
                enabled: false,
                position: [0, 0],
                transform: 0,
                scale: 1.0,
                modes: Vec::new(),
                current: None,
            });
        }
    });
    // One roundtrip for each device's events, which end in `done`, and their modes'.
    queue.roundtrip(&mut state).map_err(failed)?;
    queue.roundtrip(&mut state).map_err(failed)?;
    Ok(Session {
        queue,
        management,
        state,
    })
}

/// The model of a session's enabled outputs, each with its device's index and mode handles.
fn model(state: &State) -> (Vec<Output>, Vec<(usize, Vec<KdeOutputDeviceModeV2>)>) {
    let (mut outputs, mut handles) = (Vec::new(), Vec::new());
    let primary = state.order.first();
    for (i, d) in state.devices.iter().enumerate().filter(|(_, d)| d.enabled) {
        let (mut modes, mut proxies) = (Vec::new(), Vec::new());
        for m in &d.modes {
            let Some(info) = state.modes.get(&m.id()) else {
                continue;
            };
            modes.push(super::Mode {
                width: info.width.max(0) as u32,
                height: info.height.max(0) as u32,
                refresh: info.refresh as f64 / 1000.0,
                scales: SCALES.to_vec(),
            });
            proxies.push(m.clone());
        }
        // The EDID where KWin sends it (with the number), else the serial it read from it.
        let identity = d
            .edid
            .as_deref()
            .and_then(edid::parse)
            .filter(|e| e.serial.is_some())
            .unwrap_or_else(|| edid::Identity::serial(&d.serial));
        let name = format!("{} {}", d.make, d.model).trim().to_string();
        outputs.push(Output {
            id: d.name.clone(),
            name: if name.is_empty() {
                d.name.clone()
            } else {
                name
            },
            position: d.position,
            transform: d.transform & 7,
            scale: d.scale,
            logical: true,
            current: d
                .current
                .as_ref()
                .and_then(|c| proxies.iter().position(|m| m.id() == *c)),
            modes,
            primary: primary == Some(&d.name),
            mirrors: None,
            identity,
        });
        handles.push((i, proxies));
    }
    (outputs, handles)
}

pub(super) fn outputs() -> Result<Vec<Output>> {
    Ok(model(&open()?.state).0)
}

/// The priorities that make `primary` first, every other enabled output keeping its order.
fn priorities(order: &[String], enabled: &[String], primary: &str) -> Vec<(String, u32)> {
    let mut ranked: Vec<&String> = order
        .iter()
        .filter(|n| enabled.contains(n) && *n != primary)
        .collect();
    ranked.extend(
        enabled
            .iter()
            .filter(|n| !order.contains(n) && *n != primary),
    );
    std::iter::once(primary)
        .chain(ranked.into_iter().map(String::as_str))
        .enumerate()
        .map(|(i, n)| (n.to_string(), i as u32 + 1))
        .collect()
}

pub(super) fn arrange(arrangement: &Arrangement) -> Result<()> {
    let mut s = open()?;
    let (outputs, handles) = model(&s.state);
    let targets = super::targets(&outputs, arrangement, true)?;
    let qh = s.queue.handle();
    let config = s.management.create_configuration(&qh, ());
    for t in &targets {
        let (o, (device, modes)) = (&outputs[t.output], &handles[t.output]);
        let dev = &s.state.devices[*device].proxy;
        config.position(dev, t.position[0], t.position[1]);
        if t.changes_mode(o) {
            if let Some(mode) = t.mode.and_then(|m| modes.get(m)) {
                config.mode(dev, mode);
            }
            config.transform(dev, t.transform as i32);
            config.scale(dev, t.scale);
        }
    }
    let now = outputs.iter().find(|o| o.primary).map(|o| o.id.as_str());
    if let Some(primary) = targets
        .iter()
        .find(|t| t.primary)
        .map(|t| &outputs[t.output].id)
        .filter(|p| now != Some(p.as_str()))
    {
        let device = |name: &str| {
            outputs
                .iter()
                .position(|o| o.id == name)
                .map(|i| &s.state.devices[handles[i].0].proxy)
        };
        if s.management.version() >= 3 {
            let enabled: Vec<String> = outputs.iter().map(|o| o.id.clone()).collect();
            for (name, priority) in priorities(&s.state.order, &enabled, primary) {
                if let Some(dev) = device(&name) {
                    config.set_priority(dev, priority);
                }
            }
        } else if let Some(dev) = device(primary) {
            config.set_primary_output(dev);
        }
    }
    config.apply();
    while s.state.result.is_none() {
        s.queue.blocking_dispatch(&mut s.state).map_err(failed)?;
    }
    config.destroy();
    let _ = s.queue.roundtrip(&mut s.state);
    s.state
        .result
        .take()
        .unwrap_or(Ok(()))
        .map_err(|why| Error::internal(format!("kwin: {why}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_primary_goes_first_and_the_rest_keep_their_order() {
        let order = ["DP-1".to_string(), "eDP-1".into(), "HDMI-A-1".into()];
        let enabled = [
            "eDP-1".to_string(),
            "DP-1".into(),
            "HDMI-A-1".into(),
            "USB-1".into(),
        ];
        assert_eq!(
            priorities(&order, &enabled, "USB-1"),
            [
                ("USB-1".to_string(), 1),
                ("DP-1".into(), 2),
                ("eDP-1".into(), 3),
                ("HDMI-A-1".into(), 4)
            ]
        );
        assert_eq!(
            priorities(&order, &enabled[..2], "eDP-1"),
            [("eDP-1".to_string(), 1), ("DP-1".into(), 2)]
        );
    }
}
