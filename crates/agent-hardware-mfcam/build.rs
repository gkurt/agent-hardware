//! Export the COM entry points under their COM names from the DLL only.
//!
//! The functions carry crate-unique symbol names (`agent_hardware_mfcam_Dll...`, see
//! `lib.rs`), because the rlib half of this crate is linked into the same binaries as
//! `agent-hardware-vcam`'s, which also defines `DllGetClassObject` and `DllCanUnloadNow`:
//! two `#[no_mangle]` definitions of one name fail the link (LNK1169). `rustc-cdylib-link-arg`
//! reaches only the cdylib's link, where `/EXPORT:name=internal` publishes each under the
//! name COM and regsvr32 look up, and `PRIVATE` keeps them out of the import library as COM
//! entry points should be (link.exe's /EXPORT syntax).

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let msvc = std::env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|env| env == "msvc");
    if !msvc {
        return;
    }
    for name in [
        "DllGetClassObject",
        "DllCanUnloadNow",
        "DllRegisterServer",
        "DllUnregisterServer",
    ] {
        println!("cargo:rustc-cdylib-link-arg=/EXPORT:{name}=agent_hardware_mfcam_{name},PRIVATE");
    }
}
