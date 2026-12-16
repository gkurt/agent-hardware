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
/// written to the user's display preferences. (`kCGConfigureForAppOnly` would end with the
/// process that makes it, which is a helper; see [`configure_out_of_process`].)
const kCGConfigureForSession: u32 = 1;
/// `kCGNullDirectDisplay`: as a mirroring master, "mirror nothing".
const kCGNullDirectDisplay: DisplayId = 0;
/// `kCGImageAlphaNoneSkipLast`: RGBX, 8 bits a component.
const kCGImageAlphaNoneSkipLast: u32 = 5;

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    // A CFStringRef whose value is not its name (it is "kCGDisplayResolution"), so the
    // symbol is linked rather than the name spelled.
    static kCGDisplayShowDuplicateLowResolutionModes: crate::cf::CFTypeRef;
    fn CGGetOnlineDisplayList(max: u32, displays: *mut DisplayId, count: *mut u32) -> CGError;
    fn CGSessionCopyCurrentDictionary() -> crate::cf::CFTypeRef;
    fn CGDisplayBounds(display: DisplayId) -> CGRect;
    fn CGDisplayIsMain(display: DisplayId) -> u32;
    fn CGDisplayIsActive(display: DisplayId) -> u32;
    fn CGDisplayIsAsleep(display: DisplayId) -> u32;
    fn CGDisplayIsOnline(display: DisplayId) -> u32;
    fn CGDisplayMirrorsDisplay(display: DisplayId) -> DisplayId;
    fn CGDisplayCopyDisplayMode(display: DisplayId) -> CGDisplayModeRef;
    fn CGDisplayModeGetWidth(mode: CGDisplayModeRef) -> usize;
    fn CGDisplayModeGetHeight(mode: CGDisplayModeRef) -> usize;
    fn CGDisplayModeGetPixelWidth(mode: CGDisplayModeRef) -> usize;
    fn CGDisplayModeGetPixelHeight(mode: CGDisplayModeRef) -> usize;
    fn CGDisplayModeGetRefreshRate(mode: CGDisplayModeRef) -> f64;
    fn CGDisplayModeRelease(mode: CGDisplayModeRef);
    fn CGBeginDisplayConfiguration(config: *mut CGDisplayConfigRef) -> CGError;
    fn CGConfigureDisplayOrigin(
        config: CGDisplayConfigRef,
        display: DisplayId,
        x: i32,
        y: i32,
    ) -> CGError;
    fn CGConfigureDisplayMirrorOfDisplay(
        config: CGDisplayConfigRef,
        display: DisplayId,
        master: DisplayId,
    ) -> CGError;
    fn CGCompleteDisplayConfiguration(config: CGDisplayConfigRef, option: u32) -> CGError;
    fn CGCancelDisplayConfiguration(config: CGDisplayConfigRef) -> CGError;
    fn CGPreflightScreenCaptureAccess() -> bool;
    fn CGDisplayCopyAllDisplayModes(display: DisplayId, options: *const c_void) -> *const c_void;
    fn CGDisplayModeIsUsableForDesktopGUI(mode: CGDisplayModeRef) -> bool;
    fn CGConfigureDisplayWithDisplayMode(
        config: CGDisplayConfigRef,
        display: DisplayId,
        mode: CGDisplayModeRef,
        options: *const c_void,
    ) -> CGError;
    fn CGDisplayRotation(display: DisplayId) -> f64;
    fn CGDisplayIsBuiltin(display: DisplayId) -> u32;
    fn CGDisplayVendorNumber(display: DisplayId) -> u32;
    fn CGDisplayModelNumber(display: DisplayId) -> u32;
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

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFArrayGetCount(array: *const c_void) -> isize;
    fn CFArrayGetValueAtIndex(array: *const c_void, index: isize) -> *const c_void;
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

/// The mode a display is driven in: its size in points and in pixels, and its refresh rate.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Mode {
    pub width: usize,
    pub height: usize,
    pub pixel_width: usize,
    pub pixel_height: usize,
    pub refresh: f64,
}

impl Mode {
    /// The same mode, as far as a desktop can tell: sizes equal, refresh within a hertz.
    pub fn same(&self, other: &Mode) -> bool {
        (self.width, self.height, self.pixel_width, self.pixel_height)
            == (
                other.width,
                other.height,
                other.pixel_width,
                other.pixel_height,
            )
            && (self.refresh - other.refresh).abs() < 1.0
    }
}

/// SAFETY: `m` is a live display mode.
unsafe fn read_mode(m: CGDisplayModeRef) -> Mode {
    Mode {
        width: CGDisplayModeGetWidth(m),
        height: CGDisplayModeGetHeight(m),
        pixel_width: CGDisplayModeGetPixelWidth(m),
        pixel_height: CGDisplayModeGetPixelHeight(m),
        refresh: CGDisplayModeGetRefreshRate(m),
    }
}

/// The mode a display is driven in. In the daemon, asked of a helper process: a process
/// knows the modes only of the virtual displays that existed when it first asked (seen on
/// macOS 27: the second display a daemon made had none, and no current mode, though another
/// process saw both).
pub fn mode(id: DisplayId) -> Option<Mode> {
    if out_of_process() {
        return query(id).0;
    }
    mode_here(id)
}

fn mode_here(id: DisplayId) -> Option<Mode> {
    // SAFETY: the copied mode is released after reading it.
    unsafe {
        let m = CGDisplayCopyDisplayMode(id);
        if m.is_null() {
            return None;
        }
        let mode = read_mode(m);
        CGDisplayModeRelease(m);
        Some(mode)
    }
}

fn out_of_process() -> bool {
    OUT_OF_PROCESS.load(std::sync::atomic::Ordering::Acquire)
}

/// A display's modes, HiDPI ones included (System Settings shows those as "looks like"
/// sizes), as a CFArray of CGDisplayModeRefs.
fn all_modes(id: DisplayId) -> Option<crate::cf::Owned> {
    // SAFETY: a constant CFString that lives forever; from_get retains it.
    let key = unsafe { crate::cf::Owned::from_get(kCGDisplayShowDuplicateLowResolutionModes) }?;
    let options = crate::cf::Owned::dictionary_of(&[(&key, &crate::cf::Owned::boolean(true))]);
    // SAFETY: a +1 array or null, owned by the returned value.
    unsafe { crate::cf::Owned::from_create(CGDisplayCopyAllDisplayModes(id, options.as_ptr())) }
}

/// Each mode in a CFArray of modes, borrowed from it.
fn each_mode(array: &crate::cf::Owned) -> Vec<CGDisplayModeRef> {
    // SAFETY: the array outlives the borrowed values, which the caller uses before dropping it.
    unsafe {
        (0..CFArrayGetCount(array.as_ptr()))
            .map(|i| CFArrayGetValueAtIndex(array.as_ptr(), i))
            .collect()
    }
}

/// The modes a display offers for the desktop, most pixels first; in the daemon, asked of a
/// helper process, as [`mode`] is.
pub fn modes(id: DisplayId) -> Vec<Mode> {
    if out_of_process() {
        return query(id).1;
    }
    modes_here(id)
}

/// The argument the mode helper is run with: `agent-hardware __cg-modes <display id>`.
pub const MODES_ARG: &str = "__cg-modes";

/// A display's mode and modes, from the helper.
fn query(id: DisplayId) -> (Option<Mode>, Vec<Mode>) {
    let out = std::env::current_exe().ok().and_then(|exe| {
        std::process::Command::new(exe)
            .arg(MODES_ARG)
            .arg(id.to_string())
            .output()
            .ok()
    });
    out.and_then(|o| serde_json::from_slice::<(Option<Mode>, Vec<Mode>)>(&o.stdout).ok())
        .unwrap_or_default()
}

/// The mode helper: print a display's mode and modes as JSON.
pub fn modes_main(id: &str) -> i32 {
    let Ok(id) = id.parse::<DisplayId>() else {
        return 2;
    };
    println!(
        "{}",
        serde_json::to_string(&(mode_here(id), modes_here(id))).unwrap_or_default()
    );
    0
}

fn modes_here(id: DisplayId) -> Vec<Mode> {
    let Some(array) = all_modes(id) else {
        return Vec::new();
    };
    // SAFETY: modes borrowed from the live array.
    let mut out: Vec<Mode> = each_mode(&array)
        .into_iter()
        .filter(|m| unsafe { CGDisplayModeIsUsableForDesktopGUI(*m) })
        .map(|m| unsafe { read_mode(m) })
        .collect();
    out.sort_by(|a, b| {
        (b.pixel_width * b.pixel_height, b.width)
            .cmp(&(a.pixel_width * a.pixel_height, a.width))
            .then(b.refresh.total_cmp(&a.refresh))
    });
    out.dedup();
    out
}

/// Degrees clockwise.
pub fn rotation(id: DisplayId) -> u32 {
    // SAFETY: no preconditions.
    (unsafe { CGDisplayRotation(id) }).round() as u32 % 360
}

/// What to call a display: CoreGraphics has no names, so the built-in one is called that and
/// others by their EDID vendor and model.
pub fn name(id: DisplayId) -> String {
    // SAFETY: no preconditions.
    unsafe {
        if CGDisplayIsBuiltin(id) != 0 {
            "Built-in display".into()
        } else {
            format!(
                "Display {:04x}:{:04x}",
                CGDisplayVendorNumber(id),
                CGDisplayModelNumber(id)
            )
        }
    }
}

/// One step of a display configuration transaction.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Op {
    /// Mirror nothing.
    Unmirror(DisplayId),
    Origin(DisplayId, i32, i32),
    /// Drive the display in the mode with these sizes and refresh rate.
    Mode(DisplayId, Mode),
}

/// Whether this process makes its display configurations in a helper ([`apply`]).
static OUT_OF_PROCESS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Make display configurations in a helper process from now on: the daemon does, because a
/// configuration a process makes while it has a CGVirtualDisplay stops that process hearing of
/// display changes for good (seen on macOS 27: the WindowServer tells it a reconfiguration of
/// its virtual display begins, and never that it ends; from then on the process lists the
/// displays as they were, a removed display included and new ones never). Configurations made
/// by another process do not do this.
pub fn configure_out_of_process() {
    OUT_OF_PROCESS.store(true, std::sync::atomic::Ordering::Release);
}

/// The argument the helper is run with: `agent-hardware __cg-apply <ops as JSON>`.
pub const HELPER_ARG: &str = "__cg-apply";

/// Apply `ops` in one transaction, for this login session: in a helper process when the daemon
/// runs ([`configure_out_of_process`]), here otherwise. The session lasts past the helper and
/// the daemon, so the daemon records what it changed and puts it back, after a crash too.
pub fn apply(ops: &[Op]) -> Result<(), CGError> {
    if ops.is_empty() {
        return Ok(());
    }
    if !out_of_process() {
        return apply_here(ops);
    }
    let exe = std::env::current_exe().map_err(|_| kCGErrorFailure)?;
    let json = serde_json::to_string(ops).map_err(|_| kCGErrorFailure)?;
    let out = std::process::Command::new(exe)
        .arg(HELPER_ARG)
        .arg(json)
        .output()
        .map_err(|_| kCGErrorFailure)?;
    let code = String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse::<CGError>()
        .unwrap_or(kCGErrorFailure);
    match (out.status.success(), code) {
        (true, 0) => Ok(()),
        (_, 0) => Err(kCGErrorFailure),
        (_, e) => Err(e),
    }
}

/// The helper: apply the ops in argument `json`, print the CGError (0 for success).
pub fn helper_main(json: &str) -> i32 {
    let code = match serde_json::from_str::<Vec<Op>>(json) {
        Ok(ops) => apply_here(&ops).err().unwrap_or(0),
        Err(_) => kCGErrorIllegalArgument,
    };
    println!("{code}");
    if code == 0 {
        0
    } else {
        1
    }
}

/// Apply `ops` in one transaction made by this process. A mode is found among the display's
/// own, as the WindowServer takes only those.
fn apply_here(ops: &[Op]) -> Result<(), CGError> {
    let arrays: Vec<(DisplayId, Mode, Option<crate::cf::Owned>)> = ops
        .iter()
        .filter_map(|op| {
            if let Op::Mode(id, m) = op {
                Some((*id, *m, all_modes(*id)))
            } else {
                None
            }
        })
        .collect();
    let mut chosen: Vec<(DisplayId, CGDisplayModeRef)> = Vec::new();
    for (id, want, array) in &arrays {
        let array = array.as_ref().ok_or(kCGErrorIllegalArgument)?;
        // SAFETY: modes borrowed from the live array, which `arrays` holds until the end.
        let found = each_mode(array)
            .into_iter()
            .find(|m| unsafe { read_mode(*m) } == *want)
            .ok_or(kCGErrorIllegalArgument)?;
        chosen.push((*id, found));
    }
    // SAFETY: a transaction begun here is completed or cancelled here; display ids, and modes
    // borrowed from arrays that outlive it.
    unsafe {
        let mut config: CGDisplayConfigRef = std::ptr::null_mut();
        let e = CGBeginDisplayConfiguration(&mut config);
        if e != 0 {
            return Err(e);
        }
        let mut e = 0;
        for op in ops {
            e = match op {
                Op::Unmirror(id) => {
                    CGConfigureDisplayMirrorOfDisplay(config, *id, kCGNullDirectDisplay)
                }
                Op::Origin(id, x, y) => CGConfigureDisplayOrigin(config, *id, *x, *y),
                Op::Mode(id, _) => match chosen.iter().find(|(c, _)| c == id) {
                    Some((_, m)) => {
                        CGConfigureDisplayWithDisplayMode(config, *id, *m, std::ptr::null())
                    }
                    None => kCGErrorIllegalArgument,
                },
            };
            if e != 0 {
                break;
            }
        }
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
/// existing one, or make the new one the master of a real one. macOS 27 reports a virtual
/// display and the built-in one mirroring it as a hardware mirror set
/// (`CGDisplayIsInHWMirrorSet`), yet breaks it as any other, so that is not checked.
pub fn unmirror(id: DisplayId) -> Result<(), CGError> {
    let mut members: Vec<DisplayId> = Vec::new();
    if mirrors(id).is_some() {
        members.push(id);
    }
    members.extend(
        online()
            .into_iter()
            .filter(|o| *o != id && mirrors(*o) == Some(id)),
    );
    apply(&members.into_iter().map(Op::Unmirror).collect::<Vec<_>>())
}

/// Move displays to new origins, in one transaction.
pub fn place(moves: &[(DisplayId, (i32, i32))]) -> Result<(), CGError> {
    apply(
        &moves
            .iter()
            .map(|(id, (x, y))| Op::Origin(*id, *x, *y))
            .collect::<Vec<_>>(),
    )
}

/// Set displays' modes and move displays to new origins, in one transaction: a new mode
/// changes a display's size, so its neighbours' origins are only right with it.
pub fn arrange(
    moves: &[(DisplayId, (i32, i32))],
    modes: &[(DisplayId, Mode)],
) -> Result<(), CGError> {
    let mut ops: Vec<Op> = modes.iter().map(|(id, m)| Op::Mode(*id, *m)).collect();
    ops.extend(moves.iter().map(|(id, (x, y))| Op::Origin(*id, *x, *y)));
    apply(&ops)
}

/// `kCGErrorFailure`.
const kCGErrorFailure: CGError = 1000;
/// `kCGErrorIllegalArgument`.
const kCGErrorIllegalArgument: CGError = 1001;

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
        let ctx = CGBitmapContextCreate(
            rgbx.as_mut_ptr().cast(),
            w,
            h,
            8,
            row,
            CGImageGetColorSpace(image),
            kCGImageAlphaNoneSkipLast,
        );
        if ctx.is_null() {
            CGImageRelease(image);
            return None;
        }
        CGContextDrawImage(
            ctx,
            CGRect {
                origin: CGPoint::default(),
                size: CGSize {
                    width: w as f64,
                    height: h as f64,
                },
            },
            image,
        );
        CGContextRelease(ctx);
        CGImageRelease(image);
        let mut rgb = Vec::with_capacity(w * h * 3);
        for px in rgbx.chunks_exact(4) {
            rgb.extend_from_slice(&px[..3]);
        }
        Some((w as u32, h as u32, rgb))
    }
}

/// Whether the login session's screen is locked: its session dictionary then has
/// `CGSSessionScreenIsLocked` set. With no session (over SSH), it is not.
pub fn screen_locked() -> bool {
    // SAFETY: a dictionary under the create rule, or null.
    let Some(session) =
        (unsafe { crate::cf::Owned::from_create(CGSessionCopyCurrentDictionary()) })
    else {
        return false;
    };
    session
        .get("CGSSessionScreenIsLocked")
        .and_then(|v| v.to_bool())
        .unwrap_or(false)
}
