//! Display placement: where a display agent-hardware plugged goes on the desktop, in which
//! mode, and whether it is the primary (docs/DESIGN.md, "Host settings").
//!
//! The OS crates only apply an [`Arrangement`]: every display's origin, the mode of ours, and
//! the primary. Turning `--position right-of:primary --mode 1280x720` into one is the same on
//! every OS, so it is done here, where it is tested without a desktop: [`plan_arrangement`]
//! for a change, [`plan_layout_restore`] for putting the user's displays back.

use crate::{Error, ErrorCode, Restore, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;

/// The placement flags as the CLI sends them, unparsed.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PlacementArgs {
    /// `WIDTHxHEIGHT` or `WIDTHxHEIGHT@HZ`, in pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// `right-of|left-of|above|below:<device|primary|display>` or `x,y`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<String>,
    /// Pixels a point: 1, or 2 for a HiDPI ("Retina") mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<f64>,
    /// Degrees clockwise: 0, 90, 180 or 270.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rotate: Option<u32>,
    /// Make it the primary display: the one with the menu bar, or the taskbar.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub primary: bool,
    /// Which display API to go through where the OS has several (Linux: `x11`, `mutter`,
    /// `kwin`, `wlr`), over the one the daemon would find; it stays the daemon's choice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compositor: Option<String>,
}

impl PlacementArgs {
    /// No flag at all. `--compositor` alone is not empty: it chooses, and places nothing.
    pub fn is_empty(&self) -> bool {
        self.mode.is_none()
            && self.position.is_none()
            && self.scale.is_none()
            && self.rotate.is_none()
            && !self.primary
            && self.compositor.is_none()
    }

    pub fn parse(&self) -> Result<Placement> {
        let mode = self.mode.as_deref().map(ModeChoice::parse).transpose()?;
        let position = self.position.as_deref().map(Position::parse).transpose()?;
        if let Some(s) = self.scale {
            if !(s.is_finite() && (1.0..=4.0).contains(&s)) {
                return Err(Error::invalid(format!(
                    "--scale {s}: a scale is 1 to 4 pixels a point"
                )));
            }
        }
        if let Some(r) = self.rotate {
            if ![0, 90, 180, 270].contains(&r) {
                return Err(Error::invalid(format!(
                    "--rotate {r}: a rotation is 0, 90, 180 or 270"
                )));
            }
        }
        Ok(Placement {
            mode,
            position,
            scale: self.scale,
            rotate: self.rotate,
            primary: self.primary,
        })
    }
}

/// A mode asked for: a pixel size, and a refresh rate or the best one offered.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ModeChoice {
    pub width: u32,
    pub height: u32,
    pub refresh: Option<u32>,
}

impl ModeChoice {
    pub fn parse(input: &str) -> Result<Self> {
        let bad = || {
            Error::invalid(format!(
                "--mode '{input}' is not WIDTHxHEIGHT or WIDTHxHEIGHT@HZ"
            ))
        };
        let lower = input.trim().to_ascii_lowercase();
        let (size, refresh) = match lower.split_once('@') {
            Some((size, hz)) => (
                size.to_string(),
                Some(
                    hz.trim()
                        .trim_end_matches("hz")
                        .parse::<u32>()
                        .map_err(|_| bad())?,
                ),
            ),
            None => (lower, None),
        };
        let (w, h) = size.split_once('x').ok_or_else(bad)?;
        Ok(ModeChoice {
            width: w.trim().parse().map_err(|_| bad())?,
            height: h.trim().parse().map_err(|_| bad())?,
            refresh,
        })
    }
}

/// Which side of another display ours goes on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    RightOf,
    LeftOf,
    Above,
    Below,
}

/// The display a position is relative to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Anchor {
    /// Whichever display is the primary now.
    Primary,
    /// A device id of this session, or an OS display id as `host displays` lists it.
    Named(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Position {
    /// Edge to edge with another display, top or left edges aligned.
    Beside { side: Side, of: Anchor },
    /// The top-left corner at this point of the desktop, in the OS's desktop coordinates
    /// (points on macOS, pixels elsewhere).
    At { x: i32, y: i32 },
}

impl Position {
    pub fn parse(input: &str) -> Result<Self> {
        let s = input.trim();
        if let Some((side, of)) = s.split_once(':') {
            let side =
                match side.trim().to_ascii_lowercase().as_str() {
                    "right-of" | "right" => Side::RightOf,
                    "left-of" | "left" => Side::LeftOf,
                    "above" | "top" => Side::Above,
                    "below" | "bottom" => Side::Below,
                    other => return Err(Error::invalid(format!(
                        "--position: unknown side '{other}' (right-of, left-of, above or below)"
                    ))),
                };
            let of = match of.trim() {
                "" => {
                    return Err(Error::invalid(
                        "--position: name the display it goes beside, or primary",
                    ))
                }
                "primary" | "main" => Anchor::Primary,
                name => Anchor::Named(name.to_string()),
            };
            return Ok(Position::Beside { side, of });
        }
        let at = s.split_once(',').and_then(|(x, y)| {
            Some((x.trim().parse::<i32>().ok()?, y.trim().parse::<i32>().ok()?))
        });
        match at {
            Some((x, y)) => Ok(Position::At { x, y }),
            None => Err(Error::invalid(format!("--position '{input}' is not right-of|left-of|above|below:<display|primary>, or x,y"))),
        }
    }
}

/// A placement, parsed and checked for range; whether the OS can do it is
/// [`plan_arrangement`]'s to say.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Placement {
    pub mode: Option<ModeChoice>,
    pub position: Option<Position>,
    pub scale: Option<f64>,
    pub rotate: Option<u32>,
    pub primary: bool,
}

/// One mode a display offers, or is in. Its sizes are the display's own, unrotated: a 1920x1080
/// monitor turned 90 degrees is still in 1920x1080, and takes 1080x1920 on the desktop.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct HostMode {
    /// Pixels.
    pub width: u32,
    pub height: u32,
    /// The size it takes on the desktop: points on macOS (half the pixels in a HiDPI mode),
    /// the pixels elsewhere.
    pub points: [u32; 2],
    /// Hz.
    pub refresh: f64,
}

impl HostMode {
    pub fn scale(&self) -> f64 {
        if self.points[0] == 0 {
            1.0
        } else {
            self.width as f64 / self.points[0] as f64
        }
    }

    pub fn name(&self) -> String {
        let base = format!("{}x{}@{}", self.width, self.height, self.refresh.round());
        if (self.scale() - 1.0).abs() < 0.01 {
            base
        } else {
            format!("{base} scale {}", self.scale())
        }
    }
}

/// One display as the OS lists it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostDisplay {
    /// The OS's id for it: a CGDirectDisplayID on macOS.
    pub id: String,
    pub name: String,
    /// x, y, width, height on the desktop.
    pub bounds: [i32; 4],
    pub primary: bool,
    /// Degrees clockwise.
    pub rotation: u32,
    /// The display this one mirrors: it has no place of its own then.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mirrors: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<HostMode>,
    /// The modes it offers; only ours are listed (`host displays` leaves the user's out).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modes: Vec<HostMode>,
}

/// Whether, and how far, this machine can place displays.
#[derive(Debug, Clone, Serialize)]
pub struct DisplaySettingStatus {
    /// What placing goes through: `coregraphics`.
    pub via: &'static str,
    pub available: bool,
    pub position: bool,
    pub mode: bool,
    pub scale: bool,
    pub rotate: bool,
    pub primary: bool,
    /// The primary is the display at 0,0 (macOS, Windows), so making one the primary moves
    /// every display by the same amount.
    #[serde(skip)]
    pub primary_at_origin: bool,
    /// The desktop's top-left corner is 0,0 (X11, Mutter, KWin, which refuse a layout
    /// starting elsewhere), so a display placed left of or above the others moves them all.
    #[serde(skip)]
    pub top_left_at_origin: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl DisplaySettingStatus {
    /// A platform that places no displays yet.
    pub fn none(reason: &str) -> Self {
        DisplaySettingStatus {
            via: "none",
            available: false,
            position: false,
            mode: false,
            scale: false,
            rotate: false,
            primary: false,
            primary_at_origin: false,
            top_left_at_origin: false,
            reason: Some(reason.to_string()),
        }
    }
}

/// What the OS is to apply, in one transaction: where every display goes, which is the
/// primary, and the mode and rotation of ours if they change.
#[derive(Debug, Clone, PartialEq)]
pub struct Arrangement {
    pub origins: Vec<(String, [i32; 2])>,
    pub primary: String,
    /// Ours, and the mode it goes to.
    pub mode: Option<(String, HostMode)>,
    /// Ours, and its rotation in degrees clockwise; only where the status says `rotate`.
    pub rotation: Option<(String, u32)>,
}

/// Whether a rotation turns a display on its side, so it takes its mode's height as its width.
fn sideways(degrees: u32) -> bool {
    degrees % 180 == 90
}

/// Where the user's displays are: everything but one of ours.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayLayout {
    pub primary: Option<String>,
    pub origins: BTreeMap<String, [i32; 2]>,
}

impl DisplayLayout {
    /// The layout of every display but `ours`, and those that mirror another.
    pub fn of(displays: &[HostDisplay], ours: &str) -> Self {
        let others = displays
            .iter()
            .filter(|d| d.id != ours && d.mirrors.is_none());
        DisplayLayout {
            primary: displays
                .iter()
                .find(|d| d.primary && d.id != ours)
                .map(|d| d.id.clone()),
            origins: others
                .map(|d| (d.id.clone(), [d.bounds[0], d.bounds[1]]))
                .collect(),
        }
    }
}

/// What placing a display of ours did to the user's displays: where they were before the
/// first change, and where the last change left them. Kept until put back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayChange {
    /// Ours, as the OS names it.
    pub display: String,
    pub before: DisplayLayout,
    pub left: DisplayLayout,
}

fn unsupported(what: &str, status: &DisplaySettingStatus) -> Error {
    Error::new(
        ErrorCode::Unsupported,
        format!("{} cannot {what} here", status.via),
    )
    .with_details(json!({ "host_settings": { "displays": status } }))
}

/// The arrangement that puts `ours` where `placement` says, everything else staying where it
/// is. `named` turns a device id of this session into the OS's id for its display.
pub fn plan_arrangement(
    displays: &[HostDisplay],
    ours: &str,
    placement: &Placement,
    status: &DisplaySettingStatus,
    named: impl Fn(&str) -> Option<String>,
) -> Result<Arrangement> {
    let me = displays.iter().find(|d| d.id == ours).ok_or_else(|| {
        Error::new(
            ErrorCode::Internal,
            format!("the OS lists no display {ours}; it has not taken it into use yet"),
        )
    })?;
    if me.mirrors.is_some() {
        return Err(Error::new(
            ErrorCode::Internal,
            format!("display {ours} mirrors another, so it has no place of its own"),
        ));
    }
    if placement.rotate.is_some_and(|r| r != me.rotation) && !status.rotate {
        return Err(unsupported("rotate a display", status));
    }
    if placement.primary && !status.primary {
        return Err(unsupported("choose the primary display", status));
    }
    if placement.position.is_some() && !status.position {
        return Err(unsupported("move a display", status));
    }
    if placement.mode.is_some() && !status.mode {
        return Err(unsupported("change a display's mode", status));
    }

    // The mode: the one asked for, at the scale asked for or the one it has.
    let current_scale = me.mode.map_or(1.0, |m| m.scale());
    let mode = if placement.mode.is_some()
        || placement
            .scale
            .is_some_and(|s| (s - current_scale).abs() > 0.01)
    {
        let want = placement.mode.unwrap_or(ModeChoice {
            width: me.mode.map_or(0, |m| m.width),
            height: me.mode.map_or(0, |m| m.height),
            refresh: None,
        });
        let scale = placement.scale.unwrap_or(current_scale);
        let fits = |m: &&HostMode| {
            m.width == want.width
                && m.height == want.height
                && want
                    .refresh
                    .is_none_or(|hz| (m.refresh - hz as f64).abs() < 1.0)
                && (m.scale() - scale).abs() < 0.01
        };
        let best = me
            .modes
            .iter()
            .filter(fits)
            .max_by(|a, b| a.refresh.total_cmp(&b.refresh))
            .copied();
        let Some(best) = best else {
            let offered: Vec<String> = me.modes.iter().map(HostMode::name).collect();
            let asked = format!(
                "{}x{}{}{}",
                want.width,
                want.height,
                want.refresh.map(|hz| format!("@{hz}")).unwrap_or_default(),
                if (scale - 1.0).abs() < 0.01 {
                    String::new()
                } else {
                    format!(" scale {scale}")
                }
            );
            let err = Error::invalid(format!("display {ours} offers no mode {asked}"))
                .with_details(json!({ "modes": offered }));
            return Err(if placement.scale.is_some() && !status.scale {
                unsupported("change a display's scale", status)
            } else {
                err
            });
        };
        Some(best)
    } else {
        None
    };
    // Its size on the desktop: the mode's, turned with the rotation it ends up in.
    let rotation = placement.rotate.filter(|r| *r != me.rotation);
    let turned = sideways(rotation.unwrap_or(me.rotation));
    let size = match mode {
        Some(m) if turned => [m.points[1] as i32, m.points[0] as i32],
        Some(m) => [m.points[0] as i32, m.points[1] as i32],
        None if turned != sideways(me.rotation) => [me.bounds[3], me.bounds[2]],
        None => [me.bounds[2], me.bounds[3]],
    };

    // Its origin: beside another display, at a point, or where it is.
    let placed: Vec<&HostDisplay> = displays.iter().filter(|d| d.mirrors.is_none()).collect();
    let origin = match &placement.position {
        // Where it is; a new size keeps the edges that touch a neighbour, as the OS would
        // close the gap the other way otherwise (macOS keeps the desktop in one piece).
        None => {
            let [x, y, w, h] = me.bounds;
            let others = || placed.iter().filter(|d| d.id != ours);
            let right_touches = others().any(|d| {
                d.bounds[0] == x + w && d.bounds[1] < y + h && y < d.bounds[1] + d.bounds[3]
            });
            let bottom_touches = others().any(|d| {
                d.bounds[1] == y + h && d.bounds[0] < x + w && x < d.bounds[0] + d.bounds[2]
            });
            [
                if right_touches { x + w - size[0] } else { x },
                if bottom_touches { y + h - size[1] } else { y },
            ]
        }
        Some(Position::At { x, y }) => [*x, *y],
        Some(Position::Beside { side, of }) => {
            if matches!(of, Anchor::Primary) && !status.primary {
                return Err(unsupported("name a primary display to go beside", status));
            }
            let anchor = match of {
                Anchor::Primary => placed.iter().find(|d| d.primary).copied(),
                Anchor::Named(name) => {
                    let id = named(name).unwrap_or_else(|| name.clone());
                    placed.iter().find(|d| d.id == id).copied()
                }
            }
            .ok_or_else(|| {
                Error::invalid(format!(
                    "--position: no display {} to go beside",
                    match of {
                        Anchor::Primary => "primary".to_string(),
                        Anchor::Named(n) => n.clone(),
                    }
                ))
                .with_details(
                    json!({ "displays": placed.iter().map(|d| &d.id).collect::<Vec<_>>() }),
                )
            })?;
            if anchor.id == ours {
                return Err(Error::invalid(format!(
                    "--position: display {ours} cannot go beside itself"
                )));
            }
            let [ax, ay, aw, ah] = anchor.bounds;
            match side {
                Side::RightOf => [ax + aw, ay],
                Side::LeftOf => [ax - size[0], ay],
                Side::Above => [ax, ay - size[1]],
                Side::Below => [ax, ay + ah],
            }
        }
    };
    let rect = [origin[0], origin[1], size[0], size[1]];
    if let Some(other) = placed
        .iter()
        .find(|d| d.id != ours && overlap(rect, d.bounds))
    {
        return Err(Error::invalid(format!(
            "display {ours} at {},{} ({}x{}) would overlap display {} at {},{} ({}x{})",
            rect[0],
            rect[1],
            rect[2],
            rect[3],
            other.id,
            other.bounds[0],
            other.bounds[1],
            other.bounds[2],
            other.bounds[3]
        ))
        .with_details(
            json!({ "hint": "place it beside a display: --position right-of:<display>" }),
        ));
    }

    let primary = if placement.primary {
        ours.to_string()
    } else {
        placed
            .iter()
            .find(|d| d.primary)
            .map(|d| d.id.clone())
            .unwrap_or_else(|| ours.to_string())
    };
    let mut origins: Vec<(String, [i32; 2])> = placed
        .iter()
        .map(|d| {
            (
                d.id.clone(),
                if d.id == ours {
                    origin
                } else {
                    [d.bounds[0], d.bounds[1]]
                },
            )
        })
        .collect();
    if status.primary_at_origin {
        to_origin(&mut origins, &primary);
    }
    if status.top_left_at_origin {
        top_left_to_origin(&mut origins);
    }
    Ok(Arrangement {
        origins,
        primary,
        mode: mode.map(|m| (ours.to_string(), m)),
        rotation: rotation.map(|r| (ours.to_string(), r)),
    })
}

/// Move every display by the same amount, so `primary` is at 0,0.
fn to_origin(origins: &mut [(String, [i32; 2])], primary: &str) {
    if let Some([px, py]) = origins
        .iter()
        .find(|(id, _)| id == primary)
        .map(|(_, o)| *o)
    {
        for (_, o) in origins.iter_mut() {
            *o = [o[0] - px, o[1] - py];
        }
    }
}

/// Move every display by the same amount, so the top-left corner of them all is at 0,0.
fn top_left_to_origin(origins: &mut [(String, [i32; 2])]) {
    let x = origins.iter().map(|(_, o)| o[0]).min().unwrap_or(0);
    let y = origins.iter().map(|(_, o)| o[1]).min().unwrap_or(0);
    for (_, o) in origins.iter_mut() {
        *o = [o[0] - x, o[1] - y];
    }
}

fn overlap(a: [i32; 4], b: [i32; 4]) -> bool {
    a[0] < b[0] + b[2] && b[0] < a[0] + a[2] && a[1] < b[1] + b[3] && b[1] < a[1] + a[3]
}

/// The arrangement that puts the user's displays back as `change.before` had them, now that
/// ours goes: ours moves right of them, out of the way, until the OS removes it. `None` when
/// placing ours moved none of theirs. The user wins: if their displays are not where the
/// last change left them, someone arranged them since, and they stay.
pub fn plan_layout_restore(
    change: &DisplayChange,
    displays: &[HostDisplay],
    status: &DisplaySettingStatus,
) -> Restore<Arrangement> {
    if change.before == change.left {
        return Restore::Leave(String::new());
    }
    let now = DisplayLayout::of(displays, &change.display);
    // Already back (macOS gives a set of displays the arrangement it remembers for it, as soon
    // as ours is gone): that counts as put back, as for a default sound device.
    let back = !now.origins.is_empty()
        && now
            .origins
            .iter()
            .all(|(id, o)| change.before.origins.get(id).is_none_or(|b| b == o))
        && (change.before.primary.is_none() || now.primary == change.before.primary);
    let moved = !back
        && change
            .left
            .origins
            .iter()
            .any(|(id, o)| now.origins.get(id).is_some_and(|n| n != o));
    let primary_changed = !back
        && change.left.primary.is_some()
        && now.primary.is_some()
        && now.primary != change.left.primary;
    if moved || primary_changed {
        return Restore::Leave("the displays were arranged since; they stay".into());
    }
    let mut origins: Vec<(String, [i32; 2])> = now
        .origins
        .iter()
        .map(|(id, o)| (id.clone(), *change.before.origins.get(id).unwrap_or(o)))
        .collect();
    let right = displays
        .iter()
        .filter(|d| d.id != change.display && d.mirrors.is_none())
        .map(|d| {
            change
                .before
                .origins
                .get(&d.id)
                .map_or(d.bounds[0], |o| o[0])
                + d.bounds[2]
        })
        .max()
        .unwrap_or(0);
    let top = origins.iter().map(|(_, o)| o[1]).min().unwrap_or(0);
    if displays.iter().any(|d| d.id == change.display) {
        origins.push((change.display.clone(), [right, top]));
    }
    let primary = change
        .before
        .primary
        .clone()
        .filter(|p| now.origins.contains_key(p))
        .or(now.primary)
        .unwrap_or_else(|| change.display.clone());
    if status.primary_at_origin {
        to_origin(&mut origins, &primary);
    }
    if status.top_left_at_origin {
        top_left_to_origin(&mut origins);
    }
    Restore::Put(Arrangement {
        origins,
        primary,
        mode: None,
        rotation: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(w: u32, h: u32, scale: u32, hz: f64) -> HostMode {
        HostMode {
            width: w,
            height: h,
            points: [w / scale, h / scale],
            refresh: hz,
        }
    }

    fn display(id: &str, bounds: [i32; 4], primary: bool) -> HostDisplay {
        HostDisplay {
            id: id.into(),
            name: id.into(),
            bounds,
            primary,
            rotation: 0,
            mirrors: None,
            mode: Some(mode(bounds[2] as u32, bounds[3] as u32, 1, 60.0)),
            modes: vec![
                mode(1920, 1080, 1, 60.0),
                mode(1920, 1080, 1, 30.0),
                mode(1280, 720, 1, 60.0),
                mode(1920, 1080, 2, 60.0),
            ],
        }
    }

    fn mac() -> DisplaySettingStatus {
        DisplaySettingStatus {
            via: "coregraphics",
            available: true,
            position: true,
            mode: true,
            scale: true,
            rotate: false,
            primary: true,
            primary_at_origin: true,
            top_left_at_origin: false,
            reason: None,
        }
    }

    /// The built-in display, primary, and ours right of it.
    fn desk() -> Vec<HostDisplay> {
        vec![
            display("1", [0, 0, 1512, 982], true),
            display("9", [1512, 0, 1920, 1080], false),
        ]
    }

    fn plan(args: PlacementArgs) -> Result<Arrangement> {
        plan_arrangement(&desk(), "9", &args.parse()?, &mac(), |n| {
            (n == "disp1").then(|| "9".to_string())
        })
    }

    fn at(a: &Arrangement, id: &str) -> [i32; 2] {
        a.origins.iter().find(|(i, _)| i == id).unwrap().1
    }

    #[test]
    fn flags_parse() {
        assert_eq!(
            ModeChoice::parse("1280x720@60").unwrap(),
            ModeChoice {
                width: 1280,
                height: 720,
                refresh: Some(60)
            }
        );
        assert_eq!(ModeChoice::parse("1280X720").unwrap().refresh, None);
        assert!(ModeChoice::parse("1280").is_err());
        assert_eq!(
            Position::parse("left-of:primary").unwrap(),
            Position::Beside {
                side: Side::LeftOf,
                of: Anchor::Primary
            }
        );
        assert_eq!(
            Position::parse("below:disp2").unwrap(),
            Position::Beside {
                side: Side::Below,
                of: Anchor::Named("disp2".into())
            }
        );
        assert_eq!(
            Position::parse("-1920, 0").unwrap(),
            Position::At { x: -1920, y: 0 }
        );
        assert!(Position::parse("behind:primary").is_err());
        assert!(PlacementArgs {
            rotate: Some(45),
            ..Default::default()
        }
        .parse()
        .is_err());
        assert!(PlacementArgs {
            scale: Some(0.5),
            ..Default::default()
        }
        .parse()
        .is_err());
        assert!(PlacementArgs::default().is_empty());
    }

    #[test]
    fn beside_each_side_of_the_primary() {
        let p = |s: &str| {
            plan(PlacementArgs {
                position: Some(s.into()),
                ..Default::default()
            })
            .unwrap()
        };
        assert_eq!(at(&p("left-of:primary"), "9"), [-1920, 0]);
        assert_eq!(at(&p("above:primary"), "9"), [0, -1080]);
        assert_eq!(at(&p("below:primary"), "9"), [0, 982]);
        let a = p("right-of:1");
        assert_eq!(
            (at(&a, "9"), at(&a, "1"), a.primary.as_str()),
            ([1512, 0], [0, 0], "1")
        );
    }

    #[test]
    fn a_new_mode_changes_the_size_it_is_placed_with() {
        let a = plan(PlacementArgs {
            mode: Some("1280x720".into()),
            position: Some("left-of:primary".into()),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(a.mode, Some(("9".into(), mode(1280, 720, 1, 60.0))));
        assert_eq!(at(&a, "9"), [-1280, 0]);
        // The best refresh when none is asked, and a HiDPI mode is half the size in points.
        // Left of the primary, a smaller mode keeps it touching: its right edge stays.
        let left = vec![
            display("1", [0, 0, 1512, 982], true),
            display("9", [-1920, 0, 1920, 1080], false),
        ];
        let small = plan_arrangement(
            &left,
            "9",
            &PlacementArgs {
                mode: Some("1280x720".into()),
                ..Default::default()
            }
            .parse()
            .unwrap(),
            &mac(),
            |_| None,
        )
        .unwrap();
        assert_eq!(at(&small, "9"), [-1280, 0]);
        let best = plan(PlacementArgs {
            mode: Some("1920x1080".into()),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(best.mode.unwrap().1.refresh, 60.0);
        let hidpi = plan(PlacementArgs {
            scale: Some(2.0),
            position: Some("left-of:primary".into()),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(at(&hidpi, "9"), [-960, 0]);
    }

    #[test]
    fn a_mode_not_offered_lists_the_offered_ones() {
        let e = plan(PlacementArgs {
            mode: Some("1024x768".into()),
            ..Default::default()
        })
        .unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidArgs);
        assert!(e.details.unwrap()["modes"].as_array().unwrap().len() == 4);
    }

    #[test]
    fn primary_moves_everything_so_ours_is_at_the_origin() {
        let a = plan(PlacementArgs {
            primary: true,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            (at(&a, "9"), at(&a, "1"), a.primary.as_str()),
            ([0, 0], [-1512, 0], "9")
        );
        let left = plan(PlacementArgs {
            primary: true,
            position: Some("left-of:1".into()),
            ..Default::default()
        })
        .unwrap();
        assert_eq!((at(&left, "9"), at(&left, "1")), ([0, 0], [1920, 0]));
    }

    #[test]
    fn what_the_platform_cannot_do_says_so() {
        let e = plan(PlacementArgs {
            rotate: Some(90),
            ..Default::default()
        })
        .unwrap_err();
        assert_eq!(e.code, ErrorCode::Unsupported);
        assert!(
            plan(PlacementArgs {
                rotate: Some(0),
                ..Default::default()
            })
            .is_ok(),
            "the rotation it has"
        );
        let e = plan_arrangement(
            &desk(),
            "9",
            &Placement {
                primary: true,
                ..Default::default()
            },
            &DisplaySettingStatus::none("not yet"),
            |_| None,
        )
        .unwrap_err();
        assert_eq!(e.code, ErrorCode::Unsupported);
    }

    #[test]
    fn a_rotation_turns_the_size_it_is_placed_with() {
        let windows = DisplaySettingStatus {
            via: "displayconfig",
            rotate: true,
            scale: false,
            ..mac()
        };
        let rotate = |args: PlacementArgs, displays: &[HostDisplay]| {
            plan_arrangement(displays, "9", &args.parse().unwrap(), &windows, |_| None)
        };
        let a = rotate(
            PlacementArgs {
                rotate: Some(90),
                position: Some("left-of:primary".into()),
                ..Default::default()
            },
            &desk(),
        )
        .unwrap();
        assert_eq!(
            (a.rotation.clone(), at(&a, "9")),
            (Some(("9".into(), 90)), [-1080, 0])
        );
        // A new mode on a display already on its side: the mode's height is its width.
        let mut turned = desk();
        turned[1].bounds = [1512, 0, 1080, 1920];
        turned[1].rotation = 270;
        let m = rotate(
            PlacementArgs {
                mode: Some("1280x720".into()),
                position: Some("left-of:primary".into()),
                ..Default::default()
            },
            &turned,
        )
        .unwrap();
        assert_eq!((m.rotation.clone(), at(&m, "9")), (None, [-720, 0]));
        // Back to landscape: 1920 wide again.
        let back = rotate(
            PlacementArgs {
                rotate: Some(0),
                position: Some("left-of:primary".into()),
                ..Default::default()
            },
            &turned,
        )
        .unwrap();
        assert_eq!(
            (back.rotation.clone(), at(&back, "9")),
            (Some(("9".into(), 0)), [-1920, 0])
        );
        // A half turn keeps its size, and its place.
        assert!(rotate(
            PlacementArgs {
                rotate: Some(180),
                ..Default::default()
            },
            &desk()
        )
        .unwrap()
        .rotation
        .is_some());
    }

    #[test]
    fn a_desktop_starting_at_the_origin_moves_with_one_placed_left_or_above() {
        let x11 = DisplaySettingStatus {
            via: "randr",
            primary_at_origin: false,
            top_left_at_origin: true,
            ..mac()
        };
        let args = PlacementArgs {
            position: Some("left-of:primary".into()),
            ..Default::default()
        }
        .parse()
        .unwrap();
        let a = plan_arrangement(&desk(), "9", &args, &x11, |_| None).unwrap();
        assert_eq!(
            (at(&a, "9"), at(&a, "1"), a.primary.as_str()),
            ([0, 0], [1920, 0], "1")
        );
        // No primary to go beside where the platform has none (wlroots).
        let wlr = DisplaySettingStatus {
            via: "wlr-output-management",
            primary: false,
            primary_at_origin: false,
            ..mac()
        };
        assert_eq!(
            plan_arrangement(&desk(), "9", &args, &wlr, |_| None)
                .unwrap_err()
                .code,
            ErrorCode::Unsupported
        );
    }

    #[test]
    fn overlaps_and_bad_anchors_are_refused() {
        let e = plan(PlacementArgs {
            position: Some("100,100".into()),
            ..Default::default()
        })
        .unwrap_err();
        assert!(e.message.contains("overlap"), "{}", e.message);
        assert!(
            plan(PlacementArgs {
                position: Some("right-of:disp1".into()),
                ..Default::default()
            })
            .is_err(),
            "itself"
        );
        assert!(plan(PlacementArgs {
            position: Some("right-of:7".into()),
            ..Default::default()
        })
        .is_err());
    }

    #[test]
    fn the_users_displays_go_back_unless_moved_since() {
        // Ours was made primary: the built-in display moved left of it.
        let before = DisplayLayout::of(&desk(), "9");
        let now = vec![
            display("1", [-1512, 0, 1512, 982], false),
            display("9", [0, 0, 1920, 1080], true),
        ];
        let change = DisplayChange {
            display: "9".into(),
            before,
            left: DisplayLayout::of(&now, "9"),
        };
        let Restore::Put(a) = plan_layout_restore(&change, &now, &mac()) else {
            panic!("put back")
        };
        assert_eq!(
            (at(&a, "1"), at(&a, "9"), a.primary.as_str()),
            ([0, 0], [1512, 0], "1")
        );
        // The user dragged it since: it stays.
        let dragged = vec![
            display("1", [-1512, 300, 1512, 982], false),
            display("9", [0, 0, 1920, 1080], true),
        ];
        assert!(
            matches!(plan_layout_restore(&change, &dragged, &mac()), Restore::Leave(r) if !r.is_empty())
        );
        // Ours gone, and macOS put theirs back itself: that counts.
        let gone = vec![display("1", [0, 0, 1512, 982], true)];
        let Restore::Put(a) = plan_layout_restore(&change, &gone, &mac()) else {
            panic!("already back")
        };
        assert_eq!((at(&a, "1"), a.origins.len()), ([0, 0], 1));
        // Placing ours moved none of theirs: nothing to do.
        let still = DisplayChange {
            display: "9".into(),
            before: change.before.clone(),
            left: change.before.clone(),
        };
        assert!(
            matches!(plan_layout_restore(&still, &desk(), &mac()), Restore::Leave(r) if r.is_empty())
        );
    }
}
