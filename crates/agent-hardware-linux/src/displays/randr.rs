//! X11: RandR 1.3+ through x11rb's pure-Rust connection, whatever the window manager. An
//! output's place is its CRTC's: position, mode and rotation (RandR protocol 1.5, sections 5
//! and 7: RRSetCrtcConfig); the primary is a flag on an output (RRSetOutputPrimary, 1.3).
//! RandR has no per-output scale. Nothing here is saved: the next session starts from the X
//! server's (or the desktop's) own configuration.

use super::{edid, target_size, Output, Target};
use agent_hardware_core::{Arrangement, Error, ErrorCode, Result};
use x11rb::connection::Connection as _;
use x11rb::protocol::randr::{self, ConnectionExt as _, ModeFlag, Rotation, SetConfig};
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, Window};
use x11rb::rust_connection::RustConnection;

fn failed(what: &str, e: impl std::fmt::Display) -> Error {
    Error::new(ErrorCode::BackendUnavailable, format!("RandR: {what}: {e}"))
}

struct Server {
    conn: RustConnection,
    root: Window,
    /// The screen's size in pixels and millimetres, to keep its density on a resize.
    size: [u16; 2],
    mm: [u32; 2],
}

/// Connect as libxcb does on Linux: to the abstract socket `@/tmp/.X11-unix/X<n>` first, on
/// which every X server there listens, and the only one where `/tmp/.X11-unix` is not
/// writable (WSLg mounts it read-only); then in x11rb's own order, the socket file, then TCP.
fn open(display: Option<&str>) -> std::result::Result<(RustConnection, usize), String> {
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::net::{SocketAddr, UnixStream};
    use x11rb::reexports::x11rb_protocol::{parse_display::parse_display, xauth::get_auth};
    use x11rb::rust_connection::DefaultStream;
    let parsed = parse_display(display).map_err(|e| format!("DISPLAY: {e}"))?;
    if parsed.host.is_empty() && parsed.protocol.as_deref().is_none_or(|p| p == "unix") {
        let name = format!("/tmp/.X11-unix/X{}", parsed.display);
        let stream = SocketAddr::from_abstract_name(name.as_bytes())
            .and_then(|a| UnixStream::connect_addr(&a));
        if let Ok((stream, (family, address))) = stream.and_then(DefaultStream::from_unix_stream) {
            let (name, data) = get_auth(family, &address, parsed.display)
                .ok()
                .flatten()
                .unwrap_or_default();
            let screen = parsed.screen as usize;
            return RustConnection::connect_to_stream_with_auth_info(stream, screen, name, data)
                .map(|c| (c, screen))
                .map_err(|e| format!("cannot connect to the X server: {e}"));
        }
    }
    x11rb::connect(display).map_err(|e| format!("cannot connect to the X server: {e}"))
}

fn connect(display: Option<&str>) -> std::result::Result<Server, String> {
    let (conn, screen) = open(display)?;
    let s = &conn.setup().roots[screen];
    let (root, size, mm) = (
        s.root,
        [s.width_in_pixels, s.height_in_pixels],
        [
            s.width_in_millimeters as u32,
            s.height_in_millimeters as u32,
        ],
    );
    // 1.3: GetScreenResourcesCurrent and the primary output.
    let version = conn
        .randr_query_version(1, 5)
        .map_err(|e| e.to_string())
        .and_then(|c| c.reply().map_err(|e| e.to_string()))
        .map_err(|e| format!("the X server has no RandR: {e}"))?;
    if (version.major_version, version.minor_version) < (1, 3) {
        return Err(format!(
            "the X server's RandR is {}.{}; placing displays needs 1.3",
            version.major_version, version.minor_version
        ));
    }
    Ok(Server {
        conn,
        root,
        size,
        mm,
    })
}

/// Whether this X server can place displays.
pub(super) fn probe(display: Option<&str>) -> std::result::Result<(), String> {
    connect(display).map(|_| ())
}

/// The refresh rate of a mode line: the pixel clock over the pixels a frame takes, doubled
/// for an interlaced mode and halved for a doublescan one (as xrandr reports them).
fn refresh(m: &randr::ModeInfo) -> f64 {
    let mut lines = m.vtotal as f64;
    if m.mode_flags & ModeFlag::DOUBLE_SCAN != ModeFlag::from(0u32) {
        lines *= 2.0;
    }
    if m.mode_flags & ModeFlag::INTERLACE != ModeFlag::from(0u32) {
        lines /= 2.0;
    }
    let pixels = m.htotal as f64 * lines;
    if pixels == 0.0 {
        0.0
    } else {
        m.dot_clock as f64 / pixels
    }
}

/// RandR's rotation bits (one of four rotations, maybe reflected) as a `wl_output.transform`.
/// Reflecting in X mirrors left and right, as the transform's flip around the vertical axis.
fn transform(r: Rotation) -> u32 {
    let bits = u16::from(r);
    let quarter = (0..4).find(|q| bits & (1 << q) != 0).unwrap_or(0) as u32;
    quarter
        | if bits & u16::from(Rotation::REFLECT_X) != 0 {
            4
        } else {
            0
        }
}

fn rotation(transform: u32) -> Rotation {
    let bits = 1u16 << (transform & 3)
        | if transform & 4 != 0 {
            u16::from(Rotation::REFLECT_X)
        } else {
            0
        };
    Rotation::from(bits)
}

/// An output as RandR has it, beside the model.
struct XOutput {
    output: randr::Output,
    crtc: randr::Crtc,
    /// The RandR mode ids, in the order of the model's modes.
    modes: Vec<randr::Mode>,
}

struct Snapshot {
    outputs: Vec<Output>,
    x: Vec<XOutput>,
    crtcs: Vec<(randr::Crtc, randr::GetCrtcInfoReply)>,
    config_timestamp: u32,
    primary: randr::Output,
}

fn read(s: &Server) -> Result<Snapshot> {
    let c = &s.conn;
    let ask = |what: &str, e: &dyn std::fmt::Display| failed(what, e);
    let res = c
        .randr_get_screen_resources_current(s.root)
        .map_err(|e| ask("resources", &e))?
        .reply()
        .map_err(|e| ask("resources", &e))?;
    let primary = c
        .randr_get_output_primary(s.root)
        .map_err(|e| ask("primary", &e))?
        .reply()
        .map_err(|e| ask("primary", &e))?
        .output;
    let edid_atom = c
        .intern_atom(true, b"EDID")
        .map_err(|e| ask("EDID atom", &e))?
        .reply()
        .map_err(|e| ask("EDID atom", &e))?
        .atom;
    let mut crtcs = Vec::new();
    for &crtc in &res.crtcs {
        let info = c
            .randr_get_crtc_info(crtc, res.config_timestamp)
            .map_err(|e| ask("CRTC", &e))?
            .reply()
            .map_err(|e| ask("CRTC", &e))?;
        crtcs.push((crtc, info));
    }
    let (mut outputs, mut x) = (Vec::new(), Vec::new());
    for &output in &res.outputs {
        let info = c
            .randr_get_output_info(output, res.config_timestamp)
            .map_err(|e| ask("output", &e))?
            .reply()
            .map_err(|e| ask("output", &e))?;
        // Online: connected and driven by a CRTC.
        let Some((_, crtc)) = crtcs
            .iter()
            .find(|(id, _)| *id == info.crtc && info.crtc != 0)
        else {
            continue;
        };
        if info.connection != randr::Connection::CONNECTED || crtc.mode == 0 {
            continue;
        }
        let connector = String::from_utf8_lossy(&info.name).into_owned();
        let identity = if edid_atom == 0 {
            edid::Identity::default()
        } else {
            // 128 32-bit units: the base block and three extensions; only the base is read.
            c.randr_get_output_property(output, edid_atom, AtomEnum::ANY, 0, 128, false, false)
                .ok()
                .and_then(|cookie| cookie.reply().ok())
                .and_then(|p| edid::parse(&p.data))
                .unwrap_or_default()
        };
        let mut modes = Vec::new();
        let mut ids = Vec::new();
        for id in &info.modes {
            if let Some(m) = res.modes.iter().find(|m| m.id == *id) {
                modes.push(super::Mode {
                    width: m.width as u32,
                    height: m.height as u32,
                    refresh: refresh(m),
                    scales: vec![1.0],
                });
                ids.push(*id);
            }
        }
        // A mode the CRTC runs that the output does not list (set by hand with --newmode).
        if !ids.contains(&crtc.mode) {
            if let Some(m) = res.modes.iter().find(|m| m.id == crtc.mode) {
                modes.push(super::Mode {
                    width: m.width as u32,
                    height: m.height as u32,
                    refresh: refresh(m),
                    scales: vec![1.0],
                });
                ids.push(crtc.mode);
            }
        }
        // Outputs on one CRTC show one picture: the first has the place, the others mirror it.
        let mirrors = crtc
            .outputs
            .first()
            .filter(|first| **first != output)
            .and_then(|first| {
                let i = c
                    .randr_get_output_info(*first, res.config_timestamp)
                    .ok()?
                    .reply()
                    .ok()?;
                Some(String::from_utf8_lossy(&i.name).into_owned())
            });
        outputs.push(Output {
            name: identity.name.clone().unwrap_or_else(|| connector.clone()),
            id: connector,
            position: [crtc.x as i32, crtc.y as i32],
            transform: transform(crtc.rotation),
            scale: 1.0,
            logical: false,
            current: ids.iter().position(|id| *id == crtc.mode),
            modes,
            primary: output == primary,
            mirrors,
            identity,
        });
        x.push(XOutput {
            output,
            crtc: info.crtc,
            modes: ids,
        });
    }
    // With no primary set, desktops take the first output RandR lists as the main one.
    if primary == 0 {
        if let Some(first) = outputs.iter_mut().find(|o| o.mirrors.is_none()) {
            first.primary = true;
        }
    }
    let primary = if primary == 0 {
        x.first().map_or(0, |o| o.output)
    } else {
        primary
    };
    Ok(Snapshot {
        outputs,
        x,
        crtcs,
        config_timestamp: res.config_timestamp,
        primary,
    })
}

pub(super) fn outputs(display: Option<&str>) -> Result<Vec<Output>> {
    let s = connect(display).map_err(|e| Error::new(ErrorCode::BackendUnavailable, e))?;
    Ok(read(&s)?.outputs)
}

/// One CRTC's configuration.
#[derive(Debug, Clone, Copy, PartialEq)]
struct CrtcConfig {
    crtc: randr::Crtc,
    rect: [i32; 4],
    mode: randr::Mode,
    rotation: u16,
}

/// The new configuration of every CRTC that drives a placed output, and the screen size
/// that holds them all.
fn plan(snap: &Snapshot, targets: &[Target]) -> Result<(Vec<CrtcConfig>, [i32; 2])> {
    let mut configs = Vec::new();
    for t in targets {
        let (o, xo) = (&snap.outputs[t.output], &snap.x[t.output]);
        let Some(mode) = t.mode.and_then(|i| xo.modes.get(i)) else {
            continue;
        };
        let (_, info) = snap
            .crtcs
            .iter()
            .find(|(c, _)| *c == xo.crtc)
            .ok_or_else(|| Error::internal(format!("{}'s CRTC is gone", o.id)))?;
        let rotation = rotation(t.transform);
        if u16::from(info.rotations) & u16::from(rotation) != u16::from(rotation) {
            return Err(Error::new(
                ErrorCode::Unsupported,
                format!(
                    "randr: {}'s CRTC cannot turn {} degrees",
                    o.id,
                    (t.transform & 3) * 90
                ),
            ));
        }
        let [w, h] = target_size(o, t);
        configs.push(CrtcConfig {
            crtc: xo.crtc,
            rect: [t.position[0], t.position[1], w, h],
            mode: *mode,
            rotation: u16::from(rotation),
        });
    }
    let width = configs
        .iter()
        .map(|c| c.rect[0] + c.rect[2])
        .max()
        .unwrap_or(0);
    let height = configs
        .iter()
        .map(|c| c.rect[1] + c.rect[3])
        .max()
        .unwrap_or(0);
    Ok((configs, [width, height]))
}

/// Apply an arrangement as xrandr does: CRTCs that would not fit the new screen are turned
/// off, the screen takes its new size, then each CRTC its new configuration and the primary
/// its flag, all under one server grab, so clients see one change.
pub(super) fn arrange(display: Option<&str>, arrangement: &Arrangement) -> Result<()> {
    let s = connect(display).map_err(|e| Error::new(ErrorCode::BackendUnavailable, e))?;
    let snap = read(&s)?;
    // The screen's top-left corner is 0,0 in X.
    let targets = super::targets(&snap.outputs, arrangement, true)?;
    let (configs, [width, height]) = plan(&snap, &targets)?;
    let c = &s.conn;
    let range = c
        .randr_get_screen_size_range(s.root)
        .map_err(|e| failed("size range", e))?
        .reply()
        .map_err(|e| failed("size range", e))?;
    if width > range.max_width as i32 || height > range.max_height as i32 {
        return Err(Error::invalid(format!(
            "the displays would take {width}x{height}, and this X screen is at most {}x{}",
            range.max_width, range.max_height
        )));
    }
    let (width, height) = (
        width.max(range.min_width as i32) as u16,
        height.max(range.min_height as i32) as u16,
    );
    let primary = targets
        .iter()
        .find(|t| t.primary)
        .map(|t| snap.x[t.output].output);

    c.grab_server().map_err(|e| failed("grab", e))?;
    let result = (|| -> Result<()> {
        let set = |crtc: randr::Crtc,
                   x: i16,
                   y: i16,
                   mode: randr::Mode,
                   rotation: u16,
                   outputs: &[randr::Output]|
         -> Result<()> {
            let reply = c
                .randr_set_crtc_config(
                    crtc,
                    x11rb::CURRENT_TIME,
                    snap.config_timestamp,
                    x,
                    y,
                    mode,
                    Rotation::from(rotation),
                    outputs,
                )
                .map_err(|e| failed("set CRTC", e))?
                .reply()
                .map_err(|e| {
                    Error::internal(format!("the X server refused the arrangement: {e}"))
                })?;
            if reply.status != SetConfig::SUCCESS {
                return Err(Error::internal(format!(
                    "the X server refused the arrangement (RRSetCrtcConfig status {:?})",
                    reply.status
                )));
            }
            Ok(())
        };
        // Off first: every CRTC that would not fit the new screen as it is now.
        let mut off = Vec::new();
        for (crtc, info) in &snap.crtcs {
            if info.mode == 0 {
                continue;
            }
            // (A CRTC's new configuration always fits: the size is made to hold them all.)
            let fits = info.x as i32 + info.width as i32 <= width as i32
                && info.y as i32 + info.height as i32 <= height as i32;
            if !fits {
                set(*crtc, 0, 0, 0, u16::from(Rotation::ROTATE0), &[])?;
                off.push(*crtc);
            }
        }
        if [width, height] != s.size {
            // Keep the screen's density, or 96 dpi if it has none.
            let mm = |px: u16, i: usize| {
                if s.size[i] == 0 || s.mm[i] == 0 {
                    (px as f64 * 25.4 / 96.0).round() as u32
                } else {
                    (px as f64 * s.mm[i] as f64 / s.size[i] as f64).round() as u32
                }
            };
            c.randr_set_screen_size(s.root, width, height, mm(width, 0), mm(height, 1))
                .map_err(|e| failed("screen size", e))?
                .check()
                .map_err(|e| {
                    Error::internal(format!(
                        "the X server refused a {width}x{height} screen: {e}"
                    ))
                })?;
        }
        for n in &configs {
            let (_, info) = snap
                .crtcs
                .iter()
                .find(|(c, _)| *c == n.crtc)
                .expect("planned from these CRTCs");
            let same = n.rect
                == [
                    info.x as i32,
                    info.y as i32,
                    info.width as i32,
                    info.height as i32,
                ]
                && n.mode == info.mode
                && n.rotation == u16::from(info.rotation);
            if same && !off.contains(&n.crtc) {
                continue;
            }
            set(
                n.crtc,
                n.rect[0] as i16,
                n.rect[1] as i16,
                n.mode,
                n.rotation,
                &info.outputs,
            )?;
        }
        if let Some(p) = primary.filter(|p| *p != snap.primary) {
            c.randr_set_output_primary(s.root, p)
                .map_err(|e| failed("primary", e))?
                .check()
                .map_err(|e| failed("primary", e))?;
        }
        Ok(())
    })();
    let ungrab = c
        .ungrab_server()
        .map_err(|e| failed("ungrab", e))
        .and_then(|_| c.flush().map_err(|e| failed("flush", e)));
    result.and(ungrab)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotations_are_transforms() {
        for t in 0..8 {
            assert_eq!(transform(rotation(t)), t);
        }
        assert_eq!(rotation(1), Rotation::ROTATE90, "xrandr --rotate left");
        assert_eq!(transform(Rotation::ROTATE270), 3);
    }

    #[test]
    fn refresh_of_a_mode_line() {
        // CVT-RB 1920x1080@60: 138.5 MHz over 2080x1111.
        let m = randr::ModeInfo {
            id: 1,
            width: 1920,
            height: 1080,
            dot_clock: 138_500_000,
            htotal: 2080,
            vtotal: 1111,
            ..Default::default()
        };
        assert!((refresh(&m) - 59.934).abs() < 0.001, "{}", refresh(&m));
        let i = randr::ModeInfo {
            mode_flags: ModeFlag::INTERLACE,
            ..m
        };
        assert!((refresh(&i) - 119.87).abs() < 0.01);
    }

    /// Start `Xvfb :<n>` and wait for its socket; `None` (saying why) where there is none.
    fn xvfb() -> Option<(std::process::Child, String)> {
        let n = 90 + std::process::id() % 200;
        let display = format!(":{n}");
        let mut child = match std::process::Command::new("Xvfb")
            // An X server resets when its last client goes, refusing connections meanwhile;
            // every call here is a client of its own.
            .args([
                display.as_str(),
                "-screen",
                "0",
                "1280x720x24",
                "-nolisten",
                "tcp",
                "-noreset",
            ])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            Ok(c) => c,
            Err(e) => {
                eprintln!("skipped: cannot start Xvfb ({e})");
                return None;
            }
        };
        // Its socket may be only the abstract one (WSLg mounts /tmp/.X11-unix read-only), so
        // the kernel's list of sockets is asked.
        let socket = format!("/tmp/.X11-unix/X{n}");
        let listening = || {
            std::path::Path::new(&socket).exists()
                || std::fs::read_to_string("/proc/net/unix")
                    .is_ok_and(|l| l.lines().any(|l| l.ends_with(&format!("@{socket}"))))
        };
        for _ in 0..100 {
            if listening() && probe(Some(&display)).is_ok() {
                return Some((child, display));
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        eprintln!("skipped: Xvfb {display} did not start");
        let _ = child.kill();
        let _ = child.wait();
        None
    }

    #[test]
    fn lists_and_arranges_xvfbs_screen() {
        let Some((mut child, display)) = xvfb() else {
            return;
        };
        let result = std::panic::catch_unwind(|| {
            let outs = outputs(Some(&display)).unwrap();
            assert!(
                !outs.is_empty(),
                "Xvfb's RandR lists its screen as an output"
            );
            let o = &outs[0];
            let d = o.host_display(std::slice::from_ref(&o.id));
            eprintln!(
                "Xvfb lists {} at {:?}, modes {:?}",
                d.id,
                d.bounds,
                d.modes.iter().map(|m| m.name()).collect::<Vec<_>>()
            );
            assert_eq!(&d.bounds[..2], &[0, 0]);
            assert!(d.primary, "the only output is the primary");
            // Where it is, and the primary: a whole configuration that changes nothing.
            let same = Arrangement {
                origins: vec![(o.id.clone(), [0, 0])],
                primary: o.id.clone(),
                mode: None,
                rotation: None,
            };
            arrange(Some(&display), &same).unwrap();
            assert_eq!(outputs(Some(&display)).unwrap()[0].position, [0, 0]);
            // A position off the origin comes back at 0,0: X's screen starts there.
            let moved = Arrangement {
                origins: vec![(o.id.clone(), [100, 50])],
                ..same.clone()
            };
            arrange(Some(&display), &moved).unwrap();
            assert_eq!(outputs(Some(&display)).unwrap()[0].position, [0, 0]);
            // Xvfb offers only its screen's size; give its output an 800x600 mode at 60 Hz
            // (RRCreateMode, RRAddOutputMode), and put the output in it: the screen shrinks
            // to fit, and the CRTC takes the mode.
            let s = connect(Some(&display)).unwrap();
            let res = s
                .conn
                .randr_get_screen_resources_current(s.root)
                .unwrap()
                .reply()
                .unwrap();
            let info = randr::ModeInfo {
                width: 800,
                height: 600,
                dot_clock: 800 * 600 * 60,
                htotal: 800,
                vtotal: 600,
                ..Default::default()
            };
            let mode = s
                .conn
                .randr_create_mode(s.root, info, b"800x600")
                .unwrap()
                .reply()
                .unwrap()
                .mode;
            s.conn
                .randr_add_output_mode(res.outputs[0], mode)
                .unwrap()
                .check()
                .unwrap();
            let listed =
                outputs(Some(&display)).unwrap()[0].host_display(std::slice::from_ref(&o.id));
            let small = *listed
                .modes
                .iter()
                .find(|m| m.width == 800)
                .expect("the new mode is listed");
            assert_eq!(small.refresh, 60.0);
            arrange(
                Some(&display),
                &Arrangement {
                    mode: Some((o.id.clone(), small)),
                    ..same.clone()
                },
            )
            .unwrap();
            let now = outputs(Some(&display)).unwrap()[0].host_display(&[]);
            assert_eq!(
                (now.bounds, now.mode.map(|m| m.width)),
                ([0, 0, 800, 600], Some(800))
            );
            // And back, which grows the screen first.
            let big = *listed.modes.iter().find(|m| m.width == 1280).unwrap();
            arrange(
                Some(&display),
                &Arrangement {
                    mode: Some((o.id.clone(), big)),
                    ..same.clone()
                },
            )
            .unwrap();
            assert_eq!(
                outputs(Some(&display)).unwrap()[0].host_display(&[]).bounds,
                [0, 0, 1280, 720]
            );
            // A quarter turn: the CRTC takes the mode on its side, or says it cannot (refused,
            // not skipped).
            match arrange(
                Some(&display),
                &Arrangement {
                    rotation: Some((o.id.clone(), 90)),
                    ..same.clone()
                },
            ) {
                Ok(()) => {
                    let now = outputs(Some(&display)).unwrap()[0].host_display(&[]);
                    assert_eq!((now.rotation, now.bounds), (90, [0, 0, 720, 1280]));
                }
                Err(e) => {
                    eprintln!("Xvfb's CRTC does not rotate: {}", e.message);
                    assert_eq!(e.code, ErrorCode::Unsupported, "{}", e.message);
                }
            }
        });
        let _ = child.kill();
        let _ = child.wait();
        if let Err(p) = result {
            std::panic::resume_unwind(p);
        }
    }
}
