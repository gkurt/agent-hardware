//! Serial ports, and GPS receivers writing NMEA 0183, as one end of a com0com null-modem
//! pair (<https://com0com.sourceforge.net>).
//!
//! com0com's signed kernel driver makes pairs of virtual COM ports wired to each other:
//! `CNCA<n>` and `CNCB<n>`, each of which can carry a `COMx` name. The daemon opens the B end
//! and programs open the A end as an ordinary COM port, through the same serial API as real
//! hardware. Bytes move at memory speed; com0com does not emulate the baud rate unless a
//! pair is set up to.
//!
//! The modem lines cross the pair as a null-modem cable wires them, as configured per port
//! in `HKLM\SYSTEM\CurrentControlSet\Services\com0com\Parameters\<port>`: a program's DCD,
//! DSR and RI each follow one of the daemon's outputs (`rdtr`, `rrts`, `rout1`, `rout2`) or a
//! constant, possibly inverted. com0com's defaults tie DCD and DSR to the daemon's DTR and
//! keep RI off, so on a default pair `signal` can raise carrier and DSR only together and
//! never ring; `agent-hardware setup` wires a pair so that each line has an output of its
//! own, and `signal` refuses what the pair's wiring cannot express rather than pretend.
//! Breaks cross the pair; framing, parity and overrun errors cannot be made to.
//!
//! The pair's own wiring tells the daemon what the program did: with the B end's DCD wired to
//! `ropen` (as setup does), the daemon sees when a program opens the port; with its DSR and
//! CTS on `rdtr` and `rrts` (com0com's default), the program's DTR and RTS. The program's
//! baud rate and framing never reach the other end of a pair, so `get` cannot report them.
//!
//! A GPS receiver is the same port with the USB receiver's NMEA epochs
//! ([`agent_hardware_usb::gps::sentences`]) written into it at the top of each second, what
//! the program has not read of the last epoch dropped first, as on the USB receiver.

use crate::sys;
use agent_hardware_core::{
    travel, Backend, BackendStatus, Device, DeviceKind, Error, ErrorCode, Fix, GpsState, Inbox,
    InputEvent, LineEvent, ModemLines, PlugSpec, Result, SerialPort, State, Via, MAX_UNREAD,
};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use windows::core::PCWSTR;
use windows::Win32::Devices::Communication::{
    ClearCommBreak, GetCommModemStatus, SetCommBreak, SetCommState, SetCommTimeouts, SetupComm,
    COMMTIMEOUTS, DCB, MODEM_STATUS_FLAGS, MS_CTS_ON, MS_DSR_ON, MS_RING_ON, MS_RLSD_ON,
};
use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_MODE, OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;

const PARAMETERS: &str = r"SYSTEM\CurrentControlSet\Services\com0com\Parameters";
const INSTALL_FIX: &str = "run `agent-hardware install com0com` from an elevated PowerShell (it downloads the signed 3.0.0.0 build and checks \
     it against pinned hashes), \
     then run `agent-hardware setup` from an elevated PowerShell to add a pair wired for agent-hardware";
/// How long one read waits for the program before the pump looks at the modem lines and its
/// own outbox again.
const READ_WAIT_MS: u32 = 20;

// `IOCTL_SERIAL_GET_MODEM_CONTROL` / `IOCTL_SERIAL_SET_MODEM_CONTROL` (ntddser.h): the
// 16550 modem control register, whose OUT1 and OUT2 bits com0com can wire to the other
// end's DCD, DSR or RI. The Win32 comm API has no call for OUT1 and OUT2. Taken from the
// windows crate rather than written out: CTL_CODE(FILE_DEVICE_SERIAL_PORT, 37 and 38,
// METHOD_BUFFERED, FILE_ANY_ACCESS), 0x1B0094 and 0x1B0098 (25 and 26 are SET_HANDFLOW and
// GET_MODEMSTATUS, which a hand-written pair once sent instead).
use windows::Win32::Devices::SerialCommunication::{
    IOCTL_SERIAL_GET_MODEM_CONTROL, IOCTL_SERIAL_SET_MODEM_CONTROL,
};
const MCR_DTR: u32 = 0x01;
const MCR_RTS: u32 = 0x02;
const MCR_OUT1: u32 = 0x04;
const MCR_OUT2: u32 = 0x08;

pub struct Com0comBackend;

impl Com0comBackend {
    pub fn new() -> Self {
        Com0comBackend
    }
}

/// Pair numbers whose two ports are present (`COM0COM\PORT\CNCA<n>` and `...\CNCB<n>`).
fn pairs() -> Vec<u32> {
    let ids: Vec<String> = sys::instance_ids("COM0COM")
        .into_iter()
        .map(|s| s.to_ascii_uppercase())
        .collect();
    let mut pairs: Vec<u32> = ids
        .iter()
        .filter_map(|id| id.strip_prefix(r"COM0COM\PORT\CNCA")?.parse().ok())
        .filter(|n| ids.iter().any(|id| *id == format!(r"COM0COM\PORT\CNCB{n}")))
        .collect();
    pairs.sort_unstable();
    pairs
}

/// The name a port of a pair is opened by: its `COMx` name if it has one, else `CNCA<n>`.
fn port_name(port: &str) -> String {
    sys::device_parameter(&format!(r"COM0COM\PORT\{port}"), "PortName")
        .filter(|n| !n.is_empty() && n != "-")
        .unwrap_or_else(|| port.to_string())
}

/// What one of a port's input lines follows (com0com's `ReadMe.txt`, "pin" settings).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    /// A modem control output of the other end, possibly inverted.
    Output { bit: u32, inverted: bool },
    /// The other end being open (`ropen`), or this end (`lopen`), or a constant.
    Fixed(Option<bool>),
}

/// The input wiring of one port: what its DCD, DSR, RI and CTS follow.
#[derive(Debug, Clone, Copy)]
struct Wiring {
    dcd: Source,
    dsr: Source,
    ri: Source,
    cts: Source,
}

impl Wiring {
    /// Read a port's settings, with com0com's defaults for those not set: `cts=rrts`,
    /// `dsr=rdtr`, `dcd=rdtr`, `ri=!on` (always off).
    fn of(port: &str) -> Wiring {
        let read = |name: &str, default: &str| {
            parse_source(&pin_setting(port, name).unwrap_or_else(|| default.to_string()))
        };
        Wiring {
            dcd: read("dcd", "rdtr"),
            dsr: read("dsr", "rdtr"),
            ri: read("ri", "!on"),
            cts: read("cts", "rrts"),
        }
    }
}

/// A port's pin setting (`dcd`, `dsr`, `ri`, `cts`) in setupc's words (`rdtr`, `!on`, ...),
/// or `None` when it is not set. setupc stores it as a REG_DWORD of com0com's C0C_PIN_* bits
/// (include/com0com.h); a string is read as written, should someone have put one there.
pub(crate) fn pin_setting(port: &str, name: &str) -> Option<String> {
    let key = format!(r"{PARAMETERS}\{port}");
    match sys::reg_dword(&key, name) {
        Some(bits) => Some(pin_name(bits)),
        None => sys::reg_string(&key, name).map(|s| s.trim().to_string()),
    }
}

/// com0com's C0C_PIN_* bits (include/com0com.h) as setupc names them (setup/params.cpp). One
/// source and the NEGATIVE flag is all setupc writes; anything else is named `?`, which
/// [`parse_source`] reads as a level the daemon does not control.
fn pin_name(bits: u32) -> String {
    const NEGATIVE: u32 = 0x8000_0000;
    let source = match bits & !NEGATIVE {
        0x0000_0001 => "rrts",
        0x0000_0002 => "rdtr",
        0x0000_0004 => "rout1",
        0x0000_0008 => "rout2",
        0x0000_0080 => "ropen",
        0x0000_0100 => "lrts",
        0x0000_0200 => "ldtr",
        0x0000_0400 => "lout1",
        0x0000_0800 => "lout2",
        0x0000_8000 => "lopen",
        0x1000_0000 => "on",
        _ => "?",
    };
    if bits & NEGATIVE != 0 {
        format!("!{source}")
    } else {
        source.to_string()
    }
}

/// One pin setting: `[!]rrts`, `rdtr`, `rout1`, `rout2`, `ropen`, `on`, ... The `l` sources
/// (this end's own outputs) and `ropen` are not the daemon's to set, so they are fixed as far
/// as it is concerned; `None` means a level it does not control.
fn parse_source(text: &str) -> Source {
    let t = text.trim().to_ascii_lowercase();
    let (inverted, name) = match t.strip_prefix('!') {
        Some(rest) => (true, rest),
        None => (false, t.as_str()),
    };
    match name {
        "rdtr" => Source::Output {
            bit: MCR_DTR,
            inverted,
        },
        "rrts" => Source::Output {
            bit: MCR_RTS,
            inverted,
        },
        "rout1" => Source::Output {
            bit: MCR_OUT1,
            inverted,
        },
        "rout2" => Source::Output {
            bit: MCR_OUT2,
            inverted,
        },
        "on" => Source::Fixed(Some(!inverted)),
        _ => Source::Fixed(None),
    }
}

/// The modem control register that makes the program see `lines`, starting from `mcr`, or
/// why the pair's wiring cannot.
fn mcr_for(wiring: &Wiring, mcr: u32, lines: ModemLines) -> std::result::Result<u32, String> {
    let mut want: Vec<(u32, bool, &str)> = Vec::new();
    for (name, source, level) in [
        ("dcd", wiring.dcd, lines.dcd),
        ("dsr", wiring.dsr, lines.dsr),
        ("ri", wiring.ri, lines.ri),
    ] {
        match source {
            Source::Output { bit, inverted } => {
                let set = level != inverted;
                if let Some((_, other, first)) = want.iter().find(|(b, _, _)| *b == bit) {
                    if *other != set {
                        return Err(format!("this pair wires {first} and {name} to one output, so they cannot differ"));
                    }
                }
                want.push((bit, set, name));
            }
            Source::Fixed(Some(fixed)) if fixed == level => {}
            Source::Fixed(_) => {
                return Err(format!("this pair does not let the daemon drive {name}"))
            }
        }
    }
    Ok(want.iter().fold(
        mcr,
        |m, (bit, set, _)| if *set { m | bit } else { m & !bit },
    ))
}

impl Backend for Com0comBackend {
    fn via(&self) -> Via {
        Via::Com0com
    }

    fn kinds(&self) -> &'static [DeviceKind] {
        &[DeviceKind::Serial, DeviceKind::Gps, DeviceKind::Printer3d]
    }

    fn status(&self) -> BackendStatus {
        let reason = pairs()
            .is_empty()
            .then(|| "com0com is not installed, or has no port pairs".to_string());
        BackendStatus {
            via: Via::Com0com,
            available: reason.is_none(),
            kinds: self.kinds().to_vec(),
            fix: reason.is_some().then(|| INSTALL_FIX.to_string()),
            reason,
        }
    }

    fn plug(&self, spec: &PlugSpec) -> Result<Box<dyn Device>> {
        if !self.kinds().contains(&spec.kind) {
            return Err(Error::new(
                ErrorCode::Unsupported,
                format!("a com0com port cannot be a {}", spec.kind.name()),
            ));
        }
        let all = pairs();
        if all.is_empty() {
            return Err(
                Error::new(ErrorCode::BackendUnavailable, "com0com has no port pairs")
                    .with_fix(INSTALL_FIX),
            );
        }
        // Serial ports open exclusively, so a pair whose B end will not open is in use: by
        // another daemon, or by a program that took the wrong end.
        let mut busy = Vec::new();
        for n in all {
            let ours = format!("CNCB{n}");
            let theirs = format!("CNCA{n}");
            match Port::open(&port_name(&ours)) {
                Ok(handle) => {
                    let port = Arc::new(Port {
                        handle,
                        pair: n,
                        name: port_name(&theirs),
                        ours: port_name(&ours),
                        theirs_wiring: Wiring::of(&theirs),
                        ours_wiring: Wiring::of(&ours),
                        inner: Mutex::default(),
                        inbox: Mutex::default(),
                        stop: AtomicBool::new(false),
                    });
                    port.init()?;
                    let pump = {
                        let port = Arc::clone(&port);
                        std::thread::Builder::new()
                            .name(format!("com0com {}", spec.id))
                            .spawn(move || port.pump())
                            .map_err(|e| Error::from_io("starting the serial thread", &e))?
                    };
                    let device = ComDevice {
                        port,
                        pump: Mutex::new(Some(pump)),
                    };
                    if spec.kind == DeviceKind::Gps {
                        return Ok(Box::new(Receiver::start(device, &spec.id)?));
                    }
                    if spec.kind == DeviceKind::Printer3d {
                        return Ok(Box::new(agent_hardware_usb::SerialPrinter::start(
                            Box::new(device),
                            &spec.name,
                            &spec.serial,
                        )?));
                    }
                    return Ok(Box::new(device));
                }
                Err(e) => busy
                    .push(json!({ "pair": n, "port": port_name(&theirs), "error": e.to_string() })),
            }
        }
        Err(Error::new(
            ErrorCode::BackendUnavailable,
            "every com0com pair is in use",
        )
        .with_fix("run `agent-hardware setup` from an elevated PowerShell to add a pair")
        .with_details(json!({ "pairs": busy })))
    }
}

/// An open handle to the daemon's end of a pair.
struct Handle(HANDLE);

// SAFETY: a file handle may be used from any thread; the pump is the only reader and writer,
// and the agent's calls only touch the modem control register, which the driver serializes.
unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle was opened by `Port::open` and is closed once.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

struct Port {
    handle: Handle,
    pair: u32,
    /// The name programs open (`COM5`, or `CNCA0`).
    name: String,
    /// The name of the daemon's end.
    ours: String,
    /// What the program's DCD, DSR and RI follow.
    theirs_wiring: Wiring,
    /// What the daemon's own inputs follow: how it learns the program's DTR, RTS and open.
    ours_wiring: Wiring,
    inner: Mutex<Inner>,
    inbox: Mutex<Inbox>,
    stop: AtomicBool,
}

#[derive(Default)]
struct Inner {
    /// Bytes the agent sent that the program has not been given yet.
    outbox: VecDeque<u8>,
    delivered: u64,
    /// The daemon's input lines as last read.
    modem: u32,
}

impl Port {
    fn open(name: &str) -> std::io::Result<Handle> {
        let path = sys::wide(&format!(r"\\.\{name}"));
        // SAFETY: `path` is NUL-terminated; exclusive (share mode 0), as serial ports open.
        let h = unsafe {
            CreateFileW(
                PCWSTR(path.as_ptr()),
                (GENERIC_READ | GENERIC_WRITE).0,
                FILE_SHARE_MODE(0),
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            )
        }
        .map_err(|e| std::io::Error::from_raw_os_error(e.code().0 & 0xFFFF))?;
        Ok(Handle(h))
    }

    /// Raw 8N1 with no flow control, short reads, and every output low.
    fn init(&self) -> Result<()> {
        let fail = |what: &str, e: windows::core::Error| {
            Error::internal(format!("{what} on {}: {e}", self.ours))
        };
        let mut dcb = DCB {
            DCBlength: std::mem::size_of::<DCB>() as u32,
            BaudRate: 115_200,
            ByteSize: 8,
            ..Default::default()
        };
        // fBinary (bit 0) is the only mode Windows supports; every flow control bit off.
        dcb._bitfield = 1;
        // A read returns what has arrived within READ_WAIT_MS, or nothing.
        let timeouts = COMMTIMEOUTS {
            ReadIntervalTimeout: u32::MAX,
            ReadTotalTimeoutMultiplier: u32::MAX,
            ReadTotalTimeoutConstant: READ_WAIT_MS,
            ..Default::default()
        };
        // SAFETY: the handle is open; the structs are initialized and outlive the calls.
        unsafe {
            SetupComm(self.handle.0, 64 * 1024, 64 * 1024).map_err(|e| fail("SetupComm", e))?;
            SetCommState(self.handle.0, &dcb).map_err(|e| fail("SetCommState", e))?;
            SetCommTimeouts(self.handle.0, &timeouts).map_err(|e| fail("SetCommTimeouts", e))?;
        }
        self.set_mcr(0)
    }

    fn mcr(&self) -> Result<u32> {
        let mut mcr = 0u32;
        let mut got = 0u32;
        // SAFETY: a 4-byte output buffer, as the IOCTL defines.
        unsafe {
            DeviceIoControl(
                self.handle.0,
                IOCTL_SERIAL_GET_MODEM_CONTROL,
                None,
                0,
                Some(&mut mcr as *mut _ as *mut _),
                4,
                Some(&mut got),
                None,
            )
        }
        .map_err(|e| {
            Error::internal(format!(
                "reading the modem control register of {}: {e}",
                self.ours
            ))
        })?;
        Ok(mcr)
    }

    fn set_mcr(&self, mcr: u32) -> Result<()> {
        let mut got = 0u32;
        // SAFETY: a 4-byte input buffer, as the IOCTL defines.
        unsafe {
            DeviceIoControl(
                self.handle.0,
                IOCTL_SERIAL_SET_MODEM_CONTROL,
                Some(&mcr as *const _ as *const _),
                4,
                None,
                0,
                Some(&mut got),
                None,
            )
        }
        .map_err(|e| {
            Error::internal(format!(
                "setting the modem control register of {}: {e}",
                self.ours
            ))
        })
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// One of the daemon's inputs, if it is wired to something the program controls.
    fn input(&self, source: Source, modem: u32, flag: MODEM_STATUS_FLAGS) -> Option<bool> {
        match source {
            Source::Output { .. } => Some(modem & flag.0 != 0),
            Source::Fixed(_) => None,
        }
    }

    /// Whether a program has the port open: known only when the daemon's DCD follows the
    /// other end's open state (`dcd=ropen` on the B end).
    fn open_known(&self) -> bool {
        pin_setting(&format!("CNCB{}", self.pair), "dcd")
            .is_some_and(|s| s.eq_ignore_ascii_case("ropen"))
    }

    fn program_open(&self, modem: u32) -> Option<bool> {
        self.open_known().then_some(modem & MS_RLSD_ON.0 != 0)
    }

    /// Move bytes between the port and the agent's buffers until unplugged.
    fn pump(&self) {
        let mut buf = vec![0u8; 16 * 1024];
        let open_known = self.open_known();
        while !self.stop.load(Ordering::Relaxed) {
            let mut got = 0u32;
            // SAFETY: reading into a buffer of the length given; the read returns within
            // READ_WAIT_MS by the timeouts `init` set.
            let read = unsafe { ReadFile(self.handle.0, Some(&mut buf), Some(&mut got), None) };
            if read.is_err() {
                std::thread::sleep(Duration::from_millis(READ_WAIT_MS as u64));
            } else if got > 0 {
                self.inbox
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(&buf[..got as usize]);
            }
            let mut modem = MODEM_STATUS_FLAGS(0);
            // SAFETY: an out-parameter for an open handle.
            let _ = unsafe { GetCommModemStatus(self.handle.0, &mut modem) };
            let mut inner = self.lock();
            inner.modem = modem.0;
            // A pair drops what is written while the other end is closed, so the agent's
            // bytes wait for a program, when the wiring says whether one is there.
            let open = !open_known || modem.0 & MS_RLSD_ON.0 != 0;
            if open && !inner.outbox.is_empty() {
                let (front, _) = inner.outbox.as_slices();
                let chunk = &front[..front.len().min(16 * 1024)];
                let mut wrote = 0u32;
                // SAFETY: writing from a slice of the length given.
                if unsafe { WriteFile(self.handle.0, Some(chunk), Some(&mut wrote), None) }.is_ok()
                    && wrote > 0
                {
                    inner.outbox.drain(..wrote as usize);
                    inner.delivered += wrote as u64;
                }
            }
        }
    }
}

impl Port {
    /// Replace what the program has not read with `data`.
    fn replace_pending(&self, data: &[u8]) {
        let mut inner = self.lock();
        inner.outbox.clear();
        inner.outbox.extend(data);
    }
}

impl SerialPort for Port {
    fn send(&self, data: &[u8]) {
        let mut inner = self.lock();
        inner.outbox.extend(data);
        let over = inner.outbox.len().saturating_sub(MAX_UNREAD);
        inner.outbox.drain(..over);
    }

    fn inbox(&self) -> MutexGuard<'_, Inbox> {
        self.inbox.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn open(&self) -> Option<bool> {
        self.program_open(self.lock().modem)
    }

    fn signal(&self, lines: ModemLines, events: &[LineEvent]) -> Result<()> {
        let unsupported = |why: String| {
            Error::new(ErrorCode::Unsupported, why)
                .with_fix("run `agent-hardware setup` from an elevated shell: it wires a com0com pair with an output for each of dcd, dsr and ri")
                .with_details(json!({ "pair": self.pair, "port": self.name }))
        };
        for event in events {
            match event {
                LineEvent::Break => {}
                LineEvent::Framing | LineEvent::Parity | LineEvent::Overrun => {
                    return Err(unsupported(format!(
                        "a com0com pair cannot carry a {} error to the other end",
                        event.name()
                    )))
                }
            }
        }
        let mcr = mcr_for(&self.theirs_wiring, self.mcr()?, lines).map_err(unsupported)?;
        self.set_mcr(mcr)?;
        for event in events {
            match event {
                // A break is the line held at space for longer than a character: com0com
                // passes the state across, and the program's driver reports CE_BREAK.
                LineEvent::Break => {
                    // SAFETY: the handle is open.
                    unsafe { SetCommBreak(self.handle.0) }
                        .map_err(|e| Error::internal(format!("SetCommBreak: {e}")))?;
                    std::thread::sleep(Duration::from_millis(10));
                    // SAFETY: as above.
                    unsafe { ClearCommBreak(self.handle.0) }
                        .map_err(|e| Error::internal(format!("ClearCommBreak: {e}")))?;
                }
                LineEvent::Framing | LineEvent::Parity | LineEvent::Overrun => {}
            }
        }
        Ok(())
    }
}

struct ComDevice {
    port: Arc<Port>,
    pump: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Device for ComDevice {
    fn send(&self, _event: &InputEvent, _state: &State) -> Result<()> {
        Err(Error::new(
            ErrorCode::WrongKind,
            "a serial port takes no input events",
        ))
    }

    fn details(&self) -> Value {
        // `com_ports`, as a USB serial port reports it, so scripts find either the same way.
        json!({ "com_ports": [self.port.name], "pair": self.port.pair, "daemon_port": self.port.ours })
    }

    fn observed(&self) -> Value {
        let (received, unread, dropped) = {
            let inbox = self.port.inbox();
            (inbox.received(), inbox.len(), inbox.dropped())
        };
        let inner = self.port.lock();
        let w = &self.port.ours_wiring;
        json!({
            "open": self.port.program_open(inner.modem),
            "dtr": self.port.input(w.dsr, inner.modem, MS_DSR_ON),
            "rts": self.port.input(w.cts, inner.modem, MS_CTS_ON),
            "ring_in": inner.modem & MS_RING_ON.0 != 0,
            "received": received,
            "unread": unread,
            "dropped": dropped,
            "delivered": inner.delivered,
            "pending": inner.outbox.len(),
        })
    }

    fn serial(&self) -> Option<&dyn SerialPort> {
        Some(self.port.as_ref())
    }

    fn unplug(&self) -> Result<()> {
        self.port.stop.store(true, Ordering::Relaxed);
        if let Some(pump) = self.pump.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = pump.join();
        }
        // Lines low, as a cable pulled out leaves them; the handle closes with the last Arc.
        let _ = self.port.set_mcr(0);
        Ok(())
    }
}

/// A GPS receiver on a com0com port.
struct Receiver {
    com: ComDevice,
    track: Arc<Mutex<Track>>,
    stop: Arc<AtomicBool>,
}

struct Track {
    state: GpsState,
    /// When the receiver set off along the route.
    since: Instant,
    epochs: u64,
}

impl Track {
    fn now(&self) -> (Option<Fix>, bool) {
        match &self.state.fix {
            Some(fix) => {
                let (at, arrived) =
                    travel(fix, &self.state.route, self.since.elapsed().as_secs_f64());
                (Some(at), arrived)
            }
            None => (None, false),
        }
    }
}

impl Receiver {
    fn start(com: ComDevice, id: &str) -> Result<Receiver> {
        let track = Arc::new(Mutex::new(Track {
            state: GpsState {
                fix: None,
                route: Vec::new(),
            },
            since: Instant::now(),
            epochs: 0,
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let (port, t, halt) = (Arc::clone(&com.port), Arc::clone(&track), Arc::clone(&stop));
        std::thread::Builder::new()
            .name(format!("gps {id}"))
            .spawn(move || {
                // At the top of each UTC second, as a receiver's epochs are.
                while !halt.load(Ordering::Relaxed) {
                    let into = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .subsec_nanos();
                    std::thread::sleep(
                        Duration::from_secs(1).saturating_sub(Duration::from_nanos(into as u64)),
                    );
                    let mut t = t.lock().unwrap_or_else(|e| e.into_inner());
                    let (fix, _) = t.now();
                    port.replace_pending(
                        agent_hardware_usb::gps::sentences(fix.as_ref(), SystemTime::now())
                            .as_bytes(),
                    );
                    t.epochs += 1;
                }
            })
            .map_err(|e| Error::from_io("starting the GPS thread", &e))?;
        Ok(Receiver { com, track, stop })
    }

    fn lock(&self) -> MutexGuard<'_, Track> {
        self.track.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Device for Receiver {
    fn send(&self, _event: &InputEvent, _state: &State) -> Result<()> {
        Err(Error::new(
            ErrorCode::WrongKind,
            "a GPS receiver takes no input events; use position",
        ))
    }

    fn details(&self) -> Value {
        self.com.details()
    }

    /// As the USB receiver reports it.
    fn observed(&self) -> Value {
        let serial = self.com.observed();
        let t = self.lock();
        let (fix, arrived) = t.now();
        let round = |v: f64, places: i32| (v * 10f64.powi(places)).round() / 10f64.powi(places);
        let fix = fix.map(|f| Fix {
            lat: round(f.lat, 7),
            lon: round(f.lon, 7),
            speed: round(f.speed, 2),
            heading: f.heading.map(|h| round(h, 1)),
            ..f
        });
        let mut v = json!({ "open": serial["open"], "epochs": t.epochs, "delivered": serial["delivered"], "position": fix });
        if !t.state.route.is_empty() {
            v["arrived"] = json!(arrived);
        }
        v
    }

    fn report(&self, state: &State) -> Result<()> {
        let State::Gps(gps) = state else {
            return Err(Error::new(
                ErrorCode::WrongKind,
                format!("a GPS receiver cannot report a {}", state.kind().name()),
            ));
        };
        let mut t = self.lock();
        t.state = gps.clone();
        t.since = Instant::now();
        Ok(())
    }

    fn unplug(&self) -> Result<()> {
        self.stop.store(true, Ordering::Relaxed);
        self.com.unplug()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_wiring_couples_dcd_and_dsr() {
        let w = Wiring {
            dcd: parse_source("rdtr"),
            dsr: parse_source("rdtr"),
            ri: parse_source("!on"),
            cts: parse_source("rrts"),
        };
        let lines = |dcd, dsr, ri| ModemLines { dcd, dsr, ri };
        assert_eq!(mcr_for(&w, 0, lines(true, true, false)), Ok(MCR_DTR));
        assert_eq!(
            mcr_for(&w, MCR_DTR | MCR_RTS, lines(false, false, false)),
            Ok(MCR_RTS),
            "other bits are kept"
        );
        assert!(
            mcr_for(&w, 0, lines(true, false, false)).is_err(),
            "one output, two levels"
        );
        assert!(
            mcr_for(&w, 0, lines(false, false, true)).is_err(),
            "ri is always off"
        );
    }

    #[test]
    fn setup_wiring_is_independent() {
        let w = Wiring {
            dcd: parse_source("rout1"),
            dsr: parse_source("rdtr"),
            ri: parse_source("rout2"),
            cts: parse_source("rrts"),
        };
        let all = mcr_for(
            &w,
            0,
            ModemLines {
                dcd: true,
                dsr: false,
                ri: true,
            },
        )
        .unwrap();
        assert_eq!(all, MCR_OUT1 | MCR_OUT2);
        let inverted = Wiring {
            dcd: parse_source("!rout1"),
            ..w
        };
        assert_eq!(
            mcr_for(&inverted, 0, ModemLines::default()).unwrap(),
            MCR_OUT1
        );
    }

    /// What setupc 3.0.0.0 stored for setup's pair on a real machine (CNCA0: dsr=2, dcd=4,
    /// ri=8; CNCB0: dcd=128) and com0com's default RI (C0C_PIN_ON | C0C_PIN_NEGATIVE).
    #[test]
    fn pins_stored_as_numbers_read_as_setupc_names_them() {
        assert_eq!(pin_name(2), "rdtr");
        assert_eq!(pin_name(4), "rout1");
        assert_eq!(pin_name(8), "rout2");
        assert_eq!(pin_name(0x80), "ropen");
        assert_eq!(pin_name(0x9000_0000), "!on");
        assert_eq!(pin_name(0x8000_0004), "!rout1");
        assert_eq!(
            pin_name(0x6),
            "?",
            "two sources at once is not something setupc writes"
        );
        assert!(matches!(
            parse_source(&pin_name(0x9000_0000)),
            Source::Fixed(Some(false))
        ));
        assert!(matches!(parse_source("?"), Source::Fixed(None)));
    }
}
