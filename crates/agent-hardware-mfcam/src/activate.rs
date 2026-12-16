//! The `IMFActivate` the Frame Server asks a virtual camera's CLSID for.
//!
//! `IMFVirtualCamera::Start` fails with `E_NOINTERFACE` when the CLSID's object is only a
//! media source: the Frame Server CoCreates the CLSID for `IMFActivate`, sets its own
//! attributes on it, and only then calls `ActivateObject` for the source. Both of Microsoft's
//! samples are built that way (Windows-Camera's `VirtualCameraMediaSourceActivate`, and
//! VCamSample's `Activator`), though the "Frame Server Custom Media Source" page describes the
//! activate as optional; the page covers sources that a stub driver's INF names, which the
//! Frame Server creates differently.
//!
//! The attribute store is MF's own (`MFCreateAttributes`), forwarded method by method:
//! nothing here reads it, since the CLSID already names the slot.

use std::ffi::c_void;
use std::sync::{Mutex, MutexGuard};

use windows::core::{implement, IUnknown, Interface, Result, GUID, PCWSTR, PROPVARIANT, PWSTR};
use windows::Win32::Foundation::{BOOL, E_POINTER};
use windows::Win32::Media::MediaFoundation::*;

use crate::{source, Alive};

/// Activates the source of one slot.
#[implement(IMFActivate)]
pub struct Activate {
    slot: u32,
    store: IMFAttributes,
    /// The source `ActivateObject` made: MF's activation objects hand back the same object
    /// until `ShutdownObject` or `DetachObject` (`IMFActivate::ActivateObject` docs).
    source: Mutex<Option<IMFMediaSource>>,
    _alive: Alive,
}

impl Activate {
    /// The activate for slot `slot`, as the class factory hands it out.
    pub fn create(slot: u32) -> Result<IMFActivate> {
        let mut store = None;
        unsafe { MFCreateAttributes(&mut store, 4)? };
        let store = store.ok_or(windows::core::Error::from(E_POINTER))?;
        Ok(Activate {
            slot,
            store,
            source: Mutex::new(None),
            _alive: Alive::new(),
        }
        .into())
    }

    fn source(&self) -> MutexGuard<'_, Option<IMFMediaSource>> {
        self.source.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl IMFActivate_Impl for Activate_Impl {
    fn ActivateObject(&self, riid: *const GUID, ppv: *mut *mut c_void) -> Result<()> {
        if ppv.is_null() {
            return Err(E_POINTER.into());
        }
        let mut held = self.source();
        let source = match &*held {
            Some(s) => s.clone(),
            None => {
                // The frame file is found now, not when the activate was made: the camera
                // that claimed the slot may have been replugged since.
                let s = source::create_for_slot(self.slot)?;
                *held = Some(s.clone());
                s
            }
        };
        unsafe { source.query(riid, ppv).ok() }
    }

    fn ShutdownObject(&self) -> Result<()> {
        if let Some(s) = self.source().take() {
            unsafe { s.Shutdown()? };
        }
        Ok(())
    }

    fn DetachObject(&self) -> Result<()> {
        self.source().take();
        Ok(())
    }
}

// Every method forwards to the store; the raw vtable is used where the `windows` wrapper
// takes a slice or a generic instead of the caller's pointers.
impl IMFAttributes_Impl for Activate_Impl {
    fn GetItem(&self, key: *const GUID, value: *mut PROPVARIANT) -> Result<()> {
        unsafe { self.store.GetItem(key, (!value.is_null()).then_some(value)) }
    }
    fn GetItemType(&self, key: *const GUID) -> Result<MF_ATTRIBUTE_TYPE> {
        unsafe { self.store.GetItemType(key) }
    }
    fn CompareItem(&self, key: *const GUID, value: *const PROPVARIANT) -> Result<BOOL> {
        unsafe { self.store.CompareItem(key, value) }
    }
    fn Compare(
        &self,
        theirs: Option<&IMFAttributes>,
        matchtype: MF_ATTRIBUTES_MATCH_TYPE,
    ) -> Result<BOOL> {
        unsafe { self.store.Compare(theirs, matchtype) }
    }
    fn GetUINT32(&self, key: *const GUID) -> Result<u32> {
        unsafe { self.store.GetUINT32(key) }
    }
    fn GetUINT64(&self, key: *const GUID) -> Result<u64> {
        unsafe { self.store.GetUINT64(key) }
    }
    fn GetDouble(&self, key: *const GUID) -> Result<f64> {
        unsafe { self.store.GetDouble(key) }
    }
    fn GetGUID(&self, key: *const GUID) -> Result<GUID> {
        unsafe { self.store.GetGUID(key) }
    }
    fn GetStringLength(&self, key: *const GUID) -> Result<u32> {
        unsafe { self.store.GetStringLength(key) }
    }
    fn GetString(&self, key: *const GUID, value: PWSTR, size: u32, length: *mut u32) -> Result<()> {
        unsafe {
            (Interface::vtable(&self.store).GetString)(
                Interface::as_raw(&self.store),
                key,
                value,
                size,
                length,
            )
            .ok()
        }
    }
    fn GetAllocatedString(
        &self,
        key: *const GUID,
        value: *mut PWSTR,
        length: *mut u32,
    ) -> Result<()> {
        unsafe { self.store.GetAllocatedString(key, value, length) }
    }
    fn GetBlobSize(&self, key: *const GUID) -> Result<u32> {
        unsafe { self.store.GetBlobSize(key) }
    }
    fn GetBlob(
        &self,
        key: *const GUID,
        buf: *mut u8,
        size: u32,
        blob_size: *mut u32,
    ) -> Result<()> {
        unsafe {
            (Interface::vtable(&self.store).GetBlob)(
                Interface::as_raw(&self.store),
                key,
                buf,
                size,
                blob_size,
            )
            .ok()
        }
    }
    fn GetAllocatedBlob(&self, key: *const GUID, buf: *mut *mut u8, size: *mut u32) -> Result<()> {
        unsafe { self.store.GetAllocatedBlob(key, buf, size) }
    }
    fn GetUnknown(&self, key: *const GUID, riid: *const GUID, ppv: *mut *mut c_void) -> Result<()> {
        unsafe {
            (Interface::vtable(&self.store).GetUnknown)(
                Interface::as_raw(&self.store),
                key,
                riid,
                ppv,
            )
            .ok()
        }
    }
    fn SetItem(&self, key: *const GUID, value: *const PROPVARIANT) -> Result<()> {
        unsafe { self.store.SetItem(key, value) }
    }
    fn DeleteItem(&self, key: *const GUID) -> Result<()> {
        unsafe { self.store.DeleteItem(key) }
    }
    fn DeleteAllItems(&self) -> Result<()> {
        unsafe { self.store.DeleteAllItems() }
    }
    fn SetUINT32(&self, key: *const GUID, value: u32) -> Result<()> {
        unsafe { self.store.SetUINT32(key, value) }
    }
    fn SetUINT64(&self, key: *const GUID, value: u64) -> Result<()> {
        unsafe { self.store.SetUINT64(key, value) }
    }
    fn SetDouble(&self, key: *const GUID, value: f64) -> Result<()> {
        unsafe { self.store.SetDouble(key, value) }
    }
    fn SetGUID(&self, key: *const GUID, value: *const GUID) -> Result<()> {
        unsafe { self.store.SetGUID(key, value) }
    }
    fn SetString(&self, key: *const GUID, value: &PCWSTR) -> Result<()> {
        unsafe { self.store.SetString(key, *value) }
    }
    fn SetBlob(&self, key: *const GUID, buf: *const u8, size: u32) -> Result<()> {
        unsafe {
            (Interface::vtable(&self.store).SetBlob)(Interface::as_raw(&self.store), key, buf, size)
                .ok()
        }
    }
    fn SetUnknown(&self, key: *const GUID, unknown: Option<&IUnknown>) -> Result<()> {
        unsafe { self.store.SetUnknown(key, unknown) }
    }
    fn LockStore(&self) -> Result<()> {
        unsafe { self.store.LockStore() }
    }
    fn UnlockStore(&self) -> Result<()> {
        unsafe { self.store.UnlockStore() }
    }
    fn GetCount(&self) -> Result<u32> {
        unsafe { self.store.GetCount() }
    }
    fn GetItemByIndex(&self, index: u32, key: *mut GUID, value: *mut PROPVARIANT) -> Result<()> {
        unsafe {
            self.store
                .GetItemByIndex(index, key, (!value.is_null()).then_some(value))
        }
    }
    fn CopyAllItems(&self, dest: Option<&IMFAttributes>) -> Result<()> {
        unsafe { self.store.CopyAllItems(dest) }
    }
}
