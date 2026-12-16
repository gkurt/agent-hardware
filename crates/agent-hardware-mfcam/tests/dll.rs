//! The built DLL, as COM sees it: loaded by path, its entry points found under their COM
//! names, and a slot's class factory making an activate and its media source, which is what
//! the Frame Server does after reading the HKLM registration (here skipped: nothing is registered).
#![cfg(windows)]

use std::ffi::c_void;
use std::path::PathBuf;

use agent_hardware_mfcam::{clsid, SLOTS};
use windows::core::{Interface, GUID, HRESULT, HSTRING, PCSTR};
use windows::Win32::Foundation::{CLASS_E_CLASSNOTAVAILABLE, S_OK};
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFMediaSource, MFStartup, MFMEDIASOURCE_IS_LIVE, MFSTARTUP_FULL, MF_VERSION,
};
use windows::Win32::System::Com::{CoInitializeEx, IClassFactory, COINIT_MULTITHREADED};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

type GetClassObject =
    unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut c_void) -> HRESULT;

/// Cargo puts the cdylib beside the test's `deps` directory.
fn dll() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let deps = exe.parent().unwrap();
    [
        deps.join("agent_hardware_mfcam.dll"),
        deps.parent().unwrap().join("agent_hardware_mfcam.dll"),
    ]
    .into_iter()
    .find(|p| p.is_file())
    .expect("cargo built agent_hardware_mfcam.dll")
}

#[test]
fn com_entry_points_make_a_live_source() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_FULL).unwrap();
        let module = LoadLibraryW(&HSTRING::from(dll().as_os_str())).unwrap();
        for name in [
            "DllGetClassObject\0",
            "DllCanUnloadNow\0",
            "DllRegisterServer\0",
            "DllUnregisterServer\0",
        ] {
            assert!(
                GetProcAddress(module, PCSTR(name.as_ptr())).is_some(),
                "{name} is exported"
            );
        }
        let get: GetClassObject = std::mem::transmute(
            GetProcAddress(module, PCSTR(c"DllGetClassObject".as_ptr().cast())).unwrap(),
        );

        let mut raw = std::ptr::null_mut();
        let foreign = GUID::from_u128(0x1234);
        assert_eq!(
            get(&foreign, &IClassFactory::IID, &mut raw),
            CLASS_E_CLASSNOTAVAILABLE
        );
        assert_eq!(
            get(&clsid(SLOTS), &IClassFactory::IID, &mut raw),
            CLASS_E_CLASSNOTAVAILABLE,
            "past the registered slots"
        );

        assert_eq!(get(&clsid(0), &IClassFactory::IID, &mut raw), S_OK);
        let factory = IClassFactory::from_raw(raw);
        let source: IMFMediaSource = factory.CreateInstance(None).unwrap();
        assert_eq!(
            source.GetCharacteristics().unwrap(),
            MFMEDIASOURCE_IS_LIVE.0 as u32
        );
        assert!(source.CreatePresentationDescriptor().is_ok());
        source.Shutdown().unwrap();

        // The Frame Server's route: an activate it sets attributes on, then the source, the
        // same one until the activate is shut down.
        let activate: IMFActivate = factory.CreateInstance(None).unwrap();
        let key = GUID::from_u128(0x5678);
        activate.SetUINT32(&key, 7).unwrap();
        assert_eq!(activate.GetUINT32(&key).unwrap(), 7);
        let first: IMFMediaSource = activate.ActivateObject().unwrap();
        let again: IMFMediaSource = activate.ActivateObject().unwrap();
        assert_eq!(first, again);
        assert!(first.CreatePresentationDescriptor().is_ok());
        activate.ShutdownObject().unwrap();
        assert!(
            first.CreatePresentationDescriptor().is_err(),
            "shut down with the activate"
        );
    }
}
