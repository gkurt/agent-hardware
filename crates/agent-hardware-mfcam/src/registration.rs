//! The one-time, machine-wide setup: slot CLSIDs under HKLM and the frame directory.
//!
//! The Frame Server CoCreates a virtual camera's source by CLSID from a LocalService process
//! that sees only the machine's classes, so the registration lives under
//! `HKLM\Software\Classes` and needs an administrator, once. VCamSample's README notes the
//! same requirement, and that a DLL in a user's profile fails `IMFVirtualCamera::Start` with
//! access denied, so `register.ps1` copies the DLL under Program Files first. Per slot:
//!
//! ```text
//! HKLM\Software\Classes\CLSID\{slot clsid}     (default) = "agent-hardware Camera source"
//!     Frames = %ProgramData%\agent-hardware\mfcam     where the frame files live
//!     Contract = section::VERSION                     the frame-file layout this DLL reads
//!     InprocServer32                                  (default) = DLL, ThreadingModel = Both
//! ```
//!
//! The frame directory gets a protected DACL ([`DIR_SDDL`]): SYSTEM and Administrators full
//! control, authenticated users may list it and add files (a daemon's claim), LocalService
//! may list it. Each frame file then sets its own DACL ([`crate::section::FILE_SDDL`]), so no
//! user can read another's frames.

use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use windows::core::{Error, Result, PCWSTR};
use windows::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, E_FAIL, HMODULE, MAX_PATH, WIN32_ERROR,
};
use windows::Win32::Security::{
    SetFileSecurityW, DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION,
};
use windows::Win32::System::LibraryLoader::{
    GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
    GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegGetValueW, RegOpenKeyExW, RegSetValueExW,
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WRITE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ,
    REG_VALUE_TYPE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
};

use crate::section::{self, Security};
use crate::{braced, clsid, SLOTS};

/// The frame directory's DACL, in SDDL: protected; SYSTEM and Administrators full control
/// over it and everything in it (`OICI`); authenticated users list, traverse, read
/// attributes and add files (0x1200a3: FILE_LIST_DIRECTORY | FILE_ADD_FILE | FILE_TRAVERSE |
/// FILE_READ_ATTRIBUTES | READ_CONTROL | SYNCHRONIZE) on the directory alone; LocalService
/// the same without adding files (0x1200a1).
pub const DIR_SDDL: &str =
    "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;;0x1200a3;;;AU)(A;;0x1200a1;;;LS)";

/// The class's name under its CLSID key, which tools like OleView show.
const CLASS_NAME: &str = "agent-hardware Camera source";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn wide_path(p: &Path) -> Vec<u16> {
    p.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn check(status: WIN32_ERROR) -> Result<()> {
    if status == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(Error::from(status.to_hresult()))
    }
}

fn class_path(slot: u32) -> String {
    format!("Software\\Classes\\CLSID\\{}", braced(&clsid(slot)))
}

/// An open HKLM key, closed on drop.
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
                HKEY_LOCAL_MACHINE,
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
                HKEY_LOCAL_MACHINE,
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
        let bytes: Vec<u8> = wide(value).iter().flat_map(|c| c.to_le_bytes()).collect();
        self.set(name, REG_SZ, &bytes)
    }

    fn string(&self, name: Option<&str>) -> Option<String> {
        let owned = name.map(wide);
        let name = owned
            .as_ref()
            .map_or(PCWSTR::null(), |n| PCWSTR(n.as_ptr()));
        let mut bytes = 0u32;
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
}

/// Where frame files go on this machine: `%ProgramData%\agent-hardware\mfcam`.
pub fn default_frames_dir() -> PathBuf {
    let base = std::env::var_os("ProgramData")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
    base.join("agent-hardware").join("mfcam")
}

/// The path of the module this code is in: the DLL when `regsvr32` calls us.
pub fn this_dll() -> Result<PathBuf> {
    let mut module = HMODULE::default();
    let anchor = this_dll as *const ();
    unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(anchor as *const u16),
            &mut module,
        )?;
    }
    let mut buf = vec![0u16; MAX_PATH as usize * 4];
    let len = unsafe { GetModuleFileNameW(module, &mut buf) } as usize;
    if len == 0 || len >= buf.len() {
        return Err(Error::from_win32());
    }
    Ok(PathBuf::from(String::from_utf16_lossy(&buf[..len])))
}

/// Register every slot for `dll` and make the frame directory. Needs an administrator.
pub fn register(dll: &Path) -> Result<()> {
    let frames = default_frames_dir();
    make_frames_dir(&frames)
        .map_err(|e| Error::new(E_FAIL, format!("make {}: {e}", frames.display())))?;
    let dll = dll.to_string_lossy();
    let frames = frames.to_string_lossy();
    for slot in 0..SLOTS {
        let path = class_path(slot);
        let class = Key::create(&path)?;
        class.set_string(None, CLASS_NAME)?;
        class.set_string(Some("Frames"), &frames)?;
        class.set(Some("Contract"), REG_DWORD, &section::VERSION.to_le_bytes())?;
        let server = Key::create(&format!("{path}\\InprocServer32"))?;
        server.set_string(None, &dll)?;
        // Both: the Frame Server and the source reader call a source from MTA threads, and the
        // source guards its own state.
        server.set_string(Some("ThreadingModel"), "Both")?;
    }
    Ok(())
}

/// Remove every slot's keys. The frame directory stays: it may hold a live camera's file.
pub fn unregister() -> Result<()> {
    for slot in 0..SLOTS {
        let path = wide(&class_path(slot));
        let status = unsafe { RegDeleteTreeW(HKEY_LOCAL_MACHINE, PCWSTR(path.as_ptr())) };
        if status != ERROR_SUCCESS && status != ERROR_FILE_NOT_FOUND {
            check(status)?;
        }
    }
    Ok(())
}

fn make_frames_dir(dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let security = Security::parse(DIR_SDDL)?;
    let path = wide_path(dir);
    let ok = unsafe {
        SetFileSecurityW(
            PCWSTR(path.as_ptr()),
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            security.descriptor(),
        )
    };
    if ok.as_bool() {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// The frame directory slot `slot`'s registration names, which is where its source looks.
pub fn frames_dir(slot: u32) -> Option<PathBuf> {
    Key::open(&class_path(slot))?
        .string(Some("Frames"))
        .map(PathBuf::from)
}

/// A complete, usable registration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registered {
    pub dll: PathBuf,
    pub frames: PathBuf,
}

/// Whether every slot is registered, to one DLL that exists and reads this build's frame
/// layout, with a frame directory that exists; otherwise what is wrong, in words.
pub fn check_registered() -> std::result::Result<Registered, String> {
    let mut found: Option<Registered> = None;
    for slot in 0..SLOTS {
        let path = class_path(slot);
        let class = Key::open(&path).ok_or_else(|| {
            format!("the camera source is not registered (HKLM\\{path} is missing)")
        })?;
        let dll = Key::open(&format!("{path}\\InprocServer32"))
            .and_then(|k| k.string(None))
            .map(PathBuf::from)
            .ok_or_else(|| format!("HKLM\\{path}\\InprocServer32 names no DLL"))?;
        let frames = class
            .string(Some("Frames"))
            .map(PathBuf::from)
            .ok_or_else(|| format!("HKLM\\{path} names no Frames directory"))?;
        match class.dword("Contract") {
            Some(section::VERSION) => {}
            other => {
                return Err(format!(
                    "the registered camera source reads frame layout {} but this build writes {}; register this build's DLL",
                    other.map_or("unknown".into(), |v| v.to_string()),
                    section::VERSION
                ))
            }
        }
        let this = Registered { dll, frames };
        match &found {
            None => found = Some(this),
            Some(first) if *first == this => {}
            Some(_) => {
                return Err(
                    "the camera slots are registered to different DLLs; register again".into(),
                )
            }
        }
    }
    let found = found.ok_or("no camera slots")?;
    if !found.dll.is_file() {
        return Err(format!(
            "the registered camera source {} does not exist",
            found.dll.display()
        ));
    }
    if !found.frames.is_dir() {
        return Err(format!(
            "the camera frame directory {} does not exist",
            found.frames.display()
        ));
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sddl_parses() {
        Security::parse(DIR_SDDL).unwrap();
        Security::parse(section::FILE_SDDL).unwrap();
    }

    #[test]
    fn this_module_is_found() {
        let path = this_dll().unwrap();
        assert!(path.is_file(), "{}", path.display());
    }
}
