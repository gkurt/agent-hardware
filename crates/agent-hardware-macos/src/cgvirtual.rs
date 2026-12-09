//! Displays made with CoreGraphics' `CGVirtualDisplay` (`--via cgvirtual`): a monitor the
//! WindowServer extends the desktop onto, listed in System Settings with the name, vendor,
//! product and serial number given, and offering the modes the GUD display offers (the native
//! one first, then standard smaller sizes). The classes are private API (the ones screen
//! sharing and Sidecar use), so they are found at run time by name, and each selector checked
//! before it is sent: a macOS that drops them makes the backend unavailable rather than crash.
//! No entitlement or administrator is needed. Releasing the object disconnects the display, so
//! a display goes with the daemon, however it ends.
//!
//! A new display is set apart from the others, never mirrored onto one, and placed right of
//! the desktop without taking the menu bar, so the user's own screens stay as they were: macOS
//! may mirror a new display, or give it the origin, which moves the menu bar onto it. Each
//! change is made for this login session only.
//!
//! The picture is what the WindowServer composed for the display, read with
//! `CGDisplayCreateImage`, which needs this process's (its terminal's) permission to record
//! the screen. macOS tells a display's client nothing of updates, so `updates` counts the
//! pictures that differed from the one before, as seen each time one is taken.

use crate::cg::{self, DisplayId};
use agent_hardware_core::{
    Backend, BackendStatus, Device, DeviceKind, DisplayMode, Error, ErrorCode, InputEvent, Monitor, Picture, PlugSpec, Result, State, Via,
};
use objc2::encode::{Encode, Encoding};
use objc2::rc::{autoreleasepool, Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject, Sel};
use objc2::{class, msg_send};
use serde_json::{json, Value};
use std::ffi::{c_void, CStr, CString};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long macOS may take to settle a new display's arrangement.
const SETTLE_ATTEMPTS: u32 = 20;
const SETTLE_INTERVAL: Duration = Duration::from_millis(100);

/// `CGSize`, with the Objective-C encoding `setSizeInMillimeters:` is sent with.
#[repr(C)]
#[derive(Clone, Copy)]
struct Size {
    width: f64,
    height: f64,
}

// SAFETY: CGSize is two CGFloats, which are f64 on every 64-bit Apple platform.
unsafe impl Encode for Size {
    const ENCODING: Encoding = Encoding::Struct("CGSize", &[f64::ENCODING, f64::ENCODING]);
}

#[link(name = "System", kind = "dylib")]
extern "C" {
    fn dispatch_queue_create(label: *const libc::c_char, attr: *const c_void) -> *mut c_void;
    fn dispatch_release(object: *mut c_void);
}

struct Classes {
    descriptor: &'static AnyClass,
    display: &'static AnyClass,
    settings: &'static AnyClass,
    mode: &'static AnyClass,
}

fn classes() -> Option<Classes> {
    Some(Classes {
        descriptor: AnyClass::get(c"CGVirtualDisplayDescriptor")?,
        display: AnyClass::get(c"CGVirtualDisplay")?,
        settings: AnyClass::get(c"CGVirtualDisplaySettings")?,
        mode: AnyClass::get(c"CGVirtualDisplayMode")?,
    })
}

fn responds(class: &AnyClass, selectors: &[&CStr]) -> bool {
    selectors.iter().all(|s| class.instance_method(Sel::register(s)).is_some())
}

/// Whether this macOS has the classes and every selector `plug` sends; why not, if not.
fn missing() -> Option<String> {
    let Some(c) = classes() else {
        return Some("this macOS has no CGVirtualDisplay classes".into());
    };
    let ok = responds(
        c.descriptor,
        &[
            c"setQueue:",
            c"setName:",
            c"setMaxPixelsWide:",
            c"setMaxPixelsHigh:",
            c"setSizeInMillimeters:",
            c"setSerialNum:",
            c"setProductID:",
            c"setVendorID:",
        ],
    ) && responds(c.display, &[c"initWithDescriptor:", c"applySettings:", c"displayID"])
        && responds(c.settings, &[c"setModes:", c"setHiDPI:"])
        && responds(c.mode, &[c"initWithWidth:height:refreshRate:"]);
    (!ok).then(|| "this macOS's CGVirtualDisplay classes lack a method agent-hardware sends".into())
}

pub struct CgVirtualBackend;

impl Backend for CgVirtualBackend {
    fn via(&self) -> Via {
        Via::CgVirtual
    }

    fn kinds(&self) -> &'static [DeviceKind] {
        &[DeviceKind::Display]
    }

    fn status(&self) -> BackendStatus {
        let missing = missing();
        BackendStatus { via: Via::CgVirtual, available: missing.is_none(), kinds: self.kinds().to_vec(), reason: missing, fix: None }
    }

    fn caveat(&self, _kind: DeviceKind) -> Option<String> {
        (!cg::may_capture()).then(|| {
            "this process may not record the screen, so screenshot and record see nothing: allow the terminal that runs agent-hardware in \
             System Settings > Privacy & Security > Screen & System Audio Recording"
                .into()
        })
    }

    fn plug(&self, spec: &PlugSpec) -> Result<Box<dyn Device>> {
        if spec.kind != DeviceKind::Display {
            return Err(Error::new(ErrorCode::Unsupported, format!("a virtual display cannot be a {}", spec.kind.name())));
        }
        if let Some(why) = missing() {
            return Err(Error::new(ErrorCode::BackendUnavailable, why));
        }
        let main_before = cg::main_display();
        let display = autoreleasepool(|_| create(spec)).ok_or_else(|| {
            Error::new(ErrorCode::BackendUnavailable, "the WindowServer refused the virtual display")
                .with_details(json!({ "mode": spec.display.name() }))
        })?;
        let id = display.id;
        let device = VirtualDisplay { display: Mutex::new(Some(display)), id, native: spec.display, seen: Mutex::new(Seen::default()) };
        let placed = settle(id, main_before);
        Ok(Box::new(VirtualDisplayDevice { device, placed }))
    }
}

/// A retained `CGVirtualDisplay`; releasing it disconnects the display. Its dispatch queue
/// is released after it, so the queue outlives anything the display still sends to it.
struct Held {
    object: Option<Retained<AnyObject>>,
    queue: *mut c_void,
    id: DisplayId,
}

// SAFETY: the object is only ever released, from whichever thread unplugs, which
// CGVirtualDisplay allows: it hands its work to the dispatch queue it was given.
unsafe impl Send for Held {}

impl Drop for Held {
    fn drop(&mut self) {
        autoreleasepool(|_| drop(self.object.take()));
        // SAFETY: the queue's reference this struct took at create.
        unsafe { dispatch_release(self.queue) };
    }
}

/// FNV-1a over the serial: a stable 32-bit serial number for the display's EDID, which macOS
/// keys the arrangement it remembers on.
fn serial_number(serial: &str) -> u32 {
    serial.bytes().fold(0x811c_9dc5u32, |h, b| (h ^ b as u32).wrapping_mul(0x0100_0193))
}

/// The modes offered: the GUD display's list (the native mode first, then standard smaller
/// sizes at up to 60 Hz).
fn modes(native: DisplayMode) -> Vec<(u32, u32, f64)> {
    agent_hardware_usb::gud::modes(native)
        .iter()
        .map(|t| {
            let (w, h) = (t.hdisplay as u32, t.vdisplay as u32);
            let refresh = if (w, h) == (native.width, native.height) { native.refresh } else { native.refresh.min(60) };
            (w, h, refresh as f64)
        })
        .collect()
}

fn create(spec: &PlugSpec) -> Option<Held> {
    let c = classes()?;
    let native = spec.display;
    let name = CString::new(spec.name.replace('\0', "")).ok()?;
    let label = CString::new(format!("agent-hardware display {}", spec.id)).ok()?;
    // At 96 dpi, as the GUD display's EDID says, so macOS chooses no scaling.
    let mm = |px: u32| (px as f64 * 25.4 / 96.0).round();
    // SAFETY: every selector was checked by `missing`, and is sent with the signature of the
    // CGVirtualDisplay interface: the descriptor's setters take a dispatch_queue_t, an
    // NSString, uint32_t, uint32_t, CGSize and three uint32_t; a mode is made from two
    // uint32_t and a double; `applySettings:` returns BOOL and `displayID` a uint32_t. The
    // display copies what it needs from the descriptor and settings.
    unsafe {
        let queue = dispatch_queue_create(label.as_ptr(), std::ptr::null());
        if queue.is_null() {
            return None;
        }
        // From here the queue is released with `Held`, or below if no display comes of it.
        let ns_name: Retained<AnyObject> = msg_send![class!(NSString), stringWithUTF8String: name.as_ptr()];
        let descriptor: Retained<AnyObject> = msg_send![c.descriptor, new];
        let _: () = msg_send![&*descriptor, setQueue: queue.cast::<AnyObject>()];
        let _: () = msg_send![&*descriptor, setName: &*ns_name];
        let _: () = msg_send![&*descriptor, setMaxPixelsWide: native.width];
        let _: () = msg_send![&*descriptor, setMaxPixelsHigh: native.height];
        let _: () = msg_send![&*descriptor, setSizeInMillimeters: Size { width: mm(native.width), height: mm(native.height) }];
        let _: () = msg_send![&*descriptor, setSerialNum: serial_number(&spec.serial)];
        let _: () = msg_send![&*descriptor, setProductID: spec.product_id as u32];
        let _: () = msg_send![&*descriptor, setVendorID: spec.vendor_id as u32];

        let modes: Vec<Retained<AnyObject>> = modes(native)
            .into_iter()
            .map(|(w, h, hz)| {
                let alloc: Allocated<AnyObject> = msg_send![c.mode, alloc];
                let mode: Retained<AnyObject> = msg_send![alloc, initWithWidth: w, height: h, refreshRate: hz];
                mode
            })
            .collect();
        let raw: Vec<*const AnyObject> = modes.iter().map(Retained::as_ptr).collect();
        let array: Retained<AnyObject> = msg_send![class!(NSArray), arrayWithObjects: raw.as_ptr(), count: raw.len()];
        let settings: Retained<AnyObject> = msg_send![c.settings, new];
        let _: () = msg_send![&*settings, setModes: &*array];
        // No HiDPI: the native mode is one pixel a point, as a 96 dpi monitor is.
        let _: () = msg_send![&*settings, setHiDPI: 0u32];

        let alloc: Allocated<AnyObject> = msg_send![c.display, alloc];
        let display: Option<Retained<AnyObject>> = msg_send![alloc, initWithDescriptor: &*descriptor];
        let Some(display) = display else {
            dispatch_release(queue);
            return None;
        };
        let applied: bool = msg_send![&*display, applySettings: &*settings];
        let id: u32 = msg_send![&*display, displayID];
        let held = Held { object: Some(display), queue, id };
        (applied && id != 0).then_some(held)
    }
}

/// Where a display goes: right of the others' far edge, top-aligned with the highest.
/// `None` with no other display.
fn beside(others: &[(DisplayId, [f64; 4])]) -> Option<(i32, i32)> {
    let right = others.iter().map(|(_, r)| (r[0] + r[2]).round() as i32).max()?;
    let top = others.iter().map(|(_, r)| r[1].round() as i32).min().unwrap_or(0);
    Some((right, top))
}

/// Every display's new origin when ours took the origin (and so the menu bar): `anchor` back
/// on 0,0, the user's displays translated with it, so none of them moves relative to another,
/// and ours after them. Empty when `anchor` is not among `others`.
fn reanchored(ours: DisplayId, others: &[(DisplayId, [f64; 4])], anchor: DisplayId) -> Vec<(DisplayId, (i32, i32))> {
    let Some((_, a)) = others.iter().find(|(id, _)| *id == anchor) else {
        return Vec::new();
    };
    let Some((right, top)) = beside(others) else {
        return Vec::new();
    };
    let (dx, dy) = (-a[0].round() as i32, -a[1].round() as i32);
    let mut moves: Vec<_> = others.iter().map(|(id, r)| (*id, (r[0].round() as i32 + dx, r[1].round() as i32 + dy))).collect();
    moves.push((ours, (right + dx, top + dy)));
    moves
}

/// Set the new display apart and in its place; returns whether it got there. macOS settles a
/// new display's arrangement after the display appears, so this looks again until it holds.
fn settle(id: DisplayId, main_before: DisplayId) -> bool {
    for attempt in 0..SETTLE_ATTEMPTS {
        if attempt > 0 {
            std::thread::sleep(SETTLE_INTERVAL);
        }
        if !cg::is_online(id) {
            continue;
        }
        if cg::unmirror(id).is_err() || cg::mirrors(id).is_some() {
            continue;
        }
        let others: Vec<_> =
            cg::online().into_iter().filter(|o| *o != id && cg::mirrors(*o).is_none()).map(|o| (o, cg::bounds(o))).collect();
        let Some((x, y)) = beside(&others) else {
            return true;
        };
        let at = cg::bounds(id);
        if !cg::is_main(id) && at[0].round() as i32 == x && at[1].round() as i32 == y {
            return true;
        }
        let moves = if cg::is_main(id) {
            let anchor = if others.iter().any(|(o, _)| *o == main_before) { main_before } else { others[0].0 };
            reanchored(id, &others, anchor)
        } else {
            vec![(id, (x, y))]
        };
        let _ = cg::place(&moves);
    }
    false
}

/// What the pictures taken so far showed, to count updates.
#[derive(Default)]
struct Seen {
    last: Option<(u32, u32, Vec<u8>)>,
    updates: u64,
    changed_at: Option<Instant>,
    rect: Option<[u32; 4]>,
}

/// The part of two same-sized pictures that differs: x, y, width, height.
fn changed_rect(a: &[u8], b: &[u8], width: u32, height: u32) -> Option<[u32; 4]> {
    let row = width as usize * 3;
    let rows: Vec<usize> = (0..height as usize).filter(|y| a[y * row..(y + 1) * row] != b[y * row..(y + 1) * row]).collect();
    let (top, bottom) = (*rows.first()?, *rows.last()?);
    let (mut left, mut right) = (width as usize, 0usize);
    for y in top..=bottom {
        let (ra, rb) = (&a[y * row..(y + 1) * row], &b[y * row..(y + 1) * row]);
        if let Some(l) = (0..width as usize).find(|x| ra[x * 3..x * 3 + 3] != rb[x * 3..x * 3 + 3]) {
            left = left.min(l);
            let r = (0..width as usize).rev().find(|x| ra[x * 3..x * 3 + 3] != rb[x * 3..x * 3 + 3]).unwrap_or(l);
            right = right.max(r);
        }
    }
    Some([left as u32, top as u32, (right - left + 1) as u32, (bottom - top + 1) as u32])
}

struct VirtualDisplay {
    display: Mutex<Option<Held>>,
    id: DisplayId,
    native: DisplayMode,
    seen: Mutex<Seen>,
}

impl Monitor for VirtualDisplay {
    fn picture(&self) -> Option<Picture> {
        let on = cg::is_on(self.id);
        let (width, height, rgb) = cg::picture(self.id)?;
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        let changed = match &seen.last {
            Some((w, h, before)) if (*w, *h) == (width, height) => changed_rect(before, &rgb, width, height),
            _ => Some([0, 0, width, height]),
        };
        if let Some(rect) = changed {
            seen.updates += 1;
            seen.changed_at = Some(Instant::now());
            seen.rect = Some(rect);
            seen.last = Some((width, height, rgb.clone()));
        }
        Some(Picture {
            width,
            height,
            rgb,
            updates: seen.updates,
            since_update: seen.changed_at.map(|t| t.elapsed()),
            last_rect: seen.rect,
            on,
        })
    }
}

struct VirtualDisplayDevice {
    device: VirtualDisplay,
    /// Whether the display reached its place beside the others at plug time.
    placed: bool,
}

impl Device for VirtualDisplayDevice {
    fn send(&self, _event: &InputEvent, _state: &State) -> Result<()> {
        Err(Error::new(ErrorCode::WrongKind, "a display takes no input events; use screenshot or record"))
    }

    fn details(&self) -> Value {
        json!({ "display_id": self.device.id, "bounds": cg::is_online(self.device.id).then(|| cg::bounds(self.device.id)) })
    }

    fn observed(&self) -> Value {
        let id = self.device.id;
        let online = cg::is_online(id);
        let mode = online.then(|| cg::mode(id)).flatten();
        let seen = self.device.seen.lock().unwrap_or_else(|e| e.into_inner());
        json!({
            "native": self.device.native.name(),
            "online": online,
            "mode": mode.map(|m| format!("{}x{}@{}", m.pixel_width, m.pixel_height, m.refresh.round())),
            "points": mode.map(|m| format!("{}x{}", m.width, m.height)),
            "on": online && cg::is_on(id),
            "main": online && cg::is_main(id),
            "mirrors": cg::mirrors(id),
            "bounds": online.then(|| cg::bounds(id)),
            "placed": self.placed,
            "updates": seen.updates,
            "ms_since_update": seen.changed_at.map(|t| t.elapsed().as_millis() as u64),
            "last_update_rect": seen.rect,
        })
    }

    fn monitor(&self) -> Option<&dyn Monitor> {
        Some(&self.device)
    }

    fn unplug(&self) -> Result<()> {
        // Dropping it releases the display, which disconnects it.
        drop(self.device.display.lock().unwrap_or_else(|e| e.into_inner()).take());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn desk() -> Vec<(DisplayId, [f64; 4])> {
        vec![(1, [0.0, 0.0, 1512.0, 982.0]), (2, [1512.0, 0.0, 1920.0, 1080.0])]
    }

    #[test]
    fn a_new_display_goes_right_of_the_others() {
        assert_eq!(beside(&desk()), Some((3432, 0)));
        assert_eq!(beside(&[(1, [0.0, 200.0, 1512.0, 982.0]), (2, [1512.0, -100.0, 1920.0, 1080.0])]), Some((3432, -100)));
        assert_eq!(beside(&[]), None);
    }

    #[test]
    fn taking_the_origin_back_moves_only_ours() {
        let others = vec![(1, [-1512.0, 0.0, 1512.0, 982.0]), (2, [-3432.0, 0.0, 1920.0, 1080.0])];
        assert_eq!(reanchored(9, &others, 1), vec![(1, (0, 0)), (2, (-1920, 0)), (9, (1512, 0))]);
        assert!(reanchored(9, &desk(), 7).is_empty());
    }

    #[test]
    fn modes_and_serials() {
        let m = modes(DisplayMode { width: 1920, height: 1080, refresh: 75 });
        assert_eq!(m[0], (1920, 1080, 75.0));
        assert!(m[1..].iter().all(|(w, h, hz)| *w <= 1920 && *h <= 1080 && *hz == 60.0), "{m:?}");
        assert_ne!(serial_number("AH-a-disp1"), serial_number("AH-a-disp2"));
    }

    #[test]
    fn the_changed_part_of_a_picture() {
        let (w, h) = (4u32, 3u32);
        let a = vec![0u8; (w * h * 3) as usize];
        let mut b = a.clone();
        assert_eq!(changed_rect(&a, &b, w, h), None);
        b[(w as usize + 1) * 3] = 9; // (1, 1)
        b[(2 * w as usize + 2) * 3 + 2] = 9; // (2, 2)
        assert_eq!(changed_rect(&a, &b, w, h), Some([1, 1, 2, 2]));
    }
}
