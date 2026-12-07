//! Standard USB devices through vhci-hcd, the kernel's USB/IP client.
//!
//! Attaching needs no `usbip` tool and no network: a connected socket pair is created, one end
//! is handed to the kernel by writing `"<port> <fd> <devid> <speed>"` to vhci's `attach` file,
//! and [`agent_hardware_usb::serve`] speaks USB/IP on the other end. The kernel then enumerates
//! the device like any USB hardware and binds its own class driver (`usbhid`, `uvcvideo`,
//! `snd-usb-audio`, `usb-storage`, `cdc_acm`). If the daemon dies, the socket closes and the
//! kernel detaches the device itself, so devices never outlive their owner.

use crate::sys::{self, Nodes, FIX};
use agent_hardware_core::{
    AudioSink, Backend, BackendStatus, Device, DeviceKind, Error, ErrorCode, InputEvent, PlugSpec, Recorder, Result, SerialPort, State, Via,
    VideoSink,
};
use agent_hardware_usb::descriptors::Identity;
use agent_hardware_usb::{hid, serve, CdcAcm, FileStore, Function, HidDevice, MscDevice, Speed, UacDevice, UacSpeaker, UvcDevice};
use serde_json::{json, Value};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const VHCI: &str = "/sys/devices/platform/vhci_hcd.0";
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

/// The USB class function behind a device.
#[derive(Clone)]
enum Func {
    Hid(Arc<HidDevice>),
    Uvc(Arc<UvcDevice>),
    Uac(Arc<UacDevice>),
    Speaker(Arc<UacSpeaker>),
    Msc(Arc<MscDevice>),
    Serial(Arc<CdcAcm>),
}

impl Func {
    fn configured(&self) -> bool {
        match self {
            Func::Hid(h) => h.host_view().configured,
            Func::Uvc(u) => u.view().configured,
            Func::Uac(a) => a.view().configured,
            Func::Speaker(s) => s.view().configured,
            Func::Msc(m) => m.view().configured,
            Func::Serial(s) => s.view().configured,
        }
    }

    fn identity(&self) -> &Identity {
        match self {
            Func::Hid(h) => h.identity(),
            Func::Uvc(u) => u.identity(),
            Func::Uac(a) => a.identity(),
            Func::Speaker(s) => s.identity(),
            Func::Msc(m) => m.identity(),
            Func::Serial(s) => s.identity(),
        }
    }

    fn function(&self) -> Arc<dyn Function> {
        match self {
            Func::Hid(h) => h.clone(),
            Func::Uvc(u) => u.clone(),
            Func::Uac(a) => a.clone(),
            Func::Speaker(s) => s.clone(),
            Func::Msc(m) => m.clone(),
            Func::Serial(s) => s.clone(),
        }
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
        let (available, reason) = if !Path::new(VHCI).exists() {
            (false, Some("the vhci-hcd kernel module is not loaded".to_string()))
        } else if !sys::writable(&vhci("attach")) {
            (false, Some(format!("no permission to write {}", vhci("attach").display())))
        } else {
            (true, None)
        };
        BackendStatus {
            via: Via::Usb,
            available,
            kinds: self.kinds().to_vec(),
            fix: (!available).then(|| FIX.to_string()),
            reason,
        }
    }

    fn plug(&self, spec: &PlugSpec) -> Result<Box<dyn Device>> {
        let status = self.status();
        if !status.available {
            return Err(Error::new(ErrorCode::BackendUnavailable, status.reason.unwrap_or_default()).with_fix(FIX));
        }
        let identity = Identity {
            vendor_id: spec.vendor_id,
            product_id: spec.product_id,
            bcd_device: 0x0100,
            manufacturer: "agent-hardware".into(),
            // Linux names a HID device "<manufacturer> <product>"; don't say it twice.
            product: spec.name.strip_prefix("agent-hardware ").unwrap_or(&spec.name).to_string(),
            serial: spec.serial.clone(),
        };
        let (func, speed) = match spec.kind {
            DeviceKind::Keyboard | DeviceKind::Mouse | DeviceKind::Gamepad => {
                let hid = HidDevice::new(spec.kind, identity).ok_or_else(|| Error::internal("not a HID kind"))?;
                (Func::Hid(hid), Speed::Full)
            }
            // Uncompressed video needs USB 2.0 high speed: 640x480 YUY2 at 30 fps is 18 MB/s.
            DeviceKind::Camera => (Func::Uvc(UvcDevice::new(identity, spec.video)), Speed::High),
            // 48 kHz mono 16-bit is 96 bytes a millisecond: full speed, one packet a frame.
            DeviceKind::Microphone => (Func::Uac(UacDevice::new(identity)), Speed::Full),
            // 48 kHz stereo 16-bit is 192 bytes a millisecond: full speed too.
            DeviceKind::Speaker => (Func::Speaker(UacSpeaker::new(identity)), Speed::Full),
            // High speed: 512-byte bulk packets, and a stick's usual 30+ MB/s.
            DeviceKind::Storage => {
                let disk = spec.disk.as_ref().ok_or_else(|| Error::internal("a storage device needs a disk image"))?;
                let store = FileStore::open(&disk.path, disk.read_only)
                    .map_err(|e| Error::from_io(&format!("opening {}", disk.path.display()), &e))?;
                (Func::Msc(MscDevice::new(identity, Box::new(store), disk.read_only)), Speed::High)
            }
            // Full speed: 64-byte packets carry about 1 MB/s, far past any baud rate.
            DeviceKind::Serial => (Func::Serial(CdcAcm::new(identity)), Speed::Full),
        };

        let (ours, theirs) = UnixStream::pair().map_err(|e| Error::from_io("socketpair", &e))?;
        let port = attach(&theirs, speed)?;
        // The kernel holds its own reference to the socket now.
        drop(theirs);

        ours.set_nonblocking(true).map_err(|e| Error::from_io("socket", &e))?;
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
        };
        // A first camera loads uvcvideo, which takes longer than an already-loaded usbhid;
        // usb-storage waits a second (its delay_use) before it scans a new disk.
        device.locate(Duration::from_secs(if spec.kind == DeviceKind::Storage { 10 } else { 5 }));
        if !device.func.configured() {
            let _ = device.unplug();
            return Err(Error::internal(format!("the kernel did not configure the device on vhci port {port}"))
                .with_details(json!({ "port": port })));
        }
        Ok(Box::new(device))
    }
}

/// Attach the socket `theirs` to the first free vhci port of the right speed.
fn attach(theirs: &UnixStream, speed: Speed) -> Result<u32> {
    let status = std::fs::read_to_string(vhci("status")).map_err(|e| Error::from_io("reading vhci status", &e))?;
    // Ports on the high-speed root hub take low/full/high speed devices; "ss" ports super speed.
    let hub = match speed {
        Speed::Full | Speed::High => "hs",
    };
    let free: Vec<u32> = status
        .lines()
        .filter_map(|line| {
            let cols: Vec<&str> = line.split_whitespace().collect();
            let (h, port, sta) = (cols.first()?, cols.get(1)?.parse::<u32>().ok()?, cols.get(2)?.parse::<u32>().ok()?);
            (*h == hub && sta == PORT_FREE).then_some(port)
        })
        .collect();
    if free.is_empty() {
        return Err(Error::new(ErrorCode::Unsupported, "every vhci-hcd port is in use")
            .with_details(json!({ "status": status })));
    }
    let mut last = None;
    for port in free {
        let devid = 0x0001_0000 | (port + 2);
        let line = format!("{} {} {} {}", port, theirs.as_raw_fd(), devid, speed as u32);
        let result = std::fs::OpenOptions::new().write(true).open(vhci("attach")).and_then(|mut f| f.write_all(line.as_bytes()));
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
    func: Func,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    found: Mutex<Option<Found>>,
    /// A storage device's disk image file.
    image: Option<PathBuf>,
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
                DeviceKind::Serial => !nodes.tty.is_empty(),
                DeviceKind::Keyboard | DeviceKind::Mouse | DeviceKind::Gamepad => !nodes.events.is_empty(),
            };
            if !bound || !self.func.configured() {
                return None;
            }
            let busid = sysfs.file_name()?.to_string_lossy().into_owned();
            Some(Found { busid, sysfs, nodes })
        });
        *self.found.lock().unwrap_or_else(|e| e.into_inner()) = found;
    }

    fn alive(&self) -> Result<()> {
        let finished = self.task.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_none_or(|t| t.is_finished());
        if finished {
            return Err(Error::new(ErrorCode::DeviceGone, "the kernel detached this USB device").unsafe_retry());
        }
        Ok(())
    }
}

fn find_by_serial(serial: &str) -> Option<PathBuf> {
    std::fs::read_dir("/sys/bus/usb/devices").ok()?.flatten().find_map(|entry| {
        let path = entry.path();
        let s = std::fs::read_to_string(path.join("serial")).ok()?;
        (s.trim() == serial).then(|| std::fs::canonicalize(&path).unwrap_or(path))
    })
}

impl Device for UsbDevice {
    fn send(&self, event: &InputEvent, state: &State) -> Result<()> {
        self.alive()?;
        let Func::Hid(hid) = &self.func else {
            return Err(Error::new(ErrorCode::WrongKind, "this device takes no input events"));
        };
        match *event {
            InputEvent::MouseMove { dx, dy } => {
                let (xs, ys) = (hid::steps(dx, i16::MAX as i32), hid::steps(dy, i16::MAX as i32));
                for i in 0..xs.len().max(ys.len()) {
                    let x = xs.get(i).copied().unwrap_or(0) as i16;
                    let y = ys.get(i).copied().unwrap_or(0) as i16;
                    hid.push_report(hid::mouse_report(state, x, y, 0, 0));
                }
            }
            InputEvent::MouseWheel { dx, dy } => {
                // HID wheel +1 is away from the user (scroll up); agents say +dy = down.
                let (xs, ys) = (hid::steps(dx, i8::MAX as i32), hid::steps(-dy, i8::MAX as i32));
                for i in 0..xs.len().max(ys.len()) {
                    let pan = xs.get(i).copied().unwrap_or(0) as i8;
                    let wheel = ys.get(i).copied().unwrap_or(0) as i8;
                    hid.push_report(hid::mouse_report(state, 0, 0, wheel, pan));
                }
            }
            _ => hid.push_report(hid::report(state)),
        }
        Ok(())
    }

    fn details(&self) -> Value {
        let found = self.found.lock().unwrap_or_else(|e| e.into_inner());
        let id = self.func.identity();
        let mut d = json!({
            "vhci_port": self.port,
            "vendor_id": format!("{:04x}", id.vendor_id),
            "product_id": format!("{:04x}", id.product_id),
            "serial": id.serial,
        });
        if let Func::Uvc(u) = &self.func {
            d["format"] = json!(u.format());
        }
        if let Some(image) = &self.image {
            d["image"] = json!(image);
        }
        if let Some(f) = found.as_ref() {
            d["busid"] = json!(f.busid);
            d["sysfs"] = json!(f.sysfs);
            match self.kind {
                DeviceKind::Camera => d["video_nodes"] = json!(f.nodes.video),
                DeviceKind::Microphone | DeviceKind::Speaker => {
                    if let Some((number, id)) = f.nodes.cards.first() {
                        d["alsa_card"] = json!(number);
                        d["alsa_device"] = json!(format!("hw:CARD={id},DEV=0"));
                    }
                    d["pcm_nodes"] = json!(f.nodes.pcm);
                }
                DeviceKind::Storage => d["block_nodes"] = json!(f.nodes.block),
                DeviceKind::Serial => d["tty_nodes"] = json!(f.nodes.tty),
                DeviceKind::Keyboard | DeviceKind::Mouse | DeviceKind::Gamepad => {
                    d["event_nodes"] = json!(f.nodes.events);
                    d["hidraw_nodes"] = json!(f.nodes.hidraw);
                }
            }
        }
        d
    }

    fn observed(&self) -> Value {
        match &self.func {
            Func::Hid(hid) => {
                let host = hid.host_view();
                let mut o = json!({ "configured": host.configured, "reports_delivered": host.reports_delivered });
                if hid.kind() == DeviceKind::Keyboard {
                    let leds = host.output_report.unwrap_or(0);
                    o["leds"] = json!({ "num_lock": leds & 1 != 0, "caps_lock": leds & 2 != 0, "scroll_lock": leds & 4 != 0 });
                }
                o
            }
            Func::Uvc(u) => {
                let v = u.view();
                json!({ "configured": v.configured, "streaming": v.streaming, "frames_sent": v.frames_sent })
            }
            Func::Uac(a) => {
                let v = a.view();
                let mut o = json!({
                    "configured": v.configured,
                    "streaming": v.streaming,
                    "muted": v.muted,
                    "volume_db": v.volume_db,
                    "ms_sent": v.ms_sent,
                });
                if let Some(clip) = v.clip {
                    o["clip"] = json!(clip);
                }
                o
            }
            Func::Msc(m) => {
                let v = m.view();
                json!({
                    "configured": v.configured,
                    "capacity": v.capacity,
                    "read_only": v.read_only,
                    "locked": v.locked,
                    "ejected": v.ejected,
                    "bytes_read": v.bytes_read,
                    "bytes_written": v.bytes_written,
                })
            }
            Func::Serial(s) => {
                let v = s.view();
                json!({
                    "configured": v.configured,
                    "open": v.dtr,
                    "line": v.line.summary(),
                    "line_coding": v.line,
                    "dtr": v.dtr,
                    "rts": v.rts,
                    "breaks": v.breaks,
                    "received": v.received,
                    "unread": v.unread,
                    "dropped": v.dropped,
                    "delivered": v.delivered,
                    "pending": v.pending,
                })
            }
            Func::Speaker(s) => {
                let v = s.view();
                let mut o = json!({
                    "configured": v.configured,
                    "streaming": v.streaming,
                    "muted": v.muted,
                    "volume_db": v.volume_db,
                    "ms_received": v.ms_received,
                    "level_dbfs": v.level_dbfs,
                });
                if let Some(ms) = v.recording_ms {
                    o["recording"] = json!({ "ms": ms, "truncated": v.recording_truncated });
                }
                o
            }
        }
    }

    fn video(&self) -> Option<&dyn VideoSink> {
        match &self.func {
            Func::Uvc(u) => Some(u.as_ref()),
            Func::Hid(_) | Func::Uac(_) | Func::Speaker(_) | Func::Msc(_) | Func::Serial(_) => None,
        }
    }

    fn audio(&self) -> Option<&dyn AudioSink> {
        match &self.func {
            Func::Uac(a) => Some(a.as_ref()),
            Func::Hid(_) | Func::Uvc(_) | Func::Speaker(_) | Func::Msc(_) | Func::Serial(_) => None,
        }
    }

    fn recorder(&self) -> Option<&dyn Recorder> {
        match &self.func {
            Func::Speaker(s) => Some(s.as_ref()),
            Func::Hid(_) | Func::Uvc(_) | Func::Uac(_) | Func::Msc(_) | Func::Serial(_) => None,
        }
    }

    fn serial(&self) -> Option<&dyn SerialPort> {
        match &self.func {
            Func::Serial(s) => Some(s.as_ref()),
            Func::Hid(_) | Func::Uvc(_) | Func::Uac(_) | Func::Speaker(_) | Func::Msc(_) => None,
        }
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
