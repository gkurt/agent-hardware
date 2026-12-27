//! Standard USB devices through vhci-hcd, the kernel's USB/IP client.
//!
//! Attaching needs no `usbip` tool and no network: a connected socket pair is created, one end
//! is handed to the kernel by writing `"<port> <fd> <devid> <speed>"` to vhci's `attach` file,
//! and [`agent_hardware_usb::serve`] speaks USB/IP on the other end. The kernel then enumerates
//! the device like any USB hardware and binds its own class driver (`usbhid`, `uvcvideo`,
//! `snd-usb-audio`, `usb-storage`, `cdc_acm`). If the daemon dies, the socket closes and the
//! kernel detaches the device itself, so devices never outlive their owner.

use crate::sys::{self, Nodes, FIX, VHCI};
use agent_hardware_core::{
    AudioSink, Backend, BackendStatus, Device, DeviceKind, Error, ErrorCode, GamepadModel,
    InputEvent, Monitor, PlugSpec, Printer, Recorder, Result, Scanner, SecurityKey, SerialPort,
    State, Via, VideoSink,
};
use agent_hardware_usb::{serve, Speed, UsbFunction};
use serde_json::{json, Value};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

/// `VDEV_ST_NULL` in vhci's `status` file: the port is free.
const PORT_FREE: u32 = 4;

pub struct UsbBackend {
    rt: tokio::runtime::Handle,
}

impl UsbBackend {
    pub fn new(rt: tokio::runtime::Handle) -> Self {
        UsbBackend { rt }
    }
}

fn vhci(file: &str) -> PathBuf {
    Path::new(VHCI).join(file)
}

impl Backend for UsbBackend {
    fn via(&self) -> Via {
        Via::Usb
    }

    fn kinds(&self) -> &'static [DeviceKind] {
        DeviceKind::ALL
    }

    fn status(&self) -> BackendStatus {
        let (reason, fix) = if !Path::new(VHCI).exists() {
            let (reason, fix) = sys::module_missing("vhci-hcd");
            (Some(reason), Some(fix))
        } else if !sys::writable(&vhci("attach")) {
            (
                Some(format!(
                    "no permission to write {}",
                    vhci("attach").display()
                )),
                Some(FIX),
            )
        } else {
            (None, None)
        };
        BackendStatus {
            via: Via::Usb,
            available: reason.is_none(),
            kinds: self.kinds().to_vec(),
            fix: fix.map(str::to_string),
            reason,
        }
    }

    /// A HID device's battery is a report of its own: hid-input makes it a power_supply.
    fn battery(&self, kind: DeviceKind) -> bool {
        kind.carries_battery()
    }

    fn caveat(&self, kind: DeviceKind) -> Option<String> {
        // Without hid-multitouch, hid-generic binds a touchscreen and reads one finger's worth
        // of its report: the device enumerates, but multi-touch is lost. Distribution kernels
        // ship the driver; WSL's does not.
        match kind {
            DeviceKind::Touchscreen if !sys::has_module("hid-multitouch") => Some(
                "this kernel has no hid-multitouch driver, so a USB touchscreen would be read as a single \
                 pointer; --via uinput makes a full multi-touch device"
                    .to_string(),
            ),
            // The sensors still enumerate and their reports reach hidraw, but nothing turns
            // them into IIO devices for iio-sensor-proxy and apps.
            DeviceKind::Sensors if !sys::has_module("hid-sensor-hub") => Some(
                "this kernel has no hid-sensor-hub driver, so the sensors appear only as a raw HID device \
                 (hidraw); in a VM guest with the driver (--vm) they become IIO sensors"
                    .to_string(),
            ),
            // Without the gud driver the monitor enumerates but no DRM device appears, so
            // nothing draws on it.
            DeviceKind::Display if !sys::has_module("gud") => Some(
                "this kernel has no gud driver, so the display enumerates but the OS cannot draw on it; \
                 in a VM guest with the driver (--vm) it becomes a monitor"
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
            | DeviceKind::Display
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
            .with_fix(status.fix.unwrap_or_default()));
        }
        let (func, speed) = UsbFunction::new(spec)?;

        let (ours, theirs) = UnixStream::pair().map_err(|e| Error::from_io("socketpair", &e))?;
        let port = attach(&theirs, speed)?;
        // The kernel holds its own reference to the socket now.
        drop(theirs);

        ours.set_nonblocking(true)
            .map_err(|e| Error::from_io("socket", &e))?;
        let stream = {
            let _guard = self.rt.enter();
            tokio::net::UnixStream::from_std(ours).map_err(|e| Error::from_io("socket", &e))?
        };
        let served = func.function();
        let task = self.rt.spawn(async move {
            // The stream ends when the device is detached; an error means the kernel side
            // went away, which the next `send` reports as DEVICE_GONE.
            let _ = serve(stream, served).await;
        });

        let device = UsbDevice {
            port,
            kind: spec.kind,
            func,
            task: Mutex::new(Some(task)),
            found: Mutex::new(None),
            image: spec.disk.as_ref().map(|d| d.path.clone()),
            module: needed_module(spec.kind, spec.model),
        };
        // A first camera loads uvcvideo, which takes longer than an already-loaded usbhid;
        // usb-storage waits a second (its delay_use) before it scans a new disk.
        device.locate(Duration::from_secs(if spec.kind == DeviceKind::Storage {
            10
        } else {
            5
        }));
        if !device.func.configured() {
            let _ = device.unplug();
            return Err(Error::internal(format!(
                "the kernel did not configure the device on vhci port {port}"
            ))
            .with_details(json!({ "port": port })));
        }
        Ok(Box::new(device))
    }
}

/// Attach the socket `theirs` to the first free vhci port of the right speed.
fn attach(theirs: &UnixStream, speed: Speed) -> Result<u32> {
    let status = std::fs::read_to_string(vhci("status"))
        .map_err(|e| Error::from_io("reading vhci status", &e))?;
    // Ports on the high-speed root hub take low/full/high speed devices; "ss" ports super speed.
    let hub = match speed {
        Speed::Full | Speed::High => "hs",
    };
    let free: Vec<u32> = status
        .lines()
        .filter_map(|line| {
            let cols: Vec<&str> = line.split_whitespace().collect();
            let (h, port, sta) = (
                cols.first()?,
                cols.get(1)?.parse::<u32>().ok()?,
                cols.get(2)?.parse::<u32>().ok()?,
            );
            (*h == hub && sta == PORT_FREE).then_some(port)
        })
        .collect();
    if free.is_empty() {
        return Err(
            Error::new(ErrorCode::Unsupported, "every vhci-hcd port is in use")
                .with_details(json!({ "status": status })),
        );
    }
    let mut last = None;
    for port in free {
        let devid = 0x0001_0000 | (port + 2);
        let line = format!("{} {} {} {}", port, theirs.as_raw_fd(), devid, speed as u32);
        let result = std::fs::OpenOptions::new()
            .write(true)
            .open(vhci("attach"))
            .and_then(|mut f| f.write_all(line.as_bytes()));
        match result {
            Ok(()) => return Ok(port),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                return Err(Error::from_io("attaching to vhci-hcd", &e).with_fix(FIX));
            }
            // Busy: another process took the port between our read and our write.
            Err(e) => last = Some(e),
        }
    }
    let e = last.expect("at least one port was tried");
    Err(Error::from_io("attaching to vhci-hcd", &e))
}

struct Found {
    busid: String,
    sysfs: PathBuf,
    nodes: Nodes,
}

struct UsbDevice {
    port: u32,
    kind: DeviceKind,
    func: UsbFunction,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    found: Mutex<Option<Found>>,
    /// A storage device's disk image file.
    image: Option<PathBuf>,
    /// The kernel module that binds it, where kernels are built without it (WSL's has no xpad).
    module: Option<&'static str>,
}

/// The module a device needs where the backend's caveat cannot say so: a controller model is
/// bound only by its own driver (xpad, hid-playstation, hid-nintendo, hid-steam), but a gamepad is
/// otherwise a HID gamepad that any kernel's usbhid binds, so `plug` succeeds and `get` says
/// what is missing. A network adapter is bound by cdc_ncm alone, a Bluetooth adapter by btusb.
fn needed_module(kind: DeviceKind, model: GamepadModel) -> Option<&'static str> {
    if kind == DeviceKind::Network {
        return Some("cdc_ncm");
    }
    if kind == DeviceKind::Bluetooth {
        return Some("btusb");
    }
    if kind != DeviceKind::Gamepad {
        return None;
    }
    match model {
        GamepadModel::Generic => None,
        GamepadModel::Xbox360 | GamepadModel::XboxSeries | GamepadModel::XboxElite2 => Some("xpad"),
        GamepadModel::DualSense | GamepadModel::DualSenseEdge | GamepadModel::DualShock4 => {
            Some("hid-playstation")
        }
        GamepadModel::SwitchPro => Some("hid-nintendo"),
        // hid-nintendo takes its HID interface, and waits for this one to take the other.
        GamepadModel::Switch2Pro => Some("hid-nintendo-switch2-usb"),
        GamepadModel::SteamController => Some("hid-steam"),
    }
}

impl UsbDevice {
    /// Find the device in sysfs by its serial number and wait for its driver's node.
    fn locate(&self, limit: Duration) {
        let serial = &self.func.identity().serial;
        let found = sys::wait_for(limit, || {
            let sysfs = find_by_serial(serial)?;
            let nodes = sys::device_nodes(&sysfs);
            let bound = match self.kind {
                DeviceKind::Camera => !nodes.video.is_empty(),
                DeviceKind::Microphone | DeviceKind::Speaker => !nodes.pcm.is_empty(),
                DeviceKind::Storage => !nodes.block.is_empty(),
                DeviceKind::Serial | DeviceKind::Gps | DeviceKind::Printer3d => {
                    !nodes.tty.is_empty()
                }
                // hid-generic gives a sensor hub a hidraw node; hid-sensor-hub, IIO devices.
                DeviceKind::Sensors => !nodes.hidraw.is_empty() || !nodes.iio.is_empty(),
                DeviceKind::Battery => !nodes.hidraw.is_empty() || !nodes.hiddev.is_empty(),
                // No kernel driver: pcscd opens the reader through usbfs.
                DeviceKind::Smartcard => true,
                // gud makes a DRM device; without the driver there is nothing to wait for.
                DeviceKind::Display => !nodes.drm.is_empty() || !sys::has_module("gud"),
                // usblp makes a node for the raw interface; the IPP-USB interfaces have no
                // kernel driver (ipp-usb reaches them through usbfs). ipp-usb detaches usblp
                // as it takes the printer, often before the node is seen, so a printer it
                // holds is ready too.
                DeviceKind::Printer => {
                    !nodes.lp.is_empty() || !sys::has_module("usblp") || ipp_usb_holds(&sysfs)
                }
                // A scanner has no interface a kernel driver binds: ipp-usb reaches it through
                // usbfs, so it is ready once enumerated.
                DeviceKind::Scanner => true,
                // Browsers and libfido2 reach a security key through its hidraw node.
                DeviceKind::SecurityKey => !nodes.hidraw.is_empty(),
                // snd-usb-audio's card and usbhid's node for the call controls: apps reach
                // those through hidraw (WebHID, Teams) and the volume keys through evdev.
                DeviceKind::Headset => !nodes.pcm.is_empty() && !nodes.hidraw.is_empty(),
                // snd-usb-audio's card with a rawmidi device; the sequencer's ports for it come
                // with the card (snd-seq-midi).
                DeviceKind::Midi => !nodes.midi.is_empty(),
                // cdc_ncm makes a network interface; without it there is nothing to wait for.
                DeviceKind::Network => !nodes.net.is_empty() || !sys::has_module("cdc_ncm"),
                // btusb registers an HCI controller; without the driver there is nothing to
                // wait for.
                DeviceKind::Bluetooth => !nodes.bluetooth.is_empty() || !sys::has_module("btusb"),
                // Never a USB device: the USB function refuses it before it is attached.
                DeviceKind::Ble => false,
                DeviceKind::Keyboard
                | DeviceKind::Mouse
                | DeviceKind::Gamepad
                | DeviceKind::Touchscreen
                | DeviceKind::Pen => !nodes.events.is_empty(),
            };
            if !bound || !self.func.configured() {
                return None;
            }
            let busid = sysfs.file_name()?.to_string_lossy().into_owned();
            Some(Found {
                busid,
                sysfs,
                nodes,
            })
        });
        *self.found.lock().unwrap_or_else(|e| e.into_inner()) = found;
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
                Error::new(ErrorCode::DeviceGone, "the kernel detached this USB device")
                    .unsafe_retry(),
            );
        }
        Ok(())
    }
}

/// Where ALSA put a sound card: its number, the device apps open, and its PCM nodes.
fn alsa(d: &mut Value, nodes: &sys::Nodes) {
    if let Some((number, id)) = nodes.cards.first() {
        d["alsa_card"] = json!(number);
        d["alsa_device"] = json!(format!("hw:CARD={id},DEV=0"));
    }
    d["pcm_nodes"] = json!(nodes.pcm);
}

/// ipp-usb has claimed the printer's first IPP-USB interface: it reaches it through usbfs.
fn ipp_usb_holds(sysfs: &Path) -> bool {
    let Some(busid) = sysfs.file_name() else {
        return false;
    };
    let driver = std::fs::read_link(
        sysfs
            .join(format!("{}:1.1", busid.to_string_lossy()))
            .join("driver"),
    );
    driver.is_ok_and(|d| d.file_name().is_some_and(|n| n == "usbfs"))
}

fn find_by_serial(serial: &str) -> Option<PathBuf> {
    std::fs::read_dir("/sys/bus/usb/devices")
        .ok()?
        .flatten()
        .find_map(|entry| {
            let path = entry.path();
            let s = std::fs::read_to_string(path.join("serial")).ok()?;
            (s.trim() == serial).then(|| std::fs::canonicalize(&path).unwrap_or(path))
        })
}

impl Device for UsbDevice {
    fn send(&self, event: &InputEvent, state: &State) -> Result<()> {
        self.alive()?;
        self.func.send(event, state)
    }

    fn details(&self) -> Value {
        let found = self.found.lock().unwrap_or_else(|e| e.into_inner());
        let mut d = self.func.details();
        d["vhci_port"] = json!(self.port);
        if let Some(image) = &self.image {
            d["image"] = json!(image);
        }
        if let Some(module) = self.module.filter(|m| !sys::has_module(m)) {
            d["missing_module"] = json!(module);
            d["missing_module_effect"] = json!(format!("this kernel has no {module} module, so no driver binds the device and apps do not see it"));
        }
        if let Some(f) = found.as_ref() {
            d["busid"] = json!(f.busid);
            d["sysfs"] = json!(f.sysfs);
            // Read again rather than reported from enumeration: a driver can let go of an
            // interface later (ipp-usb detaches usblp from a printer as it takes it), and a
            // node that is gone must not be reported.
            let nodes = if f.sysfs.exists() {
                sys::device_nodes(&f.sysfs)
            } else {
                f.nodes.clone()
            };
            let f = Found {
                busid: f.busid.clone(),
                sysfs: f.sysfs.clone(),
                nodes,
            };
            match self.kind {
                DeviceKind::Camera => d["video_nodes"] = json!(f.nodes.video),
                DeviceKind::Microphone | DeviceKind::Speaker => alsa(&mut d, &f.nodes),
                DeviceKind::Headset => {
                    alsa(&mut d, &f.nodes);
                    d["event_nodes"] = json!(f.nodes.events);
                    d["hidraw_nodes"] = json!(f.nodes.hidraw);
                }
                DeviceKind::Midi => {
                    // amidi and other rawmidi programs open hw:CARD=<id>,DEV=0 (a port is a
                    // subdevice of it); the sequencer (aconnect, DAWs, browsers) lists a
                    // client named after the card, with a port per USB-MIDI cable.
                    if let Some((number, id)) = f.nodes.cards.first() {
                        d["alsa_card"] = json!(number);
                        d["alsa_rawmidi"] = json!(format!("hw:CARD={id},DEV=0"));
                    }
                    d["rawmidi_nodes"] = json!(f.nodes.midi);
                }
                DeviceKind::Storage => d["block_nodes"] = json!(f.nodes.block),
                // The interface cdc_ncm made, `enx` and the MAC under systemd's naming.
                DeviceKind::Network => d["interfaces"] = json!(f.nodes.net),
                // The controller btusb registered: `hci0` for BlueZ's `hciconfig`, `btmgmt
                // --index 0`, and the adapter's D-Bus path `/org/bluez/hci0`.
                DeviceKind::Bluetooth => d["controllers"] = json!(f.nodes.bluetooth),
                // Never a USB device: the USB function refuses it before it is attached.
                DeviceKind::Ble => {}
                DeviceKind::Serial | DeviceKind::Gps | DeviceKind::Printer3d => {
                    d["tty_nodes"] = json!(f.nodes.tty)
                }
                DeviceKind::SecurityKey => d["hidraw_nodes"] = json!(f.nodes.hidraw),
                DeviceKind::Sensors => {
                    d["iio_nodes"] = json!(f.nodes.iio);
                    d["hidraw_nodes"] = json!(f.nodes.hidraw);
                }
                DeviceKind::Battery => {
                    d["hiddev_nodes"] = json!(f.nodes.hiddev);
                    d["hidraw_nodes"] = json!(f.nodes.hidraw);
                }
                DeviceKind::Display => {
                    d["drm_nodes"] = json!(f.nodes.drm);
                    d["fb_nodes"] = json!(f.nodes.fb);
                }
                DeviceKind::Smartcard | DeviceKind::Printer | DeviceKind::Scanner => {
                    let read = |name: &str| {
                        std::fs::read_to_string(f.sysfs.join(name))
                            .ok()
                            .and_then(|s| s.trim().parse::<u32>().ok())
                    };
                    if let (Some(bus), Some(dev)) = (read("busnum"), read("devnum")) {
                        d["usb_node"] = json!(format!("/dev/bus/usb/{bus:03}/{dev:03}"));
                    }
                    if self.kind == DeviceKind::Printer {
                        d["lp_nodes"] = json!(f.nodes.lp);
                        if f.nodes.lp.is_empty() && ipp_usb_holds(&f.sysfs) {
                            d["lp_note"] = json!("ipp-usb holds this printer, and it detaches usblp from a printer it takes (a real one too), so there is no /dev/usb/lpN; plugged while ipp-usb is stopped, the printer keeps it");
                        }
                    }
                }
                DeviceKind::Keyboard
                | DeviceKind::Mouse
                | DeviceKind::Gamepad
                | DeviceKind::Touchscreen
                | DeviceKind::Pen => {
                    d["event_nodes"] = json!(f.nodes.events);
                    d["hidraw_nodes"] = json!(f.nodes.hidraw);
                }
            }
        }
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
        let task = self.task.lock().unwrap_or_else(|e| e.into_inner()).take();
        let detached = std::fs::OpenOptions::new()
            .write(true)
            .open(vhci("detach"))
            .and_then(|mut f| f.write_all(self.port.to_string().as_bytes()));
        if let Some(task) = task {
            task.abort();
        }
        match detached {
            Ok(()) => Ok(()),
            // Already detached (the kernel dropped it, or the task ended): nothing left to do.
            Err(e) if e.raw_os_error() == Some(libc::EINVAL) => Ok(()),
            Err(e) => Err(Error::from_io("detaching from vhci-hcd", &e)),
        }
    }
}
