//! Host settings on Windows: the default audio endpoints, one per role (`ERole`: console,
//! multimedia, communications) in each direction, and where displays go ([`crate::displays`]).
//!
//! Reading them is documented (`IMMDeviceEnumerator::GetDefaultAudioEndpoint`); setting them
//! is not: Windows has no public API for it, and the Sound control panel, the Settings app
//! and every tool that switches endpoints call `IPolicyConfig::SetDefaultEndpoint` on the
//! `PolicyConfigClient` COM class. Its interface has kept its id and layout since Windows 7.
//! A Windows that drops it fails the call, which is reported as BACKEND_UNAVAILABLE.

use crate::cable::wasapi::{self, Apartment};
use crate::sys;
use agent_hardware_core::{
    Arrangement, AudioDirection, AudioEndpoint, AudioRole, DisplaySettingStatus, Error, ErrorCode,
    HostDisplay, HostSettingStatus, HostSettings, Result,
};
use windows::core::{GUID, HRESULT, HSTRING, PCWSTR};
use windows::Win32::Media::Audio::{
    eCapture, eCommunications, eConsole, eMultimedia, eRender, EDataFlow, ERole,
    IMMDeviceEnumerator, MMDeviceEnumerator,
};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL};

/// `CLSID_PolicyConfigClient`.
const POLICY_CONFIG_CLIENT: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);
/// `E_NOTFOUND`: no endpoint is the default for that role.
const E_NOTFOUND: HRESULT = HRESULT(0x8007_0490_u32 as i32);

mod policy {
    //! The Windows 7+ `IPolicyConfig`. Only `SetDefaultEndpoint` is called; the methods before
    //! it are declared so it sits in its slot of the vtable (the eleventh after IUnknown's), and
    //! their parameters are left untyped.
    #![allow(non_snake_case)]

    use std::ffi::c_void;
    use windows::core::{HRESULT, PCWSTR};
    use windows::Win32::Media::Audio::ERole;

    #[windows::core::interface("f8679f50-850a-41cf-9c72-430f290290c8")]
    pub unsafe trait IPolicyConfig: windows::core::IUnknown {
        unsafe fn GetMixFormat(&self, device: PCWSTR, format: *mut c_void) -> HRESULT;
        unsafe fn GetDeviceFormat(
            &self,
            device: PCWSTR,
            default: i32,
            format: *mut c_void,
        ) -> HRESULT;
        unsafe fn ResetDeviceFormat(&self, device: PCWSTR) -> HRESULT;
        unsafe fn SetDeviceFormat(
            &self,
            device: PCWSTR,
            endpoint: *mut c_void,
            mix: *mut c_void,
        ) -> HRESULT;
        unsafe fn GetProcessingPeriod(
            &self,
            device: PCWSTR,
            default: i32,
            period: *mut c_void,
            minimum: *mut c_void,
        ) -> HRESULT;
        unsafe fn SetProcessingPeriod(&self, device: PCWSTR, period: *mut c_void) -> HRESULT;
        unsafe fn GetShareMode(&self, device: PCWSTR, mode: *mut c_void) -> HRESULT;
        unsafe fn SetShareMode(&self, device: PCWSTR, mode: *mut c_void) -> HRESULT;
        unsafe fn GetPropertyValue(
            &self,
            device: PCWSTR,
            fx_store: i32,
            key: *const c_void,
            value: *mut c_void,
        ) -> HRESULT;
        unsafe fn SetPropertyValue(
            &self,
            device: PCWSTR,
            fx_store: i32,
            key: *const c_void,
            value: *mut c_void,
        ) -> HRESULT;
        unsafe fn SetDefaultEndpoint(&self, device: PCWSTR, role: ERole) -> HRESULT;
        unsafe fn SetEndpointVisibility(&self, device: PCWSTR, visible: i32) -> HRESULT;
    }

    /// The one call made: the interface macro keeps its methods to this module.
    ///
    /// # Safety
    /// `device` must point to a NUL-terminated string that outlives the call.
    pub unsafe fn set_default_endpoint(
        policy: &IPolicyConfig,
        device: PCWSTR,
        role: ERole,
    ) -> HRESULT {
        policy.SetDefaultEndpoint(device, role)
    }
}

use policy::IPolicyConfig;

pub struct PolicySettings;

const ROLES: &[AudioRole] = &[
    AudioRole::Console,
    AudioRole::Multimedia,
    AudioRole::Communications,
];

fn flow(direction: AudioDirection) -> EDataFlow {
    match direction {
        AudioDirection::Input => eCapture,
        AudioDirection::Output => eRender,
    }
}

fn role(role: AudioRole) -> Result<ERole> {
    match role {
        AudioRole::Console => Ok(eConsole),
        AudioRole::Multimedia => Ok(eMultimedia),
        AudioRole::Communications => Ok(eCommunications),
        AudioRole::Alerts => Err(Error::new(
            ErrorCode::Unsupported,
            "Windows has no alerts role: alert sounds play on the console default",
        )),
    }
}

fn unavailable(what: &str, e: &windows::core::Error) -> Error {
    Error::new(ErrorCode::BackendUnavailable, format!("{what}: {e}"))
}

fn enumerator() -> Result<IMMDeviceEnumerator> {
    // SAFETY: creating the system's endpoint enumerator; callers hold an apartment.
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
        .map_err(|e| unavailable("opening the audio endpoint list", &e))
}

fn default_of(
    enumerator: &IMMDeviceEnumerator,
    direction: AudioDirection,
    r: AudioRole,
) -> Result<Option<String>> {
    // SAFETY: COM calls on a live enumerator; the id string is task-allocated and freed here.
    unsafe {
        match enumerator.GetDefaultAudioEndpoint(flow(direction), role(r)?) {
            Ok(device) => {
                let raw = device.GetId().map_err(|e| {
                    Error::internal(format!("reading the default endpoint's id: {e}"))
                })?;
                let id = raw.to_string().ok();
                CoTaskMemFree(Some(raw.0 as *const _));
                Ok(id)
            }
            Err(e) if e.code() == E_NOTFOUND => Ok(None),
            Err(e) => Err(unavailable("reading the default endpoint", &e)),
        }
    }
}

/// The MMDevice id prefix of each direction: `{0.0.0.00000000}` render, `{0.0.1.00000000}`
/// capture. An endpoint's PnP instance id is `SWD\MMDEVAPI\<MMDevice id>`.
fn id_prefix(direction: AudioDirection) -> &'static str {
    match direction {
        AudioDirection::Output => "{0.0.0.00000000}",
        AudioDirection::Input => "{0.0.1.00000000}",
    }
}

/// The MMDevice id of the first endpoint of `direction` among a USB device's PnP
/// descendants: Windows puts a USB audio function's endpoints under it (usbaudio, then the
/// AudioEndpoint devnodes MMDevAPI makes).
fn endpoint_under(tree: &sys::Node, direction: AudioDirection) -> Option<String> {
    const ENDPOINTS: &str = r"SWD\MMDEVAPI\";
    tree.walk().into_iter().find_map(|n| {
        if !n
            .instance_id
            .get(..ENDPOINTS.len())?
            .eq_ignore_ascii_case(ENDPOINTS)
        {
            return None;
        }
        let id = &n.instance_id[ENDPOINTS.len()..];
        id.get(..id_prefix(direction).len())?
            .eq_ignore_ascii_case(id_prefix(direction))
            .then(|| id.to_string())
    })
}

impl HostSettings for PolicySettings {
    fn audio_status(&self) -> HostSettingStatus {
        let _com = Apartment::enter();
        // SAFETY: creating the class to see that it is there; released on drop.
        let policy = unsafe {
            CoCreateInstance::<_, IPolicyConfig>(&POLICY_CONFIG_CLIENT, None, CLSCTX_ALL)
        };
        let reason = match (enumerator(), policy) {
            (Err(e), _) => Some(e.message),
            (_, Err(e)) => Some(format!(
                "this Windows has no PolicyConfigClient to set default endpoints with: {e}"
            )),
            _ => None,
        };
        HostSettingStatus {
            via: "policy-config",
            available: reason.is_none(),
            input_roles: ROLES.to_vec(),
            output_roles: ROLES.to_vec(),
            reason,
            fix: None,
        }
    }

    fn roles(&self, _direction: AudioDirection) -> &'static [AudioRole] {
        ROLES
    }

    fn endpoints(&self) -> Result<Vec<AudioEndpoint>> {
        let _com = Apartment::enter();
        let enumerator = enumerator()?;
        let mut all = Vec::new();
        for direction in [AudioDirection::Input, AudioDirection::Output] {
            let defaults: Vec<(AudioRole, Option<String>)> = ROLES
                .iter()
                .map(|&r| default_of(&enumerator, direction, r).map(|d| (r, d)))
                .collect::<Result<_>>()?;
            for e in wasapi::endpoints(flow(direction)) {
                let default_for = defaults
                    .iter()
                    .filter(|(_, d)| d.as_deref() == Some(e.id.as_str()))
                    .map(|(r, _)| *r)
                    .collect();
                all.push(AudioEndpoint {
                    id: e.id,
                    name: e.name,
                    direction,
                    default_for,
                });
            }
        }
        Ok(all)
    }

    fn default_endpoint(&self, direction: AudioDirection, r: AudioRole) -> Result<Option<String>> {
        let _com = Apartment::enter();
        // A local, not a temporary in the tail expression: those outlive `_com` (edition
        // 2021), and releasing the enumerator after COM is uninitialized crashes a thread
        // that had no apartment before.
        let enumerator = enumerator()?;
        default_of(&enumerator, direction, r)
    }

    fn set_default_endpoint(
        &self,
        _direction: AudioDirection,
        r: AudioRole,
        endpoint: &str,
    ) -> Result<()> {
        let r = role(r)?;
        let _com = Apartment::enter();
        // SAFETY: creating the policy class and calling it with an id string that outlives the
        // call; the interface is released on drop.
        unsafe {
            let client: IPolicyConfig =
                CoCreateInstance(&POLICY_CONFIG_CLIENT, None, CLSCTX_ALL)
                    .map_err(|e| unavailable("opening PolicyConfigClient", &e))?;
            let id = HSTRING::from(endpoint);
            policy::set_default_endpoint(&client, PCWSTR(id.as_ptr()), r)
                .ok()
                .map_err(|e| unavailable(&format!("making {endpoint} the default"), &e))
        }
    }

    fn endpoint_of_usb(&self, direction: AudioDirection, serial: &str) -> Option<String> {
        let suffix = format!(r"\{serial}");
        let device = sys::instance_ids("USB").into_iter().find(|id| {
            id.len() > suffix.len() && id[id.len() - suffix.len()..].eq_ignore_ascii_case(&suffix)
        })?;
        let found = endpoint_under(&sys::node(&device)?, direction)?;
        // The MMDevice id as the audio service spells it, and only once it is active.
        let _com = Apartment::enter();
        wasapi::endpoints(flow(direction))
            .into_iter()
            .map(|e| e.id)
            .find(|id| id.eq_ignore_ascii_case(&found))
    }

    fn exists(&self, direction: AudioDirection, endpoint: &str) -> bool {
        let _com = Apartment::enter();
        wasapi::endpoints(flow(direction))
            .iter()
            .any(|e| e.id == endpoint)
    }

    fn display_status(&self) -> DisplaySettingStatus {
        crate::displays::status()
    }

    fn displays(&self, with_modes: &[String]) -> Result<Vec<HostDisplay>> {
        crate::displays::list(with_modes)
    }

    fn arrange(&self, arrangement: &Arrangement) -> Result<()> {
        crate::displays::arrange(arrangement)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: &str, children: Vec<sys::Node>) -> sys::Node {
        sys::Node {
            instance_id: id.into(),
            class: None,
            name: None,
            service: None,
            started: true,
            problem: None,
            children,
        }
    }

    #[test]
    fn finds_the_endpoint_of_each_direction_under_a_usb_device() {
        let tree = node(
            r"USB\VID_1209&PID_0005\AH0123ABCD-mic1",
            vec![node(
                r"USB\VID_1209&PID_0005&MI_01\7&1f2e3d4c&0&0001",
                vec![node(
                    r"SWD\MMDEVAPI\{0.0.1.00000000}.{8F1C0A3E-0D3B-4C6E-9A41-2B7E5D9C1F00}",
                    vec![],
                )],
            )],
        );
        assert_eq!(
            endpoint_under(&tree, AudioDirection::Input).as_deref(),
            Some("{0.0.1.00000000}.{8F1C0A3E-0D3B-4C6E-9A41-2B7E5D9C1F00}")
        );
        assert_eq!(endpoint_under(&tree, AudioDirection::Output), None);
    }

    /// Reads the defaults and the endpoint list; changes nothing.
    #[test]
    fn reads_the_defaults_it_reports() {
        let settings = PolicySettings;
        let status = settings.audio_status();
        if !status.available {
            eprintln!("skipping: {:?}", status.reason);
            return;
        }
        let endpoints = settings.endpoints().unwrap();
        for direction in [AudioDirection::Input, AudioDirection::Output] {
            for &r in ROLES {
                let default = settings.default_endpoint(direction, r).unwrap();
                let marked: Vec<_> = endpoints
                    .iter()
                    .filter(|e| e.direction == direction && e.default_for.contains(&r))
                    .map(|e| e.id.clone())
                    .collect();
                assert_eq!(
                    default.into_iter().collect::<Vec<_>>(),
                    marked,
                    "{direction:?} {r:?}"
                );
            }
        }
    }
}
