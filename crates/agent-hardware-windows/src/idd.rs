//! Displays on agent-hardware's Indirect Display driver (IddCx, `drivers/idd`): a monitor Windows
//! extends the desktop onto, whose pictures the daemon reads back from the driver.
//!
//! A plug creates a software device (SwDeviceCreate) under the root, with the hardware id the
//! driver's INF matches, and the whole monitor description in its device properties (see
//! [`spec`]): the EDID, the modes, the name of the section the driver copies frames into, and
//! the SID allowed to read that section. One device is one adapter with one monitor. The daemon
//! holds the device's handle, and the device's lifetime is that handle's (SwDeviceCreate's
//! default), so unplugging closes it and a daemon that dies takes its monitors with it.
//!
//! The driver is test-signed and loads without test signing on: it is user-mode (UMDF), so
//! the kernel's code-signing policy that test signing relaxes does not cover it, and its
//! package only has to chain to the test certificate setup trusts (seen on Windows 11 build
//! 26300 with test signing and Secure Boot off). Creating a root software device needs an
//! administrator: SwDeviceCreate returns E_ACCESSDENIED to an
//! unelevated process before the driver is ever reached. An
//! unelevated daemon has the [broker](crate::broker) service create the device instead; the
//! device then lives as long as the daemon's connection to it, and the frame section is
//! still the daemon's to read.

mod section;
mod spec;

use agent_hardware_core::{
    Backend, BackendStatus, Device, DeviceKind, DisplayMode, Error, ErrorCode, InputEvent, Monitor,
    Picture, PlugSpec, Result, State, Via,
};
use serde_json::{json, Value};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use windows::core::{GUID, HRESULT, PCWSTR};
use windows::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig,
    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_MODE_INFO,
    DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SOURCE_DEVICE_NAME,
    QDC_ONLY_ACTIVE_PATHS,
};
use windows::Win32::Devices::Enumeration::Pnp::{
    SWDeviceCapabilitiesDriverRequired, SWDeviceCapabilitiesRemovable,
    SWDeviceCapabilitiesSilentInstall, SwDeviceClose, SwDeviceCreate, HSWDEVICE,
    SW_DEVICE_CREATE_INFO,
};
use windows::Win32::Devices::Properties::{
    DEVPROPCOMPKEY, DEVPROPERTY, DEVPROPKEY, DEVPROPTYPE, DEVPROP_STORE_SYSTEM,
    DEVPROP_TYPE_BINARY, DEVPROP_TYPE_STRING,
};
use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, E_ACCESSDENIED, HANDLE};
use windows::Win32::System::Memory::{
    MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, VirtualQuery, FILE_MAP_READ,
    MEMORY_BASIC_INFORMATION, MEMORY_MAPPED_VIEW_ADDRESS,
};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

use crate::{broker, displays, sys};

/// The enumerator the software devices are created under: their instance ids are
/// `SWD\AgentHardwareIdd\<serial>`.
const ENUMERATOR: &str = "AgentHardwareIdd";
/// The hardware id `agent-hardware-idd.inf` matches.
const HARDWARE_ID: &str = r"AgentHardwareIdd\Display";
/// The INF's name; the driver store keeps an installed package in a FileRepository directory
/// named after it.
const INF_NAME: &str = "agent-hardware-idd.inf";
/// Where the driver writes what it did.
const DRIVER_LOG: &str = r"C:\ProgramData\agent-hardware-idd.log";

/// SwDeviceCreate returns before the device is installed and started; its callback says how
/// that went. The first device after an install takes seconds; longer than this is not coming.
const CREATE_TIMEOUT: Duration = Duration::from_secs(30);
/// From the device starting to the driver's section existing: the adapter's async init, then
/// EvtIddCxAdapterInitFinished.
const SECTION_TIMEOUT: Duration = Duration::from_secs(15);

const INSTALL_FIX: &str = r"build the driver (drivers\idd\build.ps1), then run `agent-hardware setup` from an elevated PowerShell to test-sign and install it";
const ELEVATE_FIX: &str = "run `agent-hardware setup` from an elevated PowerShell once: it installs the agent-hardware-broker service, which creates      displays for unelevated daemons; or stop the daemon (agent-hardware stop) and run agent-hardware from an elevated shell";

pub struct IddBackend;

impl IddBackend {
    pub fn new() -> Self {
        IddBackend
    }

    /// Why a display cannot be plugged here, with what to do about it; `None` if it can.
    fn unavailable(&self) -> Option<(String, &'static str)> {
        if !driver_installed() {
            return Some((
                "agent-hardware's IddCx display driver is not installed".into(),
                INSTALL_FIX,
            ));
        }
        if !sys::elevated() {
            if let Some(why) = broker::unavailable() {
                return Some((format!("creating a display's device needs an administrator (SwDeviceCreate refuses an unelevated process), and {why}"), ELEVATE_FIX));
            }
        }
        None
    }
}

impl Default for IddBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl Backend for IddBackend {
    fn via(&self) -> Via {
        Via::Idd
    }

    fn kinds(&self) -> &'static [DeviceKind] {
        &[DeviceKind::Display]
    }

    fn status(&self) -> BackendStatus {
        let problem = self.unavailable();
        BackendStatus {
            via: Via::Idd,
            available: problem.is_none(),
            kinds: self.kinds().to_vec(),
            reason: problem.as_ref().map(|(reason, _)| reason.clone()),
            fix: problem.map(|(_, fix)| fix.to_string()),
        }
    }

    fn plug(&self, spec: &PlugSpec) -> Result<Box<dyn Device>> {
        if spec.kind != DeviceKind::Display {
            return Err(Error::new(
                ErrorCode::Unsupported,
                format!("the idd backend plugs displays, not a {}", spec.kind.name()),
            ));
        }
        if let Some((reason, fix)) = self.unavailable() {
            return Err(Error::new(ErrorCode::BackendUnavailable, reason).with_fix(fix));
        }
        let native = spec.display;
        let before = displays::snapshot();
        let (handle, section, instance_id) = if sys::elevated() {
            let reader = sys::user_sid()
                .ok_or_else(|| Error::internal("could not read this process's user SID"))?;
            let (device, section, instance_id) =
                create_display(&spec.serial, &spec.name, native, &reader)?;
            (Handle::Own(device), section, instance_id)
        } else {
            let reply = broker::request(&broker::Request::DisplayCreate {
                serial: spec.serial.clone(),
                name: spec.name.clone(),
                mode: native,
            })?;
            let reply = broker::check(reply, "creating the display's device")?;
            let (Some(id), Some(section), Some(instance_id)) =
                (reply.id, reply.section, reply.instance_id)
            else {
                return Err(Error::internal(
                    "the broker created a display but did not say which",
                ));
            };
            (Handle::Brokered(Brokered(id)), section, instance_id)
        };
        let device = IddDevice {
            instance_id,
            section_name: section,
            native,
            device: Mutex::new(Some(handle)),
            mapping: Mutex::new(None),
            qpc_hz: qpc_frequency(),
        };
        if sys::wait_for(SECTION_TIMEOUT, || device.mapped().then_some(())).is_none() {
            let node = sys::node(&device.instance_id).map(|n| n.to_json());
            let _ = device.unplug();
            return Err(Error::internal("the display's device started but the driver never made its frame section")
                .with_details(json!({ "instance_id": device.instance_id, "section": device.section_name, "node": node, "driver_log": DRIVER_LOG })));
        }
        // Windows gives the new set of monitors the layout its database holds for it, which may
        // turn the user's monitors on or off, or move them: put theirs back, ours beside them.
        if let (Some(before), Some(ours)) = (before, device.display_id()) {
            match sys::wait_for(ACTIVE_TIMEOUT, || displays::active(&ours).then_some(())) {
                Some(()) => keep(&before, &ours, "plug"),
                None => not_shown("plug"),
            }
        }
        Ok(Box::new(device))
    }
}

/// How long Windows takes to show a new monitor, or stop showing a removed one.
const ACTIVE_TIMEOUT: Duration = Duration::from_secs(5);
/// How long after the change Windows may still apply its database's layout: `keep` looks
/// again once this has passed.
const SETTLE: Duration = Duration::from_millis(700);

/// Put the user's monitors back as `before` had them, once now and once after Windows settles;
/// a failure is the daemon log's, as the monitor itself was plugged or unplugged as asked.
fn keep(before: &displays::Snapshot, ours: &str, when: &str) {
    for _ in 0..2 {
        if let Err(e) = displays::keep_others(before, ours) {
            eprintln!(
                "idd {when}: putting the other displays back failed: {}",
                e.message
            );
            return;
        }
        std::thread::sleep(SETTLE);
    }
}

/// Windows had not finished showing ours (or taking it away) within [`ACTIVE_TIMEOUT`], so
/// [`keep`] never ran. One plug in five on Windows 11 26300 left a monitor the user had off
/// turned on, with nothing logged; this line tells that case apart from a failed `keep`.
fn not_shown(when: &str) {
    eprintln!("idd {when}: Windows did not change the display set within {ACTIVE_TIMEOUT:?}, so the other displays were left as Windows put them");
}

/// A unique part for a section name: this process and a counter, so names never repeat within
/// the machine's uptime for one daemon, nor between daemons.
fn nonce() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    (u64::from(std::process::id()) << 32) | NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Whether the driver package is in the driver store. Installing it (pnputil /add-driver) puts
/// it in `DriverStore\FileRepository\<inf name>_<arch>_<hash>`, which any user may list, so
/// this needs no elevation and no SetupAPI enumeration of every installed driver.
pub(crate) fn driver_installed() -> bool {
    let root = std::env::var_os("SystemRoot").map_or_else(
        || std::path::PathBuf::from(r"C:\Windows"),
        std::path::PathBuf::from,
    );
    let prefix = format!("{INF_NAME}_");
    std::fs::read_dir(root.join(r"System32\DriverStore\FileRepository"))
        .map(|dir| {
            dir.flatten().any(|e| {
                e.file_name()
                    .to_string_lossy()
                    .to_ascii_lowercase()
                    .starts_with(&prefix)
            })
        })
        .unwrap_or(false)
}

/// Whether this boot has test signing on: the boot options the loader applied, which any user
/// may read (bcdedit needs an administrator). The driver does not need it; teardown mentions
/// it to someone who turned it on for an older agent-hardware that said it did.
pub(crate) fn test_signing() -> bool {
    sys::reg_string(r"SYSTEM\CurrentControlSet\Control", "SystemStartOptions")
        .is_some_and(|s| s.to_ascii_uppercase().contains("TESTSIGNING"))
}

fn qpc_frequency() -> i64 {
    let mut hz = 0i64;
    // SAFETY: an out-parameter.
    let _ = unsafe { QueryPerformanceFrequency(&mut hz) };
    hz
}

fn qpc_now() -> i64 {
    let mut now = 0i64;
    // SAFETY: an out-parameter.
    let _ = unsafe { QueryPerformanceCounter(&mut now) };
    now
}

/// One device property, with the bytes it points at.
struct Property {
    key: DEVPROPKEY,
    kind: DEVPROPTYPE,
    data: Vec<u8>,
}

impl Property {
    fn key(pid: u32) -> DEVPROPKEY {
        DEVPROPKEY {
            fmtid: GUID::from_u128(spec::PROPERTY_SET),
            pid,
        }
    }

    fn binary(pid: u32, data: &[u8]) -> Self {
        Property {
            key: Self::key(pid),
            kind: DEVPROP_TYPE_BINARY,
            data: data.to_vec(),
        }
    }

    /// A NUL-terminated UTF-16 string, which DEVPROP_TYPE_STRING is.
    fn string(pid: u32, text: &str) -> Self {
        Property {
            key: Self::key(pid),
            kind: DEVPROP_TYPE_STRING,
            data: sys::wide(text)
                .iter()
                .flat_map(|c| c.to_le_bytes())
                .collect(),
        }
    }
}

/// Create a display's software device for the user whose SID is `reader`, and wait until
/// Windows has started it: its EDID and modes made from `native`, a fresh frame section name.
/// Returns the device, the section's name and the device's instance id. The broker calls this
/// for an unelevated daemon, with that daemon's user as the reader.
pub(crate) fn create_display(
    serial: &str,
    name: &str,
    native: DisplayMode,
    reader: &str,
) -> Result<(SwDevice, String, String)> {
    let edid = spec::edid(native, serial);
    let modes = spec::encode_modes(&spec::modes(native));
    let section = spec::section_name(serial, nonce());
    let instance = spec::instance_id(serial);
    let device = create_device(
        &instance,
        name,
        &[
            Property::binary(spec::PID_EDID, &edid),
            Property::binary(spec::PID_MODES, &modes),
            Property::string(spec::PID_SECTION, &section),
            Property::string(spec::PID_READER, reader),
        ],
    )?;
    Ok((device, section, format!(r"SWD\{ENUMERATOR}\{instance}")))
}

/// A display device this daemon holds: its own handle, or the broker's.
enum Handle {
    Own(#[allow(dead_code)] SwDevice),
    Brokered(#[allow(dead_code)] Brokered),
}

/// A display the broker created for this daemon, removed when dropped.
struct Brokered(u64);

impl Drop for Brokered {
    fn drop(&mut self) {
        // A broken connection took the device with it already.
        let _ = broker::request(&broker::Request::DisplayRemove { id: self.0 });
    }
}

/// The software device's handle. Closing it removes the device.
pub(crate) struct SwDevice(HSWDEVICE);

// SAFETY: an HSWDEVICE is an opaque handle cfgmgr32 accepts from any thread.
unsafe impl Send for SwDevice {}
unsafe impl Sync for SwDevice {}

impl Drop for SwDevice {
    fn drop(&mut self) {
        // SAFETY: the handle came from SwDeviceCreate and is closed once, here.
        unsafe { SwDeviceClose(self.0) };
    }
}

/// What the creation callback reports.
struct Created {
    result: Mutex<Option<HRESULT>>,
    done: Condvar,
}

unsafe extern "system" fn on_created(
    _device: HSWDEVICE,
    result: HRESULT,
    context: *const c_void,
    _instance: PCWSTR,
) {
    // SAFETY: `context` is the Arc<Created> create_device leaked for exactly this call.
    let created = unsafe { &*(context as *const Created) };
    *created.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
    created.done.notify_all();
}

/// Creates the software device and waits until Windows has installed and started it (or said
/// why not).
fn create_device(instance: &str, description: &str, properties: &[Property]) -> Result<SwDevice> {
    let props: Vec<DEVPROPERTY> = properties
        .iter()
        .map(|p| DEVPROPERTY {
            CompKey: DEVPROPCOMPKEY {
                Key: p.key,
                Store: DEVPROP_STORE_SYSTEM,
                LocaleName: PCWSTR::null(),
            },
            Type: p.kind,
            BufferSize: p.data.len() as u32,
            Buffer: p.data.as_ptr() as *mut c_void,
        })
        .collect();
    // A list of one, ended by an empty string: what a PZZWSTR is.
    let mut hardware_ids = sys::wide(HARDWARE_ID);
    hardware_ids.push(0);
    let (instance_w, description_w, enumerator, parent) = (
        sys::wide(instance),
        sys::wide(description),
        sys::wide(ENUMERATOR),
        sys::wide(r"HTREE\ROOT\0"),
    );
    let info = SW_DEVICE_CREATE_INFO {
        cbSize: std::mem::size_of::<SW_DEVICE_CREATE_INFO>() as u32,
        pszInstanceId: PCWSTR(instance_w.as_ptr()),
        pszzHardwareIds: PCWSTR(hardware_ids.as_ptr()),
        pszzCompatibleIds: PCWSTR::null(),
        pContainerId: std::ptr::null(),
        // Removable, so the device leaves with the handle instead of outliving the daemon;
        // silent, so no installation UI; driver required, so a missing or refused driver is a
        // failed create rather than a device with a yellow mark.
        CapabilityFlags: (SWDeviceCapabilitiesRemovable.0
            | SWDeviceCapabilitiesSilentInstall.0
            | SWDeviceCapabilitiesDriverRequired.0) as u32,
        pszDeviceDescription: PCWSTR(description_w.as_ptr()),
        pszDeviceLocation: PCWSTR::null(),
        pSecurityDescriptor: std::ptr::null(),
    };
    let created = Arc::new(Created {
        result: Mutex::new(None),
        done: Condvar::new(),
    });
    // The callback's reference. Leaked on purpose: Windows may call back after a timeout here,
    // and a few bytes a failed plug is the price of never freeing what it still points at.
    let context = Arc::into_raw(created.clone()) as *const c_void;
    // SAFETY: every buffer `info` and `props` point into outlives the call, which copies them.
    let handle = unsafe {
        SwDeviceCreate(
            PCWSTR(enumerator.as_ptr()),
            PCWSTR(parent.as_ptr()),
            &info,
            Some(&props),
            Some(on_created),
            Some(context),
        )
    }
    .map_err(|e| {
        if e.code() == E_ACCESSDENIED {
            Error::new(
                ErrorCode::PermissionDenied,
                "Windows refused to create the display's device: it needs an administrator",
            )
            .with_fix(ELEVATE_FIX)
        } else {
            Error::internal(format!("SwDeviceCreate: {e}"))
        }
    })?;
    let device = SwDevice(handle);
    let guard = created.result.lock().unwrap_or_else(|e| e.into_inner());
    let (guard, _) = created
        .done
        .wait_timeout_while(guard, CREATE_TIMEOUT, |r| r.is_none())
        .unwrap_or_else(|e| e.into_inner());
    match *guard {
        None => Err(Error::internal(format!(
            "the display's device was not installed within {}s",
            CREATE_TIMEOUT.as_secs()
        ))
        .unsafe_retry()),
        Some(r) if r.is_err() => Err(Error::new(
            ErrorCode::BackendUnavailable,
            format!(
                "Windows did not start the display's device: {}",
                r.message()
            ),
        )
        .with_fix(INSTALL_FIX)
        .with_details(json!({ "hresult": format!("{:#010x}", r.0), "driver_log": DRIVER_LOG }))),
        Some(_) => Ok(device),
    }
}

/// The driver's frame section, mapped read-only into the daemon.
struct Mapping {
    handle: HANDLE,
    base: MEMORY_MAPPED_VIEW_ADDRESS,
    view: section::View,
}

// SAFETY: the handle and the view are process-wide; reads go through `section::View`.
unsafe impl Send for Mapping {}
unsafe impl Sync for Mapping {}

impl Mapping {
    fn open(name: &str) -> Option<Mapping> {
        let wide = sys::wide(name);
        // SAFETY: plain Win32 calls; the view's length comes from VirtualQuery on the view
        // itself, so `View` never reads past what was mapped.
        unsafe {
            let handle = OpenFileMappingW(FILE_MAP_READ.0, false, PCWSTR(wide.as_ptr())).ok()?;
            let base = MapViewOfFile(handle, FILE_MAP_READ, 0, 0, 0);
            if base.Value.is_null() {
                let _ = CloseHandle(handle);
                return None;
            }
            let mut info = MEMORY_BASIC_INFORMATION::default();
            if VirtualQuery(
                Some(base.Value),
                &mut info,
                std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
            ) == 0
            {
                let _ = UnmapViewOfFile(base);
                let _ = CloseHandle(handle);
                return None;
            }
            let view = section::View::new(base.Value as *const u8, info.RegionSize);
            Some(Mapping { handle, base, view })
        }
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: mapped and opened in `open`, released once here.
        unsafe {
            let _ = UnmapViewOfFile(self.base);
            let _ = CloseHandle(self.handle);
        }
    }
}

struct IddDevice {
    instance_id: String,
    section_name: String,
    native: DisplayMode,
    device: Mutex<Option<Handle>>,
    /// Opened when the driver has made the section; the driver's header is complete only once
    /// its magic is written, which `section::View::header` checks.
    mapping: Mutex<Option<Mapping>>,
    qpc_hz: i64,
}

impl IddDevice {
    /// Whether the section is mapped and the driver has written its header, mapping it if it
    /// now exists.
    fn mapped(&self) -> bool {
        let mut mapping = self.mapping.lock().unwrap_or_else(|e| e.into_inner());
        if mapping.is_none() {
            *mapping = Mapping::open(&self.section_name);
        }
        mapping.as_ref().is_some_and(|m| m.view.header().is_some())
    }

    fn header(&self) -> Option<section::Header> {
        if !self.mapped() {
            return None;
        }
        self.mapping
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()?
            .view
            .header()
    }
}

/// Where Windows put the monitor on the desktop: its path in QueryDisplayConfig, found by the
/// adapter LUID and target id the driver got at arrival (target ids restart per adapter, so
/// only the pair names one display). `None` while it is not in the active topology.
fn display_path(adapter_luid: u64, target_id: u32) -> Option<Value> {
    // SAFETY: sized by GetDisplayConfigBufferSizes, then filled by QueryDisplayConfig, which
    // reports how many entries it wrote.
    unsafe {
        let (mut paths_len, mut modes_len) = (0u32, 0u32);
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut paths_len, &mut modes_len)
            != ERROR_SUCCESS
        {
            return None;
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); paths_len as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); modes_len as usize];
        if QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut paths_len,
            paths.as_mut_ptr(),
            &mut modes_len,
            modes.as_mut_ptr(),
            None,
        ) != ERROR_SUCCESS
        {
            return None;
        }
        let path = paths[..paths_len as usize].iter().find(|p| {
            let luid = p.targetInfo.adapterId;
            (luid.LowPart as u64 | ((luid.HighPart as u32 as u64) << 32)) == adapter_luid
                && p.targetInfo.id == target_id
        })?;
        let mut name = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
        name.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
        name.header.size = std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
        name.header.adapterId = path.sourceInfo.adapterId;
        name.header.id = path.sourceInfo.id;
        let gdi = (DisplayConfigGetDeviceInfo(&mut name.header) == 0).then(|| {
            let end = name
                .viewGdiDeviceName
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(name.viewGdiDeviceName.len());
            String::from_utf16_lossy(&name.viewGdiDeviceName[..end])
        });
        let index = path.sourceInfo.Anonymous.modeInfoIdx as usize;
        let source = modes[..modes_len as usize]
            .get(index)
            .filter(|m| m.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE)
            .map(|m| m.Anonymous.sourceMode);
        Some(json!({
            "gdi_name": gdi,
            "position": source.map(|s| [s.position.x, s.position.y]),
            "size": source.map(|s| [s.width, s.height]),
        }))
    }
}

impl Monitor for IddDevice {
    fn picture(&self) -> Option<Picture> {
        if !self.mapped() {
            return None;
        }
        let mapping = self.mapping.lock().unwrap_or_else(|e| e.into_inner());
        section::picture(&mapping.as_ref()?.view, qpc_now(), self.qpc_hz)
    }
}

impl Device for IddDevice {
    fn send(&self, _event: &InputEvent, state: &State) -> Result<()> {
        Err(Error::new(
            ErrorCode::WrongKind,
            format!("a {} takes no input events", state.kind().name()),
        ))
    }

    fn details(&self) -> Value {
        let header = self.header();
        let node = sys::node(&self.instance_id).map(|n| n.to_json());
        let path = header
            .as_ref()
            .filter(|h| h.adapter_luid != 0)
            .and_then(|h| display_path(h.adapter_luid, h.target_id));
        json!({
            "instance_id": self.instance_id,
            "node": node,
            "section": self.section_name,
            "adapter_luid": header.as_ref().map(|h| format!("{:#018x}", h.adapter_luid)),
            "target_id": header.as_ref().map(|h| h.target_id),
            // Where the desktop is on it: the GDI device name (\\.\DISPLAYn) other tools target,
            // and its rectangle in desktop coordinates.
            "display": path,
            "driver_log": DRIVER_LOG,
        })
    }

    fn observed(&self) -> Value {
        let Some(h) = self.header() else {
            return json!({ "native": self.native.name(), "section": false });
        };
        let picture_age = self
            .mapping
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(|m| {
                let frame = m.view.latest_frame(&h)?;
                let age = (self.qpc_hz > 0).then(|| {
                    ((qpc_now() - frame.qpc).max(0) as f64 * 1000.0 / self.qpc_hz as f64) as u64
                });
                Some((frame.update > h.updates_at_modeset, age, frame.rect))
            });
        let current = picture_age.filter(|(current, _, _)| *current);
        json!({
            "native": self.native.name(),
            "section": true,
            "mode": h.mode.map(|(w, hh)| format!("{w}x{hh}@{}", h.refresh_hz().map_or(0.0, f64::round))),
            // The OS put the monitor on an active path with a mode.
            "active": h.active,
            // The OS composes the desktop for it (a swapchain is assigned): not off or asleep.
            "on": h.on && h.mode.is_some(),
            "frames": h.frames,
            "updates": h.updates_since_modeset(),
            "ms_since_update": current.and_then(|(_, age, _)| age),
            "last_update_rect": current.map(|(_, _, rect)| rect),
            "modesets": h.modesets,
            "error": (h.last_error != 0).then(|| format!("{:#010x}", h.last_error as u32)),
        })
    }

    fn monitor(&self) -> Option<&dyn Monitor> {
        Some(self)
    }

    /// The monitor's path in the display topology, by the adapter and target the driver got at
    /// arrival; `None` until the driver has written them.
    fn display_id(&self) -> Option<String> {
        self.header()
            .filter(|h| h.adapter_luid != 0)
            .map(|h| crate::displays::id(h.adapter_luid, h.target_id))
    }

    fn unplug(&self) -> Result<()> {
        let ours = self.display_id();
        let before = ours.as_ref().and_then(|_| displays::snapshot());
        // Our view first, so the driver's teardown is the last reference to the section.
        self.mapping
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        self.device.lock().unwrap_or_else(|e| e.into_inner()).take();
        // As at plug: the set without ours gets its database layout, so the user's monitors
        // go back to how they were with ours still there.
        if let (Some(before), Some(ours)) = (before, ours) {
            match sys::wait_for(ACTIVE_TIMEOUT, || (!displays::active(&ours)).then_some(())) {
                Some(()) => keep(&before, &ours, "unplug"),
                None => not_shown("unplug"),
            }
        }
        Ok(())
    }
}
