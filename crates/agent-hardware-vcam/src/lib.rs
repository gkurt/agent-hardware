//! agent-hardware's Windows camera: a DirectShow capture filter registered for one user.
//!
//! Windows has no user-mode camera driver, but it has one mechanism that needs no driver,
//! no signature and no administrator: a DirectShow capture filter, registered as a COM
//! server under `HKCU\Software\Classes` and listed in the video-input device category.
//! Applications that list cameras through DirectShow (browsers, Zoom, Teams, OBS, ffmpeg)
//! load it into their own process and pull frames from it. Media Foundation does not
//! enumerate DirectShow filters, so the Camera app and other Media Foundation-only apps do
//! not see it; that is the price of needing no administrator.
//!
//! This crate is both ends of that arrangement:
//!
//! - as a **cdylib** (`agent_hardware_vcam.dll`), the COM server an application loads:
//!   [`filter`] vends frames, [`format`] describes them and converts them;
//! - as an **rlib**, what the backend links: [`registry`] to publish and withdraw a camera,
//!   [`channel`] to write frames into the section the filter reads and to read back who is
//!   pulling them, [`install`] to put a copy of the DLL where COM can load it.
//!
//! Every camera has its own CLSID ([`clsid_for`]), so several can be registered at once,
//! and the filter, given its CLSID by COM in [`DllGetClassObject`], reads its size, rate,
//! name and section name from its own registry key.

// Every COM vtable method takes raw out-parameters, and the signatures belong to the
// interface rather than to us, so none of them can be marked `unsafe`.
#![allow(clippy::not_unsafe_ptr_arg_deref)]
// link.exe warns (LNK4104) that `DllGetClassObject` and `DllCanUnloadNow` should be exported
// PRIVATE, i.e. left out of the import library, as COM entry points are by convention.
// rustc writes the export list itself and has no way to mark an export PRIVATE; an import
// library nobody links against is harmless. Windows only: elsewhere nothing is exported, and on
// musl, which builds no cdylib, the lint has no link to apply to (unused_attributes).
#![cfg_attr(windows, allow(linker_messages))]
#![cfg(windows)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, Ordering};

use windows::core::{Interface, GUID, HRESULT};
use windows::Win32::Foundation::{CLASS_E_CLASSNOTAVAILABLE, E_POINTER, S_FALSE, S_OK};
use windows::Win32::System::Com::IClassFactory;

pub mod channel;
pub mod filter;
pub mod format;
pub mod install;
pub mod registry;
mod section;

/// The top 64 bits every agent-hardware camera's CLSID shares; the low 64 bits are a hash
/// of the device's serial number. Fixed for the life of the project: the registry sweep
/// recognises our registrations by it, so changing it would orphan stale ones.
const CLSID_FAMILY: u64 = 0x7a1e_4c2d_93b8_4f06;

/// The friendly name a camera gets when the plug names none. Starts with "agent-hardware"
/// so an app's camera menu says what it is (DESIGN.md, "Honest by default").
pub const DEFAULT_NAME: &str = "agent-hardware Camera";

/// The camera's COM class: [`CLSID_FAMILY`] over a 64-bit FNV-1a hash of `serial`. The
/// serial is unique per daemon and device (`AH<pid>-<id>`), so two sessions' cameras never
/// share a class, and the same serial always maps to the same one, which lets a later run
/// recognise the registration.
pub fn clsid_for(serial: &str) -> GUID {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in serial.bytes() {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    GUID::from_u128(((CLSID_FAMILY as u128) << 64) | hash as u128)
}

/// Whether a CLSID is one of ours, whatever serial it came from.
pub fn is_ours(clsid: &GUID) -> bool {
    (clsid.to_u128() >> 64) as u64 == CLSID_FAMILY
}

/// Live objects and explicit server locks. A COM server may only be unloaded when both are
/// zero; unloading under an application still holding a filter would take it down with us.
static OBJECTS: AtomicU32 = AtomicU32::new(0);
static LOCKS: AtomicU32 = AtomicU32::new(0);

/// Held by every object whose lifetime keeps this DLL loaded.
pub(crate) struct Alive;

impl Alive {
    pub(crate) fn new() -> Self {
        OBJECTS.fetch_add(1, Ordering::AcqRel);
        Self
    }
}

impl Drop for Alive {
    fn drop(&mut self) {
        OBJECTS.fetch_sub(1, Ordering::AcqRel);
    }
}

pub(crate) fn lock_server(lock: bool) {
    if lock {
        LOCKS.fetch_add(1, Ordering::AcqRel);
    } else {
        LOCKS.fetch_sub(1, Ordering::AcqRel);
    }
}

/// COM's entry point: a class factory for any registered camera of ours. A CLSID in our
/// family whose registration is gone (the camera was unplugged after the app enumerated it)
/// is refused, as COM refuses any class it cannot find.
///
/// # Safety
/// COM contract: the pointers are the ones the loader passes.
#[no_mangle]
pub unsafe extern "system" fn DllGetClassObject(
    rclsid: *const GUID,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if rclsid.is_null() || riid.is_null() || ppv.is_null() {
        return E_POINTER;
    }
    *ppv = std::ptr::null_mut();
    let clsid = *rclsid;
    if !is_ours(&clsid) || registry::config(&clsid).is_none() {
        return CLASS_E_CLASSNOTAVAILABLE;
    }
    let factory: IClassFactory = filter::Factory {
        clsid,
        _alive: Alive::new(),
    }
    .into();
    factory.query(riid, ppv)
}

/// Unloadable only once nothing of ours is alive. An application that enumerated the camera
/// once would otherwise pin this DLL for its whole life.
#[no_mangle]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    if OBJECTS.load(Ordering::Acquire) > 0 || LOCKS.load(Ordering::Acquire) > 0 {
        S_FALSE
    } else {
        S_OK
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clsids_are_ours_stable_and_distinct() {
        let a = clsid_for("AH100-cam1");
        assert_eq!(a, clsid_for("AH100-cam1"));
        assert_ne!(a, clsid_for("AH100-cam2"));
        assert!(is_ours(&a));
        assert!(!is_ours(
            &windows::Win32::Media::MediaFoundation::CLSID_VideoInputDeviceCategory
        ));
    }
}
