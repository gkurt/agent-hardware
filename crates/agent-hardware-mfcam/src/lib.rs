//! agent-hardware's Windows 11 camera: a Media Foundation media source for
//! `MFCreateVirtualCamera`.
//!
//! A virtual camera made with `MFCreateVirtualCamera` (mfvirtualcamera.h, Windows build
//! 22000+) is a software device the Frame Server publishes beside real cameras, so every app
//! sees it: the Camera app and Store apps (which list only Frame Server cameras) as well as
//! DirectShow and Media Foundation desktop apps. What the camera shows comes from a custom
//! media source, an in-process COM server the Frame Server service CoCreates by the CLSID the
//! camera was created with ("Frame Server Custom Media Source", Windows driver docs). That
//! service runs as LocalService in session 0, which decides most of this crate's shape:
//!
//! - **Registration is machine-wide and needs an administrator once.** The service resolves
//!   the CLSID through `HKLM\Software\Classes` (it has no view of the user's HKCU), and the
//!   DLL must sit where LocalService can read it (not the user's profile; VCamSample's
//!   "Access Denied on Start" pitfall). [`DllRegisterServer`], run by `register.ps1` from an
//!   elevated shell after copying the DLL under Program Files, writes the keys
//!   ([`registration`]).
//! - **Identity is a slot CLSID.** `IMFVirtualCamera::AddRegistryEntry` and `AddProperty`,
//!   the documented ways to hand a source per-camera settings, both require an administrator,
//!   and the symbolic link the Frame Server gives the source exists only after
//!   `IMFVirtualCamera::Start`, while the Frame Server already asks the source for its media
//!   types while publishing the camera. So registration writes [`SLOTS`] CLSIDs, all served
//!   by this DLL, and each plugged camera claims a free slot: the CLSID COM passes to
//!   [`DllGetClassObject`] names the slot, and the slot names the frame file. Each camera
//!   still gets its own friendly name, and distinct CLSIDs keep two cameras with the same
//!   name apart (MFCreateVirtualCamera keys a camera off its parameters).
//! - **Frames cross in a file-backed section the daemon creates.** See [`section`] for why
//!   not a `Global\` section, and for the DACL.
//!
//! This crate is both ends:
//!
//! - as a **cdylib** (`agent_hardware_mfcam.dll`), the COM server: [`source`] is the media
//!   source, [`convert`] turns the daemon's YUY2 into NV12;
//! - as an **rlib**, what the backend links: [`section`] to publish frames and read back what
//!   the source did, [`registration`] to check the one-time setup, [`clsid`] to name a slot;
//!   and what the in-process test links to drive the source with no registration at all
//!   ([`source::create`]).

// Every COM vtable method takes raw out-parameters, and the signatures belong to the
// interface rather than to us, so none of them can be marked `unsafe`.
#![allow(clippy::not_unsafe_ptr_arg_deref)]
// The Dll* entry points carry crate-unique symbol names and are exported under their COM
// names by build.rs, only from the DLL: see there for why.
#![cfg(windows)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, Ordering};

use windows::core::{implement, Interface, Result, GUID, HRESULT};
use windows::Win32::Foundation::{
    BOOL, CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_POINTER, S_FALSE, S_OK,
};
use windows::Win32::System::Com::{IClassFactory, IClassFactory_Impl};

pub mod activate;
pub mod convert;
pub mod registration;
pub mod section;
pub mod source;

/// How many cameras can be plugged at once, machine-wide. Each is a CLSID registered once by
/// the elevated setup; more slots cost nothing but registry keys.
pub const SLOTS: u32 = 8;

/// The top 96 bits every slot CLSID shares; the low 32 bits are the slot. Fixed for the life
/// of the project: changing it orphans every machine's registration.
const CLSID_FAMILY: u128 = 0x5d3c_8a41_e7f2_4b19_a6d0_4d46_0000_0000;

/// The friendly name a camera gets when the plug names none. Starts with "agent-hardware"
/// so an app's camera menu says what it is (DESIGN.md, "Honest by default"); the Frame
/// Server appends "Windows Virtual Camera" itself (MFCreateVirtualCamera docs).
pub const DEFAULT_NAME: &str = "agent-hardware Camera";

/// The CLSID of slot `slot`.
pub fn clsid(slot: u32) -> GUID {
    GUID::from_u128(CLSID_FAMILY | slot as u128)
}

/// The slot a CLSID names, if it is one of ours.
pub fn slot_of(clsid: &GUID) -> Option<u32> {
    let raw = clsid.to_u128();
    let slot = (raw & 0xffff_ffff) as u32;
    (raw & !0xffff_ffff == CLSID_FAMILY && slot < SLOTS).then_some(slot)
}

/// The CLSID as the registry and `MFCreateVirtualCamera`'s `sourceId` spell it: `{...}`.
pub fn braced(g: &GUID) -> String {
    format!("{{{g:?}}}")
}

/// Live objects and explicit server locks. A COM server may only be unloaded when both are
/// zero; unloading under a Frame Server still holding a source would take the service down.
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

/// The class factory for one slot.
#[implement(IClassFactory)]
struct Factory {
    slot: u32,
    _alive: Alive,
}

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(
        &self,
        punkouter: Option<&windows::core::IUnknown>,
        riid: *const GUID,
        ppvobject: *mut *mut c_void,
    ) -> Result<()> {
        if punkouter.is_some() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        if riid.is_null() || ppvobject.is_null() {
            return Err(E_POINTER.into());
        }
        // The Frame Server asks for `IMFActivate` ([`activate`] says why); anyone asking for
        // the source itself, such as a direct CoCreate, gets it, made now rather than when the
        // factory was: the camera that claimed the slot may have been replugged since.
        let activate = activate::Activate::create(self.slot)?;
        if unsafe { activate.query(riid, ppvobject) }.is_ok() {
            return Ok(());
        }
        let source = source::create_for_slot(self.slot)?;
        unsafe { source.query(riid, ppvobject).ok() }
    }

    fn LockServer(&self, flock: BOOL) -> Result<()> {
        if flock.as_bool() {
            LOCKS.fetch_add(1, Ordering::AcqRel);
        } else {
            LOCKS.fetch_sub(1, Ordering::AcqRel);
        }
        Ok(())
    }
}

/// COM's entry point: a class factory for any of our slot CLSIDs.
///
/// # Safety
/// COM contract: the pointers are the ones the loader passes.
// COM's names, which are not snake case.
#[allow(non_snake_case)]
#[export_name = "agent_hardware_mfcam_DllGetClassObject"]
pub unsafe extern "system" fn DllGetClassObject(
    rclsid: *const GUID,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if rclsid.is_null() || riid.is_null() || ppv.is_null() {
        return E_POINTER;
    }
    *ppv = std::ptr::null_mut();
    let Some(slot) = slot_of(&*rclsid) else {
        return CLASS_E_CLASSNOTAVAILABLE;
    };
    let factory: IClassFactory = Factory {
        slot,
        _alive: Alive::new(),
    }
    .into();
    factory.query(riid, ppv)
}

/// Unloadable only once nothing of ours is alive.
// COM's names, which are not snake case.
#[allow(non_snake_case)]
#[export_name = "agent_hardware_mfcam_DllCanUnloadNow"]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    if OBJECTS.load(Ordering::Acquire) > 0 || LOCKS.load(Ordering::Acquire) > 0 {
        S_FALSE
    } else {
        S_OK
    }
}

/// `regsvr32 agent_hardware_mfcam.dll`, elevated: register every slot under HKLM, pointing at
/// this DLL where it lies, and make the frame directory ([`registration::register`]).
// COM's names, which are not snake case.
#[allow(non_snake_case)]
#[export_name = "agent_hardware_mfcam_DllRegisterServer"]
pub extern "system" fn DllRegisterServer() -> HRESULT {
    match registration::this_dll().and_then(|dll| registration::register(&dll)) {
        Ok(()) => S_OK,
        Err(e) => e.code(),
    }
}

/// `regsvr32 /u agent_hardware_mfcam.dll`, elevated: remove every slot's keys.
// COM's names, which are not snake case.
#[allow(non_snake_case)]
#[export_name = "agent_hardware_mfcam_DllUnregisterServer"]
pub extern "system" fn DllUnregisterServer() -> HRESULT {
    match registration::unregister() {
        Ok(()) => S_OK,
        Err(e) => e.code(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_round_trip_and_stay_in_the_family() {
        for slot in 0..SLOTS {
            assert_eq!(slot_of(&clsid(slot)), Some(slot));
        }
        assert_eq!(slot_of(&clsid(SLOTS)), None, "past the registered slots");
        assert_eq!(
            slot_of(&GUID::from_u128(0x7a1e_4c2d_93b8_4f06_0000_0000_0000_0001)),
            None
        );
        assert_eq!(braced(&clsid(3)), "{5D3C8A41-E7F2-4B19-A6D0-4D4600000003}");
    }
}
