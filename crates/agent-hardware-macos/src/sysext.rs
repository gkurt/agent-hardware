//! Activating and deactivating the camera extension (SystemExtensions.framework).
//!
//! macOS activates a system extension only at the request of the app that carries it
//! (`Contents/Library/SystemExtensions/<id>.systemextension`), signed with a provisioning
//! profile that grants `com.apple.developer.system-extension.install`, and run from
//! /Applications. The CLI is that app's executable when built into `AgentHardware.app`
//! (packaging/macos/build-app.sh), so `setup` asks from it: through a helper,
//! `agent-hardware __sysext activate`, run as the user who ran sudo, as the request is the
//! logged-in user's app's (sysextd asks that user to allow it in System Settings).
//!
//! The request answers on a dispatch queue through a delegate; the helper waits for it and
//! prints one JSON line: `activated`, `needs_approval` (the user must allow it in System
//! Settings; macOS finishes the activation then, without us), `needs_reboot`, or `failed`
//! with macOS's message.
#![allow(non_upper_case_globals)]

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, NSObject};
use objc2::{class, define_class, msg_send, AllocAnyThread, DefinedClass};
use serde::{Deserialize, Serialize};
use std::ffi::{c_void, CStr, CString};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Mutex};
use std::time::Duration;

/// The helper's first argument; its second is `activate` or `deactivate`.
pub const HELPER_ARG: &str = "__sysext";
/// How long the helper waits for macOS's answer (approval is not waited for).
const ANSWER_TIMEOUT: Duration = Duration::from_secs(60);

#[link(name = "SystemExtensions", kind = "framework")]
extern "C" {
    /// Referenced so the framework, whose classes are found by name, is linked.
    static OSSystemExtensionErrorDomain: *const AnyObject;
}

extern "C" {
    fn dispatch_queue_create(label: *const libc::c_char, attr: *const c_void) -> *mut c_void;
}

/// How a request ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "outcome", content = "message")]
pub enum Outcome {
    Activated,
    Deactivated,
    NeedsApproval,
    NeedsReboot,
    Failed(String),
}

/// The camera extension this executable's app bundle carries, by its bundle id: `None` when
/// the executable is not in an app bundle with one (a plain `cargo build`).
pub fn embedded() -> Option<String> {
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    embedded_in(&exe)
}

fn embedded_in(exe: &Path) -> Option<String> {
    // <App>.app/Contents/MacOS/agent-hardware -> <App>.app/Contents/Library/SystemExtensions.
    let contents = exe.parent()?.parent()?;
    let dir = contents.join("Library/SystemExtensions");
    let ext = std::fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).find(|p| p.extension().is_some_and(|e| e == "systemextension"))?;
    // A system extension's bundle is named after its bundle id.
    ext.file_stem().map(|s| s.to_string_lossy().into_owned())
}

/// The app bundle this executable is in, for messages.
pub fn app_bundle() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    let app = exe.parent()?.parent()?.parent()?;
    app.extension().is_some_and(|e| e == "app").then(|| app.to_path_buf())
}

struct Ivars {
    done: Mutex<Option<mpsc::Sender<Outcome>>>,
    removing: bool,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and Delegate has no Drop.
    #[unsafe(super(NSObject))]
    #[name = "AgentHardwareSystemExtensionDelegate"]
    #[ivars = Ivars]
    struct Delegate;

    // The OSSystemExtensionRequestDelegate methods (OSSystemExtensionRequest.h).
    impl Delegate {
        #[unsafe(method(request:actionForReplacingExtension:withExtension:))]
        fn replace(&self, _request: &AnyObject, _existing: &AnyObject, _replacement: &AnyObject) -> isize {
            // OSSystemExtensionReplacementActionReplace: a newer build replaces the active one.
            1
        }

        #[unsafe(method(requestNeedsUserApproval:))]
        fn needs_approval(&self, _request: &AnyObject) {
            self.finish(Outcome::NeedsApproval);
        }

        #[unsafe(method(request:didFinishWithResult:))]
        fn finished(&self, _request: &AnyObject, result: isize) {
            // OSSystemExtensionRequestResult: 0 completed, 1 will complete after a reboot.
            self.finish(match (result, self.ivars().removing) {
                (1, _) => Outcome::NeedsReboot,
                (_, true) => Outcome::Deactivated,
                (_, false) => Outcome::Activated,
            });
        }

        #[unsafe(method(request:didFailWithError:))]
        fn failed(&self, _request: &AnyObject, error: &AnyObject) {
            self.finish(Outcome::Failed(describe(error)));
        }
    }
);

impl Delegate {
    fn new(done: mpsc::Sender<Outcome>, removing: bool) -> Retained<Self> {
        let this = Self::alloc().set_ivars(Ivars { done: Mutex::new(Some(done)), removing });
        // SAFETY: NSObject's init on a freshly allocated object.
        unsafe { msg_send![super(this), init] }
    }

    fn finish(&self, outcome: Outcome) {
        if let Some(done) = self.ivars().done.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = done.send(outcome);
        }
    }
}

/// An NSError's localized description, with its domain and code.
fn describe(error: &AnyObject) -> String {
    // SAFETY: NSError's methods; the strings are autoreleased and copied out at once.
    unsafe {
        let text: *mut AnyObject = msg_send![error, localizedDescription];
        let domain: *mut AnyObject = msg_send![error, domain];
        let code: isize = msg_send![error, code];
        let utf8 = |s: *mut AnyObject| -> String {
            if s.is_null() {
                return String::new();
            }
            let p: *const libc::c_char = msg_send![&*s, UTF8String];
            if p.is_null() {
                String::new()
            } else {
                CStr::from_ptr(p).to_string_lossy().into_owned()
            }
        };
        format!("{} ({} {code})", utf8(text), utf8(domain))
    }
}

/// Submit the request and wait for its answer, in this process.
fn request(identifier: &str, removing: bool) -> Outcome {
    // SAFETY: the framework's own error domain, a constant NSString; reading it links the
    // framework the classes below are looked up in.
    let _ = unsafe { OSSystemExtensionErrorDomain };
    let (Some(request_class), Some(manager_class)) = (AnyClass::get(c"OSSystemExtensionRequest"), AnyClass::get(c"OSSystemExtensionManager")) else {
        return Outcome::Failed("this macOS has no SystemExtensions framework".into());
    };
    let Ok(id) = CString::new(identifier) else { return Outcome::Failed("an extension id with a NUL".into()) };
    let (tx, rx) = mpsc::channel();
    // SAFETY: the documented class methods with an NSString and a serial dispatch queue that
    // lives as long as the process (it is never released: this process ends with the
    // request). The request holds its delegate weakly, so both are kept until it answers.
    unsafe {
        let queue = dispatch_queue_create(c"agent-hardware.sysext".as_ptr(), std::ptr::null());
        let identifier: Retained<AnyObject> = msg_send![class!(NSString), stringWithUTF8String: id.as_ptr()];
        let request: Retained<AnyObject> = if removing {
            msg_send![request_class, deactivationRequestForExtension: &*identifier, queue: queue.cast::<AnyObject>()]
        } else {
            msg_send![request_class, activationRequestForExtension: &*identifier, queue: queue.cast::<AnyObject>()]
        };
        let delegate = Delegate::new(tx, removing);
        let _: () = msg_send![&*request, setDelegate: &*delegate];
        let manager: *mut AnyObject = msg_send![manager_class, sharedManager];
        if manager.is_null() {
            return Outcome::Failed("no system extension manager".into());
        }
        let _: () = msg_send![&*manager, submitRequest: &*request];
        let outcome = rx.recv_timeout(ANSWER_TIMEOUT).unwrap_or_else(|_| Outcome::Failed(format!("macOS did not answer within {}s", ANSWER_TIMEOUT.as_secs())));
        drop(delegate);
        drop(request);
        outcome
    }
}

/// The helper's main: `activate` or `deactivate` the embedded extension, printing the outcome.
pub fn helper_main(action: &str) -> i32 {
    let outcome = match (action, embedded()) {
        (_, None) => Outcome::Failed("this agent-hardware is not in an app bundle that carries the camera extension".into()),
        ("activate", Some(id)) => request(&id, false),
        ("deactivate", Some(id)) => request(&id, true),
        _ => return 2,
    };
    println!("{}", serde_json::to_string(&outcome).unwrap_or_default());
    match outcome {
        Outcome::Failed(_) => 1,
        Outcome::Activated | Outcome::Deactivated | Outcome::NeedsApproval | Outcome::NeedsReboot => 0,
    }
}

/// Run the helper as `user` (the one who ran sudo), and read its outcome.
pub fn run_as(user: &str, action: &str) -> Outcome {
    let Ok(exe) = std::env::current_exe() else { return Outcome::Failed("finding agent-hardware's own path".into()) };
    let out = std::process::Command::new("/usr/bin/sudo").args(["-u", user, "--"]).arg(exe).args([HELPER_ARG, action]).output();
    match out {
        Ok(o) => serde_json::from_slice(String::from_utf8_lossy(&o.stdout).trim().as_bytes())
            .unwrap_or_else(|_| Outcome::Failed(format!("the activation helper said nothing ({})", String::from_utf8_lossy(&o.stderr).trim()))),
        Err(e) => Outcome::Failed(format!("running the activation helper: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_extension_is_found_beside_the_executable_by_its_bundle_name() {
        let dir = std::env::temp_dir().join(format!("ah-sysext-{}", std::process::id()));
        let app = dir.join("AgentHardware.app/Contents");
        std::fs::create_dir_all(app.join("MacOS")).unwrap();
        assert_eq!(embedded_in(&app.join("MacOS/agent-hardware")), None);
        std::fs::create_dir_all(app.join("Library/SystemExtensions/dev.example.cli.camera.systemextension")).unwrap();
        assert_eq!(embedded_in(&app.join("MacOS/agent-hardware")).as_deref(), Some("dev.example.cli.camera"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn outcomes_cross_as_json() {
        for o in [Outcome::Activated, Outcome::NeedsApproval, Outcome::Failed("no".into())] {
            assert_eq!(serde_json::from_str::<Outcome>(&serde_json::to_string(&o).unwrap()).unwrap(), o);
        }
    }
}
