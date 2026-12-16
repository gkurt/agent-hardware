//! A named shared section, mapped: the crossing [`channel`](crate::channel) is built on.
//!
//! Names are `Local\`, the namespace the two ends share: a DirectShow filter is loaded
//! in-process by the consuming application, so it always runs in the user's own session,
//! as the daemon does.

use windows::core::{Error, Result, HSTRING};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, SetLastError, ERROR_ALREADY_EXISTS, E_FAIL, HANDLE,
    INVALID_HANDLE_VALUE, WIN32_ERROR,
};
use windows::Win32::System::Memory::{
    CreateFileMappingW, MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, VirtualQuery,
    FILE_MAP_READ, FILE_MAP_WRITE, MEMORY_BASIC_INFORMATION, MEMORY_MAPPED_VIEW_ADDRESS,
    PAGE_READWRITE,
};

/// A mapped section and the handle keeping it alive.
pub(crate) struct View {
    handle: HANDLE,
    base: *mut u8,
    len: usize,
}

// A section is shared memory by construction; every access to it goes through atomics or
// the seqlock in `channel`, from whichever thread the caller runs on.
unsafe impl Send for View {}
unsafe impl Sync for View {}

impl View {
    /// Create a section of `bytes`, zero-filled by Windows. Names are unique per plug
    /// (`registry::section_name`), so finding one already there means another writer holds
    /// it, which is refused rather than shared.
    pub(crate) fn create(name: &str, bytes: usize) -> Result<Self> {
        // Cleared first: success leaves the last error alone unless the name existed.
        unsafe { SetLastError(WIN32_ERROR(0)) };
        let handle = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                None,
                PAGE_READWRITE,
                (bytes as u64 >> 32) as u32,
                bytes as u32,
                &HSTRING::from(name),
            )?
        };
        // CreateFileMappingW succeeds on an existing name and says so only in the last error.
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            unsafe {
                let _ = CloseHandle(handle);
            }
            return Err(Error::new(
                E_FAIL,
                "a camera section of that name already exists",
            ));
        }
        Self::map(handle, bytes)
    }

    /// Map the whole of a section someone else created, read-write: the filter writes its
    /// seat and delivery count into it. `len` is what the mapping really holds, so a reader
    /// can check a header's claims against it before trusting them.
    pub(crate) fn open(name: &str) -> Result<Self> {
        let handle = unsafe {
            OpenFileMappingW(
                (FILE_MAP_READ | FILE_MAP_WRITE).0,
                false,
                &HSTRING::from(name),
            )?
        };
        Self::map(handle, 0)
    }

    pub(crate) fn base(&self) -> *mut u8 {
        self.base
    }

    pub(crate) fn len(&self) -> usize {
        self.len
    }

    fn map(handle: HANDLE, bytes: usize) -> Result<Self> {
        let access = FILE_MAP_READ | FILE_MAP_WRITE;
        // Zero bytes maps the whole section, whatever size its creator gave it.
        let address = unsafe { MapViewOfFile(handle, access, 0, 0, bytes) };
        if address.Value.is_null() {
            let error = Error::from_win32();
            unsafe {
                let _ = CloseHandle(handle);
            }
            return Err(error);
        }
        let mut info = MEMORY_BASIC_INFORMATION::default();
        let got = unsafe {
            VirtualQuery(
                Some(address.Value),
                &mut info,
                std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        let len = if got == 0 { bytes } else { info.RegionSize };
        Ok(Self {
            handle,
            base: address.Value as *mut u8,
            len,
        })
    }
}

impl Drop for View {
    fn drop(&mut self) {
        unsafe {
            let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: self.base as *mut _,
            });
            let _ = CloseHandle(self.handle);
        }
    }
}
