//! The CoreAudio HAL as a client sees it, declared by hand: devices, their UIDs and names,
//! the system's default devices (the host settings), and the custom properties through
//! which the daemon drives agent-hardware's audio plug-in (drivers/macos-audio).
//!
//! Endpoint ids are device UIDs (kAudioDevicePropertyDeviceUID): stable across reboots and
//! coreaudiod restarts, unlike AudioObjectIDs.

#![allow(non_upper_case_globals)]

use crate::cf::Owned;
use agent_hardware_core::{
    AudioDirection, AudioEndpoint, AudioRole, Error, ErrorCode, HostSettingStatus, HostSettings,
    Result,
};
use std::ffi::c_void;
use std::sync::Once;

pub type AudioObjectID = u32;

#[repr(C)]
struct Address {
    selector: u32,
    scope: u32,
    element: u32,
}

#[link(name = "CoreAudio", kind = "framework")]
extern "C" {
    fn AudioObjectGetPropertyDataSize(
        id: AudioObjectID,
        address: *const Address,
        qualifier_size: u32,
        qualifier: *const c_void,
        size: *mut u32,
    ) -> i32;
    fn AudioObjectGetPropertyData(
        id: AudioObjectID,
        address: *const Address,
        qualifier_size: u32,
        qualifier: *const c_void,
        size: *mut u32,
        data: *mut c_void,
    ) -> i32;
    fn AudioObjectSetPropertyData(
        id: AudioObjectID,
        address: *const Address,
        qualifier_size: u32,
        qualifier: *const c_void,
        size: u32,
        data: *const c_void,
    ) -> i32;
}

const fn code(c: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*c)
}

const kAudioObjectSystemObject: AudioObjectID = 1;
const kAudioObjectUnknown: AudioObjectID = 0;
const SCOPE_GLOBAL: u32 = code(b"glob");
const SCOPE_INPUT: u32 = code(b"inpt");
const SCOPE_OUTPUT: u32 = code(b"outp");
const kAudioHardwarePropertyDevices: u32 = code(b"dev#");
const kAudioHardwarePropertyDefaultInputDevice: u32 = code(b"dIn ");
const kAudioHardwarePropertyDefaultOutputDevice: u32 = code(b"dOut");
const kAudioHardwarePropertyDefaultSystemOutputDevice: u32 = code(b"sOut");
const kAudioHardwarePropertyTranslateUIDToDevice: u32 = code(b"uidd");
const kAudioHardwarePropertyTranslateBundleIDToPlugIn: u32 = code(b"bidp");
const kAudioHardwarePropertyRunLoop: u32 = code(b"rnlp");
const kAudioObjectPropertyName: u32 = code(b"lnam");
const kAudioDevicePropertyDeviceUID: u32 = code(b"uid ");
const kAudioDevicePropertyStreams: u32 = code(b"stm#");

/// The plug-in's bundle id (drivers/macos-audio/Info.plist).
pub const PLUGIN_BUNDLE_ID: &str = "dev.agent-hardware.audio";
/// The protocol version this build speaks ('ahvr' in the plug-in).
pub const PLUGIN_VERSION: &str = "1";
const PLUG: u32 = code(b"ahpl");
const UNPLUG: u32 = code(b"ahun");
const VERSION: u32 = code(b"ahvr");
const MIC_SAMPLES: u32 = code(b"ahmi");
const STATUS: u32 = code(b"ahst");

fn addr(selector: u32, scope: u32) -> Address {
    Address {
        selector,
        scope,
        element: 0,
    }
}

fn failed(what: &str, status: i32) -> Error {
    let fourcc = status.to_be_bytes();
    let text = if fourcc.iter().all(|b| b.is_ascii_graphic() || *b == b' ') {
        format!("'{}'", String::from_utf8_lossy(&fourcc))
    } else {
        status.to_string()
    };
    Error::new(
        ErrorCode::Internal,
        format!("{what}: CoreAudio error {text}"),
    )
}

/// The HAL delivers its notifications, and updates its own view of the device list, on the
/// run loop it is given, the main thread's by default. The daemon runs none there, so the
/// HAL is told to use a thread of its own, once, before anything else is asked of it.
fn init() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let none: *const c_void = std::ptr::null();
        // SAFETY: a CFRunLoopRef-sized null, which the property documents as "the HAL's own thread".
        unsafe {
            AudioObjectSetPropertyData(
                kAudioObjectSystemObject,
                &addr(kAudioHardwarePropertyRunLoop, SCOPE_GLOBAL),
                0,
                std::ptr::null(),
                size_of::<*const c_void>() as u32,
                (&none as *const *const c_void).cast(),
            );
        }
    });
}

fn get_u32(id: AudioObjectID, selector: u32, scope: u32) -> std::result::Result<u32, i32> {
    init();
    let mut v = 0u32;
    let mut size = 4u32;
    // SAFETY: a u32 out-parameter of the size given.
    let status = unsafe {
        AudioObjectGetPropertyData(
            id,
            &addr(selector, scope),
            0,
            std::ptr::null(),
            &mut size,
            (&mut v as *mut u32).cast(),
        )
    };
    if status == 0 {
        Ok(v)
    } else {
        Err(status)
    }
}

fn set_u32(
    id: AudioObjectID,
    selector: u32,
    scope: u32,
    value: u32,
) -> std::result::Result<(), i32> {
    init();
    // SAFETY: a u32 of the size given.
    let status = unsafe {
        AudioObjectSetPropertyData(
            id,
            &addr(selector, scope),
            0,
            std::ptr::null(),
            4,
            (&value as *const u32).cast(),
        )
    };
    if status == 0 {
        Ok(())
    } else {
        Err(status)
    }
}

/// A property whose value is a CoreFoundation object, returned +1.
fn get_cf(id: AudioObjectID, selector: u32, scope: u32) -> std::result::Result<Owned, i32> {
    init();
    let mut v: *const c_void = std::ptr::null();
    let mut size = size_of::<*const c_void>() as u32;
    // SAFETY: a CFTypeRef out-parameter; the HAL hands back a reference the caller owns.
    let status = unsafe {
        AudioObjectGetPropertyData(
            id,
            &addr(selector, scope),
            0,
            std::ptr::null(),
            &mut size,
            (&mut v as *mut *const c_void).cast(),
        )
    };
    if status != 0 {
        return Err(status);
    }
    // SAFETY: an owned reference or null.
    unsafe { Owned::from_create(v) }.ok_or(-1)
}

fn set_cf(id: AudioObjectID, selector: u32, value: &Owned) -> std::result::Result<(), i32> {
    init();
    let v = value.as_ptr();
    // SAFETY: a CFTypeRef of the size given, alive for the call.
    let status = unsafe {
        AudioObjectSetPropertyData(
            id,
            &addr(selector, SCOPE_GLOBAL),
            0,
            std::ptr::null(),
            size_of::<*const c_void>() as u32,
            (&v as *const *const c_void).cast(),
        )
    };
    if status == 0 {
        Ok(())
    } else {
        Err(status)
    }
}

/// An object id the system object translates a string to ('uidd', 'bidp').
fn translate(selector: u32, key: &str) -> Option<AudioObjectID> {
    init();
    let s = Owned::string(key);
    let q = s.as_ptr();
    let mut v = kAudioObjectUnknown;
    let mut size = 4u32;
    // SAFETY: a CFStringRef qualifier and a u32 out-parameter.
    let status = unsafe {
        AudioObjectGetPropertyData(
            kAudioObjectSystemObject,
            &addr(selector, SCOPE_GLOBAL),
            size_of::<*const c_void>() as u32,
            (&q as *const *const c_void).cast(),
            &mut size,
            (&mut v as *mut u32).cast(),
        )
    };
    (status == 0 && v != kAudioObjectUnknown).then_some(v)
}

fn devices() -> Vec<AudioObjectID> {
    init();
    let a = addr(kAudioHardwarePropertyDevices, SCOPE_GLOBAL);
    let mut size = 0u32;
    // SAFETY: size query, then a buffer of that many bytes.
    unsafe {
        if AudioObjectGetPropertyDataSize(
            kAudioObjectSystemObject,
            &a,
            0,
            std::ptr::null(),
            &mut size,
        ) != 0
        {
            return Vec::new();
        }
        let mut ids = vec![0u32; size as usize / 4];
        if AudioObjectGetPropertyData(
            kAudioObjectSystemObject,
            &a,
            0,
            std::ptr::null(),
            &mut size,
            ids.as_mut_ptr().cast(),
        ) != 0
        {
            return Vec::new();
        }
        ids.truncate(size as usize / 4);
        ids
    }
}

fn has_streams(id: AudioObjectID, scope: u32) -> bool {
    let mut size = 0u32;
    // SAFETY: a size query.
    let status = unsafe {
        AudioObjectGetPropertyDataSize(
            id,
            &addr(kAudioDevicePropertyStreams, scope),
            0,
            std::ptr::null(),
            &mut size,
        )
    };
    status == 0 && size > 0
}

pub fn device_uid(id: AudioObjectID) -> Option<String> {
    get_cf(id, kAudioDevicePropertyDeviceUID, SCOPE_GLOBAL)
        .ok()?
        .to_string()
}

fn device_name(id: AudioObjectID) -> Option<String> {
    get_cf(id, kAudioObjectPropertyName, SCOPE_GLOBAL)
        .ok()?
        .to_string()
}

pub fn device_by_uid(uid: &str) -> Option<AudioObjectID> {
    translate(kAudioHardwarePropertyTranslateUIDToDevice, uid)
}

// ---- agent-hardware's plug-in ----

/// The loaded plug-in's object, if coreaudiod has loaded it.
pub fn plugin() -> Option<AudioObjectID> {
    translate(
        kAudioHardwarePropertyTranslateBundleIDToPlugIn,
        PLUGIN_BUNDLE_ID,
    )
}

/// The loaded plug-in's protocol version.
pub fn plugin_version(plugin: AudioObjectID) -> Option<String> {
    get_cf(plugin, VERSION, SCOPE_GLOBAL).ok()?.to_string()
}

/// Ask the plug-in for a device owned by this process.
pub fn plug(plugin: AudioObjectID, uid: &str, name: &str, input: bool) -> Result<()> {
    let (u, n, i) = (
        Owned::string(uid),
        Owned::string(name),
        Owned::boolean(input),
    );
    let request = Owned::dictionary(&[("uid", &u), ("name", &n), ("input", &i)]);
    set_cf(plugin, PLUG, &request)
        .map_err(|s| failed("adding the device (are 16 already plugged?)", s))
}

pub fn unplug(plugin: AudioObjectID, uid: &str) -> Result<()> {
    set_cf(plugin, UNPLUG, &Owned::string(uid)).map_err(|s| failed("removing the device", s))
}

/// What one 'ahst' call says of a device.
#[derive(Debug, Default)]
pub struct Status {
    pub running: bool,
    /// A microphone's frames waiting to be read.
    pub queued: u64,
    pub starved: u64,
    pub dropped: u64,
    /// A speaker's interleaved stereo samples played since the last call.
    pub played: Vec<f32>,
}

pub fn status(device: AudioObjectID) -> std::result::Result<Status, i32> {
    let d = get_cf(device, STATUS, SCOPE_GLOBAL)?;
    let num = |k: &str| d.get(k).and_then(|v| v.to_f64()).unwrap_or(0.0) as u64;
    let played = d
        .get("data")
        .and_then(|v| v.to_bytes())
        .map(|b| {
            b.chunks_exact(4)
                .map(|c| f32::from_ne_bytes([c[0], c[1], c[2], c[3]]))
                .collect()
        })
        .unwrap_or_default();
    Ok(Status {
        running: d.get("running").and_then(|v| v.to_bool()).unwrap_or(false),
        queued: num("queued"),
        starved: num("starved"),
        dropped: num("dropped"),
        played,
    })
}

/// Queue a microphone's next samples (mono).
pub fn mic_samples(device: AudioObjectID, samples: &[f32]) -> std::result::Result<(), i32> {
    let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_ne_bytes()).collect();
    set_cf(device, MIC_SAMPLES, &Owned::data(&bytes))
}

// ---- host settings ----

/// The system's default devices: the default input, the default output, and the output for
/// alert and system sounds (AudioRole::Alerts).
pub struct CoreAudioSettings;

/// The system object's selector for a default, or `None` for a role macOS does not have.
/// The system defaults (`kAudioHardwarePropertyDefault*Device` selectors) a device is now.
pub fn defaults_of(device: AudioObjectID) -> Vec<u32> {
    [
        kAudioHardwarePropertyDefaultInputDevice,
        kAudioHardwarePropertyDefaultOutputDevice,
        kAudioHardwarePropertyDefaultSystemOutputDevice,
    ]
    .into_iter()
    .filter(|s| get_u32(kAudioObjectSystemObject, *s, SCOPE_GLOBAL) == Ok(device))
    .collect()
}

/// Make a device the system default a selector from [`defaults_of`] names.
pub fn make_default(selector: u32, device: AudioObjectID) -> std::result::Result<(), i32> {
    set_u32(kAudioObjectSystemObject, selector, SCOPE_GLOBAL, device)
}

fn default_selector(direction: AudioDirection, role: AudioRole) -> Option<u32> {
    match (direction, role) {
        (AudioDirection::Input, AudioRole::Console) => {
            Some(kAudioHardwarePropertyDefaultInputDevice)
        }
        (AudioDirection::Output, AudioRole::Console) => {
            Some(kAudioHardwarePropertyDefaultOutputDevice)
        }
        (AudioDirection::Output, AudioRole::Alerts) => {
            Some(kAudioHardwarePropertyDefaultSystemOutputDevice)
        }
        (AudioDirection::Input, AudioRole::Alerts)
        | (
            AudioDirection::Input | AudioDirection::Output,
            AudioRole::Multimedia | AudioRole::Communications,
        ) => None,
    }
}

fn no_role(direction: AudioDirection, role: AudioRole) -> Error {
    Error::new(
        ErrorCode::Unsupported,
        format!(
            "macOS has no {} role for the default {}",
            role.name(),
            direction.name()
        ),
    )
}

impl HostSettings for CoreAudioSettings {
    fn audio_status(&self) -> HostSettingStatus {
        HostSettingStatus {
            via: "coreaudio",
            available: true,
            input_roles: self.roles(AudioDirection::Input).to_vec(),
            output_roles: self.roles(AudioDirection::Output).to_vec(),
            reason: None,
            fix: None,
        }
    }

    fn roles(&self, direction: AudioDirection) -> &'static [AudioRole] {
        match direction {
            AudioDirection::Input => &[AudioRole::Console],
            AudioDirection::Output => &[AudioRole::Console, AudioRole::Alerts],
        }
    }

    fn endpoints(&self) -> Result<Vec<AudioEndpoint>> {
        let defaults: Vec<(AudioDirection, AudioRole, Option<AudioObjectID>)> = [
            (AudioDirection::Input, AudioRole::Console),
            (AudioDirection::Output, AudioRole::Console),
            (AudioDirection::Output, AudioRole::Alerts),
        ]
        .into_iter()
        .map(|(d, r)| {
            (
                d,
                r,
                default_selector(d, r)
                    .and_then(|s| get_u32(kAudioObjectSystemObject, s, SCOPE_GLOBAL).ok()),
            )
        })
        .collect();
        let mut out = Vec::new();
        for id in devices() {
            let Some(uid) = device_uid(id) else { continue };
            let name = device_name(id).unwrap_or_else(|| uid.clone());
            for (direction, scope) in [
                (AudioDirection::Input, SCOPE_INPUT),
                (AudioDirection::Output, SCOPE_OUTPUT),
            ] {
                if !has_streams(id, scope) {
                    continue;
                }
                let default_for = defaults
                    .iter()
                    .filter(|(d, _, dev)| *d == direction && *dev == Some(id))
                    .map(|(_, r, _)| *r)
                    .collect();
                out.push(AudioEndpoint {
                    id: uid.clone(),
                    name: name.clone(),
                    direction,
                    default_for,
                });
            }
        }
        Ok(out)
    }

    fn default_endpoint(
        &self,
        direction: AudioDirection,
        role: AudioRole,
    ) -> Result<Option<String>> {
        let selector = default_selector(direction, role).ok_or_else(|| no_role(direction, role))?;
        let id = get_u32(kAudioObjectSystemObject, selector, SCOPE_GLOBAL)
            .map_err(|s| failed("reading the default device", s))?;
        Ok(if id == kAudioObjectUnknown {
            None
        } else {
            device_uid(id)
        })
    }

    fn set_default_endpoint(
        &self,
        direction: AudioDirection,
        role: AudioRole,
        endpoint: &str,
    ) -> Result<()> {
        let selector = default_selector(direction, role).ok_or_else(|| no_role(direction, role))?;
        let id = device_by_uid(endpoint).ok_or_else(|| {
            Error::new(
                ErrorCode::InvalidArgs,
                format!("no sound device has the UID {endpoint}"),
            )
        })?;
        set_u32(kAudioObjectSystemObject, selector, SCOPE_GLOBAL, id)
            .map_err(|s| failed("setting the default device", s))
    }

    fn exists(&self, direction: AudioDirection, endpoint: &str) -> bool {
        let scope = match direction {
            AudioDirection::Input => SCOPE_INPUT,
            AudioDirection::Output => SCOPE_OUTPUT,
        };
        device_by_uid(endpoint).is_some_and(|id| has_streams(id, scope))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_endpoints_with_their_defaults() {
        let all = CoreAudioSettings.endpoints().unwrap();
        // A CI runner may have no sound devices at all; where there are some, the default
        // output is among them and is listed as such.
        if let Some(def) = CoreAudioSettings
            .default_endpoint(AudioDirection::Output, AudioRole::Console)
            .unwrap()
        {
            let e = all
                .iter()
                .find(|e| e.id == def && e.direction == AudioDirection::Output)
                .expect("the default output is listed");
            assert!(e.default_for.contains(&AudioRole::Console));
            assert!(CoreAudioSettings.exists(AudioDirection::Output, &def));
        }
        assert!(!CoreAudioSettings.exists(AudioDirection::Input, "no-such-device-uid"));
    }

    #[test]
    fn has_no_windows_roles() {
        let e = CoreAudioSettings
            .default_endpoint(AudioDirection::Output, AudioRole::Multimedia)
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::Unsupported);
    }
}
