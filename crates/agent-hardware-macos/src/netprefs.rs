//! What macOS keeps of agent-hardware's Ethernet adapters after they go: a network service for
//! each (System Settings > Network, "Ethernet Adapter (enN)"), and a record of each interface,
//! which reserves its `enN` name for its MAC address. configd makes both for any new Ethernet
//! interface, as for a USB adapter, and keeps them after unplug. `teardown` forgets them, as
//! root, through SystemConfiguration's preferences: `networksetup` will not remove the last
//! service of an interface.
//!
//! Only interfaces of agent-hardware's driver are touched, by the driver's class in each
//! record's I/O Registry path, and only those not present now: an adapter still plugged keeps
//! its service. A record forgotten makes its interface new again, so a later plug gets a
//! service from configd as the first one did.

use crate::cf::{Boolean, CFAllocatorRef, CFIndex, CFStringRef, CFTypeRef, Owned};
use serde_json::{json, Value};
use std::ffi::{c_char, CStr, CString};

/// The driver's class, in each of its interfaces' `IOPathMatch`.
const OURS: &str = "/AgentHardwareEthernetDriver/";

#[repr(C)]
struct CFArrayCallBacks {
    _private: [u8; 0],
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFTypeArrayCallBacks: CFArrayCallBacks;
    fn CFArrayGetTypeID() -> usize;
    fn CFGetTypeID(cf: CFTypeRef) -> usize;
    fn CFArrayGetCount(a: CFTypeRef) -> CFIndex;
    fn CFArrayGetValueAtIndex(a: CFTypeRef, i: CFIndex) -> CFTypeRef;
    fn CFArrayCreateMutable(
        alloc: CFAllocatorRef,
        capacity: CFIndex,
        callbacks: *const CFArrayCallBacks,
    ) -> CFTypeRef;
    fn CFArrayAppendValue(a: CFTypeRef, value: CFTypeRef);
}

#[link(name = "SystemConfiguration", kind = "framework")]
extern "C" {
    fn SCPreferencesCreate(
        alloc: CFAllocatorRef,
        name: CFStringRef,
        prefs_id: CFStringRef,
    ) -> CFTypeRef;
    fn SCPreferencesLock(prefs: CFTypeRef, wait: Boolean) -> Boolean;
    fn SCPreferencesUnlock(prefs: CFTypeRef) -> Boolean;
    fn SCPreferencesCommitChanges(prefs: CFTypeRef) -> Boolean;
    fn SCPreferencesApplyChanges(prefs: CFTypeRef) -> Boolean;
    fn SCPreferencesGetValue(prefs: CFTypeRef, key: CFStringRef) -> CFTypeRef;
    fn SCPreferencesSetValue(prefs: CFTypeRef, key: CFStringRef, value: CFTypeRef) -> Boolean;
    fn SCNetworkServiceCopyAll(prefs: CFTypeRef) -> CFTypeRef;
    fn SCNetworkServiceGetInterface(service: CFTypeRef) -> CFTypeRef;
    fn SCNetworkServiceGetName(service: CFTypeRef) -> CFStringRef;
    fn SCNetworkServiceRemove(service: CFTypeRef) -> Boolean;
    fn SCNetworkInterfaceGetBSDName(interface: CFTypeRef) -> CFStringRef;
    fn SCError() -> i32;
    fn SCErrorString(status: i32) -> *const c_char;
}

/// SystemConfiguration's last error, as text.
fn sc_error(what: &str) -> String {
    // SAFETY: SCErrorString returns a static C string for any status.
    let text = unsafe { CStr::from_ptr(SCErrorString(SCError())) }
        .to_string_lossy()
        .into_owned();
    format!("{what}: {text}")
}

/// The elements of a CFArray, borrowed and retained; none for anything else.
fn elements(array: &Owned) -> Vec<Owned> {
    // SAFETY: type ids have no preconditions; a CFArray's values live while it does, and each
    // is retained before the array can go.
    unsafe {
        if CFGetTypeID(array.as_ptr()) != CFArrayGetTypeID() {
            return Vec::new();
        }
        (0..CFArrayGetCount(array.as_ptr()))
            .filter_map(|i| Owned::from_get(CFArrayGetValueAtIndex(array.as_ptr(), i)))
            .collect()
    }
}

/// Whether an interface of this name exists now.
fn present(name: &str) -> bool {
    let Ok(name) = CString::new(name) else {
        return false;
    };
    // SAFETY: a C string; if_nametoindex reads it.
    unsafe { libc::if_nametoindex(name.as_ptr()) != 0 }
}

/// The preferences `id` (`None`: the network's, preferences.plist).
fn preferences(id: Option<&str>) -> Result<Owned, String> {
    let name = Owned::string("agent-hardware");
    let id = id.map(Owned::string);
    // SAFETY: two strings, or null for the default preferences; the result is +1.
    unsafe {
        Owned::from_create(SCPreferencesCreate(
            std::ptr::null(),
            name.as_ptr(),
            id.as_ref().map_or(std::ptr::null(), Owned::as_ptr),
        ))
    }
    .ok_or_else(|| sc_error("opening the network preferences"))
}

/// Forget the services and interface records of agent-hardware's adapters that are gone; with
/// `apply` false, only say which. Applying takes root, as `teardown` runs.
pub fn forget_ethernet(apply: bool) -> Result<Value, String> {
    let interfaces = preferences(Some("NetworkInterfaces.plist"))?;
    let services = preferences(None)?;
    let key = Owned::string("Interfaces");
    // SAFETY: a value borrowed from the preferences, retained.
    let records =
        unsafe { Owned::from_get(SCPreferencesGetValue(interfaces.as_ptr(), key.as_ptr())) }
            .map(|a| elements(&a))
            .unwrap_or_default();
    let ours = |r: &Owned| {
        r.get("IOPathMatch")
            .and_then(|p| p.to_string())
            .is_some_and(|p| p.contains(OURS))
    };
    let gone: Vec<String> = records
        .iter()
        .filter(|r| ours(r))
        .filter_map(|r| r.get("BSD Name")?.to_string())
        .filter(|n| !present(n))
        .collect();
    // SAFETY: an array of services, +1.
    let all = unsafe { Owned::from_create(SCNetworkServiceCopyAll(services.as_ptr())) }
        .map(|a| elements(&a))
        .unwrap_or_default();
    let doomed: Vec<(Owned, String)> = all
        .into_iter()
        .filter_map(|s| {
            // SAFETY: a service, its interface and their names, borrowed and retained.
            let (interface, name) = unsafe {
                let i = Owned::from_get(SCNetworkServiceGetInterface(s.as_ptr()))?;
                let bsd = Owned::from_get(SCNetworkInterfaceGetBSDName(i.as_ptr()))?.to_string()?;
                (
                    bsd,
                    Owned::from_get(SCNetworkServiceGetName(s.as_ptr()))
                        .and_then(|n| n.to_string())
                        .unwrap_or_default(),
                )
            };
            gone.contains(&interface).then_some((s, name))
        })
        .collect();
    let names: Vec<&str> = doomed.iter().map(|(_, n)| n.as_str()).collect();
    let report = json!({ "services": names, "interfaces": gone, "applied": apply });
    if !apply || gone.is_empty() {
        return Ok(report);
    }
    // SAFETY: preferences made above; locked, changed, committed, applied and unlocked here.
    unsafe {
        if SCPreferencesLock(services.as_ptr(), 1) == 0 {
            return Err(sc_error(
                "locking the network preferences (teardown runs as root)",
            ));
        }
        for (service, name) in &doomed {
            if SCNetworkServiceRemove(service.as_ptr()) == 0 {
                SCPreferencesUnlock(services.as_ptr());
                return Err(sc_error(&format!("removing the service {name}")));
            }
        }
        let saved = SCPreferencesCommitChanges(services.as_ptr()) != 0
            && SCPreferencesApplyChanges(services.as_ptr()) != 0;
        SCPreferencesUnlock(services.as_ptr());
        if !saved {
            return Err(sc_error("saving the network preferences"));
        }
        // The records of the gone interfaces left out of the list, the rest kept as they are.
        if SCPreferencesLock(interfaces.as_ptr(), 1) == 0 {
            return Err(sc_error("locking the interface records"));
        }
        let kept = CFArrayCreateMutable(std::ptr::null(), 0, &kCFTypeArrayCallBacks);
        let Some(kept) = Owned::from_create(kept) else {
            SCPreferencesUnlock(interfaces.as_ptr());
            return Err("making the list of interface records".into());
        };
        for r in records.iter().filter(|r| {
            !(ours(r)
                && r.get("BSD Name")
                    .and_then(|n| n.to_string())
                    .is_some_and(|n| gone.contains(&n)))
        }) {
            CFArrayAppendValue(kept.as_ptr(), r.as_ptr());
        }
        let saved = SCPreferencesSetValue(interfaces.as_ptr(), key.as_ptr(), kept.as_ptr()) != 0
            && SCPreferencesCommitChanges(interfaces.as_ptr()) != 0
            && SCPreferencesApplyChanges(interfaces.as_ptr()) != 0;
        SCPreferencesUnlock(interfaces.as_ptr());
        if !saved {
            return Err(sc_error("saving the interface records"));
        }
    }
    Ok(report)
}

/// The argument that runs [`forget_ethernet`] alone, as root, for a Mac whose adapters'
/// services should go without the rest of `teardown`: not a command, so not in the CLI.
pub const HELPER_ARG: &str = "__forget-ethernet";

/// Forget them, print what went, and say how it went as the exit status.
pub fn helper_main() -> i32 {
    match forget_ethernet(true) {
        Ok(report) => {
            println!("{report}");
            0
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_what_it_would_forget_without_changing_anything() {
        // Reading needs no privilege; whatever this Mac has, the plan names only interfaces
        // that are not present.
        let plan = forget_ethernet(false).unwrap();
        assert_eq!(plan["applied"], false);
        for name in plan["interfaces"].as_array().unwrap() {
            assert!(!present(name.as_str().unwrap()), "{name} is present");
        }
    }
}
