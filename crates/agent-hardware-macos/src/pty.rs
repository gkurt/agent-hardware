//! Serial ports and GPS receivers as pseudo-terminals (pty(4)): the daemon holds the master
//! side and programs open the slave, `/dev/ttysNNN`, as they would a serial port. macOS has
//! no USB/IP client and no in-box virtual serial driver, so this is its serial port. No
//! setup, but the port is visibly a pty, and has no modem lines (DCD, DSR, RI, DTR, RTS) or
//! breaks.
//!
//! macOS's pty differs from Linux's in two ways that shape this file. Its master answers
//! tcgetattr only once the slave has been opened, so the line settings are read after the
//! first program opens the port. And each first open of the slave resets its termios to the
//! system defaults (canonical, echoing), as the open of a real serial port does on macOS, so
//! a program sets raw mode itself, as serial programs on macOS already do; the daemon does not
//! hold the slave open to keep its own settings, because the master's hangup while no program
//! has the slave open is how `open` is known.
//!
//! A GPS receiver is the same port with the USB receiver's NMEA epochs
//! ([`agent_hardware_usb::gps::sentences`]) written at the top of each second, what the
//! program has not read of the last epoch dropped first, as on the USB receiver.
//!
//! A 3D printer is the same port with [`agent_hardware_usb::SerialPrinter`] behind it. macOS
//! takes a non-standard rate (250000, as some printers use) on a pty through termios but not
//! through IOSSIOSPEED, which pyserial and so OctoPrint use for one: the standard 115200 works
//! everywhere.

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
        let available = std::path::Path::new("/dev/ptmx").exists();
        BackendStatus {
            via: Via::Pty,
            available,
            kinds: self.kinds().to_vec(),
            reason: (!available).then(|| "/dev/ptmx is missing".to_string()),
            fix: None,
        }
    }

    fn plug(&self, spec: &PlugSpec) -> Result<Box<dyn Device>> {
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
            DeviceKind::Serial => Ok(Box::new(device)),
            DeviceKind::Gps => Ok(Box::new(Receiver::start(device, &spec.id)?)),
            DeviceKind::Printer3d => Ok(Box::new(SerialPrinter::start(
                Box::new(device),
                &spec.name,
                &spec.serial,
            )?)),
            other => {
                let _ = device.unplug();
                Err(Error::new(
                    ErrorCode::Unsupported,
                    format!("a pseudo-terminal cannot be a {}", other.name()),
                ))
            }
        }
    }
}

/// A pty master and what passes through it.
struct PtyPort {
    master: OwnedFd,
    path: String,
    /// The pump's wake-up: the agent writes a byte to `wake_tx` when it sends (a pipe, since
    /// macOS has no eventfd).
    wake_rx: OwnedFd,
    wake_tx: OwnedFd,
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

/// Set close-on-exec and non-blocking on an fd this process owns.
fn cloexec_nonblock(fd: libc::c_int) -> Result<()> {
    // SAFETY: fcntl on an fd the caller owns.
    unsafe {
        check("fcntl", libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC))?;
        let flags = check("fcntl", libc::fcntl(fd, libc::F_GETFL))?;
        check(
            "fcntl",
            libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK),
        )?;
    }
    Ok(())
}

impl PtyPort {
    fn open() -> Result<PtyPort> {
        // SAFETY: plain libc calls on fds this function owns; TIOCPTYGNAME writes at most 128
        // bytes, NUL included (sys/ttycom.h), into a buffer of that size.
        unsafe {
            // Not posix_openpt: macOS's takes only O_RDWR and O_NOCTTY, and a process started
            // before close-on-exec is set would hold the port open after unplug.
            let fd = check(
                "opening /dev/ptmx",
                libc::open(
                    c"/dev/ptmx".as_ptr(),
                    libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC,
                ),
            )?;
            let master = OwnedFd::from_raw_fd(fd);
            cloexec_nonblock(fd)?;
            check("grantpt", libc::grantpt(fd))?;
            check("unlockpt", libc::unlockpt(fd))?;
            let mut name = [0 as libc::c_char; 128];
            check(
                "TIOCPTYGNAME",
                libc::ioctl(fd, libc::TIOCPTYGNAME as _, name.as_mut_ptr()),
            )?;
            let path = CStr::from_ptr(name.as_ptr()).to_string_lossy().into_owned();
            // Open and close the slave once, so the master reports a hangup until a program
            // opens it: before the first close it does not, and `open` could not be told.
            // Close-on-exec from the start: a process started meanwhile would inherit it, and
            // the port would look open.
            let c = std::ffi::CString::new(path.clone())
                .map_err(|_| Error::internal("a pty name with a NUL"))?;
            let slave = check(
                &format!("opening {path}"),
                libc::open(
                    c.as_ptr(),
                    libc::O_RDWR | libc::O_NOCTTY | libc::O_NONBLOCK | libc::O_CLOEXEC,
                ),
            )?;
            libc::close(slave);
            let mut pipe = [0; 2];
            check("pipe", libc::pipe(pipe.as_mut_ptr()))?;
            let (wake_rx, wake_tx) = (OwnedFd::from_raw_fd(pipe[0]), OwnedFd::from_raw_fd(pipe[1]));
            cloexec_nonblock(pipe[0])?;
            cloexec_nonblock(pipe[1])?;
            Ok(PtyPort {
                master,
                path,
                wake_rx,
                wake_tx,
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
        // A full pipe already holds a wake-up, so a failed write loses nothing.
        // SAFETY: a one-byte write to a pipe this struct owns.
        unsafe { libc::write(self.wake_tx.as_raw_fd(), [1u8].as_ptr().cast(), 1) };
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
                    fd: self.wake_rx.as_raw_fd(),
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
                let mut drain = [0u8; 64];
                // SAFETY: reading into a buffer of the length given, draining the pipe.
                unsafe {
                    libc::read(
                        self.wake_rx.as_raw_fd(),
                        drain.as_mut_ptr().cast(),
                        drain.len(),
                    )
                };
            }
            let revents = fds[0].revents;
            // POLLHUP: no program has the slave open (the last one closed it).
            let open = revents & libc::POLLHUP == 0;
            self.lock().open = open;
            let mut got = 0;
            if revents & libc::POLLIN != 0 {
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

    /// The program's line settings, from the termios it set on the slave; `None` until a
    /// program has opened the port, since macOS's master answers tcgetattr only after that.
    /// macOS's pty keeps whatever a program sets, so the framing reads back as asked.
    fn line(&self) -> Option<LineCoding> {
        // SAFETY: tcgetattr fills the zeroed termios.
        let t = unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            (libc::tcgetattr(self.master.as_raw_fd(), &mut t) == 0).then_some(t)?
        };
        // On macOS a speed_t is the rate itself (B9600 is 9600).
        // SAFETY: reads a field of a valid termios.
        let speed = unsafe { libc::cfgetospeed(&t) };
        let data_bits = match t.c_cflag & libc::CSIZE {
            libc::CS5 => 5,
            libc::CS6 => 6,
            libc::CS7 => 7,
            _ => 8,
        };
        // macOS's termios has no mark or space parity (no CMSPAR).
        let parity = match (t.c_cflag & libc::PARENB != 0, t.c_cflag & libc::PARODD != 0) {
            (false, _) => "none",
            (true, true) => "odd",
            (true, false) => "even",
        };
        let stop_bits = if t.c_cflag & libc::CSTOPB != 0 {
            "2"
        } else {
            "1"
        };
        Some(LineCoding {
            baud: u32::try_from(speed).unwrap_or(u32::MAX),
            data_bits,
            parity,
            stop_bits,
        })
    }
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
        // `tty_nodes`, as a USB port reports it on Linux, so scripts find either the same way.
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
        // The master closes when the last Arc goes: programs holding the slave then read EOF
        // and fail their writes, as when a USB serial port is pulled.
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

    fn open_slave(path: &str) -> OwnedFd {
        let c = std::ffi::CString::new(path).unwrap();
        // SAFETY: opening a path; the fd is owned by the result.
        let fd = unsafe {
            libc::open(
                c.as_ptr(),
                libc::O_RDWR | libc::O_NOCTTY | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        assert!(fd >= 0, "open {path}: {}", std::io::Error::last_os_error());
        // SAFETY: a fresh fd from open.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        // Raw, as a serial program sets it: macOS resets a fresh slave to a cooked terminal.
        // SAFETY: tcgetattr/tcsetattr on a valid tty fd.
        unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            libc::tcgetattr(fd.as_raw_fd(), &mut t);
            libc::cfmakeraw(&mut t);
            libc::cfsetspeed(&mut t, 115_200);
            libc::tcsetattr(fd.as_raw_fd(), libc::TCSANOW, &t);
        }
        fd
    }

    fn wait(what: &str, mut ok: impl FnMut() -> bool) {
        let start = Instant::now();
        while !ok() {
            assert!(
                start.elapsed() < Duration::from_secs(3),
                "timed out waiting for {what}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn bytes_cross_both_ways_and_open_is_seen() {
        let spec_dev = PtyBackend.plug(&spec(DeviceKind::Serial)).unwrap();
        let path = spec_dev.details()["tty_nodes"][0]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(spec_dev.observed()["open"], false);
        spec_dev.serial().unwrap().send(b"held until opened");
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(
            spec_dev.observed()["delivered"],
            0,
            "nothing goes to a port nobody has open"
        );

        let slave = open_slave(&path);
        wait("open", || spec_dev.observed()["open"] == true);
        let mut got = Vec::new();
        wait("the queued bytes", || {
            let mut buf = [0u8; 64];
            // SAFETY: reading into a buffer of the length given.
            let n = unsafe { libc::read(slave.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
            if n > 0 {
                got.extend_from_slice(&buf[..n as usize]);
            }
            got == b"held until opened"
        });
        // SAFETY: writing from a slice of the length given.
        unsafe { libc::write(slave.as_raw_fd(), b"from the app".as_ptr().cast(), 12) };
        wait("the app's bytes", || {
            spec_dev.serial().unwrap().inbox().unread() == b"from the app"
        });
        let line = &spec_dev.observed()["line_coding"];
        assert_eq!(line["baud"], 115_200, "{line}");
        assert_eq!(line["parity"], "none");

        drop(slave);
        wait("close", || spec_dev.observed()["open"] == false);
        // A program still holding the port when it is pulled. Opening the path again after
        // unplug proves nothing: macOS frees the pty's name with its master, and another test
        // or process can take it at once.
        let held = open_slave(&path);
        wait("open again", || spec_dev.observed()["open"] == true);
        spec_dev.unplug().unwrap();
        drop(spec_dev);
        let mut buf = [0u8; 8];
        // Not at once: a process another test is starting has the master too, until its exec.
        wait("EOF on a held port once the device is gone", || {
            // SAFETY: reading into a buffer of the length given.
            unsafe { libc::read(held.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) == 0 }
        });
        // SAFETY: writing from a slice of the length given.
        let n = unsafe { libc::write(held.as_raw_fd(), b"x".as_ptr().cast(), 1) };
        assert_eq!(n, -1, "a held port fails writes once the device is gone");
    }

    #[test]
    fn a_receiver_writes_epochs_once_open() {
        let gps = PtyBackend.plug(&spec(DeviceKind::Gps)).unwrap();
        let path = gps.details()["tty_nodes"][0].as_str().unwrap().to_string();
        let fix = Fix::at([41.0082, 28.9784]);
        gps.report(&State::Gps(GpsState {
            fix: Some(fix),
            route: Vec::new(),
        }))
        .unwrap();
        let slave = open_slave(&path);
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
        assert!(gps.observed()["epochs"].as_u64().unwrap() >= 1);
        gps.unplug().unwrap();
    }

    #[test]
    fn a_3d_printer_answers_a_host() {
        let dev = PtyBackend.plug(&spec(DeviceKind::Printer3d)).unwrap();
        let path = dev.details()["tty_nodes"][0].as_str().unwrap().to_string();
        let slave = open_slave(&path);
        // SAFETY: writing from a slice of the length given.
        unsafe { libc::write(slave.as_raw_fd(), b"M115\n".as_ptr().cast(), 5) };
        let mut said = String::new();
        wait("the firmware's name and an ok", || {
            let mut buf = [0u8; 1024];
            // SAFETY: reading into a buffer of the length given.
            let n = unsafe { libc::read(slave.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
            if n > 0 {
                said.push_str(&String::from_utf8_lossy(&buf[..n as usize]));
            }
            said.starts_with("FIRMWARE_NAME:Marlin") && said.ends_with("\nok\n")
        });
        assert!(dev.printer3d().unwrap().prints().is_empty());
        assert!(
            dev.serial().is_none(),
            "the printer reads the port, not the agent"
        );
        dev.unplug().unwrap();
    }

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
}
