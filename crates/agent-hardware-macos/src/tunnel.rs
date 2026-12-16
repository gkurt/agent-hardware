//! `--via tunnel`: a network adapter as a packet tunnel of agent-hardware's network extension
//! (drivers/macos-network), a NetworkExtension system extension. macOS has no USB/IP client,
//! so the USB adapter the other OSes get cannot be plugged in; a packet tunnel is how a process
//! gets an interface (`utunN`) whose packets it sees, and whose addresses, routes and DNS it
//! sets.
//!
//! The far side is core's [`Lan`], as on every backend, in its IP mode: the tunnel carries IP
//! packets with no Ethernet, so there is no DHCP, ARP or router advertisement, and the
//! tunnel's settings ([`Lan::tunnel_settings`]) give the host its addresses, routes and DNS in
//! their place, per `--route`.
//!
//! The daemon starts the tunnel through `NETunnelProviderManager`, with its settings, a
//! loopback port the daemon listens on and a token as the start's options. The extension
//! connects to the port, sends `AHT1` and the token, and then packets cross the connection
//! both ways, each as its length (u16, big-endian) and its bytes (in step with
//! AgentHardwareTunnel.m). When the connection ends, for whatever reason the daemon went, the
//! extension cancels the tunnel: the interface lives as long as the daemon (principle 7).
//!
//! What it is, honestly:
//! - macOS shows a VPN ("agent-hardware network" in System Settings > VPN), not an Ethernet
//!   adapter, and runs no captive-portal check on it.
//! - `down` stops the tunnel, which apps see as the VPN going away, and `up` starts it again.
//! - The tunnel's configuration is one per app, so one tunnel runs at a time, on this Mac.
//! - The first plug asks the user to allow adding the VPN configuration; macOS remembers it.
//!
//! The extension is activated as the camera extension is ([`crate::sysext`], from `setup`),
//! and only for an app signed with provisioning profiles that grant Network Extensions.

use crate::sysext::{self, Extension};
use agent_hardware_core::{
    Backend, BackendStatus, Capture, Device, DeviceKind, Error, ErrorCode, InputEvent, Lan,
    NetEvent, NetworkPort, PlugSpec, Result, State, Uplink, Via,
};
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2::{class, msg_send, sel};
use serde_json::{json, Value};
use std::ffi::{c_void, CStr, CString};
use std::io::{Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// What the extension sends first, then the token (kHello in AgentHardwareTunnel.m).
const HELLO: &[u8; 4] = b"AHT1";
/// The token's length: 32 hex digits, 128 random bits.
const TOKEN_LEN: usize = 32;
/// How long a connection has to send its hello.
const HELLO_WAIT: Duration = Duration::from_secs(5);
/// How long a write to the extension may block before its connection is taken as gone.
const WRITE_WAIT: Duration = Duration::from_secs(2);
/// How long loading the preferences may take.
const LOAD_WAIT: Duration = Duration::from_secs(15);
/// How long saving the configuration may take: the first save asks the user.
const SAVE_WAIT: Duration = Duration::from_secs(120);
/// How long the tunnel may take to come up: the first start launches the extension.
const CONNECT_WAIT: Duration = Duration::from_secs(30);
/// How long after a start a tunnel never seen connecting is asked why it is down: a start
/// macOS refuses outright goes to connecting and back within milliseconds, between two looks.
const REFUSED_AFTER: Duration = Duration::from_secs(2);
/// How long unplug waits for the tunnel to go, so its routes are gone when it returns, and
/// plug for one that is going.
const DISCONNECT_WAIT: Duration = Duration::from_secs(5);
/// How the configuration is named in System Settings > VPN.
const DESCRIPTION: &str = "agent-hardware network";

const NOT_BUILT: &str = "this agent-hardware is not in an AgentHardware.app that carries the network extension: a packet tunnel is a \
     NetworkExtension system extension, which macOS runs only for an app signed with provisioning profiles that grant Network Extensions";
const UNSIGNED: &str = "this AgentHardware.app carries the network extension without its entitlements (it was built without \
     --tunnel-profile): macOS activates the extension only when its provisioning profile signs it";
const FIX_BUILD: &str = "build AgentHardware.app with packaging/macos/build-app.sh: --identity, --profile (the app's, granting System \
     Extensions and Network Extensions) and --tunnel-profile (the extension's, for the app's id + \".tunnel\"); then run its \
     `sudo AgentHardware.app/Contents/MacOS/agent-hardware setup`";
const NOT_ACTIVE: &str = "agent-hardware's network extension is not active: macOS activates it from `setup`, and the user allows it once";
const FIX_ACTIVATE: &str = "run `sudo /Applications/AgentHardware.app/Contents/MacOS/agent-hardware setup`, and allow the extension in System \
     Settings > General > Login Items & Extensions > Network Extensions";
/// `NEVPNConnectionErrorDomain` and its `NEVPNConnectionErrorPluginDisabled` ("The VPN app used
/// by the VPN configuration is not installed"), which is also what a start gets when the
/// configuration was saved by an app of another signature.
const CONNECTION_ERROR_DOMAIN: &str = "NEVPNConnectionErrorDomain";
const PLUGIN_DISABLED: isize = 14;

#[link(name = "NetworkExtension", kind = "framework")]
extern "C" {
    /// Referenced so the framework, whose classes are found by name, is linked.
    static NEVPNStatusDidChangeNotification: *const AnyObject;
}

// MARK: - The extension's state

/// Whether the network extension this app carries is active, for `requirements()`.
pub(crate) fn available() -> bool {
    sysext::embedded(Extension::Tunnel).is_some_and(|id| sysext::active(&id))
}

// MARK: - NetworkExtension

/// An Objective-C object handed between threads. NetworkExtension's managers and sessions
/// take calls from any thread; every call here is made on the main thread anyway
/// ([`crate::sys::on_main`]), where their completion handlers run too.
struct Obj(Retained<AnyObject>);

// SAFETY: see above; the object is only messaged, never mutated through Rust.
unsafe impl Send for Obj {}
unsafe impl Sync for Obj {}

fn ns_string(s: &str) -> Retained<AnyObject> {
    let c = CString::new(s.replace('\0', "")).unwrap_or_default();
    // SAFETY: a NUL-terminated UTF-8 string; NSString copies it.
    unsafe { msg_send![class!(NSString), stringWithUTF8String: c.as_ptr()] }
}

fn rust_string(s: &AnyObject) -> String {
    // SAFETY: an NSString's UTF8String, copied out while it lives.
    unsafe {
        let p: *const libc::c_char = msg_send![s, UTF8String];
        if p.is_null() {
            String::new()
        } else {
            CStr::from_ptr(p).to_string_lossy().into_owned()
        }
    }
}

/// Retain what a completion handler was given, which may be nil.
fn take(p: *mut AnyObject) -> Option<Obj> {
    // SAFETY: an object (or nil) a framework handed us; retaining keeps it past the handler.
    unsafe { Retained::retain(p) }.map(Obj)
}

/// Wait for a completion handler's answer.
fn wait<T>(rx: &mpsc::Receiver<T>, timeout: Duration, what: &str) -> Result<T> {
    rx.recv_timeout(timeout).map_err(|_| {
        Error::new(
            ErrorCode::BackendUnavailable,
            format!("macOS did not answer {what} within {}s", timeout.as_secs()),
        )
    })
}

/// `NEVPNStatus`.
fn status_name(status: isize) -> &'static str {
    match status {
        1 => "disconnected",
        2 => "connecting",
        3 => "connected",
        4 => "reasserting",
        5 => "disconnecting",
        _ => "invalid",
    }
}
const CONNECTED: isize = 3;
const DISCONNECTING: isize = 5;
const DISCONNECTED: isize = 1;
const INVALID: isize = 0;

/// The app's tunnel configuration, a `NETunnelProviderManager` for the network extension.
struct Manager(Obj);

impl Manager {
    /// The saved configuration for the extension `id`, made and saved if there is none, and
    /// enabled. Saving it the first time asks the user to allow it.
    fn load_or_create(id: &str) -> Result<Manager> {
        // SAFETY: the framework's constant, read once so it is linked.
        let _ = unsafe { NEVPNStatusDidChangeNotification };
        let Some(class) = AnyClass::get(c"NETunnelProviderManager") else {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "this macOS has no NetworkExtension framework",
            ));
        };
        let (tx, rx) = mpsc::channel();
        let done = RcBlock::new(move |managers: *mut AnyObject, error: *mut AnyObject| {
            let _ = tx.send((take(managers), take(error)));
        });
        // SAFETY: the documented class method, with a block of its signature.
        crate::sys::on_main(|| unsafe {
            let _: () = msg_send![class, loadAllFromPreferencesWithCompletionHandler: &*done];
        });
        let (managers, error) = wait(&rx, LOAD_WAIT, "loading the VPN configurations")?;
        if let Some(e) = error {
            return Err(refused("loading agent-hardware's VPN configuration", &e));
        }
        let Some(existing) = managers.and_then(|list| crate::sys::on_main(|| find(&list, id)))
        else {
            return Manager::create(id);
        };
        let manager = Manager(Obj(existing));
        // SAFETY: NEVPNManager's enabled property.
        let enabled: bool = crate::sys::on_main(|| unsafe { msg_send![&*manager.0 .0, isEnabled] });
        if !enabled {
            manager.enable()?;
        }
        Ok(manager)
    }

    /// A new configuration for the extension `id`, enabled and saved, which asks the user to
    /// allow it.
    fn create(id: &str) -> Result<Manager> {
        let manager = Manager(Obj(crate::sys::on_main(|| create(id))));
        manager.enable()?;
        Ok(manager)
    }

    fn enable(&self) -> Result<()> {
        // SAFETY: NEVPNManager's enabled property.
        crate::sys::on_main(|| unsafe {
            let _: () = msg_send![&*self.0 .0, setEnabled: true];
        });
        self.save()
    }

    /// Remove the configuration from the preferences, and so from System Settings > VPN.
    fn remove(&self) -> Result<()> {
        let (tx, rx) = mpsc::channel();
        let removed = RcBlock::new(move |error: *mut AnyObject| {
            let _ = tx.send(take(error));
        });
        // SAFETY: the documented method, with a block of its signature.
        crate::sys::on_main(|| unsafe {
            let _: () =
                msg_send![&*self.0 .0, removeFromPreferencesWithCompletionHandler: &*removed];
        });
        match wait(
            &rx,
            SAVE_WAIT,
            "removing agent-hardware's VPN configuration",
        )? {
            Some(e) => Err(
                refused("removing agent-hardware's VPN configuration", &e).with_fix(format!(
                    "remove \"{DESCRIPTION}\" in System Settings > VPN, then plug again"
                )),
            ),
            None => Ok(()),
        }
    }

    /// Save the configuration, then read it back: a session started from a configuration
    /// just saved, and not loaded again, is refused as stale.
    fn save(&self) -> Result<()> {
        let (tx, rx) = mpsc::channel();
        let saved = RcBlock::new(move |error: *mut AnyObject| {
            let _ = tx.send(take(error));
        });
        // SAFETY: the documented method, with a block of its signature.
        crate::sys::on_main(|| unsafe {
            let _: () = msg_send![&*self.0 .0, saveToPreferencesWithCompletionHandler: &*saved];
        });
        if let Some(e) = wait(
            &rx,
            SAVE_WAIT,
            "adding agent-hardware's VPN configuration (the user allows it once)",
        )? {
            return Err(refused(
                "adding agent-hardware's VPN configuration (the user allows it once)",
                &e,
            )
            .with_fix(
                "plug again, and allow \"AgentHardware\" to add VPN configurations when macOS asks",
            ));
        }
        let (tx, rx) = mpsc::channel();
        let loaded = RcBlock::new(move |error: *mut AnyObject| {
            let _ = tx.send(take(error));
        });
        // SAFETY: as above.
        crate::sys::on_main(|| unsafe {
            let _: () = msg_send![&*self.0 .0, loadFromPreferencesWithCompletionHandler: &*loaded];
        });
        match wait(&rx, LOAD_WAIT, "loading agent-hardware's VPN configuration")? {
            Some(e) => Err(refused("loading agent-hardware's VPN configuration", &e)),
            None => Ok(()),
        }
    }

    fn connection(&self) -> Obj {
        // SAFETY: NEVPNManager's connection, never nil for a manager.
        Obj(crate::sys::on_main(|| unsafe {
            msg_send![&*self.0 .0, connection]
        }))
    }

    /// The connection's `NEVPNStatus`.
    fn status(&self) -> isize {
        let connection = self.connection();
        // SAFETY: NEVPNConnection's status.
        crate::sys::on_main(|| unsafe { msg_send![&*connection.0, status] })
    }

    /// Start the tunnel with `config` (JSON) as its one option, which the extension reads.
    fn start(&self, config: &str) -> Result<()> {
        let connection = self.connection();
        let started = crate::sys::on_main(|| unsafe {
            let value = ns_string(config);
            let key = ns_string("config");
            let options: Retained<AnyObject> =
                msg_send![class!(NSDictionary), dictionaryWithObject: &*value, forKey: &*key];
            let mut error: *mut AnyObject = std::ptr::null_mut();
            // SAFETY: the documented method; `error` is set only when it returns NO.
            let ok: bool = msg_send![&*connection.0, startVPNTunnelWithOptions: &*options, andReturnError: &mut error];
            if ok {
                Ok(())
            } else {
                Err(take(error)
                    .map(|e| sysext::describe(&e.0))
                    .unwrap_or_else(|| "no reason given".into()))
            }
        });
        started.map_err(|why| {
            Error::new(
                ErrorCode::BackendUnavailable,
                format!("macOS would not start agent-hardware's tunnel: {why}"),
            )
        })
    }

    fn stop(&self) {
        let connection = self.connection();
        // SAFETY: NEVPNConnection's stopVPNTunnel.
        crate::sys::on_main(|| unsafe {
            let _: () = msg_send![&*connection.0, stopVPNTunnel];
        });
    }

    /// Why the tunnel last stopped, where macOS says (macOS 13 and later): the extension's own
    /// error, when it refused to start.
    fn last_error(&self) -> Option<Obj> {
        let connection = self.connection();
        // SAFETY: NSObject's respondsToSelector.
        let has: bool = crate::sys::on_main(|| unsafe {
            msg_send![&*connection.0, respondsToSelector: sel!(fetchLastDisconnectErrorWithCompletionHandler:)]
        });
        if !has {
            return None;
        }
        let (tx, rx) = mpsc::channel();
        let fetched = RcBlock::new(move |error: *mut AnyObject| {
            let _ = tx.send(take(error));
        });
        // SAFETY: the documented method, with a block of its signature.
        crate::sys::on_main(|| unsafe {
            let _: () =
                msg_send![&*connection.0, fetchLastDisconnectErrorWithCompletionHandler: &*fetched];
        });
        rx.recv_timeout(Duration::from_secs(2)).ok().flatten()
    }
}

/// The manager in `list` (an NSArray) whose provider is the extension `id`.
fn find(list: &Obj, id: &str) -> Option<Retained<AnyObject>> {
    // SAFETY: NSArray's count and objectAtIndex:, and NETunnelProviderManager's
    // protocolConfiguration, an NETunnelProviderProtocol, and its providerBundleIdentifier.
    unsafe {
        let count: usize = msg_send![&*list.0, count];
        (0..count).find_map(|i| {
            let manager: Retained<AnyObject> = msg_send![&*list.0, objectAtIndex: i];
            let protocol: Option<Retained<AnyObject>> = msg_send![&*manager, protocolConfiguration];
            let provider: Option<Retained<AnyObject>> =
                protocol.and_then(|p| msg_send![&*p, providerBundleIdentifier]);
            provider
                .is_some_and(|p| rust_string(&p) == id)
                .then_some(manager)
        })
    }
}

/// A configuration for the extension `id`, not yet saved.
fn create(id: &str) -> Retained<AnyObject> {
    // SAFETY: the documented classes and properties; `new` returns them retained.
    unsafe {
        let protocol: Retained<AnyObject> = msg_send![class!(NETunnelProviderProtocol), new];
        let _: () = msg_send![&*protocol, setProviderBundleIdentifier: &*ns_string(id)];
        // The tunnel's far end is the daemon, on this Mac.
        let _: () = msg_send![&*protocol, setServerAddress: &*ns_string("127.0.0.1")];
        let manager: Retained<AnyObject> = msg_send![class!(NETunnelProviderManager), new];
        let _: () = msg_send![&*manager, setProtocolConfiguration: &*protocol];
        let _: () = msg_send![&*manager, setLocalizedDescription: &*ns_string(DESCRIPTION)];
        manager
    }
}

fn refused(what: &str, error: &Obj) -> Error {
    Error::new(
        ErrorCode::BackendUnavailable,
        format!("{what}: {}", sysext::describe(&error.0)),
    )
}

// MARK: - The daemon's end of the tunnel

/// What the threads share: the far side, and the connection to the extension.
struct Shared {
    lan: Mutex<Lan>,
    start: Instant,
    /// The extension's connection, while the tunnel runs.
    link: Mutex<Option<TcpStream>>,
    stop: AtomicBool,
    /// Times the extension connected with the token, and connections without it.
    connections: AtomicU64,
    refused: AtomicU64,
    /// Packets for the host lost while no tunnel ran.
    discarded: AtomicU64,
}

impl Shared {
    fn lan(&self) -> MutexGuard<'_, Lan> {
        self.lan.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn link(&self) -> MutexGuard<'_, Option<TcpStream>> {
        self.link.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn now(&self) -> u64 {
        self.start.elapsed().as_micros() as u64
    }
}

/// Take the extension's connections: each sends the hello and the token, and then its packets.
/// A newer one replaces the one before (the tunnel started again).
fn accept(listener: TcpListener, shared: Arc<Shared>, token: String) {
    for stream in listener.incoming() {
        if shared.stop.load(Ordering::Acquire) {
            return;
        }
        let Ok(mut stream) = stream else { continue };
        let mut hello = [0u8; HELLO.len() + TOKEN_LEN];
        let _ = stream.set_read_timeout(Some(HELLO_WAIT));
        if stream.read_exact(&mut hello).is_err()
            || &hello[..HELLO.len()] != HELLO
            || hello[HELLO.len()..] != *token.as_bytes()
        {
            shared.refused.fetch_add(1, Ordering::Relaxed);
            let _ = stream.shutdown(Shutdown::Both);
            continue;
        }
        let _ = stream.set_read_timeout(None);
        let _ = stream.set_write_timeout(Some(WRITE_WAIT));
        let _ = stream.set_nodelay(true);
        let (Ok(reader), Ok(peer)) = (stream.try_clone(), stream.peer_addr()) else {
            continue;
        };
        if let Some(old) = shared.link().replace(stream) {
            let _ = old.shutdown(Shutdown::Both);
        }
        shared.connections.fetch_add(1, Ordering::Relaxed);
        let shared = shared.clone();
        let _ = std::thread::Builder::new()
            .name("tunnel in".into())
            .spawn(move || read(reader, peer, &shared));
    }
}

/// The host's packets, from the extension, to the far side, until the connection ends.
fn read(mut stream: TcpStream, peer: SocketAddr, shared: &Shared) {
    let mut buf = vec![0u8; u16::MAX as usize];
    loop {
        let mut len = [0u8; 2];
        if stream.read_exact(&mut len).is_err() {
            break;
        }
        let n = u16::from_be_bytes(len) as usize;
        if n == 0 || stream.read_exact(&mut buf[..n]).is_err() {
            break;
        }
        let now = shared.now();
        shared.lan().from_host_packet(now, &buf[..n]);
    }
    let mut link = shared.link();
    if link
        .as_ref()
        .is_some_and(|l| l.peer_addr().ok() == Some(peer))
    {
        *link = None;
    }
}

/// Drive the far side every millisecond, as the USB adapter's tick does, and send what is due
/// for the host to the extension.
fn tick(shared: &Shared) {
    while !shared.stop.load(Ordering::Acquire) {
        std::thread::sleep(Duration::from_millis(1));
        let now = shared.now();
        let packets = shared.lan().poll_packets(now);
        if packets.is_empty() {
            continue;
        }
        let mut out = Vec::with_capacity(packets.iter().map(|p| p.len() + 2).sum());
        for p in packets.iter().filter(|p| p.len() <= u16::MAX as usize) {
            out.extend_from_slice(&(p.len() as u16).to_be_bytes());
            out.extend_from_slice(p);
        }
        let mut link = shared.link();
        let Some(stream) = link.as_mut() else {
            shared
                .discarded
                .fetch_add(packets.len() as u64, Ordering::Relaxed);
            continue;
        };
        if stream.write_all(&out).is_err() {
            // A write cut short leaves the stream mid-packet: the connection is done.
            let _ = stream.shutdown(Shutdown::Both);
            *link = None;
            shared
                .discarded
                .fetch_add(packets.len() as u64, Ordering::Relaxed);
        }
    }
}

/// 128 random bits, as hex.
fn token() -> String {
    let mut bytes = [0u8; TOKEN_LEN / 2];
    // SAFETY: fills the buffer, for its length.
    unsafe { libc::arc4random_buf(bytes.as_mut_ptr().cast::<c_void>(), bytes.len()) };
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The interface that has `address`: the tunnel's `utunN`.
fn interface_with(address: IpAddr) -> Option<String> {
    let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs fills `list`, which is walked and freed below.
    if unsafe { libc::getifaddrs(&mut list) } != 0 {
        return None;
    }
    let mut found = None;
    let mut at = list;
    // SAFETY: a list getifaddrs made: each entry's name and address live until freeifaddrs.
    unsafe {
        while !at.is_null() && found.is_none() {
            let entry = &*at;
            at = entry.ifa_next;
            if entry.ifa_addr.is_null() {
                continue;
            }
            let ip = match (*entry.ifa_addr).sa_family as i32 {
                libc::AF_INET => IpAddr::from(
                    u32::from_be(
                        (*entry.ifa_addr.cast::<libc::sockaddr_in>())
                            .sin_addr
                            .s_addr,
                    )
                    .to_be_bytes(),
                ),
                libc::AF_INET6 => IpAddr::from(
                    (*entry.ifa_addr.cast::<libc::sockaddr_in6>())
                        .sin6_addr
                        .s6_addr,
                ),
                _ => continue,
            };
            if ip == address {
                found = Some(
                    CStr::from_ptr(entry.ifa_name)
                        .to_string_lossy()
                        .into_owned(),
                );
            }
        }
        libc::freeifaddrs(list);
    }
    found
}

pub struct TunnelBackend;

impl Backend for TunnelBackend {
    fn via(&self) -> Via {
        Via::Tunnel
    }

    fn kinds(&self) -> &'static [DeviceKind] {
        &[DeviceKind::Network]
    }

    fn status(&self) -> BackendStatus {
        let (available, reason, fix) = match sysext::embedded(Extension::Tunnel) {
            None => (false, Some(NOT_BUILT), Some(FIX_BUILD)),
            Some(_) if !sysext::provisioned(Extension::Tunnel) => {
                (false, Some(UNSIGNED), Some(FIX_BUILD))
            }
            Some(id) if !sysext::active(&id) => (false, Some(NOT_ACTIVE), Some(FIX_ACTIVATE)),
            Some(_) => (true, None, None),
        };
        BackendStatus {
            via: Via::Tunnel,
            available,
            kinds: self.kinds().to_vec(),
            reason: reason.map(String::from),
            fix: fix.map(String::from),
        }
    }

    fn caveat(&self, _kind: DeviceKind) -> Option<String> {
        Some(
            "macOS shows this adapter as a VPN (a utun interface, \"agent-hardware network\" in System Settings > VPN), not Ethernet: \
             it runs no captive-portal check on it, `down` disconnects the VPN rather than pulling a cable, and the tunnel's settings \
             give its addresses, routes and DNS in place of DHCP and router advertisements"
                .into(),
        )
    }

    fn plug(&self, spec: &PlugSpec) -> Result<Box<dyn Device>> {
        let Some(id) = sysext::embedded(Extension::Tunnel) else {
            return Err(Error::new(ErrorCode::BackendUnavailable, NOT_BUILT).with_fix(FIX_BUILD));
        };
        if spec.network.metered {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "--metered: a packet tunnel's settings have no way to say a network is metered",
            ));
        }
        if spec.network.mac.is_some() {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "--mac: a packet tunnel carries IP packets, with no Ethernet and so no MAC address",
            ));
        }
        let manager = Manager::load_or_create(&id)?;
        // A tunnel still disconnecting is one going away, most often that of a daemon that has
        // just stopped (its extension cancels the tunnel when the connection ends): wait for
        // it, as unplug does, rather than refuse a plug that would work a moment later.
        let deadline = Instant::now() + DISCONNECT_WAIT;
        let mut status = manager.status();
        while status == DISCONNECTING && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
            status = manager.status();
        }
        if status != DISCONNECTED && status != INVALID {
            return Err(Error::new(
                ErrorCode::BackendUnavailable,
                format!("agent-hardware's tunnel is already {} (a network adapter plugged by this session or another): macOS runs one at a time", status_name(status)),
            )
            .with_fix("unplug that adapter first (`list` shows this session's devices), or disconnect \"agent-hardware network\" in System Settings > VPN"));
        }
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .map_err(|e| Error::from_io("listening on a loopback port for the tunnel", &e))?;
        let port = listener
            .local_addr()
            .map_err(|e| Error::from_io("reading the tunnel's port", &e))?
            .port();
        let token = token();
        let shared = Arc::new(Shared {
            lan: Mutex::new(Lan::new(&spec.network, &spec.serial)),
            start: Instant::now(),
            link: Mutex::new(None),
            stop: AtomicBool::new(false),
            connections: AtomicU64::new(0),
            refused: AtomicU64::new(0),
            discarded: AtomicU64::new(0),
        });
        {
            let (shared, token) = (shared.clone(), token.clone());
            std::thread::Builder::new()
                .name(format!("tunnel {}", spec.id))
                .spawn(move || accept(listener, shared, token))
                .map_err(|e| Error::from_io("starting the tunnel's thread", &e))?;
        }
        {
            let shared = shared.clone();
            std::thread::Builder::new()
                .name(format!("tunnel {} tick", spec.id))
                .spawn(move || tick(&shared))
                .map_err(|e| Error::from_io("starting the tunnel's thread", &e))?;
        }
        let mut device = TunnelDevice {
            shared,
            manager,
            extension: id,
            port,
            token,
            up: AtomicBool::new(true),
            stopped: AtomicBool::new(false),
        };
        // Dropped on failure, which stops the threads and the tunnel.
        if device.try_start()? == Start::Stale {
            // macOS ties a VPN configuration to the signature of the app that saved it, and
            // refuses a start of it by any other: a development build's, left when a release
            // is installed, and the other way round. Replace it with this app's, which the
            // user allows once, as the first.
            device.manager.remove()?;
            device.manager = Manager::create(&device.extension)?;
            device.start()?;
        }
        Ok(Box::new(device))
    }
}

/// How a start ended, where it did not fail.
#[derive(PartialEq)]
enum Start {
    /// The tunnel runs and the extension has connected.
    Up,
    /// macOS refused the configuration, saved by an app of another signature.
    Stale,
}

/// Whether `error` is `NEVPNConnectionErrorPluginDisabled`.
fn plugin_disabled(error: &Obj) -> bool {
    // SAFETY: NSError's domain (an NSString, never nil) and code.
    crate::sys::on_main(|| unsafe {
        let domain: Retained<AnyObject> = msg_send![&*error.0, domain];
        let code: isize = msg_send![&*error.0, code];
        code == PLUGIN_DISABLED && rust_string(&domain) == CONNECTION_ERROR_DOMAIN
    })
}

pub struct TunnelDevice {
    shared: Arc<Shared>,
    manager: Manager,
    extension: String,
    port: u16,
    token: String,
    /// The tunnel is to run: false while the agent has the link `down`.
    up: AtomicBool,
    stopped: AtomicBool,
}

impl TunnelDevice {
    /// What the extension is started with: the port, the token, and the tunnel's settings.
    fn config(&self) -> String {
        json!({ "port": self.port, "token": self.token, "settings": self.shared.lan().tunnel_settings() }).to_string()
    }

    /// Start the tunnel, and wait until it runs and the extension has connected.
    fn start(&self) -> Result<()> {
        match self.try_start()? {
            Start::Up => Ok(()),
            Start::Stale => Err(Error::new(ErrorCode::BackendUnavailable, format!("macOS refused \"{DESCRIPTION}\": it was saved by another build of AgentHardware.app"))
                .with_fix("unplug the adapter and plug it again, which replaces the configuration")),
        }
    }

    /// Start the tunnel as [`start`](Self::start) does, but report a configuration saved by
    /// another build rather than fail.
    fn try_start(&self) -> Result<Start> {
        let before = self.shared.connections.load(Ordering::Relaxed);
        self.manager.start(&self.config())?;
        let started = Instant::now();
        let deadline = started + CONNECT_WAIT;
        let mut seen_connecting = false;
        let mut asked = false;
        loop {
            let status = self.manager.status();
            let connected = self.shared.connections.load(Ordering::Relaxed) > before
                && self.shared.link().is_some();
            if status == CONNECTED && connected {
                return Ok(Start::Up);
            }
            seen_connecting |= status != DISCONNECTED && status != INVALID;
            // It went down again after trying: the extension refused, or macOS stopped it.
            if seen_connecting && (status == DISCONNECTED || status == INVALID) {
                let error = self.manager.last_error();
                if error.as_ref().is_some_and(plugin_disabled) {
                    return Ok(Start::Stale);
                }
                let why = error
                    .map(|e| sysext::describe(&e.0))
                    .unwrap_or_else(|| "macOS gave no reason".into());
                return Err(Error::new(
                    ErrorCode::BackendUnavailable,
                    format!("agent-hardware's tunnel stopped as it started: {why}"),
                )
                .with_fix(FIX_ACTIVATE));
            }
            // Down all along: refused before it was seen going, if its last error says so. The
            // error may be an earlier start's, but a configuration refused stays refused.
            if !seen_connecting && !asked && started.elapsed() >= REFUSED_AFTER {
                asked = true;
                if self
                    .manager
                    .last_error()
                    .as_ref()
                    .is_some_and(plugin_disabled)
                {
                    return Ok(Start::Stale);
                }
            }
            if Instant::now() >= deadline {
                self.manager.stop();
                return Err(Error::new(
                    ErrorCode::BackendUnavailable,
                    format!(
                        "agent-hardware's tunnel did not come up within {}s (it is {})",
                        CONNECT_WAIT.as_secs(),
                        status_name(status)
                    ),
                )
                .with_fix(FIX_ACTIVATE));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Stop the tunnel and the threads, once; wait a moment for macOS to take the tunnel down.
    fn shut(&self) {
        if self.stopped.swap(true, Ordering::AcqRel) {
            return;
        }
        self.shared.stop.store(true, Ordering::Release);
        self.manager.stop();
        if let Some(link) = self.shared.link().take() {
            let _ = link.shutdown(Shutdown::Both);
        }
        // Wake the accept loop to see `stop`.
        let _ = TcpStream::connect_timeout(
            &SocketAddr::from(([127, 0, 0, 1], self.port)),
            Duration::from_millis(200),
        );
        self.wait_down();
    }

    /// Wait a moment for macOS to take the tunnel down and the extension's connection to end,
    /// so the envelope that follows shows it gone rather than going.
    fn wait_down(&self) {
        let deadline = Instant::now() + DISCONNECT_WAIT;
        while Instant::now() < deadline {
            let status = self.manager.status();
            if (status == DISCONNECTED || status == INVALID) && self.shared.link().is_none() {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn interface(&self) -> Option<String> {
        let settings = self.shared.lan().tunnel_settings();
        let address = settings
            .ipv4
            .map(|v| IpAddr::V4(v.address))
            .or(settings.ipv6.map(|v| IpAddr::V6(v.address)))?;
        interface_with(address)
    }
}

impl Device for TunnelDevice {
    fn send(&self, _event: &InputEvent, _state: &State) -> Result<()> {
        Err(Error::new(
            ErrorCode::WrongKind,
            "a network adapter takes no input events",
        ))
    }

    fn details(&self) -> Value {
        json!({
            "interface": self.interface(),
            "extension": self.extension,
            "vpn": DESCRIPTION,
            "settings": self.shared.lan().tunnel_settings(),
        })
    }

    fn observed(&self) -> Value {
        let mut v = self.shared.lan().observed();
        v["tunnel"] = json!({
            "status": status_name(self.manager.status()),
            "extension_connected": self.shared.link().is_some(),
            "connections": self.shared.connections.load(Ordering::Relaxed),
            "refused": self.shared.refused.load(Ordering::Relaxed),
        });
        v["traffic"]["discarded"] = json!(self.shared.discarded.load(Ordering::Relaxed));
        v
    }

    fn network(&self) -> Option<&dyn NetworkPort> {
        Some(self)
    }

    fn report(&self, state: &State) -> Result<()> {
        let State::Network(network) = state else {
            return Err(Error::new(
                ErrorCode::WrongKind,
                format!("a network adapter has no {} state", state.kind().name()),
            ));
        };
        self.shared.lan().set(network);
        // The cable is the tunnel: down stops it, up starts it again.
        let down = network.conditions.down;
        if down && self.up.swap(false, Ordering::AcqRel) {
            self.manager.stop();
            self.wait_down();
        } else if !down && !self.up.swap(true, Ordering::AcqRel) {
            if let Err(e) = self.start() {
                self.up.store(false, Ordering::Release);
                return Err(e);
            }
        }
        Ok(())
    }

    fn unplug(&self) -> Result<()> {
        self.shut();
        Ok(())
    }
}

impl NetworkPort for TunnelDevice {
    fn start_recording(&self) {
        let wall = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_micros() as u64;
        let now = self.shared.now();
        self.shared.lan().start_recording(now, wall);
    }

    fn stop_recording(&self) -> Option<Capture> {
        let now = self.shared.now();
        self.shared.lan().stop_recording(now)
    }

    fn set_uplink(&self, uplink: Box<dyn Uplink>) {
        self.shared.lan().set_uplink(uplink);
    }

    fn events(&self, since: u64) -> Vec<NetEvent> {
        self.shared.lan().events(since)
    }

    fn consume_events(&self, seq: u64) {
        self.shared.lan().consume_events(seq);
    }
}

impl Drop for TunnelDevice {
    fn drop(&mut self) {
        self.shut();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_random_hex() {
        let (a, b) = (token(), token());
        assert_eq!(a.len(), TOKEN_LEN);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn loopback_is_found_by_its_address() {
        assert_eq!(
            interface_with(IpAddr::from([127, 0, 0, 1])).as_deref(),
            Some("lo0")
        );
        assert_eq!(interface_with(IpAddr::from([198, 51, 100, 254])), None);
    }

    /// The daemon's end, without macOS: a connection that sends the hello and token gets the
    /// far side's answers, and one without the token is refused.
    #[test]
    fn packets_cross_the_loopback_connection() {
        let spec = agent_hardware_core::NetworkSpec::default();
        let shared = Arc::new(Shared {
            lan: Mutex::new(Lan::new(&spec, "AH-test")),
            start: Instant::now(),
            link: Mutex::new(None),
            stop: AtomicBool::new(false),
            connections: AtomicU64::new(0),
            refused: AtomicU64::new(0),
            discarded: AtomicU64::new(0),
        });
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let token = token();
        {
            let (shared, token) = (shared.clone(), token.clone());
            std::thread::spawn(move || accept(listener, shared, token));
        }
        {
            let shared = shared.clone();
            std::thread::spawn(move || tick(&shared));
        }
        let mut stranger = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stranger.write_all(b"AHT1").unwrap();
        stranger.write_all(&[b'0'; TOKEN_LEN]).unwrap();
        stranger
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        assert_eq!(
            stranger.read(&mut [0u8; 1]).unwrap_or(0),
            0,
            "no token, no tunnel: the connection is closed"
        );

        let mut ext = TcpStream::connect(("127.0.0.1", port)).unwrap();
        ext.write_all(HELLO).unwrap();
        ext.write_all(token.as_bytes()).unwrap();
        // A ping to the gateway, 198.18.0.1, from the tunnel's address.
        let mut echo = vec![
            0x45, 0, 0, 32, 0, 0, 0, 0, 64, 1, 0, 0, 198, 18, 0, 100, 198, 18, 0, 1,
        ];
        let sum = checksum(&echo);
        echo[10..12].copy_from_slice(&sum.to_be_bytes());
        let mut icmp = vec![8, 0, 0, 0, 0, 1, 0, 1, b'a', b'h', b'h', b'w'];
        let sum = checksum(&icmp);
        icmp[2..4].copy_from_slice(&sum.to_be_bytes());
        echo.extend_from_slice(&icmp);
        ext.write_all(&(echo.len() as u16).to_be_bytes()).unwrap();
        ext.write_all(&echo).unwrap();
        ext.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut len = [0u8; 2];
        ext.read_exact(&mut len).unwrap();
        let mut reply = vec![0u8; u16::from_be_bytes(len) as usize];
        ext.read_exact(&mut reply).unwrap();
        assert_eq!(reply[0] >> 4, 4, "an IPv4 packet, with no Ethernet header");
        assert_eq!(&reply[12..20], &[198, 18, 0, 1, 198, 18, 0, 100]);
        assert_eq!(reply[20], 0, "an echo reply");
        assert_eq!(&reply[28..], b"ahhw");
        assert_eq!(shared.connections.load(Ordering::Relaxed), 1);
        assert_eq!(shared.refused.load(Ordering::Relaxed), 1);

        drop(ext);
        let deadline = Instant::now() + Duration::from_secs(5);
        while shared.link().is_some() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            shared.link().is_none(),
            "the extension's connection ending ends the link"
        );
        shared.stop.store(true, Ordering::Release);
        let _ = TcpStream::connect(("127.0.0.1", port));
    }

    /// The Internet checksum (RFC 1071).
    fn checksum(data: &[u8]) -> u16 {
        let mut sum: u32 = data
            .chunks(2)
            .map(|c| u32::from(u16::from_be_bytes([c[0], *c.get(1).unwrap_or(&0)])))
            .sum();
        while sum > 0xFFFF {
            sum = (sum & 0xFFFF) + (sum >> 16);
        }
        !(sum as u16)
    }
}
