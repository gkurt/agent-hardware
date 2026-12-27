//! `--via iohid`: HID devices made with `IOHIDUserDevice` (IOKit/hidsystem/IOHIDUserDevice.h),
//! which IOKit lists as any other HID device: keyboards and mice that are devices (where
//! `cgevent` only posts input), gamepads, touchscreens, pens, security keys, sensors and
//! batteries. A `hal` headset's call buttons and battery are one too ([`HidSide`]).
//!
//! The device is the same [`UsbFunction`] the USB backends serve (but for the Xbox Series and
//! Elite 2 pads, which are their Bluetooth HID form: [`UsbFunction::hid_only`]), carried by a
//! [`HidBridge`] instead of USB: the bridge enumerates it as a host would, and this backend
//! hands IOKit its report descriptor, its input reports as they come, and IOKit's set and get
//! report calls back to it. So a key's reports, a security key's CTAPHID exchange and a
//! battery's feature reports are byte for byte what they are over USB.
//!
//! macOS makes the device only for a process signed with the
//! `com.apple.developer.hid.virtual.device` entitlement, which Apple grants per app (it is
//! restricted: a provisioning profile carries it, so the binary must be in a signed app
//! bundle). The released `AgentHardware.app` has it. Without it
//! `IOHIDUserDeviceCreateWithProperties` returns NULL, and `status` says the backend is
//! unavailable and why.
#![allow(non_upper_case_globals)]

use crate::cf::{CFTypeRef, Owned};
use agent_hardware_core::{
    Backend, BackendStatus, Device, DeviceKind, Error, ErrorCode, InputEvent, PlugSpec, Result,
    SecurityKey, State, Via,
};
use agent_hardware_usb::hid_bridge::{HidBridge, ReportType};
use agent_hardware_usb::UsbFunction;
use block2::RcBlock;
use serde_json::{json, Value};
use std::ffi::{c_void, CString};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

/// The entitlement IOHIDUserDevice requires.
pub const ENTITLEMENT: &str = "com.apple.developer.hid.virtual.device";
/// How long IOKit waits for a set or get report to be answered, in microseconds
/// (kIOHIDRequestTimeoutKey): the bridge answers at once.
const REQUEST_TIMEOUT_US: i64 = 1_000_000;
/// How often the input pump looks at its stop flag while no report comes.
const PUMP_IDLE: Duration = Duration::from_millis(100);
/// How long unplug waits for IOKit to finish with the device before releasing it.
const CANCEL_WAIT: Duration = Duration::from_secs(2);

type IOHIDUserDeviceRef = *mut c_void;
type IOReturn = i32;
const kIOReturnSuccess: IOReturn = 0;
// IOReturn.h: iokit_common_err(0x2bc) and (0x2c7), as the signed values the blocks return.
const kIOReturnError: IOReturn = 0xE000_02BC_u32 as i32;
const kIOReturnUnsupported: IOReturn = 0xE000_02C7_u32 as i32;
/// IOHIDUserDeviceOptionsCreateOnActivate: no kernel device until the blocks are in place,
/// so no set or get report is dropped.
const CREATE_ON_ACTIVATE: u32 = 1;

type SetReportBlock = block2::Block<dyn Fn(u32, u32, *const u8, isize) -> IOReturn>;
type GetReportBlock = block2::Block<dyn Fn(u32, u32, *mut u8, *mut isize) -> IOReturn>;
type CancelBlock = block2::Block<dyn Fn()>;

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IOHIDUserDeviceCreateWithProperties(
        allocator: *const c_void,
        properties: CFTypeRef,
        options: u32,
    ) -> IOHIDUserDeviceRef;
    fn IOHIDUserDeviceRegisterSetReportBlock(device: IOHIDUserDeviceRef, block: &SetReportBlock);
    fn IOHIDUserDeviceRegisterGetReportBlock(device: IOHIDUserDeviceRef, block: &GetReportBlock);
    fn IOHIDUserDeviceSetDispatchQueue(device: IOHIDUserDeviceRef, queue: *mut c_void);
    fn IOHIDUserDeviceSetCancelHandler(device: IOHIDUserDeviceRef, handler: &CancelBlock);
    fn IOHIDUserDeviceActivate(device: IOHIDUserDeviceRef);
    fn IOHIDUserDeviceCancel(device: IOHIDUserDeviceRef);
    fn IOHIDUserDeviceHandleReportWithTimeStamp(
        device: IOHIDUserDeviceRef,
        timestamp: u64,
        report: *const u8,
        len: isize,
    ) -> IOReturn;
}

extern "C" {
    fn dispatch_queue_create(label: *const libc::c_char, attr: *const c_void) -> *mut c_void;
    fn dispatch_release(object: *mut c_void);
    fn mach_absolute_time() -> u64;
}

/// Whether this process is signed with [`ENTITLEMENT`].
pub(crate) fn entitled() -> bool {
    crate::cf::entitled(ENTITLEMENT)
}

fn unentitled() -> String {
    format!(
        "this agent-hardware is not signed with the {ENTITLEMENT} entitlement, without which macOS makes no virtual HID device; \
         Apple grants it per app, in a provisioning profile, so the binary must be in an app bundle signed with one"
    )
}

/// What to do about [`unentitled`].
const UNENTITLED_FIX: &str =
    "use a release (`npm install -g agent-hardware` or `brew install gkurt/tap/agent-hardware`), whose AgentHardware.app is signed with it";

fn unavailable() -> Error {
    Error::new(ErrorCode::BackendUnavailable, unentitled()).with_fix(UNENTITLED_FIX)
}

pub struct IoHidBackend;

impl Backend for IoHidBackend {
    fn via(&self) -> Via {
        Via::IoHid
    }

    fn kinds(&self) -> &'static [DeviceKind] {
        &[
            DeviceKind::Keyboard,
            DeviceKind::Mouse,
            DeviceKind::Gamepad,
            DeviceKind::Touchscreen,
            DeviceKind::Pen,
            DeviceKind::SecurityKey,
            DeviceKind::Sensors,
            DeviceKind::Battery,
        ]
    }

    fn status(&self) -> BackendStatus {
        let available = entitled();
        BackendStatus {
            via: Via::IoHid,
            available,
            kinds: self.kinds().to_vec(),
            reason: (!available).then(unentitled),
            fix: (!available).then(|| UNENTITLED_FIX.into()),
        }
    }

    /// The bridge serves the USB function's report descriptor, battery report included.
    fn battery(&self, kind: DeviceKind) -> bool {
        kind.carries_battery()
    }

    /// What macOS makes of each kind, as seen on macOS 27 (2026-12-09): the device always
    /// appears to apps that read HID devices, but macOS itself acts on some kinds only.
    fn caveat(&self, kind: DeviceKind) -> Option<String> {
        match kind {
            DeviceKind::Touchscreen => Some(
                "macOS has no touchscreen support: the touchscreen moves no pointer and apps get no touches; only apps that read HID \
                 devices see it"
                    .into(),
            ),
            DeviceKind::Pen => Some(
                "the pen points on the main display (the one with the menu bar); apps see it as a pen that hovers, touches down and \
                 draws, but macOS passes on neither its pressure nor its tilt (apps read 0)"
                    .into(),
            ),
            DeviceKind::Sensors => Some(
                "macOS gives apps no API for a HID sensor hub (Chrome's Generic Sensor API connects to none of its sensors); only apps \
                 that read HID devices see it"
                    .into(),
            ),
            DeviceKind::Battery => Some(
                "macOS takes the battery for a UPS (pmset -g ps lists it), and Chrome's Battery Status API does not follow it. \
                 Set unplugged (--unplugged), it is the computer's power source: macOS alerts that the computer runs on UPS backup \
                 power, applies its UPS Power settings (`pmset -g custom`: often sleep after a minute idle), and shuts down by its \
                 UPS settings (`pmset -g ups`) if any are on"
                    .into(),
            ),
            DeviceKind::Keyboard | DeviceKind::Mouse | DeviceKind::Gamepad | DeviceKind::SecurityKey => None,
            DeviceKind::Camera
            | DeviceKind::Microphone
            | DeviceKind::Speaker
            | DeviceKind::Storage
            | DeviceKind::Serial
            | DeviceKind::Gps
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
        Ok(Box::new(IoHidDevice(HidSide::new(spec)?)))
    }
}

/// The HID interface of a device, as an IOHIDUserDevice: all of it, or a headset's call
/// buttons and battery, whose sound is the audio plug-in's.
pub(crate) struct HidSide {
    pub(crate) function: UsbFunction,
    /// Taken at unplug; the pump holds the other reference until it ends.
    device: Mutex<Option<Arc<UserDevice>>>,
    stop: Arc<AtomicBool>,
    sent: Arc<AtomicU64>,
    pump: Mutex<Option<JoinHandle<()>>>,
}

impl HidSide {
    pub(crate) fn new(spec: &PlugSpec) -> Result<HidSide> {
        let function = UsbFunction::hid_only(spec)?;
        let bridge =
            Arc::new(HidBridge::new(function.function()).map_err(|e| {
                Error::internal(format!("enumerating the {}: {e}", spec.kind.name()))
            })?);
        let id = function.identity().clone();
        let properties = Owned::dictionary(&[
            ("ReportDescriptor", &Owned::data(bridge.report_descriptor())),
            ("VendorID", &Owned::int(id.vendor_id as i64)),
            ("ProductID", &Owned::int(id.product_id as i64)),
            ("VersionNumber", &Owned::int(id.bcd_device as i64)),
            ("Manufacturer", &Owned::string(&id.manufacturer)),
            ("Product", &Owned::string(&id.product)),
            ("SerialNumber", &Owned::string(&id.serial)),
            // GameController recognises a DualSense, DualShock 4 and Switch Pro by their ids
            // over this transport too (seen on macOS 27.2), so the device says what it is.
            ("Transport", &Owned::string("Virtual")),
            ("RequestTimeout", &Owned::int(REQUEST_TIMEOUT_US)),
        ]);
        let device = UserDevice::create(&properties, Arc::clone(&bridge), &spec.id)?;
        let device = Arc::new(device);
        let stop = Arc::new(AtomicBool::new(false));
        let sent = Arc::new(AtomicU64::new(0));
        let pump = {
            let (device, bridge, stop, sent, kind) = (
                Arc::clone(&device),
                Arc::clone(&bridge),
                Arc::clone(&stop),
                Arc::clone(&sent),
                spec.kind,
            );
            std::thread::Builder::new()
                .name(format!("iohid {}", spec.id))
                .spawn(move || pump(kind, &device, &bridge, &stop, &sent))
                .map_err(|e| Error::from_io("starting the HID thread", &e))?
        };
        if through_event_system(spec.kind) {
            // Input sent before the event system opens the device reaches no app: a pen
            // hovered at once after plugging moved nothing. So plug returns once it is open.
            let deadline = std::time::Instant::now() + OPEN_TIMEOUT;
            while !crate::cf::hid_event_service_open(&id.serial)
                && std::time::Instant::now() < deadline
            {
                std::thread::sleep(Duration::from_millis(25));
            }
        }
        Ok(HidSide {
            function,
            device: Mutex::new(Some(device)),
            stop,
            sent,
            pump: Mutex::new(Some(pump)),
        })
    }

    /// Input reports IOKit has accepted.
    pub(crate) fn sent(&self) -> u64 {
        self.sent.load(Ordering::Relaxed)
    }

    pub(crate) fn unplug(&self) {
        self.stop.store(true, Ordering::Release);
        self.function.function().ready().notify_one();
        if let Some(pump) = self.pump.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = pump.join();
        }
        // The last reference: dropping it cancels the device, which IOKit then removes.
        drop(self.device.lock().unwrap_or_else(|e| e.into_inner()).take());
    }
}

/// How long `plug` waits for macOS's HID event system to open a new device (it takes a few
/// hundred milliseconds).
const OPEN_TIMEOUT: Duration = Duration::from_secs(3);

/// Whether macOS's HID event system (AppleUserHIDEventDriver) takes the kind's input to apps;
/// the others reach apps through their own frameworks (FIDO, UPS, sensors) or HID itself.
fn through_event_system(kind: DeviceKind) -> bool {
    match kind {
        DeviceKind::Keyboard
        | DeviceKind::Mouse
        | DeviceKind::Gamepad
        | DeviceKind::Touchscreen
        | DeviceKind::Pen
        | DeviceKind::Headset => true,
        DeviceKind::SecurityKey | DeviceKind::Sensors | DeviceKind::Battery => false,
        DeviceKind::Camera
        | DeviceKind::Microphone
        | DeviceKind::Speaker
        | DeviceKind::Storage
        | DeviceKind::Serial
        | DeviceKind::Gps
        | DeviceKind::Smartcard
        | DeviceKind::Display
        | DeviceKind::Printer
        | DeviceKind::Midi
        | DeviceKind::Scanner
        | DeviceKind::Printer3d
        | DeviceKind::Network
        | DeviceKind::Bluetooth
        | DeviceKind::Ble => false,
    }
}

/// macOS's HID event driver takes a stylus as touching from its pressure, at this share of
/// its range (`DigitizerTipThreshold` = 75 on the event service, seen on macOS 27), and not
/// from its tip switch: below it, a pen whose tip is down only hovers.
const PEN_TIP_THRESHOLD: f32 = 0.75;

/// Hand IOKit every input report the function makes, until `stop`, ticking a function that
/// keeps time of its own. A pen's reports carry its
/// touch in their pressure as well, the one way macOS reads it, and a touch that does not
/// move is nudged, as macOS drops it otherwise.
fn pump(
    kind: DeviceKind,
    device: &UserDevice,
    bridge: &HidBridge,
    stop: &AtomicBool,
    sent: &AtomicU64,
) {
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
    else {
        return;
    };
    runtime.block_on(async {
        let mut last_pen: Option<Vec<u8>> = None;
        // A function that sends reports on a timer of its own (a Switch Pro's stream) is
        // ticked here, as the USB server ticks it between transfers.
        let mut ticker = bridge.tick_interval().map(|period| {
            let mut t = tokio::time::interval(period);
            t.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            t
        });
        while !stop.load(Ordering::Acquire) {
            // Registered before looking, so a report pushed in between still wakes it.
            let ready = bridge.ready().notified();
            tokio::pin!(ready);
            ready.as_mut().enable();
            for mut report in bridge.take_input() {
                if kind == DeviceKind::Pen {
                    let as_made = report.clone();
                    agent_hardware_usb::hid::pen_report_nudge_if_still(
                        &mut report,
                        last_pen.as_deref(),
                    );
                    agent_hardware_usb::hid::pen_report_tip_by_pressure(
                        &mut report,
                        PEN_TIP_THRESHOLD,
                    );
                    last_pen = Some(as_made);
                }
                if device.handle_report(&report) {
                    sent.fetch_add(1, Ordering::Relaxed);
                }
            }
            match ticker.as_mut() {
                Some(ticker) => tokio::select! {
                    _ = tokio::time::timeout(PUMP_IDLE, ready) => {}
                    _ = ticker.tick() => bridge.tick(),
                },
                None => {
                    let _ = tokio::time::timeout(PUMP_IDLE, ready).await;
                }
            }
        }
    });
}

/// An activated IOHIDUserDevice, its queue, and what releasing it waits for.
struct UserDevice {
    device: IOHIDUserDeviceRef,
    queue: *mut c_void,
    cancelled: Mutex<Option<mpsc::Receiver<()>>>,
}

// SAFETY: IOHIDUserDevice is a CF object whose report calls may come from any thread; its
// callbacks run on `queue`, a serial dispatch queue.
unsafe impl Send for UserDevice {}
unsafe impl Sync for UserDevice {}

impl UserDevice {
    fn create(properties: &Owned, bridge: Arc<HidBridge>, id: &str) -> Result<UserDevice> {
        let label = CString::new(format!("agent-hardware hid {id}"))
            .map_err(|_| Error::invalid("a device id with a NUL"))?;
        // SAFETY: a +1 device or NULL; the blocks are copied by IOKit when registered (they
        // are RcBlocks, heap blocks), and the device is cancelled and released in `Drop`.
        unsafe {
            let device = IOHIDUserDeviceCreateWithProperties(
                std::ptr::null(),
                properties.as_ptr(),
                CREATE_ON_ACTIVATE,
            );
            if device.is_null() {
                return Err(unavailable());
            }
            let queue = dispatch_queue_create(label.as_ptr(), std::ptr::null());
            let set = {
                let bridge = Arc::clone(&bridge);
                RcBlock::new(
                    move |kind: u32, id: u32, report: *const u8, len: isize| -> IOReturn {
                        let Some(kind) = report_type(kind) else {
                            return kIOReturnUnsupported;
                        };
                        let bytes = if report.is_null() || len <= 0 {
                            &[][..]
                        } else {
                            std::slice::from_raw_parts(report, len as usize)
                        };
                        if bridge.set_report(kind, id as u8, &with_id(id as u8, bytes)) {
                            kIOReturnSuccess
                        } else {
                            kIOReturnError
                        }
                    },
                )
            };
            let get = RcBlock::new(
                move |kind: u32, id: u32, report: *mut u8, len: *mut isize| -> IOReturn {
                    let Some(kind) = report_type(kind) else {
                        return kIOReturnUnsupported;
                    };
                    if report.is_null() || len.is_null() || *len <= 0 {
                        return kIOReturnError;
                    }
                    match bridge.get_report(kind, id as u8, *len as usize) {
                        Some(data) => {
                            std::ptr::copy_nonoverlapping(data.as_ptr(), report, data.len());
                            *len = data.len() as isize;
                            kIOReturnSuccess
                        }
                        None => kIOReturnUnsupported,
                    }
                },
            );
            let (done, cancelled) = mpsc::channel();
            let done = Mutex::new(Some(done));
            let on_cancel = RcBlock::new(move || {
                if let Some(done) = done.lock().unwrap_or_else(|e| e.into_inner()).take() {
                    let _ = done.send(());
                }
            });
            IOHIDUserDeviceRegisterSetReportBlock(device, &set);
            IOHIDUserDeviceRegisterGetReportBlock(device, &get);
            IOHIDUserDeviceSetCancelHandler(device, &on_cancel);
            IOHIDUserDeviceSetDispatchQueue(device, queue);
            IOHIDUserDeviceActivate(device);
            Ok(UserDevice {
                device,
                queue,
                cancelled: Mutex::new(Some(cancelled)),
            })
        }
    }

    fn handle_report(&self, report: &[u8]) -> bool {
        // SAFETY: a live device and a report of the length given.
        unsafe {
            IOHIDUserDeviceHandleReportWithTimeStamp(
                self.device,
                mach_absolute_time(),
                report.as_ptr(),
                report.len() as isize,
            ) == kIOReturnSuccess
        }
    }
}

impl Drop for UserDevice {
    fn drop(&mut self) {
        // SAFETY: an activated device is cancelled once, and released only after its cancel
        // handler ran (IOHIDUserDevice.h), or, if that never comes, leaked rather than freed
        // under IOKit; the queue is released after the device stops using it.
        unsafe {
            IOHIDUserDeviceCancel(self.device);
            let cancelled = self
                .cancelled
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            if cancelled.is_some_and(|c| c.recv_timeout(CANCEL_WAIT).is_ok()) {
                drop(Owned::from_create(self.device.cast_const()));
                dispatch_release(self.queue);
            }
        }
    }
}

/// IOKit's report type (IOHIDKeys.h: kIOHIDReportTypeInput 0, Output 1, Feature 2) as HID's.
fn report_type(kind: u32) -> Option<ReportType> {
    match kind {
        0 => Some(ReportType::Input),
        1 => Some(ReportType::Output),
        2 => Some(ReportType::Feature),
        _ => None,
    }
}

/// A report led by its ID where it has one, as USB carries it: IOKit may pass a numbered
/// report with or without its ID byte, and the device reads the ID from the first byte.
fn with_id(id: u8, report: &[u8]) -> Vec<u8> {
    if id == 0 || report.first() == Some(&id) {
        report.to_vec()
    } else {
        let mut r = Vec::with_capacity(report.len() + 1);
        r.push(id);
        r.extend_from_slice(report);
        r
    }
}

struct IoHidDevice(HidSide);

impl Device for IoHidDevice {
    fn send(&self, event: &InputEvent, state: &State) -> Result<()> {
        self.0.function.send(event, state)
    }

    fn details(&self) -> Value {
        let mut d = self.0.function.details();
        d["transport"] = json!("IOHIDUserDevice");
        d
    }

    fn observed(&self) -> Value {
        let mut o = self.0.function.observed();
        if let Value::Object(map) = &mut o {
            map.insert("reports_sent".into(), json!(self.0.sent()));
        }
        o
    }

    fn security_key(&self) -> Option<&dyn SecurityKey> {
        self.0.function.security_key()
    }

    fn report(&self, state: &State) -> Result<()> {
        self.0.function.report(state)
    }

    fn unplug(&self) -> Result<()> {
        self.0.unplug();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbered_reports_are_led_by_their_id() {
        assert_eq!(with_id(0, &[1, 2]), [1, 2]);
        assert_eq!(with_id(3, &[3, 9]), [3, 9]);
        assert_eq!(with_id(3, &[9]), [3, 9]);
    }

    #[test]
    fn unsigned_builds_say_why_they_cannot() {
        // Test binaries are not entitled: the backend says so, and IOKit's refusal to make
        // the device comes back as that reason rather than a crash.
        let status = IoHidBackend.status();
        assert!(!status.available);
        assert!(status.reason.unwrap().contains(ENTITLEMENT));

        let identity = agent_hardware_usb::descriptors::Identity {
            vendor_id: 0x1209,
            product_id: 0x0001,
            bcd_device: 0x0100,
            manufacturer: "agent-hardware".into(),
            product: "Keyboard".into(),
            serial: "AH-test".into(),
        };
        let keyboard =
            agent_hardware_usb::HidDevice::new(DeviceKind::Keyboard, identity, None).unwrap();
        let bridge = Arc::new(HidBridge::new(keyboard).unwrap());
        let properties =
            Owned::dictionary(&[("ReportDescriptor", &Owned::data(bridge.report_descriptor()))]);
        let refused = UserDevice::create(&properties, bridge, "kbd1")
            .err()
            .expect("an unsigned process gets no HID device");
        assert_eq!(refused.code, ErrorCode::BackendUnavailable);
    }
}
