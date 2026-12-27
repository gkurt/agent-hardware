//! Standard USB devices through usbip-win2, a USB/IP client for Windows
//! (<https://github.com/vadimgrn/usbip-win2>).
//!
//! Unlike Linux's vhci-hcd, usbip-win2 cannot be handed a socket: its driver connects to a
//! USB/IP server by itself. So each device gets a server of its own, listening on a
//! loopback port, which answers the import handshake ([`agent_hardware_usb::usbip_net`]) and
//! then serves the device's URBs on the same connection with [`agent_hardware_usb::serve`],
//! exactly as on Linux. `usbip.exe attach` points the driver at it. Windows then enumerates
//! the device on usbip-win2's virtual host controller and binds its in-box class driver
//! (HidUsb, usbvideo, usbaudio, USBSTOR, usbser, the CCID reader driver).
//!
//! `usbip.exe attach` needs an administrator. An unelevated daemon has the
//! [broker](crate::broker) service attach and detach its ports instead; the broker checks
//! that the port it attaches to is this daemon's own listener.
//!
//! Unplugging detaches the port first, then closes the server, because usbip-win2 retries a
//! connection that drops on its own (its "reattach" feature) and would find nothing to
//! retry. If the daemon dies without unplugging, the connection drops: the device leaves
//! Windows, and the driver's retries find the server gone and give up after their limit
//! (usbip-win2's `ReattachMaxAttempts`).

use crate::broker;
use crate::sys::{self, Node};
use agent_hardware_core::{
    AudioSink, Backend, BackendStatus, Device, DeviceKind, Error, ErrorCode, InputEvent, Monitor,
    PlugSpec, Printer, Recorder, Result, Scanner, SecurityKey, SerialPort, State, Via, VideoSink,
};
use agent_hardware_usb::usbip_net::{self, Export, Handshake};
use agent_hardware_usb::{serve, UsbFunction};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

/// usbip-win2's virtual host controller: its root-enumerated device's hardware id
/// (the uninstall instructions in its README remove `ROOT\USBIP_WIN2\UDE`). Matched as a
/// hardware id, not an instance id prefix: 0.9.8's installer names the instance `ROOT\USB\0000`.
pub(crate) const CONTROLLER: &str = r"ROOT\USBIP_WIN2\UDE";
const INSTALL_FIX: &str = "`agent-hardware install usbip-win2` (winget; its installer needs an administrator; read \
     https://github.com/vadimgrn/usbip-win2 on driver signing first), then run `agent-hardware status` again";
const ELEVATE_FIX: &str = "run `agent-hardware setup` from an elevated PowerShell once: it installs the agent-hardware-broker service, which \
     attaches devices for unelevated daemons; or stop the daemon (agent-hardware stop) and run agent-hardware from an elevated shell";

pub struct UsbBackend {
    rt: tokio::runtime::Handle,
}

impl UsbBackend {
    pub fn new(rt: tokio::runtime::Handle) -> Self {
        UsbBackend { rt }
    }
}

/// `usbip.exe`: on PATH, or where usbip-win2's installer puts it.
pub(crate) fn usbip_exe() -> Option<PathBuf> {
    let on_path = std::env::var_os("PATH").and_then(|p| {
        std::env::split_paths(&p)
            .map(|d| d.join("usbip.exe"))
            .find(|f| f.is_file())
    });
    on_path.or_else(installed_usbip_exe)
}

/// `usbip.exe` where usbip-win2's installer puts it, under Program Files, and nowhere else:
/// the broker runs it as SYSTEM, and a directory on PATH may be one a user can write to.
pub(crate) fn installed_usbip_exe() -> Option<PathBuf> {
    [
        std::env::var_os("ProgramW6432"),
        std::env::var_os("ProgramFiles"),
    ]
    .into_iter()
    .flatten()
    .map(|base| PathBuf::from(base).join("USBip").join("usbip.exe"))
    .find(|f| f.is_file())
}

/// Whether usbip-win2's host controller is present and started.
pub(crate) fn controller() -> std::result::Result<(), String> {
    let ids = sys::instances_with_hardware_id("ROOT", CONTROLLER);
    let Some(id) = ids.first() else {
        return Err("usbip-win2's virtual host controller is not installed".into());
    };
    match sys::node(id) {
        Some(n) if n.started => Ok(()),
        Some(n) => Err(format!(
            "usbip-win2's virtual host controller is not running (Device Manager problem code {})",
            n.problem.unwrap_or(0)
        )),
        None => Err("usbip-win2's virtual host controller is not present".into()),
    }
}

impl Backend for UsbBackend {
    fn via(&self) -> Via {
        Via::Usb
    }

    fn kinds(&self) -> &'static [DeviceKind] {
        DeviceKind::ALL
    }

    fn status(&self) -> BackendStatus {
        let (reason, fix) = match (controller(), usbip_exe()) {
            (Err(why), _) => (Some(why), INSTALL_FIX),
            (Ok(()), None) => (Some("usbip.exe, usbip-win2's command-line tool, is not on PATH or in Program Files\\USBip".to_string()), INSTALL_FIX),
            (Ok(()), Some(_)) if !sys::elevated() => match broker::unavailable() {
                Some(why) => (Some(format!("attaching a device needs an administrator, and {why}")), ELEVATE_FIX),
                None => (None, ""),
            },
            (Ok(()), Some(_)) => (None, ""),
        };
        BackendStatus {
            via: Via::Usb,
            available: reason.is_none(),
            kinds: self.kinds().to_vec(),
            fix: reason.is_some().then(|| fix.to_string()),
            reason,
        }
    }

    /// The same HID function as on Linux, battery report included.
    fn battery(&self, kind: DeviceKind) -> bool {
        kind.carries_battery()
    }

    fn caveat(&self, kind: DeviceKind) -> Option<String> {
        match kind {
            // USB has no display class, and Windows has no driver for GUD.
            DeviceKind::Display => Some(
                "Windows has no driver for USB displays (GUD), so the display enumerates but no monitor appears; \
                 --via idd adds a monitor through agent-hardware's display driver"
                    .to_string(),
            ),
            DeviceKind::Keyboard
            | DeviceKind::Mouse
            | DeviceKind::Gamepad
            | DeviceKind::Camera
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
            | DeviceKind::Headset
            | DeviceKind::Printer
            | DeviceKind::Midi
            | DeviceKind::Scanner
            | DeviceKind::Printer3d
            | DeviceKind::Network
            | DeviceKind::Bluetooth
            | DeviceKind::Ble => None,
        }
    }

    fn plug(&self, spec: &PlugSpec) -> Result<Box<dyn Device>> {
        let status = self.status();
        if !status.available {
            return Err(Error::new(
                ErrorCode::BackendUnavailable,
                status.reason.unwrap_or_default(),
            )
            .with_fix(INSTALL_FIX));
        }
        let exe = usbip_exe()
            .ok_or_else(|| Error::new(ErrorCode::BackendUnavailable, "usbip.exe went missing"))?;
        if spec.kind == DeviceKind::Bluetooth {
            refuse_second_radio()?;
        }
        let (func, speed) = UsbFunction::new(spec)?;

        let listener = std::net::TcpListener::bind(("127.0.0.1", 0))
            .map_err(|e| Error::from_io("listening for usbip-win2", &e))?;
        let port = listener
            .local_addr()
            .map_err(|e| Error::from_io("listening for usbip-win2", &e))?
            .port();
        listener
            .set_nonblocking(true)
            .map_err(|e| Error::from_io("listening for usbip-win2", &e))?;
        let listener = {
            let _guard = self.rt.enter();
            tokio::net::TcpListener::from_std(listener)
                .map_err(|e| Error::from_io("listening for usbip-win2", &e))?
        };
        // One device per server, so the bus id need only be well formed.
        let export = Export::new(1, 2, speed);
        let busid = export.busid.clone();
        let served = func.function();
        let (imported_tx, imported_rx) = std::sync::mpsc::channel::<()>();
        let task = self.rt.spawn(async move {
            // A client may list before it imports; serve listings until the one import, then
            // the device's traffic until it is detached. No second import: after a detach the
            // device is gone, as a pulled plug is.
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                let _ = stream.set_nodelay(true);
                match usbip_net::accept(&mut stream, &export, served.as_ref()).await {
                    Ok(Handshake::Imported) => {
                        let _ = imported_tx.send(());
                        let _ = serve(stream, served).await;
                        return;
                    }
                    Ok(Handshake::Listed | Handshake::Refused { .. }) | Err(_) => continue,
                }
            }
        });

        let brokered = !sys::elevated();
        let attached = if brokered {
            attach_brokered(port, &busid)
        } else {
            attach_direct(&exe, port, &busid)
        };
        let usbip_port = match attached {
            Ok(p) => p,
            Err(e) => {
                task.abort();
                return Err(e);
            }
        };
        let device = UsbDevice {
            exe,
            brokered,
            usbip_port,
            tcp_port: port,
            kind: spec.kind,
            func,
            task: Mutex::new(Some(task)),
            instance: Mutex::new(None),
            image: spec.disk.as_ref().map(|d| d.path.clone()),
            plugged: SystemTime::now(),
        };
        if imported_rx.recv_timeout(Duration::from_secs(10)).is_err() {
            let _ = device.unplug();
            return Err(Error::internal(
                "usbip-win2 attached a port but never connected to the device's server",
            )
            .with_details(json!({ "usbip_port": usbip_port, "tcp_port": port })));
        }
        // usb-storage's counterpart (USBSTOR, then the disk and its volume) and a first
        // camera's driver load take longer than HID.
        let limit = Duration::from_secs(
            if matches!(spec.kind, DeviceKind::Storage | DeviceKind::Camera) {
                20
            } else {
                10
            },
        );
        device.locate(limit);
        if !device.func.configured() {
            let _ = device.unplug();
            return Err(Error::internal(format!(
                "Windows did not configure the device on usbip-win2 port {usbip_port}"
            ))
            .with_details(json!({ "usbip_port": usbip_port })));
        }
        Ok(Box::new(device))
    }
}

/// `usbip attach` the device at `127.0.0.1:<port>` and return the usbip-win2 port it got.
///
/// Options as usbip-win2's `userspace/usbip/usbip.cpp` defines them: `--tcp-port` is global;
/// `--terse` prints only the port number; `--once` makes a failed connection an error at
/// once instead of starting the driver's background attach attempts.
///
/// `--receive-mode low-latency` (0.9.8 and later) has the driver copy what the device sends. In
/// the default mode, 0.9.8.1 completes a transfer while its buffer is still locked, and Windows
/// stops with PFN_LIST_CORRUPT when the buffer is freed before the unlock
/// (https://github.com/vadimgrn/usbip-win2/issues/209).
pub(crate) fn attach_direct(exe: &std::path::Path, port: u16, busid: &str) -> Result<u32> {
    let port_s = port.to_string();
    let args = [
        "--tcp-port",
        &port_s,
        "attach",
        "--remote",
        "127.0.0.1",
        "--bus-id",
        busid,
        "--terse",
        "--once",
    ];
    let run =
        |args: &[&str]| sys::run(exe, args).map_err(|e| Error::from_io("running usbip.exe", &e));
    let (mut ok, mut out) = run(&[&args[..], &["--receive-mode", "low-latency"]].concat())?;
    // An older usbip.exe refuses the option before it attaches anything, and names it.
    if !ok && out.contains("--receive-mode") {
        (ok, out) = run(&args)?;
    }
    if ok {
        if let Some(p) = attached_port(&out) {
            return Ok(p);
        }
    }
    let lower = out.to_ascii_lowercase();
    let code = if lower.contains("access is denied") || lower.contains("access denied") {
        ErrorCode::PermissionDenied
    } else {
        ErrorCode::Internal
    };
    let mut err = Error::new(
        code,
        format!(
            "usbip attach failed: {}",
            out.lines()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("no output")
                .trim()
        ),
    )
    .with_details(json!({ "output": out }));
    if code == ErrorCode::PermissionDenied {
        err = err.with_fix(ELEVATE_FIX);
    }
    Err(err)
}

/// Have the broker attach the device this daemon serves at `127.0.0.1:<port>`.
fn attach_brokered(port: u16, busid: &str) -> Result<u32> {
    let reply = broker::request(&broker::Request::UsbAttach {
        tcp_port: port,
        busid: busid.to_string(),
    })?;
    broker::check(reply, "attaching the device")?
        .usbip_port
        .ok_or_else(|| {
            Error::internal("the broker attached a device but did not say on which port")
        })
}

/// `usbip detach` a port; the error carries usbip's output.
pub(crate) fn detach_direct(exe: &std::path::Path, usbip_port: u32) -> Result<()> {
    match sys::run(exe, &["detach", "--port", &usbip_port.to_string()]) {
        Ok((true, _)) => Ok(()),
        Ok((false, out)) => Err(Error::internal(format!(
            "usbip detach failed: {}",
            out.trim()
        ))),
        Err(e) => Err(Error::from_io("running usbip.exe", &e)),
    }
}

/// The port number `attach --terse` prints, or the one in "successfully attached to port N".
fn attached_port(out: &str) -> Option<u32> {
    if let Ok(n) = out.trim().parse() {
        return Some(n);
    }
    let lower = out.to_ascii_lowercase();
    let at = lower.find("attached to port")? + "attached to port".len();
    lower[at..]
        .trim_start()
        .split(|c: char| !c.is_ascii_digit())
        .next()?
        .parse()
        .ok()
}

struct UsbDevice {
    exe: PathBuf,
    /// Attached by the broker, which detaches it too.
    brokered: bool,
    usbip_port: u32,
    tcp_port: u16,
    kind: DeviceKind,
    func: UsbFunction,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// The device's PnP instance id once Windows enumerated it.
    instance: Mutex<Option<String>>,
    /// A storage device's disk image file.
    image: Option<PathBuf>,
    /// When it was plugged: a network Windows first saw before then is one it remembered.
    plugged: SystemTime,
}

/// Windows' Bluetooth stack uses one radio at a time. With one present already, another
/// adapter would at best sit unused, and at worst unsettle the radio this computer's own
/// keyboards, mice and headsets are paired to. So a second one is refused.
fn refuse_second_radio() -> Result<()> {
    let radios = sys::bluetooth_radios();
    if radios.is_empty() {
        return Ok(());
    }
    Err(Error::new(
        ErrorCode::Disruptive,
        "this computer has a Bluetooth radio already, and Windows uses one at a time: the adapter would go unused, and could unsettle the devices paired to the radio this computer has",
    )
    .with_fix("plug it into a VM, which has no radio of its own: agent-hardware plug bluetooth --vm <name>")
    .with_details(json!({ "radios": radios })))
}

/// How long to wait for a disk's drive letter once its driver has started. Windows mounts the
/// volume a moment later. A disk with no file system Windows knows never gets a letter.
const LETTERED: Duration = Duration::from_secs(3);

/// The disks of a storage device: each one's number, and its volumes' drive letters.
fn disks(tree: &Node) -> Vec<(u32, Vec<String>)> {
    tree.walk()
        .iter()
        .filter(|n| {
            n.service
                .as_deref()
                .is_some_and(|s| s.eq_ignore_ascii_case("disk"))
        })
        .filter_map(|n| sys::disk_number(&n.instance_id))
        .map(|number| (number, sys::drive_letters(number)))
        .collect()
}

/// How long Windows may take to let a detached Bluetooth adapter go.
const RADIO_GONE: Duration = Duration::from_secs(10);

/// How long Windows must leave a smart card reader alone before it is unplugged, and how long
/// that may take. Windows reads a card within a second or two of its arrival.
const CARD_QUIET: Duration = Duration::from_millis(200);
const CARD_LIMIT: Duration = Duration::from_secs(3);

impl UsbDevice {
    /// Before a smart card reader's detach: take the card out, and wait until Windows has
    /// finished with it. A reader that goes in the middle of a command leaves Windows waiting 60
    /// seconds for the answer. It keeps the reader that long, and configures no other device on
    /// usbip-win2's hub.
    fn let_card_go(&self) {
        let UsbFunction::Smartcard(reader) = &self.func else {
            return;
        };
        if !reader.configured() {
            return;
        }
        reader.insert(false);
        let start = Instant::now();
        let (mut last, mut since) = (None, start);
        while start.elapsed() < CARD_LIMIT && (last.is_none() || since.elapsed() < CARD_QUIET) {
            std::thread::sleep(Duration::from_millis(10));
            let now = reader.settled();
            if now != last {
                (last, since) = (now, Instant::now());
            }
        }
    }

    /// After a Bluetooth adapter's detach: wait until Windows no longer has the radio. Its stack
    /// closes the connections first, and an adapter plugged before that ends would be refused
    /// for this one. Any other device is never among the radios.
    fn wait_until_no_radio(&self) {
        let Some(id) = self
            .instance
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        else {
            return;
        };
        let start = Instant::now();
        while start.elapsed() < RADIO_GONE
            && sys::bluetooth_radios()
                .iter()
                .any(|r| r.eq_ignore_ascii_case(&id))
        {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// The driver service a kind's class driver runs as, for knowing it bound.
fn bound(kind: DeviceKind, tree: &Node) -> bool {
    let has = |service: &str| {
        tree.walk().iter().any(|n| {
            n.started
                && n.service
                    .as_deref()
                    .is_some_and(|s| s.eq_ignore_ascii_case(service))
        })
    };
    // MMDevAPI makes the endpoints apps open (SWD\MMDEVAPI devnodes of class AudioEndpoint)
    // a second or two after usbaudio starts. Until then `configure --default` finds none.
    let endpoints = || {
        tree.walk()
            .iter()
            .filter(|n| {
                n.started
                    && n.class
                        .as_deref()
                        .is_some_and(|c| c.eq_ignore_ascii_case("AudioEndpoint"))
            })
            .count()
    };
    match kind {
        // HidUsb binds the device first and the input class driver its collection about
        // 300 ms later; keys and motion sent in between reach no app.
        DeviceKind::Keyboard => has("kbdhid"),
        DeviceKind::Mouse => has("mouhid"),
        // Their collections are raw PDOs, started as soon as HidUsb is.
        DeviceKind::Touchscreen | DeviceKind::Pen | DeviceKind::SecurityKey => has("HidUsb"),
        // The sensor collection's driver is UMDF (the reflector's service) and starts
        // seconds after HidUsb; until it does, the Sensor API cannot connect to the sensors.
        DeviceKind::Sensors => has("WUDFRd"),
        // HidBatt makes the collection a battery that Windows adds to its power status.
        DeviceKind::Battery => has("HidBatt"),
        // xusb22 for an Xbox 360 controller, HidUsb for a HID gamepad.
        DeviceKind::Gamepad => has("HidUsb") || has("xusb22"),
        DeviceKind::Camera => has("usbvideo"),
        DeviceKind::Microphone | DeviceKind::Speaker => has("usbaudio") && endpoints() >= 1,
        // usbccgp splits the composite: usbaudio takes the audio interfaces, HidUsb the call
        // controls. Both, so a press is not sent before Windows can read it, and both
        // endpoints, the earphones and the microphone.
        DeviceKind::Headset => has("usbaudio") && has("HidUsb") && endpoints() >= 2,
        DeviceKind::Storage => has("disk"),
        DeviceKind::Serial | DeviceKind::Gps | DeviceKind::Printer3d => has("usbser"),
        // The in-box CCID driver is a UMDF driver, so its service is the reflector.
        DeviceKind::Smartcard => has("WUDFRd"),
        // No driver binds a GUD device on Windows.
        DeviceKind::Display => tree.started,
        // usbprint binds the raw interface and makes its printer port.
        DeviceKind::Printer => has("usbprint"),
        // usbaudio.sys has the USB MIDI 1.0 class; Windows MIDI Services binds its own
        // usbmidi2.sys to the same devices where it is installed.
        DeviceKind::Midi => has("usbaudio") || has("usbmidi2"),
        // A scanner has IPP-USB interfaces only, which usbprint leaves alone: the device
        // starting is all there is to wait for.
        DeviceKind::Scanner => tree.started,
        // Windows 10 2004 and later have an in-box NCM host driver, UsbNcm.sys.
        DeviceKind::Network => has("UsbNcm"),
        DeviceKind::Bluetooth => has("BTHUSB"),
        // Never a USB device: the USB function refuses it before it is attached.
        DeviceKind::Ble => false,
    }
}

/// The instance id Windows has for `wanted`, which it spells in its own case.
fn instance_id(wanted: &str) -> Option<String> {
    sys::instance_ids("USB")
        .into_iter()
        .find(|id| id.eq_ignore_ascii_case(wanted))
}

/// Wait until the class driver of the USB device `wanted` runs and `configured` says the host
/// configured it, and return its instance id. One not bound in time is still named if it is
/// there, so `get` shows its tree.
fn find_bound(
    kind: DeviceKind,
    wanted: &str,
    limit: Duration,
    configured: impl Fn() -> bool,
) -> Option<String> {
    let found = sys::wait_for(limit, || {
        let id = instance_id(wanted)?;
        let tree = sys::node(&id)?;
        (bound(kind, &tree) && configured()).then_some(id)
    });
    let found = found.or_else(|| instance_id(wanted));
    if let (DeviceKind::Storage, Some(id)) = (kind, &found) {
        let _ = sys::wait_for(LETTERED, || {
            sys::node(id).filter(|tree| disks(tree).iter().any(|(_, letters)| !letters.is_empty()))
        });
    }
    found
}

/// Add to the `os` object of a device plugged with `--vm` what this backend's own devices have
/// there (`com_ports`, `disks`, `adapter`, `pnp`). The CLI runs outside the guest and cannot
/// know these, so the probe calls this inside it. With `wait`, the class driver gets that long
/// to bind first, as `plug` gives it on a host.
pub fn describe_in_guest(kind: DeviceKind, os: &mut Value, wait: Option<Duration>) {
    let part = |key: &str| os[key].as_str().map(str::to_string);
    let (Some(vendor), Some(product), Some(serial)) =
        (part("vendor_id"), part("product_id"), part("serial"))
    else {
        return;
    };
    let wanted = format!(r"USB\VID_{vendor}&PID_{product}\{serial}");
    let found = match wait {
        Some(limit) => find_bound(kind, &wanted, limit, || true),
        None => instance_id(&wanted),
    };
    if let Some(id) = found {
        describe(kind, &id, SystemTime::now(), os);
    }
}

/// Add what Windows has of the USB device `id` to its details: what its class driver made of it,
/// and its device tree. `plugged` is when it was plugged.
fn describe(kind: DeviceKind, id: &str, plugged: SystemTime, d: &mut Value) {
    d["instance_id"] = json!(id);
    let Some(tree) = sys::node(id) else { return };
    let nodes = tree.walk();
    match kind {
        DeviceKind::Serial | DeviceKind::Gps | DeviceKind::Printer3d => {
            let ports: Vec<String> = nodes
                .iter()
                .filter_map(|n| sys::device_parameter(&n.instance_id, "PortName"))
                .collect();
            d["com_ports"] = json!(ports);
        }
        DeviceKind::Storage => {
            let disks: Vec<Value> = disks(&tree)
                .into_iter()
                .map(|(number, letters)| json!({ "physical_drive": format!(r"\\.\PhysicalDrive{number}"), "drive_letters": letters }))
                .collect();
            d["disks"] = json!(disks);
        }
        // The adapter as Windows lists it, found by its MAC address, and the network
        // Windows took it to be.
        DeviceKind::Network => {
            let Some(mac) = d["mac"]
                .as_str()
                .and_then(|m| agent_hardware_core::Mac::parse(m).ok())
            else {
                return;
            };
            if let Some(adapter) = crate::net::adapter(mac) {
                d["adapter"] = adapter;
            }
            if let Some(network) = crate::net::network(mac, plugged) {
                d["network"] = network;
            }
        }
        DeviceKind::Keyboard
        | DeviceKind::Mouse
        | DeviceKind::Gamepad
        | DeviceKind::Camera
        | DeviceKind::Microphone
        | DeviceKind::Speaker
        | DeviceKind::Touchscreen
        | DeviceKind::Pen
        | DeviceKind::SecurityKey
        | DeviceKind::Sensors
        | DeviceKind::Battery
        | DeviceKind::Smartcard
        | DeviceKind::Display
        | DeviceKind::Headset
        | DeviceKind::Printer
        | DeviceKind::Midi
        | DeviceKind::Scanner
        | DeviceKind::Bluetooth
        | DeviceKind::Ble => {}
    }
    d["pnp"] = tree.to_json();
}

impl UsbDevice {
    /// Find the device in the PnP tree by its serial number (Windows uses a USB device's
    /// serial as the last part of its instance id) and wait for its class driver.
    fn locate(&self, limit: Duration) {
        let identity = self.func.identity();
        let wanted = format!(
            r"USB\VID_{:04X}&PID_{:04X}\{}",
            identity.vendor_id, identity.product_id, identity.serial
        );
        let found = find_bound(self.kind, &wanted, limit, || self.func.configured());
        *self.instance.lock().unwrap_or_else(|e| e.into_inner()) = found;
    }

    fn alive(&self) -> Result<()> {
        let finished = self
            .task
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_none_or(|t| t.is_finished());
        if finished {
            return Err(
                Error::new(ErrorCode::DeviceGone, "usbip-win2 detached this USB device")
                    .unsafe_retry(),
            );
        }
        Ok(())
    }
}

impl Device for UsbDevice {
    fn send(&self, event: &InputEvent, state: &State) -> Result<()> {
        self.alive()?;
        self.func.send(event, state)
    }

    fn details(&self) -> Value {
        let mut d = self.func.details();
        d["usbip_port"] = json!(self.usbip_port);
        d["tcp_port"] = json!(self.tcp_port);
        if let Some(image) = &self.image {
            d["image"] = json!(image);
        }
        let instance = self
            .instance
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some(id) = instance else { return d };
        describe(self.kind, &id, self.plugged, &mut d);
        d
    }

    fn observed(&self) -> Value {
        self.func.observed()
    }

    fn video(&self) -> Option<&dyn VideoSink> {
        self.func.video()
    }

    fn audio(&self) -> Option<&dyn AudioSink> {
        self.func.audio()
    }

    fn recorder(&self) -> Option<&dyn Recorder> {
        self.func.recorder()
    }

    fn serial(&self) -> Option<&dyn SerialPort> {
        self.func.serial()
    }

    fn security_key(&self) -> Option<&dyn SecurityKey> {
        self.func.security_key()
    }

    fn monitor(&self) -> Option<&dyn Monitor> {
        self.func.monitor()
    }

    fn printer(&self) -> Option<&dyn Printer> {
        self.func.printer()
    }

    fn midi(&self) -> Option<&dyn agent_hardware_core::MidiPort> {
        self.func.midi()
    }

    fn printer3d(&self) -> Option<&dyn agent_hardware_core::Printer3d> {
        self.func.printer3d()
    }

    fn scanner(&self) -> Option<&dyn Scanner> {
        self.func.scanner()
    }

    fn network(&self) -> Option<&dyn agent_hardware_core::NetworkPort> {
        self.func.network()
    }

    fn radio(&self) -> Option<std::sync::Arc<dyn agent_hardware_core::Radio>> {
        self.func.radio()
    }

    fn report(&self, state: &State) -> Result<()> {
        self.alive()?;
        self.func.report(state)
    }

    fn unplug(&self) -> Result<()> {
        self.let_card_go();
        let task = self.task.lock().unwrap_or_else(|e| e.into_inner()).take();
        // Detach first: dropping the connection alone makes usbip-win2 try to reattach.
        let detached = if self.brokered {
            broker::request(&broker::Request::UsbDetach {
                usbip_port: self.usbip_port,
            })
            .and_then(|r| broker::check(r, "detaching the device").map(|_| ()))
        } else {
            detach_direct(&self.exe, self.usbip_port)
        };
        if let Some(task) = task {
            task.abort();
        }
        match detached {
            Ok(()) => {
                self.wait_until_no_radio();
                Ok(())
            }
            // Already gone (the device dropped by itself): nothing left to do.
            Err(_)
                if self
                    .instance
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_ref()
                    .is_none_or(|id| sys::node(id).is_none()) =>
            {
                Ok(())
            }
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn port_from_attach_output() {
        assert_eq!(
            attached_port("successfully attached to port 3\r\n"),
            Some(3)
        );
        assert_eq!(attached_port("4\r\n"), Some(4), "--terse");
        assert_eq!(attached_port("usbip: error: something"), None);
    }
}
