//! `--via usb`: standard USB devices on a host controller of our own, made with
//! `IOUSBHostControllerInterface` (IOUSBHost.framework, macOS 10.15+). macOS's USB stack
//! (IOUSBHostFamily) drives the controller as it drives an xHCI one: it powers the port,
//! resets it, creates the device and its endpoints, and sends transfers. So macOS enumerates
//! the device itself, and binds its own class drivers, as vhci-hcd lets Linux do.
//!
//! The device is the [`UsbFunction`] the other OSes' `usb` backends serve. Each plugged device
//! gets a controller with one root port. The kernel talks to it in 16-byte
//! `IOUSBHostCIMessage`s (IOUSBHostControllerInterfaceDefinitions.h): commands to the command
//! handler, each answered through the state machine Apple provides for its controller, port,
//! device or endpoint; and transfers, which a doorbell says are waiting on an endpoint's ring.
//! A ring's messages point at buffers in this process. A control transfer is a setup message,
//! a normal message for its data stage if it has one, and a status message; a bulk or
//! interrupt transfer is a normal message.
//!
//! An IN transfer with no data yet waits, as a device NAKs: the pump looks at the endpoint
//! again whenever the function says it has something, as [`agent_hardware_usb::serve`] does.
//! Isochronous transfers are not served, so cameras and audio devices stay on their own
//! backends (`cmio`, `hal`).
//!
//! macOS opens the controller only for a process signed with the
//! `com.apple.developer.usb.host-controller-interface` entitlement, which Apple grants on
//! request, in a provisioning profile. Without it the controller is refused with
//! kIOReturnNotOpen (seen on macOS 27.2.1 with SIP on), and `status` says the backend is
//! unavailable and why.
#![allow(non_upper_case_globals)]

use agent_hardware_core::{
    Backend, BackendStatus, Device, DeviceKind, Error, ErrorCode, InputEvent, PlugSpec, Result,
    SecurityKey, State, Via,
};
use agent_hardware_usb::{ControlReply, Function, Setup, Speed, UsbFunction};
use block2::RcBlock;
use objc2::encode::{Encode, Encoding, RefEncode};
use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// The entitlement IOUSBHostControllerInterface requires.
pub const ENTITLEMENT: &str = "com.apple.developer.usb.host-controller-interface";
/// How often the pump looks at its stop flag, and at waiting IN transfers, while the function
/// says nothing.
const PUMP_IDLE: Duration = Duration::from_millis(100);
/// How often the controller tells the kernel which frame the bus is on. usbip-macos sends one
/// each 100 ms; the header asks for them "periodically".
const FRAME_UPDATE: Duration = Duration::from_millis(100);
/// How long unplug waits for macOS to let go of the device after its port is disconnected.
const DISCONNECT_WAIT: Duration = Duration::from_secs(2);
/// The one root port of each controller.
const PORT: usize = 1;

#[link(name = "IOUSBHost", kind = "framework")]
extern "C" {}

extern "C" {
    fn mach_absolute_time() -> u64;
    fn mach_timebase_info(info: *mut MachTimebaseInfo) -> i32;
}

/// `IOUSBHostCIMessage`: a capability, command, transfer or event, as the kernel and the
/// controller exchange them.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Message {
    control: u32,
    data0: u32,
    data1: u64,
}

// SAFETY: the layout of IOUSBHostCIMessage: two uint32_t and a uint64_t.
unsafe impl Encode for Message {
    const ENCODING: Encoding = Encoding::Struct(
        "IOUSBHostCIMessage",
        &[u32::ENCODING, u32::ENCODING, u64::ENCODING],
    );
}
unsafe impl RefEncode for Message {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Self::ENCODING);
}

// IOUSBHostControllerInterfaceDefinitions.h: the fields of a message's control word.
const CONTROL_TYPE: u32 = 0x3F;
const CONTROL_STATUS_SHIFT: u32 = 8;
const CONTROL_STATUS: u32 = 0xF << CONTROL_STATUS_SHIFT;
const CONTROL_NO_RESPONSE: u32 = 1 << 14;
const CONTROL_VALID: u32 = 1 << 15;
/// The port count, in a controller capabilities message; the port number, in a port's.
const CAPABILITIES_PORT_SHIFT: u32 = 16;
/// A normal transfer's length, in its data0.
const TRANSFER_LENGTH: u32 = 0x0FFF_FFFF;

// IOUSBHostCIMessageType.
const TYPE_CONTROLLER_CAPABILITIES: u32 = 0x00;
const TYPE_PORT_CAPABILITIES: u32 = 0x01;
const TYPE_CONTROLLER_POWER_ON: u32 = 0x10;
const TYPE_CONTROLLER_FRAME_NUMBER: u32 = 0x14;
const TYPE_PORT_POWER_ON: u32 = 0x18;
const TYPE_PORT_POWER_OFF: u32 = 0x19;
const TYPE_PORT_RESUME: u32 = 0x1A;
const TYPE_PORT_SUSPEND: u32 = 0x1B;
const TYPE_PORT_RESET: u32 = 0x1C;
const TYPE_PORT_DISABLE: u32 = 0x1D;
const TYPE_PORT_STATUS: u32 = 0x1E;
const TYPE_DEVICE_CREATE: u32 = 0x20;
const TYPE_DEVICE_DESTROY: u32 = 0x21;
const TYPE_DEVICE_UPDATE: u32 = 0x24;
const TYPE_ENDPOINT_CREATE: u32 = 0x28;
const TYPE_ENDPOINT_DESTROY: u32 = 0x29;
const TYPE_ENDPOINT_RESET: u32 = 0x2D;
const TYPE_ENDPOINT_SET_NEXT_TRANSFER: u32 = 0x2E;
const TYPE_SETUP_TRANSFER: u32 = 0x38;
const TYPE_NORMAL_TRANSFER: u32 = 0x39;
const TYPE_STATUS_TRANSFER: u32 = 0x3A;
const TYPE_ISOCHRONOUS_TRANSFER: u32 = 0x3B;

// IOUSBHostCIMessageStatus. The enums are C `int`s, as the methods that take them are typed:
// objc2 checks each message's types in debug builds, and panics on a mismatch.
type CiEnum = std::ffi::c_int;
const STATUS_SUCCESS: CiEnum = 1;
const STATUS_NO_RESOURCES: CiEnum = 6;
const STATUS_STALL: CiEnum = 11;
const STATUS_ERROR: CiEnum = 13;

// IOUSBHostCILinkState and IOUSBHostCIDeviceSpeed (kIOUSBHostConnectionSpeed*).
const LINK_U0: CiEnum = 0;
const LINK_U3: CiEnum = 3;
const LINK_DISABLED: CiEnum = 4;
const SPEED_FULL: CiEnum = 1;
const SPEED_HIGH: CiEnum = 3;

// IOUSBHostCIEndpointState and IOUSBHostCIControllerState.
const ENDPOINT_ACTIVE: CiEnum = 3;
const CONTROLLER_ACTIVE: CiEnum = 2;

/// The controller's capabilities: one port, a 2-second command timeout (1 = 2^1 s), and 4 ms
/// to hand a transfer to the device (2 = 2^2 ms), as Apple's header example has it.
fn capabilities() -> [Message; 2] {
    let valid = CONTROL_NO_RESPONSE | CONTROL_VALID;
    [
        Message {
            control: TYPE_CONTROLLER_CAPABILITIES | valid | (1 << CAPABILITIES_PORT_SHIFT),
            data0: 1 | (2 << 4),
            data1: 0,
        },
        // Connector type 0 (ACPI type A), 500 mA in 8 mA units.
        Message {
            control: TYPE_PORT_CAPABILITIES | valid | ((PORT as u32) << CAPABILITIES_PORT_SHIFT),
            data0: 500 / 8,
            data1: 0,
        },
    ]
}

fn kind_of(message: &Message) -> u32 {
    message.control & CONTROL_TYPE
}

/// The device address in a command's or a doorbell's low byte, and the endpoint address in
/// the next.
fn selector(word: u32) -> (u8, u8) {
    (word as u8, (word >> 8) as u8)
}

/// The SETUP packet a setup message carries in data1, in wire order (USB 2.0 § 9.3).
fn setup_of(message: &Message) -> Setup {
    Setup::parse(message.data1.to_le_bytes())
}

/// Whether this process is signed with [`ENTITLEMENT`].
fn entitled() -> bool {
    crate::cf::entitled(ENTITLEMENT)
}

fn unentitled() -> String {
    format!(
        "this agent-hardware is not signed with the {ENTITLEMENT} entitlement, without which macOS opens no USB host controller \
         of a process's own; Apple grants it on request, in a provisioning profile, so the binary must be in an app bundle signed with one"
    )
}

pub struct UsbHostBackend;

impl Backend for UsbHostBackend {
    fn via(&self) -> Via {
        Via::Usb
    }

    /// The kinds served so far: a gamepad (every model whose USB protocol needs no
    /// isochronous endpoint) and a USB stick. The others' functions would enumerate too,
    /// but are not offered until macOS is seen binding them.
    fn kinds(&self) -> &'static [DeviceKind] {
        &[DeviceKind::Gamepad, DeviceKind::Storage]
    }

    fn status(&self) -> BackendStatus {
        let available = entitled();
        BackendStatus {
            via: Via::Usb,
            available,
            kinds: self.kinds().to_vec(),
            reason: (!available).then(unentitled),
            fix: None,
        }
    }

    fn battery(&self, kind: DeviceKind) -> bool {
        kind.carries_battery()
    }

    /// Written to the header before Apple granted the entitlement: no Mac has enumerated a
    /// device of this backend yet. So `auto` keeps the backends that are known to work.
    fn caveat(&self, kind: DeviceKind) -> Option<String> {
        let untested = "not yet seen working: no Mac has enumerated a device on agent-hardware's USB host controller, which was \
                        written before Apple granted the entitlement it needs";
        match kind {
            DeviceKind::Gamepad => Some(format!(
                "{untested}; macOS binds its HID driver to a HID gamepad, but whether it binds an Xbox pad's USB protocol (GIP, or \
                 the Xbox 360's) is not known"
            )),
            DeviceKind::Storage => Some(format!(
                "{untested}; unplug ejects the disk first, by force, as diskimage does"
            )),
            DeviceKind::Keyboard
            | DeviceKind::Mouse
            | DeviceKind::Camera
            | DeviceKind::Microphone
            | DeviceKind::Speaker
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
            | DeviceKind::Network
            | DeviceKind::Bluetooth
            | DeviceKind::Ble => None,
        }
    }

    fn plug(&self, spec: &PlugSpec) -> Result<Box<dyn Device>> {
        if !entitled() {
            return Err(Error::new(ErrorCode::BackendUnavailable, unentitled()));
        }
        let (function, speed) = UsbFunction::new(spec)?;
        let speed = match speed {
            Speed::Full => SPEED_FULL,
            Speed::High => SPEED_HIGH,
        };
        let served = function.function();
        let shared = Arc::new(Shared {
            function: Arc::clone(&served),
            speed,
            state: Mutex::new(Controller::default()),
            clock: Clock::start(),
            lost: Mutex::new(None),
        });
        let controller = create(&shared)?;
        live().push((controller.address(), Arc::downgrade(&shared)));
        let stop = Arc::new(AtomicBool::new(false));
        let frames = Frames(controller.0.clone());
        let held: Held = Arc::new(Mutex::new(Some(controller)));
        let pump = {
            let (shared, stop, held) = (Arc::clone(&shared), Arc::clone(&stop), Arc::clone(&held));
            std::thread::Builder::new()
                .name(format!("usbhost {}", spec.id))
                .spawn(move || pump(&shared, &frames, &held, &stop))
                .map_err(|e| Error::from_io("starting the USB thread", &e))?
        };
        let device = UsbHostDevice {
            function,
            kind: spec.kind,
            serial: spec.serial.clone(),
            shared,
            controller: held,
            stop,
            pump: Mutex::new(Some(pump)),
        };
        // macOS enumerates the device once the port is powered; a USB stick's disk comes
        // after its driver has read the capacity.
        let limit = Duration::from_secs(if spec.kind == DeviceKind::Storage {
            10
        } else {
            5
        });
        let deadline = Instant::now() + limit;
        while !device.function.configured() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(25));
        }
        if !device.function.configured() {
            let _ = device.unplug();
            return Err(Error::internal(
                "macOS did not configure the device on agent-hardware's USB host controller",
            ));
        }
        Ok(Box::new(device))
    }
}

/// What the command and doorbell handlers and the pump share. Apple's state machines are
/// not documented as thread-safe, so every call into them is made holding `state`.
struct Shared {
    function: Arc<dyn Function>,
    /// The device's IOUSBHostCIDeviceSpeed.
    speed: CiEnum,
    state: Mutex<Controller>,
    /// The bus's frame clock.
    clock: Clock,
    /// Why macOS took the controller down, once it has.
    lost: Mutex<Option<String>>,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, Controller> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn lost(&self) -> Option<String> {
        self.lost.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// The controllers this process has open, by the address of their
/// IOUSBHostControllerInterface, for the interest callback, which says only which controller
/// a message is about.
type Live = Vec<(usize, Weak<Shared>)>;

fn live() -> MutexGuard<'static, Live> {
    static LIVE: Mutex<Live> = Mutex::new(Vec::new());
    LIVE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Stop routing the interest callback's messages to a controller about to be destroyed: a
/// controller made later may get its address.
fn forget(address: usize) {
    live().retain(|(at, s)| *at != address && s.strong_count() > 0);
}

// IOUSBHostFamilyDefinitions.h and IOMessage.h: iokit_usbhost_msg(0x02) and
// iokit_common_msg(0x010).
const kUSBHostMessageControllerException: u32 = 0xE000_5002;
const kIOMessageServiceIsTerminated: u32 = 0xE000_0010;

/// IOUSBHostCIExceptionType, as the header describes each.
fn exception(kind: usize) -> &'static str {
    match kind {
        1 => "its capabilities were invalid",
        2 => "the kernel service is terminating",
        3 => "too many concurrent command reads",
        4 => "the kernel could not send it a command",
        5 => "a command timed out",
        6 => "a critical command failed",
        7 => "it sent an invalid interrupt message",
        8 => "the kernel could not keep up with its interrupt messages",
        9 => "too many concurrent doorbell reads",
        10 => "it could not keep up with the kernel's doorbells",
        11 => "it sent an invalid message in answer to a command or transfer",
        12 => "it sent an invalid frame update",
        _ => "an unknown failure",
    }
}

/// The interest callback: the kernel says a controller failed (kUSBHostMessageControllerException,
/// with the IOUSBHostCIExceptionType as the argument) or went. The header says the refCon is
/// the controller, which must then be destroyed; the device is marked lost, and the pump
/// destroys it.
unsafe extern "C" fn interest(
    refcon: *mut c_void,
    _service: u32,
    message: u32,
    argument: *mut c_void,
) {
    let reason = match message {
        kUSBHostMessageControllerException => format!(
            "macOS took down agent-hardware's USB host controller: {}",
            exception(argument as usize)
        ),
        kIOMessageServiceIsTerminated => {
            "macOS removed agent-hardware's USB host controller".to_string()
        }
        _ => return,
    };
    let found = live()
        .iter()
        .find(|(at, _)| *at == refcon as usize)
        .and_then(|(_, s)| s.upgrade());
    if let Some(shared) = found {
        let mut lost = shared.lost.lock().unwrap_or_else(|e| e.into_inner());
        lost.get_or_insert(reason);
        shared.function.ready().notify_one();
    }
}

#[derive(Default)]
struct Controller {
    /// IOUSBHostCIDeviceStateMachines, by the address each was given.
    devices: BTreeMap<u8, Retained<AnyObject>>,
    /// IOUSBHostCIEndpointStateMachines, by device address and endpoint address.
    endpoints: BTreeMap<(u8, u8), Endpoint>,
    /// The last frame number given to the kernel.
    frame: Option<u64>,
}

// SAFETY: the state machines are Objective-C objects that may be used from any thread; every
// call into them is made holding the mutex around this.
unsafe impl Send for Controller {}

impl Controller {
    /// The frame the bus is on, and the mach_absolute_time() at which it began, if the bus
    /// has moved on since the last one given. The kernel measures each 1 ms frame from these
    /// pairs, allows it 1% (IOUSBHostCIControllerStateMachine.h), and takes the controller
    /// down beyond that, or on a frame given twice (usbip-macos's finding).
    fn frame(&mut self, clock: &Clock) -> Option<(u64, u64)> {
        let (frame, began) = clock.now();
        if self.frame == Some(frame) {
            return None;
        }
        self.frame = Some(frame);
        Some((frame, began))
    }

    /// A frame not given before, waiting for the next if the last was this one: a frame
    /// number command must be answered with one.
    fn new_frame(&mut self, clock: &Clock) -> (u64, u64) {
        loop {
            if let Some(pair) = self.frame(clock) {
                return pair;
            }
            std::thread::sleep(Duration::from_micros(100));
        }
    }
}

/// The bus's frame clock: 1 ms frames counted from when the controller started, in
/// mach_absolute_time() ticks.
struct Clock {
    origin: u64,
    numer: u64,
    denom: u64,
}

#[repr(C)]
struct MachTimebaseInfo {
    numer: u32,
    denom: u32,
}

impl Clock {
    fn start() -> Clock {
        let mut info = MachTimebaseInfo { numer: 0, denom: 0 };
        // SAFETY: fills the struct it is given.
        unsafe { mach_timebase_info(&mut info) };
        Clock::at(
            mach_now(),
            u64::from(info.numer.max(1)),
            u64::from(info.denom.max(1)),
        )
    }

    fn at(origin: u64, numer: u64, denom: u64) -> Clock {
        Clock {
            origin,
            numer,
            denom,
        }
    }

    fn now(&self) -> (u64, u64) {
        self.frame_at(mach_now())
    }

    /// The frame `ticks` falls in, and the ticks at which that frame began.
    fn frame_at(&self, ticks: u64) -> (u64, u64) {
        let elapsed = u128::from(ticks.saturating_sub(self.origin));
        let (numer, denom) = (u128::from(self.numer), u128::from(self.denom));
        let frame = elapsed * numer / denom / 1_000_000;
        let began = self.origin as u128 + (frame * 1_000_000 * denom).div_ceil(numer);
        (frame as u64, began as u64)
    }
}

fn mach_now() -> u64 {
    // SAFETY: reads the clock.
    unsafe { mach_absolute_time() }
}

struct Endpoint {
    machine: Retained<AnyObject>,
    /// A control endpoint's transfer in progress.
    setup: Option<Setup>,
    reply: Option<ControlReply>,
}

/// An IOUSBHostControllerInterface, destroyed when dropped.
struct Interface(Retained<AnyObject>);

// SAFETY: IOUSBHostControllerInterface's methods may be called from any thread; its
// handlers run on its own serial queue.
unsafe impl Send for Interface {}
unsafe impl Sync for Interface {}

impl Interface {
    /// The interface's address, as the interest callback's refCon gives it.
    fn address(&self) -> usize {
        Retained::as_ptr(&self.0) as usize
    }
}

impl Drop for Interface {
    fn drop(&mut self) {
        // SAFETY: destroy ends the kernel session; the object is released after.
        unsafe {
            let _: () = msg_send![&*self.0, destroy];
        }
    }
}

type CommandBlock = RcBlock<dyn Fn(*mut AnyObject, Message)>;
type DoorbellBlock = RcBlock<dyn Fn(*mut AnyObject, *mut u32, u32)>;
type InterestCallback = Option<unsafe extern "C" fn(*mut c_void, u32, u32, *mut c_void)>;

/// Open a controller whose handlers serve `shared`.
fn create(shared: &Arc<Shared>) -> Result<Interface> {
    let class = AnyClass::get(c"IOUSBHostControllerInterface").ok_or_else(|| {
        Error::new(
            ErrorCode::BackendUnavailable,
            "this macOS has no IOUSBHostControllerInterface (it begins in macOS 10.15)",
        )
    })?;
    let caps = capabilities();
    let commands: CommandBlock = {
        let shared = Arc::clone(shared);
        RcBlock::new(move |controller: *mut AnyObject, command: Message| {
            // SAFETY: the kernel calls with the controller it made, alive for the call.
            if let Some(controller) = unsafe { controller.as_ref() } {
                on_command(&shared, controller, &command);
            }
        })
    };
    let doorbells: DoorbellBlock = {
        let shared = Arc::clone(shared);
        RcBlock::new(
            move |_controller: *mut AnyObject, bells: *mut u32, count: u32| {
                if bells.is_null() {
                    return;
                }
                // SAFETY: `count` doorbells, valid for the call.
                let bells = unsafe { std::slice::from_raw_parts(bells, count as usize) };
                on_doorbells(&shared, bells);
            },
        )
    };
    // SAFETY: the capabilities are copied into an NSData; the blocks are copied by the
    // interface, which keeps them until it is destroyed.
    unsafe {
        let data: Retained<AnyObject> = msg_send![objc2::class!(NSData), dataWithBytes: caps.as_ptr().cast::<c_void>(), length: std::mem::size_of_val(&caps)];
        let mut error: *mut AnyObject = std::ptr::null_mut();
        let handler: InterestCallback = Some(interest);
        let allocated: *mut AnyObject = msg_send![class, alloc];
        let controller: *mut AnyObject = msg_send![
            allocated,
            initWithCapabilities: &*data,
            queue: std::ptr::null_mut::<AnyObject>(),
            interruptRateHz: 0usize,
            error: &mut error,
            commandHandler: &*commands,
            doorbellHandler: &*doorbells,
            interestHandler: handler
        ];
        match Retained::from_raw(controller) {
            Some(controller) => Ok(Interface(controller)),
            None => Err(refused(error)),
        }
    }
}

/// The error an init returned: kIOReturnNotOpen is the missing entitlement.
fn refused(error: *mut AnyObject) -> Error {
    const kIOReturnNotOpen: isize = 0xE000_02CD_u32 as i32 as isize;
    // SAFETY: an autoreleased NSError or NULL.
    let Some(error) = (unsafe { error.as_ref() }) else {
        return Error::internal("macOS opened no USB host controller, and said not why");
    };
    // SAFETY: NSError's code.
    let code: isize = unsafe { msg_send![error, code] };
    if code == kIOReturnNotOpen {
        return Error::new(ErrorCode::BackendUnavailable, unentitled());
    }
    Error::internal(format!(
        "opening a USB host controller: {}",
        crate::sysext::describe(error)
    ))
}

/// Answer one command, through the state machine it belongs to (the handling the header
/// prescribes for each command type).
fn on_command(shared: &Shared, controller: &AnyObject, command: &Message) {
    let mut state = shared.state();
    match kind_of(command) {
        TYPE_CONTROLLER_POWER_ON..=TYPE_CONTROLLER_FRAME_NUMBER => {
            controller_command(shared, &mut state, controller, command)
        }
        TYPE_PORT_POWER_ON..=TYPE_PORT_STATUS => port_command(shared, controller, command),
        TYPE_DEVICE_CREATE => device_create(&mut state, controller, command),
        TYPE_DEVICE_DESTROY..=TYPE_DEVICE_UPDATE => {
            let (address, _) = selector(command.data0);
            let Some(machine) = state.devices.get(&address).cloned() else {
                return fail(controller, command, STATUS_ERROR);
            };
            if answer(controller, &machine, command, STATUS_SUCCESS)
                && kind_of(command) == TYPE_DEVICE_DESTROY
            {
                state.devices.remove(&address);
                state.endpoints.retain(|(device, _), _| *device != address);
            }
        }
        TYPE_ENDPOINT_CREATE => endpoint_create(&mut state, controller, command),
        TYPE_ENDPOINT_DESTROY..=TYPE_ENDPOINT_SET_NEXT_TRANSFER => {
            let key = selector(command.data0);
            let Some(endpoint) = state.endpoints.get_mut(&key) else {
                return fail(controller, command, STATUS_ERROR);
            };
            if matches!(
                kind_of(command),
                TYPE_ENDPOINT_RESET | TYPE_ENDPOINT_SET_NEXT_TRANSFER
            ) {
                // A halted or rewound control endpoint starts its next transfer afresh.
                endpoint.setup = None;
                endpoint.reply = None;
            }
            let machine = endpoint.machine.clone();
            if answer(controller, &machine, command, STATUS_SUCCESS)
                && kind_of(command) == TYPE_ENDPOINT_DESTROY
            {
                state.endpoints.remove(&key);
            }
        }
        _ => fail(controller, command, STATUS_ERROR),
    }
}

/// Whether `machine`, an IOUSBHostCI*StateMachine, takes `command` in its state.
fn inspect(machine: &AnyObject, command: &Message) -> bool {
    // SAFETY: a state machine and a message valid for the call.
    unsafe {
        let mut error: *mut AnyObject = std::ptr::null_mut();
        let ok: Bool =
            msg_send![machine, inspectCommand: command as *const Message, error: &mut error];
        ok.as_bool()
    }
}

/// Answer `command` with `status` through `machine`, or, where the machine sends no answer
/// (the header promises one only for a command it took), with an interrupt of our own: the
/// kernel waits for an answer to every command, and takes the controller down when one
/// times out.
fn reply(controller: &AnyObject, machine: &AnyObject, command: &Message, status: CiEnum) -> bool {
    // SAFETY: a state machine and a message valid for the call.
    let sent: Bool = unsafe {
        let mut error: *mut AnyObject = std::ptr::null_mut();
        msg_send![machine, respondToCommand: command as *const Message, status: status, error: &mut error]
    };
    if !sent.as_bool() {
        fail(controller, command, STATUS_ERROR);
    }
    sent.as_bool() && status == STATUS_SUCCESS
}

/// Answer `command` through `machine`: with `status` if the machine takes it, with an error
/// if not. Whether it was taken and answered with success.
fn answer(controller: &AnyObject, machine: &AnyObject, command: &Message, status: CiEnum) -> bool {
    if !inspect(machine, command) {
        reply(controller, machine, command, STATUS_ERROR);
        return false;
    }
    reply(controller, machine, command, status)
}

/// Answer a command no state machine took, as the header says to: with an interrupt
/// carrying the command back with its status.
fn fail(controller: &AnyObject, command: &Message, status: CiEnum) {
    let reply = Message {
        control: (command.control & !(CONTROL_STATUS | CONTROL_NO_RESPONSE))
            | CONTROL_VALID
            | ((status as u32) << CONTROL_STATUS_SHIFT),
        ..*command
    };
    // SAFETY: a message valid for the call, which copies it.
    unsafe {
        let mut error: *mut AnyObject = std::ptr::null_mut();
        let _: Bool =
            msg_send![controller, enqueueInterrupt: &reply as *const Message, error: &mut error];
    }
}

fn controller_command(
    shared: &Shared,
    state: &mut Controller,
    controller: &AnyObject,
    command: &Message,
) {
    // SAFETY: the controller's own state machine, alive as long as the controller.
    unsafe {
        let machine: *mut AnyObject = msg_send![controller, controllerStateMachine];
        let Some(machine) = machine.as_ref() else {
            return;
        };
        if kind_of(command) != TYPE_CONTROLLER_FRAME_NUMBER {
            answer(controller, machine, command, STATUS_SUCCESS);
            return;
        }
        if !inspect(machine, command) {
            reply(controller, machine, command, STATUS_ERROR);
            return;
        }
        let (frame, timestamp) = state.new_frame(&shared.clock);
        let mut error: *mut AnyObject = std::ptr::null_mut();
        let sent: Bool = msg_send![machine, respondToCommand: command as *const Message, status: STATUS_SUCCESS, frame: frame, timestamp: timestamp, error: &mut error];
        if !sent.as_bool() {
            fail(controller, command, STATUS_ERROR);
        }
    }
}

/// Power, reset, suspend and resume the port. The device is connected as soon as the port
/// has power, and its link is in U0 once the port is reset or resumed.
fn port_command(shared: &Shared, controller: &AnyObject, command: &Message) {
    // SAFETY: the port's state machine, owned by the controller.
    unsafe {
        let mut error: *mut AnyObject = std::ptr::null_mut();
        let port: *mut AnyObject = msg_send![controller, getPortStateMachineForCommand: command as *const Message, error: &mut error];
        let Some(port) = port.as_ref() else {
            return fail(controller, command, STATUS_ERROR);
        };
        if !inspect(port, command) {
            reply(controller, port, command, STATUS_ERROR);
            return;
        }
        let link = |state: CiEnum| {
            let mut error: *mut AnyObject = std::ptr::null_mut();
            let _: Bool = msg_send![port, updateLinkState: state, speed: shared.speed, inhibitLinkStateChange: Bool::NO, error: &mut error];
        };
        let kind = kind_of(command);
        match kind {
            TYPE_PORT_POWER_ON => {
                let _: () = msg_send![port, setPowered: Bool::YES];
            }
            TYPE_PORT_POWER_OFF => {
                let _: () = msg_send![port, setPowered: Bool::NO];
            }
            TYPE_PORT_RESET | TYPE_PORT_RESUME => link(LINK_U0),
            // A question: the header asks for the link's conditions to be captured, as they
            // are, before the answer. Moving it to U0 would wake a port the kernel suspended.
            TYPE_PORT_STATUS => {
                let current: CiEnum = msg_send![port, linkState];
                link(current);
            }
            TYPE_PORT_SUSPEND => link(LINK_U3),
            TYPE_PORT_DISABLE => link(LINK_DISABLED),
            _ => {}
        }
        reply(controller, port, command, STATUS_SUCCESS);
        if kind == TYPE_PORT_POWER_ON {
            // Plugged in: the port reports a connect change, and the kernel resets it.
            let _: () = msg_send![port, setConnected: Bool::YES];
            link(LINK_U0);
        }
    }
}

/// Make a device, giving it the lowest free address.
fn device_create(state: &mut Controller, controller: &AnyObject, command: &Message) {
    let Some(address) = (1..=127u8).find(|a| !state.devices.contains_key(a)) else {
        return fail(controller, command, STATUS_NO_RESOURCES);
    };
    // SAFETY: a new state machine for the command, kept in `devices`.
    unsafe {
        let Some(class) = AnyClass::get(c"IOUSBHostCIDeviceStateMachine") else {
            return fail(controller, command, STATUS_ERROR);
        };
        let mut error: *mut AnyObject = std::ptr::null_mut();
        let allocated: *mut AnyObject = msg_send![class, alloc];
        let machine: *mut AnyObject = msg_send![allocated, initWithInterface: controller, command: command as *const Message, error: &mut error];
        let Some(machine) = Retained::from_raw(machine) else {
            return fail(controller, command, STATUS_NO_RESOURCES);
        };
        let ok: Bool = msg_send![&*machine, respondToCommand: command as *const Message, status: STATUS_SUCCESS, deviceAddress: address as usize, error: &mut error];
        if !ok.as_bool() {
            return fail(controller, command, STATUS_ERROR);
        }
        state.devices.insert(address, machine);
    }
}

fn endpoint_create(state: &mut Controller, controller: &AnyObject, command: &Message) {
    // SAFETY: a new state machine for the command, kept in `endpoints`.
    unsafe {
        let Some(class) = AnyClass::get(c"IOUSBHostCIEndpointStateMachine") else {
            return fail(controller, command, STATUS_ERROR);
        };
        let mut error: *mut AnyObject = std::ptr::null_mut();
        let allocated: *mut AnyObject = msg_send![class, alloc];
        let machine: *mut AnyObject = msg_send![allocated, initWithInterface: controller, command: command as *const Message, error: &mut error];
        let Some(machine) = Retained::from_raw(machine) else {
            return fail(controller, command, STATUS_NO_RESOURCES);
        };
        if !reply(controller, &machine, command, STATUS_SUCCESS) {
            return;
        }
        state.endpoints.insert(
            selector(command.data0),
            Endpoint {
                machine,
                setup: None,
                reply: None,
            },
        );
    }
}

fn on_doorbells(shared: &Shared, bells: &[u32]) {
    let mut state = shared.state();
    for &bell in bells {
        let key = selector(bell);
        let Some(endpoint) = state.endpoints.get_mut(&key) else {
            continue;
        };
        // SAFETY: the endpoint's state machine.
        let taken: Bool = unsafe {
            let mut error: *mut AnyObject = std::ptr::null_mut();
            msg_send![&*endpoint.machine, processDoorbell: bell, error: &mut error]
        };
        if taken.as_bool() {
            service(&*shared.function, key.1, endpoint);
        }
    }
}

/// Serve the endpoint's ring until it is empty, or an IN transfer waits for data.
fn service(function: &dyn Function, address: u8, endpoint: &mut Endpoint) {
    let number = u32::from(address & 0x0F);
    let dir_in = address & 0x80 != 0;
    loop {
        // SAFETY: the state machine's current message, valid while the endpoint is active;
        // its buffer is this process's memory, of the length the message gives.
        unsafe {
            let active: CiEnum = msg_send![&*endpoint.machine, endpointState];
            if active != ENDPOINT_ACTIVE {
                return;
            }
            let message: *const Message = msg_send![&*endpoint.machine, currentTransferMessage];
            let Some(message) = message.as_ref() else {
                return;
            };
            if message.control & CONTROL_VALID == 0 {
                return;
            }
            let length = (message.data0 & TRANSFER_LENGTH) as usize;
            let buffer = message.data1 as *mut u8;
            let (status, done) = match kind_of(message) {
                TYPE_SETUP_TRANSFER => {
                    let setup = setup_of(message);
                    endpoint.setup = Some(setup);
                    // A request with no data to send is answered now; one that sends data,
                    // when the data stage brings it.
                    let host_sends = setup.request_type & 0x80 == 0 && setup.length > 0;
                    endpoint.reply = (!host_sends).then(|| function.control(setup, &[]));
                    (STATUS_SUCCESS, 0)
                }
                TYPE_NORMAL_TRANSFER if number == 0 => {
                    let Some(setup) = endpoint.setup else {
                        complete(endpoint, message, STATUS_ERROR, 0);
                        return;
                    };
                    if setup.request_type & 0x80 == 0 {
                        let data = if buffer.is_null() {
                            &[][..]
                        } else {
                            std::slice::from_raw_parts(buffer, length)
                        };
                        let reply = function.control(setup, data);
                        let status = if reply == ControlReply::Stall {
                            STATUS_STALL
                        } else {
                            STATUS_SUCCESS
                        };
                        endpoint.reply = Some(reply);
                        (status, length)
                    } else {
                        match endpoint.reply.as_ref() {
                            Some(ControlReply::Data(data)) => {
                                let n = data.len().min(length);
                                if n > 0 && !buffer.is_null() {
                                    std::ptr::copy_nonoverlapping(data.as_ptr(), buffer, n);
                                }
                                (STATUS_SUCCESS, n)
                            }
                            Some(ControlReply::Ack) => (STATUS_SUCCESS, 0),
                            Some(ControlReply::Stall) | None => (STATUS_STALL, 0),
                        }
                    }
                }
                TYPE_STATUS_TRANSFER => {
                    let status = match endpoint.reply.take() {
                        Some(ControlReply::Data(_) | ControlReply::Ack) => STATUS_SUCCESS,
                        Some(ControlReply::Stall) | None => STATUS_STALL,
                    };
                    endpoint.setup = None;
                    (status, 0)
                }
                TYPE_NORMAL_TRANSFER if dir_in => {
                    if !function.has_in(number) {
                        (STATUS_STALL, 0)
                    } else {
                        // No data yet: the transfer waits, as a device NAKs.
                        let Some(data) = function.poll_in(number, length) else {
                            return;
                        };
                        let n = data.len().min(length);
                        if n > 0 && !buffer.is_null() {
                            std::ptr::copy_nonoverlapping(data.as_ptr(), buffer, n);
                        }
                        (STATUS_SUCCESS, n)
                    }
                }
                TYPE_NORMAL_TRANSFER => {
                    let data = if buffer.is_null() {
                        &[][..]
                    } else {
                        std::slice::from_raw_parts(buffer, length)
                    };
                    let ok = function.has_out(number) && function.bulk_out(number, data);
                    (if ok { STATUS_SUCCESS } else { STATUS_STALL }, length)
                }
                // Not served: no kind this backend offers has an isochronous endpoint.
                TYPE_ISOCHRONOUS_TRANSFER => (STATUS_ERROR, 0),
                _ => (STATUS_ERROR, 0),
            };
            if !complete(endpoint, message, status, done) {
                return;
            }
        }
    }
}

/// Report a transfer message done, which moves the state machine to the next. A message
/// the kernel wants no completion for (NoResponse) is passed over by the same call.
fn complete(endpoint: &Endpoint, message: &Message, status: CiEnum, length: usize) -> bool {
    // SAFETY: `message` is the state machine's current message.
    unsafe {
        let mut error: *mut AnyObject = std::ptr::null_mut();
        let ok: Bool = msg_send![&*endpoint.machine, enqueueTransferCompletionForMessage: message as *const Message, status: status, transferLength: length, error: &mut error];
        ok.as_bool()
    }
}

/// The controller, as the pump holds it to send frame updates. It does not destroy the
/// controller when dropped: the device's [`Interface`] does.
struct Frames(Retained<AnyObject>);

/// The device's controller, shared by the device and the pump so that either can destroy it:
/// unplug, or the pump once macOS has taken the controller down.
type Held = Arc<Mutex<Option<Interface>>>;

fn take(held: &Held) -> Option<Interface> {
    held.lock().unwrap_or_else(|e| e.into_inner()).take()
}

// SAFETY: as for `Interface`; every call is made holding the shared state.
unsafe impl Send for Frames {}

impl Frames {
    /// Tell the kernel which frame the bus is on, while the controller runs.
    fn update(&self, shared: &Shared) {
        let mut state = shared.state();
        // SAFETY: the controller's own state machine, alive as long as the controller.
        unsafe {
            let machine: *mut AnyObject = msg_send![&*self.0, controllerStateMachine];
            let Some(machine) = machine.as_ref() else {
                return;
            };
            let running: CiEnum = msg_send![machine, controllerState];
            if running != CONTROLLER_ACTIVE {
                return;
            }
            // Skipped while the bus is still on the last frame given.
            let Some((frame, began)) = state.frame(&shared.clock) else {
                return;
            };
            let mut error: *mut AnyObject = std::ptr::null_mut();
            let _: Bool =
                msg_send![machine, enqueueUpdatedFrame: frame, timestamp: began, error: &mut error];
        }
    }
}

/// Serve endpoints whose IN transfers wait, whenever the function has something, tick a
/// function that keeps time of its own, and send the frame updates, until `stop`.
fn pump(shared: &Shared, frames: &Frames, held: &Held, stop: &AtomicBool) {
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
    else {
        return;
    };
    runtime.block_on(async {
        let mut clock = tokio::time::interval(FRAME_UPDATE);
        clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut ticker = shared.function.tick_interval().map(|period| {
            let mut t = tokio::time::interval(period);
            t.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            t
        });
        while !stop.load(Ordering::Acquire) {
            if shared.lost().is_some() {
                // The header says a controller the kernel took down must be destroyed.
                // Taken out first: destroying waits for the handlers, which take `state`.
                if let Some(controller) = take(held) {
                    forget(controller.address());
                }
                return;
            }
            let ready = shared.function.ready().notified();
            tokio::pin!(ready);
            ready.as_mut().enable();
            {
                let mut state = shared.state();
                for (&(_, address), endpoint) in state.endpoints.iter_mut() {
                    if address & 0x80 != 0 {
                        service(&*shared.function, address, endpoint);
                    }
                }
            }
            tokio::select! {
                _ = tokio::time::timeout(PUMP_IDLE, ready) => {}
                _ = clock.tick() => frames.update(shared),
                _ = async { ticker.as_mut().expect("guarded").tick().await }, if ticker.is_some() => shared.function.tick(),
            }
        }
    });
}

struct UsbHostDevice {
    function: UsbFunction,
    kind: DeviceKind,
    serial: String,
    shared: Arc<Shared>,
    controller: Held,
    stop: Arc<AtomicBool>,
    pump: Mutex<Option<JoinHandle<()>>>,
}

impl UsbHostDevice {
    fn alive(&self) -> Result<()> {
        match self.shared.lost() {
            Some(reason) => Err(Error::new(ErrorCode::DeviceGone, reason).unsafe_retry()),
            None => Ok(()),
        }
    }

    /// A USB stick's whole disk (`disk6`), found by its serial number.
    fn disk(&self) -> Option<String> {
        if self.kind != DeviceKind::Storage {
            return None;
        }
        crate::cf::usb_disk(&self.serial)
    }
}

impl Device for UsbHostDevice {
    fn send(&self, event: &InputEvent, state: &State) -> Result<()> {
        self.alive()?;
        self.function.send(event, state)
    }

    fn details(&self) -> Value {
        let mut d = self.function.details();
        d["transport"] = json!("IOUSBHostControllerInterface");
        if let Some(reason) = self.shared.lost() {
            d["lost"] = json!(reason);
        }
        // `block_nodes` and `mount_points` as diskimage and Linux give them, so scripts find
        // the files either way.
        if self.kind == DeviceKind::Storage {
            let disk = self.disk();
            let mount = disk.as_deref().and_then(crate::diskimage::mount_point_of);
            d["block_nodes"] = json!(disk.iter().map(|b| format!("/dev/{b}")).collect::<Vec<_>>());
            d["mount_points"] = json!(mount.into_iter().collect::<Vec<_>>());
        }
        d
    }

    fn observed(&self) -> Value {
        self.function.observed()
    }

    fn security_key(&self) -> Option<&dyn SecurityKey> {
        self.function.security_key()
    }

    fn report(&self, state: &State) -> Result<()> {
        self.function.report(state)
    }

    fn unplug(&self) -> Result<()> {
        // A stick is ejected first, so macOS writes out what it holds and does not warn that
        // the disk was pulled out; by force, as diskimage does, so an app that holds a file
        // open there does not keep it.
        if let Some(bsd) = self.disk() {
            let _ = crate::diskimage::detach(&bsd);
        }
        let Some(controller) = take(&self.controller) else {
            self.stop_pump();
            return Ok(());
        };
        forget(controller.address());
        // Pulled out: the port reports a disconnect, and macOS tears the device down
        // (destroying its endpoints and the device) before the controller goes.
        {
            let _state = self.shared.state();
            // SAFETY: the controller's port state machine.
            unsafe {
                let mut error: *mut AnyObject = std::ptr::null_mut();
                let port: *mut AnyObject =
                    msg_send![&*controller.0, getPortStateMachineForPort: PORT, error: &mut error];
                if let Some(port) = port.as_ref() {
                    let _: () = msg_send![port, setConnected: Bool::NO];
                }
            }
        }
        let deadline = Instant::now() + DISCONNECT_WAIT;
        while !self.shared.state().devices.is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(25));
        }
        self.stop_pump();
        drop(controller);
        Ok(())
    }
}

impl UsbHostDevice {
    fn stop_pump(&self) {
        self.stop.store(true, Ordering::Release);
        self.shared.function.ready().notify_one();
        if let Some(pump) = self.pump.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = pump.join();
        }
    }
}

impl Drop for UsbHostDevice {
    fn drop(&mut self) {
        let _ = self.unplug();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_are_sixteen_bytes() {
        assert_eq!(std::mem::size_of::<Message>(), 16);
    }

    #[test]
    fn the_setup_packet_is_data1_in_wire_order() {
        // GET_DESCRIPTOR (device), 18 bytes: 80 06 00 01 00 00 12 00.
        let m = Message {
            control: TYPE_SETUP_TRANSFER | CONTROL_VALID,
            data0: 8,
            data1: u64::from_le_bytes([0x80, 0x06, 0x00, 0x01, 0, 0, 0x12, 0]),
        };
        let s = setup_of(&m);
        assert_eq!(
            (s.request_type, s.request, s.value, s.index, s.length),
            (0x80, 6, 0x0100, 0, 18)
        );
    }

    #[test]
    fn capabilities_offer_one_port() {
        let [controller, port] = capabilities();
        assert_eq!(kind_of(&controller), TYPE_CONTROLLER_CAPABILITIES);
        assert_eq!((controller.control >> CAPABILITIES_PORT_SHIFT) & 0xF, 1);
        assert_eq!(kind_of(&port), TYPE_PORT_CAPABILITIES);
        assert_eq!((port.control >> CAPABILITIES_PORT_SHIFT) & 0xF, PORT as u32);
    }

    #[test]
    fn unsigned_builds_say_why_they_cannot() {
        // Test binaries are not entitled: the backend says so, and the controller macOS
        // refuses comes back as that reason rather than a crash.
        let status = UsbHostBackend.status();
        assert!(!status.available);
        assert!(status.reason.unwrap().contains(ENTITLEMENT));
        let shared = Arc::new(Shared {
            function: agent_hardware_usb::HidDevice::new(
                DeviceKind::Gamepad,
                test_identity(),
                None,
            )
            .expect("a HID kind"),
            speed: SPEED_FULL,
            state: Mutex::new(Controller::default()),
            clock: Clock::start(),
            lost: Mutex::new(None),
        });
        let error = create(&shared)
            .err()
            .expect("an unentitled controller is refused");
        assert_eq!(error.code, ErrorCode::BackendUnavailable);
    }

    #[test]
    fn a_controller_macos_takes_down_is_lost() {
        let shared = Arc::new(Shared {
            function: agent_hardware_usb::HidDevice::new(
                DeviceKind::Gamepad,
                test_identity(),
                None,
            )
            .expect("a HID kind"),
            speed: SPEED_FULL,
            state: Mutex::new(Controller::default()),
            clock: Clock::start(),
            lost: Mutex::new(None),
        });
        // An address no real controller has: a message about another controller is ignored.
        let ours = 0x10usize;
        live().push((ours, Arc::downgrade(&shared)));
        // SAFETY: the callback reads its arguments only as numbers.
        unsafe {
            interest(
                0x20 as *mut c_void,
                0,
                kUSBHostMessageControllerException,
                5 as *mut c_void,
            )
        };
        assert_eq!(shared.lost(), None);
        unsafe {
            interest(
                ours as *mut c_void,
                0,
                kUSBHostMessageControllerException,
                5 as *mut c_void,
            )
        };
        assert_eq!(
            shared.lost().as_deref(),
            Some("macOS took down agent-hardware's USB host controller: a command timed out")
        );
        live().retain(|(at, _)| *at != ours);
    }

    /// Every message the backend sends to the IOUSBHost classes, with the types it sends,
    /// against the types the runtime gives the methods: objc2 checks them in debug builds,
    /// and a mismatch would panic in a callback on IOUSBHost's queue, aborting the daemon.
    #[test]
    fn messages_match_the_runtime_types() {
        use objc2::runtime::Sel;
        type Out = *mut *mut AnyObject;
        type Msg = *const Message;
        let class =
            |name: &std::ffi::CStr| AnyClass::get(name).unwrap_or_else(|| panic!("no {name:?}"));
        let ci = class(c"IOUSBHostControllerInterface");
        let controller = class(c"IOUSBHostCIControllerStateMachine");
        let port = class(c"IOUSBHostCIPortStateMachine");
        let device = class(c"IOUSBHostCIDeviceStateMachine");
        let endpoint = class(c"IOUSBHostCIEndpointStateMachine");
        let sel = |name: &std::ffi::CStr| Sel::register(name);
        let check =
            |cls: &AnyClass,
             name: &std::ffi::CStr,
             result: std::result::Result<(), objc2::runtime::VerificationError>| {
                if let Err(e) = result {
                    panic!(
                        "-[{} {}]: {e}",
                        cls.name().to_string_lossy(),
                        name.to_string_lossy()
                    );
                }
            };
        macro_rules! verify {
            ($cls:expr, $name:literal, ($($a:ty),*), $r:ty) => {
                check($cls, $name, $cls.verify_sel::<($($a,)*), $r>(sel($name)))
            };
        }
        verify!(ci, c"initWithCapabilities:queue:interruptRateHz:error:commandHandler:doorbellHandler:interestHandler:",
            (&AnyObject, *mut AnyObject, usize, Out, &block2::Block<dyn Fn(*mut AnyObject, Message)>,
             &block2::Block<dyn Fn(*mut AnyObject, *mut u32, u32)>, InterestCallback), *mut AnyObject);
        verify!(ci, c"destroy", (), ());
        verify!(ci, c"enqueueInterrupt:error:", (Msg, Out), Bool);
        verify!(ci, c"controllerStateMachine", (), *mut AnyObject);
        verify!(
            ci,
            c"getPortStateMachineForCommand:error:",
            (Msg, Out),
            *mut AnyObject
        );
        verify!(
            ci,
            c"getPortStateMachineForPort:error:",
            (usize, Out),
            *mut AnyObject
        );
        for cls in [controller, port, device, endpoint] {
            verify!(cls, c"inspectCommand:error:", (Msg, Out), Bool);
            verify!(
                cls,
                c"respondToCommand:status:error:",
                (Msg, CiEnum, Out),
                Bool
            );
        }
        verify!(
            controller,
            c"respondToCommand:status:frame:timestamp:error:",
            (Msg, CiEnum, u64, u64, Out),
            Bool
        );
        verify!(
            controller,
            c"enqueueUpdatedFrame:timestamp:error:",
            (u64, u64, Out),
            Bool
        );
        verify!(controller, c"controllerState", (), CiEnum);
        verify!(port, c"setPowered:", (Bool), ());
        verify!(port, c"setConnected:", (Bool), ());
        verify!(port, c"linkState", (), CiEnum);
        verify!(
            port,
            c"updateLinkState:speed:inhibitLinkStateChange:error:",
            (CiEnum, CiEnum, Bool, Out),
            Bool
        );
        verify!(
            device,
            c"initWithInterface:command:error:",
            (&AnyObject, Msg, Out),
            *mut AnyObject
        );
        verify!(
            device,
            c"respondToCommand:status:deviceAddress:error:",
            (Msg, CiEnum, usize, Out),
            Bool
        );
        verify!(
            endpoint,
            c"initWithInterface:command:error:",
            (&AnyObject, Msg, Out),
            *mut AnyObject
        );
        verify!(endpoint, c"processDoorbell:error:", (u32, Out), Bool);
        verify!(endpoint, c"endpointState", (), CiEnum);
        verify!(endpoint, c"currentTransferMessage", (), Msg);
        verify!(
            endpoint,
            c"enqueueTransferCompletionForMessage:status:transferLength:error:",
            (Msg, CiEnum, usize, Out),
            Bool
        );
    }

    #[test]
    fn frames_are_timed_from_their_start() {
        // A 24 MHz timebase (Apple silicon's): 125/3 ns a tick, 24,000 ticks a millisecond.
        let clock = Clock::at(1_000, 125, 3);
        assert_eq!(clock.frame_at(1_000), (0, 1_000));
        // 1.5 ms in: frame 1, which began 1 ms in, not now.
        assert_eq!(clock.frame_at(1_000 + 36_000), (1, 1_000 + 24_000));
        assert_eq!(clock.frame_at(1_000 + 2_400_000), (100, 1_000 + 2_400_000));
        // A nanosecond timebase (Intel Macs).
        assert_eq!(Clock::at(0, 1, 1).frame_at(2_999_999), (2, 2_000_000));
    }

    #[test]
    fn a_frame_is_given_once() {
        let clock = Clock::at(mach_now(), 1, 1);
        let mut state = Controller::default();
        let (first, _) = state.new_frame(&clock);
        // The same frame is not given again: the next is the one after.
        let (next, began) = state.new_frame(&clock);
        assert!(next > first);
        assert_eq!(began, clock.origin + next * 1_000_000);
    }

    fn test_identity() -> agent_hardware_usb::descriptors::Identity {
        agent_hardware_usb::descriptors::Identity {
            vendor_id: 0x1209,
            product_id: 0x0001,
            bcd_device: 0x0100,
            manufacturer: "agent-hardware".into(),
            product: "test".into(),
            serial: "usbhost-test".into(),
        }
    }
}
