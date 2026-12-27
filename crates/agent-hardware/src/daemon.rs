//! The session daemon: owns the devices, applies every event to their state, and answers one
//! [`Request`] per connection on a Unix socket (Windows: a named pipe) only this user can
//! open.

use crate::gesture::{self, FRAME};
use crate::{ble, capture, disk, feed, host, midi, net, paths, serial, timeline, vm};
use agent_hardware_core::{
    battery_kinds, check_card_pin, chosen_roles, parse_bytes, parse_combo, parse_coord,
    parse_signals, pem_or_der, plan_arrangement, plan_layout_restore, plan_restore, point,
    ula_prefix, AudioDefaultChange, AudioDirection, AudioRole, Backend, BatteryState, BleCommand,
    CardAlgorithm, CardSpec, CriticalPolicy, Device, DeviceKind, DiskSpec, DisplayChange,
    DisplayLayout, DisplayMode, EarSide, EarState, EarbudsSpec, Envelope, Error, ErrorCode, Fix,
    GamepadButton, GamepadModel, GpsState, HeadsetButton, HostSettings, InputEvent, Internet, Io,
    IpMode, JobState, Key, KeySpec, Keymap, Layout, Mac, MidiMessage, MidiPort, MidiState, Motion,
    MouseButton, NetworkArgs, NetworkSpec, NetworkState, PairingConfig, Pattern, PenState,
    Peripheral, PlacementArgs, PlugSpec, Point, PresenceMode, Printer3d, PrinterState, Readings,
    Request, Restore, Result, RouteMode, ScannerState, Sensor, Sound, State, Stick, Subnet, Tray,
    Trigger, Via, VideoFormat, VideoSink, Wear, DEFAULT_CARD_PIN, MAX_TOUCHES, PAD_TOUCHES,
    VERSION,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::Notify;

/// With no devices plugged and no requests, the daemon exits after this long.
const IDLE_EXIT: Duration = Duration::from_secs(10 * 60);
const MAX_REQUEST: usize = 1024 * 1024;
/// How long `plug --default` waits for the OS's sound system to list a new USB microphone or
/// speaker: Windows installs its endpoint a few seconds after enumeration.
const USB_ENDPOINT_WAIT: Duration = Duration::from_secs(10);

pub fn run(session: &str) -> i32 {
    if let Err(e) = paths::validate_session(session) {
        eprintln!("{e}");
        return 2;
    }
    // The devices answer the OS on threads of their own. A request may block its thread on the
    // OS, which may in turn be waiting for a device: asking Windows for a USB stick's drive
    // letter waits for its disk. Were both on one runtime, the device's task could be queued
    // behind the blocked request, and neither would ever go on.
    let runtime = || {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
    };
    let (rt, devices) = match runtime().and_then(|rt| Ok((rt, runtime()?))) {
        Ok(both) => both,
        Err(e) => {
            eprintln!("starting the runtime: {e}");
            return 1;
        }
    };
    let session = session.to_string();
    let device_rt = devices.handle().clone();
    let served = move || rt.block_on(serve(session, device_rt));
    // macOS: the main thread runs the CFRunLoop that keeps CoreGraphics' view of the displays
    // current, so the server runs beside it.
    #[cfg(target_os = "macos")]
    let served = agent_hardware_macos::with_main_run_loop(served);
    #[cfg(not(target_os = "macos"))]
    let served = served();
    match served {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("daemon: {e}");
            1
        }
    }
}

struct Slot {
    id: String,
    kind: DeviceKind,
    via: Via,
    name: String,
    device: Box<dyn Device>,
    state: Mutex<State>,
    /// Serializes multi-event actions (a tap, a typed string) on one device.
    sequence: tokio::sync::Mutex<()>,
    /// Makes a MIDI device's readers (`read`, `expect`) take turns, so each message is
    /// reported once. It is apart from `sequence`, so a `midi` or `play` goes through while an
    /// `expect` waits, and an `expect` waits while a `play` plays.
    reading: tokio::sync::Mutex<()>,
    /// A camera's running video decoder.
    feeding: Mutex<Option<feed::Feeding>>,
    /// A display's running recording.
    filming: Mutex<Option<capture::Filming>>,
    /// A storage device's disk image (a temporary one goes when the slot does).
    image: Option<disk::Image>,
    /// The VM the device is plugged into, if not the host.
    vm: Option<String>,
    /// Why the device may not work as expected here (its backend's caveat).
    warning: Option<String>,
    /// The USB serial it was plugged with, by which the OS's sound system names a USB
    /// microphone or speaker.
    serial: String,
    /// The defaults this daemon made it, with what they replaced, until put back.
    defaults: Mutex<Vec<AudioDefaultChange>>,
    /// Where placing a display put the user's displays, and where they were, until put back.
    layout: Mutex<Option<DisplayChange>>,
    /// A BLE peripheral's adapter, whose unplugging takes it too.
    adapter: Option<String>,
}

impl feed::AsVideo for Slot {
    fn as_video(&self) -> Option<&dyn VideoSink> {
        self.device.video()
    }
}

impl Slot {
    /// Stop any feed or recording, then remove the device from the OS.
    fn unplug(&self) -> Result<()> {
        self.feeding
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        // The recording thread holds the slot; ending it here lets the slot go.
        self.filming
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        self.device.unplug()
    }
}

struct Hub {
    session: String,
    backends: Vec<Arc<dyn Backend>>,
    /// The runtime that devices answer the OS on, apart from the requests' (see `run`).
    device_rt: tokio::runtime::Handle,
    devices: Mutex<BTreeMap<String, Arc<Slot>>>,
    vms: Mutex<BTreeMap<String, Arc<vm::Vm>>>,
    last_activity: Mutex<Instant>,
    shutdown: Notify,
    timeline: Mutex<timeline::Timeline>,
    /// This OS's host settings, if it has any.
    host: Option<Arc<dyn HostSettings>>,
    /// Every default this daemon set, put back or not, so putting one back can see past
    /// endpoints of ours that are gone.
    audio_history: Mutex<Vec<AudioDefaultChange>>,
}

/// Sample every device's `observed` into the timeline until the daemon goes.
fn sample_forever(hub: std::sync::Weak<Hub>) {
    loop {
        std::thread::sleep(timeline::PERIOD);
        let Some(hub) = hub.upgrade() else { return };
        let slots: Vec<Arc<Slot>> = hub.lock().values().cloned().collect();
        let observed = slots
            .iter()
            .map(|s| (s.id.clone(), s.device.observed()))
            .collect();
        hub.timeline().sample(observed);
    }
}

async fn serve(session: String, device_rt: tokio::runtime::Handle) -> std::io::Result<()> {
    paths::ensure_runtime_dir()?;
    let Some(mut listener) = listen::Listener::bind(&session).await? else {
        eprintln!("a daemon is already serving session '{session}'");
        return Ok(());
    };
    eprintln!(
        "agent-hardware {VERSION} daemon for session '{session}' (pid {})",
        std::process::id()
    );

    let hub = Arc::new(Hub {
        session,
        backends: backends(&device_rt),
        device_rt,
        devices: Mutex::new(BTreeMap::new()),
        vms: Mutex::new(BTreeMap::new()),
        last_activity: Mutex::new(Instant::now()),
        shutdown: Notify::new(),
        timeline: Mutex::new(timeline::Timeline::default()),
        host: host::settings(),
        audio_history: Mutex::new(Vec::new()),
    });
    // Before any request: put back what a daemon that died left changed.
    if let Some(settings) = hub.host.clone() {
        let recovered = tokio::task::spawn_blocking(move || host::recover(settings.as_ref()))
            .await
            .unwrap_or_default();
        for line in recovered {
            eprintln!("host settings left by a daemon that is gone: {line}");
        }
    }
    let weak = Arc::downgrade(&hub);
    std::thread::Builder::new()
        .name("timeline".into())
        .spawn(move || sample_forever(weak))?;

    let mut terminate = listen::terminate()?;
    let mut idle = tokio::time::interval(Duration::from_secs(30));
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let Ok(stream) = accepted else { continue };
                let hub = hub.clone();
                tokio::spawn(async move { hub.connection(stream).await });
            }
            _ = hub.shutdown.notified() => break,
            _ = terminate.recv() => break,
            _ = tokio::signal::ctrl_c() => break,
            _ = idle.tick() => {
                let quiet = hub.last_activity.lock().unwrap_or_else(|e| e.into_inner()).elapsed() >= IDLE_EXIT;
                if quiet && hub.lock().is_empty() && hub.vms().is_empty() {
                    eprintln!("idle with no devices or VMs; exiting");
                    break;
                }
            }
        }
    }
    let (unplugged, restored) = hub.unplug_all();
    let vms = hub.stop_vms(None);
    eprintln!("stopped; unplugged {unplugged:?}; powered off {vms:?}");
    for r in restored {
        eprintln!("host setting: {r}");
    }
    listener.close();
    Ok(())
}

/// Where requests come in: a Unix socket, 0600, or on Windows a named pipe whose DACL admits
/// only this user and which refuses clients from other machines.
#[cfg(unix)]
mod listen {
    use crate::paths;
    use tokio::net::{UnixListener, UnixStream};

    pub struct Listener {
        listener: UnixListener,
        socket: std::path::PathBuf,
    }

    impl Listener {
        /// `None` if another daemon already serves the session.
        pub async fn bind(session: &str) -> std::io::Result<Option<Listener>> {
            let socket = paths::socket(session);
            if UnixStream::connect(&socket).await.is_ok() {
                return Ok(None);
            }
            let _ = std::fs::remove_file(&socket);
            let listener = UnixListener::bind(&socket)?;
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;
            }
            Ok(Some(Listener { listener, socket }))
        }

        pub async fn accept(&mut self) -> std::io::Result<UnixStream> {
            self.listener.accept().await.map(|(s, _)| s)
        }

        pub fn close(self) {
            let _ = std::fs::remove_file(&self.socket);
        }
    }

    /// SIGTERM, as `kill` and service managers send.
    pub fn terminate() -> std::io::Result<tokio::signal::unix::Signal> {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    }
}

#[cfg(windows)]
mod listen {
    use crate::paths;
    use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, LocalFree, HANDLE, HLOCAL};
    use windows::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        SDDL_REVISION_1,
    };
    use windows::Win32::Security::{
        GetTokenInformation, TokenUser, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY,
        TOKEN_USER,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    pub struct Listener {
        name: String,
        next: NamedPipeServer,
        security: Security,
    }

    /// A security descriptor allowing only the daemon's own user (SDDL `D:P(A;;GA;;;<sid>)`:
    /// a protected DACL with one allow-all entry), kept while pipe instances are made from
    /// it. The default pipe DACL would also give Everyone read access.
    struct Security(PSECURITY_DESCRIPTOR);

    // SAFETY: the descriptor is memory owned by this value, only read when a pipe instance is
    // created.
    unsafe impl Send for Security {}
    unsafe impl Sync for Security {}

    impl Drop for Security {
        fn drop(&mut self) {
            // SAFETY: allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW.
            unsafe {
                let _ = LocalFree(HLOCAL(self.0 .0));
            }
        }
    }

    fn user_sid() -> std::io::Result<String> {
        // SAFETY: token queries on our own process with a buffer sized by the first call; the
        // handle and the string are freed before returning.
        unsafe {
            let mut token = HANDLE::default();
            OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)?;
            let mut len = 0u32;
            let _ = GetTokenInformation(token, TokenUser, None, 0, &mut len);
            let mut buf = vec![0u64; (len as usize).div_ceil(8)];
            let got = GetTokenInformation(
                token,
                TokenUser,
                Some(buf.as_mut_ptr().cast()),
                len,
                &mut len,
            );
            let _ = CloseHandle(token);
            got?;
            let user = &*(buf.as_ptr() as *const TOKEN_USER);
            let mut text = windows::core::PWSTR::null();
            ConvertSidToStringSidW(user.User.Sid, &mut text)?;
            let sid = text
                .to_string()
                .map_err(|e| std::io::Error::other(e.to_string()));
            let _ = LocalFree(HLOCAL(text.0.cast()));
            sid
        }
    }

    fn security() -> std::io::Result<Security> {
        let sddl: Vec<u16> = format!("D:P(A;;GA;;;{})", user_sid()?)
            .encode_utf16()
            .chain(Some(0))
            .collect();
        let mut sd = PSECURITY_DESCRIPTOR::default();
        // SAFETY: `sddl` is NUL-terminated; the descriptor is freed by `Security`'s drop.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(sddl.as_ptr()),
                SDDL_REVISION_1,
                &mut sd,
                None,
            )?
        };
        Ok(Security(sd))
    }

    fn instance(name: &str, security: &Security, first: bool) -> std::io::Result<NamedPipeServer> {
        let mut attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: security.0 .0,
            bInheritHandle: false.into(),
        };
        // SAFETY: `attributes` and the descriptor it points to outlive the call.
        unsafe {
            ServerOptions::new()
                .first_pipe_instance(first)
                .reject_remote_clients(true)
                .create_with_security_attributes_raw(
                    name,
                    &mut attributes as *mut _ as *mut std::ffi::c_void,
                )
        }
    }

    impl Listener {
        /// `None` if another daemon already serves the session: it holds the first instance.
        pub async fn bind(session: &str) -> std::io::Result<Option<Listener>> {
            let name = paths::pipe(session);
            let security = security()?;
            let next = match instance(&name, &security, true) {
                Ok(p) => p,
                // ERROR_ACCESS_DENIED: `first_pipe_instance` found one another daemon made.
                Err(e) if e.raw_os_error() == Some(5) => return Ok(None),
                Err(e) => return Err(e),
            };
            Ok(Some(Listener {
                name,
                next,
                security,
            }))
        }

        /// Wait for a client, and have the next instance ready before handing this one over,
        /// so a client never finds none at all.
        pub async fn accept(&mut self) -> std::io::Result<NamedPipeServer> {
            self.next.connect().await?;
            let fresh = instance(&self.name, &self.security, false)?;
            Ok(std::mem::replace(&mut self.next, fresh))
        }

        pub fn close(self) {}
    }

    /// Windows has no SIGTERM, and `taskkill` without /F sends WM_CLOSE to windows, which a
    /// windowless daemon has none of; Ctrl+Break to its process group is the polite signal.
    pub fn terminate() -> std::io::Result<tokio::signal::windows::CtrlBreak> {
        tokio::signal::windows::ctrl_break()
    }
}

/// The backends of this OS, whose devices run on `rt`.
#[cfg_attr(not(any(target_os = "linux", windows)), allow(unused_variables))]
fn backends(rt: &tokio::runtime::Handle) -> Vec<Arc<dyn Backend>> {
    #[cfg(target_os = "linux")]
    {
        agent_hardware_linux::backends(rt.clone())
            .into_iter()
            .map(Arc::from)
            .collect()
    }
    #[cfg(windows)]
    {
        agent_hardware_windows::backends(rt.clone())
            .into_iter()
            .map(Arc::from)
            .collect()
    }
    #[cfg(target_os = "macos")]
    {
        agent_hardware_macos::backends()
            .into_iter()
            .map(Arc::from)
            .collect()
    }
    #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
    {
        Vec::new()
    }
}

impl Hub {
    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Arc<Slot>>> {
        self.devices.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn timeline(&self) -> std::sync::MutexGuard<'_, timeline::Timeline> {
        self.timeline.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn vms(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Arc<vm::Vm>>> {
        self.vms.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn vm(&self, name: &str) -> Result<Arc<vm::Vm>> {
        let vms = self.vms();
        vms.get(name).cloned().ok_or_else(|| {
            Error::new(
                ErrorCode::UnknownVm,
                format!("no VM '{name}' in session '{}'", self.session),
            )
            .with_details(json!({ "vms": vms.keys().collect::<Vec<_>>() }))
        })
    }

    /// Ids of the devices plugged into a VM.
    fn devices_in(&self, name: &str) -> Vec<String> {
        self.lock()
            .values()
            .filter(|s| s.vm.as_deref() == Some(name))
            .map(|s| s.id.clone())
            .collect()
    }

    /// Unplug the devices of the named VM (or all VMs), then power them off. Returns the names.
    fn stop_vms(&self, name: Option<&str>) -> Vec<String> {
        let vms: Vec<Arc<vm::Vm>> = {
            let mut all = self.vms();
            match name {
                Some(n) => all.remove(n).into_iter().collect(),
                None => std::mem::take(&mut *all).into_values().collect(),
            }
        };
        for v in &vms {
            let slots: Vec<Arc<Slot>> = {
                let mut devices = self.lock();
                let ids: Vec<String> = devices
                    .values()
                    .filter(|s| s.vm.as_deref() == Some(v.name.as_str()))
                    .map(|s| s.id.clone())
                    .collect();
                ids.iter().filter_map(|id| devices.remove(id)).collect()
            };
            for slot in slots {
                let _ = slot.unplug();
            }
            v.stop();
        }
        vms.iter().map(|v| v.name.clone()).collect()
    }

    async fn vm_start(&self, request: Request) -> Result<Value> {
        let Request::VmStart {
            name,
            image,
            memory,
            cpus,
            persist,
            os,
            user_data,
            guest_agent,
            no_seed,
            cdrom,
            accel,
        } = request
        else {
            return Err(Error::internal("vm_start called with another request"));
        };
        let name = match name {
            Some(n) => {
                if n.is_empty()
                    || n.len() > 32
                    || !n
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                {
                    return Err(Error::invalid(
                        "VM names are 1-32 letters, digits, '-' or '_'",
                    ));
                }
                n
            }
            None => {
                let vms = self.vms();
                (1..)
                    .map(|n| format!("vm{n}"))
                    .find(|c| !vms.contains_key(c))
                    .expect("unbounded")
            }
        };
        if self.vms().contains_key(&name) {
            return Err(Error::invalid(format!("a VM '{name}' is already running")));
        }
        let absolute = |p: &str| {
            let path = std::path::PathBuf::from(p);
            if path.is_absolute() {
                Ok(path)
            } else {
                Err(Error::invalid(format!("{p} is not an absolute path")))
            }
        };
        let os = os
            .as_deref()
            .map_or(Ok(vm::GuestOs::Linux), vm::GuestOs::parse)?;
        let memory_mb = match memory {
            Some(m) => {
                let mb = parse_bytes(&m)? >> 20;
                if !(128..=1 << 20).contains(&mb) {
                    return Err(Error::invalid("--memory is 128M to 1T"));
                }
                mb
            }
            // What Windows 11 asks for.
            None if os == vm::GuestOs::Windows => 4096,
            None => 2048,
        };
        let cpus = cpus.unwrap_or(2);
        if cpus == 0 || cpus > 256 {
            return Err(Error::invalid("--cpus is 1 to 256"));
        }
        if guest_agent.is_some() && (no_seed || os != vm::GuestOs::Windows) {
            return Err(Error::invalid("--guest-agent goes on a Windows guest's seed disk: give --os windows, without --no-seed"));
        }
        if no_seed && user_data.is_some() {
            return Err(Error::invalid(
                "--user-data goes on the seed disk, which --no-seed leaves out",
            ));
        }
        let user_data = match user_data {
            Some(p) => {
                let path = absolute(&p)?;
                Some(
                    std::fs::read_to_string(&path)
                        .map_err(|e| Error::from_io(&format!("reading {}", path.display()), &e))?,
                )
            }
            None => None,
        };
        let spec = vm::StartSpec {
            name: name.clone(),
            os,
            image: absolute(&image)?,
            memory_mb,
            cpus,
            persist,
            user_data,
            guest_agent: guest_agent.as_deref().map(absolute).transpose()?,
            seed: !no_seed,
            cdrom: cdrom.as_deref().map(absolute).transpose()?,
            accel,
        };
        let session = self.session.clone();
        let rt = self.device_rt.clone();
        let started = tokio::task::spawn_blocking(move || vm::Vm::start(&session, spec, rt))
            .await
            .map_err(|e| Error::internal(format!("start task failed: {e}")))??;
        let started = Arc::new(started);
        let mut vms = self.vms();
        if vms.contains_key(&name) {
            drop(vms);
            started.stop();
            return Err(Error::invalid(format!(
                "a VM '{name}' was started concurrently"
            )));
        }
        vms.insert(name, started.clone());
        drop(vms);
        Ok(started.describe(Vec::new()))
    }

    async fn connection<S: AsyncRead + AsyncWrite + Send + 'static>(self: Arc<Self>, stream: S) {
        let (rd, mut wr) = tokio::io::split(stream);
        let mut line = Vec::new();
        let mut reader = BufReader::new(rd).take(MAX_REQUEST as u64);
        if reader.read_until(b'\n', &mut line).await.is_err() || line.is_empty() {
            return;
        }
        *self.last_activity.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
        let (envelope, stop) = match serde_json::from_slice::<Request>(&line) {
            Ok(request) => {
                let command = request.command();
                let stop = matches!(request, Request::Stop);
                // Logged as it starts, so what the OS does in answer comes after it.
                let logged = timeline::acts_on(&request)
                    .map(|device| self.timeline().agent(device, &request));
                let plug = matches!(request, Request::Plug { .. }).then(|| request.clone());
                let result = self.handle(request).await;
                if let Some(seq) = logged {
                    self.timeline().finished(seq, &result);
                }
                if let (Some(plug), Ok(described)) = (&plug, &result) {
                    self.timeline().plugged(plug, described);
                }
                (Envelope::from_result(command, result), stop)
            }
            Err(e) => (
                Envelope::err("unknown", Error::invalid(format!("malformed request: {e}"))),
                false,
            ),
        };
        let mut out = serde_json::to_vec(&envelope).unwrap_or_default();
        out.push(b'\n');
        let _ = wr.write_all(&out).await;
        if stop {
            // The connection stays open until the daemon has unplugged everything and closed
            // its socket, which is how the client knows that the next command gets a new one.
            let _ = wr.flush().await;
            self.shutdown.notify_one();
            return std::future::pending().await;
        }
        let _ = wr.shutdown().await;
        *self.last_activity.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
    }

    async fn handle(self: &Arc<Self>, request: Request) -> Result<Value> {
        match request {
            Request::Status => Ok(self.status()),
            Request::Timeline { device, since } => {
                // A device unplugged since still has its history.
                if let Some(id) = &device {
                    if !self.timeline().knows(id) {
                        self.slot(id)?;
                    }
                }
                Ok(self.timeline().read(device.as_deref(), since.unwrap_or(0)))
            }
            plug @ Request::Plug { .. } => self.plug(plug).await,
            Request::Feed {
                device,
                source,
                looped,
            } => {
                let slot = self.slot(&device)?;
                if slot.device.audio().is_some() {
                    self.feed_audio(slot, source, looped).await
                } else {
                    self.feed(slot, source).await
                }
            }
            Request::Jobs { device, out, job } => {
                let slot = self.slot(&device)?;
                jobs(&slot, out, job).await
            }
            Request::Scans { device, out, job } => {
                let slot = self.slot(&device)?;
                scans(&slot, out, job).await
            }
            Request::Load {
                device,
                sources,
                adf,
            } => {
                let slot = self.slot(&device)?;
                let _seq = slot.sequence.lock().await;
                if slot.device.scanner().is_none() {
                    return Err(wrong_kind(
                        &slot,
                        "load takes a scanner, or a printer plugged with --scanner",
                    ));
                }
                let tray = if adf { Tray::Feeder } else { Tray::Platen };
                let pages =
                    tokio::task::spawn_blocking(move || crate::paper::pages(&sources, tray))
                        .await
                        .map_err(|e| Error::internal(format!("loading task failed: {e}")))??;
                let scanner = slot
                    .device
                    .scanner()
                    .ok_or_else(|| Error::internal("the scanner went away"))?;
                scanner.load(tray, pages)?;
                Ok(describe(&slot))
            }
            Request::Files { device, out } => {
                let slot = self.slot(&device)?;
                files(&slot, out).await
            }
            start @ Request::VmStart { .. } => self.vm_start(start).await,
            Request::VmStop { name, all } => {
                let stopped = if all {
                    let hub = self.clone();
                    tokio::task::spawn_blocking(move || hub.stop_vms(None))
                        .await
                        .map_err(|e| Error::internal(e.to_string()))?
                } else {
                    let name =
                        name.ok_or_else(|| Error::invalid("name a VM to stop, or pass --all"))?;
                    self.vm(&name)?;
                    let hub = self.clone();
                    tokio::task::spawn_blocking(move || hub.stop_vms(Some(&name)))
                        .await
                        .map_err(|e| Error::internal(e.to_string()))?
                };
                Ok(json!({ "stopped": stopped }))
            }
            Request::VmList => {
                let vms: Vec<_> = self.vms().values().cloned().collect();
                let list: Vec<Value> = vms
                    .iter()
                    .map(|v| v.describe(self.devices_in(&v.name)))
                    .collect();
                Ok(json!({ "vms": list }))
            }
            Request::VmGet { name } => {
                let v = self.vm(&name)?;
                let devices = self.devices_in(&name);
                tokio::task::spawn_blocking(move || v.details(devices))
                    .await
                    .map_err(|e| Error::internal(e.to_string()))
            }
            Request::VmWait { name, timeout_ms } => {
                let v = self.vm(&name)?;
                let timeout = Duration::from_millis(timeout_ms.min(vm::MAX_WAIT_MS));
                tokio::task::spawn_blocking(move || v.wait(timeout))
                    .await
                    .map_err(|e| Error::internal(e.to_string()))?
            }
            Request::VmExec {
                name,
                argv,
                timeout_ms,
            } => {
                let v = self.vm(&name)?;
                let timeout = Duration::from_millis(timeout_ms.min(vm::MAX_WAIT_MS));
                tokio::task::spawn_blocking(move || v.exec(&argv, timeout))
                    .await
                    .map_err(|e| Error::internal(e.to_string()))?
            }
            Request::VmScreenshot { name, out } => {
                let v = self.vm(&name)?;
                let path = std::path::PathBuf::from(&out);
                if !path.is_absolute() || !path.parent().is_some_and(|d| d.is_dir()) {
                    return Err(Error::invalid(format!(
                        "{out} is not an absolute path in an existing directory"
                    )));
                }
                tokio::task::spawn_blocking(move || v.screenshot(&path))
                    .await
                    .map_err(|e| Error::internal(e.to_string()))?
            }
            Request::Send { device, data, hex } => {
                let slot = self.slot(&device)?;
                let sent = serial::send(serial_port(&slot)?, &data, hex)?;
                Ok(json!({ "sent": sent, "device": describe(&slot) }))
            }
            Request::Read {
                device,
                wait_ms,
                max,
            } => {
                let slot = self.slot(&device)?;
                if let Some(port) = slot.device.midi() {
                    let _reading = slot.reading.lock().await;
                    return midi::read(port, wait_ms, max).await;
                }
                let port = serial_port(&slot)?;
                // Readers take turns, so each byte is reported once.
                let _seq = slot.sequence.lock().await;
                serial::read(port, wait_ms, max).await
            }
            Request::Expect {
                device,
                pattern,
                regex,
                timeout_ms,
            } => {
                let slot = self.slot(&device)?;
                if let Some(port) = slot.device.midi() {
                    let _reading = slot.reading.lock().await;
                    return midi::expect(port, &pattern, regex, timeout_ms).await;
                }
                if let Some(port) = slot.device.network() {
                    let _reading = slot.reading.lock().await;
                    return net::expect(port, &pattern, regex, timeout_ms).await;
                }
                let port = serial_port(&slot)?;
                let _seq = slot.sequence.lock().await;
                serial::expect(port, &pattern, regex, timeout_ms).await
            }
            Request::Record {
                device,
                stop,
                out,
                fps,
            } => {
                let slot = self.slot(&device)?;
                if slot.device.monitor().is_some() {
                    return record_display(slot, stop, out, fps).await;
                }
                if fps.is_some() {
                    return Err(Error::invalid("--fps is for recording a display"));
                }
                if slot.device.network().is_some() {
                    return record_network(slot, stop, out).await;
                }
                self.record(slot, stop, out).await
            }
            Request::Unplug { device, all } => {
                let (ids, restored) = if all {
                    self.unplug_all()
                } else {
                    let id = device
                        .ok_or_else(|| Error::invalid("name a device to unplug, or pass --all"))?;
                    let slot = self.slot(&id)?;
                    // An adapter's peripherals go out of range with it, first.
                    let peripherals: Vec<Arc<Slot>> = {
                        let mut devices = self.lock();
                        devices.remove(&id);
                        let theirs: Vec<String> = devices
                            .values()
                            .filter(|s| s.adapter.as_deref() == Some(&id))
                            .map(|s| s.id.clone())
                            .collect();
                        theirs.iter().filter_map(|p| devices.remove(p)).collect()
                    };
                    let mut ids = Vec::new();
                    for p in &peripherals {
                        if let Err(e) = p.unplug() {
                            eprintln!("unplugging {}: {e}", p.id);
                        }
                        ids.push(p.id.clone());
                    }
                    // While the device is still there, so the default goes where we say,
                    // not where the OS falls back to.
                    let restored = self.restore(&slot);
                    slot.unplug()?;
                    ids.insert(0, id);
                    (ids, restored)
                };
                let mut v = json!({ "unplugged": ids });
                if !restored.is_empty() {
                    v["restored"] = json!(restored);
                }
                Ok(v)
            }
            Request::Configure {
                device,
                default,
                role,
                reset,
                placement,
            } => {
                let slot = self.slot(&device)?;
                let hub = Arc::clone(self);
                let s = Arc::clone(&slot);
                let restored = tokio::task::spawn_blocking(move || match (default, reset, placement.is_empty()) {
                    (false, true, true) => Ok(Some(hub.restore(&s))),
                    (true, false, _) | (false, false, false) => {
                        if default {
                            hub.make_default(&s, role.as_deref(), Duration::ZERO)?;
                        }
                        if !placement.is_empty() {
                            hub.place(&s, &placement)?;
                        }
                        Ok(None)
                    }
                    _ => Err(Error::invalid(format!(
                        "say what to change: agent-hardware configure {} --default, --mode/--position/--scale/--rotate/--primary, or --reset",
                        s.id
                    ))),
                })
                .await
                .map_err(|e| Error::internal(format!("configure task failed: {e}")))??;
                Ok(match restored {
                    Some(r) => json!({ "restored": r, "device": describe(&slot) }),
                    None => describe(&slot),
                })
            }
            Request::HostAudio => {
                let hub = Arc::clone(self);
                tokio::task::spawn_blocking(move || hub.host_audio())
                    .await
                    .map_err(|e| Error::internal(format!("host task failed: {e}")))?
            }
            Request::HostDisplays => {
                let hub = Arc::clone(self);
                tokio::task::spawn_blocking(move || hub.host_displays())
                    .await
                    .map_err(|e| Error::internal(format!("host task failed: {e}")))?
            }
            Request::List => {
                let slots: Vec<_> = self.lock().values().cloned().collect();
                Ok(json!({ "devices": slots.iter().map(|s| describe(s)).collect::<Vec<_>>() }))
            }
            Request::Get { device } => {
                let slot = self.slot(&device)?;
                Ok(describe(&slot))
            }
            Request::Press {
                device,
                target,
                hold_ms,
                count,
            } => {
                let slot = self.slot(&device)?;
                let buttons = targets(slot.kind, &target)?;
                if count == 0 || count > 1000 {
                    return Err(Error::invalid("--count must be 1 to 1000"));
                }
                let hold = Duration::from_millis(hold_ms.min(60_000));
                let _seq = slot.sequence.lock().await;
                for i in 0..count {
                    if i > 0 {
                        tokio::time::sleep(hold).await;
                    }
                    press_all(&slot, &buttons)?;
                    tokio::time::sleep(hold).await;
                    for b in buttons.iter().rev() {
                        apply(&slot, b.event(false))?;
                    }
                }
                Ok(describe(&slot))
            }
            Request::Hold { device, target } => {
                let slot = self.slot(&device)?;
                let buttons = targets(slot.kind, &target)?;
                let _seq = slot.sequence.lock().await;
                press_all(&slot, &buttons)?;
                Ok(describe(&slot))
            }
            Request::Release { device, target } => {
                let slot = self.slot(&device)?;
                let _seq = slot.sequence.lock().await;
                if slot.kind == DeviceKind::Midi {
                    release_notes(&slot, target.as_deref())?;
                    return Ok(describe(&slot));
                }
                let events = match target {
                    Some(t) => targets(slot.kind, &t)?
                        .iter()
                        .rev()
                        .map(|b| b.event(false))
                        .collect(),
                    None => slot
                        .state
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .release_all(),
                };
                for e in events {
                    apply(&slot, e)?;
                }
                Ok(describe(&slot))
            }
            Request::Type {
                device,
                text,
                delay_ms,
                layout,
            } => {
                let slot = self.slot(&device)?;
                if slot.kind != DeviceKind::Keyboard {
                    return Err(Error::new(
                        ErrorCode::WrongKind,
                        format!("{device} is a {}, not a keyboard", slot.kind.name()),
                    ));
                }
                let (layout, source) = match layout.as_deref() {
                    Some(name) => (Layout::parse(name)?, "given"),
                    // A guest's layout is the guest's own; this computer's says nothing about it.
                    None if slot.vm.is_some() => (Layout::default(), "default"),
                    None => match host_layout() {
                        Some(Ok(layout)) => (layout, "host"),
                        // Typing through the wrong table garbles text without a sign; refuse.
                        Some(Err(host)) => {
                            return Err(Error::new(
                                ErrorCode::Unsupported,
                                format!("this computer types through the {host}, which `type` has no table for"),
                            )
                            .with_fix("pass --layout to type as if it were one of: us, gb, de, fr, es, it, tr")
                            .with_details(json!({ "host_layout": host, "layouts": Layout::ALL.iter().map(|l| l.name()).collect::<Vec<_>>() })))
                        }
                        None => (Layout::default(), "default"),
                    },
                };
                let strokes = Keymap::new(layout).text(&text)?;
                let delay = Duration::from_millis(delay_ms.min(10_000));
                let _seq = slot.sequence.lock().await;
                let held = |slot: &Slot, keys: &[Key]| match &*slot
                    .state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                {
                    State::Keyboard { held } => keys.iter().any(|k| held.contains(k)),
                    _ => false,
                };
                for (i, stroke) in strokes.into_iter().enumerate() {
                    if i > 0 && !delay.is_zero() {
                        tokio::time::sleep(delay).await;
                    }
                    // AltGr is the right Alt key on every layout here (XKB's lv3:ralt_switch,
                    // Windows' KLLF_ALTGR); either Shift does.
                    let add_shift =
                        stroke.shift && !held(&slot, &[Key::LeftShift, Key::RightShift]);
                    let add_altgr = stroke.altgr && !held(&slot, &[Key::RightAlt]);
                    for (add, key) in [(add_shift, Key::LeftShift), (add_altgr, Key::RightAlt)] {
                        if add {
                            apply(&slot, InputEvent::Key { key, down: true })?;
                        }
                    }
                    apply(
                        &slot,
                        InputEvent::Key {
                            key: stroke.key,
                            down: true,
                        },
                    )?;
                    apply(
                        &slot,
                        InputEvent::Key {
                            key: stroke.key,
                            down: false,
                        },
                    )?;
                    for (add, key) in [(add_altgr, Key::RightAlt), (add_shift, Key::LeftShift)] {
                        if add {
                            apply(&slot, InputEvent::Key { key, down: false })?;
                        }
                    }
                }
                Ok(
                    json!({ "typed": text.chars().count(), "layout": layout.name(), "layout_source": source, "device": describe(&slot) }),
                )
            }
            Request::Move { device, dx, dy, to } => {
                let slot = self.slot(&device)?;
                let _seq = slot.sequence.lock().await;
                apply(
                    &slot,
                    to.map_or(InputEvent::MouseMove { dx, dy }, |at| {
                        InputEvent::MouseMoveTo { at }
                    }),
                )?;
                Ok(describe(&slot))
            }
            Request::Scroll { device, dx, dy } => {
                let slot = self.slot(&device)?;
                let _seq = slot.sequence.lock().await;
                apply(&slot, InputEvent::MouseWheel { dx, dy })?;
                Ok(describe(&slot))
            }
            Request::Stick {
                device,
                stick,
                x,
                y,
            } => {
                let slot = self.slot(&device)?;
                let stick = Stick::parse(&stick)?;
                let _seq = slot.sequence.lock().await;
                apply(&slot, InputEvent::Stick { stick, x, y })?;
                Ok(describe(&slot))
            }
            Request::Trigger {
                device,
                trigger,
                value,
            } => {
                let slot = self.slot(&device)?;
                let trigger = Trigger::parse(&trigger)?;
                let _seq = slot.sequence.lock().await;
                apply(&slot, InputEvent::Trigger { trigger, value })?;
                Ok(describe(&slot))
            }
            Request::Signal { device, signals } => {
                let slot = self.slot(&device)?;
                let port = serial_port(&slot)?;
                if !port.has_lines() {
                    return Err(Error::new(
                        ErrorCode::Unsupported,
                        format!(
                            "{} is a {} port, which has no modem lines or line events",
                            slot.id,
                            slot.via.name()
                        ),
                    )
                    .with_fix("plug the port --via usb for dcd, dsr, ri and breaks"));
                }
                let _seq = slot.sequence.lock().await;
                let events = {
                    let mut state = slot.state.lock().unwrap_or_else(|e| e.into_inner());
                    let State::Serial(lines) = *state else {
                        return Err(Error::internal("a serial port without serial state"));
                    };
                    let (lines, events) = parse_signals(lines, &signals)?;
                    port.signal(lines, &events)?;
                    *state = State::Serial(lines);
                    events
                };
                Ok(json!({ "events": events, "device": describe(&slot) }))
            }
            Request::Screenshot {
                device,
                out,
                settle_ms,
                timeout_ms,
            } => {
                let slot = self.slot(&device)?;
                screenshot(&slot, out, settle_ms, timeout_ms).await
            }
            Request::Approve {
                device,
                deny,
                timeout_ms,
            } => {
                let slot = self.slot(&device)?;
                let key = slot
                    .device
                    .security_key()
                    .ok_or_else(|| wrong_kind(&slot, "approve takes a security key"))?;
                if key.presence() == PresenceMode::Auto {
                    return Err(Error::invalid(format!(
                        "{} touches every request itself (--presence auto); plug it with --presence manual to approve each",
                        slot.id
                    )));
                }
                if timeout_ms > serial::MAX_WAIT_MS {
                    return Err(Error::invalid(format!(
                        "--timeout-ms is at most {}",
                        serial::MAX_WAIT_MS
                    )));
                }
                let _seq = slot.sequence.lock().await;
                let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
                loop {
                    if let Some(request) = key.answer(!deny) {
                        return Ok(
                            json!({ "approved": !deny, "request": request, "device": describe(&slot) }),
                        );
                    }
                    if tokio::time::Instant::now() >= deadline {
                        return Err(Error::new(
                            ErrorCode::Timeout,
                            format!(
                                "no request waited for a touch on {} within {timeout_ms} ms",
                                slot.id
                            ),
                        ));
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
            Request::Position {
                device,
                points,
                alt,
                speed,
                heading,
                satellites,
                hdop,
                lost,
            } => {
                let slot = self.slot(&device)?;
                let _seq = slot.sequence.lock().await;
                let State::Gps(now) = current(&slot) else {
                    return Err(wrong_kind(&slot, "position takes a GPS receiver"));
                };
                let next = if lost {
                    if !points.is_empty()
                        || alt.is_some()
                        || speed.is_some()
                        || heading.is_some()
                        || satellites.is_some()
                        || hdop.is_some()
                    {
                        return Err(Error::invalid(
                            "--lost takes no place or values: the receiver has no fix",
                        ));
                    }
                    GpsState {
                        fix: None,
                        route: Vec::new(),
                    }
                } else if points.is_empty() {
                    // New values for the fix where it is.
                    let Some(fix) = now.fix else {
                        return Err(Error::invalid(format!("{device} has no fix; put it somewhere first: position {device} <lat,lon>")));
                    };
                    if !now.route.is_empty() {
                        return Err(Error::invalid("the receiver is following a route; give the points again to change how"));
                    }
                    let fix = Fix {
                        alt: alt.unwrap_or(fix.alt),
                        speed: speed.unwrap_or(fix.speed),
                        heading: heading.or(fix.heading),
                        satellites: satellites.unwrap_or(fix.satellites),
                        hdop: hdop.unwrap_or(fix.hdop),
                        ..fix
                    };
                    GpsState {
                        fix: Some(fix),
                        route: Vec::new(),
                    }
                } else {
                    let coords = points
                        .iter()
                        .map(|p| parse_coord(p))
                        .collect::<Result<Vec<_>>>()?;
                    // A new place starts still, keeping the receiver's altitude and signal.
                    let base = now.fix.unwrap_or_else(|| Fix::at(coords[0]));
                    let fix = Fix {
                        lat: coords[0][0],
                        lon: coords[0][1],
                        alt: alt.unwrap_or(base.alt),
                        // A route without a speed is walked (1.4 m/s); a place alone stands still.
                        speed: speed.unwrap_or(if coords.len() > 1 { 1.4 } else { 0.0 }),
                        heading,
                        satellites: satellites.unwrap_or(base.satellites),
                        hdop: hdop.unwrap_or(base.hdop),
                    };
                    GpsState {
                        fix: Some(fix),
                        route: coords[1..].to_vec(),
                    }
                };
                next.validate()?;
                report(&slot, State::Gps(next))?;
                Ok(describe(&slot))
            }
            Request::Sensor {
                device,
                sensor,
                values,
            } => {
                let slot = self.slot(&device)?;
                let _seq = slot.sequence.lock().await;
                let sensor = Sensor::parse(&sensor)?;
                match current(&slot) {
                    State::Sensors(mut readings) => {
                        readings.set(sensor, &values)?;
                        report(&slot, State::Sensors(readings))?;
                    }
                    // A pad's motion sensors: the same verbs and units, as one motion event.
                    State::Gamepad { motion: Some(motion), .. } => {
                        if !matches!(sensor, Sensor::Accel | Sensor::Gyro) {
                            return Err(Error::invalid(format!("a gamepad has an accelerometer and a gyroscope, no {} sensor", sensor.name())));
                        }
                        let mut readings = Readings { accel: motion.accel, gyro: motion.gyro, ..Readings::default() };
                        readings.set(sensor, &values)?;
                        apply(&slot, InputEvent::Motion(Motion { accel: readings.accel, gyro: readings.gyro }))?;
                    }
                    _ => return Err(wrong_kind(&slot, "sensor takes a sensor hub, or a gamepad with motion sensors (--model dualsense, dualshock4 or switch-pro)")),
                }
                Ok(describe(&slot))
            }
            Request::Battery {
                device,
                level,
                plugged,
                charging,
                minutes,
                allow_critical,
            } => {
                let slot = self.slot(&device)?;
                let _seq = slot.sequence.lock().await;
                let state = current(&slot);
                let State::Battery(now) = state else {
                    // A peripheral's own battery: the OS shows it and never acts on it, so
                    // there is no critical level to guard.
                    if minutes.is_some() && state.battery().is_some() {
                        return Err(Error::invalid("--minutes is for a battery device: a peripheral reports only its charge"));
                    }
                    // A device without one is refused by set_battery, whatever the change.
                    update(&slot, |s| {
                        s.set_battery(
                            s.battery()
                                .unwrap_or_default()
                                .with(level, plugged, charging)?,
                        )
                    })?;
                    return Ok(describe(&slot));
                };
                let next = now.with(level, plugged, charging, minutes)?;
                // In a VM the guest sleeps or shuts down, which is what testing that is for; on
                // this computer it is the agent's own host going down.
                if slot.vm.is_none() && !allow_critical {
                    if let Some(policy) = critical_battery().filter(|p| p.trips(&next)) {
                        return Err(critical(&next, &policy));
                    }
                }
                report(&slot, State::Battery(next))?;
                Ok(describe(&slot))
            }
            Request::Wear { device, to, side } => {
                let (to, side) = (
                    EarState::parse(&to)?,
                    side.as_deref().map(EarSide::parse).transpose()?,
                );
                let slot = self.slot(&device)?;
                let _seq = slot.sequence.lock().await;
                update(&slot, |s| s.set_wear(side, to))?;
                Ok(describe(&slot))
            }
            Request::Midi {
                device,
                message,
                channel,
                velocity,
                port,
            } => {
                let slot = self.slot(&device)?;
                let midi = midi_port(&slot)?;
                let channel = agent_hardware_core::parse_channel(channel.unwrap_or(1))?;
                let velocity = agent_hardware_core::parse_velocity(
                    velocity.unwrap_or(agent_hardware_core::DEFAULT_VELOCITY),
                )?;
                let port = agent_hardware_core::parse_port(port.unwrap_or(1), midi.ports())?;
                let messages = agent_hardware_core::parse_command(&message, channel, velocity)?;
                let _seq = slot.sequence.lock().await;
                send_midi(&slot, port, &messages)?;
                Ok(
                    json!({ "sent": messages.iter().map(MidiMessage::json).collect::<Vec<_>>(), "port": port, "device": describe(&slot) }),
                )
            }
            Request::Play {
                device,
                score,
                ms,
                channel,
                velocity,
                port,
            } => {
                let slot = self.slot(&device)?;
                let midi = midi_port(&slot)?;
                let channel = agent_hardware_core::parse_channel(channel.unwrap_or(1))?;
                let velocity = agent_hardware_core::parse_velocity(
                    velocity.unwrap_or(agent_hardware_core::DEFAULT_VELOCITY),
                )?;
                let port = agent_hardware_core::parse_port(port.unwrap_or(1), midi.ports())?;
                let steps = agent_hardware_core::parse_score(&score, ms, velocity)?;
                let total: u64 = steps.iter().map(|s| s.ms).sum();
                if total > serial::MAX_WAIT_MS {
                    return Err(Error::invalid(format!(
                        "the score lasts {total} ms; play at most {} ms at once",
                        serial::MAX_WAIT_MS
                    )));
                }
                let _seq = slot.sequence.lock().await;
                let started = tokio::time::Instant::now();
                let mut at = Duration::ZERO;
                for step in &steps {
                    let on: Vec<_> = step
                        .notes
                        .iter()
                        .map(|&(note, velocity)| MidiMessage::NoteOn {
                            channel,
                            note,
                            velocity,
                        })
                        .collect();
                    send_midi(&slot, port, &on)?;
                    // Each step ends at its time from the start, so the sleeps' lateness does
                    // not add up over a long score.
                    at += Duration::from_millis(step.ms);
                    tokio::time::sleep_until(started + at).await;
                    let off: Vec<_> = step
                        .notes
                        .iter()
                        .map(|&(note, _)| MidiMessage::NoteOff {
                            channel,
                            note,
                            velocity: 64,
                        })
                        .collect();
                    send_midi(&slot, port, &off)?;
                }
                let notes: usize = steps.iter().map(|s| s.notes.len()).sum();
                Ok(
                    json!({ "steps": steps.len(), "notes": notes, "ms": started.elapsed().as_millis() as u64, "port": port, "device": describe(&slot) }),
                )
            }
            Request::Card { device, action } => {
                let slot = self.slot(&device)?;
                let _seq = slot.sequence.lock().await;
                if !matches!(current(&slot), State::Smartcard { .. }) {
                    return Err(wrong_kind(&slot, "card takes a smart card reader"));
                }
                let inserted = match action.as_str() {
                    "insert" | "in" => true,
                    "remove" | "out" | "eject" => false,
                    other => {
                        return Err(Error::invalid(format!("unknown card action '{other}'"))
                            .with_details(json!({ "valid": ["insert", "remove"] })))
                    }
                };
                report(&slot, State::Smartcard { inserted })?;
                Ok(describe(&slot))
            }
            Request::Printer { device, conditions } => {
                let slot = self.slot(&device)?;
                let _seq = slot.sequence.lock().await;
                let State::Printer(now) = current(&slot) else {
                    return Err(wrong_kind(&slot, "printer takes a printer"));
                };
                report(&slot, State::Printer(now.with(&conditions)?))?;
                Ok(describe(&slot))
            }
            Request::Printer3d { device, words } => {
                let slot = self.slot(&device)?;
                let _seq = slot.sequence.lock().await;
                let (State::Printer3d(now), Some(printer)) =
                    (current(&slot), slot.device.printer3d())
                else {
                    return Err(wrong_kind(&slot, "printer3d takes a 3D printer"));
                };
                let (next, actions) = now.with(&words)?;
                report(&slot, State::Printer3d(next))?;
                for action in actions {
                    printer.act(action)?;
                }
                Ok(describe(&slot))
            }
            Request::Network { device, words } => {
                let slot = self.slot(&device)?;
                let _seq = slot.sequence.lock().await;
                let State::Network(now) = current(&slot) else {
                    return Err(wrong_kind(&slot, "network takes a network adapter"));
                };
                let read = |path: &str| {
                    std::fs::read(path).map_err(|e| Error::invalid(format!("{path}: {e}")))
                };
                report(&slot, State::Network(now.with_files(&words, &read)?))?;
                Ok(describe(&slot))
            }
            Request::Ble { device, words } => {
                let slot = self.slot(&device)?;
                let command = BleCommand::parse(&words)?;
                let _seq = slot.sequence.lock().await;
                // Whatever is plugged over Bluetooth is a peripheral too.
                if slot.via != Via::Bluetooth {
                    return Err(wrong_kind(&slot, "ble takes a BLE peripheral, or a keyboard, mouse, serial port or headset plugged --via bluetooth"));
                }
                let mut v = json!({ "result": slot.device.ble(&command)? });
                v["device"] = describe(&slot);
                Ok(v)
            }
            Request::Scanner { device, conditions } => {
                let slot = self.slot(&device)?;
                let _seq = slot.sequence.lock().await;
                let next = match current(&slot) {
                    State::Scanner(now) => State::Scanner(now.with(&conditions)?),
                    State::Printer(
                        p @ PrinterState {
                            scanner: Some(now), ..
                        },
                    ) => State::Printer(PrinterState {
                        scanner: Some(now.with(&conditions)?),
                        ..p
                    }),
                    _ => {
                        return Err(wrong_kind(
                            &slot,
                            "scanner takes a scanner, or a printer plugged with --scanner",
                        ))
                    }
                };
                report(&slot, next)?;
                Ok(describe(&slot))
            }
            Request::Tap {
                device,
                at,
                hold_ms,
                count,
            } => {
                let slot = self.slot(&device)?;
                point(at)?;
                if count == 0 || count > 1000 {
                    return Err(Error::invalid("--count must be 1 to 1000"));
                }
                let hold = Duration::from_millis(hold_ms.min(60_000));
                let _seq = slot.sequence.lock().await;
                for i in 0..count {
                    if i > 0 {
                        tokio::time::sleep(hold).await;
                    }
                    match slot.kind {
                        DeviceKind::Touchscreen | DeviceKind::Gamepad => {
                            let mut now = contacts(&slot)?;
                            let finger = free_fingers(&now, 1, finger_limit(&slot))?[0];
                            now[finger] = Some(at);
                            apply(&slot, InputEvent::Touch { points: now })?;
                            tokio::time::sleep(hold).await;
                            let mut now = contacts(&slot)?;
                            now[finger] = None;
                            apply(&slot, InputEvent::Touch { points: now })?;
                        }
                        DeviceKind::Pen => {
                            let pressure = match pen_state(&slot)?.pressure {
                                p if p > 0.0 => p,
                                _ => DEFAULT_PRESSURE,
                            };
                            pen_path(&slot, &[at], pressure, hold).await?;
                        }
                        _ => return Err(wrong_kind(&slot, "tap takes a touchscreen, a gamepad's touchpad or a pen (click a mouse)")),
                    }
                }
                Ok(describe(&slot))
            }
            Request::Swipe {
                device,
                points,
                ms,
                fingers,
                spacing,
                pressure,
            } => {
                let slot = self.slot(&device)?;
                if points.len() < 2 {
                    return Err(Error::invalid(
                        "a swipe needs at least two points: from and to",
                    ));
                }
                for p in &points {
                    point(*p)?;
                }
                let path = gesture::along(&points, gesture::steps(ms));
                match slot.kind {
                    DeviceKind::Touchscreen | DeviceKind::Gamepad => {
                        let n = fingers as usize;
                        let limit = finger_limit(&slot);
                        if n == 0 || n > limit {
                            return Err(Error::invalid(format!("--fingers must be 1 to {limit}")));
                        }
                        let frames = path
                            .iter()
                            .map(|p| gesture::side_by_side(*p, n, spacing))
                            .collect::<Result<Vec<_>>>()?;
                        let _seq = slot.sequence.lock().await;
                        let ids = free_fingers(&contacts(&slot)?, n, limit)?;
                        touch_path(&slot, &ids, &frames).await?;
                    }
                    DeviceKind::Pen => {
                        if fingers != 1 {
                            return Err(Error::invalid("--fingers is for touchscreens"));
                        }
                        if !(pressure > 0.0 && pressure <= 1.0) {
                            return Err(Error::invalid("--pressure is above 0, up to 1"));
                        }
                        let _seq = slot.sequence.lock().await;
                        pen_path(&slot, &path, pressure, Duration::ZERO).await?;
                    }
                    _ => return Err(wrong_kind(
                        &slot,
                        "swipe takes a touchscreen, a gamepad's touchpad or a pen (move a mouse)",
                    )),
                }
                Ok(describe(&slot))
            }
            Request::Pinch {
                device,
                center,
                from,
                to,
                ms,
                angle,
            } => {
                let slot = self.slot(&device)?;
                if !matches!(slot.kind, DeviceKind::Touchscreen | DeviceKind::Gamepad) {
                    return Err(wrong_kind(
                        &slot,
                        "pinch takes a touchscreen or a gamepad's touchpad",
                    ));
                }
                point(center)?;
                if ![from, to, angle].iter().all(|v| v.is_finite()) || from <= 0.0 || to <= 0.0 {
                    return Err(Error::invalid(
                        "--from and --to are distances between the fingers, above 0",
                    ));
                }
                let steps = gesture::steps(ms);
                let frames = (0..=steps)
                    .map(|i| {
                        gesture::pair(center, from + (to - from) * i as f32 / steps as f32, angle)
                            .map(Vec::from)
                    })
                    .collect::<Result<Vec<_>>>()?;
                let _seq = slot.sequence.lock().await;
                let ids = free_fingers(&contacts(&slot)?, 2, finger_limit(&slot))?;
                touch_path(&slot, &ids, &frames).await?;
                Ok(describe(&slot))
            }
            Request::Touch {
                device,
                action,
                at,
                finger,
            } => {
                let slot = self.slot(&device)?;
                if !matches!(slot.kind, DeviceKind::Touchscreen | DeviceKind::Gamepad) {
                    return Err(wrong_kind(
                        &slot,
                        "touch takes a touchscreen or a gamepad's touchpad (pen takes a pen)",
                    ));
                }
                let f = finger as usize;
                if f >= finger_limit(&slot) {
                    return Err(Error::invalid(format!(
                        "fingers are 0 to {}",
                        finger_limit(&slot) - 1
                    )));
                }
                let _seq = slot.sequence.lock().await;
                let mut now = contacts(&slot)?;
                let needs_point = || Error::invalid(format!("{action} needs a point: x,y"));
                match action.as_str() {
                    "down" => {
                        let p = at.ok_or_else(needs_point)?;
                        if now[f].is_some() {
                            return Err(Error::invalid(format!("finger {f} is already down; move it, or put down another with --finger")));
                        }
                        now[f] = Some(p);
                    }
                    "move" => {
                        let p = at.ok_or_else(needs_point)?;
                        if now[f].is_none() {
                            return Err(Error::invalid(format!(
                                "finger {f} is not down; put it down first"
                            )));
                        }
                        now[f] = Some(p);
                    }
                    "up" => {
                        if at.is_some() {
                            return Err(Error::invalid(
                                "up takes no point: a finger lifts where it is",
                            ));
                        }
                        if now[f].is_none() {
                            return Err(Error::invalid(format!("finger {f} is not down")));
                        }
                        now[f] = None;
                    }
                    other => {
                        return Err(Error::invalid(format!("unknown touch action '{other}'"))
                            .with_details(json!({ "valid": ["down", "move", "up"] })))
                    }
                }
                apply(&slot, InputEvent::Touch { points: now })?;
                Ok(describe(&slot))
            }
            Request::Pen {
                device,
                action,
                at,
                pressure,
                tilt,
                barrel,
                eraser,
            } => {
                let slot = self.slot(&device)?;
                if slot.kind != DeviceKind::Pen {
                    return Err(wrong_kind(
                        &slot,
                        "pen takes a pen (touch takes a touchscreen)",
                    ));
                }
                let _seq = slot.sequence.lock().await;
                let now = pen_state(&slot)?;
                let mut next = PenState {
                    tilt: tilt.unwrap_or(now.tilt),
                    barrel: barrel.unwrap_or(now.barrel),
                    eraser: eraser.unwrap_or(now.eraser),
                    ..now
                };
                let lifted =
                    || Error::invalid("--pressure is for a pen on the screen: down or move it");
                match action.as_str() {
                    "hover" => {
                        if pressure.is_some() {
                            return Err(lifted());
                        }
                        next.at =
                            Some(at.ok_or_else(|| Error::invalid("hover needs a point: x,y"))?);
                        next.touching = false;
                    }
                    "down" => {
                        next.at = Some(at.or(now.at).ok_or_else(|| {
                            Error::invalid("the pen is away; put it down at a point: x,y")
                        })?);
                        next.touching = true;
                        next.pressure = pressure.unwrap_or(if now.touching {
                            now.pressure
                        } else {
                            DEFAULT_PRESSURE
                        });
                    }
                    "move" => {
                        if now.at.is_none() {
                            return Err(Error::invalid(
                                "the pen is away; hover or put it down first",
                            ));
                        }
                        next.at =
                            Some(at.ok_or_else(|| Error::invalid("move needs a point: x,y"))?);
                        if let Some(p) = pressure {
                            if !now.touching {
                                return Err(lifted());
                            }
                            next.pressure = p;
                        }
                    }
                    "up" => {
                        if !now.touching {
                            return Err(Error::invalid("the pen is not touching the screen"));
                        }
                        if pressure.is_some() {
                            return Err(lifted());
                        }
                        next.at = at.or(now.at);
                        next.touching = false;
                    }
                    "away" => {
                        if at.is_some() || pressure.is_some() {
                            return Err(Error::invalid("away takes no point or pressure"));
                        }
                        next.at = None;
                        next.touching = false;
                    }
                    other => {
                        return Err(Error::invalid(format!("unknown pen action '{other}'"))
                            .with_details(
                                json!({ "valid": ["hover", "down", "move", "up", "away"] }),
                            ))
                    }
                }
                if !next.touching {
                    next.pressure = 0.0;
                }
                apply_pen(&slot, &now, next)?;
                Ok(describe(&slot))
            }
            Request::Stop => Ok(
                json!({ "stopped": true, "unplugged": self.lock().keys().cloned().collect::<Vec<_>>() }),
            ),
        }
    }

    fn slot(&self, id: &str) -> Result<Arc<Slot>> {
        let devices = self.lock();
        devices.get(id).cloned().ok_or_else(|| {
            Error::new(
                ErrorCode::UnknownDevice,
                format!("no device '{id}' in session '{}'", self.session),
            )
            .with_details(json!({ "devices": devices.keys().collect::<Vec<_>>() }))
        })
    }

    /// The adapter a BLE peripheral goes in range of: the one named, or the session's only
    /// one.
    fn adapter(&self, named: Option<&str>) -> Result<Arc<Slot>> {
        if let Some(id) = named {
            let slot = self.slot(id)?;
            if slot.kind != DeviceKind::Bluetooth {
                return Err(Error::new(
                    ErrorCode::WrongKind,
                    format!("{id} is a {}, not a Bluetooth adapter", slot.kind.name()),
                ));
            }
            return Ok(slot);
        }
        let adapters: Vec<Arc<Slot>> = self
            .lock()
            .values()
            .filter(|s| s.kind == DeviceKind::Bluetooth)
            .cloned()
            .collect();
        match adapters.as_slice() {
            [one] => Ok(one.clone()),
            [] => Err(Error::new(ErrorCode::NoAdapter, format!("a BLE peripheral is in range of a Bluetooth adapter, and session '{}' has none", self.session))
                .with_fix("agent-hardware plug bluetooth")),
            many => Err(Error::invalid(format!("session '{}' has {} Bluetooth adapters: name one with --adapter", self.session, many.len()))
                .with_details(json!({ "adapters": many.iter().map(|s| &s.id).collect::<Vec<_>>() }))),
        }
    }

    fn status(&self) -> Value {
        json!({
            "session": self.session,
            "daemon_pid": std::process::id(),
            "socket": paths::endpoint(&self.session),
            "platform": platform(),
            "backends": self.backends.iter().map(|b| b.status()).collect::<Vec<_>>(),
            "host_settings": {
                "audio": match &self.host {
                    Some(h) => json!(h.audio_status()),
                    None => json!({ "available": false, "reason": "agent-hardware has no host settings for this OS yet" }),
                },
                "displays": match &self.host {
                    Some(h) => json!(h.display_status()),
                    None => json!({ "available": false, "reason": "agent-hardware has no host settings for this OS yet" }),
                },
            },
            "devices": self.lock().keys().collect::<Vec<_>>(),
        })
    }

    async fn plug(self: &Arc<Self>, request: Request) -> Result<Value> {
        let Request::Plug {
            kind,
            via,
            id,
            name,
            vendor_id,
            product_id,
            size,
            fps,
            from,
            image,
            read_only,
            vm,
            pin,
            presence,
            cert,
            key: key_file,
            algorithm,
            refresh,
            xinput,
            model,
            absolute,
            battery,
            ports,
            scanner,
            network,
            default,
            role,
            placement,
            gatt,
            adapter,
            io,
            legacy,
            ear_detection,
        } = request
        else {
            return Err(Error::internal("plug called with another request"));
        };
        let kind = DeviceKind::parse(&kind)?;
        let via = Via::parse_choice(&via)?;
        // A BLE peripheral is on the air, in range of one of the session's adapters: no
        // backend makes it.
        let air = match kind {
            DeviceKind::Ble => {
                if !matches!(via, None | Some(Via::Bluetooth)) {
                    return Err(Error::invalid("a BLE peripheral is on the air, in range of an adapter: it takes no --via"));
                }
                if vm.is_some() {
                    return Err(Error::invalid("a BLE peripheral reaches a guest through an adapter: plug bluetooth --vm, then plug ble (--adapter <its id>)"));
                }
                Some(self.adapter(adapter.as_deref())?)
            }
            // A keyboard or mouse over Bluetooth is a BLE peripheral too, with the HID service
            // (HID over GATT) in place of a GATT file.
            DeviceKind::Keyboard | DeviceKind::Mouse if via == Some(Via::Bluetooth) => {
                if gatt.is_some() {
                    return Err(Error::invalid("a Bluetooth keyboard or mouse has the HID service: --gatt is for plug ble"));
                }
                if vm.is_some() {
                    return Err(Error::invalid(format!("a Bluetooth {0} reaches a guest through an adapter: plug bluetooth --vm, then plug {0} --via bluetooth", kind.name())));
                }
                if battery {
                    return Err(Error::invalid(format!("a Bluetooth {} has a Battery Service of its own: change its level with ble <id> notify 2a19 <percent in hex>", kind.name())));
                }
                Some(self.adapter(adapter.as_deref())?)
            }
            // A serial port over Bluetooth is a Classic peripheral with the Serial Port Profile.
            DeviceKind::Serial if via == Some(Via::Bluetooth) => {
                if gatt.is_some() {
                    return Err(Error::invalid("a Bluetooth serial port is a Classic device, with no GATT: --gatt is for plug ble"));
                }
                if legacy {
                    return Err(Error::invalid("a Bluetooth serial port pairs by Secure Simple Pairing: legacy pairing with a PIN is not offered"));
                }
                if vm.is_some() {
                    return Err(Error::invalid("a Bluetooth serial port reaches a guest through an adapter: plug bluetooth --vm, then plug serial --via bluetooth"));
                }
                Some(self.adapter(adapter.as_deref())?)
            }
            // A headset over Bluetooth is a pair of Classic earbuds.
            DeviceKind::Headset if via == Some(Via::Bluetooth) => {
                if gatt.is_some() || legacy {
                    return Err(Error::invalid("Bluetooth earbuds are a Classic device: --gatt and --legacy are for BLE peripherals"));
                }
                if vm.is_some() {
                    return Err(Error::invalid("Bluetooth earbuds reach a guest through an adapter: plug bluetooth --vm, then plug headset --via bluetooth"));
                }
                Some(self.adapter(adapter.as_deref())?)
            }
            _ if gatt.is_some() || adapter.is_some() || io.is_some() || legacy => return Err(Error::invalid("--gatt, --adapter, --io and --legacy are for Bluetooth devices: BLE peripherals, and keyboards, mice, serial ports and headsets --via bluetooth")),
            _ => None,
        };
        // A keyboard or mouse gets its HID service once its ids and name are known, below.
        let gatt = match (&air, kind) {
            (Some(_), DeviceKind::Ble) => Some(ble::gatt(gatt).await?),
            _ => None,
        };
        let pairing = PairingConfig {
            io: io.as_deref().map_or(Ok(Io::NoInputNoOutput), Io::parse)?,
            secure_connections: !legacy,
        };
        if !placement.is_empty() {
            if kind != DeviceKind::Display {
                return Err(Error::invalid(
                    "--mode, --position, --scale, --rotate and --primary are for a display",
                ));
            }
            placement.parse()?;
        }
        // Options that belong to one kind are refused on the others, not ignored.
        let video = match kind {
            DeviceKind::Camera => VideoFormat::parse(size.as_deref(), fps)?,
            _ if fps.is_some() => return Err(Error::invalid("--fps is for cameras")),
            DeviceKind::Storage | DeviceKind::Display => VideoFormat::parse(None, None)?,
            _ if size.is_some() => {
                return Err(Error::invalid(
                    "--size is for cameras, displays and storage",
                ))
            }
            _ => VideoFormat::parse(None, None)?,
        };
        let display = match kind {
            DeviceKind::Display => DisplayMode::parse(size.as_deref(), refresh)?,
            _ if refresh.is_some() => return Err(Error::invalid("--refresh is for displays")),
            _ => DisplayMode::default(),
        };
        if default && AudioDirection::of(kind).is_none() {
            return Err(Error::invalid("--default is for microphones and speakers"));
        }
        if !default && role.is_some() {
            return Err(Error::invalid("--role goes with --default"));
        }
        if default && vm.is_some() {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "--default sets this computer's default; a device in a VM is the guest's",
            ));
        }
        if kind != DeviceKind::Gamepad && (xinput || model.is_some()) {
            return Err(Error::invalid("--xinput and --model are for gamepads"));
        }
        let model = match (
            model.as_deref().map(GamepadModel::parse).transpose()?,
            xinput,
        ) {
            (None, false) => GamepadModel::Generic,
            (None, true) | (Some(GamepadModel::Xbox360), _) => GamepadModel::Xbox360,
            (Some(m), false) => m,
            (Some(_), true) => {
                return Err(Error::invalid(
                    "--xinput is --model xbox360: give one or the other",
                ))
            }
        };
        if ear_detection && !(kind == DeviceKind::Headset && air.is_some()) {
            return Err(Error::invalid(
                "--ear-detection is for earbuds: plug headset --via bluetooth --ear-detection",
            ));
        }
        if battery && !kind.carries_battery() {
            return Err(Error::invalid(format!(
                "--battery is for {}: a {} has no battery of its own",
                battery_kinds(),
                kind.name()
            )));
        }
        // A model with no way to report a battery refuses --battery; one with its own has it
        // whether asked or not.
        let mut rest = match kind {
            DeviceKind::Gamepad => State::gamepad(model, battery)?,
            _ => State::plugged(kind, battery)?,
        };
        if let State::Headset { wear, .. } = &mut rest {
            *wear = ear_detection.then(Wear::default);
        }
        if kind != DeviceKind::Midi && ports.is_some() {
            return Err(Error::invalid("--ports is for MIDI devices"));
        }
        let ports = ports.unwrap_or(1);
        if !(1..=agent_hardware_core::MAX_PORTS).contains(&ports) {
            return Err(Error::invalid(format!(
                "--ports is 1 to {}: a USB-MIDI cable number is four bits",
                agent_hardware_core::MAX_PORTS
            )));
        }
        if kind != DeviceKind::Mouse && absolute {
            return Err(Error::invalid(
                "--absolute is for mice: touchscreens and pens are absolute already",
            ));
        }
        if kind != DeviceKind::Printer && scanner {
            return Err(Error::invalid(match kind {
                DeviceKind::Scanner => "--scanner is for printers: a scanner scans already",
                _ => "--scanner is for printers (a multifunction printer); plug scanner for a scanner alone",
            }));
        }
        if kind != DeviceKind::Network && !network.is_empty() {
            return Err(Error::invalid("--route, --allow-default-route, --internet, --portal, --metered, --subnet, --ip, --mac and --seed are for network adapters"));
        }
        // A controller model exists only as a USB device, so uinput can't be the one. On
        // macOS a model with a HID form is a USB device (`usb`) or a HID one (`iohid`), and
        // `auto` chooses between them as for any kind; one without is USB only there too.
        let via = match (model.usb_only(), via) {
            (true, Some(Via::Uinput)) => {
                return Err(Error::invalid(format!(
                    "--model {} is a USB device: use --via usb or --vm",
                    model.name()
                )))
            }
            (true, None)
                if vm.is_none() && !(cfg!(target_os = "macos") && model.has_hid_form()) =>
            {
                Some(Via::Usb)
            }
            (_, via) => via,
        };
        if kind != DeviceKind::Storage && (from.is_some() || image.is_some() || read_only) {
            return Err(Error::invalid(
                "--from, --image and --read-only are for storage",
            ));
        }
        if kind != DeviceKind::SecurityKey && presence.is_some() {
            return Err(Error::invalid("--presence is for security keys"));
        }
        if !matches!(kind, DeviceKind::SecurityKey | DeviceKind::Smartcard) && pin.is_some() {
            return Err(Error::invalid("--pin is for security keys and smart cards"));
        }
        if kind != DeviceKind::Smartcard && (cert.is_some() || key_file.is_some()) {
            return Err(Error::invalid("--cert and --key are for smart cards"));
        }
        if kind != DeviceKind::Smartcard && algorithm.is_some() {
            return Err(Error::invalid("--algorithm is for smart cards"));
        }
        if key_file.is_some() && algorithm.is_some() {
            return Err(Error::invalid(
                "--algorithm is for the key a card makes; an imported --key brings its own",
            ));
        }
        let (key, card) = if kind == DeviceKind::Smartcard {
            let pin = pin.unwrap_or_else(|| DEFAULT_CARD_PIN.to_string());
            check_card_pin(&pin)?;
            let identity = match (cert, key_file) {
                (Some(c), Some(k)) => Some(card_identity(&c, &k).await?),
                (None, None) => None,
                _ => return Err(Error::invalid("give --cert and --key together")),
            };
            let algorithm = algorithm
                .as_deref()
                .map(CardAlgorithm::parse)
                .transpose()?
                .unwrap_or_default();
            (
                KeySpec::default(),
                CardSpec {
                    pin,
                    identity,
                    algorithm,
                    ..CardSpec::default()
                },
            )
        } else {
            let key = KeySpec {
                presence: presence
                    .as_deref()
                    .map(PresenceMode::parse)
                    .transpose()?
                    .unwrap_or_default(),
                // CTAP 2.0 §5.5.5: at least 4 characters, at most 63 bytes.
                pin: match pin {
                    Some(p) if p.chars().count() < 4 || p.len() > 63 => {
                        return Err(Error::invalid(
                            "a PIN is 4 to 63 bytes, at least 4 characters",
                        ))
                    }
                    p => p,
                },
            };
            (key, CardSpec::default())
        };
        // A VM target replaces backend choice: the device goes into that guest over usbredir.
        let target_vm = match (&vm, via) {
            (Some(name), None | Some(Via::Vm)) => Some(self.vm(name)?),
            (Some(_), Some(other)) => {
                return Err(Error::invalid(format!(
                    "--vm plugs into a guest; --via {} is for the host",
                    other.name()
                )))
            }
            (None, Some(Via::Vm)) => {
                return Err(Error::invalid("name the guest: --vm <name> (see vm list)"))
            }
            (None, _) => None,
        };
        let (backend, warning) = match (&target_vm, &air) {
            (None, None) => {
                let (b, caveat) = self.choose_backend(kind, via, battery)?;
                (Some(b), caveat)
            }
            _ => (None, None),
        };
        // What Windows does with the device, on this computer or in a guest.
        let on_windows = match &target_vm {
            Some(vm) => vm.os == crate::vm::GuestOs::Windows,
            None => cfg!(windows) && backend.is_some(),
        };
        let warning = match (on_windows, kind) {
            // On this computer the usb backend's caveat says it, with what to use instead.
            (true, DeviceKind::Display) if target_vm.is_some() => {
                Some("Windows has no driver for USB displays (GUD), so the display is there but the guest shows no monitor; displays work in Linux guests".to_string())
            }
            _ => warning,
        };

        let id = match id {
            Some(id) => {
                if id.is_empty()
                    || id.len() > 32
                    || !id
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                {
                    return Err(Error::invalid(
                        "device ids are 1-32 letters, digits, '-' or '_'",
                    ));
                }
                if self.lock().contains_key(&id) {
                    return Err(Error::invalid(format!(
                        "a device '{id}' is already plugged"
                    )));
                }
                id
            }
            None => {
                let devices = self.lock();
                (1..)
                    .map(|n| format!("{}{n}", kind.id_prefix()))
                    .find(|c| !devices.contains_key(c))
                    .expect("unbounded")
            }
        };
        let (disk_image, disk_source) = if kind == DeviceKind::Storage {
            let (image, source) =
                storage_image(&format!("{}-{id}", self.session), size, from, image).await?;
            (Some(image), source)
        } else {
            (None, String::new())
        };
        let serial = usb_serial(
            &std::env::var(USER_VAR).unwrap_or_default(),
            &self.session,
            &id,
        );
        let network = match kind {
            DeviceKind::Network => {
                // This daemon's other adapters have subnets too, which the route table may not
                // show yet (no lease, or in a guest): a second one must not get the same.
                let ours: Vec<Subnet> = self
                    .lock()
                    .values()
                    .filter_map(
                        |s| match &*s.state.lock().unwrap_or_else(|e| e.into_inner()) {
                            State::Network(n) => Some(n.subnet),
                            _ => None,
                        },
                    )
                    .collect();
                network_spec(&network, &id, &serial, vm.is_some(), &ours)?
            }
            _ => NetworkSpec::default(),
        };
        let spec = PlugSpec {
            serial,
            id: id.clone(),
            kind,
            name: name
                .or_else(|| gatt.as_ref().and_then(|g| g.name.clone()))
                .unwrap_or_else(|| kind.default_name(model, absolute).to_string()),
            // A model's driver binds by the real controller's ids, so the model brings them.
            vendor_id: vendor_id.unwrap_or(model.ids().unwrap_or(kind.default_usb_ids(absolute)).0),
            product_id: product_id
                .unwrap_or(model.ids().unwrap_or(kind.default_usb_ids(absolute)).1),
            video,
            disk: disk_image.as_ref().map(|i| DiskSpec {
                path: i.path.clone(),
                read_only,
            }),
            key: key.clone(),
            card,
            display,
            model,
            absolute,
            battery,
            ports,
            scanner,
            network,
        };

        // Where the NAT goes out, noted while this computer's default route is still its own.
        // Its sockets are pinned there only when the adapter is to take that route here.
        let way_out = (spec.network.internet == Internet::Nat).then(|| {
            crate::nat::WayOut::of_host(
                target_vm.is_none() && spec.network.route == RouteMode::Default,
            )
        });
        // Backends block while the OS enumerates the device.
        let classic = match (&air, kind) {
            (Some(adapter), DeviceKind::Serial | DeviceKind::Headset) => Some((
                adapter,
                adapter.device.radio().ok_or_else(|| {
                    Error::new(
                        ErrorCode::Unsupported,
                        format!(
                            "the {} backend gives no way onto {}'s radio",
                            adapter.via.name(),
                            adapter.id
                        ),
                    )
                })?,
            )),
            _ => None,
        };
        let plugged: Box<dyn Device> = if let Some((adapter, radio)) = classic {
            if kind == DeviceKind::Serial {
                Box::new(ble::ClassicSerial::plug(
                    &id,
                    &spec.name,
                    &spec.serial,
                    pairing.io,
                    &adapter.id,
                    radio,
                )?)
            } else {
                Box::new(ble::Earbuds::plug(
                    &id,
                    &spec.name,
                    &spec.serial,
                    pairing.io,
                    EarbudsSpec {
                        battery: rest.battery(),
                        wear: rest.wear(),
                    },
                    &adapter.id,
                    radio,
                )?)
            }
        } else if let Some(adapter) = &air {
            let gatt = match &gatt {
                Some(g) => g.clone(),
                None => ble::hid(&spec),
            };
            let peripheral = Peripheral::new(&gatt, &spec.name, &spec.serial, pairing)?;
            let radio = adapter.device.radio().ok_or_else(|| {
                Error::new(
                    ErrorCode::Unsupported,
                    format!(
                        "the {} backend gives no way onto {}'s radio",
                        adapter.via.name(),
                        adapter.id
                    ),
                )
            })?;
            Box::new(ble::BleDevice::plug(
                &id,
                kind,
                &adapter.id,
                radio,
                peripheral,
            )?)
        } else {
            let spec = spec.clone();
            let backend = backend.clone();
            let target_vm = target_vm.clone();
            tokio::task::spawn_blocking(move || match (target_vm, backend) {
                (Some(v), _) => v.plug(&spec),
                (None, Some(b)) => b.plug(&spec),
                (None, None) => Err(Error::internal("no backend chosen")),
            })
            .await
            .map_err(|e| Error::internal(format!("plug task failed: {e}")))??
        };
        if let (Some(way), Some(port)) = (way_out, plugged.network()) {
            port.set_uplink(Box::new(crate::nat::Nat::new(
                self.device_rt.clone(),
                way,
                spec.network.subnet,
                spec.network.prefix6,
            )));
        }
        let slot = Arc::new(Slot {
            id: id.clone(),
            kind,
            via: match (&backend, &air) {
                (Some(b), _) => b.via(),
                (None, Some(_)) => Via::Bluetooth,
                (None, None) => Via::Vm,
            },
            name: spec.name,
            device: plugged,
            state: Mutex::new(match kind {
                DeviceKind::Storage => State::Storage {
                    source: disk_source,
                    read_only,
                },
                DeviceKind::SecurityKey => State::SecurityKey {
                    presence: key.presence,
                },
                DeviceKind::Display => State::Display {
                    native: display,
                    recording: false,
                },
                DeviceKind::Mouse if absolute => State::Mouse {
                    held: Default::default(),
                    absolute: true,
                    at: None,
                },
                DeviceKind::Midi => State::Midi(MidiState {
                    ports,
                    held: Default::default(),
                }),
                DeviceKind::Printer if scanner => State::Printer(PrinterState {
                    scanner: Some(ScannerState::default()),
                    ..PrinterState::default()
                }),
                // The far side starts from what it was plugged with: its subnet, route and domain.
                DeviceKind::Network => State::Network(NetworkState::new(&spec.network)),
                DeviceKind::Ble => State::Ble {
                    gatt: gatt.as_ref().map(|g| g.source.clone()).unwrap_or_default(),
                },
                _ => rest,
            }),
            sequence: tokio::sync::Mutex::new(()),
            reading: tokio::sync::Mutex::new(()),
            feeding: Mutex::new(None),
            filming: Mutex::new(None),
            image: disk_image,
            // A peripheral is wherever its adapter is.
            vm: air.as_ref().map_or(vm, |a| a.vm.clone()),
            warning,
            serial: spec.serial.clone(),
            defaults: Mutex::new(Vec::new()),
            layout: Mutex::new(None),
            adapter: air.as_ref().map(|a| a.id.clone()),
        });
        // In a block of its own, so the guard is gone before the await below.
        let (taken, adapter_gone) = {
            let mut devices = self.lock();
            let taken = devices.contains_key(&id);
            let adapter_gone = air.as_ref().is_some_and(|a| !devices.contains_key(&a.id));
            if !taken && !adapter_gone {
                devices.insert(id.clone(), slot.clone());
            }
            (taken, adapter_gone)
        };
        if taken {
            let _ = slot.device.unplug();
            return Err(Error::invalid(format!(
                "a device '{id}' was plugged concurrently"
            )));
        }
        if adapter_gone {
            let _ = slot.device.unplug();
            return Err(Error::new(
                ErrorCode::NoAdapter,
                "the adapter was unplugged while the peripheral was being plugged",
            )
            .with_fix("agent-hardware plug bluetooth"));
        }
        if default {
            let hub = Arc::clone(self);
            let s = Arc::clone(&slot);
            // A USB device's endpoint appears only once the OS's sound system has bound it.
            let made = tokio::task::spawn_blocking(move || {
                hub.make_default(&s, role.as_deref(), USB_ENDPOINT_WAIT)
            })
            .await
            .map_err(|e| Error::internal(format!("configure task failed: {e}")))?;
            if let Err(e) = made {
                // One envelope: the device with its default, or neither.
                self.lock().remove(&id);
                let _ = self.restore(&slot);
                let _ = slot.unplug();
                return Err(e);
            }
        }
        if !placement.is_empty() {
            let hub = Arc::clone(self);
            let s = Arc::clone(&slot);
            let placed = tokio::task::spawn_blocking(move || hub.place(&s, &placement))
                .await
                .map_err(|e| Error::internal(format!("configure task failed: {e}")))?;
            if let Err(e) = placed {
                // As with --default: the display where it was asked to go, or no display.
                self.lock().remove(&id);
                let _ = self.restore(&slot);
                let _ = slot.unplug();
                return Err(e);
            }
        }
        Ok(describe(&slot))
    }

    /// Point a camera at a pattern, an image or a looping video.
    async fn feed(&self, slot: Arc<Slot>, source: String) -> Result<Value> {
        let Some(sink) = slot.device.video() else {
            return Err(Error::new(
                ErrorCode::WrongKind,
                format!(
                    "{} is a {}, not a camera or microphone",
                    slot.id,
                    slot.kind.name()
                ),
            ));
        };
        let format = sink.format();
        let _seq = slot.sequence.lock().await;
        let shown = match Pattern::parse(&source) {
            Some(pattern) => {
                let pattern = pattern?;
                slot.feeding
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take();
                sink.show_pattern(pattern);
                pattern.name()
            }
            None => {
                let path = std::path::PathBuf::from(&source);
                if !path.is_absolute() {
                    return Err(Error::invalid(format!(
                        "'{source}' is not a pattern (bars, color:<color>) or an absolute path"
                    )));
                }
                if !path.is_file() {
                    return Err(Error::invalid(format!("no file at {}", path.display())));
                }
                if feed::is_image(&path) {
                    let decode = path.clone();
                    let frame = tokio::task::spawn_blocking(move || feed::image(&decode, format))
                        .await
                        .map_err(|e| Error::internal(format!("decode task failed: {e}")))??;
                    slot.feeding
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .take();
                    sink.show_frame(Arc::new(frame));
                } else {
                    let frames = feed::frames_to(slot.clone());
                    let decode = path.clone();
                    let feeding =
                        tokio::task::spawn_blocking(move || feed::video(&decode, frames, format))
                            .await
                            .map_err(|e| Error::internal(format!("decode task failed: {e}")))??;
                    // Replacing the old decoder stops it.
                    *slot.feeding.lock().unwrap_or_else(|e| e.into_inner()) = Some(feeding);
                }
                path.display().to_string()
            }
        };
        *slot.state.lock().unwrap_or_else(|e| e.into_inner()) = State::Camera { source: shown };
        Ok(describe(&slot))
    }

    /// Give a microphone a sound to hear, or an audio file to play once (or loop).
    async fn feed_audio(&self, slot: Arc<Slot>, source: String, looped: bool) -> Result<Value> {
        let _seq = slot.sequence.lock().await;
        let sound = match Sound::parse(&source) {
            Some(sound) => sound?,
            None => {
                let path = std::path::PathBuf::from(&source);
                if !path.is_absolute() {
                    return Err(Error::invalid(format!(
                        "'{source}' is not a sound (silence, tone[:hz], noise) or an absolute path"
                    )));
                }
                if !path.is_file() {
                    return Err(Error::invalid(format!("no file at {}", path.display())));
                }
                let decode = path.clone();
                let samples = tokio::task::spawn_blocking(move || feed::audio(&decode))
                    .await
                    .map_err(|e| Error::internal(format!("decode task failed: {e}")))??;
                Sound::Clip {
                    samples: Arc::new(samples),
                    name: path.display().to_string(),
                    looped,
                }
            }
        };
        let name = sound.name();
        slot.device
            .audio()
            .ok_or_else(|| Error::internal("the microphone lost its audio input"))?
            .play(sound);
        // A headset's microphone hears it; the rest of the headset's state stays.
        let mut state = slot.state.lock().unwrap_or_else(|e| e.into_inner());
        if let State::Headset { source, .. } = &mut *state {
            *source = name;
        } else {
            *state = State::Microphone { source: name };
        }
        drop(state);
        Ok(describe(&slot))
    }

    /// Start recording what a speaker plays, or stop and report it (saving a WAV to `out`).
    async fn record(&self, slot: Arc<Slot>, stop: bool, out: Option<String>) -> Result<Value> {
        let Some(recorder) = slot.device.recorder() else {
            return Err(Error::new(
                ErrorCode::WrongKind,
                format!(
                    "{} is a {}, not a speaker, headset, display or network adapter",
                    slot.id,
                    slot.kind.name()
                ),
            ));
        };
        let _seq = slot.sequence.lock().await;
        let set_recording = |on: bool| {
            let mut state = slot.state.lock().unwrap_or_else(|e| e.into_inner());
            if let State::Headset { recording, .. } = &mut *state {
                *recording = on;
            } else {
                *state = State::Speaker { recording: on };
            }
        };
        if !stop {
            if out.is_some() {
                return Err(Error::invalid(format!(
                    "--out goes with --stop: agent-hardware record {} --stop --out <file>",
                    slot.id
                )));
            }
            recorder.start();
            set_recording(true);
            return Ok(describe(&slot));
        }
        // Check where the file goes before ending the recording, so a typo doesn't lose it.
        let path = save_path(out)?;
        let Some(recording) = recorder.stop() else {
            return Err(Error::invalid(format!(
                "{0} is not recording; start with: agent-hardware record {0}",
                slot.id
            )));
        };
        set_recording(false);
        let mut v = json!({ "recording": recording.summary() });
        if let Some(path) = path {
            let target = path.clone();
            tokio::task::spawn_blocking(move || std::fs::write(&target, recording.wav()))
                .await
                .map_err(|e| Error::internal(format!("write task failed: {e}")))?
                .map_err(|e| Error::from_io(&format!("writing {}", path.display()), &e))?;
            v["saved"] = json!(path);
        }
        v["device"] = describe(&slot);
        Ok(v)
    }

    /// The backend for `kind`: the one named, or the most faithful available one, passing over
    /// one with a caveat when another can do it. Returns the caveat of the one chosen, if any.
    /// The backend that plugs `kind`: `via` if given, else the first usable one, preferring
    /// one with no caveat. With `battery`, only a backend that can carry the device's battery.
    fn choose_backend(
        &self,
        kind: DeviceKind,
        via: Option<Via>,
        battery: bool,
    ) -> Result<(Arc<dyn Backend>, Option<String>)> {
        let mut candidates: Vec<_> = self
            .backends
            .iter()
            .filter(|b| b.kinds().contains(&kind) && via.is_none_or(|v| b.via() == v))
            .collect();
        if battery && !candidates.is_empty() {
            let without: Vec<_> = candidates
                .iter()
                .filter(|b| !b.battery(kind))
                .map(|b| b.via().name())
                .collect();
            candidates.retain(|b| b.battery(kind));
            if candidates.is_empty() {
                return Err(Error::new(ErrorCode::Unsupported, format!("{} cannot give a {} a battery of its own: it has no HID reports to carry one", without.join(", "), kind.name()))
                    .with_details(json!({ "platform": platform() })));
            }
        }
        if candidates.is_empty() {
            let what = via
                .map(|v| format!(" through {}", v.name()))
                .unwrap_or_default();
            return Err(Error::new(
                ErrorCode::Unsupported,
                format!("this OS has no backend for a {}{what} yet", kind.name()),
            )
            .with_details(json!({ "platform": platform() })));
        }
        let statuses: Vec<_> = candidates.iter().map(|b| b.status()).collect();
        let caveats: Vec<_> = candidates.iter().map(|b| b.caveat(kind)).collect();
        let usable = |i: &usize| statuses[*i].available;
        if let Some(i) = (0..candidates.len())
            .filter(usable)
            .find(|i| caveats[*i].is_none())
            .or_else(|| (0..candidates.len()).find(usable))
        {
            return Ok((Arc::clone(candidates[i]), caveats[i].clone()));
        }
        let fix = statuses.iter().find_map(|s| s.fix.clone());
        let reasons: Vec<_> = statuses
            .iter()
            .filter_map(|s| s.reason.as_ref().map(|r| format!("{}: {r}", s.via.name())))
            .collect();
        let mut err = Error::new(
            ErrorCode::BackendUnavailable,
            format!("cannot plug a {}: {}", kind.name(), reasons.join("; ")),
        )
        .with_details(json!({ "backends": statuses }));
        if let Some(fix) = fix {
            err = err.with_fix(fix);
        }
        Err(err)
    }

    /// Unplug everything, putting back what this daemon changed about each device first;
    /// returns the ids and what was put back.
    fn unplug_all(&self) -> (Vec<String>, Vec<Value>) {
        let slots: Vec<_> = std::mem::take(&mut *self.lock()).into_values().collect();
        // Last plugged first, so each default goes back past the ones set after it.
        let mut restored = Vec::new();
        for slot in slots.iter().rev() {
            restored.extend(self.restore(slot));
        }
        for slot in &slots {
            if let Err(e) = slot.unplug() {
                eprintln!("unplugging {}: {e}", slot.id);
            }
        }
        (slots.into_iter().map(|s| s.id.clone()).collect(), restored)
    }

    fn host(&self) -> Result<&dyn HostSettings> {
        let host = self.host.as_deref().ok_or_else(|| {
            Error::new(
                ErrorCode::Unsupported,
                "agent-hardware has no host settings for this OS yet",
            )
            .with_details(json!({ "platform": platform() }))
        })?;
        let status = host.audio_status();
        if !status.available {
            let mut err = Error::new(
                ErrorCode::BackendUnavailable,
                status
                    .reason
                    .clone()
                    .unwrap_or_else(|| "the sound system does not answer".into()),
            )
            .with_details(json!({ "host_settings": status }));
            if let Some(fix) = status.fix {
                err = err.with_fix(fix);
            }
            return Err(err);
        }
        Ok(host)
    }

    /// The OS's id for a device's sound endpoint: the one its backend made, or, for a USB
    /// device, the one the sound system made of it, waiting up to `wait` for it to appear.
    fn endpoint(
        &self,
        host: &dyn HostSettings,
        slot: &Slot,
        direction: AudioDirection,
        wait: Duration,
    ) -> Result<String> {
        if let Some(e) = slot.device.audio_endpoint() {
            return Ok(e);
        }
        if slot.via != Via::Usb {
            return Err(Error::new(
                ErrorCode::Unsupported,
                format!(
                    "the {} backend names no sound endpoint for {}",
                    slot.via.name(),
                    slot.id
                ),
            ));
        }
        let until = Instant::now() + wait;
        loop {
            if let Some(e) = host.endpoint_of_usb(direction, &slot.serial) {
                return Ok(e);
            }
            if Instant::now() >= until {
                return Err(Error::new(
                    ErrorCode::BackendUnavailable,
                    format!("the sound system lists no {} endpoint for {} (USB serial {}) yet", direction.name(), slot.id, slot.serial),
                )
                .with_details(json!({ "hint": "see `agent-hardware host audio` for what it lists; a sound server in another machine or distro (WSLg's) cannot see this computer's USB devices" })));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// Make a microphone or speaker the OS's default for `role` (all roles for `None`),
    /// recording what each change replaced. Blocking.
    fn make_default(&self, slot: &Slot, role: Option<&str>, wait: Duration) -> Result<()> {
        let direction = AudioDirection::of(slot.kind).ok_or_else(|| {
            wrong_kind(
                slot,
                "only microphones and speakers have a default sound device",
            )
        })?;
        if slot.vm.is_some() {
            return Err(Error::new(
                ErrorCode::Unsupported,
                format!(
                    "{} is in a VM: its default sound device is the guest's to set",
                    slot.id
                ),
            ));
        }
        let host = self.host()?;
        let roles = chosen_roles(
            direction,
            AudioRole::parse_choice(role.unwrap_or("all"))?,
            host.roles(direction),
        )?;
        let ours = self.endpoint(host, slot, direction, wait)?;
        let mut defaults = slot.defaults.lock().unwrap_or_else(|e| e.into_inner());
        // Every role's default before anything changes: on Windows, setting the console role
        // sets the multimedia one with it, so reading each just before setting it would find
        // multimedia already ours and record nothing to put back.
        let before: Vec<(AudioRole, Option<String>)> = roles
            .iter()
            .map(|&r| host.default_endpoint(direction, r).map(|d| (r, d)))
            .collect::<Result<_>>()?;
        let mut result = Ok(());
        for (role, previous) in before {
            if previous.as_deref() == Some(ours.as_str()) {
                // Already ours, by our doing or the OS's (a new device can become the
                // default by itself); there is nothing of ours to put back in the second case.
                continue;
            }
            let now = match host.default_endpoint(direction, role) {
                Ok(n) => n,
                Err(e) => {
                    result = Err(e);
                    break;
                }
            };
            if now.as_deref() != Some(ours.as_str()) {
                if let Err(e) = host.set_default_endpoint(direction, role, &ours) {
                    result = Err(e);
                    break;
                }
            }
            let change = AudioDefaultChange {
                direction,
                role,
                ours: ours.clone(),
                previous,
            };
            // Set again after someone else changed it: what it replaces now is theirs.
            defaults.retain(|c| !(c.role == role && c.direction == direction));
            defaults.push(change.clone());
            self.audio_history
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(change);
            drop(defaults);
            self.save_host();
            defaults = slot.defaults.lock().unwrap_or_else(|e| e.into_inner());
            match host.default_endpoint(direction, role) {
                Ok(Some(now)) if now == ours => {}
                now => {
                    result = Err(Error::internal(format!(
                        "the OS took {ours} as the default {} {} but reports {:?}",
                        direction.name(),
                        role.name(),
                        now.ok().flatten()
                    )));
                    break;
                }
            }
        }
        result
    }

    /// Put back the defaults this daemon set for a device, as [`plan_restore`] decides; what
    /// was done, one entry a role. Blocking.
    fn restore(&self, slot: &Slot) -> Vec<Value> {
        let mut done = Vec::new();
        if let Some(entry) = self.restore_layout(slot) {
            done.push(entry);
        }
        // Put back or not, the change is done with; the record forgets it only now, so a
        // crash in the middle leaves it for the next daemon.
        if slot
            .layout
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .is_some()
        {
            self.save_host();
        }
        let changes: Vec<AudioDefaultChange> =
            std::mem::take(&mut *slot.defaults.lock().unwrap_or_else(|e| e.into_inner()));
        if changes.is_empty() {
            return done;
        }
        let history = self
            .audio_history
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        for change in changes.iter().rev() {
            let mut entry =
                json!({ "device": slot.id, "direction": change.direction, "role": change.role });
            let Some(host) = self.host.as_deref() else {
                break;
            };
            let current = host
                .default_endpoint(change.direction, change.role)
                .ok()
                .flatten();
            match plan_restore(change, current.as_deref(), &history, |e| {
                host.exists(change.direction, e)
            }) {
                Restore::Put(to) => {
                    match host.set_default_endpoint(change.direction, change.role, &to) {
                        Ok(()) => {
                            entry["restored"] = json!(true);
                            entry["to"] = json!(to);
                        }
                        Err(e) => {
                            entry["restored"] = json!(false);
                            entry["reason"] =
                                json!(format!("putting back {to} failed: {}", e.message));
                        }
                    }
                }
                Restore::Leave(reason) => {
                    entry["restored"] = json!(false);
                    entry["reason"] = json!(reason);
                }
            }
            done.push(entry);
        }
        self.save_host();
        done
    }

    /// Put the user's displays back where they were before a display of ours moved them, as
    /// [`plan_layout_restore`] decides. Blocking.
    fn restore_layout(&self, slot: &Slot) -> Option<Value> {
        let change = slot
            .layout
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()?;
        let host = self.host.as_deref()?;
        let mut entry = json!({ "device": slot.id, "setting": "displays" });
        let displays = match host.displays(&[]) {
            Ok(d) => d,
            Err(e) => {
                entry["restored"] = json!(false);
                entry["reason"] = json!(format!("reading the displays failed: {}", e.message));
                return Some(entry);
            }
        };
        match plan_layout_restore(&change, &displays, &host.display_status()) {
            Restore::Put(arrangement) => match host.arrange(&arrangement) {
                Ok(()) => {
                    entry["restored"] = json!(true);
                    entry["to"] = json!(change.before);
                }
                Err(e) => {
                    entry["restored"] = json!(false);
                    entry["reason"] =
                        json!(format!("arranging the displays failed: {}", e.message));
                }
            },
            // Placing ours moved none of the user's displays: nothing to say.
            Restore::Leave(reason) if reason.is_empty() => return None,
            Restore::Leave(reason) => {
                entry["restored"] = json!(false);
                entry["reason"] = json!(reason);
            }
        }
        Some(entry)
    }

    fn display_host(&self) -> Result<&dyn HostSettings> {
        let host = self.host.as_deref().ok_or_else(|| {
            Error::new(
                ErrorCode::Unsupported,
                "agent-hardware has no host settings for this OS yet",
            )
            .with_details(json!({ "platform": platform() }))
        })?;
        let status = host.display_status();
        if !status.available {
            return Err(Error::new(
                ErrorCode::Unsupported,
                status
                    .reason
                    .clone()
                    .unwrap_or_else(|| "displays cannot be placed here".into()),
            )
            .with_details(
                json!({ "platform": platform(), "host_settings": { "displays": status } }),
            ));
        }
        Ok(host)
    }

    /// The OS's id for the display a slot is.
    fn display_of(&self, slot: &Slot) -> Result<String> {
        if slot.device.monitor().is_none() {
            return Err(wrong_kind(
                slot,
                "only a display has a place on the desktop",
            ));
        }
        if slot.vm.is_some() {
            return Err(Error::new(
                ErrorCode::Unsupported,
                format!("{} is in a VM: its place is the guest's to set", slot.id),
            ));
        }
        self.os_display(slot).ok_or_else(|| {
            Error::new(
                ErrorCode::Unsupported,
                format!(
                    "the {} backend names no display the OS lists for {}",
                    slot.via.name(),
                    slot.id
                ),
            )
        })
    }

    /// The OS's id for a slot's display: the backend's, or for a USB display the one whose
    /// EDID carries its serial. `None` for any other device, or one in a VM.
    fn os_display(&self, slot: &Slot) -> Option<String> {
        if slot.vm.is_some() {
            return None;
        }
        slot.device.display_id().or_else(|| {
            (slot.via == Via::Usb && slot.kind == DeviceKind::Display)
                .then(|| self.host.as_deref()?.display_of_usb(&slot.serial))
                .flatten()
        })
    }

    /// Put a display where `args` says, recording where the user's displays were first.
    /// Blocking.
    fn place(&self, slot: &Slot, args: &PlacementArgs) -> Result<()> {
        let placement = args.parse()?;
        if let Some(name) = &args.compositor {
            let host = self.host.as_deref().ok_or_else(|| {
                Error::new(
                    ErrorCode::Unsupported,
                    "agent-hardware has no host settings for this OS yet",
                )
            })?;
            host.choose_compositor(name)?;
        }
        let host = self.display_host()?;
        let ours = self.display_of(slot)?;
        let status = host.display_status();
        // A display just plugged may not be online yet, or offer its modes: the OS takes it
        // into use on its own time.
        let until = Instant::now() + Duration::from_secs(3);
        let displays = loop {
            let displays = host.displays(std::slice::from_ref(&ours))?;
            if displays
                .iter()
                .any(|d| d.id == ours && d.mirrors.is_none() && !d.modes.is_empty())
                || Instant::now() >= until
            {
                break displays;
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        let slots: Vec<Arc<Slot>> = self.lock().values().cloned().collect();
        let named = |name: &str| {
            slots
                .iter()
                .find(|s| s.id == name)
                .and_then(|s| self.os_display(s))
        };
        let arrangement = plan_arrangement(&displays, &ours, &placement, &status, named)?;
        let before = DisplayLayout::of(&displays, &ours);
        host.arrange(&arrangement)?;
        let after = host.displays(std::slice::from_ref(&ours))?;
        {
            let mut layout = slot.layout.lock().unwrap_or_else(|e| e.into_inner());
            let before = layout.take().map_or(before, |c| c.before);
            *layout = Some(DisplayChange {
                display: ours.clone(),
                before,
                left: DisplayLayout::of(&after, &ours),
            });
        }
        self.save_host();
        // Say so if the OS put it elsewhere than asked (it keeps the desktop in one piece).
        let me = after.iter().find(|d| d.id == ours);
        let want = arrangement
            .origins
            .iter()
            .find(|(id, _)| *id == ours)
            .map(|(_, o)| *o);
        let got = me.map(|d| [d.bounds[0], d.bounds[1]]);
        // A platform with no primary (wlroots) reports none, so there is nothing to compare.
        let primary_ok =
            !status.primary || me.is_some_and(|d| d.primary == (arrangement.primary == ours));
        let mode_ok = arrangement.mode.as_ref().is_none_or(|(_, m)| {
            me.and_then(|d| d.mode)
                .is_some_and(|now| now.width == m.width && now.height == m.height)
        });
        let rotation_ok = arrangement
            .rotation
            .as_ref()
            .is_none_or(|(_, r)| me.is_some_and(|d| d.rotation == *r));
        if want != got || !primary_ok || !mode_ok || !rotation_ok {
            return Err(Error::internal(format!("the OS did not take the arrangement for {}", slot.id)).with_details(json!({
                "asked": {
                    "origin": want,
                    "primary": arrangement.primary == ours,
                    "mode": arrangement.mode.as_ref().map(|(_, m)| m.name()),
                    "rotation": arrangement.rotation.as_ref().map(|(_, r)| r),
                },
                "now": me.map(|d| json!({ "bounds": d.bounds, "primary": d.primary, "mode": d.mode.map(|m| m.name()), "rotation": d.rotation })),
            })));
        }
        Ok(())
    }

    /// The OS's displays and which is the primary, each of ours named by its device id.
    /// Blocking.
    fn host_displays(&self) -> Result<Value> {
        let host = self.display_host()?;
        let slots: Vec<Arc<Slot>> = self.lock().values().cloned().collect();
        let ours: Vec<(String, String)> = slots
            .iter()
            .filter_map(|s| Some((self.os_display(s)?, s.id.clone())))
            .collect();
        let displays: Vec<Value> = host
            .displays(&[])?
            .into_iter()
            .map(|d| {
                let mut v = json!(d);
                if let Some((_, id)) = ours.iter().find(|(os, _)| *os == d.id) {
                    v["device"] = json!(id);
                }
                v
            })
            .collect();
        Ok(json!({ "via": host.display_status().via, "displays": displays }))
    }

    /// Record every change not yet put back, for the next daemon if this one dies.
    fn save_host(&self) {
        let slots: Vec<Arc<Slot>> = self.lock().values().cloned().collect();
        let changes: Vec<AudioDefaultChange> = slots
            .iter()
            .flat_map(|s| s.defaults.lock().unwrap_or_else(|e| e.into_inner()).clone())
            .collect();
        let layouts: Vec<DisplayChange> = slots
            .iter()
            .filter_map(|s| s.layout.lock().unwrap_or_else(|e| e.into_inner()).clone())
            .collect();
        host::save(&self.session, &changes, &layouts);
    }

    /// The OS's sound endpoints and defaults, each of ours named by its device id. Blocking.
    fn host_audio(&self) -> Result<Value> {
        let host = self.host()?;
        let slots: Vec<Arc<Slot>> = self.lock().values().cloned().collect();
        let ours: Vec<(String, String)> = slots
            .iter()
            .filter_map(|s| {
                let direction = AudioDirection::of(s.kind)?;
                let endpoint = s.device.audio_endpoint().or_else(|| {
                    (s.via == Via::Usb && s.vm.is_none())
                        .then(|| host.endpoint_of_usb(direction, &s.serial))
                        .flatten()
                })?;
                Some((endpoint, s.id.clone()))
            })
            .collect();
        let endpoints: Vec<Value> = host
            .endpoints()?
            .into_iter()
            .map(|e| {
                let mut v = json!(e);
                if let Some((_, id)) = ours.iter().find(|(endpoint, _)| *endpoint == e.id) {
                    v["device"] = json!(id);
                }
                v
            })
            .collect();
        Ok(json!({ "via": host.audio_status().via, "endpoints": endpoints }))
    }
}

/// The refusal of a battery state at which this computer's OS would act on itself.
fn critical(battery: &BatteryState, policy: &CriticalPolicy) -> Error {
    let at = match policy.minutes {
        Some(m) => format!("{} minutes left on battery is at or under this computer's critical time left ({m} minutes)", battery.minutes),
        None => format!("{}% on battery is at or under this computer's critical battery level ({}%)", battery.level, policy.level),
    };
    let keep = match policy.minutes {
        Some(m) => format!("more than {m} minutes left"),
        None => format!("above {}%", policy.level),
    };
    Error::new(ErrorCode::Disruptive, format!("{at}, where its OS would {}: this computer, not a test machine", policy.action))
        .with_fix(format!(
            "try a critical battery in a VM (plug battery --vm <name>); here, keep it {keep} or on the charger, or pass --allow-critical if this computer should {}",
            policy.action
        ))
        .with_details(json!({ "battery": battery, "policy": policy }))
}

/// What a network adapter is plugged with. On this computer it offers no default route unless
/// asked, so it cannot take the computer's own traffic; in a guest a default route is what a
/// network is for. The subnet is chosen clear of this computer's routes (a guest's are not
/// known to us, and its own NAT is behind its own adapter).
fn network_spec(
    args: &NetworkArgs,
    id: &str,
    serial: &str,
    in_vm: bool,
    ours: &[Subnet],
) -> Result<NetworkSpec> {
    let route = match args.route.as_deref() {
        Some(r) => RouteMode::parse(r)?,
        None if in_vm => RouteMode::Default,
        None => RouteMode::Link,
    };
    if args.allow_default_route && route != RouteMode::Default {
        return Err(Error::invalid(
            "--allow-default-route goes with --route default",
        ));
    }
    if route == RouteMode::Default && !in_vm && !args.allow_default_route {
        return Err(Error::new(
            ErrorCode::Disruptive,
            "--route default offers this computer a default route through the adapter: its own traffic, not a test machine's, would go to the fake network and fail",
        )
        .with_fix(format!(
            "plug it into a VM (plug network --vm <name>), where default is the default; here, --route domain resolves {id}.test names through it and leaves the rest alone; or pass --allow-default-route if this computer's traffic should go there"
        )));
    }
    let mut routes = if in_vm { Vec::new() } else { host_routes() };
    routes.extend_from_slice(ours);
    let subnet = match args.subnet.as_deref() {
        Some(s) => {
            let subnet = Subnet::parse(s)?;
            if let Some(clash) = routes.iter().find(|r| r.prefix > 0 && r.overlaps(&subnet)) {
                return Err(Error::invalid(format!("{subnet} overlaps {clash}, which this computer or another adapter of this session already has")).with_fix("leave out --subnet for a free one"));
            }
            subnet
        }
        None => Subnet::choose(&routes)?,
    };
    let mac = args.mac.as_deref().map(Mac::parse).transpose()?;
    if mac == Some(Mac::of_gateway(&subnet)) {
        return Err(Error::invalid(format!(
            "{} is the gateway's MAC address on {subnet}",
            Mac::of_gateway(&subnet)
        ))
        .with_fix("give another --mac, or leave it out"));
    }
    Ok(NetworkSpec {
        route,
        ip: args
            .ip
            .as_deref()
            .map(IpMode::parse)
            .transpose()?
            .unwrap_or(IpMode::Dual),
        subnet,
        prefix6: ula_prefix(serial),
        mac,
        seed: args.seed,
        domain: format!("{}.test", id.to_ascii_lowercase()),
        portal: args.portal,
        internet: args
            .internet
            .as_deref()
            .map(Internet::parse)
            .transpose()?
            .unwrap_or(Internet::Off),
        metered: args.metered,
    })
}

/// The IPv4 subnets this computer routes.
fn host_routes() -> Vec<Subnet> {
    #[cfg(target_os = "linux")]
    {
        agent_hardware_linux::ipv4_routes()
    }
    #[cfg(windows)]
    {
        agent_hardware_windows::ipv4_routes()
    }
    #[cfg(target_os = "macos")]
    {
        agent_hardware_macos::ipv4_routes()
    }
    #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
    {
        Vec::new()
    }
}

/// What this computer's OS does at its critical battery level, if anything.
fn critical_battery() -> Option<CriticalPolicy> {
    #[cfg(target_os = "linux")]
    {
        agent_hardware_linux::critical_battery()
    }
    #[cfg(windows)]
    {
        agent_hardware_windows::critical_battery()
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        None
    }
}

/// The keyboard layout this computer turns keys into text with: a table `type` has, or what
/// the layout is if it has none; `None` when the OS does not say.
fn host_layout() -> Option<std::result::Result<Layout, String>> {
    #[cfg(target_os = "linux")]
    {
        agent_hardware_linux::keyboard_layout()
            .map(|(layout, variant)| Layout::from_xkb(&layout, &variant))
    }
    #[cfg(windows)]
    {
        agent_hardware_windows::keyboard_layout().map(Layout::from_windows_hkl)
    }
    #[cfg(target_os = "macos")]
    {
        agent_hardware_macos::keyboard_layout().map(|id| Layout::from_macos(&id))
    }
    #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
    {
        None
    }
}

fn platform() -> Value {
    #[cfg(target_os = "linux")]
    {
        agent_hardware_linux::platform()
    }
    #[cfg(windows)]
    {
        agent_hardware_windows::platform()
    }
    #[cfg(target_os = "macos")]
    {
        agent_hardware_macos::platform()
    }
    #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
    {
        json!({ "os": std::env::consts::OS })
    }
}

/// Apply one event: validate it against the state, render it, and only then commit the state,
/// so a backend failure never leaves the reported state ahead of the OS. A release that finds
/// no host is committed all the same: the key is up, and a host that left holds none. `true`
/// when it changed the state (a press of a key already down does not).
fn apply(slot: &Slot, event: InputEvent) -> Result<bool> {
    send(&slot.state, slot.device.as_ref(), event)
}

fn send(state: &Mutex<State>, device: &dyn Device, event: InputEvent) -> Result<bool> {
    let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
    let mut next = state.clone();
    if !next.apply(&event)? {
        return Ok(false);
    }
    let sent = device.send(&event, &next);
    if sent.is_ok()
        || (event.releases()
            && sent
                .as_ref()
                .is_err_and(|e| e.code == ErrorCode::NotConnected))
    {
        *state = next;
    }
    sent.map(|_| true)
}

/// Change what a device tells the host about itself (its battery, where it is worn), and have
/// it report that. As with
/// `apply`, the state changes only once the backend has sent it.
fn update(slot: &Slot, change: impl FnOnce(&mut State) -> Result<()>) -> Result<()> {
    let mut state = slot.state.lock().unwrap_or_else(|e| e.into_inner());
    let mut next = state.clone();
    change(&mut next)?;
    slot.device.report(&next)?;
    *state = next;
    Ok(())
}

/// Press `buttons` in order. When one fails (a key this backend has no code for), what this
/// call pressed is released again, so a failed chord leaves no modifier down; what was held
/// before stays held.
fn press_all(slot: &Slot, buttons: &[Pressable]) -> Result<()> {
    let mut pressed = Vec::new();
    for b in buttons {
        match apply(slot, b.event(true)) {
            Ok(changed) => {
                if changed {
                    pressed.push(*b);
                }
            }
            Err(e) => {
                for b in pressed.iter().rev() {
                    let _ = apply(slot, b.event(false));
                }
                return Err(e);
            }
        }
    }
    Ok(())
}

/// The disk a new storage device serves: an existing image, or a new FAT image, blank or
/// holding a directory's files. Returns it and what `state.source` says.
async fn storage_image(
    name: &str,
    size: Option<String>,
    from: Option<String>,
    image: Option<String>,
) -> Result<(disk::Image, String)> {
    let absolute = |p: &str| {
        let path = std::path::PathBuf::from(p);
        if path.is_absolute() {
            Ok(path)
        } else {
            Err(Error::invalid(format!("{p} is not an absolute path")))
        }
    };
    match (from, image) {
        (Some(_), Some(_)) => Err(Error::invalid("give --from or --image, not both")),
        (None, Some(image)) => {
            if size.is_some() {
                return Err(Error::invalid(
                    "--size does not apply to --image: the image's size is the disk's",
                ));
            }
            Ok((disk::Image::existing(absolute(&image)?)?, image))
        }
        (from, None) => {
            let size = size.as_deref().map(parse_bytes).transpose()?;
            let dir = from.as_deref().map(absolute).transpose()?;
            let name = name.to_string();
            let image = tokio::task::spawn_blocking(move || {
                disk::Image::create(&name, size, dir.as_deref())
            })
            .await
            .map_err(|e| Error::internal(format!("image task failed: {e}")))??;
            Ok((image, from.unwrap_or_else(|| "blank".into())))
        }
    }
}

/// The files on a storage device's disk; with `out`, a copy of them there.
async fn files(slot: &Slot, out: Option<String>) -> Result<Value> {
    let Some(image) = &slot.image else {
        return Err(Error::new(
            ErrorCode::WrongKind,
            format!(
                "{} is a {}, not a storage device",
                slot.id,
                slot.kind.name()
            ),
        ));
    };
    let out = out.map(std::path::PathBuf::from);
    if let Some(o) = &out {
        if !o.is_absolute() {
            return Err(Error::invalid(format!(
                "{} is not an absolute path",
                o.display()
            )));
        }
    }
    let path = image.path.clone();
    let dest = out.clone();
    let listing = tokio::task::spawn_blocking(move || disk::files(&path, dest.as_deref()))
        .await
        .map_err(|e| Error::internal(format!("listing task failed: {e}")))??;
    let mut v = json!(listing);
    if let Some(o) = out {
        v["copied_to"] = json!(o);
    }
    Ok(v)
}

/// A printer's jobs; with `out`, each job's document saved there as received, and each page of
/// a raster job (PWG Raster, Apple Raster) as a PNG. PDF and the other formats are saved as
/// they came: nothing here renders them.
async fn jobs(slot: &Arc<Slot>, out: Option<String>, job: Option<u32>) -> Result<Value> {
    if let Some(printer) = slot.device.printer3d() {
        return prints(&slot.id, printer, out, job).await;
    }
    let printer = slot
        .device
        .printer()
        .ok_or_else(|| wrong_kind(slot, "jobs takes a printer or a 3D printer"))?;
    let mut jobs = printer.jobs();
    if let Some(id) = job {
        let ids: Vec<u32> = jobs.iter().map(|j| j.id).collect();
        jobs.retain(|j| j.id == id);
        if jobs.is_empty() {
            return Err(Error::invalid(format!("{} has no job {id}", slot.id))
                .with_details(json!({ "jobs": ids })));
        }
    }
    let Some(out) = out else {
        return Ok(json!({ "jobs": jobs }));
    };
    let dir = std::path::PathBuf::from(&out);
    if !dir.is_absolute() {
        return Err(Error::invalid(format!("{out} is not an absolute path")));
    }
    let documents: Vec<_> = jobs.iter().map(|j| printer.document(j.id)).collect();
    let saved = tokio::task::spawn_blocking(move || -> Result<Vec<Value>> {
        std::fs::create_dir_all(&dir).map_err(|e| Error::from_io(&format!("creating {}", dir.display()), &e))?;
        let mut listed = Vec::new();
        for (j, document) in jobs.iter().zip(documents) {
            let mut entry = json!(j);
            let Some(doc) = document else {
                entry["files"] = json!([]);
                entry["not_saved"] = json!(match j.state {
                    JobState::Pending => "the job's document has not all arrived yet",
                    JobState::Canceled | JobState::Aborted => "the job ended before the printer kept a whole document",
                    JobState::Completed | JobState::ProcessingStopped => "the printer no longer holds this job's document: it keeps 512 MiB of documents, and drops the oldest",
                });
                listed.push(entry);
                continue;
            };
            let path = dir.join(format!("job-{}.{}", j.id, extension(&j.format)));
            std::fs::write(&path, doc.as_slice()).map_err(|e| Error::from_io(&format!("writing {}", path.display()), &e))?;
            let mut files = vec![path.display().to_string()];
            if matches!(j.format.as_str(), agent_hardware_core::PWG_RASTER | agent_hardware_core::URF) {
                let mut n = 0;
                let decoded = agent_hardware_core::raster_pages(&j.format, &doc, |page| {
                    n += 1;
                    let png = dir.join(format!("job-{}-page-{n}.png", j.id));
                    let png = png.display().to_string();
                    write_png(&png, page.width, page.height, &page.rgb)?;
                    files.push(png);
                    Ok(())
                });
                if let Err(e) = decoded {
                    entry["not_converted"] = json!(e.message);
                }
            }
            entry["files"] = json!(files);
            listed.push(entry);
        }
        Ok(listed)
    })
    .await
    .map_err(|e| Error::internal(format!("saving task failed: {e}")))??;
    Ok(json!({ "jobs": saved, "saved_to": out }))
}

/// A 3D printer's prints; with `out`, each one's G-code as the printer ran it, and a picture of
/// what it laid on the bed.
async fn prints(
    id: &str,
    printer: &dyn Printer3d,
    out: Option<String>,
    job: Option<u32>,
) -> Result<Value> {
    let mut prints = printer.prints();
    if let Some(n) = job {
        let ids: Vec<u32> = prints.iter().map(|p| p.id).collect();
        prints.retain(|p| p.id == n);
        if prints.is_empty() {
            return Err(
                Error::invalid(format!("{id} has no job {n}")).with_details(json!({ "jobs": ids }))
            );
        }
    }
    let Some(out) = out else {
        return Ok(json!({ "jobs": prints }));
    };
    let dir = std::path::PathBuf::from(&out);
    if !dir.is_absolute() {
        return Err(Error::invalid(format!("{out} is not an absolute path")));
    }
    let held: Vec<_> = prints
        .iter()
        .map(|p| (printer.gcode(p.id), printer.laid(p.id)))
        .collect();
    let saved = tokio::task::spawn_blocking(move || -> Result<Vec<Value>> {
        std::fs::create_dir_all(&dir)
            .map_err(|e| Error::from_io(&format!("creating {}", dir.display()), &e))?;
        let mut listed = Vec::new();
        for (p, (gcode, laid)) in prints.iter().zip(held) {
            let mut entry = json!(p);
            let mut files = Vec::new();
            match gcode {
                Some(gcode) => {
                    let path = dir.join(format!("print-{}.gcode", p.id));
                    std::fs::write(&path, gcode.as_slice())
                        .map_err(|e| Error::from_io(&format!("writing {}", path.display()), &e))?;
                    files.push(path.display().to_string());
                }
                None => {
                    entry["not_saved"] = json!("the printer no longer holds this print's G-code: it keeps 1 GiB, and drops the oldest");
                }
            }
            if let Some(picture) = laid.and_then(|l| l.picture()) {
                let path = dir.join(format!("print-{}.png", p.id)).display().to_string();
                write_png(&path, picture.width, picture.height, &picture.rgb)?;
                files.push(path);
            }
            entry["files"] = json!(files);
            listed.push(entry);
        }
        Ok(listed)
    })
    .await
    .map_err(|e| Error::internal(format!("saving task failed: {e}")))??;
    Ok(json!({ "jobs": saved, "saved_to": out }))
}

/// A scanner's scans; with `out`, each delivered page saved there as the host received it.
async fn scans(slot: &Arc<Slot>, out: Option<String>, job: Option<u32>) -> Result<Value> {
    let scanner = slot.device.scanner().ok_or_else(|| {
        wrong_kind(
            slot,
            "scans takes a scanner, or a printer plugged with --scanner",
        )
    })?;
    let mut scans = scanner.scans();
    if let Some(id) = job {
        let ids: Vec<u32> = scans.iter().map(|j| j.id).collect();
        scans.retain(|j| j.id == id);
        if scans.is_empty() {
            return Err(Error::invalid(format!("{} has no scan {id}", slot.id))
                .with_details(json!({ "scans": ids })));
        }
    }
    let Some(out) = out else {
        return Ok(json!({ "scans": scans }));
    };
    let dir = std::path::PathBuf::from(&out);
    if !dir.is_absolute() {
        return Err(Error::invalid(format!("{out} is not an absolute path")));
    }
    let images: Vec<Vec<_>> = scans
        .iter()
        .map(|j| {
            (0..j.pages.len())
                .map(|n| scanner.scanned(j.id, n))
                .collect()
        })
        .collect();
    let saved = tokio::task::spawn_blocking(move || -> Result<Vec<Value>> {
        std::fs::create_dir_all(&dir).map_err(|e| Error::from_io(&format!("creating {}", dir.display()), &e))?;
        let mut listed = Vec::new();
        for (j, images) in scans.iter().zip(images) {
            let mut entry = json!(j);
            let mut files = Vec::new();
            for (n, image) in images.into_iter().enumerate() {
                let Some(image) = image else { continue };
                let path = dir.join(format!("scan-{}-page-{}.{}", j.id, n + 1, extension(&j.format)));
                std::fs::write(&path, image.as_slice()).map_err(|e| Error::from_io(&format!("writing {}", path.display()), &e))?;
                files.push(path.display().to_string());
            }
            if files.len() < j.pages.len() {
                entry["not_saved"] = json!("the scanner no longer holds some pages: it keeps 256 MiB of scans, and drops the oldest");
            }
            entry["files"] = json!(files);
            listed.push(entry);
        }
        Ok(listed)
    })
    .await
    .map_err(|e| Error::internal(format!("saving task failed: {e}")))??;
    Ok(json!({ "scans": saved, "saved_to": out }))
}

/// The file extension a document of `format` is saved with.
fn extension(format: &str) -> &'static str {
    match format {
        agent_hardware_core::PDF => "pdf",
        agent_hardware_core::PWG_RASTER => "pwg",
        agent_hardware_core::URF => "urf",
        agent_hardware_core::POSTSCRIPT => "ps",
        agent_hardware_core::PCL => "pcl",
        agent_hardware_core::JPEG => "jpg",
        agent_hardware_core::PNG => "png",
        _ => "bin",
    }
}

fn midi_port(slot: &Slot) -> Result<&dyn MidiPort> {
    slot.device.midi().ok_or_else(|| {
        Error::new(
            ErrorCode::WrongKind,
            format!("{} is a {}, not a MIDI device", slot.id, slot.kind.name()),
        )
    })
}

/// Send `messages` on `port`, then follow the notes they hold or let go of in the state, as
/// `apply` commits a state only once the backend has sent it.
fn send_midi(slot: &Slot, port: u8, messages: &[MidiMessage]) -> Result<()> {
    if messages.is_empty() {
        return Ok(());
    }
    let mut state = slot.state.lock().unwrap_or_else(|e| e.into_inner());
    let State::Midi(midi) = &mut *state else {
        return Err(Error::internal("a MIDI device without MIDI state"));
    };
    midi_port(slot)?.send(port, messages)?;
    for m in messages {
        agent_hardware_core::track_notes(&mut midi.held, port, m);
    }
    Ok(())
}

/// `release` on a MIDI device: a note-off for each note held, or for the notes named
/// (`C4+E4`, on any port and channel).
fn release_notes(slot: &Slot, target: Option<&str>) -> Result<()> {
    let notes = target
        .map(|t| {
            t.split('+')
                .map(agent_hardware_core::parse_note)
                .collect::<Result<Vec<_>>>()
        })
        .transpose()?;
    let held: Vec<_> = match &*slot.state.lock().unwrap_or_else(|e| e.into_inner()) {
        State::Midi(midi) => midi
            .held
            .iter()
            .copied()
            .filter(|h| notes.as_ref().is_none_or(|n| n.contains(&h.note)))
            .collect(),
        _ => return Err(Error::internal("a MIDI device without MIDI state")),
    };
    for h in held {
        send_midi(slot, h.port, &[h.release()])?;
    }
    Ok(())
}

fn serial_port(slot: &Slot) -> Result<&dyn agent_hardware_core::SerialPort> {
    slot.device.serial().ok_or_else(|| {
        Error::new(
            ErrorCode::WrongKind,
            format!("{} is a {}, not a serial port", slot.id, slot.kind.name()),
        )
    })
}

fn describe(slot: &Slot) -> Value {
    let state = slot.state.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let defaults = slot
        .defaults
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let mut v = json!({
        "id": slot.id,
        "kind": slot.kind,
        "via": slot.via,
        "name": slot.name,
        "vm": slot.vm,
        "state": state,
        "os": slot.device.details(),
    });
    if let Some(w) = &slot.warning {
        v["warning"] = json!(w);
    }
    if !defaults.is_empty() {
        v["host"] = json!({ "defaults": defaults });
    }
    if let Some(layout) = slot
        .layout
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
    {
        v["host"]["displays"] = json!(layout);
    }
    let observed = slot.device.observed();
    if !observed.is_null() {
        v["observed"] = observed;
    }
    v
}

/// A pressable thing on some kind of device.
#[derive(Debug, Clone, Copy)]
enum Pressable {
    Key(Key),
    Mouse(MouseButton),
    Pad(GamepadButton),
    Headset(HeadsetButton),
}

impl Pressable {
    fn event(self, down: bool) -> InputEvent {
        match self {
            Pressable::Key(key) => InputEvent::Key { key, down },
            Pressable::Mouse(button) => InputEvent::MouseButton { button, down },
            Pressable::Pad(button) => InputEvent::PadButton { button, down },
            Pressable::Headset(button) => InputEvent::HeadsetButton { button, down },
        }
    }
}

/// Parse `a+b+c` in the vocabulary of `kind`.
fn targets(kind: DeviceKind, input: &str) -> Result<Vec<Pressable>> {
    match kind {
        DeviceKind::Keyboard => Ok(parse_combo(input)?.into_iter().map(Pressable::Key).collect()),
        DeviceKind::Mouse => input.split('+').map(|p| MouseButton::parse(p).map(Pressable::Mouse)).collect(),
        DeviceKind::Gamepad => input.split('+').map(|p| GamepadButton::parse(p).map(Pressable::Pad)).collect(),
        DeviceKind::Camera | DeviceKind::Microphone => {
            Err(Error::new(ErrorCode::WrongKind, format!("a {} has nothing to press; use feed", kind.name())))
        }
        DeviceKind::Speaker => Err(Error::new(ErrorCode::WrongKind, "a speaker has nothing to press; use record")),
        DeviceKind::Storage => Err(Error::new(ErrorCode::WrongKind, "a storage device has nothing to press; use files")),
        DeviceKind::Serial => Err(Error::new(ErrorCode::WrongKind, "a serial port has nothing to press; use send, read or expect")),
        DeviceKind::Touchscreen => Err(Error::new(ErrorCode::WrongKind, "a touchscreen has nothing to press; use tap, swipe, pinch or touch")),
        DeviceKind::Pen => Err(Error::new(ErrorCode::WrongKind, "a pen has nothing to press; use tap, swipe or pen (--barrel for its button)")),
        DeviceKind::SecurityKey => Err(Error::new(ErrorCode::WrongKind, "a security key is touched with approve (when plugged with --presence manual)")),
        DeviceKind::Gps => Err(Error::new(ErrorCode::WrongKind, "a GPS receiver has nothing to press; use position")),
        DeviceKind::Sensors => Err(Error::new(ErrorCode::WrongKind, "a sensor hub has nothing to press; use sensor")),
        DeviceKind::Battery => Err(Error::new(ErrorCode::WrongKind, "a battery has nothing to press; use battery")),
        DeviceKind::Smartcard => Err(Error::new(ErrorCode::WrongKind, "a smart card reader has nothing to press; use card")),
        DeviceKind::Display => Err(Error::new(ErrorCode::WrongKind, "a display has nothing to press; use screenshot or record")),
        DeviceKind::Headset => input.split('+').map(|p| HeadsetButton::parse(p).map(Pressable::Headset)).collect(),
        DeviceKind::Printer => Err(Error::new(ErrorCode::WrongKind, "a printer has nothing to press; use printer to set its conditions, jobs to read what it printed")),
        DeviceKind::Midi => Err(Error::new(ErrorCode::WrongKind, "a MIDI device plays with midi (note-on C4, cc 7 100, ...) or play (a score); release lets go of held notes")),
        DeviceKind::Scanner => Err(Error::new(ErrorCode::WrongKind, "a scanner has nothing to press; use load to put paper in it, scanner to set its conditions, scans to read what it scanned")),
        DeviceKind::Printer3d => Err(Error::new(ErrorCode::WrongKind, "a 3D printer is worked with printer3d (pause, resume, cancel, and its conditions); jobs reads what it printed")),
        DeviceKind::Network => Err(Error::new(ErrorCode::WrongKind, "a network adapter has nothing to press; use network to set its hosts, DNS, flows and link, record for a capture")),
        DeviceKind::Bluetooth => Err(Error::new(ErrorCode::WrongKind, "a Bluetooth adapter has nothing to press; get shows what the host set its controller to")),
        DeviceKind::Ble => Err(Error::new(ErrorCode::WrongKind, "a BLE peripheral has no keys or buttons; get shows what the host's scans had of it")),
    }
}

/// Where `record --stop --out` saves: an absolute path in a directory that exists, checked
/// before the recording ends so a typo doesn't lose it.
fn save_path(out: Option<String>) -> Result<Option<std::path::PathBuf>> {
    let Some(path) = out.map(std::path::PathBuf::from) else {
        return Ok(None);
    };
    if !path.is_absolute() {
        return Err(Error::invalid(format!(
            "{} is not an absolute path",
            path.display()
        )));
    }
    if !path.parent().is_some_and(|d| d.is_dir()) {
        return Err(Error::invalid(format!(
            "no directory to save {} in",
            path.display()
        )));
    }
    Ok(Some(path))
}

/// Start recording a network adapter's cable, both ways, or stop and report the capture,
/// saving it as pcapng to `out`.
async fn record_network(slot: Arc<Slot>, stop: bool, out: Option<String>) -> Result<Value> {
    let _seq = slot.sequence.lock().await;
    let port = slot
        .device
        .network()
        .ok_or_else(|| Error::internal("the network adapter went away"))?;
    let set_recording = |on: bool| {
        if let State::Network(network) = &mut *slot.state.lock().unwrap_or_else(|e| e.into_inner())
        {
            network.recording = on;
        }
    };
    if !stop {
        if out.is_some() {
            return Err(Error::invalid(format!(
                "--out goes with --stop: agent-hardware record {} --stop --out <file.pcapng>",
                slot.id
            )));
        }
        // As a speaker's does, a new recording replaces a running one.
        port.start_recording();
        set_recording(true);
        return Ok(describe(&slot));
    }
    let path = save_path(out)?;
    let Some(capture) = port.stop_recording() else {
        return Err(Error::invalid(format!(
            "{0} is not recording; start with: agent-hardware record {0}",
            slot.id
        )));
    };
    set_recording(false);
    let mut v = json!({ "recording": capture.summary() });
    if let Some(path) = path {
        let target = path.clone();
        tokio::task::spawn_blocking(move || std::fs::write(&target, &capture.pcapng))
            .await
            .map_err(|e| Error::internal(format!("write task failed: {e}")))?
            .map_err(|e| Error::from_io(&format!("writing {}", path.display()), &e))?;
        v["saved"] = json!(path);
    }
    v["device"] = describe(&slot);
    Ok(v)
}

/// Start filming a display, or stop and report the recording, saving it as `out`.
async fn record_display(
    slot: Arc<Slot>,
    stop: bool,
    out: Option<String>,
    fps: Option<u32>,
) -> Result<Value> {
    let _seq = slot.sequence.lock().await;
    let set_recording = |on: bool| {
        if let State::Display { recording, .. } =
            &mut *slot.state.lock().unwrap_or_else(|e| e.into_inner())
        {
            *recording = on;
        }
    };
    if !stop {
        if out.is_some() {
            return Err(Error::invalid(format!(
                "--out goes with --stop: agent-hardware record {} --stop --out <file>",
                slot.id
            )));
        }
        let State::Display { native, .. } = current(&slot) else {
            return Err(Error::internal(format!("{} has no display state", slot.id)));
        };
        // As a speaker's does, a new recording replaces a running one.
        slot.filming
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        let source = slot.clone();
        let filming = tokio::task::spawn_blocking(move || {
            capture::start(
                native,
                fps.unwrap_or(capture::DEFAULT_FPS),
                Box::new(move || source.device.monitor().and_then(|m| m.picture())),
            )
        })
        .await
        .map_err(|e| Error::internal(format!("recording task failed: {e}")))??;
        *slot.filming.lock().unwrap_or_else(|e| e.into_inner()) = Some(filming);
        set_recording(true);
        return Ok(describe(&slot));
    }
    // Check where the file goes before ending the recording, so a typo doesn't lose it.
    let path = save_path(out)?;
    if let Some(path) = &path {
        capture::check_out(path)?;
    }
    let Some(filming) = slot
        .filming
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
    else {
        return Err(Error::invalid(format!(
            "{0} is not recording; start with: agent-hardware record {0}",
            slot.id
        )));
    };
    set_recording(false);
    let take = tokio::task::spawn_blocking(move || {
        let take = filming.stop()?;
        if let Some(path) = &path {
            take.save(path)?;
        }
        Ok::<_, Error>((take.summary.clone(), path))
    })
    .await
    .map_err(|e| Error::internal(format!("recording task failed: {e}")))??;
    let (summary, saved) = take;
    let mut v = json!({ "recording": summary });
    if let Some(path) = saved {
        v["saved"] = json!(path);
    }
    v["device"] = describe(&slot);
    Ok(v)
}

/// Wait for a display to show something settled, then save it as a PNG.
async fn screenshot(slot: &Slot, out: String, settle_ms: u64, timeout_ms: u64) -> Result<Value> {
    if slot.device.monitor().is_none() {
        return Err(wrong_kind(
            slot,
            "screenshot takes a display (vm screenshot saves a guest's screen)",
        ));
    }
    if timeout_ms > serial::MAX_WAIT_MS || settle_ms > serial::MAX_WAIT_MS {
        return Err(Error::invalid(format!(
            "--timeout-ms and --settle-ms are at most {}",
            serial::MAX_WAIT_MS
        )));
    }
    let settle = Duration::from_millis(settle_ms);
    let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
    let picture = loop {
        let picture = slot.device.monitor().and_then(|m| m.picture());
        let waiting = match &picture {
            None => {
                Some("the OS has not taken the display into use (set a mode on it)".to_string())
            }
            // Nothing sent yet counts as unsettled: the OS is still to draw the first frame.
            // A blinking cursor or a clock keeps a screen changing for good; saying where the
            // last change was lets the agent tell that from a window still drawing.
            Some(p) if settle_ms > 0 && p.since_update.is_none_or(|d| d < settle) => {
                Some(match p.last_rect {
                    Some([x, y, w, h]) => {
                        format!("the screen kept changing (last a {w}x{h} area at {x},{y})")
                    }
                    None => "the OS drew nothing on the screen".to_string(),
                })
            }
            Some(_) => None,
        };
        match (waiting, picture) {
            (None, Some(p)) => break p,
            (Some(why), _) if tokio::time::Instant::now() >= deadline => {
                return Err(Error::new(
                    ErrorCode::Timeout,
                    format!(
                        "{why} within {timeout_ms} ms; a shorter --settle-ms takes it as it is"
                    ),
                )
                .with_details(json!({ "device": describe(slot) })));
            }
            _ => tokio::time::sleep(Duration::from_millis(20)).await,
        }
    };
    let (width, height, updates, on) = (picture.width, picture.height, picture.updates, picture.on);
    let path = out.clone();
    tokio::task::spawn_blocking(move || {
        write_png(&path, picture.width, picture.height, &picture.rgb)
    })
    .await
    .map_err(|e| Error::internal(format!("screenshot task failed: {e}")))??;
    Ok(
        json!({ "path": out, "width": width, "height": height, "updates": updates, "on": on, "device": describe(slot) }),
    )
}

/// Save 8-bit RGB pixels as a PNG.
fn write_png(path: &str, width: u32, height: u32, rgb: &[u8]) -> Result<()> {
    let file =
        std::fs::File::create(path).map_err(|e| Error::from_io(&format!("creating {path}"), &e))?;
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), width, height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    // Screens and printed pages are flat colour and text: fast compression already shrinks
    // them well.
    encoder.set_compression(png::Compression::Fast);
    let io = |e: png::EncodingError| Error::internal(format!("writing {path}: {e}"));
    let mut writer = encoder.write_header().map_err(io)?;
    writer.write_image_data(rgb).map_err(io)?;
    writer.finish().map_err(io)
}

/// The device's state now.
fn current(slot: &Slot) -> State {
    slot.state.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Have the device report `next`, then make it the state: as `apply`, the reported state is
/// never ahead of the OS.
fn report(slot: &Slot, next: State) -> Result<()> {
    slot.device.report(&next)?;
    *slot.state.lock().unwrap_or_else(|e| e.into_inner()) = next;
    Ok(())
}

/// A smart card's certificate and key from their files (PEM or DER).
async fn card_identity(cert: &str, key: &str) -> Result<(Vec<u8>, Vec<u8>)> {
    let read = |p: &str| {
        let path = std::path::PathBuf::from(p);
        if !path.is_absolute() {
            return Err(Error::invalid(format!("{p} is not an absolute path")));
        }
        std::fs::read(&path).map_err(|e| match e.kind() {
            // A file that is not there is a wrong argument, not a fault of the daemon.
            std::io::ErrorKind::NotFound => {
                Error::invalid(format!("{} does not exist", path.display()))
            }
            _ => Error::from_io(&format!("reading {}", path.display()), &e),
        })
    };
    let cert = pem_or_der(&read(cert)?, &["CERTIFICATE"])?;
    let key = pem_or_der(
        &read(key)?,
        &["PRIVATE KEY", "EC PRIVATE KEY", "RSA PRIVATE KEY"],
    )?;
    Ok((cert, key))
}

/// Pressure for a pen that is put down without one: halfway, a natural writing pressure.
const DEFAULT_PRESSURE: f32 = 0.5;

/// Where the OS keeps the user's name.
#[cfg(windows)]
const USER_VAR: &str = "USERNAME";
#[cfg(not(windows))]
const USER_VAR: &str = "USER";

/// The USB serial number of device `id`: the same from every daemon of this user's session,
/// so the OS knows the device again. Windows keys a USB device instance by vendor, product
/// and serial: a new serial on each daemon start made it a new device each time, its audio
/// endpoints renamed "2- Microphone", "3- Microphone", ... and its registry entries piling
/// up. "AH" leads it for setup's udev rules; the hash of user and session keeps devices of
/// two users or two sessions apart on a machine-wide USB/IP controller, in eight characters
/// however long the session name. FNV-1a, because its value must not change between builds.
fn usb_serial(user: &str, session: &str, id: &str) -> String {
    let hash = user
        .bytes()
        .chain([0])
        .chain(session.bytes())
        .fold(0x811c_9dc5u32, |h, b| {
            (h ^ b as u32).wrapping_mul(0x0100_0193)
        });
    format!("AH{hash:08X}-{id}")
}

fn wrong_kind(slot: &Slot, what: &str) -> Error {
    Error::new(
        ErrorCode::WrongKind,
        format!("{} is a {}; {what}", slot.id, slot.kind.name()),
    )
}

/// The fingers down on a touchscreen, or on a gamepad's touchpad or trackpads (whose fingers are 0 and 1).
fn contacts(slot: &Slot) -> Result<[Option<Point>; MAX_TOUCHES]> {
    match &*slot.state.lock().unwrap_or_else(|e| e.into_inner()) {
        State::Touchscreen { contacts } => Ok(*contacts),
        State::Gamepad {
            touchpad: Some(pad),
            ..
        } => {
            let mut all = [None; MAX_TOUCHES];
            all[..PAD_TOUCHES].copy_from_slice(pad);
            Ok(all)
        }
        _ => Err(wrong_kind(
            slot,
            &format!(
                "touch takes a touchscreen, or a gamepad with a touchpad (--model {})",
                GamepadModel::names_of(GamepadModel::has_touchpad)
            ),
        )),
    }
}

/// How many fingers the device tracks: a touchscreen's ten, a gamepad touchpad's two.
fn finger_limit(slot: &Slot) -> usize {
    match slot.kind {
        DeviceKind::Gamepad => PAD_TOUCHES,
        _ => MAX_TOUCHES,
    }
}

fn pen_state(slot: &Slot) -> Result<PenState> {
    match &*slot.state.lock().unwrap_or_else(|e| e.into_inner()) {
        State::Pen(pen) => Ok(*pen),
        _ => Err(wrong_kind(slot, "pen takes a pen")),
    }
}

/// `n` fingers not already down, lowest first, of the `limit` the device tracks: a gesture
/// leaves held fingers where they are.
fn free_fingers(now: &[Option<Point>; MAX_TOUCHES], n: usize, limit: usize) -> Result<Vec<usize>> {
    let free: Vec<usize> = (0..limit).filter(|f| now[*f].is_none()).take(n).collect();
    if free.len() < n {
        return Err(Error::invalid(format!(
            "{n} more fingers would make more than {limit} down; lift some first"
        )));
    }
    Ok(free)
}

/// Move `fingers` through `frames` (one position each per frame), one frame every FRAME, then
/// lift them. The first frame puts them down.
async fn touch_path(slot: &Slot, fingers: &[usize], frames: &[Vec<Point>]) -> Result<()> {
    for (i, frame) in frames.iter().enumerate() {
        if i > 0 {
            tokio::time::sleep(FRAME).await;
        }
        let mut now = contacts(slot)?;
        for (k, &f) in fingers.iter().enumerate() {
            now[f] = Some(frame[k]);
        }
        apply(slot, InputEvent::Touch { points: now })?;
    }
    tokio::time::sleep(FRAME).await;
    let mut now = contacts(slot)?;
    for &f in fingers {
        now[f] = None;
    }
    apply(slot, InputEvent::Touch { points: now })?;
    Ok(())
}

/// One device unit of a pen coordinate, as a screen fraction: both backends report 0..32767.
const PEN_UNIT: f32 = 1.0 / 32767.0;

/// Apply `next` so that the pen lands where it says. libinput averages a pen's last four
/// positions to steady a real pen's jitter (evdev-tablet.c, `tablet_smoothen_axes`), and a
/// real pen reports hundreds of times a second; one report that jumps lands a quarter of the
/// way. So a pen that stays in range with the same contact first reports three points
/// approaching `next` from where it was, two units apart, and the average lands within three
/// units, a ten-thousandth of the screen. A change of contact or range clears that history,
/// and then one report is exact.
fn apply_pen(slot: &Slot, now: &PenState, next: PenState) -> Result<()> {
    if let (Some(from), Some(to)) = (now.at, next.at) {
        if now.touching == next.touching && now.eraser == next.eraser && from != to {
            let back = |a: f32, b: f32| {
                if a > b {
                    1.0
                } else if a < b {
                    -1.0
                } else {
                    0.0
                }
            };
            for k in [3.0, 2.0, 1.0] {
                let step = 2.0 * k * PEN_UNIT;
                let at = [
                    (to[0] + back(from[0], to[0]) * step).clamp(0.0, 1.0),
                    (to[1] + back(from[1], to[1]) * step).clamp(0.0, 1.0),
                ];
                apply(
                    slot,
                    InputEvent::Pen(PenState {
                        at: Some(at),
                        ..next
                    }),
                )?;
            }
        }
    }
    apply(slot, InputEvent::Pen(next))?;
    Ok(())
}

/// Bring the pen over the first point, put it down at `pressure`, draw through the rest, lift,
/// and take it away again if it was away before.
async fn pen_path(slot: &Slot, path: &[Point], pressure: f32, hold: Duration) -> Result<()> {
    let before = pen_state(slot)?;
    let near = PenState {
        at: Some(path[0]),
        touching: false,
        pressure: 0.0,
        ..before
    };
    apply(slot, InputEvent::Pen(near))?;
    tokio::time::sleep(FRAME).await;
    for (i, at) in path.iter().enumerate() {
        if i > 0 {
            tokio::time::sleep(FRAME).await;
        }
        apply_pen(
            slot,
            &pen_state(slot)?,
            PenState {
                at: Some(*at),
                touching: true,
                pressure,
                ..near
            },
        )?;
    }
    tokio::time::sleep(hold).await;
    let last = PenState {
        at: path.last().copied(),
        touching: false,
        pressure: 0.0,
        ..near
    };
    apply(slot, InputEvent::Pen(last))?;
    if before.at.is_none() {
        tokio::time::sleep(FRAME).await;
        apply(slot, InputEvent::Pen(PenState { at: None, ..last }))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{send, usb_serial};
    use agent_hardware_core::{
        Device, DeviceKind, Error, ErrorCode, InputEvent, Key, Result, State,
    };
    use serde_json::Value;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex;

    /// A Bluetooth keyboard, whose host comes and goes.
    struct Wireless(AtomicBool);

    impl Device for Wireless {
        fn send(&self, _: &InputEvent, _: &State) -> Result<()> {
            if self.0.load(Ordering::Relaxed) {
                Ok(())
            } else {
                Err(Error::new(ErrorCode::NotConnected, "no host"))
            }
        }

        fn details(&self) -> Value {
            Value::Null
        }

        fn unplug(&self) -> Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_key_let_go_while_no_host_is_connected_is_up() {
        let state = Mutex::new(State::plugged(DeviceKind::Keyboard, false).unwrap());
        let keyboard = Wireless(AtomicBool::new(true));
        let shift = |down| {
            send(
                &state,
                &keyboard,
                InputEvent::Key {
                    key: Key::LeftShift,
                    down,
                },
            )
        };
        let idle = state.lock().unwrap().clone();
        assert!(shift(true).unwrap());
        keyboard.0.store(false, Ordering::Relaxed);
        assert_eq!(shift(false).unwrap_err().code, ErrorCode::NotConnected);
        assert_eq!(*state.lock().unwrap(), idle);
        // A press that reached no host is not down.
        assert_eq!(shift(true).unwrap_err().code, ErrorCode::NotConnected);
        assert_eq!(*state.lock().unwrap(), idle);
    }

    #[test]
    fn usb_serials_are_stable_per_user_and_session() {
        let serial = usb_serial("ada", "default", "mic1");
        assert_eq!(
            serial,
            usb_serial("ada", "default", "mic1"),
            "the same on every start"
        );
        assert!(
            serial.starts_with("AH")
                && serial.ends_with("-mic1")
                && serial.len() == "AH".len() + 8 + "-mic1".len(),
            "{serial}"
        );
        assert_ne!(serial, usb_serial("bob", "default", "mic1"), "another user");
        assert_ne!(serial, usb_serial("ada", "ci", "mic1"), "another session");
        // The separator keeps user and session from running together.
        assert_ne!(usb_serial("ab", "c", "x"), usb_serial("a", "bc", "x"));
        // FNV-1a of "\0" alone, a fixed value: a change to the hash fails here, not on users'
        // machines as renamed devices.
        assert_eq!(usb_serial("", "", "x"), "AH050C5D1F-x");
    }
}
