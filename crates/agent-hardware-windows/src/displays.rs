//! Where displays go on Windows: the CCD API (Connecting and Configuring Displays,
//! `QueryDisplayConfig` and `SetDisplayConfig`), as the Settings app's Display page uses it
//! (docs/DESIGN.md, "Host settings").
//!
//! A display is a path in the active topology: a source (a piece of the desktop, with its
//! origin and size) shown on a target (a monitor, in its own mode). The desktop's origin is the
//! primary display's top-left corner, so making a display primary is moving every display so
//! it is at 0,0, which the core's planner does (`primary_at_origin`). Two paths on one source
//! are a clone: the second mirrors the first.
//!
//! A display's id is its target's adapter LUID and target id, `<luid hex>-<target id>`: target
//! ids restart per adapter, so only the pair names one monitor, and neither changes while the
//! monitor stays connected, unlike its `\\.\DISPLAYn` name, which Windows hands out again on
//! every topology change. An LUID lasts until the adapter restarts, which outlives any session.
//!
//! An arrangement is applied with `SDC_APPLY` and without `SDC_SAVE_TO_DATABASE`, so Windows
//! keeps nothing of it: the next topology change (a display plugged or unplugged) brings back
//! what the database holds for the new set of displays. Scale is per-monitor DPI, set only
//! through undocumented `DisplayConfigSetDeviceInfo` types, so it is UNSUPPORTED.

use agent_hardware_core::{
    Arrangement, DisplaySettingStatus, Error, ErrorCode, HostDisplay, HostMode, Result,
};
use std::collections::{BTreeMap, BTreeSet};
use windows::core::PCWSTR;
use windows::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig, SetDisplayConfig,
    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
    DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE,
    DISPLAYCONFIG_MODE_INFO_TYPE_TARGET, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_RATIONAL,
    DISPLAYCONFIG_ROTATION, DISPLAYCONFIG_ROTATION_IDENTITY, DISPLAYCONFIG_ROTATION_ROTATE180,
    DISPLAYCONFIG_ROTATION_ROTATE270, DISPLAYCONFIG_ROTATION_ROTATE90,
    DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_SOURCE_MODE, DISPLAYCONFIG_TARGET_DEVICE_NAME,
    QDC_ONLY_ACTIVE_PATHS, SDC_ALLOW_CHANGES, SDC_APPLY, SDC_USE_SUPPLIED_DISPLAY_CONFIG,
};
use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, LUID, WIN32_ERROR,
};
use windows::Win32::Graphics::Gdi::{
    EnumDisplaySettingsW, DEVMODEW, DMDO_270, DMDO_90, ENUM_DISPLAY_SETTINGS_MODE,
};

/// `DISPLAYCONFIG_PATH_MODE_IDX_INVALID`: a path's mode index that points at no mode, which
/// with `SDC_ALLOW_CHANGES` lets Windows choose the target mode for the source's size and the
/// path's refresh rate.
const MODE_IDX_INVALID: u32 = 0xffff_ffff;

/// How many times a query is retried when the topology changed between sizing the buffers and
/// filling them (`ERROR_INSUFFICIENT_BUFFER`).
const QUERY_ATTEMPTS: usize = 4;

/// The 64-bit value of an adapter's LUID.
fn luid(l: LUID) -> u64 {
    l.LowPart as u64 | ((l.HighPart as u32 as u64) << 32)
}

/// A monitor's id: its adapter's LUID and its target id.
pub fn id(adapter_luid: u64, target_id: u32) -> String {
    format!("{adapter_luid:x}-{target_id}")
}

fn path_id(p: &DISPLAYCONFIG_PATH_INFO) -> String {
    id(luid(p.targetInfo.adapterId), p.targetInfo.id)
}

/// Degrees clockwise of a path's rotation.
fn degrees(r: DISPLAYCONFIG_ROTATION) -> u32 {
    match r {
        DISPLAYCONFIG_ROTATION_ROTATE90 => 90,
        DISPLAYCONFIG_ROTATION_ROTATE180 => 180,
        DISPLAYCONFIG_ROTATION_ROTATE270 => 270,
        _ => 0,
    }
}

fn rotation(degrees: u32) -> Result<DISPLAYCONFIG_ROTATION> {
    match degrees {
        0 => Ok(DISPLAYCONFIG_ROTATION_IDENTITY),
        90 => Ok(DISPLAYCONFIG_ROTATION_ROTATE90),
        180 => Ok(DISPLAYCONFIG_ROTATION_ROTATE180),
        270 => Ok(DISPLAYCONFIG_ROTATION_ROTATE270),
        other => Err(Error::invalid(format!(
            "a rotation is 0, 90, 180 or 270, not {other}"
        ))),
    }
}

fn sideways(degrees: u32) -> bool {
    degrees % 180 == 90
}

fn hz(r: DISPLAYCONFIG_RATIONAL) -> f64 {
    if r.Denominator == 0 {
        0.0
    } else {
        r.Numerator as f64 / r.Denominator as f64
    }
}

/// The active topology: every path Windows shows something on, and the modes they point at.
struct Topology {
    paths: Vec<DISPLAYCONFIG_PATH_INFO>,
    modes: Vec<DISPLAYCONFIG_MODE_INFO>,
}

fn failed(what: &str, code: WIN32_ERROR) -> Error {
    if code == ERROR_ACCESS_DENIED {
        // Windows refuses the CCD calls outside the session that owns the console: a service,
        // a remote desktop session, or a locked workstation.
        return Error::new(ErrorCode::BackendUnavailable, format!("{what}: Windows refused (this session does not own the console: locked, remote, or a service)"));
    }
    Error::new(
        ErrorCode::BackendUnavailable,
        format!(
            "{what}: {}",
            windows::core::Error::from(code.to_hresult()).message()
        ),
    )
}

impl Topology {
    fn query() -> Result<Topology> {
        for _ in 0..QUERY_ATTEMPTS {
            let (mut paths_len, mut modes_len) = (0u32, 0u32);
            // SAFETY: out-parameters.
            let sized = unsafe {
                GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut paths_len, &mut modes_len)
            };
            if sized != ERROR_SUCCESS {
                return Err(failed("reading the display topology", sized));
            }
            let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); paths_len as usize];
            let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); modes_len as usize];
            // SAFETY: the buffers hold the counts passed; Windows writes back how many it filled.
            let got = unsafe {
                QueryDisplayConfig(
                    QDC_ONLY_ACTIVE_PATHS,
                    &mut paths_len,
                    paths.as_mut_ptr(),
                    &mut modes_len,
                    modes.as_mut_ptr(),
                    None,
                )
            };
            if got == ERROR_INSUFFICIENT_BUFFER {
                continue;
            }
            if got != ERROR_SUCCESS {
                return Err(failed("reading the display topology", got));
            }
            paths.truncate(paths_len as usize);
            modes.truncate(modes_len as usize);
            return Ok(Topology { paths, modes });
        }
        Err(Error::new(
            ErrorCode::BackendUnavailable,
            "the display topology kept changing while it was read",
        ))
    }

    /// The index of a path's source mode, if it points at one.
    fn source_index(&self, p: &DISPLAYCONFIG_PATH_INFO) -> Option<usize> {
        // SAFETY: without QDC_VIRTUAL_MODE_AWARE the union is the plain mode index.
        let i = unsafe { p.sourceInfo.Anonymous.modeInfoIdx } as usize;
        self.modes
            .get(i)
            .filter(|m| m.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE)
            .map(|_| i)
    }

    fn source(&self, p: &DISPLAYCONFIG_PATH_INFO) -> Option<DISPLAYCONFIG_SOURCE_MODE> {
        // SAFETY: `source_index` checked the mode is a source mode.
        self.source_index(p)
            .map(|i| unsafe { self.modes[i].Anonymous.sourceMode })
    }

    fn find(&self, id: &str) -> Result<usize> {
        self.paths
            .iter()
            .position(|p| path_id(p) == id)
            .ok_or_else(|| Error::invalid(format!("Windows shows nothing on a display {id} now")))
    }

    /// The target mode a path points at, if any.
    fn target_index(&self, p: &DISPLAYCONFIG_PATH_INFO) -> Option<usize> {
        // SAFETY: as for the source, the plain mode index.
        let i = unsafe { p.targetInfo.Anonymous.modeInfoIdx } as usize;
        self.modes
            .get(i)
            .filter(|m| m.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_TARGET)
            .map(|_| i)
    }

    /// Every display but `ours`: which are on, where, how big, and turned how far.
    fn others(&self, ours: &str) -> BTreeMap<String, ([i32; 4], u32)> {
        self.paths
            .iter()
            .filter(|p| path_id(p) != ours)
            .filter_map(|p| {
                let s = self.source(p)?;
                Some((
                    path_id(p),
                    (
                        [s.position.x, s.position.y, s.width as i32, s.height as i32],
                        degrees(p.targetInfo.rotation),
                    ),
                ))
            })
            .collect()
    }
}

/// The displays as they were, to keep them so across a change of ours (see [`keep_others`]).
pub struct Snapshot(Topology);

pub fn snapshot() -> Option<Snapshot> {
    Topology::query().ok().map(Snapshot)
}

/// Whether Windows shows `id` now.
pub fn active(id: &str) -> bool {
    Topology::query().is_ok_and(|t| t.find(id).is_ok())
}

/// Put every display but `ours` back as `before` had it: which are on, where, in which mode.
/// Windows applies the layout its database holds for a set of monitors whenever the set changes
/// (seen on Windows 11 26300: plugging ours turned on a monitor the user had off, and unplugging
/// it turned off one the user had on), so a monitor of ours coming or going would otherwise
/// rearrange the user's. Ours, if Windows shows it, goes right of theirs, top edges aligned, as
/// on macOS. Applied without saving, like every arrangement here. Returns whether anything
/// changed.
pub fn keep_others(before: &Snapshot, ours: &str) -> Result<bool> {
    let before = &before.0;
    let now = Topology::query()?;
    if now.others(ours) == before.others(ours) {
        return Ok(false);
    }
    let mut paths = Vec::new();
    let mut modes = Vec::new();
    // A path with the modes it points at, copied into the new arrays.
    let mut take = |t: &Topology, p: &DISPLAYCONFIG_PATH_INFO| {
        let mut p = *p;
        if let Some(i) = t.source_index(&p) {
            p.sourceInfo.Anonymous.modeInfoIdx = modes.len() as u32;
            modes.push(t.modes[i]);
        }
        p.targetInfo.Anonymous.modeInfoIdx = match t.target_index(&p) {
            Some(i) => {
                modes.push(t.modes[i]);
                modes.len() as u32 - 1
            }
            None => MODE_IDX_INVALID,
        };
        paths.push(p);
    };
    for p in before.paths.iter().filter(|p| path_id(p) != ours) {
        take(before, p);
    }
    let theirs = before.others(ours);
    if let Ok(i) = now.find(ours) {
        take(&now, &now.paths[i]);
        let right = theirs.values().map(|(b, _)| b[0] + b[2]).max().unwrap_or(0);
        let top = theirs.values().map(|(b, _)| b[1]).min().unwrap_or(0);
        if let Some(Some(s)) = paths
            .last()
            .map(|p| unsafe { p.sourceInfo.Anonymous.modeInfoIdx } as usize)
            .map(|i| modes.get_mut(i))
        {
            // SAFETY: the source mode `take` copied for this path.
            let source = unsafe { &mut s.Anonymous.sourceMode };
            source.position.x = right;
            source.position.y = top;
        }
    }
    // SAFETY: arrays built from Windows' own paths and modes, every index pointing into `modes`.
    let applied = unsafe {
        SetDisplayConfig(
            Some(&paths),
            Some(&modes),
            SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES,
        )
    };
    match WIN32_ERROR(applied as u32) {
        ERROR_SUCCESS => Ok(true),
        code => Err(failed("putting the other displays back", code)),
    }
}

/// The monitor's own name (its EDID's), or `None` when Windows has none for it.
fn target_name(p: &DISPLAYCONFIG_PATH_INFO) -> Option<String> {
    let mut name = DISPLAYCONFIG_TARGET_DEVICE_NAME::default();
    name.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME;
    name.header.size = std::mem::size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32;
    name.header.adapterId = p.targetInfo.adapterId;
    name.header.id = p.targetInfo.id;
    // SAFETY: a header Windows fills the rest of the struct after.
    (unsafe { DisplayConfigGetDeviceInfo(&mut name.header) } == 0)
        .then(|| wide_str(&name.monitorFriendlyDeviceName))
        .filter(|s| !s.is_empty())
}

/// The source's GDI name, `\\.\DISPLAYn`, which the GDI calls take.
fn gdi_name(p: &DISPLAYCONFIG_PATH_INFO) -> Option<String> {
    let mut name = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
    name.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
    name.header.size = std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
    name.header.adapterId = p.sourceInfo.adapterId;
    name.header.id = p.sourceInfo.id;
    // SAFETY: as above.
    (unsafe { DisplayConfigGetDeviceInfo(&mut name.header) } == 0)
        .then(|| wide_str(&name.viewGdiDeviceName))
        .filter(|s| !s.is_empty())
}

fn wide_str(w: &[u16]) -> String {
    let end = w.iter().position(|&c| c == 0).unwrap_or(w.len());
    String::from_utf16_lossy(&w[..end])
}

/// The modes a source can be set to, unrotated, at 32 bits a pixel, each size and refresh once.
/// GDI lists them in the orientation the display is in now (a monitor on its side lists
/// 1080x1920), and says which with each mode's `dmDisplayOrientation`.
fn offered(gdi: &str) -> Vec<HostMode> {
    let name: Vec<u16> = gdi.encode_utf16().chain(std::iter::once(0)).collect();
    let mut seen = BTreeSet::new();
    let mut modes = Vec::new();
    for i in 0.. {
        let mut dm = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        // SAFETY: a NUL-terminated name and a DEVMODEW whose size field is set.
        if !unsafe {
            EnumDisplaySettingsW(
                PCWSTR(name.as_ptr()),
                ENUM_DISPLAY_SETTINGS_MODE(i),
                &mut dm,
            )
        }
        .as_bool()
        {
            break;
        }
        if dm.dmBitsPerPel != 32 {
            continue;
        }
        // SAFETY: the display fields of the union, which a display's DEVMODEW has.
        let orientation = unsafe { dm.Anonymous1.Anonymous2.dmDisplayOrientation };
        let (w, h) = if orientation == DMDO_90 || orientation == DMDO_270 {
            (dm.dmPelsHeight, dm.dmPelsWidth)
        } else {
            (dm.dmPelsWidth, dm.dmPelsHeight)
        };
        if seen.insert((w, h, dm.dmDisplayFrequency)) {
            modes.push(HostMode {
                width: w,
                height: h,
                points: [w, h],
                refresh: dm.dmDisplayFrequency as f64,
            });
        }
    }
    modes
}

pub fn status() -> DisplaySettingStatus {
    let reason = Topology::query().err().map(|e| e.message);
    DisplaySettingStatus {
        via: "displayconfig",
        available: reason.is_none(),
        position: true,
        mode: true,
        scale: false,
        rotate: true,
        primary: true,
        primary_at_origin: true,
        top_left_at_origin: false,
        reason,
    }
}

pub fn list(with_modes: &[String]) -> Result<Vec<HostDisplay>> {
    let topology = Topology::query()?;
    let mut out = Vec::new();
    for (i, p) in topology.paths.iter().enumerate() {
        let id = path_id(p);
        let Some(source) = topology.source(p) else {
            continue;
        };
        // A clone: an earlier path shows the same source, so this one mirrors it.
        let mirrors = topology.paths[..i]
            .iter()
            .find(|o| {
                luid(o.sourceInfo.adapterId) == luid(p.sourceInfo.adapterId)
                    && o.sourceInfo.id == p.sourceInfo.id
            })
            .map(path_id);
        // The source mode keeps the monitor's own size; the rotation turns it on the desktop.
        let rotation = degrees(p.targetInfo.rotation);
        let (w, h) = (source.width, source.height);
        let size = if sideways(rotation) {
            [h as i32, w as i32]
        } else {
            [w as i32, h as i32]
        };
        let gdi = gdi_name(p);
        out.push(HostDisplay {
            name: target_name(p)
                .or_else(|| gdi.clone())
                .unwrap_or_else(|| id.clone()),
            bounds: [source.position.x, source.position.y, size[0], size[1]],
            primary: source.position.x == 0 && source.position.y == 0 && mirrors.is_none(),
            rotation,
            mirrors,
            mode: Some(HostMode {
                width: w,
                height: h,
                points: [w, h],
                refresh: hz(p.targetInfo.refreshRate),
            }),
            modes: match &gdi {
                Some(gdi) if with_modes.contains(&id) => offered(gdi),
                _ => Vec::new(),
            },
            id,
        });
    }
    Ok(out)
}

pub fn arrange(arrangement: &Arrangement) -> Result<()> {
    let mut t = Topology::query()?;
    for (id, [x, y]) in &arrangement.origins {
        let p = t.find(id)?;
        let s = t
            .source_index(&t.paths[p])
            .ok_or_else(|| Error::internal(format!("display {id} has no source mode")))?;
        // SAFETY: a source mode, as `source_index` checked.
        let source = unsafe { &mut t.modes[s].Anonymous.sourceMode };
        source.position.x = *x;
        source.position.y = *y;
    }
    // The rotation and mode of ours: the source takes the mode's size, unrotated (Windows turns
    // it on the desktop by the path's rotation, seen on Windows 11 26300: a 1280x720 source
    // rotated 90 degrees is 720x1280 of desktop), the target the rotation and, for a new mode,
    // the refresh rate, with no target mode, so Windows picks the monitor's timing for them.
    let ours = arrangement
        .mode
        .as_ref()
        .map(|(id, _)| id)
        .or(arrangement.rotation.as_ref().map(|(id, _)| id));
    if let Some(id) = ours {
        let p = t.find(id)?;
        let s = t
            .source_index(&t.paths[p])
            .ok_or_else(|| Error::internal(format!("display {id} has no source mode")))?;
        if let Some((_, m)) = &arrangement.mode {
            // SAFETY: a source mode, as `source_index` checked.
            let source = unsafe { &mut t.modes[s].Anonymous.sourceMode };
            (source.width, source.height) = (m.width, m.height);
        }
        let path = &mut t.paths[p];
        if let Some((_, r)) = &arrangement.rotation {
            path.targetInfo.rotation = rotation(*r)?;
        }
        if let Some((_, m)) = &arrangement.mode {
            path.targetInfo.Anonymous.modeInfoIdx = MODE_IDX_INVALID;
            path.targetInfo.refreshRate = DISPLAYCONFIG_RATIONAL {
                Numerator: (m.refresh * 1000.0).round() as u32,
                Denominator: 1000,
            };
        }
    }
    // SAFETY: the topology Windows gave, changed in place; the slices are its own lengths.
    let applied = unsafe {
        SetDisplayConfig(
            Some(&t.paths),
            Some(&t.modes),
            SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES,
        )
    };
    match WIN32_ERROR(applied as u32) {
        ERROR_SUCCESS => Ok(()),
        code => Err(failed("applying the arrangement", code)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotations_round_trip() {
        for d in [0, 90, 180, 270] {
            assert_eq!(degrees(rotation(d).unwrap()), d);
        }
        assert!(rotation(45).is_err());
        assert_eq!(id(0x1_0000_cafe, 4352), "10000cafe-4352");
    }

    /// Reads the topology and every display's modes; changes nothing.
    #[test]
    fn lists_the_displays_windows_shows() {
        let status = status();
        if !status.available {
            eprintln!("skipping: {:?}", status.reason);
            return;
        }
        let ids: Vec<String> = list(&[]).unwrap().into_iter().map(|d| d.id).collect();
        let all = list(&ids).unwrap();
        assert!(
            !all.is_empty(),
            "an interactive session shows at least one display"
        );
        assert_eq!(all.iter().filter(|d| d.primary).count(), 1, "{all:?}");
        for d in &all {
            let m = d.mode.unwrap();
            assert!(
                d.modes
                    .iter()
                    .any(|o| o.width == m.width && o.height == m.height),
                "{} offers its own mode: {d:?}",
                d.id
            );
        }
    }
}
