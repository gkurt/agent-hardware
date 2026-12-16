//! This Mac's host settings: the default sound devices through CoreAudio, and where displays
//! go through CoreGraphics' display configuration (docs/DESIGN.md, "Host settings").
//!
//! The main display is the one at 0,0, and there is no public call to rotate a display, so
//! rotation is the one placement this Mac refuses. Arrangements are applied for the login
//! session by a helper process (`cg::configure_out_of_process` says why), so they outlive the
//! daemon: it records where the user's displays were, and puts them back on unplug, or the
//! next daemon does after a crash.

use crate::cg::{self, DisplayId};
use crate::coreaudio::CoreAudioSettings;
use agent_hardware_core::{
    Arrangement, AudioDirection, AudioEndpoint, AudioRole, DisplaySettingStatus, Error, ErrorCode,
    HostDisplay, HostMode, HostSettingStatus, HostSettings, Result,
};

pub struct MacHost;

fn host_mode(m: cg::Mode) -> HostMode {
    HostMode {
        width: m.pixel_width as u32,
        height: m.pixel_height as u32,
        points: [m.width as u32, m.height as u32],
        refresh: m.refresh,
    }
}

fn display_id(id: &str) -> Result<DisplayId> {
    id.parse()
        .map_err(|_| Error::invalid(format!("'{id}' is not a macOS display id")))
}

impl HostSettings for MacHost {
    fn audio_status(&self) -> HostSettingStatus {
        CoreAudioSettings.audio_status()
    }

    fn roles(&self, direction: AudioDirection) -> &'static [AudioRole] {
        CoreAudioSettings.roles(direction)
    }

    fn endpoints(&self) -> Result<Vec<AudioEndpoint>> {
        CoreAudioSettings.endpoints()
    }

    fn default_endpoint(
        &self,
        direction: AudioDirection,
        role: AudioRole,
    ) -> Result<Option<String>> {
        CoreAudioSettings.default_endpoint(direction, role)
    }

    fn set_default_endpoint(
        &self,
        direction: AudioDirection,
        role: AudioRole,
        endpoint: &str,
    ) -> Result<()> {
        CoreAudioSettings.set_default_endpoint(direction, role, endpoint)
    }

    fn exists(&self, direction: AudioDirection, endpoint: &str) -> bool {
        CoreAudioSettings.exists(direction, endpoint)
    }

    fn display_status(&self) -> DisplaySettingStatus {
        DisplaySettingStatus {
            via: "coregraphics",
            available: true,
            position: true,
            mode: true,
            // HiDPI is a mode of its own on a Mac; a display offers it or not.
            scale: true,
            rotate: false,
            primary: true,
            primary_at_origin: true,
            top_left_at_origin: false,
            reason: None,
        }
    }

    fn displays(&self, with_modes: &[String]) -> Result<Vec<HostDisplay>> {
        Ok(cg::online()
            .into_iter()
            .map(|id| {
                let [x, y, w, h] = cg::bounds(id);
                let key = id.to_string();
                HostDisplay {
                    name: cg::name(id),
                    bounds: [
                        x.round() as i32,
                        y.round() as i32,
                        w.round() as i32,
                        h.round() as i32,
                    ],
                    primary: cg::is_main(id),
                    rotation: cg::rotation(id),
                    mirrors: cg::mirrors(id).map(|m| m.to_string()),
                    mode: cg::mode(id).map(host_mode),
                    modes: if with_modes.contains(&key) {
                        cg::modes(id).into_iter().map(host_mode).collect()
                    } else {
                        Vec::new()
                    },
                    id: key,
                }
            })
            .collect())
    }

    fn arrange(&self, arrangement: &Arrangement) -> Result<()> {
        if arrangement.rotation.is_some() {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "coregraphics cannot rotate a display: macOS has no public call for it",
            ));
        }
        let moves: Vec<(DisplayId, (i32, i32))> = arrangement
            .origins
            .iter()
            .map(|(id, [x, y])| Ok((display_id(id)?, (*x, *y))))
            .collect::<Result<_>>()?;
        let mode = match &arrangement.mode {
            Some((id, m)) => {
                let id = display_id(id)?;
                let want = cg::modes(id)
                    .into_iter()
                    .find(|c| host_mode(*c) == *m)
                    .ok_or_else(|| {
                        Error::invalid(format!("display {id} no longer offers {}", m.name()))
                    })?;
                vec![(id, want)]
            }
            None => Vec::new(),
        };
        cg::arrange(&moves, &mode).map_err(|e| {
            Error::new(
                ErrorCode::Internal,
                format!("the WindowServer refused the arrangement (CGError {e})"),
            )
        })
    }
}
