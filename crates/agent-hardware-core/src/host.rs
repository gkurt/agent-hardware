//! Host settings: what the OS does with a device agent-hardware plugged, beyond the device
//! itself: the default microphone and speaker, and where a display goes (its planning is in
//! [`crate::placement`]; docs/DESIGN.md, "Host settings").
//!
//! A setting lives as long as the device it is about, as the device lives as long as the
//! daemon (principle 7): the daemon records what each change replaced and puts it back on
//! unplug. [`plan_restore`] decides what putting it back means when the user, or another
//! device, changed the setting in the meantime.

use crate::{Arrangement, DeviceKind, DisplaySettingStatus, Error, ErrorCode, HostDisplay, Result};
use serde::{Deserialize, Serialize};

/// Which way sound goes through an endpoint: into the computer (a microphone) or out of it
/// (a speaker).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AudioDirection {
    Input,
    Output,
}

impl AudioDirection {
    /// The direction of a device kind's sound, if it has one.
    pub fn of(kind: DeviceKind) -> Option<Self> {
        match kind {
            DeviceKind::Microphone => Some(AudioDirection::Input),
            DeviceKind::Speaker => Some(AudioDirection::Output),
            // Both ways at once: one direction cannot stand for it, so a headset is not made
            // a default sound device.
            DeviceKind::Headset => None,
            DeviceKind::Keyboard
            | DeviceKind::Mouse
            | DeviceKind::Gamepad
            | DeviceKind::Camera
            | DeviceKind::Storage
            | DeviceKind::Serial
            | DeviceKind::Touchscreen
            | DeviceKind::Pen
            | DeviceKind::SecurityKey
            | DeviceKind::Gps
            | DeviceKind::Sensors
            | DeviceKind::Battery
            | DeviceKind::Smartcard
            | DeviceKind::Display
            | DeviceKind::Printer
            | DeviceKind::Midi
            | DeviceKind::Scanner
            | DeviceKind::Printer3d
            | DeviceKind::Network
            | DeviceKind::Bluetooth
            | DeviceKind::Ble => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            AudioDirection::Input => "input",
            AudioDirection::Output => "output",
        }
    }
}

/// What a default sound device is the default for. Windows keeps one per role in each
/// direction (`ERole`: eConsole, eMultimedia, eCommunications); macOS has a default input,
/// a default output and the output for alert sounds; Linux sound servers have one default
/// per direction, which is `Console` here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AudioRole {
    /// The default device: what apps get when they ask for none in particular.
    Console,
    /// Windows: music and video.
    Multimedia,
    /// Windows: calls (the "default communication device").
    Communications,
    /// macOS: alert and system sounds.
    Alerts,
}

impl AudioRole {
    pub fn name(self) -> &'static str {
        match self {
            AudioRole::Console => "console",
            AudioRole::Multimedia => "multimedia",
            AudioRole::Communications => "communications",
            AudioRole::Alerts => "alerts",
        }
    }

    /// One role, or `None` for `all`: every role the platform has.
    pub fn parse_choice(input: &str) -> Result<Option<Self>> {
        match input.trim().to_ascii_lowercase().as_str() {
            "all" => Ok(None),
            "console" | "default" => Ok(Some(AudioRole::Console)),
            "multimedia" | "media" => Ok(Some(AudioRole::Multimedia)),
            "communications" | "communication" | "calls" => Ok(Some(AudioRole::Communications)),
            "alerts" | "alert" | "system" => Ok(Some(AudioRole::Alerts)),
            other => Err(Error::invalid(format!(
                "unknown role '{other}' (expected all, console, multimedia, communications or alerts)"
            ))),
        }
    }
}

/// One sound device as the OS lists it, and the roles it is the default for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AudioEndpoint {
    /// The OS's own name for it: a PulseAudio node name, a Windows MMDevice id.
    pub id: String,
    /// What the OS shows people.
    pub name: String,
    pub direction: AudioDirection,
    pub default_for: Vec<AudioRole>,
}

/// Whether, and how, this machine can change a host setting.
#[derive(Debug, Clone, Serialize)]
pub struct HostSettingStatus {
    /// What the setting goes through: `pulse`, `policy-config`.
    pub via: &'static str,
    pub available: bool,
    /// The roles a default can be set for, per direction.
    pub input_roles: Vec<AudioRole>,
    pub output_roles: Vec<AudioRole>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
}

/// The OS's default sound devices and display layout, as one OS crate changes them. Every
/// call may block on the sound system or the window server, so the daemon makes them off its
/// async threads.
pub trait HostSettings: Send + Sync {
    fn audio_status(&self) -> HostSettingStatus;

    /// The roles a default can be set for in this direction, most general first.
    fn roles(&self, direction: AudioDirection) -> &'static [AudioRole];

    /// Every sound device the OS lists now, both directions.
    fn endpoints(&self) -> Result<Vec<AudioEndpoint>>;

    /// The endpoint that is the default for `role` now, if any is.
    fn default_endpoint(
        &self,
        direction: AudioDirection,
        role: AudioRole,
    ) -> Result<Option<String>>;

    /// Make `endpoint` the default for `role`.
    fn set_default_endpoint(
        &self,
        direction: AudioDirection,
        role: AudioRole,
        endpoint: &str,
    ) -> Result<()>;

    /// The endpoint a USB device with this serial became, once the OS's sound system lists
    /// it. Backends that make the endpoint themselves say so through
    /// [`crate::Device::audio_endpoint`] instead.
    fn endpoint_of_usb(&self, _direction: AudioDirection, _serial: &str) -> Option<String> {
        None
    }

    /// Whether an endpoint is still there to be made the default.
    fn exists(&self, direction: AudioDirection, endpoint: &str) -> bool {
        self.endpoints().is_ok_and(|all| {
            all.iter()
                .any(|e| e.direction == direction && e.id == endpoint)
        })
    }

    /// What this machine can change about where displays go.
    fn display_status(&self) -> DisplaySettingStatus {
        DisplaySettingStatus::none("agent-hardware places no displays on this OS yet")
    }

    /// Every display the OS has online, with its place and mode; the modes each offers are
    /// listed for those in `with_modes` (ours).
    fn displays(&self, _with_modes: &[String]) -> Result<Vec<HostDisplay>> {
        Err(Error::new(
            ErrorCode::Unsupported,
            "agent-hardware places no displays on this OS yet",
        ))
    }

    /// The OS's id for the display a USB device with this serial became, found by the serial
    /// in its EDID (principle 10). Backends that make the display themselves say so through
    /// [`crate::Device::display_id`] instead.
    fn display_of_usb(&self, _serial: &str) -> Option<String> {
        None
    }

    /// Go through the display API named (`--compositor`) from now on, rather than the one
    /// found by probing, after checking this session has it. Only Linux has several.
    fn choose_compositor(&self, name: &str) -> Result<()> {
        Err(Error::new(
            ErrorCode::Unsupported,
            format!(
                "--compositor {name}: this OS has one display API, {}",
                self.display_status().via
            ),
        ))
    }

    /// Apply an arrangement in one transaction, for as long as this process runs at most.
    fn arrange(&self, _arrangement: &Arrangement) -> Result<()> {
        Err(Error::new(
            ErrorCode::Unsupported,
            "agent-hardware places no displays on this OS yet",
        ))
    }
}

/// The roles `choice` names on a platform that has `supported`: all of them for `None`.
pub fn chosen_roles(
    direction: AudioDirection,
    choice: Option<AudioRole>,
    supported: &[AudioRole],
) -> Result<Vec<AudioRole>> {
    match choice {
        None => Ok(supported.to_vec()),
        Some(role) if supported.contains(&role) => Ok(vec![role]),
        Some(role) => Err(Error::new(
            ErrorCode::Unsupported,
            format!(
                "this platform has no {} role for the default {}",
                role.name(),
                direction.name()
            ),
        )
        .with_details(serde_json::json!({ "roles": supported }))),
    }
}

/// A default this daemon set: for which role, which endpoint was ours, and the one it
/// replaced. Kept until put back, and in the daemon's history after, so a later restore can
/// see past endpoints of ours that are gone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioDefaultChange {
    pub direction: AudioDirection,
    pub role: AudioRole,
    pub ours: String,
    pub previous: Option<String>,
}

/// What putting a change back comes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Restore<T = String> {
    /// Make this endpoint the default again; apply this arrangement.
    Put(T),
    /// Change nothing, for this reason.
    Leave(String),
}

/// How many of our own endpoints a restore looks past before it gives up, so a history that
/// loops cannot hang it.
const MAX_CHAIN: usize = 64;

/// What to do with `change` now that its device goes. `current` is the default for its role
/// now. The user wins: if the default is no longer ours, it stays as it is. Otherwise the
/// default goes back to what ours replaced; if that was another endpoint of ours that is
/// gone, to what that one replaced, as `history` (every change this daemon made) says; and
/// if it was someone else's endpoint that is gone, the OS's own choice stands.
pub fn plan_restore(
    change: &AudioDefaultChange,
    current: Option<&str>,
    history: &[AudioDefaultChange],
    exists: impl Fn(&str) -> bool,
) -> Restore {
    // Already back: putting back one role can put back another with it (Windows sets the
    // multimedia default with the console one).
    if current.is_some()
        && current == change.previous.as_deref()
        && current != Some(change.ours.as_str())
    {
        return Restore::Put(change.previous.clone().unwrap_or_default());
    }
    if current != Some(change.ours.as_str()) {
        return Restore::Leave(match current {
            Some(now) => format!(
                "the default {} is {now} now, set since; it stays",
                change.role.name()
            ),
            None => format!("there is no default {} now; that stays", change.role.name()),
        });
    }
    let mut target = change.previous.clone();
    for _ in 0..MAX_CHAIN {
        let Some(t) = target else {
            return Restore::Leave(format!(
                "there was no default {} before",
                change.role.name()
            ));
        };
        // Ours is going, so it is never what the default goes back to.
        if t != change.ours && exists(&t) {
            return Restore::Put(t);
        }
        match history
            .iter()
            .rev()
            .find(|h| h.direction == change.direction && h.role == change.role && h.ours == t)
        {
            Some(earlier) => target = earlier.previous.clone(),
            None => {
                return Restore::Leave(format!(
                    "the earlier default {t} is gone; the OS's choice stands"
                ))
            }
        }
    }
    Restore::Leave("the defaults this daemon set loop; the OS's choice stands".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(ours: &str, previous: Option<&str>) -> AudioDefaultChange {
        AudioDefaultChange {
            direction: AudioDirection::Input,
            role: AudioRole::Console,
            ours: ours.into(),
            previous: previous.map(Into::into),
        }
    }

    #[test]
    fn puts_back_what_ours_replaced() {
        let c = change("mic1", Some("realtek"));
        assert_eq!(
            plan_restore(&c, Some("mic1"), std::slice::from_ref(&c), |e| e
                == "realtek"),
            Restore::Put("realtek".into())
        );
    }

    #[test]
    fn a_role_already_back_counts_as_put_back() {
        let c = change("mic1", Some("realtek"));
        assert_eq!(
            plan_restore(&c, Some("realtek"), std::slice::from_ref(&c), |_| true),
            Restore::Put("realtek".into())
        );
    }

    #[test]
    fn the_user_wins() {
        let c = change("mic1", Some("realtek"));
        assert!(matches!(
            plan_restore(&c, Some("headset"), std::slice::from_ref(&c), |_| true),
            Restore::Leave(_)
        ));
        assert!(matches!(
            plan_restore(&c, None, std::slice::from_ref(&c), |_| true),
            Restore::Leave(_)
        ));
    }

    #[test]
    fn looks_past_our_own_endpoints_that_went() {
        // mic1 replaced realtek; mic2 replaced mic1; mic1 was unplugged while mic2 was the
        // default, so it changed nothing. Now mic2 goes: realtek comes back.
        let first = change("mic1", Some("realtek"));
        let second = change("mic2", Some("mic1"));
        let history = [first, second.clone()];
        assert_eq!(
            plan_restore(&second, Some("mic2"), &history, |e| e == "realtek"),
            Restore::Put("realtek".into())
        );
        // mic1 still plugged: it is the default again.
        assert_eq!(
            plan_restore(&second, Some("mic2"), &history, |e| e != "mic2"),
            Restore::Put("mic1".into())
        );
    }

    #[test]
    fn someone_elses_endpoint_that_went_leaves_the_os_choice() {
        let c = change("mic1", Some("headset"));
        assert!(matches!(
            plan_restore(&c, Some("mic1"), std::slice::from_ref(&c), |_| false),
            Restore::Leave(_)
        ));
        let none = change("mic1", None);
        assert!(matches!(
            plan_restore(&none, Some("mic1"), std::slice::from_ref(&none), |_| true),
            Restore::Leave(_)
        ));
    }

    #[test]
    fn a_loop_in_the_history_ends() {
        let a = change("a", Some("b"));
        let b = change("b", Some("a"));
        assert!(matches!(
            plan_restore(&a, Some("a"), &[a.clone(), b], |e| e == "a"),
            Restore::Leave(_)
        ));
    }

    #[test]
    fn roles() {
        let windows = [
            AudioRole::Console,
            AudioRole::Multimedia,
            AudioRole::Communications,
        ];
        assert_eq!(
            chosen_roles(AudioDirection::Input, None, &windows).unwrap(),
            windows.to_vec()
        );
        assert_eq!(
            chosen_roles(
                AudioDirection::Input,
                Some(AudioRole::Communications),
                &windows
            )
            .unwrap(),
            vec![AudioRole::Communications]
        );
        let err = chosen_roles(
            AudioDirection::Output,
            Some(AudioRole::Communications),
            &[AudioRole::Console],
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::Unsupported);
        assert_eq!(AudioRole::parse_choice("all").unwrap(), None);
        assert!(AudioRole::parse_choice("loud").is_err());
    }
}
