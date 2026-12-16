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
//! change is made for this login session only, by a helper process (see
//! `cg::configure_out_of_process`).
//!
//! The picture is what the WindowServer composed for the display, read with
//! `CGDisplayCreateImage`, which needs this process's (its terminal's) permission to record
//! the screen. macOS tells a display's client nothing of updates, so `updates` counts the
//! pictures that differed from the one before, as seen each time one is taken.

use crate::cg::{self, DisplayId};
use agent_hardware_core::{
    Backend, BackendStatus, Device, DeviceKind, DisplayMode, Error, ErrorCode, InputEvent, Monitor,
    Picture, PlugSpec, Result, State, Via,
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
    selectors
        .iter()
        .all(|s| class.instance_method(Sel::register(s)).is_some())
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
    ) && responds(
        c.display,
        &[c"initWithDescriptor:", c"applySettings:", c"displayID"],
    ) && responds(c.settings, &[c"setModes:", c"setHiDPI:"])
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
        BackendStatus {
            via: Via::CgVirtual,
            available: missing.is_none(),
            kinds: self.kinds().to_vec(),
            reason: missing,
            fix: None,
        }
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
            return Err(Error::new(
                ErrorCode::Unsupported,
                format!("a virtual display cannot be a {}", spec.kind.name()),
            ));
        }
        if let Some(why) = missing() {
            return Err(Error::new(ErrorCode::BackendUnavailable, why));
        }
        let before: Vec<_> = cg::online()
            .into_iter()
            .filter(|o| cg::mirrors(*o).is_none())
            .map(|o| (o, cg::bounds(o)))
            .collect();
        let modes_before: Vec<_> = before
            .iter()
            .filter_map(|(o, _)| cg::mode(*o).map(|m| (*o, m)))
            .collect();
        // On the main thread, as every WindowServer call that changes the displays is made.
        let display =
            crate::sys::on_main(|| autoreleasepool(|_| create(spec))).ok_or_else(|| {
                Error::new(
                    ErrorCode::BackendUnavailable,
                    "the WindowServer refused the virtual display",
                )
                .with_details(json!({ "mode": spec.display.name() }))
            })?;
        let id = display.id;
        let device = VirtualDisplay {
            display: Mutex::new(Some(display)),
            id,
            native: spec.display,
            seen: Mutex::new(Seen::default()),
        };
        let placed = settle(id, spec.display, &before, &modes_before);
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
        let object = self.object.take();
        crate::sys::on_main(move || autoreleasepool(|_| drop(object)));
        // SAFETY: the queue's reference this struct took at create.
        unsafe { dispatch_release(self.queue) };
    }
}

/// FNV-1a over the serial: a stable 32-bit serial number for the display's EDID, which macOS
/// keys the arrangement it remembers on.
fn serial_number(serial: &str) -> u32 {
    serial.bytes().fold(0x811c_9dc5u32, |h, b| {
        (h ^ b as u32).wrapping_mul(0x0100_0193)
    })
}

/// The modes offered: the GUD display's list (the native mode first, then standard smaller
/// sizes at up to 60 Hz).
fn modes(native: DisplayMode) -> Vec<(u32, u32, f64)> {
    agent_hardware_usb::gud::modes(native)
        .iter()
        .map(|t| {
            let (w, h) = (t.hdisplay as u32, t.vdisplay as u32);
            let refresh = if (w, h) == (native.width, native.height) {
                native.refresh
            } else {
                native.refresh.min(60)
            };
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
        let ns_name: Retained<AnyObject> =
            msg_send![class!(NSString), stringWithUTF8String: name.as_ptr()];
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
                let mode: Retained<AnyObject> =
                    msg_send![alloc, initWithWidth: w, height: h, refreshRate: hz];
                mode
            })
            .collect();
        let raw: Vec<*const AnyObject> = modes.iter().map(Retained::as_ptr).collect();
        let array: Retained<AnyObject> =
            msg_send![class!(NSArray), arrayWithObjects: raw.as_ptr(), count: raw.len()];
        let settings: Retained<AnyObject> = msg_send![c.settings, new];
        let _: () = msg_send![&*settings, setModes: &*array];
        // HiDPI on: macOS adds 2x modes ("looks like" half the size: 960x540 points at
        // 1920x1080 pixels), which `--scale 2` chooses. The display still comes up at one
        // pixel a point, as a 96 dpi monitor does: `settle` sets its native mode.
        let _: () = msg_send![&*settings, setHiDPI: 1u32];

        let alloc: Allocated<AnyObject> = msg_send![c.display, alloc];
        let display: Option<Retained<AnyObject>> =
            msg_send![alloc, initWithDescriptor: &*descriptor];
        let Some(display) = display else {
            dispatch_release(queue);
            return None;
        };
        let applied: bool = msg_send![&*display, applySettings: &*settings];
        let id: u32 = msg_send![&*display, displayID];
        let held = Held {
            object: Some(display),
            queue,
            id,
        };
        (applied && id != 0).then_some(held)
    }
}

/// Where a display goes: right of the others' far edge, top-aligned with the highest.
/// `None` with no other display.
fn beside(others: &[(DisplayId, [f64; 4])]) -> Option<(i32, i32)> {
    let right = others
        .iter()
        .map(|(_, r)| (r[0] + r[2]).round() as i32)
        .max()?;
    let top = others
        .iter()
        .map(|(_, r)| r[1].round() as i32)
        .min()
        .unwrap_or(0);
    Some((right, top))
}

/// Every move that puts the displays back where `before` had them (those still there) and
/// ours right of them. Empty when nothing needs to move.
fn moves_back(
    ours: DisplayId,
    now: &[(DisplayId, [f64; 4])],
    before: &[(DisplayId, [f64; 4])],
) -> Vec<(DisplayId, (i32, i32))> {
    let at = |r: &[f64; 4]| (r[0].round() as i32, r[1].round() as i32);
    let kept: Vec<(DisplayId, [f64; 4])> = before
        .iter()
        .filter(|(id, _)| now.iter().any(|(n, _)| n == id))
        .copied()
        .collect();
    let mut wanted: Vec<(DisplayId, (i32, i32))> =
        kept.iter().map(|(id, r)| (*id, at(r))).collect();
    if let Some(spot) = beside(&kept) {
        wanted.push((ours, spot));
    }
    let moved = wanted.iter().any(|(id, o)| {
        now.iter()
            .find(|(n, _)| n == id)
            .is_none_or(|(_, r)| at(r) != *o)
    });
    if moved {
        wanted
    } else {
        Vec::new()
    }
}

/// Set the new display apart, in its native mode, and in its place, with every other display
/// where `before` had it; returns whether that held. A new display changes the set of
/// displays, and macOS gives a set the arrangement it remembers for it: it may mirror one of
/// the user's displays onto the new one, move the menu bar to it, put other displays of ours
/// back where an earlier session had them, and drive it and the others in modes set then (a
/// display of ours at `--scale 2` went back to 1x when a second one came). macOS settles all
/// that after the display appears, so this looks again until it holds.
fn settle(
    id: DisplayId,
    native: DisplayMode,
    before: &[(DisplayId, [f64; 4])],
    modes_before: &[(DisplayId, cg::Mode)],
) -> bool {
    for attempt in 0..SETTLE_ATTEMPTS {
        if attempt > 0 {
            std::thread::sleep(SETTLE_INTERVAL);
        }
        if !cg::is_online(id) {
            continue;
        }
        // Both ways: macOS may mirror the new display onto one of the user's, or one of
        // theirs (the built-in one, at the new display's mode) onto the new one.
        if cg::unmirror(id).is_err()
            || cg::mirrors(id).is_some()
            || cg::online().into_iter().any(|o| cg::mirrors(o) == Some(id))
        {
            continue;
        }
        let now: Vec<_> = cg::online()
            .into_iter()
            .filter(|o| cg::mirrors(*o).is_none())
            .map(|o| (o, cg::bounds(o)))
            .collect();
        let is_native = |m: &cg::Mode| {
            m.pixel_width == native.width as usize
                && m.pixel_height == native.height as usize
                && m.width == m.pixel_width
                && (m.refresh - native.refresh as f64).abs() < 1.0
        };
        let mut modes: Vec<(DisplayId, cg::Mode)> = match cg::mode(id) {
            Some(m) if is_native(&m) => Vec::new(),
            _ => cg::modes(id)
                .into_iter()
                .find(is_native)
                .map(|m| (id, m))
                .into_iter()
                .collect(),
        };
        // The others back in their modes, and so in the sizes `before` measured.
        modes.extend(
            modes_before
                .iter()
                .filter(|(o, m)| cg::is_online(*o) && !cg::mode(*o).is_some_and(|now| now.same(m)))
                .copied(),
        );
        let moves = moves_back(id, &now, before);
        if moves.is_empty() && modes.is_empty() && !cg::is_main(id) {
            return true;
        }
        let _ = cg::arrange(&moves, &modes);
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
    let rows: Vec<usize> = (0..height as usize)
        .filter(|y| a[y * row..(y + 1) * row] != b[y * row..(y + 1) * row])
        .collect();
    let (top, bottom) = (*rows.first()?, *rows.last()?);
    let (mut left, mut right) = (width as usize, 0usize);
    for y in top..=bottom {
        let (ra, rb) = (&a[y * row..(y + 1) * row], &b[y * row..(y + 1) * row]);
        if let Some(l) = (0..width as usize).find(|x| ra[x * 3..x * 3 + 3] != rb[x * 3..x * 3 + 3])
        {
            left = left.min(l);
            let r = (0..width as usize)
                .rev()
                .find(|x| ra[x * 3..x * 3 + 3] != rb[x * 3..x * 3 + 3])
                .unwrap_or(l);
            right = right.max(r);
        }
    }
    Some([
        left as u32,
        top as u32,
        (right - left + 1) as u32,
        (bottom - top + 1) as u32,
    ])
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
            Some((w, h, before)) if (*w, *h) == (width, height) => {
                changed_rect(before, &rgb, width, height)
            }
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
        Err(Error::new(
            ErrorCode::WrongKind,
            "a display takes no input events; use screenshot or record",
        ))
    }

    fn details(&self) -> Value {
        let modes: Vec<String> = cg::modes(self.device.id)
            .into_iter()
            .map(|m| {
                let base = format!("{}x{}@{}", m.pixel_width, m.pixel_height, m.refresh.round());
                if m.pixel_width == m.width {
                    base
                } else {
                    format!("{base} scale {}", m.pixel_width / m.width.max(1))
                }
            })
            .collect();
        json!({ "display_id": self.device.id, "bounds": cg::is_online(self.device.id).then(|| cg::bounds(self.device.id)), "modes": modes })
    }

    fn display_id(&self) -> Option<String> {
        Some(self.device.id.to_string())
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
            // Pixels a point: 2 in a HiDPI mode (`--scale 2`).
            "scale": mode.filter(|m| m.width > 0).map(|m| m.pixel_width as f64 / m.width as f64),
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
        drop(
            self.device
                .display
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take(),
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn desk() -> Vec<(DisplayId, [f64; 4])> {
        vec![
            (1, [0.0, 0.0, 1512.0, 982.0]),
            (2, [1512.0, 0.0, 1920.0, 1080.0]),
        ]
    }

    #[test]
    fn a_new_display_goes_right_of_the_others() {
        assert_eq!(beside(&desk()), Some((3432, 0)));
        assert_eq!(
            beside(&[
                (1, [0.0, 200.0, 1512.0, 982.0]),
                (2, [1512.0, -100.0, 1920.0, 1080.0])
            ]),
            Some((3432, -100))
        );
        assert_eq!(beside(&[]), None);
    }

    #[test]
    fn the_others_go_back_and_ours_beside_them() {
        let before = desk();
        // macOS moved display 2 and gave ours (9) the origin.
        let now = vec![
            (9, [0.0, 0.0, 1920.0, 1080.0]),
            (1, [1920.0, 0.0, 1512.0, 982.0]),
            (2, [3432.0, 0.0, 1920.0, 1080.0]),
        ];
        assert_eq!(
            moves_back(9, &now, &before),
            vec![(1, (0, 0)), (2, (1512, 0)), (9, (3432, 0))]
        );
        // All where they belong: nothing to do.
        let settled = vec![
            (1, [0.0, 0.0, 1512.0, 982.0]),
            (2, [1512.0, 0.0, 1920.0, 1080.0]),
            (9, [3432.0, 0.0, 1920.0, 1080.0]),
        ];
        assert!(moves_back(9, &settled, &before).is_empty());
    }

    #[test]
    fn modes_and_serials() {
        let m = modes(DisplayMode {
            width: 1920,
            height: 1080,
            refresh: 75,
        });
        assert_eq!(m[0], (1920, 1080, 75.0));
        assert!(
            m[1..]
                .iter()
                .all(|(w, h, hz)| *w <= 1920 && *h <= 1080 && *hz == 60.0),
            "{m:?}"
        );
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
