//! Display layout on Linux: one implementation per compositor family (docs/DESIGN.md, "Linux
//! compositors"), chosen by probing the session each call, so a compositor started after the
//! daemon is found:
//!
//! - Under Wayland (`WAYLAND_DISPLAY`), the globals the compositor advertises: KWin's
//!   `kde_output_management_v2` ([`kwin`]), then `zwlr_output_manager_v1` (sway, river,
//!   labwc, Hyprland, niri, COSMIC: [`wlr`]); then Mutter, which is the D-Bus name
//!   `org.gnome.Mutter.DisplayConfig` being owned ([`mutter`]). Anything else (Weston, and
//!   WSLg, which is Weston) has no way to change the layout at run time. RandR is never used
//!   under Wayland: Xwayland's shows the layout but cannot change it.
//! - With no Wayland display and a `DISPLAY`, X11's RandR ([`randr`]), whatever the window
//!   manager.
//!
//! Each family reads its outputs into one model ([`Output`]), which becomes core's
//! [`HostDisplay`]; core plans an [`Arrangement`], and [`targets`] turns it into every output's
//! new place, mode, scale and transform, which each family applies as one configuration.
//! Every change is temporary: nothing is written to the compositor's saved configuration, and
//! the daemon puts the user's layout back itself.
//!
//! Rotation: core counts degrees clockwise, as the monitor is turned. RandR (`RR_Rotate_90`,
//! RandR 1.5 protocol section 5.1) and `wl_output.transform` (which wlr-output-management,
//! KWin and Mutter all use) name the same setting by the turn applied to the picture, 90
//! counter-clockwise: the picture a monitor turned 90 clockwise needs. So core's degrees and
//! those transforms are the same number, as `xrandr --rotate left` is GNOME's "Portrait Right".

mod edid;
mod kwin;
mod mutter;
mod randr;
mod wlr;

use agent_hardware_core::{
    Arrangement, DisplaySettingStatus, Error, ErrorCode, HostDisplay, HostMode, Result,
};

/// A compositor family this crate can place displays through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Family {
    Randr,
    Wlr,
    Mutter,
    Kwin,
}

impl Family {
    pub fn via(self) -> &'static str {
        match self {
            Family::Randr => "randr",
            Family::Wlr => "wlr-output-management",
            Family::Mutter => "mutter",
            Family::Kwin => "kwin",
        }
    }
}

impl Family {
    /// A family as `--compositor` names it.
    fn parse(name: &str) -> Result<Family> {
        match name.trim().to_ascii_lowercase().as_str() {
            "x11" | "randr" | "xrandr" => Ok(Family::Randr),
            "wlr" | "wlroots" | "wlr-output-management" => Ok(Family::Wlr),
            "mutter" | "gnome" => Ok(Family::Mutter),
            "kwin" | "kde" => Ok(Family::Kwin),
            other => Err(Error::invalid(format!(
                "--compositor '{other}' is not x11, mutter, kwin or wlr"
            ))),
        }
    }

    /// Why this session cannot be reached through this family, if it cannot.
    fn missing(self) -> Option<String> {
        let wayland = || std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
        let has = |global: &str| wlr::globals().is_ok_and(|g| g.iter().any(|x| x == global));
        match self {
            Family::Randr => randr::probe(None).err(),
            Family::Wlr if !wayland() => Some("wlr: no Wayland display (WAYLAND_DISPLAY) for the daemon".into()),
            Family::Wlr => (!has("zwlr_output_manager_v1")).then(|| "wlr: the compositor does not offer zwlr_output_manager_v1".into()),
            Family::Kwin if !wayland() => Some("kwin: no Wayland display (WAYLAND_DISPLAY) for the daemon".into()),
            Family::Kwin => (!(has("kde_output_management_v2") && has("kde_output_device_v2")))
                .then(|| "kwin: the compositor does not offer kde_output_management_v2 and kde_output_device_v2".into()),
            Family::Mutter => (!mutter::present()).then(|| "mutter: nothing owns org.gnome.Mutter.DisplayConfig on the session bus".into()),
        }
    }
}

/// The family `--compositor` chose, which the probe gives instead of its guess for as long as
/// the daemon runs, so putting the user's displays back goes the same way as placing ours.
static CHOSEN: std::sync::Mutex<Option<Family>> = std::sync::Mutex::new(None);

/// Choose a family over the probe's guess, once this session is seen to have it.
pub(crate) fn choose(name: &str) -> Result<()> {
    let family = Family::parse(name)?;
    if let Some(why) = family.missing() {
        return Err(unavailable(why));
    }
    *CHOSEN.lock().unwrap_or_else(|e| e.into_inner()) = Some(family);
    Ok(())
}

/// Which family this session has, or why none: the one chosen, or the one found.
pub(crate) fn probe() -> std::result::Result<Family, String> {
    if let Some(family) = *CHOSEN.lock().unwrap_or_else(|e| e.into_inner()) {
        return match family.missing() {
            None => Ok(family),
            Some(why) => Err(format!(
                "--compositor {} was chosen, but {why}",
                family.via()
            )),
        };
    }
    found()
}

/// The family this session's probe finds.
fn found() -> std::result::Result<Family, String> {
    let wayland = std::env::var_os("WAYLAND_DISPLAY").filter(|v| !v.is_empty());
    if wayland.is_some() {
        let globals = match wlr::globals() {
            Ok(g) => g,
            Err(e) => return Err(format!("the Wayland compositor does not answer: {e}")),
        };
        if globals.iter().any(|g| g == "kde_output_management_v2")
            && globals.iter().any(|g| g == "kde_output_device_v2")
        {
            return Ok(Family::Kwin);
        }
        if globals.iter().any(|g| g == "zwlr_output_manager_v1") {
            return Ok(Family::Wlr);
        }
        if mutter::present() {
            return Ok(Family::Mutter);
        }
        return Err("this Wayland compositor offers no way to arrange displays at run time (none of \
                    wlr-output-management, KWin's output management or Mutter's DisplayConfig); Weston, \
                    and WSLg, which is Weston, have none"
            .into());
    }
    if std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty()) {
        return randr::probe(None).map(|()| Family::Randr);
    }
    Err("no graphical session: neither WAYLAND_DISPLAY nor DISPLAY is set for the daemon".into())
}

/// What `family` can change.
pub(crate) fn status(family: Family) -> DisplaySettingStatus {
    let all = DisplaySettingStatus {
        via: family.via(),
        available: true,
        position: true,
        mode: true,
        scale: true,
        rotate: true,
        primary: true,
        // X11's primary is a flag on an output, wherever it is; Wayland compositors have the
        // top-left corner at 0,0 and the primary anywhere.
        primary_at_origin: false,
        // X11's screen, Mutter's and KWin's layouts start at 0,0; the core plans for it, so
        // the daemon's check of where ours went compares what was applied.
        top_left_at_origin: true,
        reason: None,
    };
    match family {
        // RandR has no per-output scale.
        Family::Randr => DisplaySettingStatus {
            scale: false,
            ..all
        },
        // The protocol has no primary, and takes any origin.
        Family::Wlr => DisplaySettingStatus {
            primary: false,
            top_left_at_origin: false,
            ..all
        },
        // In Mutter's physical layout mode (X11, or Wayland without fractional scaling) a
        // scale changes no output's size, so it is not offered there.
        Family::Mutter => DisplaySettingStatus {
            scale: mutter::logical_layout(),
            ..all
        },
        Family::Kwin => all,
    }
}

fn unavailable(reason: String) -> Error {
    Error::new(ErrorCode::Unsupported, reason)
}

/// Every online output of this session's compositor.
fn outputs(family: Family) -> Result<Vec<Output>> {
    match family {
        Family::Randr => randr::outputs(None),
        Family::Wlr => wlr::outputs(),
        Family::Mutter => mutter::outputs(),
        Family::Kwin => kwin::outputs(),
    }
}

pub(crate) fn displays(with_modes: &[String]) -> Result<Vec<HostDisplay>> {
    let family = probe().map_err(unavailable)?;
    Ok(outputs(family)?
        .iter()
        .map(|o| o.host_display(with_modes))
        .collect())
}

pub(crate) fn display_of_usb(serial: &str) -> Option<String> {
    let family = probe().ok()?;
    outputs(family)
        .ok()?
        .into_iter()
        .find(|o| edid::is_ours(serial, &o.identity))
        .map(|o| o.id)
}

pub(crate) fn arrange(arrangement: &Arrangement) -> Result<()> {
    match probe().map_err(unavailable)? {
        Family::Randr => randr::arrange(None, arrangement),
        Family::Wlr => wlr::arrange(arrangement),
        Family::Mutter => mutter::arrange(arrangement),
        Family::Kwin => kwin::arrange(arrangement),
    }
}

/// The scales offered for a mode where any scale is (wlroots, KWin): the common steps of the
/// desktops' own settings, each giving a whole number of logical pixels at common sizes.
const SCALES: [f64; 7] = [1.0, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0];

/// One mode an output offers.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Mode {
    pub width: u32,
    pub height: u32,
    /// Hz.
    pub refresh: f64,
    /// The scales it can be used at.
    pub scales: Vec<f64>,
}

/// One output, in one model for every family.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Output {
    /// The connector: `HDMI-A-1`, `DP-2`; what `--position right-of:<id>` names.
    pub id: String,
    pub name: String,
    /// Top-left corner on the desktop.
    pub position: [i32; 2],
    /// `wl_output.transform` (0-7): the low two bits the rotation in quarter turns, 4 flipped.
    pub transform: u32,
    pub scale: f64,
    /// Positions and sizes are logical pixels, a mode's pixels divided by the scale (Wayland);
    /// otherwise the scale changes no size (X11, Mutter's physical layout mode).
    pub logical: bool,
    pub current: Option<usize>,
    pub modes: Vec<Mode>,
    pub primary: bool,
    /// The output this one shows the same picture as: it has no place of its own.
    pub mirrors: Option<String>,
    pub identity: edid::Identity,
}

/// Whether a transform turns the output on its side.
fn sideways(transform: u32) -> bool {
    transform & 1 == 1
}

impl Output {
    fn host_mode(&self, m: &Mode, scale: f64) -> HostMode {
        let s = if self.logical { scale } else { 1.0 };
        HostMode {
            width: m.width,
            height: m.height,
            points: [
                (m.width as f64 / s).round() as u32,
                (m.height as f64 / s).round() as u32,
            ],
            refresh: (m.refresh * 1000.0).round() / 1000.0,
        }
    }

    /// The scales a mode is offered at: its own, and the output's now, as that is in use.
    fn scales_of(&self, m: &Mode) -> Vec<f64> {
        if !self.logical {
            return vec![self.scale];
        }
        let mut all = m.scales.clone();
        if !all.iter().any(|s| (s - self.scale).abs() < 0.001) {
            all.push(self.scale);
        }
        all
    }

    pub fn host_display(&self, with_modes: &[String]) -> HostDisplay {
        let mode = self
            .current
            .and_then(|i| self.modes.get(i))
            .map(|m| self.host_mode(m, self.scale));
        let [w, h] = mode.map_or([0, 0], |m| m.points);
        let (w, h) = if sideways(self.transform) {
            (h, w)
        } else {
            (w, h)
        };
        let mut modes: Vec<HostMode> = Vec::new();
        if with_modes.contains(&self.id) {
            for m in &self.modes {
                for s in self.scales_of(m) {
                    let hm = self.host_mode(m, s);
                    if !modes.contains(&hm) {
                        modes.push(hm);
                    }
                }
            }
        }
        HostDisplay {
            id: self.id.clone(),
            name: self.name.clone(),
            bounds: [self.position[0], self.position[1], w as i32, h as i32],
            primary: self.primary,
            rotation: (self.transform & 3) * 90,
            mirrors: self.mirrors.clone(),
            mode,
            modes,
        }
    }
}

/// Where an output goes, in what mode, scale and transform.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Target {
    /// Index into the outputs.
    pub output: usize,
    pub position: [i32; 2],
    /// Index into its modes; `None` only for an output whose mode the compositor did not say.
    pub mode: Option<usize>,
    pub scale: f64,
    pub transform: u32,
    pub primary: bool,
}

impl Target {
    /// Whether this changes the output's mode, scale or transform.
    pub fn changes_mode(&self, o: &Output) -> bool {
        self.mode != o.current
            || (self.scale - o.scale).abs() > 0.0001
            || self.transform != o.transform
    }
}

/// Every placed output's target under `arrangement` (outputs that mirror another follow it,
/// and are left out). `top_left_at_origin`: the compositor wants the layout's top-left
/// corner at 0,0 (X11's screen starts there; Mutter and KWin refuse anything else), so every
/// output moves by the same amount to put it there.
pub(crate) fn targets(
    outputs: &[Output],
    arrangement: &Arrangement,
    top_left_at_origin: bool,
) -> Result<Vec<Target>> {
    for (id, _) in &arrangement.origins {
        if !outputs.iter().any(|o| o.id == *id) {
            return Err(Error::internal(format!(
                "display {id} is gone; the displays changed while it was being placed"
            )));
        }
    }
    let mut all = Vec::new();
    for (i, o) in outputs
        .iter()
        .enumerate()
        .filter(|(_, o)| o.mirrors.is_none())
    {
        let position = arrangement
            .origins
            .iter()
            .find(|(id, _)| *id == o.id)
            .map_or(o.position, |(_, p)| *p);
        let (mode, scale) = match &arrangement.mode {
            Some((id, want)) if *id == o.id => {
                let found = o
                    .modes
                    .iter()
                    .enumerate()
                    .filter(|(_, m)| {
                        m.width == want.width
                            && m.height == want.height
                            && (m.refresh - want.refresh).abs() < 0.5
                    })
                    .min_by(|(_, a), (_, b)| {
                        (a.refresh - want.refresh)
                            .abs()
                            .total_cmp(&(b.refresh - want.refresh).abs())
                    });
                let Some((index, m)) = found else {
                    return Err(Error::invalid(format!(
                        "display {id} no longer offers {}",
                        want.name()
                    )));
                };
                // The scale the mode was listed with: the offered one nearest to its points.
                let scale = if o.logical {
                    o.scales_of(m)
                        .into_iter()
                        .min_by(|a, b| {
                            (want.scale() - a)
                                .abs()
                                .total_cmp(&(want.scale() - b).abs())
                        })
                        .unwrap_or(o.scale)
                } else {
                    o.scale
                };
                (Some(index), scale)
            }
            _ => (o.current, o.scale),
        };
        let transform = match &arrangement.rotation {
            Some((id, degrees)) if *id == o.id => (o.transform & 4) | ((degrees / 90) & 3),
            _ => o.transform,
        };
        all.push(Target {
            output: i,
            position,
            mode,
            scale,
            transform,
            primary: arrangement.primary == o.id,
        });
    }
    if top_left_at_origin {
        let min_x = all.iter().map(|t| t.position[0]).min().unwrap_or(0);
        let min_y = all.iter().map(|t| t.position[1]).min().unwrap_or(0);
        for t in &mut all {
            t.position = [t.position[0] - min_x, t.position[1] - min_y];
        }
    }
    Ok(all)
}

/// The size an output takes on the desktop at a target: its mode turned with the transform,
/// in logical pixels where the family counts them.
pub(crate) fn target_size(o: &Output, t: &Target) -> [i32; 2] {
    let Some(m) = t.mode.and_then(|i| o.modes.get(i)) else {
        return [0, 0];
    };
    let s = if o.logical { t.scale } else { 1.0 };
    let (w, h) = (
        (m.width as f64 / s).round() as i32,
        (m.height as f64 / s).round() as i32,
    );
    if sideways(t.transform) {
        [h, w]
    } else {
        [w, h]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compositor_names() {
        assert_eq!(Family::parse("X11").unwrap(), Family::Randr);
        assert_eq!(Family::parse("gnome").unwrap(), Family::Mutter);
        assert_eq!(Family::parse("kde").unwrap(), Family::Kwin);
        assert_eq!(Family::parse("wlroots").unwrap(), Family::Wlr);
        assert_eq!(
            Family::parse("weston").unwrap_err().code,
            ErrorCode::InvalidArgs
        );
    }

    fn mode(width: u32, height: u32, refresh: f64) -> Mode {
        Mode {
            width,
            height,
            refresh,
            scales: SCALES.to_vec(),
        }
    }

    fn output(id: &str, position: [i32; 2], primary: bool) -> Output {
        Output {
            id: id.into(),
            name: id.into(),
            position,
            transform: 0,
            scale: 1.0,
            logical: true,
            current: Some(0),
            modes: vec![
                mode(1920, 1080, 60.0),
                mode(1920, 1080, 59.94),
                mode(1280, 720, 60.0),
            ],
            primary,
            mirrors: None,
            identity: edid::Identity::default(),
        }
    }

    fn arrangement(origins: &[(&str, [i32; 2])], primary: &str) -> Arrangement {
        Arrangement {
            origins: origins.iter().map(|(id, o)| (id.to_string(), *o)).collect(),
            primary: primary.into(),
            mode: None,
            rotation: None,
        }
    }

    #[test]
    fn an_output_becomes_a_host_display() {
        let mut o = output("HDMI-A-1", [1920, 0], false);
        o.scale = 1.5;
        o.transform = 1; // a quarter turn
        let d = o.host_display(&[]);
        assert_eq!(
            (
                d.bounds,
                d.rotation,
                d.mode.unwrap().width,
                d.mode.unwrap().points
            ),
            ([1920, 0, 720, 1280], 90, 1920, [1280, 720])
        );
        assert!(d.modes.is_empty(), "the modes only of ours");
        let ours = o.host_display(&["HDMI-A-1".into()]);
        // Three modes at seven scales, the current scale among them.
        assert_eq!(ours.modes.len(), 21);
        assert!(ours
            .modes
            .iter()
            .any(|m| m.width == 1280 && (m.scale() - 2.0).abs() < 0.01));
        // X11: one scale, and sizes are pixels.
        let x = Output {
            logical: false,
            scale: 1.0,
            transform: 2,
            ..output("DP-1", [0, 0], true)
        };
        let d = x.host_display(&["DP-1".into()]);
        assert_eq!(
            (d.bounds, d.rotation, d.modes.len()),
            ([0, 0, 1920, 1080], 180, 3)
        );
    }

    #[test]
    fn an_arrangement_becomes_every_outputs_target() {
        let outs = vec![
            output("eDP-1", [0, 0], true),
            output("USB-1", [1920, 0], false),
        ];
        let mut a = arrangement(&[("eDP-1", [0, 0]), ("USB-1", [-1280, 0])], "eDP-1");
        a.mode = Some(("USB-1".into(), outs[1].host_mode(&outs[1].modes[2], 1.0)));
        a.rotation = Some(("USB-1".into(), 270));
        let t = targets(&outs, &a, false).unwrap();
        assert_eq!(
            t[1],
            Target {
                output: 1,
                position: [-1280, 0],
                mode: Some(2),
                scale: 1.0,
                transform: 3,
                primary: false
            }
        );
        assert_eq!(
            t[0],
            Target {
                output: 0,
                position: [0, 0],
                mode: Some(0),
                scale: 1.0,
                transform: 0,
                primary: true
            }
        );
        assert!(t[1].changes_mode(&outs[1]) && !t[0].changes_mode(&outs[0]));
        assert_eq!(target_size(&outs[1], &t[1]), [720, 1280]);
        // Where the top-left corner must be 0,0, everything moves right.
        let t = targets(&outs, &a, true).unwrap();
        assert_eq!((t[0].position, t[1].position), ([1280, 0], [0, 0]));
    }

    #[test]
    fn a_mode_is_found_with_its_refresh_and_scale() {
        let outs = vec![output("eDP-1", [0, 0], true)];
        let mut a = arrangement(&[], "eDP-1");
        let listed = outs[0].host_display(&["eDP-1".into()]).modes;
        // 59.94 Hz, at 1.75: points rounded to 1097x617 still find 1.75.
        let want = *listed
            .iter()
            .find(|m| m.refresh < 60.0 && (m.scale() - 1.75).abs() < 0.01)
            .unwrap();
        a.mode = Some(("eDP-1".into(), want));
        let t = targets(&outs, &a, false).unwrap();
        assert_eq!((t[0].mode, t[0].scale), (Some(1), 1.75));
        a.mode = Some((
            "eDP-1".into(),
            HostMode {
                width: 800,
                height: 600,
                points: [800, 600],
                refresh: 60.0,
            },
        ));
        assert_eq!(
            targets(&outs, &a, false).unwrap_err().code,
            ErrorCode::InvalidArgs
        );
        let gone = arrangement(&[("DP-9", [0, 0])], "eDP-1");
        assert_eq!(
            targets(&outs, &gone, false).unwrap_err().code,
            ErrorCode::Internal
        );
    }

    #[test]
    fn a_rotation_keeps_a_flip() {
        let mut o = output("eDP-1", [0, 0], true);
        o.transform = 4 | 2;
        let mut a = arrangement(&[], "eDP-1");
        a.rotation = Some(("eDP-1".into(), 90));
        assert_eq!(targets(&[o], &a, false).unwrap()[0].transform, 5);
    }

    /// What this session's compositor is found to be, and its displays: run by hand in a
    /// desktop session (`cargo test -p agent-hardware-linux -- --ignored --nocapture session`).
    #[test]
    #[ignore = "reads the desktop session it runs in"]
    fn this_sessions_compositor() {
        let found = probe();
        eprintln!("probe: {found:?}");
        if let Ok(family) = found {
            eprintln!("status: {:?}", status(family));
            eprintln!("displays: {:#?}", displays(&[]));
        }
    }

    /// Arranges this session's outputs as the daemon would, through core's planner, checking
    /// each change took, then puts them back. Run inside a headless compositor with two
    /// outputs (`sway` with `WLR_BACKENDS=headless`, `mutter --headless --virtual-monitor`,
    /// `kwin_wayland --virtual`): `cargo test -p agent-hardware-linux -- --ignored live_`.
    #[test]
    #[ignore = "changes the session's display layout"]
    fn live_arrangements_take() {
        use agent_hardware_core::{plan_arrangement, DisplayLayout, PlacementArgs};
        let family = probe().expect("a compositor to arrange");
        // --compositor: the family found can be chosen by name; one this session lacks cannot.
        let absent = if family == Family::Kwin {
            "wlr"
        } else {
            "kwin"
        };
        assert_eq!(choose(absent).unwrap_err().code, ErrorCode::Unsupported);
        choose(family.via()).unwrap();
        assert_eq!(probe(), Ok(family));
        let st = status(family);
        eprintln!("{family:?}: {st:?}");
        let all = displays(&[]).unwrap();
        assert!(all.len() >= 2, "two outputs to arrange: {all:#?}");
        let ours = all
            .iter()
            .find(|d| !d.primary)
            .unwrap_or(&all[1])
            .id
            .clone();
        let other = all.iter().find(|d| d.id != ours).unwrap().id.clone();
        let before = DisplayLayout::of(&all, "");
        let place = |args: PlacementArgs| {
            let now = displays(std::slice::from_ref(&ours)).unwrap();
            let plan =
                plan_arrangement(&now, &ours, &args.parse().unwrap(), &st, |_| None).unwrap();
            arrange(&plan).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(500));
            let after = displays(&[]).unwrap();
            let me = after.iter().find(|d| d.id == ours).unwrap().clone();
            let want = plan.origins.iter().find(|(id, _)| *id == ours).unwrap().1;
            eprintln!(
                "{args:?} -> {:?} rot {} mode {:?} primary {}",
                me.bounds,
                me.rotation,
                me.mode.map(|m| m.name()),
                me.primary
            );
            assert_eq!([me.bounds[0], me.bounds[1]], want, "{args:?}: {after:#?}");
            (me, plan)
        };
        let (me, _) = place(PlacementArgs {
            position: Some(format!("left-of:{other}")),
            ..Default::default()
        });
        assert!(
            me.bounds[0] + me.bounds[2]
                <= displays(&[])
                    .unwrap()
                    .iter()
                    .find(|d| d.id == other)
                    .unwrap()
                    .bounds[0]
        );
        place(PlacementArgs {
            position: Some(format!("below:{other}")),
            ..Default::default()
        });
        if st.rotate {
            let (me, _) = place(PlacementArgs {
                rotate: Some(90),
                ..Default::default()
            });
            assert_eq!(me.rotation, 90);
            let (me, _) = place(PlacementArgs {
                rotate: Some(0),
                ..Default::default()
            });
            assert_eq!(me.rotation, 0);
        }
        if st.primary {
            let (me, _) = place(PlacementArgs {
                primary: true,
                ..Default::default()
            });
            assert!(me.primary, "ours is the primary");
        }
        let modes = displays(std::slice::from_ref(&ours))
            .unwrap()
            .into_iter()
            .find(|d| d.id == ours)
            .unwrap()
            .modes;
        let current = me.mode.unwrap();
        if let Some(m) = modes.iter().find(|m| {
            (m.width, m.height) != (current.width, current.height) && (m.scale() - 1.0).abs() < 0.01
        }) {
            let (me, _) = place(PlacementArgs {
                mode: Some(format!("{}x{}", m.width, m.height)),
                ..Default::default()
            });
            assert_eq!(
                (me.mode.unwrap().width, me.mode.unwrap().height),
                (m.width, m.height)
            );
        } else {
            eprintln!("only one mode offered: {modes:?}");
        }
        if st.scale {
            let (me, _) = place(PlacementArgs {
                scale: Some(2.0),
                position: Some(format!("right-of:{other}")),
                ..Default::default()
            });
            assert!((me.mode.unwrap().scale() - 2.0).abs() < 0.01, "{me:?}");
        }
        // Back: every output where it was, the primary too.
        let now = displays(&[]).unwrap();
        let origins: Vec<(String, [i32; 2])> = before
            .origins
            .iter()
            .map(|(id, o)| (id.clone(), *o))
            .collect();
        let primary = before.primary.clone().unwrap_or_else(|| other.clone());
        let _ = now;
        arrange(&Arrangement {
            origins,
            primary,
            mode: None,
            rotation: None,
        })
        .unwrap();
    }

    #[test]
    fn mirrors_have_no_target() {
        let outs = vec![
            output("eDP-1", [0, 0], true),
            Output {
                mirrors: Some("eDP-1".into()),
                ..output("HDMI-A-1", [0, 0], false)
            },
        ];
        let t = targets(&outs, &arrangement(&[("eDP-1", [0, 0])], "eDP-1"), true).unwrap();
        assert_eq!(t.len(), 1);
    }
}
