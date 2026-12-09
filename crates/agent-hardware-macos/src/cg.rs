//! The CoreGraphics display calls the display backend makes, declared by hand: the display
//! list and each display's bounds and mode, display configuration transactions, and a
//! display's picture.

#![allow(non_upper_case_globals)]

use std::ffi::c_void;

pub type DisplayId = u32;
type CGError = i32;
type CGDisplayConfigRef = *mut c_void;
type CGDisplayModeRef = *const c_void;
type CGImageRef = *const c_void;
type CGContextRef = *mut c_void;
type CGColorSpaceRef = *const c_void;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CGPoint {
    pub x: f64,
    pub y: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CGSize {
    pub width: f64,
    pub height: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CGRect {
    pub origin: CGPoint,
    pub size: CGSize,
}

/// `kCGConfigureForSession`: the change lasts until this login session ends, and is not
/// written to the user's display preferences.
const kCGConfigureForSession: u32 = 1;
/// `kCGNullDirectDisplay`: as a mirroring master, "mirror nothing".
const kCGNullDirectDisplay: DisplayId = 0;
/// `kCGImageAlphaNoneSkipLast`: RGBX, 8 bits a component.
const kCGImageAlphaNoneSkipLast: u32 = 5;

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGGetOnlineDisplayList(max: u32, displays: *mut DisplayId, count: *mut u32) -> CGError;
    fn CGMainDisplayID() -> DisplayId;
    fn CGDisplayBounds(display: DisplayId) -> CGRect;
    fn CGDisplayIsMain(display: DisplayId) -> u32;
    fn CGDisplayIsActive(display: DisplayId) -> u32;
    fn CGDisplayIsAsleep(display: DisplayId) -> u32;
    fn CGDisplayIsOnline(display: DisplayId) -> u32;
    fn CGDisplayMirrorsDisplay(display: DisplayId) -> DisplayId;
    fn CGDisplayIsInHWMirrorSet(display: DisplayId) -> u32;
    fn CGDisplayCopyDisplayMode(display: DisplayId) -> CGDisplayModeRef;
    fn CGDisplayModeGetWidth(mode: CGDisplayModeRef) -> usize;
    fn CGDisplayModeGetHeight(mode: CGDisplayModeRef) -> usize;
    fn CGDisplayModeGetPixelWidth(mode: CGDisplayModeRef) -> usize;
    fn CGDisplayModeGetPixelHeight(mode: CGDisplayModeRef) -> usize;
    fn CGDisplayModeGetRefreshRate(mode: CGDisplayModeRef) -> f64;
    fn CGDisplayModeRelease(mode: CGDisplayModeRef);
    fn CGBeginDisplayConfiguration(config: *mut CGDisplayConfigRef) -> CGError;
    fn CGConfigureDisplayOrigin(config: CGDisplayConfigRef, display: DisplayId, x: i32, y: i32) -> CGError;
    fn CGConfigureDisplayMirrorOfDisplay(config: CGDisplayConfigRef, display: DisplayId, master: DisplayId) -> CGError;
    fn CGCompleteDisplayConfiguration(config: CGDisplayConfigRef, option: u32) -> CGError;
    fn CGCancelDisplayConfiguration(config: CGDisplayConfigRef) -> CGError;
    fn CGPreflightScreenCaptureAccess() -> bool;
    fn CGImageGetWidth(image: CGImageRef) -> usize;
    fn CGImageGetHeight(image: CGImageRef) -> usize;
    fn CGImageRelease(image: CGImageRef);
    fn CGImageGetColorSpace(image: CGImageRef) -> CGColorSpaceRef;
    fn CGBitmapContextCreate(
        data: *mut c_void,
        width: usize,
        height: usize,
        bits: usize,
        row: usize,
        space: CGColorSpaceRef,
        info: u32,
    ) -> CGContextRef;
    fn CGContextDrawImage(ctx: CGContextRef, rect: CGRect, image: CGImageRef);
    fn CGContextRelease(ctx: CGContextRef);
}

/// Displays that are online: active, mirroring or asleep (`CGGetActiveDisplayList` leaves
/// out one that mirrors another).
pub fn online() -> Vec<DisplayId> {
    // SAFETY: the first call counts, the second fills a buffer of that many ids.
    unsafe {
        let mut count = 0u32;
        if CGGetOnlineDisplayList(0, std::ptr::null_mut(), &mut count) != 0 || count == 0 {
            return Vec::new();
        }
        let mut ids = vec![0; count as usize];
        if CGGetOnlineDisplayList(count, ids.as_mut_ptr(), &mut count) != 0 {
            return Vec::new();
        }
        ids.truncate(count as usize);
        ids
    }
}

/// `[x, y, width, height]` in the desktop's points.
pub fn bounds(id: DisplayId) -> [f64; 4] {
    // SAFETY: no preconditions; an unknown display has empty bounds.
    let b = unsafe { CGDisplayBounds(id) };
    [b.origin.x, b.origin.y, b.size.width, b.size.height]
}

pub fn main_display() -> DisplayId {
    // SAFETY: no preconditions.
    unsafe { CGMainDisplayID() }
}

pub fn is_main(id: DisplayId) -> bool {
    // SAFETY: no preconditions.
    unsafe { CGDisplayIsMain(id) != 0 }
}

pub fn is_online(id: DisplayId) -> bool {
    // SAFETY: no preconditions.
    unsafe { CGDisplayIsOnline(id) != 0 }
}

/// Active (drawn to) and not asleep.
pub fn is_on(id: DisplayId) -> bool {
    // SAFETY: no preconditions.
    unsafe { CGDisplayIsActive(id) != 0 && CGDisplayIsAsleep(id) == 0 }
}

/// The display this one mirrors, if it mirrors one.
pub fn mirrors(id: DisplayId) -> Option<DisplayId> {
    // SAFETY: no preconditions.
    let m = unsafe { CGDisplayMirrorsDisplay(id) };
    (m != kCGNullDirectDisplay).then_some(m)
}

fn in_hardware_mirror(id: DisplayId) -> bool {
    // SAFETY: no preconditions.
    unsafe { CGDisplayIsInHWMirrorSet(id) != 0 }
}

/// The mode a display is driven in: its size in points and in pixels, and its refresh rate.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mode {
    pub width: usize,
    pub height: usize,
    pub pixel_width: usize,
    pub pixel_height: usize,
    pub refresh: f64,
}

pub fn mode(id: DisplayId) -> Option<Mode> {
    // SAFETY: the copied mode is released after reading it.
    unsafe {
        let m = CGDisplayCopyDisplayMode(id);
        if m.is_null() {
            return None;
        }
        let mode = Mode {
            width: CGDisplayModeGetWidth(m),
            height: CGDisplayModeGetHeight(m),
            pixel_width: CGDisplayModeGetPixelWidth(m),
            pixel_height: CGDisplayModeGetPixelHeight(m),
            refresh: CGDisplayModeGetRefreshRate(m),
        };
        CGDisplayModeRelease(m);
        Some(mode)
    }
}

/// One display configuration transaction, applied for this login session only: the user's
/// saved arrangement is not ours to rewrite.
fn configure(apply: impl FnOnce(CGDisplayConfigRef) -> CGError) -> Result<(), CGError> {
    // SAFETY: a transaction begun here is completed or cancelled here.
    unsafe {
        let mut config: CGDisplayConfigRef = std::ptr::null_mut();
        let e = CGBeginDisplayConfiguration(&mut config);
        if e != 0 {
            return Err(e);
        }
        let e = apply(config);
        if e != 0 {
            CGCancelDisplayConfiguration(config);
            return Err(e);
        }
        match CGCompleteDisplayConfiguration(config, kCGConfigureForSession) {
            0 => Ok(()),
            e => Err(e),
        }
    }
}

/// Take `id` out of any mirror set, both ways: macOS may mirror a new display onto an
/// existing one, or make the new one the master of a real one. Hardware mirror sets cannot
/// be broken in software and hold no virtual display.
pub fn unmirror(id: DisplayId) -> Result<(), CGError> {
    let mut members: Vec<DisplayId> = Vec::new();
    if mirrors(id).is_some() && !in_hardware_mirror(id) {
        members.push(id);
    }
    members.extend(online().into_iter().filter(|o| *o != id && mirrors(*o) == Some(id) && !in_hardware_mirror(*o)));
    if members.is_empty() {
        return Ok(());
    }
    // SAFETY: a configuration this transaction owns, and display ids.
    configure(|c| {
        members.iter().map(|m| unsafe { CGConfigureDisplayMirrorOfDisplay(c, *m, kCGNullDirectDisplay) }).find(|e| *e != 0).unwrap_or(0)
    })
}

/// Move displays to new origins, in one transaction.
pub fn place(moves: &[(DisplayId, (i32, i32))]) -> Result<(), CGError> {
    if moves.is_empty() {
        return Ok(());
    }
    // SAFETY: a configuration this transaction owns, and display ids.
    configure(|c| moves.iter().map(|(id, (x, y))| unsafe { CGConfigureDisplayOrigin(c, *id, *x, *y) }).find(|e| *e != 0).unwrap_or(0))
}

/// Whether this process may read the screen (System Settings, Privacy & Security, Screen &
/// System Audio Recording), which a display's picture needs. Asks nothing of the user.
pub fn may_capture() -> bool {
    // SAFETY: no preconditions.
    unsafe { CGPreflightScreenCaptureAccess() }
}

type CreateImage = unsafe extern "C" fn(DisplayId) -> CGImageRef;

/// `CGDisplayCreateImage`, found at run time: the SDK marks it obsoleted in macOS 15 in favour
/// of ScreenCaptureKit, but macOS still has it, and it answers at once, where ScreenCaptureKit
/// answers on a queue of its own.
fn create_image() -> Option<CreateImage> {
    // SAFETY: dlsym on the default handle; the symbol, if present, has this signature.
    unsafe {
        let f = libc::dlsym(libc::RTLD_DEFAULT, c"CGDisplayCreateImage".as_ptr());
        (!f.is_null()).then(|| std::mem::transmute::<*mut c_void, CreateImage>(f))
    }
}

/// What a display shows now, as RGB rows, at its pixel size: what the WindowServer composed
/// for it, the pointer included. `None` when the display is off or this process may not read
/// the screen.
pub fn picture(id: DisplayId) -> Option<(u32, u32, Vec<u8>)> {
    let create = create_image()?;
    // SAFETY: the image and context are released here; the context draws into `rgbx`, which
    // is `row * height` bytes as the context was told.
    unsafe {
        let image = create(id);
        if image.is_null() {
            return None;
        }
        let (w, h) = (CGImageGetWidth(image), CGImageGetHeight(image));
        let row = w * 4;
        let mut rgbx = vec![0u8; row * h];
        // In the image's own color space (the display's), so pixels come back as the display
        // holds them rather than converted to another profile. The space is borrowed.
        let ctx = CGBitmapContextCreate(rgbx.as_mut_ptr().cast(), w, h, 8, row, CGImageGetColorSpace(image), kCGImageAlphaNoneSkipLast);
        if ctx.is_null() {
            CGImageRelease(image);
            return None;
        }
        CGContextDrawImage(ctx, CGRect { origin: CGPoint::default(), size: CGSize { width: w as f64, height: h as f64 } }, image);
        CGContextRelease(ctx);
        CGImageRelease(image);
        let mut rgb = Vec::with_capacity(w * h * 3);
        for px in rgbx.chunks_exact(4) {
            rgb.extend_from_slice(&px[..3]);
        }
        Some((w as u32, h as u32, rgb))
    }
}
