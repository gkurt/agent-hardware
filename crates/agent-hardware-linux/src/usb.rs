//! Standard USB devices through vhci-hcd, the kernel's USB/IP client.
//!
//! Attaching needs no `usbip` tool and no network: a connected socket pair is created, one end
//! is handed to the kernel by writing `"<port> <fd> <devid> <speed>"` to vhci's `attach` file,
//! and [`agent_hardware_usb::serve`] speaks USB/IP on the other end. The kernel then enumerates
//! the device like any USB hardware. If the daemon dies, the socket closes and the kernel
//! detaches the device itself, so devices never outlive their owner.

use crate::sys::{self, FIX};
use agent_hardware_core::{
    Backend, BackendStatus, Device, DeviceKind, Error, ErrorCode, InputEvent, PlugSpec, Result, State, Via,
};
use agent_hardware_usb::descriptors::Identity;
use agent_hardware_usb::{hid, serve, HidDevice, Speed};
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
        let hid = HidDevice::new(
            spec.kind,
            Identity {
                vendor_id: spec.vendor_id,
                product_id: spec.product_id,
                bcd_device: 0x0100,
                manufacturer: "agent-hardware".into(),
                // Linux names a HID device "<manufacturer> <product>"; don't say it twice.
                product: spec.name.strip_prefix("agent-hardware ").unwrap_or(&spec.name).to_string(),
                serial: spec.serial.clone(),
            },
        );

        let (ours, theirs) = UnixStream::pair().map_err(|e| Error::from_io("socketpair", &e))?;
        let port = attach(&theirs, Speed::Full)?;
        // The kernel holds its own reference to the socket now.
        drop(theirs);

        ours.set_nonblocking(true).map_err(|e| Error::from_io("socket", &e))?;
        let stream = {
            let _guard = self.rt.enter();
            tokio::net::UnixStream::from_std(ours).map_err(|e| Error::from_io("socket", &e))?
        };
        let served = hid.clone();
        let task = self.rt.spawn(async move {
            // The stream ends when the device is detached; an error means the kernel side
            // went away, which the next `send` reports as DEVICE_GONE.
            let _ = serve(stream, served).await;
        });

        let device = UsbDevice { port, hid, task: Mutex::new(Some(task)), found: Mutex::new(None) };
        device.locate(Duration::from_secs(3));
        if !device.hid.host_view().configured {
            let _ = device.unplug();
            return Err(Error::internal(format!("the kernel did not configure the device on vhci port {port}"))
                .with_details(json!({ "port": port })));
        }
        Ok(Box::new(device))
    }
}

/// Attach the socket `theirs` to the first free vhci port of the right speed.
fn attach(theirs: &UnixStream, speed: Speed) -> Result<u32> {
    let status_path = vhci("status");
    let status = std::fs::read_to_string(&status_path).map_err(|e| Error::from_io("reading vhci status", &e))?;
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
    events: Vec<PathBuf>,
    hidraw: Vec<PathBuf>,
}

struct UsbDevice {
    port: u32,
    hid: Arc<HidDevice>,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    found: Mutex<Option<Found>>,
}

impl UsbDevice {
    /// Find the device in sysfs by its serial number and wait for its input node.
    fn locate(&self, limit: Duration) {
        let serial = &self.hid.identity().serial;
        let found = sys::wait_for(limit, || {
            let sysfs = find_by_serial(serial)?;
            let (events, hidraw) = sys::device_nodes(&sysfs);
            if events.is_empty() || !self.hid.host_view().configured {
                return None;
            }
            let busid = sysfs.file_name()?.to_string_lossy().into_owned();
            Some(Found { busid, sysfs, events, hidraw })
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
        match *event {
            InputEvent::MouseMove { dx, dy } => {
                let (xs, ys) = (hid::steps(dx, i16::MAX as i32), hid::steps(dy, i16::MAX as i32));
                for i in 0..xs.len().max(ys.len()) {
                    let x = xs.get(i).copied().unwrap_or(0) as i16;
                    let y = ys.get(i).copied().unwrap_or(0) as i16;
                    self.hid.push_report(hid::mouse_report(state, x, y, 0, 0));
                }
            }
            InputEvent::MouseWheel { dx, dy } => {
                // HID wheel +1 is away from the user (scroll up); agents say +dy = down.
                let (xs, ys) = (hid::steps(dx, i8::MAX as i32), hid::steps(-dy, i8::MAX as i32));
                for i in 0..xs.len().max(ys.len()) {
                    let pan = xs.get(i).copied().unwrap_or(0) as i8;
                    let wheel = ys.get(i).copied().unwrap_or(0) as i8;
                    self.hid.push_report(hid::mouse_report(state, 0, 0, wheel, pan));
                }
            }
            _ => self.hid.push_report(hid::report(state)),
        }
        Ok(())
    }

    fn details(&self) -> Value {
        let found = self.found.lock().unwrap_or_else(|e| e.into_inner());
        let id = self.hid.identity();
        let mut d = json!({
            "vhci_port": self.port,
            "vendor_id": format!("{:04x}", id.vendor_id),
            "product_id": format!("{:04x}", id.product_id),
            "serial": id.serial,
        });
        if let Some(f) = found.as_ref() {
            d["busid"] = json!(f.busid);
            d["sysfs"] = json!(f.sysfs);
            d["event_nodes"] = json!(f.events);
            d["hidraw_nodes"] = json!(f.hidraw);
        }
        d
    }

    fn observed(&self) -> Value {
        let host = self.hid.host_view();
        let mut o = json!({ "configured": host.configured, "reports_delivered": host.reports_delivered });
        if self.hid.kind() == DeviceKind::Keyboard {
            let leds = host.output_report.unwrap_or(0);
            o["leds"] = json!({ "num_lock": leds & 1 != 0, "caps_lock": leds & 2 != 0, "scroll_lock": leds & 4 != 0 });
        }
        o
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
