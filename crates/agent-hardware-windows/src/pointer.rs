//! `--via pointer`: a touchscreen or pen as a synthetic pointer device
//! (`CreateSyntheticPointerDevice`, Windows 10 1809 and later), driven with
//! `InjectSyntheticPointerInput`. Windows delivers its frames as it delivers a digitizer's:
//! `WM_POINTER` messages to the window under each contact, touch and pen pointer events in
//! browsers, Windows Ink's pressure and tilt, with the touch feedback circles shown.
//!
//! What it is not is a HID digitizer: nothing appears among the computer's devices, apps that
//! read digitizers through Raw Input or HID see nothing, and the pointer's source device is a
//! synthetic one. Like `sendinput` it reaches only the user's own desktop (not a locked
//! session or the secure desktop) and no window of an elevated app unless the daemon is
//! elevated, so its caveat says so on every plug, and `usb` comes first where usbip-win2 is
//! installed.
//!
//! The functions are looked up at run time: linked statically, they would keep the whole
//! program from starting on a Windows older than 1809.
//!
//! The screen is the primary display, as Windows maps a touchscreen it has not been told the
//! display of, in physical pixels (the injecting thread is made per-monitor DPI aware, so a
//! scaled display does not move the contacts). A contact held still needs no repeating:
//! Windows 11 kept a finger injected once down for 10 s without cancelling it.

use crate::sys;
use agent_hardware_core::{
    Backend, BackendStatus, Device, DeviceKind, Error, ErrorCode, InputEvent, PenState, PlugSpec,
    Point, Result, State, Via, MAX_TOUCHES,
};
use serde_json::{json, Value};
use std::sync::{Mutex, OnceLock};
use windows::core::{s, w};
use windows::Win32::Foundation::{BOOL, POINT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::UI::Controls::{
    HSYNTHETICPOINTERDEVICE, POINTER_FEEDBACK_DEFAULT, POINTER_FEEDBACK_MODE, POINTER_TYPE_INFO,
    POINTER_TYPE_INFO_0,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::Pointer::{
    POINTER_BUTTON_CHANGE_TYPE, POINTER_CHANGE_FIRSTBUTTON_DOWN, POINTER_CHANGE_FIRSTBUTTON_UP,
    POINTER_CHANGE_NONE, POINTER_CHANGE_SECONDBUTTON_DOWN, POINTER_CHANGE_SECONDBUTTON_UP,
    POINTER_FLAGS, POINTER_FLAG_DOWN, POINTER_FLAG_FIRSTBUTTON, POINTER_FLAG_INCONTACT,
    POINTER_FLAG_INRANGE, POINTER_FLAG_SECONDBUTTON, POINTER_FLAG_UP, POINTER_FLAG_UPDATE,
    POINTER_INFO, POINTER_PEN_INFO, POINTER_TOUCH_INFO,
};
use windows::Win32::UI::WindowsAndMessaging::{
    PEN_FLAG_BARREL, PEN_FLAG_ERASER, PEN_FLAG_INVERTED, PEN_MASK_PRESSURE, PEN_MASK_TILT_X,
    PEN_MASK_TILT_Y, POINTER_INPUT_TYPE, PT_PEN, PT_TOUCH,
};

/// Windows Ink's pen pressure range (`POINTER_PEN_INFO.pressure`, 0..1024).
const PRESSURE_MAX: f32 = 1024.0;

type Create = unsafe extern "system" fn(
    POINTER_INPUT_TYPE,
    u32,
    POINTER_FEEDBACK_MODE,
) -> HSYNTHETICPOINTERDEVICE;
type Inject =
    unsafe extern "system" fn(HSYNTHETICPOINTERDEVICE, *const POINTER_TYPE_INFO, u32) -> BOOL;
type Destroy = unsafe extern "system" fn(HSYNTHETICPOINTERDEVICE);
type SetDpi = unsafe extern "system" fn(DPI_AWARENESS_CONTEXT) -> DPI_AWARENESS_CONTEXT;

/// user32's synthetic pointer functions, where this Windows has them.
struct Api {
    create: Create,
    inject: Inject,
    destroy: Destroy,
    set_dpi: SetDpi,
}

fn api() -> Option<&'static Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    API.get_or_init(|| {
        // SAFETY: user32 is loaded for the process's life (SendInput links it); each pointer is
        // transmuted to the signature its SDK header declares.
        unsafe {
            let user32 = GetModuleHandleW(w!("user32.dll")).ok()?;
            Some(Api {
                create: std::mem::transmute::<unsafe extern "system" fn() -> isize, Create>(
                    GetProcAddress(user32, s!("CreateSyntheticPointerDevice"))?,
                ),
                inject: std::mem::transmute::<unsafe extern "system" fn() -> isize, Inject>(
                    GetProcAddress(user32, s!("InjectSyntheticPointerInput"))?,
                ),
                destroy: std::mem::transmute::<unsafe extern "system" fn() -> isize, Destroy>(
                    GetProcAddress(user32, s!("DestroySyntheticPointerDevice"))?,
                ),
                set_dpi: std::mem::transmute::<unsafe extern "system" fn() -> isize, SetDpi>(
                    GetProcAddress(user32, s!("SetThreadDpiAwarenessContext"))?,
                ),
            })
        }
    })
    .as_ref()
}

const OLD_WINDOWS: &str = "this Windows has no synthetic pointer devices (CreateSyntheticPointerDevice came in Windows 10 1809)";

pub struct PointerBackend;

impl Backend for PointerBackend {
    fn via(&self) -> Via {
        Via::Pointer
    }

    fn kinds(&self) -> &'static [DeviceKind] {
        &[DeviceKind::Touchscreen, DeviceKind::Pen]
    }

    fn status(&self) -> BackendStatus {
        let reason = if api().is_none() {
            Some(OLD_WINDOWS.to_string())
        } else {
            sys::input_desktop_blocked()
        };
        let fix = reason.as_ref().map(|_| {
            if api().is_none() {
                "update Windows to 10 1809 or later, or plug it --via usb".to_string()
            } else {
                "unlock the session, and run agent-hardware in the signed-in user's desktop session"
                    .to_string()
            }
        });
        BackendStatus {
            via: Via::Pointer,
            available: reason.is_none(),
            kinds: self.kinds().to_vec(),
            reason,
            fix,
        }
    }

    fn caveat(&self, kind: DeviceKind) -> Option<String> {
        Some(format!(
            "this {} is a synthetic pointer device, not a digitizer: apps get its {} as Windows pointer input, but it is not among the computer's devices (apps that read digitizers through HID or Raw Input see nothing), and windows of elevated apps ignore it unless agent-hardware runs elevated; plug it --via usb for a real USB digitizer",
            kind.name(),
            if kind == DeviceKind::Pen { "strokes, pressure, tilt and buttons" } else { "touches" },
        ))
    }

    fn plug(&self, spec: &PlugSpec) -> Result<Box<dyn Device>> {
        let (kind, contacts) =
            match spec.kind {
                DeviceKind::Touchscreen => (PT_TOUCH, MAX_TOUCHES as u32),
                DeviceKind::Pen => (PT_PEN, 1),
                DeviceKind::Keyboard
                | DeviceKind::Mouse
                | DeviceKind::Gamepad
                | DeviceKind::Camera
                | DeviceKind::Microphone
                | DeviceKind::Speaker
                | DeviceKind::Storage
                | DeviceKind::Serial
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
                | DeviceKind::Network
                | DeviceKind::Bluetooth
                | DeviceKind::Ble => return Err(Error::new(
                    ErrorCode::Unsupported,
                    format!(
                        "a synthetic pointer device is a touchscreen or pen; plug a {} another way",
                        spec.kind.name()
                    ),
                )),
            };
        let status = self.status();
        let Some(api) = api().filter(|_| status.available) else {
            return Err(Error::new(
                ErrorCode::BackendUnavailable,
                status.reason.unwrap_or_default(),
            )
            .with_fix(status.fix.unwrap_or_default()));
        };
        // SAFETY: valid arguments; a null handle is checked.
        let handle = unsafe { (api.create)(kind, contacts, POINTER_FEEDBACK_DEFAULT) };
        if handle.0.is_null() {
            let err = windows::core::Error::from_win32();
            return Err(Error::internal(format!(
                "CreateSyntheticPointerDevice failed: {}",
                err.message()
            )));
        }
        Ok(Box::new(PointerDevice {
            kind: spec.kind,
            api,
            handle: Handle(handle),
            frames: Mutex::new(Frames {
                touch: [None; MAX_TOUCHES],
                pen: PenState::default(),
                injected: 0,
            }),
        }))
    }
}

struct Handle(HSYNTHETICPOINTERDEVICE);

// SAFETY: a synthetic pointer device is a user32 handle, usable from any thread; every
// injection holds the frames lock, so one thread injects at a time.
unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}

/// What the device last injected: the next frame is the change from it.
struct Frames {
    touch: [Option<Point>; MAX_TOUCHES],
    pen: PenState,
    injected: u64,
}

/// The primary display in physical pixels: left, top, width, height.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Screen {
    left: i32,
    top: i32,
    width: i32,
    height: i32,
}

impl Screen {
    /// Read with the calling thread per-monitor DPI aware (which [`with_dpi`] makes it).
    fn primary() -> Screen {
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: the primary monitor always exists; GetMonitorInfoW fills `info`.
        let ok = unsafe {
            GetMonitorInfoW(
                MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY),
                &mut info,
            )
        }
        .as_bool();
        let r = info.rcMonitor;
        if !ok || r.right <= r.left || r.bottom <= r.top {
            return Screen {
                left: 0,
                top: 0,
                width: 1,
                height: 1,
            };
        }
        Screen {
            left: r.left,
            top: r.top,
            width: r.right - r.left,
            height: r.bottom - r.top,
        }
    }

    /// 0..1 onto the screen's pixels, 1 being the last pixel.
    fn pixel(&self, p: Point) -> POINT {
        let along = |v: f32, len: i32| (v.clamp(0.0, 1.0) * (len - 1).max(0) as f32).round() as i32;
        POINT {
            x: self.left + along(p[0], self.width),
            y: self.top + along(p[1], self.height),
        }
    }
}

fn pointer(
    kind: POINTER_INPUT_TYPE,
    id: u32,
    flags: POINTER_FLAGS,
    at: POINT,
    change: POINTER_BUTTON_CHANGE_TYPE,
) -> POINTER_INFO {
    POINTER_INFO {
        pointerType: kind,
        pointerId: id,
        pointerFlags: flags,
        ptPixelLocation: at,
        ButtonChangeType: change,
        ..Default::default()
    }
}

fn touch(id: usize, flags: POINTER_FLAGS, at: POINT) -> POINTER_TYPE_INFO {
    let change = if flags.0 & POINTER_FLAG_DOWN.0 != 0 {
        POINTER_CHANGE_FIRSTBUTTON_DOWN
    } else if flags.0 & POINTER_FLAG_UP.0 != 0 {
        POINTER_CHANGE_FIRSTBUTTON_UP
    } else {
        POINTER_CHANGE_NONE
    };
    // A touch in contact has its first button down (WM_POINTER's IS_POINTER_FIRSTBUTTON).
    let flags = if flags.0 & POINTER_FLAG_INCONTACT.0 != 0 {
        flags | POINTER_FLAG_FIRSTBUTTON
    } else {
        flags
    };
    let info = POINTER_TOUCH_INFO {
        pointerInfo: pointer(PT_TOUCH, id as u32, flags, at, change),
        ..Default::default()
    };
    POINTER_TYPE_INFO {
        r#type: PT_TOUCH,
        Anonymous: POINTER_TYPE_INFO_0 { touchInfo: info },
    }
}

/// One frame from the fingers that were down to those down now: a new finger goes down, a
/// held one is updated (moved or not, as a digitizer reports every contact in each frame),
/// a lifted one goes up where it last was. Finger numbers are the pointer ids.
fn touch_frame(
    before: &[Option<Point>; MAX_TOUCHES],
    now: &[Option<Point>; MAX_TOUCHES],
    screen: &Screen,
) -> Vec<POINTER_TYPE_INFO> {
    let held = POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT;
    (0..MAX_TOUCHES)
        .filter_map(|f| match (before[f], now[f]) {
            (None, Some(at)) => Some(touch(f, POINTER_FLAG_DOWN | held, screen.pixel(at))),
            (Some(_), Some(at)) => Some(touch(f, POINTER_FLAG_UPDATE | held, screen.pixel(at))),
            (Some(at), None) => Some(touch(f, POINTER_FLAG_UP, screen.pixel(at))),
            (None, None) => None,
        })
        .collect()
}

/// One pen report: `flags` are the transition (DOWN, UP or UPDATE, and INRANGE while it is
/// in range); contact, buttons, pressure and tilt come from `pen`.
fn pen_report(
    flags: POINTER_FLAGS,
    pen: &PenState,
    at: Point,
    change: POINTER_BUTTON_CHANGE_TYPE,
    screen: &Screen,
) -> POINTER_TYPE_INFO {
    let in_range = flags.0 & POINTER_FLAG_INRANGE.0 != 0;
    let touching = in_range && pen.touching && flags.0 & POINTER_FLAG_UP.0 == 0;
    let mut flags = flags;
    if touching {
        // The tip is the pen's first button (POINTER_FLAG_FIRSTBUTTON), the barrel its second.
        flags |= POINTER_FLAG_INCONTACT | POINTER_FLAG_FIRSTBUTTON;
    }
    if in_range && pen.barrel {
        flags |= POINTER_FLAG_SECONDBUTTON;
    }
    let mut pen_flags = 0;
    if in_range && pen.barrel {
        pen_flags |= PEN_FLAG_BARREL;
    }
    // The eraser end is the pen inverted; touching with it is erasing.
    if in_range && pen.eraser {
        pen_flags |= PEN_FLAG_INVERTED;
        if touching {
            pen_flags |= PEN_FLAG_ERASER;
        }
    }
    let info = POINTER_PEN_INFO {
        pointerInfo: pointer(PT_PEN, 0, flags, screen.pixel(at), change),
        penFlags: pen_flags,
        penMask: PEN_MASK_PRESSURE | PEN_MASK_TILT_X | PEN_MASK_TILT_Y,
        pressure: if touching {
            (pen.pressure.clamp(0.0, 1.0) * PRESSURE_MAX).round() as u32
        } else {
            0
        },
        rotation: 0,
        // Both lean as ours do: +x to the right, +y toward the user, in degrees.
        tiltX: pen.tilt[0].round().clamp(-90.0, 90.0) as i32,
        tiltY: pen.tilt[1].round().clamp(-90.0, 90.0) as i32,
    };
    POINTER_TYPE_INFO {
        r#type: PT_PEN,
        Anonymous: POINTER_TYPE_INFO_0 { penInfo: info },
    }
}

/// The reports that take the pen from `before` to `now`, one per injection (a pen has one
/// contact). Coming into range is a hover first, and leaving range from the surface lifts
/// the tip first, as a real pen does; turning to the eraser end leaves range and comes back.
fn pen_frames(before: &PenState, now: &PenState, screen: &Screen) -> Vec<POINTER_TYPE_INFO> {
    let mut out = Vec::new();
    let hover = POINTER_FLAG_INRANGE | POINTER_FLAG_UPDATE;
    let mut was = *before;
    if let Some(at) = was.at {
        if now.at.is_none() || now.eraser != was.eraser {
            if was.touching {
                out.push(pen_report(
                    POINTER_FLAG_INRANGE | POINTER_FLAG_UP,
                    &was,
                    at,
                    POINTER_CHANGE_FIRSTBUTTON_UP,
                    screen,
                ));
            }
            // An update without INRANGE takes the pen out of range.
            out.push(pen_report(
                POINTER_FLAG_UPDATE,
                &was,
                at,
                POINTER_CHANGE_NONE,
                screen,
            ));
            was = PenState { at: None, ..was };
        }
    }
    let Some(at) = now.at else { return out };
    if was.at.is_none() {
        out.push(pen_report(
            hover,
            &PenState {
                touching: false,
                ..*now
            },
            at,
            POINTER_CHANGE_NONE,
            screen,
        ));
        if !now.touching {
            return out;
        }
        was = PenState {
            at: Some(at),
            touching: false,
            ..*now
        };
    }
    let (flags, change) = match (was.touching, now.touching) {
        (false, true) => (
            POINTER_FLAG_INRANGE | POINTER_FLAG_DOWN,
            POINTER_CHANGE_FIRSTBUTTON_DOWN,
        ),
        (true, false) => (
            POINTER_FLAG_INRANGE | POINTER_FLAG_UP,
            POINTER_CHANGE_FIRSTBUTTON_UP,
        ),
        _ if now.barrel && !was.barrel => (hover, POINTER_CHANGE_SECONDBUTTON_DOWN),
        _ if was.barrel && !now.barrel => (hover, POINTER_CHANGE_SECONDBUTTON_UP),
        _ => (hover, POINTER_CHANGE_NONE),
    };
    out.push(pen_report(flags, now, at, change, screen));
    out
}

impl PointerDevice {
    /// Inject reports, one call each for a pen (one contact) or all at once for a touch frame,
    /// with this thread per-monitor DPI aware so that pixels are physical ones.
    fn inject(
        &self,
        reports: &[POINTER_TYPE_INFO],
        one_by_one: bool,
        frames: &mut Frames,
    ) -> Result<()> {
        if reports.is_empty() {
            return Ok(());
        }
        // SAFETY: a valid awareness context; the previous one is put back below.
        let previous = unsafe { (self.api.set_dpi)(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        let chunk = if one_by_one { 1 } else { reports.len() };
        let mut result = Ok(());
        for part in reports.chunks(chunk) {
            // SAFETY: a live device and a slice of initialized reports.
            if !unsafe { (self.api.inject)(self.handle.0, part.as_ptr(), part.len() as u32) }
                .as_bool()
            {
                let err = windows::core::Error::from_win32();
                result = Err(match sys::input_desktop_blocked() {
                    Some(reason) => Error::new(ErrorCode::PermissionDenied, reason),
                    None => Error::internal(format!(
                        "InjectSyntheticPointerInput failed: {}",
                        err.message()
                    )),
                });
                break;
            }
            frames.injected += part.len() as u64;
        }
        if !previous.0.is_null() {
            // SAFETY: the context this thread had.
            unsafe { (self.api.set_dpi)(previous) };
        }
        result
    }
}

fn with_dpi<T>(api: &Api, f: impl FnOnce() -> T) -> T {
    // SAFETY: a valid awareness context; the previous one is put back.
    let previous = unsafe { (api.set_dpi)(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let out = f();
    if !previous.0.is_null() {
        // SAFETY: the context this thread had.
        unsafe { (api.set_dpi)(previous) };
    }
    out
}

pub struct PointerDevice {
    kind: DeviceKind,
    api: &'static Api,
    handle: Handle,
    frames: Mutex<Frames>,
}

impl Device for PointerDevice {
    fn send(&self, event: &InputEvent, _state: &State) -> Result<()> {
        let mut frames = self.frames.lock().unwrap_or_else(|p| p.into_inner());
        let screen = with_dpi(self.api, Screen::primary);
        match (self.kind, event) {
            (DeviceKind::Touchscreen, InputEvent::Touch { points }) => {
                let reports = touch_frame(&frames.touch, points, &screen);
                self.inject(&reports, false, &mut frames)?;
                frames.touch = *points;
                Ok(())
            }
            (DeviceKind::Pen, InputEvent::Pen(pen)) => {
                let reports = pen_frames(&frames.pen, pen, &screen);
                self.inject(&reports, true, &mut frames)?;
                frames.pen = *pen;
                Ok(())
            }
            _ => Err(Error::new(
                ErrorCode::WrongKind,
                format!("a {} cannot send that", self.kind.name()),
            )),
        }
    }

    fn details(&self) -> Value {
        json!({ "injected_by": "InjectSyntheticPointerInput", "elevated": sys::elevated() })
    }

    fn observed(&self) -> Value {
        let screen = with_dpi(self.api, Screen::primary);
        let frames = self.frames.lock().unwrap_or_else(|p| p.into_inner());
        json!({
            "injected": frames.injected,
            // Where 0..1 lands: the primary display, in physical pixels.
            "screen": { "left": screen.left, "top": screen.top, "width": screen.width, "height": screen.height },
        })
    }

    fn unplug(&self) -> Result<()> {
        // A digitizer that goes away lifts what it had down; injected contacts would
        // otherwise stay down.
        let mut frames = self.frames.lock().unwrap_or_else(|p| p.into_inner());
        let screen = with_dpi(self.api, Screen::primary);
        let (touch, pen) = (frames.touch, frames.pen);
        let _ = self.inject(
            &touch_frame(&touch, &[None; MAX_TOUCHES], &screen),
            false,
            &mut frames,
        );
        let _ = self.inject(
            &pen_frames(&pen, &PenState::default(), &screen),
            true,
            &mut frames,
        );
        frames.touch = [None; MAX_TOUCHES];
        frames.pen = PenState::default();
        // SAFETY: the device this backend created; nothing injects into it after this.
        unsafe { (self.api.destroy)(self.handle.0) };
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: Screen = Screen {
        left: -1920,
        top: 0,
        width: 1921,
        height: 1081,
    };

    fn info(r: &POINTER_TYPE_INFO) -> POINTER_INFO {
        // SAFETY: the variant matches the type.
        unsafe {
            if r.r#type == PT_TOUCH {
                r.Anonymous.touchInfo.pointerInfo
            } else {
                r.Anonymous.penInfo.pointerInfo
            }
        }
    }

    fn pen_info(r: &POINTER_TYPE_INFO) -> POINTER_PEN_INFO {
        assert_eq!(r.r#type, PT_PEN);
        // SAFETY: a pen report.
        unsafe { r.Anonymous.penInfo }
    }

    fn has(flags: POINTER_FLAGS, want: POINTER_FLAGS) -> bool {
        flags.0 & want.0 == want.0
    }

    #[test]
    fn points_map_onto_the_screens_pixels() {
        assert_eq!(SCREEN.pixel([0.0, 0.0]), POINT { x: -1920, y: 0 });
        assert_eq!(SCREEN.pixel([1.0, 1.0]), POINT { x: 0, y: 1080 });
        assert_eq!(SCREEN.pixel([0.5, 0.5]), POINT { x: -960, y: 540 });
    }

    #[test]
    fn fingers_go_down_move_and_lift() {
        let none = [None; MAX_TOUCHES];
        let mut one = none;
        one[0] = Some([0.5, 0.5]);
        let down = touch_frame(&none, &one, &SCREEN);
        assert_eq!(down.len(), 1);
        let i = info(&down[0]);
        assert!(has(
            i.pointerFlags,
            POINTER_FLAG_DOWN
                | POINTER_FLAG_INRANGE
                | POINTER_FLAG_INCONTACT
                | POINTER_FLAG_FIRSTBUTTON
        ));
        assert_eq!(
            (i.pointerType, i.pointerId, i.ButtonChangeType),
            (PT_TOUCH, 0, POINTER_CHANGE_FIRSTBUTTON_DOWN)
        );

        // A second finger goes down while the first is held: both are in the frame.
        let mut two = one;
        two[3] = Some([0.25, 0.75]);
        let frame = touch_frame(&one, &two, &SCREEN);
        assert_eq!(frame.len(), 2);
        assert!(has(
            info(&frame[0]).pointerFlags,
            POINTER_FLAG_UPDATE | POINTER_FLAG_INCONTACT
        ));
        assert!(has(info(&frame[1]).pointerFlags, POINTER_FLAG_DOWN));
        assert_eq!(info(&frame[1]).pointerId, 3);

        // Lifting goes up where the finger last was, out of contact and range.
        let up = touch_frame(&two, &none, &SCREEN);
        assert_eq!(up.len(), 2);
        let i = info(&up[1]);
        assert_eq!(i.pointerFlags, POINTER_FLAG_UP);
        assert_eq!(i.ptPixelLocation, SCREEN.pixel([0.25, 0.75]));
        assert_eq!(i.ButtonChangeType, POINTER_CHANGE_FIRSTBUTTON_UP);
        assert!(touch_frame(&none, &none, &SCREEN).is_empty());
    }

    #[test]
    fn a_pen_hovers_touches_draws_lifts_and_leaves() {
        let away = PenState::default();
        let hover = PenState {
            at: Some([0.1, 0.1]),
            ..away
        };
        let r = pen_frames(&away, &hover, &SCREEN);
        assert_eq!(r.len(), 1);
        let p = pen_info(&r[0]);
        assert!(has(
            p.pointerInfo.pointerFlags,
            POINTER_FLAG_INRANGE | POINTER_FLAG_UPDATE
        ));
        assert!(!has(p.pointerInfo.pointerFlags, POINTER_FLAG_INCONTACT));
        assert_eq!(p.pressure, 0);

        let down = PenState {
            touching: true,
            pressure: 0.8,
            tilt: [-10.0, 20.0],
            ..hover
        };
        let r = pen_frames(&hover, &down, &SCREEN);
        assert_eq!(r.len(), 1);
        let p = pen_info(&r[0]);
        assert!(has(
            p.pointerInfo.pointerFlags,
            POINTER_FLAG_DOWN
                | POINTER_FLAG_INRANGE
                | POINTER_FLAG_INCONTACT
                | POINTER_FLAG_FIRSTBUTTON
        ));
        assert_eq!(
            p.pointerInfo.ButtonChangeType,
            POINTER_CHANGE_FIRSTBUTTON_DOWN
        );
        assert_eq!((p.pressure, p.tiltX, p.tiltY), (819, -10, 20));
        assert_eq!(
            p.penMask,
            PEN_MASK_PRESSURE | PEN_MASK_TILT_X | PEN_MASK_TILT_Y
        );

        let drawn = PenState {
            at: Some([0.9, 0.1]),
            ..down
        };
        let p = pen_info(&pen_frames(&down, &drawn, &SCREEN)[0]);
        assert!(has(
            p.pointerInfo.pointerFlags,
            POINTER_FLAG_UPDATE | POINTER_FLAG_INCONTACT
        ));
        assert_eq!(p.pointerInfo.ptPixelLocation, SCREEN.pixel([0.9, 0.1]));

        let lifted = PenState {
            touching: false,
            pressure: 0.0,
            ..drawn
        };
        let p = pen_info(&pen_frames(&drawn, &lifted, &SCREEN)[0]);
        assert!(has(
            p.pointerInfo.pointerFlags,
            POINTER_FLAG_UP | POINTER_FLAG_INRANGE
        ));
        assert!(!has(p.pointerInfo.pointerFlags, POINTER_FLAG_INCONTACT));

        // Leaving: an update out of range.
        let r = pen_frames(&lifted, &away, &SCREEN);
        assert_eq!(r.len(), 1);
        assert_eq!(
            pen_info(&r[0]).pointerInfo.pointerFlags,
            POINTER_FLAG_UPDATE
        );
    }

    #[test]
    fn a_pen_taken_away_from_the_surface_lifts_first() {
        let down = PenState {
            at: Some([0.5, 0.5]),
            touching: true,
            pressure: 0.5,
            ..Default::default()
        };
        let r = pen_frames(&down, &PenState::default(), &SCREEN);
        assert_eq!(r.len(), 2);
        assert!(has(
            info(&r[0]).pointerFlags,
            POINTER_FLAG_UP | POINTER_FLAG_INRANGE
        ));
        assert_eq!(info(&r[1]).pointerFlags, POINTER_FLAG_UPDATE);
        // And one put straight down from away hovers first.
        let r = pen_frames(&PenState::default(), &down, &SCREEN);
        assert_eq!(r.len(), 2);
        assert!(!has(info(&r[0]).pointerFlags, POINTER_FLAG_INCONTACT));
        assert!(has(
            info(&r[1]).pointerFlags,
            POINTER_FLAG_DOWN | POINTER_FLAG_INCONTACT
        ));
    }

    #[test]
    fn barrel_and_eraser_set_the_pens_flags() {
        let hover = PenState {
            at: Some([0.5, 0.5]),
            ..Default::default()
        };
        let barrel = PenState {
            barrel: true,
            ..hover
        };
        let p = pen_info(&pen_frames(&hover, &barrel, &SCREEN)[0]);
        assert_eq!(p.penFlags, PEN_FLAG_BARREL);
        assert!(has(p.pointerInfo.pointerFlags, POINTER_FLAG_SECONDBUTTON));
        assert_eq!(
            p.pointerInfo.ButtonChangeType,
            POINTER_CHANGE_SECONDBUTTON_DOWN
        );

        // Turning to the eraser end leaves range and comes back inverted.
        let eraser = PenState {
            eraser: true,
            ..hover
        };
        let r = pen_frames(&hover, &eraser, &SCREEN);
        assert_eq!(r.len(), 2);
        assert_eq!(info(&r[0]).pointerFlags, POINTER_FLAG_UPDATE);
        assert_eq!(pen_info(&r[1]).penFlags, PEN_FLAG_INVERTED);
        let erasing = PenState {
            touching: true,
            pressure: 1.0,
            ..eraser
        };
        let p = pen_info(&pen_frames(&eraser, &erasing, &SCREEN)[0]);
        assert_eq!(p.penFlags, PEN_FLAG_INVERTED | PEN_FLAG_ERASER);
        assert_eq!(p.pressure, 1024);
    }

    #[test]
    fn a_held_contact_is_an_update_in_every_frame() {
        let mut held = [None; MAX_TOUCHES];
        held[1] = Some([0.5, 0.5]);
        let r = touch_frame(&held, &held, &SCREEN);
        assert!(has(
            info(&r[0]).pointerFlags,
            POINTER_FLAG_UPDATE | POINTER_FLAG_INCONTACT
        ));
        let pen = PenState {
            at: Some([0.5, 0.5]),
            touching: true,
            pressure: 0.5,
            ..Default::default()
        };
        let r = pen_frames(&pen, &pen, &SCREEN);
        assert_eq!(r.len(), 1);
        assert!(has(
            info(&r[0]).pointerFlags,
            POINTER_FLAG_UPDATE | POINTER_FLAG_INCONTACT
        ));
        assert_eq!(info(&r[0]).ButtonChangeType, POINTER_CHANGE_NONE);
    }
}
