//! wlroots and the compositors that speak its protocol (sway, river, labwc, Hyprland, niri,
//! COSMIC): `wlr-output-management-unstable-v1`. The manager announces every head (output)
//! with its modes, then `done` with a serial; a configuration made for that serial names every
//! head, enabled with its mode, position, transform and scale, or disabled, and is applied
//! whole (the protocol's `apply`: "the compositor... either applies the whole configuration or
//! none of it"). The protocol has no primary. A configuration lasts until the compositor
//! exits or is configured again; nothing is written to its config file.

use super::{edid, Output, Target, SCALES};
use agent_hardware_core::{Arrangement, Error, ErrorCode, Result};
use std::collections::HashMap;
use wayland_client::backend::ObjectId;
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::wl_output::Transform;
use wayland_client::protocol::wl_registry::WlRegistry;
use wayland_client::{event_created_child, Connection, Dispatch, Proxy, QueueHandle, WEnum};
use wayland_protocols_wlr::output_management::v1::client::{
    zwlr_output_configuration_head_v1::ZwlrOutputConfigurationHeadV1,
    zwlr_output_configuration_v1::{self, ZwlrOutputConfigurationV1},
    zwlr_output_head_v1::{self, ZwlrOutputHeadV1},
    zwlr_output_manager_v1::{self, ZwlrOutputManagerV1},
    zwlr_output_mode_v1::{self, ZwlrOutputModeV1},
};

fn failed(e: impl std::fmt::Display) -> Error {
    Error::new(
        ErrorCode::BackendUnavailable,
        format!("wlr-output-management: {e}"),
    )
}

/// The interfaces of every global the session's Wayland compositor advertises.
pub(super) fn globals() -> std::result::Result<Vec<String>, String> {
    struct Probe;
    impl Dispatch<WlRegistry, GlobalListContents> for Probe {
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
    let conn = Connection::connect_to_env().map_err(|e| e.to_string())?;
    let (globals, _queue) = registry_queue_init::<Probe>(&conn).map_err(|e| e.to_string())?;
    Ok(globals
        .contents()
        .clone_list()
        .into_iter()
        .map(|g| g.interface)
        .collect())
}

#[derive(Debug, Default)]
struct ModeInfo {
    width: i32,
    height: i32,
    /// mHz.
    refresh: i32,
}

struct Head {
    proxy: ZwlrOutputHeadV1,
    name: String,
    description: String,
    make: String,
    model: String,
    serial: String,
    enabled: bool,
    position: [i32; 2],
    transform: u32,
    scale: f64,
    modes: Vec<ZwlrOutputModeV1>,
    current: Option<ObjectId>,
    gone: bool,
}

#[derive(Default)]
struct State {
    heads: Vec<Head>,
    modes: HashMap<ObjectId, ModeInfo>,
    serial: Option<u32>,
    finished: bool,
    result: Option<std::result::Result<(), &'static str>>,
}

impl State {
    fn head(&mut self, proxy: &ZwlrOutputHeadV1) -> Option<&mut Head> {
        self.heads.iter_mut().find(|h| h.proxy.id() == proxy.id())
    }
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

impl Dispatch<ZwlrOutputManagerV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ZwlrOutputManagerV1,
        event: zwlr_output_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_output_manager_v1::Event::Head { head } => state.heads.push(Head {
                proxy: head,
                name: String::new(),
                description: String::new(),
                make: String::new(),
                model: String::new(),
                serial: String::new(),
                enabled: false,
                position: [0, 0],
                transform: 0,
                scale: 1.0,
                modes: Vec::new(),
                current: None,
                gone: false,
            }),
            zwlr_output_manager_v1::Event::Done { serial } => state.serial = Some(serial),
            zwlr_output_manager_v1::Event::Finished => state.finished = true,
            _ => {}
        }
    }

    event_created_child!(State, ZwlrOutputManagerV1, [
        zwlr_output_manager_v1::EVT_HEAD_OPCODE => (ZwlrOutputHeadV1, ()),
    ]);
}

/// A `wl_output.transform` as its number (wayland.xml), whatever the enum knows.
fn transform_number(t: WEnum<Transform>) -> u32 {
    match t {
        WEnum::Value(t) => t.into(),
        WEnum::Unknown(v) => v,
    }
}

impl Dispatch<ZwlrOutputHeadV1, ()> for State {
    fn event(
        state: &mut Self,
        proxy: &ZwlrOutputHeadV1,
        event: zwlr_output_head_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwlr_output_head_v1::Event::Mode { mode } = &event {
            state.modes.insert(mode.id(), ModeInfo::default());
        }
        let Some(head) = state.head(proxy) else {
            return;
        };
        match event {
            zwlr_output_head_v1::Event::Name { name } => head.name = name,
            zwlr_output_head_v1::Event::Description { description } => {
                head.description = description
            }
            zwlr_output_head_v1::Event::Make { make } => head.make = make,
            zwlr_output_head_v1::Event::Model { model } => head.model = model,
            zwlr_output_head_v1::Event::SerialNumber { serial_number } => {
                head.serial = serial_number
            }
            zwlr_output_head_v1::Event::Enabled { enabled } => head.enabled = enabled != 0,
            zwlr_output_head_v1::Event::Position { x, y } => head.position = [x, y],
            zwlr_output_head_v1::Event::Transform { transform } => {
                head.transform = transform_number(transform)
            }
            zwlr_output_head_v1::Event::Scale { scale } => head.scale = scale,
            zwlr_output_head_v1::Event::Mode { mode } => head.modes.push(mode),
            zwlr_output_head_v1::Event::CurrentMode { mode } => head.current = Some(mode.id()),
            zwlr_output_head_v1::Event::Finished => head.gone = true,
            _ => {}
        }
    }

    event_created_child!(State, ZwlrOutputHeadV1, [
        zwlr_output_head_v1::EVT_MODE_OPCODE => (ZwlrOutputModeV1, ()),
    ]);
}

impl Dispatch<ZwlrOutputModeV1, ()> for State {
    fn event(
        state: &mut Self,
        proxy: &ZwlrOutputModeV1,
        event: zwlr_output_mode_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_output_mode_v1::Event::Size { width, height } => {
                let m = state.modes.entry(proxy.id()).or_default();
                (m.width, m.height) = (width, height);
            }
            zwlr_output_mode_v1::Event::Refresh { refresh } => {
                state.modes.entry(proxy.id()).or_default().refresh = refresh
            }
            zwlr_output_mode_v1::Event::Finished => {
                state.modes.remove(&proxy.id());
                for h in &mut state.heads {
                    h.modes.retain(|m| m.id() != proxy.id());
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrOutputConfigurationV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ZwlrOutputConfigurationV1,
        event: zwlr_output_configuration_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.result = match event {
            zwlr_output_configuration_v1::Event::Succeeded => Some(Ok(())),
            zwlr_output_configuration_v1::Event::Failed => {
                Some(Err("the compositor refused the arrangement"))
            }
            zwlr_output_configuration_v1::Event::Cancelled => Some(Err("cancelled")),
            _ => state.result,
        };
    }
}

impl Dispatch<ZwlrOutputConfigurationHeadV1, ()> for State {
    fn event(
        _: &mut Self,
        _: &ZwlrOutputConfigurationHeadV1,
        _: <ZwlrOutputConfigurationHeadV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

struct Session {
    queue: wayland_client::EventQueue<State>,
    manager: ZwlrOutputManagerV1,
    state: State,
}

/// Bind the output manager and read every head up to the manager's `done`.
fn open() -> Result<Session> {
    let conn = Connection::connect_to_env().map_err(failed)?;
    let (globals, mut queue) = registry_queue_init::<State>(&conn).map_err(failed)?;
    let qh = queue.handle();
    // Version 2 adds make, model and serial_number, by which ours is found.
    let manager: ZwlrOutputManagerV1 = globals.bind(&qh, 1..=4, ()).map_err(failed)?;
    let mut state = State::default();
    while state.serial.is_none() && !state.finished {
        queue.blocking_dispatch(&mut state).map_err(failed)?;
    }
    if state.finished {
        return Err(failed("the compositor stopped the output manager"));
    }
    Ok(Session {
        queue,
        manager,
        state,
    })
}

/// The model of a session's enabled heads, each with its mode handles, in the same order.
fn model(state: &State) -> (Vec<Output>, Vec<(usize, Vec<ZwlrOutputModeV1>)>) {
    let (mut outputs, mut handles) = (Vec::new(), Vec::new());
    for (i, h) in state
        .heads
        .iter()
        .enumerate()
        .filter(|(_, h)| h.enabled && !h.gone)
    {
        let mut modes = Vec::new();
        let mut proxies = Vec::new();
        for m in &h.modes {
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
        let name = [h.make.as_str(), h.model.as_str()]
            .iter()
            .filter(|s| !s.is_empty())
            .copied()
            .collect::<Vec<_>>()
            .join(" ");
        outputs.push(Output {
            id: h.name.clone(),
            name: if !name.is_empty() {
                name
            } else if !h.description.is_empty() {
                h.description.clone()
            } else {
                h.name.clone()
            },
            position: h.position,
            transform: h.transform,
            scale: h.scale,
            logical: true,
            current: h
                .current
                .as_ref()
                .and_then(|c| proxies.iter().position(|m| m.id() == *c)),
            modes,
            primary: false,
            mirrors: None,
            identity: edid::Identity::serial(&h.serial),
        });
        handles.push((i, proxies));
    }
    (outputs, handles)
}

pub(super) fn outputs() -> Result<Vec<Output>> {
    Ok(model(&open()?.state).0)
}

pub(super) fn arrange(arrangement: &Arrangement) -> Result<()> {
    // A configuration made for an old serial is cancelled; the layout changed meanwhile, so
    // it is read again, once.
    match apply(arrangement) {
        Err(e) if e.message.ends_with("cancelled") => apply(arrangement),
        other => other,
    }
}

fn apply(arrangement: &Arrangement) -> Result<()> {
    let mut s = open()?;
    let (outputs, handles) = model(&s.state);
    let targets = super::targets(&outputs, arrangement, false)?;
    let qh = s.queue.handle();
    let config = s
        .manager
        .create_configuration(s.state.serial.unwrap_or_default(), &qh, ());
    for (i, head) in s.state.heads.iter().enumerate().filter(|(_, h)| !h.gone) {
        let Some(at) = handles.iter().position(|(h, _)| *h == i) else {
            config.disable_head(&head.proxy);
            continue;
        };
        let t: &Target = targets
            .iter()
            .find(|t| t.output == at)
            .ok_or_else(|| Error::internal("every enabled head has a target"))?;
        let ch = config.enable_head(&head.proxy, &qh, ());
        // Without one (a custom mode the compositor did not list) the head keeps its mode:
        // wlroots starts a configuration head from the head's current state.
        if let Some(mode) = t.mode.and_then(|m| handles[at].1.get(m)) {
            ch.set_mode(mode);
        }
        ch.set_position(t.position[0], t.position[1]);
        ch.set_transform(
            Transform::try_from(t.transform)
                .map_err(|()| Error::internal(format!("no transform {}", t.transform)))?,
        );
        ch.set_scale(t.scale);
    }
    config.apply();
    while s.state.result.is_none() && !s.state.finished {
        s.queue.blocking_dispatch(&mut s.state).map_err(failed)?;
    }
    config.destroy();
    let _ = s.queue.roundtrip(&mut s.state);
    match s.state.result {
        Some(Ok(())) => Ok(()),
        Some(Err(why)) => Err(Error::internal(format!("wlr-output-management: {why}"))),
        None => Err(failed("the compositor stopped the output manager")),
    }
}
