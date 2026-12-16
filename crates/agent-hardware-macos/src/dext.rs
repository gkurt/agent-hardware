//! `--via dext`: a network adapter as an Ethernet interface (`enN`) of agent-hardware's
//! DriverKit driver (drivers/macos-ethernet), an `IOUserNetworkEthernet`. macOS has no USB/IP
//! client, so the USB adapter the other OSes get cannot be plugged in; a DriverKit network
//! driver is how a process gets a real Ethernet interface whose frames it sees, which macOS
//! configures as it would a USB adapter's: DHCP, the router advertisement, and its own
//! connectivity checks.
//!
//! The far side is core's [`Lan`], as on every backend, in its Ethernet mode, as the USB
//! adapter's is.
//!
//! The daemon opens the driver's service (an `IOUserClient` per adapter) and maps the memory it
//! shares: two rings of frames, in step with drivers/macos-ethernet/AgentHardwareEthernetShared.h.
//! The driver puts each frame the host sends in the tx ring; every millisecond the daemon takes
//! them, drives the far side, puts what is due for the host in the rx ring, and kicks the driver,
//! which hands them to the stack. When the daemon closes its connection, for whatever reason it
//! went, the user client goes and takes the interface with it (principle 7).
//!
//! What it is, honestly:
//! - It is an Ethernet adapter to macOS, which lists it in System Settings > Network as a new
//!   service ("Ethernet Adapter (enN)"), first in the service order, as it lists a USB adapter
//!   it has not seen before, and keeps it there after unplug. So an adapter takes the first
//!   free one of a few MAC addresses ([`Mac::of_slot`]), whatever its id or session, and
//!   macOS keeps one service for each adapter plugged at once rather than one a session.
//! - `down` reports the link inactive, as a cable pulled out does, and macOS lets the lease go.
//! - Under `--route domain`, DHCP gives the DNS server, and macOS keeps it but makes no
//!   resolver of it, not even a scoped one: it does so only for a network with a router, and a
//!   router would make this one, first in the order, the Mac's primary network. So the names
//!   resolve only for a query sent to the gateway itself; `--via tunnel` sends `<id>.test` there.
//! - The interface is found by its MAC address in the I/O Registry: macOS gives an ordinary
//!   process 02:00:00:00:00:00 for every link-layer address in getifaddrs.
//! - The driver opens only for an app whose signature claims
//!   `com.apple.developer.system-extension.install` (its personality's
//!   `IOServiceDEXTEntitlements`), which only a provisioning profile grants: AgentHardware.app
//!   does, and a script or an ad hoc signed program cannot. Another team's app with System
//!   Extensions could; macOS has no entitlement that names the apps a driver serves short of
//!   `com.apple.developer.driverkit.userclient-access`, which Apple grants on request.
//!
//! The driver is activated as the other extensions are ([`crate::sysext`], from `setup`), and
//! only for an app signed with provisioning profiles that grant DriverKit networking, which
//! Apple grants to development builds.

use crate::sysext::{self, Extension};
use agent_hardware_core::{
    Backend, BackendStatus, Capture, Device, DeviceKind, Error, ErrorCode, InputEvent, Lan, Mac,
    NetEvent, NetworkPort, PlugSpec, Result, State, Uplink, Via,
};
use serde_json::{json, Value};
use std::ffi::{c_char, c_void, CStr};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

// The shared memory's layout and the driver's calls (AgentHardwareEthernetShared.h).
const MAGIC: u32 = 0x3145_4841;
const VERSION: u32 = 1;
const SLOTS: u32 = 256;
const SLOT_SIZE: usize = 2048;
const FRAME_MAX: usize = SLOT_SIZE - 4;
const OFF_MAGIC: usize = 0;
const OFF_VERSION: usize = 4;
const OFF_SLOTS: usize = 8;
const OFF_SLOT_SIZE: usize = 12;
const OFF_TX_DROPPED: usize = 16;
const OFF_RX_DROPPED: usize = 24;
const OFF_TX_HEAD: usize = 64;
const OFF_TX_TAIL: usize = 128;
const OFF_RX_HEAD: usize = 192;
const OFF_RX_TAIL: usize = 256;
const OFF_TX_SLOTS: usize = 4096;
const OFF_RX_SLOTS: usize = OFF_TX_SLOTS + SLOTS as usize * SLOT_SIZE;
const MEMORY_SIZE: usize = OFF_RX_SLOTS + SLOTS as usize * SLOT_SIZE;
const SELECT_CREATE: u32 = 0;
const SELECT_KICK: u32 = 1;
const SELECT_LINK: u32 = 2;

/// The driver's service, by its class's name in the I/O Registry.
const SERVICE: &CStr = c"AgentHardwareEthernetDriver";
/// How many adapters take a slot's MAC address ([`Mac::of_slot`]) at once, from every session.
const MAX_ADAPTERS: u8 = 32;
/// How long the interface may take to appear once the driver made the adapter.
const APPEAR_WAIT: Duration = Duration::from_secs(10);
/// The longest wait between kicks while frames wait in the rx ring and the driver takes none.
const KICK_RETRY: Duration = Duration::from_millis(100);
/// How long unplug waits for the interface to go, so it is gone when unplug returns.
const GONE_WAIT: Duration = Duration::from_secs(5);

const NOT_BUILT: &str = "this agent-hardware is not in an AgentHardware.app that carries the Ethernet driver: it is a DriverKit extension, \
     which macOS runs only for an app signed with provisioning profiles that grant DriverKit networking";
const UNSIGNED: &str = "this AgentHardware.app carries the Ethernet driver without its entitlements (it was built without \
     --ethernet-profile): macOS activates the driver only when its provisioning profile signs it";
const FIX_BUILD: &str = "build AgentHardware.app with packaging/macos/build-app.sh: --identity, --profile (the app's, granting System \
     Extensions) and --ethernet-profile (the driver's, for the app's id + \".ethernet\", granting \
     DriverKit, DriverKit Family Networking and DriverKit Allow Any UserClient); then run its \
     `sudo AgentHardware.app/Contents/MacOS/agent-hardware setup`";
const NOT_ACTIVE: &str = "agent-hardware's Ethernet driver is not active: macOS activates it from `setup`, and the user allows it once";
const FIX_ACTIVATE: &str = "run `sudo /Applications/AgentHardware.app/Contents/MacOS/agent-hardware setup`, and allow the driver in System \
     Settings > General > Login Items & Extensions > Driver Extensions";
const NOT_RUNNING: &str = "agent-hardware's Ethernet driver is activated, but macOS has not started it (no AgentHardwareEthernetDriver service)";
const FIX_RUNNING: &str =
    "restart the Mac, or run setup again from a newer build of AgentHardware.app";
const REPLACED: &str = "an earlier build of agent-hardware's Ethernet driver still runs: macOS stops a driver in use only at the next restart, \
     so until then the earlier one serves, with what it was built with";
const FIX_REPLACED: &str = "restart the Mac";

// MARK: - IOKit

type IoObject = u32;
type IoConnect = u32;

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IOServiceNameMatching(name: *const c_char) -> *const c_void;
    /// Consumes `matching`.
    fn IOServiceGetMatchingService(main: u32, matching: *const c_void) -> IoObject;
    fn IOServiceOpen(
        service: IoObject,
        owning_task: u32,
        kind: u32,
        connect: *mut IoConnect,
    ) -> i32;
    fn IOServiceClose(connect: IoConnect) -> i32;
    fn IOConnectCallScalarMethod(
        connect: IoConnect,
        selector: u32,
        input: *const u64,
        input_count: u32,
        output: *mut u64,
        output_count: *mut u32,
    ) -> i32;
    fn IOConnectMapMemory64(
        connect: IoConnect,
        kind: u32,
        task: u32,
        address: *mut u64,
        size: *mut u64,
        options: u32,
    ) -> i32;
    fn IOConnectUnmapMemory64(connect: IoConnect, kind: u32, task: u32, address: u64) -> i32;
    fn IOObjectRelease(object: IoObject) -> i32;
}

extern "C" {
    static mach_task_self_: u32;
}

/// kIOMapAnywhere (IOTypes.h).
const MAP_ANYWHERE: u32 = 1;
/// kIOReturnNotPermitted and kIOReturnNotPrivileged (IOReturn.h): the user client refused this
/// process.
const NOT_PERMITTED: i32 = 0xe000_02e2_u32 as i32;
const NOT_PRIVILEGED: i32 = 0xe000_02c1_u32 as i32;

fn task() -> u32 {
    // SAFETY: the task's own port, set before main.
    unsafe { mach_task_self_ }
}

/// The driver's service, if macOS runs it.
fn service() -> Option<IoObject> {
    // SAFETY: a matching dictionary from a NUL-terminated name, consumed by the lookup.
    let service =
        unsafe { IOServiceGetMatchingService(0, IOServiceNameMatching(SERVICE.as_ptr())) };
    (service != 0).then_some(service)
}

/// Whether the Ethernet driver this app carries is running, for `requirements()`.
pub(crate) fn available() -> bool {
    sysext::embedded(Extension::Ethernet).is_some_and(|id| sysext::active(&id))
        && service().inspect(|&s| release(s)).is_some()
}

fn release(object: IoObject) {
    // SAFETY: an object IOKit handed us, released once.
    unsafe { IOObjectRelease(object) };
}

// MARK: - The rings

/// The memory the driver shares, mapped into this process.
struct Rings {
    base: *mut u8,
}

// SAFETY: the memory lives as long as the mapping; every index is reached through atomics, and
// each ring's slots are written by one side only, before the index that hands them over.
unsafe impl Send for Rings {}
unsafe impl Sync for Rings {}

impl Rings {
    fn index(&self, offset: usize) -> &AtomicU32 {
        // SAFETY: an aligned u32 inside the mapping, shared with the driver.
        unsafe { &*self.base.add(offset).cast::<AtomicU32>() }
    }

    fn counter(&self, offset: usize) -> u64 {
        // SAFETY: an aligned u64 inside the mapping, which the driver counts up.
        unsafe { &*self.base.add(offset).cast::<AtomicU64>() }.load(Ordering::Relaxed)
    }

    fn slot(&self, start: usize, at: u32) -> *mut u8 {
        // SAFETY: inside the mapping: a slot of the ring at `start`.
        unsafe { self.base.add(start + (at % SLOTS) as usize * SLOT_SIZE) }
    }

    /// The layout is the one this build knows.
    fn valid(&self, size: u64) -> bool {
        size as usize >= MEMORY_SIZE
            && self.index(OFF_MAGIC).load(Ordering::Relaxed) == MAGIC
            && self.index(OFF_VERSION).load(Ordering::Relaxed) == VERSION
            && self.index(OFF_SLOTS).load(Ordering::Relaxed) == SLOTS
            && self.index(OFF_SLOT_SIZE).load(Ordering::Relaxed) as usize == SLOT_SIZE
    }

    /// The frames the host sent, oldest first.
    fn take_tx(&self) -> Vec<Vec<u8>> {
        let head = self.index(OFF_TX_HEAD).load(Ordering::Acquire);
        let mut tail = self.index(OFF_TX_TAIL).load(Ordering::Relaxed);
        // More than the ring holds means the indices are not the driver's: start afresh.
        if head.wrapping_sub(tail) > SLOTS {
            self.index(OFF_TX_TAIL).store(head, Ordering::Release);
            return Vec::new();
        }
        let mut frames = Vec::with_capacity(head.wrapping_sub(tail) as usize);
        while tail != head {
            let slot = self.slot(OFF_TX_SLOTS, tail);
            // SAFETY: the slot's length and frame, which the driver wrote before publishing head.
            let length = unsafe { slot.cast::<u32>().read_unaligned() } as usize;
            if (1..=FRAME_MAX).contains(&length) {
                // Copied out, not borrowed as a slice: the memory is the driver's too, and a
                // driver that broke the protocol could write it while it is read.
                let mut frame = vec![0u8; length];
                // SAFETY: as above, within the slot.
                unsafe { std::ptr::copy_nonoverlapping(slot.add(4), frame.as_mut_ptr(), length) };
                frames.push(frame);
            }
            tail = tail.wrapping_add(1);
        }
        self.index(OFF_TX_TAIL).store(tail, Ordering::Release);
        frames
    }

    /// Put a frame in the rx ring for the host; false when it is full or the frame too long.
    fn put_rx(&self, frame: &[u8]) -> bool {
        let head = self.index(OFF_RX_HEAD).load(Ordering::Relaxed);
        let tail = self.index(OFF_RX_TAIL).load(Ordering::Acquire);
        if frame.is_empty() || frame.len() > FRAME_MAX || head.wrapping_sub(tail) >= SLOTS {
            return false;
        }
        let slot = self.slot(OFF_RX_SLOTS, head);
        // SAFETY: a slot the driver is done with (tail is past it), written before head moves.
        unsafe {
            slot.cast::<u32>().write_unaligned(frame.len() as u32);
            std::ptr::copy_nonoverlapping(frame.as_ptr(), slot.add(4), frame.len());
        }
        self.index(OFF_RX_HEAD)
            .store(head.wrapping_add(1), Ordering::Release);
        true
    }

    /// Frames in the rx ring the driver has not handed to the host yet.
    fn rx_waiting(&self) -> u32 {
        self.index(OFF_RX_HEAD)
            .load(Ordering::Relaxed)
            .wrapping_sub(self.index(OFF_RX_TAIL).load(Ordering::Acquire))
    }
}

// MARK: - The connection to the driver

/// One adapter's user client, and its rings mapped.
struct Connection {
    connect: IoConnect,
    rings: Rings,
    address: u64,
    /// Whether the rings are still mapped. `close` unmaps them while holding it for writing,
    /// so a reader that holds it ([`Connection::rings`]) never reads unmapped memory: a `get`
    /// can still hold the device while an `unplug` closes it.
    mapped: RwLock<bool>,
}

impl Connection {
    fn open() -> Result<Connection> {
        let Some(service) = service() else {
            return Err(
                Error::new(ErrorCode::BackendUnavailable, NOT_RUNNING).with_fix(FIX_RUNNING)
            );
        };
        let mut connect = 0;
        // SAFETY: the service found above, opened for this task, then released.
        let kr = unsafe { IOServiceOpen(service, task(), 0, &mut connect) };
        release(service);
        if kr == NOT_PERMITTED || kr == NOT_PRIVILEGED {
            return Err(Error::new(
                ErrorCode::PermissionDenied,
                format!("agent-hardware's Ethernet driver refused this process (0x{kr:08x}): it opens only for an app entitled to install system extensions, as AgentHardware.app is"),
            )
            .with_fix(FIX_BUILD));
        }
        if kr != 0 {
            return Err(Error::new(
                ErrorCode::BackendUnavailable,
                format!(
                    "opening agent-hardware's Ethernet driver failed (IOServiceOpen: 0x{kr:08x})"
                ),
            ));
        }
        let (mut address, mut size) = (0u64, 0u64);
        // SAFETY: the user client's memory of type 0, mapped anywhere in this task.
        let kr = unsafe {
            IOConnectMapMemory64(connect, 0, task(), &mut address, &mut size, MAP_ANYWHERE)
        };
        let connection = Connection {
            connect,
            rings: Rings {
                base: address as *mut u8,
            },
            address,
            mapped: RwLock::new(kr == 0),
        };
        if kr != 0 {
            // SAFETY: closed once; the mapping failed, so there is none to undo.
            unsafe { IOServiceClose(connect) };
            return Err(Error::new(
                ErrorCode::BackendUnavailable,
                format!("mapping the Ethernet driver's rings failed (0x{kr:08x})"),
            ));
        }
        if !connection.rings(|r| r.valid(size)).unwrap_or(false) {
            return Err(Error::new(ErrorCode::BackendUnavailable, "agent-hardware's Ethernet driver shares rings of another layout: it is from another build").with_fix(FIX_RUNNING));
        }
        Ok(connection)
    }

    /// `f` on the rings, or None once they are unmapped.
    fn rings<T>(&self, f: impl FnOnce(&Rings) -> T) -> Option<T> {
        let mapped = self.mapped.read().unwrap_or_else(PoisonError::into_inner);
        mapped.then(|| f(&self.rings))
    }

    fn call(&self, selector: u32, input: &[u64]) -> i32 {
        let mut none = 0u32;
        // SAFETY: scalar inputs only, and no outputs.
        unsafe {
            IOConnectCallScalarMethod(
                self.connect,
                selector,
                input.as_ptr(),
                input.len() as u32,
                std::ptr::null_mut(),
                &mut none,
            )
        }
    }

    /// Have the driver make the adapter, with `mac`.
    fn create(&self, mac: Mac) -> Result<()> {
        let mac = mac.0.iter().fold(0u64, |acc, b| (acc << 8) | u64::from(*b));
        match self.call(SELECT_CREATE, &[mac]) {
            0 => Ok(()),
            kr => Err(Error::new(
                ErrorCode::BackendUnavailable,
                format!("agent-hardware's Ethernet driver could not make the adapter (0x{kr:08x})"),
            )),
        }
    }

    fn kick(&self) {
        let _ = self.call(SELECT_KICK, &[]);
    }

    fn link(&self, up: bool, speed: u64) {
        let _ = self.call(SELECT_LINK, &[u64::from(up), speed]);
    }

    /// Unmap the rings and close the user client, once: the driver takes the adapter away.
    fn close(&self) {
        let mut mapped = self.mapped.write().unwrap_or_else(PoisonError::into_inner);
        if !std::mem::replace(&mut *mapped, false) {
            return;
        }
        // SAFETY: the mapping made in `open`, undone once with no reader holding it, then the
        // connection closed once.
        unsafe {
            IOConnectUnmapMemory64(self.connect, 0, task(), self.address);
            IOServiceClose(self.connect);
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.close();
    }
}

// MARK: - The daemon's end

/// What the tick thread shares with the device.
struct Shared {
    lan: Mutex<Lan>,
    start: Instant,
    connection: Connection,
    stop: AtomicBool,
    /// Frames for the host lost because the rx ring was full.
    discarded: AtomicU64,
}

impl Shared {
    fn lan(&self) -> MutexGuard<'_, Lan> {
        self.lan.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn now(&self) -> u64 {
        self.start.elapsed().as_micros() as u64
    }
}

/// Drive the far side every millisecond, as the USB adapter's tick does: take what the host
/// sent, put what is due for it in the rx ring, and keep the driver's link as the far side's.
fn tick(shared: &Shared) {
    let mut link = None;
    let (mut waited, mut kicked, mut retry) = (0u32, Instant::now(), Duration::from_millis(1));
    while !shared.stop.load(Ordering::Acquire) {
        std::thread::sleep(Duration::from_millis(1));
        // The rings are unmapped only after this thread is joined, so this holds until then.
        let Some(sent) = shared.connection.rings(Rings::take_tx) else {
            return;
        };
        let (frames, now_link) = {
            let now = shared.now();
            let mut lan = shared.lan();
            for frame in &sent {
                lan.from_host(now, frame);
            }
            (lan.poll(now), (lan.link_up(), lan.speed()))
        };
        if link != Some(now_link) {
            shared.connection.link(now_link.0, now_link.1);
            link = Some(now_link);
        }
        let Some((put, waiting)) = shared.connection.rings(|rings| {
            let mut put = false;
            for frame in &frames {
                if rings.put_rx(frame) {
                    put = true;
                } else {
                    shared.discarded.fetch_add(1, Ordering::Relaxed);
                }
            }
            (put, rings.rx_waiting())
        }) else {
            return;
        };
        // Kicked again while frames wait, since the driver hands them over only while the stack
        // has buffers lent to it, but less often the longer it takes none: an interface the host
        // disabled (`ifconfig enN down`) takes nothing, and a kick a millisecond would go into
        // the driver for as long as it stays so.
        if waiting < waited || put {
            retry = Duration::from_millis(1);
        }
        if waiting > 0 && kicked.elapsed() >= retry {
            shared.connection.kick();
            kicked = Instant::now();
            if !put {
                retry = (retry * 2).min(KICK_RETRY);
            }
        }
        waited = waiting;
    }
}

/// The interface whose MAC address is `mac`, by the I/O Registry ([`crate::cf::user_ethernet`]),
/// and its IP addresses, once macOS has named it.
fn interface_of(mac: Mac) -> Option<(String, Vec<IpAddr>)> {
    let name = crate::cf::user_ethernet(&mac.0)??;
    let addresses = addresses_of(&name);
    Some((name, addresses))
}

/// Held while a plug picks its MAC address and until its interface is there, so that two
/// daemons (two sessions, or two users) never take the same slot ([`Mac::of_slot`]).
struct SlotLock(
    #[allow(dead_code, reason = "held for its descriptor's lock, released on drop")] std::fs::File,
);

impl SlotLock {
    fn take() -> Result<SlotLock> {
        use std::os::unix::fs::OpenOptionsExt;
        use std::os::unix::io::AsRawFd;
        // In /tmp, not the user's temporary folder, since every user's daemon makes adapters
        // on the one Mac. A lock taken by another user leaves the file theirs: opened to read,
        // it locks all the same.
        let path = "/tmp/agent-hardware-dext.lock";
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o666)
            .open(path)
            .or_else(|_| std::fs::File::open(path))
            .map_err(|e| Error::from_io(&format!("opening {path}"), &e))?;
        // SAFETY: a descriptor the file owns, for as long as it does.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
            return Err(Error::from_io(
                &format!("locking {path}"),
                &std::io::Error::last_os_error(),
            ));
        }
        Ok(SlotLock(file))
    }
}

/// The IPv4 and IPv6 addresses of the interface `name`.
fn addresses_of(name: &str) -> Vec<IpAddr> {
    let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs fills `list`, which is walked and freed below.
    if unsafe { libc::getifaddrs(&mut list) } != 0 {
        return Vec::new();
    }
    let mut addresses = Vec::new();
    // SAFETY: a list getifaddrs made: each entry's name and address live until freeifaddrs.
    unsafe {
        let mut at = list;
        while !at.is_null() {
            let entry = &*at;
            at = entry.ifa_next;
            if entry.ifa_addr.is_null() || CStr::from_ptr(entry.ifa_name).to_string_lossy() != name
            {
                continue;
            }
            match i32::from((*entry.ifa_addr).sa_family) {
                libc::AF_INET => addresses.push(IpAddr::from(
                    u32::from_be(
                        (*entry.ifa_addr.cast::<libc::sockaddr_in>())
                            .sin_addr
                            .s_addr,
                    )
                    .to_be_bytes(),
                )),
                libc::AF_INET6 => addresses.push(IpAddr::from(
                    (*entry.ifa_addr.cast::<libc::sockaddr_in6>())
                        .sin6_addr
                        .s6_addr,
                )),
                _ => {}
            }
        }
        libc::freeifaddrs(list);
    }
    addresses
}

pub struct DextBackend;

impl Backend for DextBackend {
    fn via(&self) -> Via {
        Via::Dext
    }

    fn kinds(&self) -> &'static [DeviceKind] {
        &[DeviceKind::Network]
    }

    fn status(&self) -> BackendStatus {
        let (available, reason, fix) = match sysext::embedded(Extension::Ethernet) {
            None => (false, Some(NOT_BUILT), Some(FIX_BUILD)),
            Some(_) if !sysext::provisioned(Extension::Ethernet) => {
                (false, Some(UNSIGNED), Some(FIX_BUILD))
            }
            Some(id) if !sysext::active(&id) => (false, Some(NOT_ACTIVE), Some(FIX_ACTIVATE)),
            Some(id) if sysext::replaced_until_restart(&id) => {
                (false, Some(REPLACED), Some(FIX_REPLACED))
            }
            Some(_) => match service() {
                None => (false, Some(NOT_RUNNING), Some(FIX_RUNNING)),
                Some(s) => {
                    release(s);
                    (true, None, None)
                }
            },
        };
        BackendStatus {
            via: Via::Dext,
            available,
            kinds: self.kinds().to_vec(),
            reason: reason.map(String::from),
            fix: fix.map(String::from),
        }
    }

    fn caveat(&self, _kind: DeviceKind) -> Option<String> {
        Some(
            "macOS lists this adapter in System Settings > Network as an Ethernet service, as it does a USB adapter, and keeps the service \
             after unplug, for the next adapter that takes the same slot's MAC address; under --route domain it keeps the network's DNS server but uses it for no \
             lookup (macOS makes resolvers only for a network with a router), so names resolve only when asked of the gateway itself"
                .into(),
        )
    }

    fn plug(&self, spec: &PlugSpec) -> Result<Box<dyn Device>> {
        let Some(id) = sysext::embedded(Extension::Ethernet) else {
            return Err(Error::new(ErrorCode::BackendUnavailable, NOT_BUILT).with_fix(FIX_BUILD));
        };
        if sysext::replaced_until_restart(&id) {
            return Err(Error::new(ErrorCode::BackendUnavailable, REPLACED).with_fix(FIX_REPLACED));
        }
        // Held until the interface is there (to the end of plug).
        let _slot = SlotLock::take()?;
        // macOS keeps a network service and an enN name for every MAC address it sees, and
        // names no new one while the screen is locked. So, rather than the id's own address,
        // which is new to it in every new session, an adapter takes the first of a few
        // addresses that no adapter holds now: macOS keeps one service for each adapter
        // plugged at once, and a slot it has seen plugs on a locked Mac too.
        let mac = match spec.network.mac {
            Some(mac) => {
                if let Some(name) = crate::cf::user_ethernet(&mac.0) {
                    let name = name.unwrap_or_else(|| "an adapter".into());
                    return Err(Error::invalid(format!("--mac {mac}: {name} already has it")).with_fix("plug with another --mac"));
                }
                mac
            }
            None => (0..MAX_ADAPTERS).map(Mac::of_slot).find(|m| crate::cf::user_ethernet(&m.0).is_none()).ok_or_else(|| {
                Error::new(ErrorCode::BackendUnavailable, format!("{MAX_ADAPTERS} agent-hardware Ethernet adapters are plugged already, the most the driver's slots allow"))
                    .with_fix("unplug one, or plug with --mac")
            })?,
        };
        let connection = Connection::open()?;
        connection.create(mac)?;
        let shared = Arc::new(Shared {
            lan: Mutex::new(Lan::new(&spec.network, &spec.serial)),
            start: Instant::now(),
            connection,
            stop: AtomicBool::new(false),
            discarded: AtomicU64::new(0),
        });
        let thread = {
            let shared = shared.clone();
            std::thread::Builder::new()
                .name(format!("dext {} tick", spec.id))
                .spawn(move || tick(&shared))
                .map_err(|e| Error::from_io("starting the adapter's thread", &e))?
        };
        let device = DextDevice {
            shared,
            extension: id,
            mac,
            thread: Mutex::new(Some(thread)),
            stopped: AtomicBool::new(false),
        };
        // Dropped on failure, which stops the thread and closes the connection.
        let deadline = Instant::now() + APPEAR_WAIT;
        while interface_of(mac).is_none() {
            if Instant::now() >= deadline {
                // configd names no interface it has not seen before while the screen is locked
                // ("Console locked, network interface[new] ignored"), as for a USB adapter
                // plugged then; one it knows, by its MAC address, it names all the same.
                if crate::cg::screen_locked() {
                    return Err(Error::new(
                        ErrorCode::PermissionDenied,
                        format!("macOS names no network interface it has not seen before while the screen is locked, and this adapter's ({mac}) is new to it"),
                    )
                    .with_fix("unlock the Mac and plug again: once macOS has named an adapter's address, it plugs while locked too"));
                }
                return Err(Error::new(
                    ErrorCode::BackendUnavailable,
                    format!("agent-hardware's Ethernet driver made the adapter, but no interface with its MAC address ({mac}) appeared within {}s", APPEAR_WAIT.as_secs()),
                )
                .with_fix(FIX_RUNNING));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Ok(Box::new(device))
    }
}

pub struct DextDevice {
    shared: Arc<Shared>,
    extension: String,
    mac: Mac,
    thread: Mutex<Option<JoinHandle<()>>>,
    stopped: AtomicBool,
}

impl DextDevice {
    /// Stop the thread and close the connection, once; wait a moment for the interface to go.
    fn shut(&self) {
        if self.stopped.swap(true, Ordering::AcqRel) {
            return;
        }
        self.shared.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = thread.join();
        }
        self.shared.connection.close();
        let deadline = Instant::now() + GONE_WAIT;
        while interface_of(self.mac).is_some() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

impl Device for DextDevice {
    fn send(&self, _event: &InputEvent, _state: &State) -> Result<()> {
        Err(Error::new(
            ErrorCode::WrongKind,
            "a network adapter takes no input events",
        ))
    }

    fn details(&self) -> Value {
        let (interface, addresses) =
            interface_of(self.mac).map_or((None, Vec::new()), |(n, a)| (Some(n), a));
        json!({
            "interface": interface,
            "mac": self.mac,
            "addresses": addresses,
            "extension": self.extension,
        })
    }

    fn observed(&self) -> Value {
        let mut v = self.shared.lan().observed();
        // Null once unplug has closed the connection.
        v["driver"] = self
            .shared
            .connection
            .rings(|rings| {
                json!({
                    "tx_dropped": rings.counter(OFF_TX_DROPPED),
                    "rx_dropped": rings.counter(OFF_RX_DROPPED),
                    "rx_waiting": rings.rx_waiting(),
                })
            })
            .unwrap_or(Value::Null);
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
        // The tick passes the link on to the driver within a millisecond.
        self.shared.lan().set(network);
        Ok(())
    }

    fn unplug(&self) -> Result<()> {
        self.shut();
        Ok(())
    }
}

impl NetworkPort for DextDevice {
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

impl Drop for DextDevice {
    fn drop(&mut self) {
        self.shut();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Shared memory laid out as the driver lays it out, 8-aligned.
    fn memory() -> Vec<u64> {
        let mut m = vec![0u64; MEMORY_SIZE / 8];
        let base = m.as_mut_ptr().cast::<u8>();
        // SAFETY: inside the buffer.
        unsafe {
            base.add(OFF_MAGIC).cast::<u32>().write(MAGIC);
            base.add(OFF_VERSION).cast::<u32>().write(VERSION);
            base.add(OFF_SLOTS).cast::<u32>().write(SLOTS);
            base.add(OFF_SLOT_SIZE)
                .cast::<u32>()
                .write(SLOT_SIZE as u32);
        }
        m
    }

    /// What the driver's Tx handler does with a frame the host sent.
    fn driver_sends(rings: &Rings, frame: &[u8]) {
        let head = rings.index(OFF_TX_HEAD).load(Ordering::Relaxed);
        let slot = rings.slot(OFF_TX_SLOTS, head);
        // SAFETY: a slot inside the buffer.
        unsafe {
            slot.cast::<u32>().write_unaligned(frame.len() as u32);
            std::ptr::copy_nonoverlapping(frame.as_ptr(), slot.add(4), frame.len());
        }
        rings
            .index(OFF_TX_HEAD)
            .store(head.wrapping_add(1), Ordering::Release);
    }

    /// What the driver's drainRx does: take the next frame for the host.
    fn driver_receives(rings: &Rings) -> Option<Vec<u8>> {
        let tail = rings.index(OFF_RX_TAIL).load(Ordering::Relaxed);
        if tail == rings.index(OFF_RX_HEAD).load(Ordering::Acquire) {
            return None;
        }
        let slot = rings.slot(OFF_RX_SLOTS, tail);
        // SAFETY: a slot the daemon published.
        let frame = unsafe {
            std::slice::from_raw_parts(slot.add(4), slot.cast::<u32>().read_unaligned() as usize)
                .to_vec()
        };
        rings
            .index(OFF_RX_TAIL)
            .store(tail.wrapping_add(1), Ordering::Release);
        Some(frame)
    }

    #[test]
    fn frames_cross_the_rings_both_ways() {
        let mut m = memory();
        let rings = Rings {
            base: m.as_mut_ptr().cast(),
        };
        assert!(rings.valid(MEMORY_SIZE as u64));
        assert!(
            !rings.valid(MEMORY_SIZE as u64 - 1),
            "a mapping too small for the rings"
        );
        driver_sends(&rings, b"first");
        driver_sends(&rings, b"second");
        assert_eq!(rings.take_tx(), vec![b"first".to_vec(), b"second".to_vec()]);
        assert!(rings.take_tx().is_empty(), "taken once");
        assert!(rings.put_rx(b"reply"));
        assert_eq!(rings.rx_waiting(), 1);
        assert_eq!(driver_receives(&rings).as_deref(), Some(&b"reply"[..]));
        assert_eq!(rings.rx_waiting(), 0);
        assert!(
            !rings.put_rx(&[0u8; FRAME_MAX + 1]),
            "a frame longer than a slot"
        );
        assert!(!rings.put_rx(&[]));
    }

    #[test]
    fn a_full_ring_refuses_and_the_indices_wrap() {
        let mut m = memory();
        let rings = Rings {
            base: m.as_mut_ptr().cast(),
        };
        // Indices near 2^32, so they wrap while the ring fills.
        for off in [OFF_RX_HEAD, OFF_RX_TAIL, OFF_TX_HEAD, OFF_TX_TAIL] {
            rings.index(off).store(u32::MAX - 3, Ordering::Relaxed);
        }
        for i in 0..SLOTS {
            assert!(rings.put_rx(&i.to_le_bytes()), "slot {i}");
        }
        assert!(!rings.put_rx(b"one too many"), "full");
        assert_eq!(driver_receives(&rings), Some(0u32.to_le_bytes().to_vec()));
        assert!(rings.put_rx(b"room again"));
        for i in 0..10u32 {
            driver_sends(&rings, &i.to_le_bytes());
        }
        assert_eq!(rings.take_tx().len(), 10);
        // Indices that are not the driver's are dropped, not read past the ring.
        rings.index(OFF_TX_HEAD).store(
            rings
                .index(OFF_TX_TAIL)
                .load(Ordering::Relaxed)
                .wrapping_add(SLOTS + 1),
            Ordering::Relaxed,
        );
        assert!(rings.take_tx().is_empty());
        assert_eq!(
            rings.index(OFF_TX_TAIL).load(Ordering::Relaxed),
            rings.index(OFF_TX_HEAD).load(Ordering::Relaxed)
        );
    }

    #[test]
    fn no_interface_has_an_unused_mac() {
        assert!(interface_of(Mac([0x02, 0x41, 0x48, 0xfe, 0xfe, 0xfe])).is_none());
    }
}
