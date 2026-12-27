//! Serial ports as pseudo-terminals (pty(7)): the daemon holds the master side and programs
//! open the slave, `/dev/pts/N`, as they would a serial port. No kernel module, no USB and no
//! setup, so it works in containers and wherever vhci-hcd is missing; but the port is
//! visibly a pty, and has no modem lines (DCD, DSR, RI, DTR, RTS) or breaks.
//!
//! A GPS receiver is the same port with the USB receiver's NMEA epochs
//! ([`agent_hardware_usb::gps::sentences`]) written at the top of each second, what the
//! program has not read of the last epoch dropped first, as on the USB receiver and on
//! macOS's pty. gpsd reads it as any NMEA receiver: `gpsd -N /dev/pts/N`. A 3D printer is the
//! same port with [`agent_hardware_usb::SerialPrinter`] behind it.

use agent_hardware_core::{
    travel, Backend, BackendStatus, Device, DeviceKind, Error, ErrorCode, Fix, GpsState, Inbox,
    InputEvent, LineCoding, LineEvent, ModemLines, PlugSpec, Result, SerialPort, State, Via,
    MAX_UNREAD,
};
use agent_hardware_usb::SerialPrinter;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::ffi::CStr;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const PTMX: &str = "/dev/ptmx";
/// How long the pump sleeps while no program has the port open: the master reports a hangup
/// then, so poll(2) would return at once.
const CLOSED_POLL: Duration = Duration::from_millis(20);

pub struct PtyBackend;

impl Backend for PtyBackend {
    fn via(&self) -> Via {
        Via::Pty
    }

    fn kinds(&self) -> &'static [DeviceKind] {
        &[DeviceKind::Serial, DeviceKind::Gps, DeviceKind::Printer3d]
    }

    fn status(&self) -> BackendStatus {
        let available = std::path::Path::new(PTMX).exists();
        BackendStatus {
            via: Via::Pty,
            available,
            kinds: self.kinds().to_vec(),
            reason: (!available).then(|| format!("{PTMX} is missing (no devpts mounted)")),
            fix: None,
        }
    }

    fn plug(&self, spec: &PlugSpec) -> Result<Box<dyn Device>> {
        if !self.kinds().contains(&spec.kind) {
            return Err(Error::new(
                ErrorCode::Unsupported,
                format!("a pseudo-terminal cannot be a {}", spec.kind.name()),
            ));
        }
        let port = Arc::new(PtyPort::open()?);
        let pump = {
            let port = Arc::clone(&port);
            std::thread::Builder::new()
                .name(format!("pty {}", spec.id))
                .spawn(move || port.pump())
                .map_err(|e| Error::from_io("starting the pty thread", &e))?
        };
        let device = PtyDevice {
            port,
            pump: Mutex::new(Some(pump)),
        };
        match spec.kind {
            DeviceKind::Gps => Ok(Box::new(Receiver::start(device, &spec.id)?)),
            DeviceKind::Printer3d => Ok(Box::new(SerialPrinter::start(
                Box::new(device),
                &spec.name,
                &spec.serial,
            )?)),
            _ => Ok(Box::new(device)),
        }
    }
}

/// A pty master and what passes through it.
struct PtyPort {
    master: OwnedFd,
    path: String,
    /// Wakes the pump when the agent sends (eventfd(2)).
    wake: OwnedFd,
    inner: Mutex<Inner>,
    inbox: Mutex<Inbox>,
    stop: AtomicBool,
}

#[derive(Default)]
struct Inner {
    /// Bytes the agent sent that the program has not been given yet.
    outbox: VecDeque<u8>,
    delivered: u64,
    /// A program has the slave open.
    open: bool,
}

fn check(what: &str, ret: libc::c_int) -> Result<libc::c_int> {
    if ret < 0 {
        Err(Error::from_io(what, &std::io::Error::last_os_error()))
    } else {
        Ok(ret)
    }
}

impl PtyPort {
    fn open() -> Result<PtyPort> {
        // SAFETY: plain libc calls on fds this function owns; ptsname_r writes at most
        // `name.len()` bytes, NUL included.
        unsafe {
            let fd = check(
                "opening /dev/ptmx",
                libc::posix_openpt(
                    libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC | libc::O_NONBLOCK,
                ),
            )?;
            let master = OwnedFd::from_raw_fd(fd);
            check("grantpt", libc::grantpt(fd))?;
            check("unlockpt", libc::unlockpt(fd))?;
            let mut name = [0 as libc::c_char; 128];
            let err = libc::ptsname_r(fd, name.as_mut_ptr(), name.len());
            if err != 0 {
                return Err(Error::from_io(
                    "ptsname",
                    &std::io::Error::from_raw_os_error(err),
                ));
            }
            let path = CStr::from_ptr(name.as_ptr()).to_string_lossy().into_owned();
            // Raw, as a serial port carries bytes: a fresh pty is a terminal, which would
            // echo what the agent sends back to it and turn \r into \n. On Linux, the
            // master's termios is the slave's (drivers/tty/pty.c), so this sets the port's.
            let mut t: libc::termios = std::mem::zeroed();
            check("tcgetattr", libc::tcgetattr(fd, &mut t))?;
            libc::cfmakeraw(&mut t);
            t.c_cflag |= libc::CLOCAL | libc::CREAD;
            libc::cfsetispeed(&mut t, libc::B9600);
            libc::cfsetospeed(&mut t, libc::B9600);
            check("tcsetattr", libc::tcsetattr(fd, libc::TCSANOW, &t))?;
            // Open and close the slave once, so the master reports a hangup until a program
            // opens it: before the first close it would not, and `open` could not be told.
            let c = std::ffi::CString::new(path.clone())
                .map_err(|_| Error::internal("a pty name with a NUL"))?;
            let slave = check(
                &format!("opening {path}"),
                libc::open(c.as_ptr(), libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC),
            )?;
            libc::close(slave);
            let wake = OwnedFd::from_raw_fd(check(
                "eventfd",
                libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK),
            )?);
            Ok(PtyPort {
                master,
                path,
                wake,
                inner: Mutex::default(),
                inbox: Mutex::default(),
                stop: AtomicBool::new(false),
            })
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn wake(&self) {
        let one = 1u64;
        // SAFETY: an 8-byte write of a u64 to an eventfd this struct owns.
        unsafe { libc::write(self.wake.as_raw_fd(), (&one as *const u64).cast(), 8) };
    }

    /// Replace what the program has not been given with `data`.
    fn replace_pending(&self, data: &[u8]) {
        {
            let mut inner = self.lock();
            inner.outbox.clear();
            inner.outbox.extend(data);
        }
        self.wake();
    }

    /// Move bytes between the master and the agent's buffers until unplugged.
    fn pump(&self) {
        let master = self.master.as_raw_fd();
        let mut buf = vec![0u8; 16 * 1024];
        while !self.stop.load(Ordering::Relaxed) {
            let want_out = !self.lock().outbox.is_empty();
            let mut fds = [
                libc::pollfd {
                    fd: master,
                    events: libc::POLLIN | if want_out { libc::POLLOUT } else { 0 },
                    revents: 0,
                },
                libc::pollfd {
                    fd: self.wake.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            // SAFETY: two valid pollfds.
            let n = unsafe { libc::poll(fds.as_mut_ptr(), 2, 200) };
            if n < 0 {
                std::thread::sleep(CLOSED_POLL);
                continue;
            }
            if fds[1].revents & libc::POLLIN != 0 {
                let mut count = 0u64;
                // SAFETY: an 8-byte read into a u64, draining the eventfd.
                unsafe { libc::read(self.wake.as_raw_fd(), (&mut count as *mut u64).cast(), 8) };
            }
            let revents = fds[0].revents;
            // POLLHUP: no program has the slave open (the last one closed it).
            let open = revents & libc::POLLHUP == 0;
            self.lock().open = open;
            let mut got = 0;
            if revents & libc::POLLIN != 0 {
                // What a program wrote just before closing is still read; after it, EIO.
                // SAFETY: reading into a buffer of the length given.
                got = unsafe { libc::read(master, buf.as_mut_ptr().cast(), buf.len()) };
                if got > 0 {
                    self.inbox
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(&buf[..got as usize]);
                }
            }
            if open && revents & libc::POLLOUT != 0 {
                let mut inner = self.lock();
                let (front, _) = inner.outbox.as_slices();
                // SAFETY: writing from a slice of the length given.
                let wrote = unsafe { libc::write(master, front.as_ptr().cast(), front.len()) };
                if wrote > 0 {
                    inner.outbox.drain(..wrote as usize);
                    inner.delivered += wrote as u64;
                }
            }
            if !open && got <= 0 {
                std::thread::sleep(CLOSED_POLL);
            }
        }
    }

    /// The program's line settings, from the termios it set on the slave. Linux's pty keeps
    /// the baud rate and stop bits a program sets but forces 8 data bits and no parity
    /// (`pty_set_termios`, drivers/tty/pty.c), so those read back as the kernel left them.
    fn line(&self) -> Option<LineCoding> {
        // SAFETY: tcgetattr fills the zeroed termios.
        let t = unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            (libc::tcgetattr(self.master.as_raw_fd(), &mut t) == 0).then_some(t)?
        };
        // SAFETY: reads a field of a valid termios.
        let speed = unsafe { libc::cfgetospeed(&t) };
        let data_bits = match t.c_cflag & libc::CSIZE {
            libc::CS5 => 5,
            libc::CS6 => 6,
            libc::CS7 => 7,
            _ => 8,
        };
        let parity = match (
            t.c_cflag & libc::PARENB != 0,
            t.c_cflag & libc::PARODD != 0,
            t.c_cflag & libc::CMSPAR != 0,
        ) {
            (false, _, _) => "none",
            (true, true, false) => "odd",
            (true, false, false) => "even",
            (true, true, true) => "mark",
            (true, false, true) => "space",
        };
        let stop_bits = if t.c_cflag & libc::CSTOPB != 0 {
            "2"
        } else {
            "1"
        };
        Some(LineCoding {
            baud: baud(speed),
            data_bits,
            parity,
            stop_bits,
        })
    }
}

/// The rate a `B*` constant names (termios(3)).
fn baud(speed: libc::speed_t) -> u32 {
    const RATES: &[(libc::speed_t, u32)] = &[
        (libc::B0, 0),
        (libc::B50, 50),
        (libc::B75, 75),
        (libc::B110, 110),
        (libc::B134, 134),
        (libc::B150, 150),
        (libc::B200, 200),
        (libc::B300, 300),
        (libc::B600, 600),
        (libc::B1200, 1200),
        (libc::B1800, 1800),
        (libc::B2400, 2400),
        (libc::B4800, 4800),
        (libc::B9600, 9600),
        (libc::B19200, 19200),
        (libc::B38400, 38400),
        (libc::B57600, 57600),
        (libc::B115200, 115_200),
        (libc::B230400, 230_400),
        (libc::B460800, 460_800),
        (libc::B500000, 500_000),
        (libc::B576000, 576_000),
        (libc::B921600, 921_600),
        (libc::B1000000, 1_000_000),
        (libc::B1152000, 1_152_000),
        (libc::B1500000, 1_500_000),
        (libc::B2000000, 2_000_000),
        (libc::B2500000, 2_500_000),
        (libc::B3000000, 3_000_000),
        (libc::B3500000, 3_500_000),
        (libc::B4000000, 4_000_000),
    ];
    RATES
        .iter()
        .find(|(b, _)| *b == speed)
        .map_or(0, |(_, r)| *r)
}

impl SerialPort for PtyPort {
    fn send(&self, data: &[u8]) {
        {
            let mut inner = self.lock();
            inner.outbox.extend(data);
            let over = inner.outbox.len().saturating_sub(MAX_UNREAD);
            inner.outbox.drain(..over);
        }
        self.wake();
    }

    fn inbox(&self) -> MutexGuard<'_, Inbox> {
        self.inbox.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn signal(&self, _lines: ModemLines, _events: &[LineEvent]) -> Result<()> {
        Err(Error::new(
            ErrorCode::Unsupported,
            "a pseudo-terminal has no modem lines or line events",
        ))
    }

    fn open(&self) -> Option<bool> {
        Some(self.lock().open)
    }

    fn has_lines(&self) -> bool {
        false
    }
}

struct PtyDevice {
    port: Arc<PtyPort>,
    pump: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Device for PtyDevice {
    fn send(&self, _event: &InputEvent, _state: &State) -> Result<()> {
        Err(Error::new(
            ErrorCode::WrongKind,
            "a serial port takes no input events",
        ))
    }

    fn details(&self) -> Value {
        // `tty_nodes`, as a USB port reports it, so scripts find either the same way.
        json!({ "tty_nodes": [self.port.path] })
    }

    fn observed(&self) -> Value {
        let (received, unread, dropped) = {
            let inbox = self.port.inbox();
            (inbox.received(), inbox.len(), inbox.dropped())
        };
        let line = self.port.line();
        let inner = self.port.lock();
        json!({
            "open": inner.open,
            "line": line.map(|l| l.summary()),
            "line_coding": line,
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
        self.port.wake();
        if let Some(pump) = self.pump.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = pump.join();
        }
        // The master closes when the last Arc goes: programs holding the slave then read
        // EOF and get EIO on writes, as when a USB serial port is pulled.
        Ok(())
    }
}

/// A GPS receiver on a pty.
struct Receiver {
    port: PtyDevice,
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
    fn start(port: PtyDevice, id: &str) -> Result<Receiver> {
        let track = Arc::new(Mutex::new(Track {
            state: GpsState {
                fix: None,
                route: Vec::new(),
            },
            since: Instant::now(),
            epochs: 0,
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let (pty, t, halt) = (
            Arc::clone(&port.port),
            Arc::clone(&track),
            Arc::clone(&stop),
        );
        let started = std::thread::Builder::new()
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
                    pty.replace_pending(
                        agent_hardware_usb::gps::sentences(fix.as_ref(), SystemTime::now())
                            .as_bytes(),
                    );
                    t.epochs += 1;
                }
            });
        if let Err(e) = started {
            let _ = port.unplug();
            return Err(Error::from_io("starting the GPS thread", &e));
        }
        Ok(Receiver { port, track, stop })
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
        self.port.details()
    }

    /// As the USB receiver reports it.
    fn observed(&self) -> Value {
        let serial = self.port.observed();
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
        self.port.unplug()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(kind: DeviceKind) -> PlugSpec {
        PlugSpec {
            id: "t".into(),
            kind,
            name: "agent-hardware test".into(),
            vendor_id: 0x1209,
            product_id: 0x0008,
            serial: "AHTEST".into(),
            video: Default::default(),
            disk: None,
            key: Default::default(),
            card: Default::default(),
            display: Default::default(),
            model: agent_hardware_core::GamepadModel::Generic,
            absolute: false,
            battery: false,
            ports: 1,
            scanner: false,
            network: agent_hardware_core::NetworkSpec::default(),
        }
    }

    #[test]
    fn a_receiver_writes_epochs_once_open() {
        let gps = PtyBackend.plug(&spec(DeviceKind::Gps)).unwrap();
        let path = gps.details()["tty_nodes"][0].as_str().unwrap().to_string();
        gps.report(&State::Gps(GpsState {
            fix: Some(Fix::at([41.0082, 28.9784])),
            route: Vec::new(),
        }))
        .unwrap();
        let c = std::ffi::CString::new(path.clone()).unwrap();
        // SAFETY: opening a path; the fd is owned by the OwnedFd.
        let slave = unsafe {
            OwnedFd::from_raw_fd(libc::open(
                c.as_ptr(),
                libc::O_RDWR | libc::O_NOCTTY | libc::O_NONBLOCK,
            ))
        };
        assert!(slave.as_raw_fd() >= 0, "open {path}");
        let mut text = String::new();
        let start = Instant::now();
        while !text.contains("$GPGGA") && start.elapsed() < Duration::from_secs(4) {
            let mut buf = [0u8; 1024];
            // SAFETY: reading into a buffer of the length given.
            let n = unsafe { libc::read(slave.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
            if n > 0 {
                text.push_str(&String::from_utf8_lossy(&buf[..n as usize]));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            text.contains("$GPRMC") && text.contains(",A,4100.49"),
            "{text}"
        );
        let seen = gps.observed();
        assert!(
            seen["epochs"].as_u64().unwrap() >= 1 && seen["open"] == true,
            "{seen}"
        );
        assert_eq!(seen["position"]["lat"], 41.0082);
        gps.unplug().unwrap();
    }

    #[test]
    fn other_kinds_are_refused() {
        assert_eq!(
            PtyBackend
                .plug(&spec(DeviceKind::Keyboard))
                .err()
                .unwrap()
                .code,
            ErrorCode::Unsupported
        );
    }
}
