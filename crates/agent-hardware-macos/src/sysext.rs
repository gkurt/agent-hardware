//! Activating and deactivating the system extensions the app carries (SystemExtensions.framework):
//! the camera extension (`--via cmio`), the network extension (`--via tunnel`) and the Ethernet
//! driver (`--via dext`), a DriverKit extension, which macOS activates the same way.
//!
//! macOS activates a system extension only at the request of the app that carries it
//! (`Contents/Library/SystemExtensions/<id>.systemextension`, or `<id>.dext` for a driver),
//! signed with a provisioning
//! profile that grants `com.apple.developer.system-extension.install`, and run from
//! /Applications. The CLI is that app's executable when built into `AgentHardware.app`
//! (packaging/macos/build-app.sh), so `setup` copies the app it runs from into /Applications
//! ([`install_app`]), wherever it was built or unpacked, and asks from that copy: through a helper,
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

/// The helper's first argument; its second is `activate` or `deactivate`, its third which
/// extension ([`Extension::name`]).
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

/// A system extension the app can carry. Its bundle id is the app's and a suffix
/// (packaging/macos/build-app.sh).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Extension {
    /// The camera extension (drivers/macos-camera), `--via cmio`.
    Camera,
    /// The network extension (drivers/macos-network), a packet tunnel, `--via tunnel`.
    Tunnel,
    /// The Ethernet driver (drivers/macos-ethernet), a DriverKit extension, `--via dext`.
    Ethernet,
}

impl Extension {
    pub const ALL: [Extension; 3] = [Extension::Camera, Extension::Tunnel, Extension::Ethernet];

    /// Its name, as the helper takes it, and its bundle id's last part.
    pub fn name(self) -> &'static str {
        match self {
            Extension::Camera => "camera",
            Extension::Tunnel => "tunnel",
            Extension::Ethernet => "ethernet",
        }
    }

    /// Its bundle's extension: a DriverKit driver's is `dext`.
    fn bundle_extension(self) -> &'static str {
        match self {
            Extension::Camera | Extension::Tunnel => "systemextension",
            Extension::Ethernet => "dext",
        }
    }

    pub fn parse(name: &str) -> Option<Extension> {
        Extension::ALL.into_iter().find(|e| e.name() == name)
    }
}

/// The extension `which` that this executable's app bundle carries, by its bundle id: `None`
/// when the executable is not in an app bundle with one (a plain `cargo build`, or an app
/// built without it).
pub fn embedded(which: Extension) -> Option<String> {
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    embedded_in(&exe, which)
}

fn embedded_in(exe: &Path, which: Extension) -> Option<String> {
    bundle_in(exe, which).and_then(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
}

/// The bundle of the extension `which` in the app whose executable is `exe`.
fn bundle_in(exe: &Path, which: Extension) -> Option<PathBuf> {
    // <App>.app/Contents/MacOS/agent-hardware -> <App>.app/Contents/Library/SystemExtensions.
    let contents = exe.parent()?.parent()?;
    let dir = contents.join("Library/SystemExtensions");
    let suffix = format!(".{}", which.name());
    // A system extension's bundle is named after its bundle id.
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            p.extension().is_some_and(|e| e == which.bundle_extension())
                && p.file_stem()
                    .is_some_and(|s| s.to_string_lossy().ends_with(&suffix))
        })
}

/// Whether this build signed the extension `which` with its provisioning profile, which
/// `build-app.sh` embeds in it. Only a profile grants an extension its entitlements: an ad hoc
/// build carries it without them, and macOS never activates it, so `setup` cannot help.
pub fn provisioned(which: Extension) -> bool {
    let Some(bundle) = std::env::current_exe()
        .ok()
        .and_then(|e| e.canonicalize().ok())
        .and_then(|e| bundle_in(&e, which))
    else {
        return false;
    };
    // A driver's bundle is flat; a system extension's has Contents.
    let profile = match which {
        Extension::Ethernet => bundle.join("embedded.provisionprofile"),
        Extension::Camera | Extension::Tunnel => bundle.join("Contents/embedded.provisionprofile"),
    };
    profile.is_file()
}

/// Whether macOS has the extension `id` activated and enabled, as `systemextensionsctl list`
/// says: a line with its bundle id and `[activated enabled]`.
pub(crate) fn active(id: &str) -> bool {
    let Ok(out) = std::process::Command::new("/usr/bin/systemextensionsctl")
        .arg("list")
        .output()
    else {
        return false;
    };
    listed_active(&String::from_utf8_lossy(&out.stdout), id)
}

fn listed_active(list: &str, id: &str) -> bool {
    let named = format!("\t{id} (");
    list.lines()
        .any(|l| l.contains(&named) && l.contains("[activated enabled]"))
}

/// Whether an earlier version of the extension `id` is still running, replaced but not yet
/// stopped: macOS stops a driver that is in use only at the next restart ("terminating for
/// upgrade via delegate"), and until then the earlier one serves.
pub(crate) fn replaced_until_restart(id: &str) -> bool {
    let Ok(out) = std::process::Command::new("/usr/bin/systemextensionsctl")
        .arg("list")
        .output()
    else {
        return false;
    };
    listed_replaced(&String::from_utf8_lossy(&out.stdout), id)
}

fn listed_replaced(list: &str, id: &str) -> bool {
    let named = format!("\t{id} (");
    list.lines()
        .any(|l| l.contains(&named) && l.contains("[terminating for upgrade"))
}

/// The app bundle this executable is in, for messages.
pub fn app_bundle() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    let app = exe.parent()?.parent()?.parent()?;
    app.extension()
        .is_some_and(|e| e == "app")
        .then(|| app.to_path_buf())
}

/// Where macOS activates system extensions from.
pub const APPLICATIONS: &str = "/Applications";

/// The app bundle `install_app` put in place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    /// The bundle in /Applications.
    pub app: PathBuf,
    /// Whether it was copied there (false: setup already ran from it).
    pub copied: bool,
}

impl Installed {
    /// The CLI inside it, which asks for activation.
    pub fn executable(&self) -> PathBuf {
        self.app.join("Contents/MacOS/agent-hardware")
    }
}

/// Copy the app bundle `from` into `applications` under its own name, replacing an earlier
/// copy. ditto keeps the code signature and extended attributes the copy is checked with; the
/// copy is made beside the old one and swapped in by rename, so the old one stays whole until
/// the new one is.
pub fn install_app(from: &Path, applications: &Path) -> Result<Installed, String> {
    let name = from
        .file_name()
        .ok_or_else(|| format!("{} has no name", from.display()))?
        .to_string_lossy()
        .into_owned();
    let app = applications.join(&name);
    if app.canonicalize().ok().as_deref() == Some(from) {
        return Ok(Installed { app, copied: false });
    }
    let pid = std::process::id();
    let staging = applications.join(format!(".{name}.new-{pid}"));
    let old = applications.join(format!(".{name}.old-{pid}"));
    let _ = std::fs::remove_dir_all(&staging);
    let copied = std::process::Command::new("/usr/bin/ditto")
        .arg(from)
        .arg(&staging)
        .output();
    match copied {
        Ok(o) if o.status.success() => {}
        Ok(o) => {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(format!(
                "copying {} to {}: {}",
                from.display(),
                applications.display(),
                String::from_utf8_lossy(&o.stderr).trim()
            ));
        }
        Err(e) => return Err(format!("running ditto: {e}")),
    }
    let had_one = app.exists();
    if had_one {
        if let Err(e) = std::fs::rename(&app, &old) {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(format!("moving the earlier {} aside: {e}", app.display()));
        }
    }
    if let Err(e) = std::fs::rename(&staging, &app) {
        if had_one {
            let _ = std::fs::rename(&old, &app);
        }
        let _ = std::fs::remove_dir_all(&staging);
        return Err(format!("putting {} in place: {e}", app.display()));
    }
    let _ = std::fs::remove_dir_all(&old);
    Ok(Installed { app, copied: true })
}

/// The app's bundle id, `dev.agent-hardware.cli`, from the extensions this build carries
/// (each is the app's id + `.` + its name).
pub fn app_id() -> Option<String> {
    Extension::ALL.into_iter().find_map(|which| {
        Some(
            embedded(which)?
                .strip_suffix(&format!(".{}", which.name()))?
                .to_string(),
        )
    })
}

/// The app bundle in `applications` that setup installed, of the app `app_id`, and the id of
/// the extension `which` it carries: what teardown deactivates from and removes. That copy can
/// be another build than the one running (a development build's Ethernet driver, torn down
/// from a release, which has none), so it is the copy's extensions that are asked about.
/// Another app of the same name is not ours.
pub fn installed_app(
    applications: &Path,
    name: &str,
    which: Extension,
    app_id: &str,
) -> Option<(Installed, String)> {
    let app = applications.join(name);
    let id = embedded_in(&app.join("Contents/MacOS/agent-hardware"), which)?;
    let ours = id.strip_suffix(&format!(".{}", which.name())) == Some(app_id);
    ours.then_some((Installed { app, copied: false }, id))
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
        let this = Self::alloc().set_ivars(Ivars {
            done: Mutex::new(Some(done)),
            removing,
        });
        // SAFETY: NSObject's init on a freshly allocated object.
        unsafe { msg_send![super(this), init] }
    }

    fn finish(&self, outcome: Outcome) {
        if let Some(done) = self
            .ivars()
            .done
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            let _ = done.send(outcome);
        }
    }
}

/// An NSError's localized description, with its domain and code.
pub(crate) fn describe(error: &AnyObject) -> String {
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
    let (Some(request_class), Some(manager_class)) = (
        AnyClass::get(c"OSSystemExtensionRequest"),
        AnyClass::get(c"OSSystemExtensionManager"),
    ) else {
        return Outcome::Failed("this macOS has no SystemExtensions framework".into());
    };
    let Ok(id) = CString::new(identifier) else {
        return Outcome::Failed("an extension id with a NUL".into());
    };
    let (tx, rx) = mpsc::channel();
    // SAFETY: the documented class methods with an NSString and a serial dispatch queue that
    // lives as long as the process (it is never released: this process ends with the
    // request). The request holds its delegate weakly, so both are kept until it answers.
    unsafe {
        let queue = dispatch_queue_create(c"agent-hardware.sysext".as_ptr(), std::ptr::null());
        let identifier: Retained<AnyObject> =
            msg_send![class!(NSString), stringWithUTF8String: id.as_ptr()];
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
        let outcome = rx.recv_timeout(ANSWER_TIMEOUT).unwrap_or_else(|_| {
            Outcome::Failed(format!(
                "macOS did not answer within {}s",
                ANSWER_TIMEOUT.as_secs()
            ))
        });
        drop(delegate);
        drop(request);
        outcome
    }
}

/// The helper's main: `activate` or `deactivate` the embedded extension `which`, printing the
/// outcome.
pub fn helper_main(action: &str, which: &str) -> i32 {
    let Some(which) = Extension::parse(which) else {
        return 2;
    };
    let outcome = match (action, embedded(which)) {
        (_, None) => Outcome::Failed(format!(
            "this agent-hardware is not in an app bundle that carries the {} extension",
            which.name()
        )),
        ("activate", Some(id)) => request(&id, false),
        ("deactivate", Some(id)) => request(&id, true),
        _ => return 2,
    };
    println!("{}", serde_json::to_string(&outcome).unwrap_or_default());
    match outcome {
        Outcome::Failed(_) => 1,
        Outcome::Activated
        | Outcome::Deactivated
        | Outcome::NeedsApproval
        | Outcome::NeedsReboot => 0,
    }
}

/// Run the helper in the app executable `exe` as `user` (the one who ran sudo), and read its
/// outcome.
pub fn run_as(exe: &Path, user: &str, action: &str, which: Extension) -> Outcome {
    let out = std::process::Command::new("/usr/bin/sudo")
        .args(["-u", user, "--"])
        .arg(exe)
        .args([HELPER_ARG, action, which.name()])
        .output();
    match out {
        Ok(o) => serde_json::from_slice(String::from_utf8_lossy(&o.stdout).trim().as_bytes())
            .unwrap_or_else(|_| {
                Outcome::Failed(format!(
                    "the activation helper said nothing ({})",
                    String::from_utf8_lossy(&o.stderr).trim()
                ))
            }),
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
        assert_eq!(
            embedded_in(&app.join("MacOS/agent-hardware"), Extension::Camera),
            None
        );
        std::fs::create_dir_all(
            app.join("Library/SystemExtensions/dev.example.cli.camera.systemextension"),
        )
        .unwrap();
        assert_eq!(
            embedded_in(&app.join("MacOS/agent-hardware"), Extension::Camera).as_deref(),
            Some("dev.example.cli.camera")
        );
        assert_eq!(
            embedded_in(&app.join("MacOS/agent-hardware"), Extension::Tunnel),
            None,
            "an app built without the network extension"
        );
        std::fs::create_dir_all(
            app.join("Library/SystemExtensions/dev.example.cli.tunnel.systemextension"),
        )
        .unwrap();
        assert_eq!(
            embedded_in(&app.join("MacOS/agent-hardware"), Extension::Tunnel).as_deref(),
            Some("dev.example.cli.tunnel")
        );
        assert_eq!(
            embedded_in(&app.join("MacOS/agent-hardware"), Extension::Camera).as_deref(),
            Some("dev.example.cli.camera")
        );
        assert_eq!(
            embedded_in(&app.join("MacOS/agent-hardware"), Extension::Ethernet),
            None
        );
        std::fs::create_dir_all(app.join("Library/SystemExtensions/dev.example.cli.ethernet.dext"))
            .unwrap();
        assert_eq!(
            embedded_in(&app.join("MacOS/agent-hardware"), Extension::Ethernet).as_deref(),
            Some("dev.example.cli.ethernet"),
            "a driver's bundle is a .dext"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_extension_is_active_only_when_listed_so() {
        let list = "3 extension(s)\n--- com.apple.system_extension.network_extension\nenabled\tactive\tteamID\tbundleID (version)\tname\t[state]\n\
            *\t*\tST4R95KA9H\tdev.agent-hardware.cli.tunnel (0.4.2/20261213120000)\tagent-hardware Network\t[activated enabled]\n\
            \t\tST4R95KA9H\tdev.other.tunnel (1.0/1)\tOther\t[activated waiting for user]\n\
            --- com.apple.system_extension.driver_extension\nenabled\tactive\tteamID\tbundleID (version)\tname\t[state]\n\
            *\t*\tST4R95KA9H\tdev.agent-hardware.cli.ethernet (0.4.2/20261214010000)\tagent-hardware Ethernet\t[activated enabled]\n";
        assert!(listed_active(list, "dev.agent-hardware.cli.tunnel"));
        assert!(listed_active(list, "dev.agent-hardware.cli.ethernet"));
        assert!(
            !listed_active(list, "dev.other.tunnel"),
            "waiting for the user's approval"
        );
        assert!(
            !listed_active(list, "dev.agent-hardware.cli"),
            "a prefix of an id is not the id"
        );
        assert!(!listed_replaced(list, "dev.agent-hardware.cli.ethernet"));
        let upgrading = format!("{list}\t\tST4R95KA9H\tdev.agent-hardware.cli.ethernet (0.4.2/2612.14.1d212)\tagent-hardware Ethernet\t[terminating for upgrade via delegate]\n");
        assert!(
            listed_replaced(&upgrading, "dev.agent-hardware.cli.ethernet"),
            "the earlier build runs until a restart"
        );
        assert!(
            listed_active(&upgrading, "dev.agent-hardware.cli.ethernet"),
            "and the new one is active beside it"
        );
    }

    #[test]
    fn the_app_is_copied_into_place_and_replaces_an_earlier_copy() {
        let dir = std::env::temp_dir().join(format!("ah-install-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let build = dir.join("build/AgentHardware.app/Contents");
        let ext = "Library/SystemExtensions/dev.example.cli.camera.systemextension";
        std::fs::create_dir_all(build.join("MacOS")).unwrap();
        std::fs::create_dir_all(build.join(ext)).unwrap();
        std::fs::write(build.join("MacOS/agent-hardware"), "new").unwrap();
        let applications = dir.join("Applications");
        std::fs::create_dir_all(applications.join("AgentHardware.app/Contents/MacOS")).unwrap();
        std::fs::write(
            applications.join("AgentHardware.app/Contents/MacOS/stale"),
            "old",
        )
        .unwrap();

        let from = dir.join("build/AgentHardware.app").canonicalize().unwrap();
        let installed = install_app(&from, &applications).unwrap();
        assert!(installed.copied);
        assert_eq!(
            std::fs::read_to_string(installed.executable()).unwrap(),
            "new"
        );
        assert!(
            !installed.app.join("Contents/MacOS/stale").exists(),
            "the earlier copy is replaced, not merged into"
        );
        let left: Vec<_> = std::fs::read_dir(&applications)
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(
            left,
            ["AgentHardware.app"],
            "no staging or old copy is left behind"
        );

        // Run from the copy, it is not copied onto itself.
        let again = install_app(&installed.app.canonicalize().unwrap(), &applications).unwrap();
        assert!(!again.copied);
        let (copy, id) = installed_app(
            &applications,
            "AgentHardware.app",
            Extension::Camera,
            "dev.example.cli",
        )
        .unwrap();
        assert_eq!(
            (copy.app, id.as_str()),
            (
                applications.join("AgentHardware.app"),
                "dev.example.cli.camera"
            )
        );
        assert!(
            installed_app(
                &applications,
                "AgentHardware.app",
                Extension::Camera,
                "dev.other"
            )
            .is_none(),
            "another app of that name"
        );
        assert!(
            installed_app(
                &applications,
                "AgentHardware.app",
                Extension::Tunnel,
                "dev.example.cli"
            )
            .is_none(),
            "an extension the copy lacks"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn outcomes_cross_as_json() {
        for o in [
            Outcome::Activated,
            Outcome::NeedsApproval,
            Outcome::Failed("no".into()),
        ] {
            assert_eq!(
                serde_json::from_str::<Outcome>(&serde_json::to_string(&o).unwrap()).unwrap(),
                o
            );
        }
    }
}
