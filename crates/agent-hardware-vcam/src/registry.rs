//! Publishing a camera, and withdrawing it: keys under the current user only.
//!
//! `IFilterMapper2::RegisterFilter` is the sanctioned way to publish a capture filter, and
//! it writes through `HKEY_CLASSES_ROOT`, which resolves to HKLM and needs elevation. The
//! keys it writes are these, so writing them by hand under `HKCU\Software\Classes` (the
//! other half of what HKCR merges) makes the camera a per-user install: no driver, no
//! signature, no administrator, nothing left for other accounts. Per camera:
//!
//! ```text
//! HKCU\Software\Classes\CLSID\{clsid}                 (default) = friendly name
//!     Section, Width, Height, Fps                     what the filter streams, and from where
//!     OwnerPid, OwnerStarted                          the daemon that holds the camera
//!     InprocServer32                                  (default) = DLL, ThreadingModel = Both
//! HKCU\Software\Classes\CLSID\{860BB310-5D01-11D0-BD3B-00A0C911CE86}\Instance\{clsid}
//!     FriendlyName, CLSID, FilterData                 the video-input category's listing
//! ```
//!
//! `FilterData` is not read by the device enumerator, but a client that asks a camera for
//! its capabilities before opening it (Chrome, Zoom) skips one without it, so it is built by
//! hand here too.
//!
//! A daemon that dies without unplugging leaves its keys behind; [`sweep_stale`] removes
//! every registration of ours whose owner process is gone, judged by pid and creation time
//! so a reused pid does not keep a dead camera listed.

use std::path::PathBuf;

use windows::core::{Result, GUID, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, FILETIME, STILL_ACTIVE, WIN32_ERROR};
use windows::Win32::Media::MediaFoundation::{CLSID_VideoInputDeviceCategory, MEDIATYPE_Video};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW,
    RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_BINARY, REG_DWORD,
    REG_OPTION_NON_VOLATILE, REG_QWORD, REG_SZ, REG_VALUE_TYPE, RRF_RT_REG_DWORD, RRF_RT_REG_QWORD,
    RRF_RT_REG_SZ,
};
use windows::Win32::System::Threading::{
    GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};

use crate::format::{Geometry, Subtype};

/// Everything a camera's registration says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registration {
    pub clsid: GUID,
    pub name: String,
    pub dll: PathBuf,
    pub section: String,
    pub geometry: Geometry,
    pub owner_pid: u32,
    /// The owner's creation time (FILETIME as one number), so a reused pid is not mistaken
    /// for the owner.
    pub owner_started: u64,
}

/// What the filter needs from its registration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub name: String,
    pub section: String,
    pub geometry: Geometry,
}

/// The CLSID as the registry spells it.
pub fn braced(g: &GUID) -> String {
    format!("{{{g:?}}}")
}

fn parse_braced(s: &str) -> Option<GUID> {
    let hex: String = s
        .trim_matches(|c| c == '{' || c == '}')
        .chars()
        .filter(|c| *c != '-')
        .collect();
    if hex.len() != 32 {
        return None;
    }
    u128::from_str_radix(&hex, 16).ok().map(GUID::from_u128)
}

fn class_path(clsid: &GUID) -> String {
    format!("Software\\Classes\\CLSID\\{}", braced(clsid))
}

fn category_path() -> String {
    format!(
        "Software\\Classes\\CLSID\\{}\\Instance",
        braced(&CLSID_VideoInputDeviceCategory)
    )
}

fn instance_path(clsid: &GUID) -> String {
    format!("{}\\{}", category_path(), braced(clsid))
}

/// A section name unique to this daemon and plug: a replug with another size gets a new
/// section even while an app still maps the old one.
pub fn section_name(clsid: &GUID, pid: u32, plug: u32) -> String {
    format!(
        "Local\\agent-hardware-camera-{}-{pid}-{plug}",
        braced(clsid)
    )
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn check(status: WIN32_ERROR) -> Result<()> {
    if status == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(windows::core::Error::from(status.to_hresult()))
    }
}

/// An open key, closed on drop.
struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

impl Key {
    fn create(path: &str) -> Result<Key> {
        let mut key = HKEY::default();
        let path = wide(path);
        check(unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(path.as_ptr()),
                0,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                None,
                &mut key,
                None,
            )
        })?;
        Ok(Key(key))
    }

    fn open(path: &str) -> Option<Key> {
        let mut key = HKEY::default();
        let path = wide(path);
        (unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(path.as_ptr()),
                0,
                KEY_READ,
                &mut key,
            )
        } == ERROR_SUCCESS)
            .then_some(Key(key))
    }

    fn set(&self, name: Option<&str>, kind: REG_VALUE_TYPE, data: &[u8]) -> Result<()> {
        let name = name.map(wide);
        check(unsafe {
            RegSetValueExW(
                self.0,
                name.as_ref().map_or(PCWSTR::null(), |n| PCWSTR(n.as_ptr())),
                0,
                kind,
                Some(data),
            )
        })
    }

    /// `None` names the key's default value, where COM keeps a class's name and server.
    fn set_string(&self, name: Option<&str>, value: &str) -> Result<()> {
        let data = wide(value);
        let bytes: Vec<u8> = data.iter().flat_map(|c| c.to_le_bytes()).collect();
        self.set(name, REG_SZ, &bytes)
    }

    fn set_dword(&self, name: &str, value: u32) -> Result<()> {
        self.set(Some(name), REG_DWORD, &value.to_le_bytes())
    }

    fn set_qword(&self, name: &str, value: u64) -> Result<()> {
        self.set(Some(name), REG_QWORD, &value.to_le_bytes())
    }

    fn string(&self, name: Option<&str>) -> Option<String> {
        let owned = name.map(wide);
        let name = owned
            .as_ref()
            .map_or(PCWSTR::null(), |n| PCWSTR(n.as_ptr()));
        let mut bytes = 0u32;
        // Asked for the length first: nothing here knows how long a path another build wrote is.
        if unsafe {
            RegGetValueW(
                self.0,
                PCWSTR::null(),
                name,
                RRF_RT_REG_SZ,
                None,
                None,
                Some(&mut bytes),
            )
        } != ERROR_SUCCESS
        {
            return None;
        }
        let mut buf = vec![0u16; (bytes as usize).div_ceil(2)];
        let mut got = bytes;
        if unsafe {
            RegGetValueW(
                self.0,
                PCWSTR::null(),
                name,
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut got),
            )
        } != ERROR_SUCCESS
        {
            return None;
        }
        let text = buf.split(|&c| c == 0).next().unwrap_or_default();
        Some(String::from_utf16_lossy(text))
    }

    fn dword(&self, name: &str) -> Option<u32> {
        let name = wide(name);
        let mut value = 0u32;
        let mut len = 4u32;
        let status = unsafe {
            RegGetValueW(
                self.0,
                PCWSTR::null(),
                PCWSTR(name.as_ptr()),
                RRF_RT_REG_DWORD,
                None,
                Some((&mut value as *mut u32).cast()),
                Some(&mut len),
            )
        };
        (status == ERROR_SUCCESS).then_some(value)
    }

    fn qword(&self, name: &str) -> Option<u64> {
        let name = wide(name);
        let mut value = 0u64;
        let mut len = 8u32;
        let status = unsafe {
            RegGetValueW(
                self.0,
                PCWSTR::null(),
                PCWSTR(name.as_ptr()),
                RRF_RT_REG_QWORD,
                None,
                Some((&mut value as *mut u64).cast()),
                Some(&mut len),
            )
        };
        (status == ERROR_SUCCESS).then_some(value)
    }

    fn subkeys(&self) -> Vec<String> {
        let mut out = Vec::new();
        for index in 0.. {
            let mut buf = [0u16; 256];
            let mut len = buf.len() as u32;
            let status = unsafe {
                RegEnumKeyExW(
                    self.0,
                    index,
                    PWSTR(buf.as_mut_ptr()),
                    &mut len,
                    None,
                    PWSTR::null(),
                    None,
                    None,
                )
            };
            if status != ERROR_SUCCESS {
                break;
            }
            out.push(String::from_utf16_lossy(&buf[..len as usize]));
        }
        out
    }
}

/// A capture source is never what the graph builder should reach for by itself.
const MERIT_DO_NOT_USE: u32 = 0x0020_0000;
/// The pin is an output, which makes this filter a source.
const PIN_OUTPUT: u32 = 0x08;

/// The blob `IFilterMapper2::RegisterFilter` would write: version 2, a merit, one output
/// pin, and the media types that pin offers. The format is undocumented; the test below
/// rebuilds OBS's blob, which Windows accepts, byte for byte. Offsets are from the blob's
/// start, so the GUIDs sit in a pool after the blocks pointing at them.
fn filter_data(merit: u32, major: &GUID, subtypes: &[GUID]) -> Vec<u8> {
    const HEADER: u32 = 16;
    const PIN_BLOCK: u32 = 24;
    const TYPE_BLOCK: u32 = 16;
    const GUID_BYTES: u32 = 16;
    let n = subtypes.len() as u32;
    let major_at = HEADER + PIN_BLOCK + n * TYPE_BLOCK;

    let mut out = Vec::new();
    let word = |out: &mut Vec<u8>, value: u32| out.extend_from_slice(&value.to_le_bytes());
    // Version, merit, pin count, reserved.
    for value in [2, merit, 1, 0] {
        word(&mut out, value);
    }
    // Pin: flags, instances, media type count, medium count, category offset.
    out.extend_from_slice(b"0pi3");
    for value in [PIN_OUTPUT, 0, n, 0, 0] {
        word(&mut out, value);
    }
    // Each type: reserved, major type offset, subtype offset.
    for i in 0..n {
        out.extend_from_slice(b"0ty3");
        for value in [0, major_at, major_at + GUID_BYTES * (i + 1)] {
            word(&mut out, value);
        }
    }
    for guid in std::iter::once(major).chain(subtypes) {
        out.extend_from_slice(&guid_bytes(guid));
    }
    out
}

fn guid_bytes(guid: &GUID) -> [u8; 16] {
    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&guid.data1.to_le_bytes());
    out[4..6].copy_from_slice(&guid.data2.to_le_bytes());
    out[6..8].copy_from_slice(&guid.data3.to_le_bytes());
    out[8..16].copy_from_slice(&guid.data4);
    out
}

/// Publish a camera: the COM class first, then the category listing that makes apps offer
/// it, so an app never lists a camera it cannot create. Writing over an existing
/// registration of the same CLSID replaces it.
pub fn register(r: &Registration) -> Result<()> {
    let clsid = braced(&r.clsid);
    let class = class_path(&r.clsid);
    let result = (|| {
        let key = Key::create(&class)?;
        key.set_string(None, &r.name)?;
        key.set_string(Some("Section"), &r.section)?;
        key.set_dword("Width", r.geometry.width)?;
        key.set_dword("Height", r.geometry.height)?;
        key.set_dword("Fps", r.geometry.fps)?;
        key.set_dword("OwnerPid", r.owner_pid)?;
        key.set_qword("OwnerStarted", r.owner_started)?;

        let key = Key::create(&format!("{class}\\InprocServer32"))?;
        key.set_string(None, &r.dll.display().to_string())?;
        // `Both` lets the app load us into whichever apartment it streams from, which spares
        // every frame a marshalled hop.
        key.set_string(Some("ThreadingModel"), "Both")?;

        let key = Key::create(&instance_path(&r.clsid))?;
        key.set_string(Some("FriendlyName"), &r.name)?;
        key.set_string(Some("CLSID"), &clsid)?;
        let subtypes: Vec<GUID> = Subtype::ALL.iter().map(|s| s.guid()).collect();
        key.set(
            Some("FilterData"),
            REG_BINARY,
            &filter_data(MERIT_DO_NOT_USE, &MEDIATYPE_Video, &subtypes),
        )
    })();
    if result.is_err() {
        unregister(&r.clsid);
    }
    result
}

/// Withdraw a camera. Apps already streaming keep their loaded filter, which shows black
/// once the daemon stops publishing; the next app to look will not find it.
pub fn unregister(clsid: &GUID) {
    // The listing first: a class with no listing is invisible, a listing with no class is
    // a camera that fails to open.
    for path in [instance_path(clsid), class_path(clsid)] {
        let path = wide(&path);
        unsafe {
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(path.as_ptr()));
        }
    }
}

/// The filter's view of its own registration, or `None` if the camera is not registered.
pub fn config(clsid: &GUID) -> Option<Config> {
    let key = Key::open(&class_path(clsid))?;
    let geometry = Geometry {
        width: key.dword("Width")?,
        height: key.dword("Height")?,
        fps: key.dword("Fps")?,
    };
    if geometry.width == 0 || geometry.height == 0 || geometry.fps == 0 || geometry.width % 2 != 0 {
        return None;
    }
    Some(Config {
        name: key
            .string(None)
            .unwrap_or_else(|| crate::DEFAULT_NAME.into()),
        section: key.string(Some("Section"))?,
        geometry,
    })
}

/// Every registration of ours, read whole. One missing a value (half-written, or by a
/// build that wrote others) is still listed, with what could be read, so a sweep can
/// remove it.
pub fn ours() -> Vec<(GUID, Option<Registration>)> {
    let Some(category) = Key::open(&category_path()) else {
        return Vec::new();
    };
    category
        .subkeys()
        .iter()
        .filter_map(|name| parse_braced(name))
        .filter(crate::is_ours)
        .map(|clsid| (clsid, read(&clsid)))
        .collect()
}

fn read(clsid: &GUID) -> Option<Registration> {
    let config = config(clsid)?;
    let key = Key::open(&class_path(clsid))?;
    let server = Key::open(&format!("{}\\InprocServer32", class_path(clsid)))?;
    Some(Registration {
        clsid: *clsid,
        name: config.name,
        dll: PathBuf::from(server.string(None)?),
        section: config.section,
        geometry: config.geometry,
        owner_pid: key.dword("OwnerPid")?,
        owner_started: key.qword("OwnerStarted")?,
    })
}

/// Remove every registration of ours whose owner is gone, returning their CLSIDs. A
/// registration too broken to name its owner is removed too: nothing could ever clean it.
pub fn sweep_stale() -> Vec<GUID> {
    let mut removed = Vec::new();
    for (clsid, registration) in ours() {
        let alive = registration.is_some_and(|r| owner_alive(r.owner_pid, r.owner_started));
        if !alive {
            unregister(&clsid);
            removed.push(clsid);
        }
    }
    removed
}

/// When a process started (FILETIME as one number), or `None` if it cannot be opened.
pub fn process_started(pid: u32) -> Option<u64> {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let (mut created, mut exited, mut kernel, mut user) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        let times = GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user);
        let mut code = 0u32;
        let running =
            GetExitCodeProcess(handle, &mut code).is_ok() && code == STILL_ACTIVE.0 as u32;
        let _ = CloseHandle(handle);
        times.ok()?;
        running.then_some(((created.dwHighDateTime as u64) << 32) | created.dwLowDateTime as u64)
    }
}

/// Whether the process that registered a camera still runs: same pid, same start time.
pub fn owner_alive(pid: u32, started: u64) -> bool {
    process_started(pid) == Some(started)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// OBS's own `FilterData` (one NV12 type), read off a machine where Chrome and Zoom
    /// both show its camera.
    const OBS: &str = "0200000000002000010000000000000030706933080000000000000001000000\
                       00000000000000003074793300000000380000004800000076696473000010\
                       00800000AA00389B714E56313200001000800000AA00389B71";

    #[test]
    fn rebuilds_a_blob_windows_accepts() {
        const NV12: GUID = GUID::from_u128(0x3231_564e_0000_0010_8000_00aa_0038_9b71);
        let hex: String = filter_data(MERIT_DO_NOT_USE, &MEDIATYPE_Video, &[NV12])
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect();
        assert_eq!(hex, OBS);
    }

    #[test]
    fn several_types_share_one_major() {
        let blob = filter_data(
            MERIT_DO_NOT_USE,
            &MEDIATYPE_Video,
            &Subtype::ALL.map(|s| s.guid()),
        );
        assert_eq!(blob.len(), 16 + 24 + 3 * 16 + 4 * 16);
        assert_eq!(
            &blob[blob.len() - 16..],
            &guid_bytes(&Subtype::Rgb24.guid())
        );
    }

    #[test]
    fn braced_round_trips() {
        let g = crate::clsid_for("AH1-cam1");
        assert_eq!(parse_braced(&braced(&g)), Some(g));
    }

    #[test]
    fn this_process_is_alive_and_a_wrong_start_is_not() {
        let started = process_started(std::process::id()).unwrap();
        assert!(owner_alive(std::process::id(), started));
        assert!(!owner_alive(std::process::id(), started + 1));
    }
}
