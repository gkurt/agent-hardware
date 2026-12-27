//! `--via mf`: a camera as a Windows 11 Media Foundation virtual camera.
//!
//! `MFCreateVirtualCamera` (mfvirtualcamera.h, build 22000+) asks the Frame Server to publish
//! a software camera whose frames come from a custom media source, `agent-hardware-mfcam`'s
//! DLL. The Frame Server offers it to every app: the Camera app and Store apps (which see
//! only Frame Server cameras, where a DirectShow filter is invisible) as well as desktop apps
//! through Media Foundation and DirectShow.
//!
//! Per camera:
//!
//! 1. claim a slot: create the slot's frame file in the registered directory
//!    ([`agent_hardware_mfcam::section`]); the slot's CLSID is the camera's source;
//! 2. start a thread that publishes the newest frame into the file at the camera's frame rate,
//!    repeating a still picture as a camera pointed at a still scene does (the steady
//!    counter is also how the source knows the daemon is alive);
//! 3. on that thread, `MFCreateVirtualCamera(SoftwareCameraSource, Session, CurrentUser,
//!    name, "{slot clsid}")` and `IMFVirtualCamera::Start`. Session lifetime means the camera
//!    goes when the object is shut down or the daemon dies; CurrentUser needs no
//!    administrator (only AllUsers does, per the function's docs).
//!
//! Unplug removes and shuts the camera down, stops the thread and closes the frame file,
//! which deletes it.
//!
//! What needs an administrator, once per machine: registering the source's slot CLSIDs under
//! HKLM, with the DLL where LocalService can read it (`register.ps1` in
//! `agent-hardware-mfcam`; see that crate's docs for why HKLM). `status` reports the backend
//! unavailable, with that fix, until it is done.

use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use agent_hardware_core::{
    Backend, BackendStatus, Device, DeviceKind, Error, ErrorCode, Frame, InputEvent, Pattern,
    PlugSpec, Result, State, Via, VideoFormat, VideoSink,
};
use agent_hardware_mfcam::registration::{self, Registered};
use agent_hardware_mfcam::section::{Geometry, Writer};
use agent_hardware_mfcam::{braced, clsid, SLOTS};
use serde_json::{json, Value};
use windows::core::{implement, w, Interface, GUID, HRESULT, PCWSTR, PWSTR};
use windows::Win32::Foundation::{E_ACCESSDENIED, E_NOTIMPL};
use windows::Win32::Media::MediaFoundation::{
    IMFAsyncCallback, IMFAsyncCallback_Impl, IMFAsyncResult, IMFMediaEvent, IMFVirtualCamera,
    MEError, MEExtendedType, MFShutdown, MFStartup, MFVirtualCameraAccess,
    MFVirtualCameraAccess_CurrentUser, MFVirtualCameraLifetime, MFVirtualCameraLifetime_Session,
    MFVirtualCameraType, MFVirtualCameraType_SoftwareCameraSource, MFSTARTUP_FULL,
    MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK,
    MF_FRAMESERVER_VCAMEVENT_EXTENDED_CUSTOM_EVENT,
    MF_FRAMESERVER_VCAMEVENT_EXTENDED_PIPELINE_SHUTDOWN,
    MF_FRAMESERVER_VCAMEVENT_EXTENDED_SOURCE_INITIALIZE,
    MF_FRAMESERVER_VCAMEVENT_EXTENDED_SOURCE_START, MF_FRAMESERVER_VCAMEVENT_EXTENDED_SOURCE_STOP,
    MF_FRAMESERVER_VCAMEVENT_EXTENDED_SOURCE_UNINITIALIZE, MF_VERSION,
};
use windows::Win32::System::Com::{
    CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_MULTITHREADED,
};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};

/// The first Windows 11 build, where mfvirtualcamera.h's API begins.
const MIN_BUILD: u32 = 22000;

/// How long `IMFVirtualCamera::Start` may take: the Frame Server activates the source and
/// builds the camera's sensor group before it returns.
const START_TIMEOUT: Duration = Duration::from_secs(20);

const FIX_REGISTER: &str =
    "run `agent-hardware setup` from an elevated PowerShell: it copies agent_hardware_mfcam.dll \
     (beside agent-hardware.exe) under Program Files and registers it for the Frame Server";

/// `MFCreateVirtualCamera`, looked up at run time: mfsensorgroup.dll exports it only from
/// Windows 11, and a static import would stop the whole binary from loading on Windows 10.
type CreateVirtualCamera = unsafe extern "system" fn(
    MFVirtualCameraType,
    MFVirtualCameraLifetime,
    MFVirtualCameraAccess,
    PCWSTR,
    PCWSTR,
    *const GUID,
    u32,
    *mut *mut c_void,
) -> HRESULT;

fn create_virtual_camera() -> Option<CreateVirtualCamera> {
    unsafe {
        let module =
            LoadLibraryExW(w!("mfsensorgroup.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
        let proc = GetProcAddress(module, windows::core::s!("MFCreateVirtualCamera"))?;
        // The module stays loaded for the process's life: the pointer must stay valid.
        Some(std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            CreateVirtualCamera,
        >(proc))
    }
}

/// The OS build, from the registry (`GetVersionEx` is shimmed by the manifest).
fn build() -> u32 {
    let key: Vec<u16> = "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\0"
        .encode_utf16()
        .collect();
    let mut buf = [0u16; 32];
    let mut len = (buf.len() * 2) as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(key.as_ptr()),
            w!("CurrentBuildNumber"),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut len),
        )
    };
    if status.is_err() {
        return 0;
    }
    let text = buf.split(|&c| c == 0).next().unwrap_or_default();
    String::from_utf16_lossy(text).trim().parse().unwrap_or(0)
}

/// Whether the backend can plug a camera here, and if not, why and what to do.
fn probe() -> std::result::Result<(Registered, CreateVirtualCamera), (String, Option<String>)> {
    let build = build();
    if build < MIN_BUILD {
        return Err((format!("Media Foundation virtual cameras need Windows 11 (build {MIN_BUILD}+); this is build {build}"), None));
    }
    let create = create_virtual_camera().ok_or_else(|| {
        (
            "mfsensorgroup.dll has no MFCreateVirtualCamera".to_string(),
            None,
        )
    })?;
    let registered = registration::check_registered()
        .map_err(|reason| (reason, Some(FIX_REGISTER.to_string())))?;
    Ok((registered, create))
}

pub struct MfBackend;

impl MfBackend {
    pub fn new() -> Self {
        MfBackend
    }
}

/// Whether this machine can make an mf camera: Windows 11 and the source DLL registered.
pub(crate) fn registered() -> bool {
    probe().is_ok()
}

/// Whether this Windows has virtual cameras (Windows 11).
pub(crate) fn windows_11() -> bool {
    build() >= MIN_BUILD
}

/// The DLL the camera slots are registered to, if they are, completely.
pub(crate) fn registered_dll() -> Option<std::path::PathBuf> {
    registration::check_registered().ok().map(|r| r.dll)
}

impl Backend for MfBackend {
    fn via(&self) -> Via {
        Via::Mf
    }

    fn kinds(&self) -> &'static [DeviceKind] {
        &[DeviceKind::Camera]
    }

    fn status(&self) -> BackendStatus {
        let (available, reason, fix) = match probe() {
            Ok(_) => (true, None, None),
            Err((reason, fix)) => (false, Some(reason), fix),
        };
        BackendStatus {
            via: Via::Mf,
            available,
            kinds: self.kinds().to_vec(),
            reason,
            fix,
        }
    }

    fn plug(&self, spec: &PlugSpec) -> Result<Box<dyn Device>> {
        match spec.kind {
            DeviceKind::Camera => Ok(Box::new(MfCamera::plug(spec)?)),
            DeviceKind::Keyboard
            | DeviceKind::Mouse
            | DeviceKind::Gamepad
            | DeviceKind::Microphone
            | DeviceKind::Speaker
            | DeviceKind::Storage
            | DeviceKind::Serial
            | DeviceKind::Touchscreen
            | DeviceKind::Pen
            | DeviceKind::SecurityKey
            | DeviceKind::Gps
            | DeviceKind::Sensors
            | DeviceKind::Battery
            | DeviceKind::Smartcard
            | DeviceKind::Display
            | DeviceKind::Headset
            | DeviceKind::Printer
            | DeviceKind::Midi
            | DeviceKind::Scanner
            | DeviceKind::Printer3d
            | DeviceKind::Network
            | DeviceKind::Bluetooth
            | DeviceKind::Ble => Err(Error::new(
                ErrorCode::Unsupported,
                format!(
                    "a Media Foundation virtual camera cannot be a {}",
                    spec.kind.name()
                ),
            )),
        }
    }
}

/// What the camera shows.
enum Source {
    Pattern(Pattern),
    Frame(Frame),
}

/// The Frame Server's notifications about the camera (`IMFVirtualCamera::Start`'s callback).
#[derive(Default)]
struct Events {
    last: Option<&'static str>,
    initialized: u64,
    started: u64,
    stopped: u64,
    errors: u64,
}

/// What the publishing thread and the device share.
struct Shared {
    format: VideoFormat,
    source: Mutex<Source>,
    stop: AtomicBool,
    events: Mutex<Events>,
}

impl Shared {
    fn source(&self) -> MutexGuard<'_, Source> {
        self.source.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn events(&self) -> MutexGuard<'_, Events> {
        self.events.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Receives the Frame Server's virtual-camera events. The docs say the callback "may be
/// invoked with a IMFMediaEvent" without saying where it rides, so both the result's state
/// and its object are looked at.
#[implement(IMFAsyncCallback)]
struct Callback(Arc<Shared>);

impl IMFAsyncCallback_Impl for Callback_Impl {
    fn GetParameters(&self, _flags: *mut u32, _queue: *mut u32) -> windows::core::Result<()> {
        // E_NOTIMPL means the defaults: the standard work queue, no flags.
        Err(E_NOTIMPL.into())
    }

    fn Invoke(&self, result: Option<&IMFAsyncResult>) -> windows::core::Result<()> {
        let Some(result) = result else { return Ok(()) };
        let event = unsafe {
            result
                .GetState()
                .ok()
                .and_then(|s| s.cast::<IMFMediaEvent>().ok())
        }
        .or_else(|| unsafe {
            result
                .GetObject()
                .ok()
                .and_then(|o| o.cast::<IMFMediaEvent>().ok())
        });
        let Some(event) = event else { return Ok(()) };
        let mut events = self.0.events();
        let kind = unsafe { event.GetType() }.unwrap_or(0);
        if kind == MEError.0 as u32 {
            events.errors += 1;
            events.last = Some("error");
        } else if kind == MEExtendedType.0 as u32 {
            let extended = unsafe { event.GetExtendedType() }.unwrap_or_default();
            let name = match extended {
                g if g == MF_FRAMESERVER_VCAMEVENT_EXTENDED_SOURCE_INITIALIZE => {
                    events.initialized += 1;
                    "source_initialize"
                }
                g if g == MF_FRAMESERVER_VCAMEVENT_EXTENDED_SOURCE_START => {
                    events.started += 1;
                    "source_start"
                }
                g if g == MF_FRAMESERVER_VCAMEVENT_EXTENDED_SOURCE_STOP => {
                    events.stopped += 1;
                    "source_stop"
                }
                g if g == MF_FRAMESERVER_VCAMEVENT_EXTENDED_SOURCE_UNINITIALIZE => {
                    "source_uninitialize"
                }
                g if g == MF_FRAMESERVER_VCAMEVENT_EXTENDED_PIPELINE_SHUTDOWN => {
                    "pipeline_shutdown"
                }
                g if g == MF_FRAMESERVER_VCAMEVENT_EXTENDED_CUSTOM_EVENT => "custom",
                _ => "unknown",
            };
            events.last = Some(name);
        }
        Ok(())
    }
}

/// What the camera thread reports once the camera exists.
struct Started {
    symbolic_link: Option<String>,
}

pub struct MfCamera {
    slot: u32,
    name: String,
    dll: PathBuf,
    frames: PathBuf,
    symbolic_link: Option<String>,
    shared: Arc<Shared>,
    writer: Arc<Writer>,
    thread: Mutex<Option<JoinHandle<()>>>,
    unplugged: AtomicBool,
}

impl MfCamera {
    fn plug(spec: &PlugSpec) -> Result<Self> {
        let (registered, create) = probe().map_err(|(reason, fix)| {
            let e = Error::new(ErrorCode::BackendUnavailable, reason);
            match fix {
                Some(fix) => e.with_fix(fix),
                None => e,
            }
        })?;
        let f = spec.video;
        let geometry = Geometry {
            width: f.width as u32,
            height: f.height as u32,
            fps: f.fps as u32,
        };
        let (slot, writer) =
            Writer::claim(&registered.frames, SLOTS, geometry).map_err(|e| match e.kind() {
                std::io::ErrorKind::AlreadyExists => Error::new(
                    ErrorCode::BackendUnavailable,
                    format!("all {SLOTS} virtual camera slots are in use"),
                )
                .with_fix("unplug another mf camera"),
                _ => Error::from_io("create the camera's frame file", &e),
            })?;
        let writer = Arc::new(writer);
        let shared = Arc::new(Shared {
            format: f,
            source: Mutex::new(Source::Pattern(Pattern::Bars)),
            stop: AtomicBool::new(false),
            events: Mutex::new(Events::default()),
        });

        let (tx, rx) = mpsc::channel();
        let thread = {
            let (shared, writer, name) = (shared.clone(), writer.clone(), spec.name.clone());
            std::thread::Builder::new()
                .name(format!("mf-{}", spec.id))
                .spawn(move || run(create, slot, &name, &shared, &writer, tx))
                .map_err(|e| Error::from_io("start the camera's thread", &e))?
        };
        let started = match rx.recv_timeout(START_TIMEOUT) {
            Ok(Ok(started)) => started,
            Ok(Err(e)) => {
                let _ = thread.join();
                return Err(e);
            }
            Err(_) => {
                // The thread still owns the camera; telling it to stop removes whatever Start
                // left behind once Start returns.
                shared.stop.store(true, Ordering::Release);
                return Err(Error::new(
                    ErrorCode::Timeout,
                    format!(
                        "IMFVirtualCamera::Start did not return within {}s",
                        START_TIMEOUT.as_secs()
                    ),
                ));
            }
        };
        Ok(MfCamera {
            slot,
            name: spec.name.clone(),
            dll: registered.dll,
            frames: writer.path().to_path_buf(),
            symbolic_link: started.symbolic_link,
            shared,
            writer,
            thread: Mutex::new(Some(thread)),
            unplugged: AtomicBool::new(false),
        })
    }

    fn stop(&self) {
        if self.unplugged.swap(true, Ordering::AcqRel) {
            return;
        }
        self.shared.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = thread.join();
        }
    }
}

/// The camera's thread: Media Foundation and the virtual camera live and die on it, in its
/// own multithreaded apartment, whatever thread the daemon plugged from.
fn run(
    create: CreateVirtualCamera,
    slot: u32,
    name: &str,
    shared: &Arc<Shared>,
    writer: &Writer,
    tx: mpsc::Sender<Result<Started>>,
) {
    // A first frame before the camera exists: an app that opens it at once sees the picture.
    publish_one(shared, writer, 0);
    let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    if let Err(e) = unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL) } {
        let _ = tx.send(Err(Error::internal(format!("MFStartup: {e}"))));
        if com.is_ok() {
            unsafe { CoUninitialize() };
        }
        return;
    }
    let camera = unsafe { start(create, slot, name, shared) };
    let camera = match camera {
        Ok((camera, started)) => {
            let _ = tx.send(Ok(started));
            Some(camera)
        }
        Err(e) => {
            let _ = tx.send(Err(e));
            None
        }
    };
    if let Some(camera) = camera {
        publish(shared, writer);
        unsafe {
            // Remove takes it out of enumeration now; Shutdown releases the pipeline. A
            // session camera would go with the object anyway, but not before apps had
            // another chance to open it.
            let _ = camera.Remove();
            let _ = camera.Shutdown();
        }
    }
    unsafe {
        let _ = MFShutdown();
        if com.is_ok() {
            CoUninitialize();
        }
    }
}

unsafe fn start(
    create: CreateVirtualCamera,
    slot: u32,
    name: &str,
    shared: &Arc<Shared>,
) -> Result<(IMFVirtualCamera, Started)> {
    let name: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let source: Vec<u16> = braced(&clsid(slot))
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut raw = std::ptr::null_mut();
    // No categories: the default set, video camera, video and capture, which is what a
    // webcam is listed under and what a standard user may ask for.
    let hr = create(
        MFVirtualCameraType_SoftwareCameraSource,
        MFVirtualCameraLifetime_Session,
        MFVirtualCameraAccess_CurrentUser,
        PCWSTR(name.as_ptr()),
        PCWSTR(source.as_ptr()),
        std::ptr::null(),
        0,
        &mut raw,
    );
    if hr == E_ACCESSDENIED {
        return Err(Error::new(ErrorCode::PermissionDenied, "MFCreateVirtualCamera was denied: camera access is off for desktop apps")
            .with_fix("Settings > Privacy & security > Camera: turn on camera access and \"Let desktop apps access your camera\""));
    }
    if hr.is_err() || raw.is_null() {
        return Err(Error::internal(format!(
            "MFCreateVirtualCamera: {}",
            windows::core::Error::from(hr)
        )));
    }
    let camera = IMFVirtualCamera::from_raw(raw);
    let callback: IMFAsyncCallback = Callback(shared.clone()).into();
    if let Err(e) = camera.Start(&callback) {
        let _ = camera.Shutdown();
        let e = if e.code() == E_ACCESSDENIED {
            // VCamSample's README: Start is denied when the Frame Server cannot read the DLL,
            // as when it lies in a user's profile.
            Error::new(ErrorCode::PermissionDenied, format!("IMFVirtualCamera::Start was denied: {e}"))
                .with_fix("register the DLL under Program Files (`agent-hardware setup`, elevated, does), and check camera privacy settings")
        } else {
            Error::internal(format!("IMFVirtualCamera::Start: {e}"))
        };
        return Err(e);
    }
    Ok((
        camera.clone(),
        Started {
            symbolic_link: symbolic_link(&camera),
        },
    ))
}

/// The camera's device interface path, which `Start` puts in the object's attributes.
unsafe fn symbolic_link(camera: &IMFVirtualCamera) -> Option<String> {
    let mut text = PWSTR::null();
    let mut len = 0u32;
    camera
        .GetAllocatedString(
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK,
            &mut text,
            &mut len,
        )
        .ok()?;
    let link = text.to_string().ok();
    CoTaskMemFree(Some(text.0 as *const c_void));
    link
}

/// Frame `n` of what the camera shows.
fn frame(shared: &Shared, n: u64, cached: &mut Option<(Pattern, Frame)>) -> Frame {
    let format = shared.format;
    match &*shared.source() {
        Source::Frame(frame) => frame.clone(),
        Source::Pattern(Pattern::Bars) => Arc::new(Pattern::Bars.render(format, n)),
        Source::Pattern(p @ Pattern::Color(_)) => match cached {
            Some((q, frame)) if q == p => frame.clone(),
            _ => {
                let frame = Arc::new(p.render(format, n));
                *cached = Some((*p, frame.clone()));
                frame
            }
        },
    }
}

fn publish_one(shared: &Shared, writer: &Writer, n: u64) {
    writer.publish(&frame(shared, n, &mut None));
}

/// Publish the newest frame at the camera's rate until stopped. A pattern renders frame `n`
/// (so `bars` moves); a still frame is published again unchanged, which is what tells the
/// source the daemon is still here.
fn publish(shared: &Shared, writer: &Writer) {
    let fps = shared.format.fps.max(1) as u64;
    let started = Instant::now();
    let mut cached = None;
    let mut n = 0u64;
    while !shared.stop.load(Ordering::Acquire) {
        writer.publish(&frame(shared, n, &mut cached));
        n += 1;
        if let Some(nap) =
            Duration::from_nanos(n * 1_000_000_000 / fps).checked_sub(started.elapsed())
        {
            std::thread::sleep(nap);
        }
    }
}

impl VideoSink for MfCamera {
    fn format(&self) -> VideoFormat {
        self.shared.format
    }

    fn show_pattern(&self, pattern: Pattern) {
        *self.shared.source() = Source::Pattern(pattern);
    }

    fn show_frame(&self, frame: Frame) {
        debug_assert_eq!(frame.len(), self.shared.format.frame_len());
        *self.shared.source() = Source::Frame(frame);
    }
}

impl Device for MfCamera {
    fn send(&self, _event: &InputEvent, _state: &State) -> Result<()> {
        Err(Error::new(
            ErrorCode::WrongKind,
            "this device takes no input events",
        ))
    }

    fn details(&self) -> Value {
        json!({
            "clsid": braced(&clsid(self.slot)),
            "slot": self.slot,
            // The Frame Server appends "Windows Virtual Camera" to this in app menus.
            "friendly_name": self.name,
            "symbolic_link": self.symbolic_link,
            "frames": self.frames.display().to_string(),
            "dll": self.dll.display().to_string(),
        })
    }

    fn observed(&self) -> Value {
        let seen = self.writer.observed();
        let f = self.shared.format;
        let events = self.shared.events();
        json!({
            "streaming": seen.streaming,
            "format": seen.subtype.map(|s| format!("{} {}x{}@{}", s.name(), f.width, f.height, f.fps)),
            "source_pid": (seen.source_pid != 0).then_some(seen.source_pid),
            "frames_delivered": seen.delivered,
            "frames_published": self.writer.published(),
            "frame_server": {
                "last_event": events.last,
                "source_initialized": events.initialized,
                "source_started": events.started,
                "source_stopped": events.stopped,
                "errors": events.errors,
            },
        })
    }

    fn video(&self) -> Option<&dyn VideoSink> {
        Some(self)
    }

    fn unplug(&self) -> Result<()> {
        self.stop();
        Ok(())
    }
}

impl Drop for MfCamera {
    fn drop(&mut self) {
        self.stop();
    }
}
