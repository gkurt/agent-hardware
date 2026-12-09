//! What the daemon asks of the OS beyond devices: the platform it reports, and a process's
//! start time, which tells a live daemon from a later process that reused its pid.

use serde_json::{json, Value};
use std::process::Command;

/// A `sysctl` string, such as `kern.osproductversion`.
fn sysctl(name: &str) -> Option<String> {
    let c = std::ffi::CString::new(name).ok()?;
    let mut len: libc::size_t = 0;
    // SAFETY: the first call asks for the length, the second fills a buffer of that length.
    unsafe {
        if libc::sysctlbyname(c.as_ptr(), std::ptr::null_mut(), &mut len, std::ptr::null_mut(), 0) != 0 || len == 0 {
            return None;
        }
        let mut buf = vec![0u8; len];
        if libc::sysctlbyname(c.as_ptr(), buf.as_mut_ptr().cast(), &mut len, std::ptr::null_mut(), 0) != 0 {
            return None;
        }
        buf.truncate(len);
        Some(String::from_utf8_lossy(&buf).trim_end_matches('\0').to_string())
    }
}

/// What `status` reports under `platform`.
pub fn platform() -> Value {
    let sip = Command::new("/usr/bin/csrutil").arg("status").output().ok().map(|o| String::from_utf8_lossy(&o.stdout).contains("enabled"));
    json!({
        "os": "macos",
        "version": sysctl("kern.osproductversion"),
        "build": sysctl("kern.osversion"),
        "kernel": sysctl("kern.osrelease"),
        "arch": std::env::consts::ARCH,
        "sip": sip,
    })
}

/// A process's start time in microseconds since the epoch (proc_pidinfo's
/// PROC_PIDTBSDINFO), as a token that tells it from a later process with its pid.
pub fn process_started(pid: u32) -> Option<String> {
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: proc_pidinfo writes at most `size` bytes into `info`.
    let got =
        unsafe { libc::proc_pidinfo(pid as libc::c_int, libc::PROC_PIDTBSDINFO, 0, (&mut info as *mut libc::proc_bsdinfo).cast(), size) };
    (got == size).then(|| format!("{}", info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec))
}

#[link(name = "Carbon", kind = "framework")]
extern "C" {
    static kTISPropertyInputSourceID: *const std::ffi::c_void;
    fn TISCopyCurrentKeyboardLayoutInputSource() -> *const std::ffi::c_void;
    fn TISGetInputSourceProperty(source: *const std::ffi::c_void, key: *const std::ffi::c_void) -> *const std::ffi::c_void;
}

/// The id of the keyboard layout macOS reads keys through now
/// (`com.apple.keylayout.Turkish-QWERTY-PC`), which is what turns posted key codes into text.
pub fn keyboard_layout() -> Option<String> {
    // SAFETY: a +1 input source, whose id property is borrowed and copied before the source
    // goes; both are CoreFoundation objects.
    unsafe {
        let source = crate::cf::Owned::from_create(TISCopyCurrentKeyboardLayoutInputSource())?;
        let id = crate::cf::Owned::from_get(TISGetInputSourceProperty(source.as_ptr(), kTISPropertyInputSourceID))?;
        id.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platform_and_start_time() {
        let p = platform();
        assert_eq!(p["os"], "macos");
        assert!(p["version"].as_str().is_some_and(|v| !v.is_empty()), "{p}");
        let me = process_started(std::process::id()).unwrap();
        assert_eq!(process_started(std::process::id()).as_deref(), Some(me.as_str()));
        assert_eq!(process_started(0x7fff_fff0), None, "no such process");
    }
}
