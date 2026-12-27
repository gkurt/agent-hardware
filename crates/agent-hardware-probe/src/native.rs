//! Native checks: what an app sees of a device through the OS's own interfaces, for the kinds
//! a browser cannot reach. A serial port or GPS is opened as a COM port or tty, a USB stick
//! is read and written where the OS mounted it, a smart card is read over PC/SC, a display's
//! mode is read from the OS's display settings, a printer is printed to through the spooler
//! or CUPS, and a scanner is scanned from through WIA or SANE. On X11, an input device is
//! looked up in the X server, for steps that must wait until X has it. A network adapter is
//! found by its MAC address, and used through the OS's resolver and TCP. A BLE peripheral is
//! scanned for, connected to, read, written and subscribed to through BlueZ or WinRT. On Linux,
//! an input device is read through evdev, as a Bluetooth keyboard or mouse is once BlueZ has
//! made one of it. A step names the
//! device by the `os` object `plug` returned, so one scenario finds a COM port on Windows and
//! a tty on Linux.

use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Open serial ports, by path, and sticks this run mounted, for the rest of a run; ports
/// close and sticks are unmounted when the run ends, before the session unplugs the devices.
#[derive(Default)]
pub struct Native {
    ports: HashMap<String, serial::Port>,
    mounts: Vec<mount::Mounted>,
    networks: Vec<net::Configured>,
    /// The OS's BLE sessions: notification sessions, and on Windows the devices connected.
    ble: ble::State,
    /// Input devices being read, by name.
    inputs: HashMap<String, input::Reader>,
}

fn text<'a>(cmd: &'a Value, key: &str) -> Result<&'a str, String> {
    cmd[key]
        .as_str()
        .ok_or_else(|| format!("`{key}` is missing (a device field that is not there?)"))
}

fn timeout(cmd: &Value, default_ms: u64) -> Duration {
    Duration::from_millis(cmd["timeout_ms"].as_u64().unwrap_or(default_ms))
}

impl Native {
    pub fn run(&mut self, cmd: &Value) -> Result<Value, String> {
        match text(cmd, "do")? {
            "serial-open" => {
                let path = port_path(&cmd["os"])?;
                let baud = cmd["baud"].as_u64().unwrap_or(9600) as u32;
                let port = serial::Port::open(&path, baud)?;
                self.ports.insert(path.clone(), port);
                Ok(json!({ "port": path, "baud": baud }))
            }
            "serial-write" => {
                let data = unescape(text(cmd, "text")?);
                self.port(cmd)?.write(&data)?;
                Ok(json!({ "written": data.len() }))
            }
            "serial-read" => {
                let until = cmd["until"].as_str().map(unescape);
                let got = self
                    .port(cmd)?
                    .read_until(until.as_deref(), timeout(cmd, 5000))?;
                let text = String::from_utf8_lossy(&got).into_owned();
                match until {
                    Some(u) if !got.windows(u.len().max(1)).any(|w| w == u.as_slice()) => Err(
                        format!("read {text:?}, without {:?}", String::from_utf8_lossy(&u)),
                    ),
                    _ => Ok(json!({ "text": text })),
                }
            }
            "serial-lines" => self.port(cmd)?.lines(),
            "serial-close" => {
                let path = port_path(&cmd["os"])?;
                self.ports.remove(&path);
                Ok(json!({}))
            }
            "nmea" => {
                let path = port_path(&cmd["os"])?;
                if !self.ports.contains_key(&path) {
                    let port =
                        serial::Port::open(&path, cmd["baud"].as_u64().unwrap_or(9600) as u32)?;
                    self.ports.insert(path.clone(), port);
                }
                let port = self.ports.get_mut(&path).expect("just opened");
                nmea_fix(
                    port,
                    cmd["status"].as_str().unwrap_or("A"),
                    timeout(cmd, 10_000),
                )
            }
            "file-write" => {
                let path = storage_root(&cmd["os"])?.join(text(cmd, "name")?);
                let mut f = std::fs::File::create(&path)
                    .map_err(|e| format!("create {}: {e}", path.display()))?;
                std::io::Write::write_all(&mut f, text(cmd, "text")?.as_bytes())
                    .map_err(|e| format!("write {}: {e}", path.display()))?;
                // Through the OS's cache to the device, as an app that saves a file does before
                // the stick is pulled.
                f.sync_all()
                    .map_err(|e| format!("flush {}: {e}", path.display()))?;
                Ok(json!({ "path": path.display().to_string() }))
            }
            "file-read" => {
                let path = storage_root(&cmd["os"])?.join(text(cmd, "name")?);
                let data =
                    std::fs::read(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
                Ok(
                    json!({ "path": path.display().to_string(), "text": String::from_utf8_lossy(&data) }),
                )
            }
            "dir-list" => {
                let root = storage_root(&cmd["os"])?;
                let mut names: Vec<String> = std::fs::read_dir(&root)
                    .map_err(|e| format!("list {}: {e}", root.display()))?
                    .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
                    .collect();
                names.sort();
                Ok(json!({ "root": root.display().to_string(), "names": names }))
            }
            "storage-mount" => {
                let (found, mounted) = mount::mount(&cmd["os"])?;
                self.mounts.extend(mounted);
                Ok(found)
            }
            "battery" => battery::status(&cmd["os"]),
            "card-readers" => pcsc::readers().map(|r| json!({ "readers": r })),
            "card-present" => pcsc::present(text(cmd, "reader")?).map(|p| json!({ "present": p })),
            "piv-certificate" => pcsc::piv_certificate(text(cmd, "reader")?),
            "display-mode" => display::mode(&cmd["os"]),
            "x-input" => x_input::device(text(cmd, "name")?),
            "xinput-pads" => xinput::pads(),
            "xinput-rumble" => xinput::rumble(
                cmd["index"].as_u64().unwrap_or(0) as u32,
                cmd["strong"].as_f64().unwrap_or(0.0),
                cmd["weak"].as_f64().unwrap_or(0.0),
            ),
            "print-queue" => printing::queue(text(cmd, "name")?),
            "print" => printing::print(text(cmd, "queue")?, text(cmd, "text")?),
            "net-adapter" => {
                let (found, configured) =
                    net::adapter(&cmd["os"], cmd["configure"].as_bool().unwrap_or(false))?;
                self.networks.extend(configured);
                Ok(found)
            }
            "resolve" => Ok(net::resolve(text(cmd, "name")?)),
            "connect" => net::connect(
                text(cmd, "address")?,
                cmd["port"].as_u64().unwrap_or(80) as u16,
                timeout(cmd, 5000),
            ),
            "http" => net::http(cmd, timeout(cmd, 5000)),
            "scan" => scanning::scan(
                text(cmd, "name")?,
                cmd["source"].as_str().unwrap_or("platen"),
                cmd["dpi"].as_u64().unwrap_or(100) as u32,
                &cmd["at"],
            ),
            ble if ble.starts_with("ble-") => ble::run(ble, cmd, &mut self.ble),
            "input-open" => {
                let name = text(cmd, "name")?;
                let (found, reader) = input::open(name, timeout(cmd, 10_000))?;
                self.inputs.insert(name.to_string(), reader);
                Ok(found)
            }
            "input-events" => {
                let name = text(cmd, "name")?;
                let reader = self.inputs.get(name).ok_or_else(|| {
                    format!("{name} is not being read: an input-open step comes first")
                })?;
                Ok(reader.events(
                    cmd["count"].as_u64().unwrap_or(0) as usize,
                    timeout(cmd, 5000),
                ))
            }
            "input-led" => {
                let name = text(cmd, "name")?;
                let reader = self.inputs.get(name).ok_or_else(|| {
                    format!("{name} is not being read: an input-open step comes first")
                })?;
                reader.led(text(cmd, "led")?, cmd["on"].as_bool().unwrap_or(true))
            }
            other => Err(format!("unknown native command {other:?}")),
        }
    }

    fn port(&mut self, cmd: &Value) -> Result<&mut serial::Port, String> {
        let path = port_path(&cmd["os"])?;
        self.ports
            .get_mut(&path)
            .ok_or_else(|| format!("{path} is not open: a serial-open step comes first"))
    }
}

/// `\r`, `\n`, `\t` and `\\` in a scenario's text, as the CLI's `send` takes them.
fn unescape(s: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            let mut buf = [0; 4];
            out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            continue;
        }
        match chars.next() {
            Some('r') => out.push(b'\r'),
            Some('n') => out.push(b'\n'),
            Some('t') => out.push(b'\t'),
            Some('\\') | None => out.push(b'\\'),
            Some(other) => {
                out.push(b'\\');
                out.push(other as u8);
            }
        }
    }
    out
}

fn first(os: &Value, key: &str) -> Option<String> {
    os[key].as_array()?.first()?.as_str().map(str::to_string)
}

/// The port an app opens: a COM port on Windows, a tty on Linux and macOS.
fn port_path(os: &Value) -> Result<String, String> {
    if let Some(com) = first(os, "com_ports") {
        return Ok(com);
    }
    first(os, "tty_nodes").ok_or_else(|| format!("the device has no COM port or tty: {os}"))
}

/// Where the OS mounted a USB stick: its drive letter, or its mount point in the mount table.
fn storage_root(os: &Value) -> Result<PathBuf, String> {
    if let Some(letter) = os["disks"]
        .as_array()
        .and_then(|d| d.iter().find_map(|d| first(d, "drive_letters")))
    {
        return Ok(PathBuf::from(format!("{letter}\\")));
    }
    let node = first(os, "block_nodes")
        .ok_or_else(|| format!("the device has no drive letter or block node: {os}"))?;
    #[cfg(target_os = "macos")]
    return macos_mount(&node).ok_or_else(|| {
        format!(
            "{node} is not mounted: nothing mounted it (Disk Arbitration does, in a login session)"
        )
    });
    #[cfg(not(target_os = "macos"))]
    let mounts =
        std::fs::read_to_string("/proc/mounts").map_err(|e| format!("/proc/mounts: {e}"))?;
    #[cfg(not(target_os = "macos"))]
    mounts
        .lines()
        .filter_map(|l| {
            let mut f = l.split(' ');
            Some((f.next()?, f.next()?))
        })
        // The whole disk (a superfloppy, as `plug storage` makes) or a partition of it.
        .find(|(dev, _)| {
            dev.strip_prefix(node.as_str())
                .is_some_and(|rest| rest.chars().all(|c| c.is_ascii_digit()))
        })
        // /proc/mounts writes a space in a path as \040.
        .map(|(_, at)| PathBuf::from(at.replace("\\040", " ")))
        .ok_or_else(|| {
            format!("{node} is not mounted: nothing mounted it (a desktop session's udisks does)")
        })
}

/// Where a disk or one of its partitions is mounted, from the kernel's mount table
/// (getmntinfo(3)): macOS has no /proc/mounts.
#[cfg(target_os = "macos")]
fn macos_mount(node: &str) -> Option<PathBuf> {
    let mut list: *mut libc::statfs = std::ptr::null_mut();
    // SAFETY: getmntinfo points `list` at `n` records it owns until the next call on this
    // thread; MNT_NOWAIT reads the cached table.
    unsafe {
        let n = libc::getmntinfo(&mut list, libc::MNT_NOWAIT);
        (0..n.max(0) as usize).find_map(|i| {
            let m = &*list.add(i);
            let from = std::ffi::CStr::from_ptr(m.f_mntfromname.as_ptr()).to_string_lossy();
            // The whole disk (a superfloppy, as `plug storage` makes) or a slice of it.
            from.strip_prefix(node)
                .is_some_and(|rest| {
                    rest.is_empty()
                        || rest
                            .strip_prefix('s')
                            .is_some_and(|n| n.chars().all(|c| c.is_ascii_digit()))
                })
                .then(|| {
                    PathBuf::from(
                        std::ffi::CStr::from_ptr(m.f_mntonname.as_ptr())
                            .to_string_lossy()
                            .into_owned(),
                    )
                })
        })
    }
}

// ---- GPS: NMEA 0183 sentences, as a navigation app or gpsd reads them ----

/// Read sentences until an RMC whose status is `status` (A: a fix, V: none), and report it
/// with the rest of its epoch (the GGA that follows it). NMEA 0183: `$<talker><type>,<fields>*<checksum>`, the checksum
/// the XOR of the bytes between `$` and `*`.
fn nmea_fix(port: &mut serial::Port, status: &str, limit: Duration) -> Result<Value, String> {
    let start = Instant::now();
    let mut pending = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    let mut gga: Option<Vec<String>> = None;
    let mut bad = 0;
    // The RMC that matched, and when: the epoch's other sentences follow within the second.
    let mut fix: Option<(Vec<String>, Instant)> = None;
    let report = |rmc: &[String], gga: Option<&Vec<String>>, seen: &[String], bad: u32| {
        json!({
            "status": status,
            "lat": coordinate(rmc.get(3), rmc.get(4), 2),
            "lon": coordinate(rmc.get(5), rmc.get(6), 3),
            "time": rmc.get(1),
            "fix_quality": gga.and_then(|g| g.get(6)?.parse::<u32>().ok()),
            "satellites": gga.and_then(|g| g.get(7)?.parse::<u32>().ok()),
            "sentences": seen,
            "bad_checksums": bad,
        })
    };
    while start.elapsed() < limit {
        if let Some((rmc, at)) = &fix {
            if at.elapsed() > Duration::from_millis(1500) {
                return Ok(report(rmc, gga.as_ref(), &seen, bad));
            }
        }
        pending.extend(port.read_until(Some(b"\n"), Duration::from_millis(500))?);
        while let Some(end) = pending.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = pending.drain(..=end).collect();
            let line = String::from_utf8_lossy(&line).trim().to_string();
            let Some(body) = line.strip_prefix('$') else {
                continue;
            };
            let Some((data, sum)) = body.split_once('*') else {
                continue;
            };
            let xor = data.bytes().fold(0u8, |a, b| a ^ b);
            if u8::from_str_radix(sum, 16) != Ok(xor) {
                bad += 1;
                continue;
            }
            let fields: Vec<String> = data.split(',').map(str::to_string).collect();
            let kind = fields[0].get(2..).unwrap_or("").to_string();
            if !seen.contains(&fields[0]) {
                seen.push(fields[0].clone());
            }
            match kind.as_str() {
                "GGA" => {
                    gga = Some(fields);
                    if let Some((rmc, _)) = &fix {
                        return Ok(report(rmc, gga.as_ref(), &seen, bad));
                    }
                }
                "RMC" if fix.is_none() && fields.get(2).map(String::as_str) == Some(status) => {
                    gga = None;
                    fix = Some((fields, Instant::now()));
                }
                _ => {}
            }
        }
    }
    if let Some((rmc, _)) = &fix {
        return Ok(report(rmc, gga.as_ref(), &seen, bad));
    }
    Err(format!(
        "no RMC with status {status} within {limit:?}; saw {seen:?}, {bad} with bad checksums"
    ))
}

/// `ddmm.mmmm,N` (latitude, 2 degree digits) or `dddmm.mmmm,E` (longitude, 3) in degrees.
fn coordinate(
    value: Option<&String>,
    hemisphere: Option<&String>,
    degree_digits: usize,
) -> Option<f64> {
    let v = value?;
    let degrees: f64 = v.get(..degree_digits)?.parse().ok()?;
    let minutes: f64 = v.get(degree_digits..)?.parse().ok()?;
    let d = degrees + minutes / 60.0;
    Some(match hemisphere?.as_str() {
        "S" | "W" => -d,
        _ => d,
    })
}

// ---- serial ports ----

#[cfg(windows)]
mod serial {
    use serde_json::{json, Value};
    use std::time::{Duration, Instant};
    use windows::core::PCWSTR;
    use windows::Win32::Devices::Communication::{
        GetCommModemStatus, SetCommState, SetCommTimeouts, COMMTIMEOUTS, DCB, MODEM_STATUS_FLAGS,
        MS_CTS_ON, MS_DSR_ON, MS_RING_ON, MS_RLSD_ON,
    };
    use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, ReadFile, WriteFile, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_MODE, OPEN_EXISTING,
    };

    pub struct Port(HANDLE);

    // The handle is used from one thread at a time, through &mut.
    unsafe impl Send for Port {}

    impl Port {
        pub fn open(name: &str, baud: u32) -> Result<Port, String> {
            // \\.\COMn: the plain name only works for COM1 to COM9.
            let path: Vec<u16> = format!(r"\\.\{name}").encode_utf16().chain([0]).collect();
            let handle = unsafe {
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
            .map_err(|e| format!("open {name}: {e}"))?;
            let port = Port(handle);
            let mut dcb = DCB {
                DCBlength: std::mem::size_of::<DCB>() as u32,
                BaudRate: baud,
                ByteSize: 8,
                ..Default::default()
            };
            // fBinary (bit 0), fDtrControl = DTR_CONTROL_ENABLE (bits 4-5), fRtsControl =
            // RTS_CONTROL_ENABLE (bits 12-13): DTR and RTS up while open, as terminal apps do.
            dcb._bitfield = 1 | (1 << 4) | (1 << 12);
            // A read returns as soon as a byte is there, or after 100 ms with none.
            let timeouts = COMMTIMEOUTS {
                ReadIntervalTimeout: u32::MAX,
                ReadTotalTimeoutMultiplier: u32::MAX,
                ReadTotalTimeoutConstant: 100,
                ..Default::default()
            };
            unsafe {
                SetCommState(port.0, &dcb).map_err(|e| format!("SetCommState {name}: {e}"))?;
                SetCommTimeouts(port.0, &timeouts)
                    .map_err(|e| format!("SetCommTimeouts {name}: {e}"))?;
            }
            Ok(port)
        }

        pub fn write(&mut self, data: &[u8]) -> Result<(), String> {
            let mut done = 0;
            while done < data.len() {
                let mut wrote = 0;
                unsafe { WriteFile(self.0, Some(&data[done..]), Some(&mut wrote), None) }
                    .map_err(|e| format!("write: {e}"))?;
                done += wrote as usize;
            }
            Ok(())
        }

        /// What arrives within `limit`, stopping early once it contains `until`.
        pub fn read_until(
            &mut self,
            until: Option<&[u8]>,
            limit: Duration,
        ) -> Result<Vec<u8>, String> {
            let start = Instant::now();
            let mut got = Vec::new();
            let mut buf = [0u8; 4096];
            while start.elapsed() < limit {
                let mut n = 0;
                unsafe { ReadFile(self.0, Some(&mut buf), Some(&mut n), None) }
                    .map_err(|e| format!("read: {e}"))?;
                got.extend_from_slice(&buf[..n as usize]);
                if until.is_some_and(|u| got.windows(u.len().max(1)).any(|w| w == u)) {
                    break;
                }
            }
            Ok(got)
        }

        /// The modem status lines the device end drives.
        pub fn lines(&mut self) -> Result<Value, String> {
            let mut s = MODEM_STATUS_FLAGS(0);
            unsafe { GetCommModemStatus(self.0, &mut s) }
                .map_err(|e| format!("GetCommModemStatus: {e}"))?;
            let on = |f: MODEM_STATUS_FLAGS| s.0 & f.0 != 0;
            Ok(
                json!({ "dcd": on(MS_RLSD_ON), "dsr": on(MS_DSR_ON), "ri": on(MS_RING_ON), "cts": on(MS_CTS_ON) }),
            )
        }
    }

    impl Drop for Port {
        fn drop(&mut self) {
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

#[cfg(unix)]
mod serial {
    use serde_json::{json, Value};
    use std::ffi::CString;
    use std::time::{Duration, Instant};

    pub struct Port(libc::c_int);

    fn last(what: &str) -> String {
        format!("{what}: {}", std::io::Error::last_os_error())
    }

    fn speed(baud: u32) -> Result<libc::speed_t, String> {
        Ok(match baud {
            1200 => libc::B1200,
            2400 => libc::B2400,
            4800 => libc::B4800,
            9600 => libc::B9600,
            19200 => libc::B19200,
            38400 => libc::B38400,
            57600 => libc::B57600,
            115_200 => libc::B115200,
            230_400 => libc::B230400,
            other => return Err(format!("no termios speed for {other} baud")),
        })
    }

    impl Port {
        pub fn open(path: &str, baud: u32) -> Result<Port, String> {
            let c = CString::new(path).map_err(|e| e.to_string())?;
            let fd =
                unsafe { libc::open(c.as_ptr(), libc::O_RDWR | libc::O_NOCTTY | libc::O_NONBLOCK) };
            if fd < 0 {
                return Err(last(&format!("open {path}")));
            }
            let port = Port(fd);
            // Raw 8N1 at `baud`, as terminal programs set a port up (termios(3)).
            let mut t: libc::termios = unsafe { std::mem::zeroed() };
            unsafe {
                if libc::tcgetattr(fd, &mut t) != 0 {
                    return Err(last(&format!("tcgetattr {path}")));
                }
                libc::cfmakeraw(&mut t);
                t.c_cflag |= libc::CLOCAL | libc::CREAD;
                let s = speed(baud)?;
                libc::cfsetispeed(&mut t, s);
                libc::cfsetospeed(&mut t, s);
                if libc::tcsetattr(fd, libc::TCSANOW, &t) != 0 {
                    return Err(last(&format!("tcsetattr {path}")));
                }
            }
            Ok(port)
        }

        pub fn write(&mut self, data: &[u8]) -> Result<(), String> {
            let mut done = 0;
            while done < data.len() {
                let n =
                    unsafe { libc::write(self.0, data[done..].as_ptr().cast(), data.len() - done) };
                if n < 0 {
                    let e = std::io::Error::last_os_error();
                    if e.kind() == std::io::ErrorKind::WouldBlock {
                        std::thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                    return Err(format!("write: {e}"));
                }
                done += n as usize;
            }
            Ok(())
        }

        pub fn read_until(
            &mut self,
            until: Option<&[u8]>,
            limit: Duration,
        ) -> Result<Vec<u8>, String> {
            let start = Instant::now();
            let mut got = Vec::new();
            let mut buf = [0u8; 4096];
            while start.elapsed() < limit {
                let mut p = libc::pollfd {
                    fd: self.0,
                    events: libc::POLLIN,
                    revents: 0,
                };
                if unsafe { libc::poll(&mut p, 1, 100) } > 0 {
                    let n = unsafe { libc::read(self.0, buf.as_mut_ptr().cast(), buf.len()) };
                    if n > 0 {
                        got.extend_from_slice(&buf[..n as usize]);
                    } else if n < 0
                        && std::io::Error::last_os_error().kind() != std::io::ErrorKind::WouldBlock
                    {
                        return Err(last("read"));
                    }
                }
                if until.is_some_and(|u| got.windows(u.len().max(1)).any(|w| w == u)) {
                    break;
                }
            }
            Ok(got)
        }

        pub fn lines(&mut self) -> Result<Value, String> {
            let mut bits: libc::c_int = 0;
            if unsafe { libc::ioctl(self.0, libc::TIOCMGET, &mut bits) } != 0 {
                return Err(last("TIOCMGET"));
            }
            let on = |f: libc::c_int| bits & f != 0;
            Ok(
                json!({ "dcd": on(libc::TIOCM_CAR), "dsr": on(libc::TIOCM_DSR), "ri": on(libc::TIOCM_RNG), "cts": on(libc::TIOCM_CTS) }),
            )
        }
    }

    impl Drop for Port {
        fn drop(&mut self) {
            unsafe { libc::close(self.0) };
        }
    }
}

// ---- smart cards: PC/SC, loaded at run time so building needs no PC/SC headers ----

mod pcsc {
    use serde_json::{json, Value};
    use sha2::{Digest, Sha256};
    use std::ffi::{c_char, c_void, CString};

    // The PC/SC types: Windows' winscard, pcsclite (unsigned long DWORD, long LONG), and
    // macOS' PCSC framework (32-bit).
    #[cfg(windows)]
    mod types {
        pub type Dword = u32;
        pub type Long = i32;
        pub type Handle = usize;
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    mod types {
        pub type Dword = std::ffi::c_ulong;
        pub type Long = std::ffi::c_long;
        pub type Handle = std::ffi::c_long;
    }
    #[cfg(target_os = "macos")]
    mod types {
        pub type Dword = u32;
        pub type Long = i32;
        pub type Handle = i32;
    }
    use types::{Dword, Handle, Long};

    const SCOPE_USER: Dword = 0;
    const SHARE_SHARED: Dword = 2;
    const PROTOCOL_T0: Dword = 1;
    const PROTOCOL_T1: Dword = 2;
    const LEAVE_CARD: Dword = 0;
    // A reader with no card, or with a card that was removed: PC/SC's SCARD_E_NO_SMARTCARD and
    // SCARD_W_REMOVED_CARD.
    const NO_SMARTCARD: u32 = 0x8010_000C;
    const REMOVED_CARD: u32 = 0x8010_0069;

    #[repr(C)]
    struct IoRequest {
        protocol: Dword,
        length: Dword,
    }

    type Establish =
        unsafe extern "system" fn(Dword, *const c_void, *const c_void, *mut Handle) -> Long;
    type Release = unsafe extern "system" fn(Handle) -> Long;
    type ListReaders =
        unsafe extern "system" fn(Handle, *const c_char, *mut c_char, *mut Dword) -> Long;
    type Connect = unsafe extern "system" fn(
        Handle,
        *const c_char,
        Dword,
        Dword,
        *mut Handle,
        *mut Dword,
    ) -> Long;
    type Disconnect = unsafe extern "system" fn(Handle, Dword) -> Long;
    type Transmit = unsafe extern "system" fn(
        Handle,
        *const IoRequest,
        *const u8,
        Dword,
        *mut IoRequest,
        *mut u8,
        *mut Dword,
    ) -> Long;
    type Begin = unsafe extern "system" fn(Handle) -> Long;
    type End = unsafe extern "system" fn(Handle, Dword) -> Long;

    struct Api {
        establish: Establish,
        release: Release,
        list: ListReaders,
        connect: Connect,
        disconnect: Disconnect,
        transmit: Transmit,
        begin: Begin,
        end: End,
    }

    #[cfg(windows)]
    const LIBRARY: &str = "winscard.dll";
    #[cfg(all(unix, not(target_os = "macos")))]
    const LIBRARY: &str = "libpcsclite.so.1";
    #[cfg(target_os = "macos")]
    const LIBRARY: &str = "/System/Library/Frameworks/PCSC.framework/PCSC";
    // Windows exports the ANSI functions with an A suffix.
    #[cfg(windows)]
    const NAMES: [&str; 8] = [
        "SCardEstablishContext",
        "SCardReleaseContext",
        "SCardListReadersA",
        "SCardConnectA",
        "SCardDisconnect",
        "SCardTransmit",
        "SCardBeginTransaction",
        "SCardEndTransaction",
    ];
    #[cfg(unix)]
    const NAMES: [&str; 8] = [
        "SCardEstablishContext",
        "SCardReleaseContext",
        "SCardListReaders",
        "SCardConnect",
        "SCardDisconnect",
        "SCardTransmit",
        "SCardBeginTransaction",
        "SCardEndTransaction",
    ];

    #[cfg(windows)]
    fn symbols() -> Result<Vec<*const c_void>, String> {
        use windows::core::PCSTR;
        use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryA};
        let lib = CString::new(LIBRARY).unwrap();
        let module = unsafe { LoadLibraryA(PCSTR(lib.as_ptr().cast())) }
            .map_err(|e| format!("load {LIBRARY}: {e}"))?;
        NAMES
            .iter()
            .map(|n| {
                let c = CString::new(*n).unwrap();
                unsafe { GetProcAddress(module, PCSTR(c.as_ptr().cast())) }
                    .map(|f| f as *const c_void)
                    .ok_or_else(|| format!("{LIBRARY} has no {n}"))
            })
            .collect()
    }

    #[cfg(unix)]
    fn symbols() -> Result<Vec<*const c_void>, String> {
        let lib = CString::new(LIBRARY).unwrap();
        let handle = unsafe { libc::dlopen(lib.as_ptr(), libc::RTLD_NOW) };
        if handle.is_null() {
            return Err(format!("cannot load {LIBRARY}: install pcscd and libpcsclite (and libccid for USB readers)"));
        }
        NAMES
            .iter()
            .map(|n| {
                let c = CString::new(*n).unwrap();
                let f = unsafe { libc::dlsym(handle, c.as_ptr()) };
                if f.is_null() {
                    Err(format!("{LIBRARY} has no {n}"))
                } else {
                    Ok(f as *const c_void)
                }
            })
            .collect()
    }

    fn api() -> Result<Api, String> {
        let s = symbols()?;
        // SAFETY: each symbol is the PC/SC function of that name, with the signature above.
        unsafe {
            Ok(Api {
                establish: std::mem::transmute::<*const c_void, Establish>(s[0]),
                release: std::mem::transmute::<*const c_void, Release>(s[1]),
                list: std::mem::transmute::<*const c_void, ListReaders>(s[2]),
                connect: std::mem::transmute::<*const c_void, Connect>(s[3]),
                disconnect: std::mem::transmute::<*const c_void, Disconnect>(s[4]),
                transmit: std::mem::transmute::<*const c_void, Transmit>(s[5]),
                begin: std::mem::transmute::<*const c_void, Begin>(s[6]),
                end: std::mem::transmute::<*const c_void, End>(s[7]),
            })
        }
    }

    fn code(r: Long) -> u32 {
        r as u32
    }

    /// A PC/SC context, released when dropped.
    struct Context {
        api: Api,
        handle: Handle,
    }

    impl Context {
        fn new() -> Result<Context, String> {
            let api = api()?;
            let mut handle: Handle = 0;
            let r = unsafe {
                (api.establish)(SCOPE_USER, std::ptr::null(), std::ptr::null(), &mut handle)
            };
            if r != 0 {
                return Err(format!(
                    "SCardEstablishContext: {:#010x} (is the smart card service running?)",
                    code(r)
                ));
            }
            Ok(Context { api, handle })
        }

        fn readers(&self) -> Result<Vec<String>, String> {
            let mut len: Dword = 0;
            let r = unsafe {
                (self.api.list)(
                    self.handle,
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    &mut len,
                )
            };
            // SCARD_E_NO_READERS_AVAILABLE
            if code(r) == 0x8010_002E {
                return Ok(Vec::new());
            }
            if r != 0 {
                return Err(format!("SCardListReaders: {:#010x}", code(r)));
            }
            let mut buf = vec![0u8; len as usize];
            let r = unsafe {
                (self.api.list)(
                    self.handle,
                    std::ptr::null(),
                    buf.as_mut_ptr().cast(),
                    &mut len,
                )
            };
            if r != 0 {
                return Err(format!("SCardListReaders: {:#010x}", code(r)));
            }
            // A multi-string: names ended by NUL, the list by one more.
            Ok(buf
                .split(|&b| b == 0)
                .filter(|s| !s.is_empty())
                .map(|s| String::from_utf8_lossy(s).into_owned())
                .collect())
        }

        /// The reader whose name contains `like`.
        fn reader(&self, like: &str) -> Result<String, String> {
            let all = self.readers()?;
            all.iter()
                .find(|r| r.to_lowercase().contains(&like.to_lowercase()))
                .cloned()
                .ok_or_else(|| format!("no reader named like {like:?}; PC/SC lists {all:?}"))
        }

        /// Connect to the card in `reader`: Ok(None) when there is no card.
        fn connect(&self, reader: &str) -> Result<Option<Card<'_>>, String> {
            let name = CString::new(reader).map_err(|e| e.to_string())?;
            let mut card: Handle = 0;
            let mut protocol: Dword = 0;
            let r = unsafe {
                (self.api.connect)(
                    self.handle,
                    name.as_ptr(),
                    SHARE_SHARED,
                    PROTOCOL_T0 | PROTOCOL_T1,
                    &mut card,
                    &mut protocol,
                )
            };
            match code(r) {
                0 => Ok(Some(Card {
                    context: self,
                    handle: card,
                    protocol,
                })),
                NO_SMARTCARD | REMOVED_CARD => Ok(None),
                other => Err(format!("SCardConnect {reader}: {other:#010x}")),
            }
        }
    }

    impl Drop for Context {
        fn drop(&mut self) {
            unsafe { (self.api.release)(self.handle) };
        }
    }

    struct Card<'a> {
        context: &'a Context,
        handle: Handle,
        protocol: Dword,
    }

    impl Card<'_> {
        /// One APDU; the response without its status word, and the status word.
        fn transmit(&self, apdu: &[u8]) -> Result<(Vec<u8>, u16), String> {
            let pci = IoRequest {
                protocol: self.protocol,
                length: std::mem::size_of::<IoRequest>() as Dword,
            };
            let mut buf = vec![0u8; 65_538];
            let mut len = buf.len() as Dword;
            let r = unsafe {
                (self.context.api.transmit)(
                    self.handle,
                    &pci,
                    apdu.as_ptr(),
                    apdu.len() as Dword,
                    std::ptr::null_mut(),
                    buf.as_mut_ptr(),
                    &mut len,
                )
            };
            if r != 0 {
                return Err(format!("SCardTransmit: {:#010x}", code(r)));
            }
            let len = len as usize;
            if len < 2 {
                return Err("a response without a status word".into());
            }
            Ok((
                buf[..len - 2].to_vec(),
                u16::from_be_bytes([buf[len - 2], buf[len - 1]]),
            ))
        }

        /// An APDU whose response may come in parts: ISO 7816-4's 61xx says xx more bytes
        /// wait for a GET RESPONSE.
        fn command(&self, apdu: &[u8]) -> Result<Vec<u8>, String> {
            let (mut data, mut sw) = self.transmit(apdu)?;
            while sw >> 8 == 0x61 {
                let (more, next) = self.transmit(&[0x00, 0xC0, 0x00, 0x00, sw as u8])?;
                data.extend(more);
                sw = next;
            }
            if sw != 0x9000 {
                return Err(format!("APDU {:02X?} answered {sw:04X}", &apdu[..4]));
            }
            Ok(data)
        }
    }

    impl Drop for Card<'_> {
        fn drop(&mut self) {
            unsafe { (self.context.api.disconnect)(self.handle, LEAVE_CARD) };
        }
    }

    pub fn readers() -> Result<Vec<String>, String> {
        Context::new()?.readers()
    }

    pub fn present(like: &str) -> Result<bool, String> {
        let ctx = Context::new()?;
        let reader = ctx.reader(like)?;
        let present = ctx.connect(&reader)?.is_some();
        Ok(present)
    }

    /// A BER-TLV's value: (tag, value, rest). Lengths as ISO 7816-4 writes them: one byte
    /// under 0x80, else 0x81 or 0x82 and one or two bytes.
    fn tlv(data: &[u8]) -> Option<(u8, &[u8], &[u8])> {
        let (&tag, rest) = data.split_first()?;
        let (&first, rest) = rest.split_first()?;
        let (len, rest) = match first {
            0x81 => (*rest.first()? as usize, &rest[1..]),
            0x82 => (
                u16::from_be_bytes([*rest.first()?, *rest.get(1)?]) as usize,
                rest.get(2..)?,
            ),
            n if n < 0x80 => (n as usize, rest),
            _ => return None,
        };
        Some((tag, rest.get(..len)?, rest.get(len..)?))
    }

    /// The certificate in PIV slot 9A (authentication), as a PIV middleware reads it
    /// (NIST SP 800-73-4): SELECT the PIV application, then GET DATA of object 5FC105,
    /// which answers 53 { 70 certificate, 71 info, FE LRC }.
    pub fn piv_certificate(like: &str) -> Result<Value, String> {
        let ctx = Context::new()?;
        let reader = ctx.reader(like)?;
        let card = ctx
            .connect(&reader)?
            .ok_or_else(|| format!("no card in {reader}"))?;
        // In one transaction, as middleware does: another program's APDU between ours (on
        // Windows the smart card service reads the card too) would deselect the application
        // or drop a pending response (seen 2026-12-09: GET RESPONSE answered 6985).
        let r = unsafe { (ctx.api.begin)(card.handle) };
        if r != 0 {
            return Err(format!("SCardBeginTransaction: {:#010x}", code(r)));
        }
        let object = card
            .command(&[
                0x00, 0xA4, 0x04, 0x00, 0x09, 0xA0, 0x00, 0x00, 0x03, 0x08, 0x00, 0x00, 0x10, 0x00,
                0x00,
            ])
            .and_then(|_| {
                card.command(&[
                    0x00, 0xCB, 0x3F, 0xFF, 0x05, 0x5C, 0x03, 0x5F, 0xC1, 0x05, 0x00,
                ])
            });
        unsafe { (ctx.api.end)(card.handle, LEAVE_CARD) };
        let object = object?;
        let (tag, mut inner, _) = tlv(&object).ok_or("GET DATA answered no TLV")?;
        if tag != 0x53 {
            return Err(format!("GET DATA answered tag {tag:02X}, not 53"));
        }
        while let Some((t, value, rest)) = tlv(inner) {
            if t == 0x70 {
                let sha = Sha256::digest(value);
                let hex: String = sha.iter().map(|b| format!("{b:02x}")).collect();
                return Ok(json!({ "reader": reader, "bytes": value.len(), "sha256": hex }));
            }
            inner = rest;
        }
        Err("the certificate object has no certificate (tag 70)".into())
    }
}

// ---- a USB stick where nothing mounts it ----

#[cfg(windows)]
mod mount {
    use serde_json::{json, Value};

    /// Windows mounts a stick itself, as a drive letter; nothing to undo.
    pub struct Mounted;

    pub fn mount(os: &Value) -> Result<(Value, Option<Mounted>), String> {
        let root = super::storage_root(os)?;
        Ok((
            json!({ "root": root.display().to_string(), "by": "windows" }),
            None,
        ))
    }
}

#[cfg(unix)]
mod mount {
    use serde_json::{json, Value};
    use std::path::PathBuf;
    use std::process::Command;

    /// A stick this run mounted, unmounted again when the run ends.
    pub struct Mounted {
        node: String,
        /// Where `sudo mount` put it; `None` when udisks mounted it.
        dir: Option<PathBuf>,
    }

    impl Drop for Mounted {
        fn drop(&mut self) {
            // Best effort: the session's unplug follows, and the kernel then drops the mount.
            match &self.dir {
                Some(dir) => {
                    let _ = Command::new("sudo")
                        .args(["-n", "umount"])
                        .arg(dir)
                        .output();
                    let _ = std::fs::remove_dir(dir);
                }
                None if cfg!(target_os = "macos") => {
                    let _ = Command::new("/usr/sbin/diskutil")
                        .args(["unmount", &self.node])
                        .output();
                }
                None => {
                    let _ = Command::new("udisksctl")
                        .args(["unmount", "--no-user-interaction", "-b", &self.node])
                        .output();
                }
            }
        }
    }

    fn found(by: &str, os: &Value) -> Result<Value, String> {
        let root = super::storage_root(os)?;
        Ok(json!({ "root": root.display().to_string(), "by": by }))
    }

    /// Where the stick is mounted. A desktop session's udisks mounts it on its own; where
    /// none runs (a CI runner, WSL) it is mounted as a file manager would, through udisks,
    /// or failing that with `sudo -n mount`, owned by this user as udisks would make it.
    pub fn mount(os: &Value) -> Result<(Value, Option<Mounted>), String> {
        if let Ok(v) = found("already", os) {
            return Ok((v, None));
        }
        let node = os["block_nodes"][0]
            .as_str()
            .ok_or_else(|| format!("the device has no block node: {os}"))?
            .to_string();
        if cfg!(target_os = "macos") {
            return diskutil(os, node);
        }
        let udisks = Command::new("udisksctl")
            .args(["mount", "--no-user-interaction", "-b", &node])
            .output();
        let udisks_said = match udisks {
            Ok(out) if out.status.success() => {
                return Ok((found("udisks", os)?, Some(Mounted { node, dir: None })))
            }
            Ok(out) => String::from_utf8_lossy(&out.stderr).trim().to_string(),
            Err(e) => format!("udisksctl: {e}"),
        };
        // A desktop's own automount may have won the race.
        if let Ok(v) = found("already", os) {
            return Ok((v, None));
        }
        let dir = std::env::temp_dir().join(format!(
            "agent-hardware-probe-{}-{}",
            std::process::id(),
            node.trim_start_matches("/dev/")
        ));
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        // SAFETY: getuid and getgid cannot fail.
        let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
        let out = Command::new("sudo")
            .args(["-n", "mount", "-o", &format!("uid={uid},gid={gid}"), &node])
            .arg(&dir)
            .output()
            .map_err(|e| format!("sudo: {e}"))?;
        if !out.status.success() {
            let _ = std::fs::remove_dir(&dir);
            return Err(format!(
                "{node} is not mounted and could not be: udisks said {udisks_said:?}; `sudo -n mount` said {:?}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok((
            found("sudo mount", os)?,
            Some(Mounted {
                node,
                dir: Some(dir),
            }),
        ))
    }

    /// macOS: Disk Arbitration mounts the stick in a login session; with none, or once it
    /// was unmounted, `diskutil mount` does as Finder would, with no administrator.
    fn diskutil(os: &Value, node: String) -> Result<(Value, Option<Mounted>), String> {
        let out = Command::new("/usr/sbin/diskutil")
            .args(["mount", &node])
            .output()
            .map_err(|e| format!("diskutil: {e}"))?;
        match found("diskutil mount", os) {
            Ok(v) => Ok((v, Some(Mounted { node, dir: None }))),
            Err(_) => Err(format!(
                "{node} is not mounted and diskutil could not mount it: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )),
        }
    }
}

// ---- batteries ----

#[cfg(windows)]
mod battery {
    use serde_json::{json, Value};
    use windows::core::PCWSTR;
    use windows::Win32::Devices::DeviceAndDriverInstallation::{
        SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
        SetupDiGetDeviceInstanceIdW, SetupDiGetDeviceInterfaceDetailW, DIGCF_DEVICEINTERFACE,
        DIGCF_PRESENT, SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
        SP_DEVINFO_DATA,
    };
    use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows::Win32::System::Power::{
        BatteryInformation, BATTERY_CAPACITY_RELATIVE, BATTERY_CHARGING, BATTERY_DISCHARGING,
        BATTERY_INFORMATION, BATTERY_POWER_ON_LINE, BATTERY_QUERY_INFORMATION, BATTERY_STATUS,
        BATTERY_WAIT_STATUS, GUID_DEVICE_BATTERY, IOCTL_BATTERY_QUERY_INFORMATION,
        IOCTL_BATTERY_QUERY_STATUS, IOCTL_BATTERY_QUERY_TAG,
    };
    use windows::Win32::System::IO::DeviceIoControl;

    /// Every PnP instance id in the device's tree, as `plug` reported it.
    fn instance_ids(v: &Value, out: &mut Vec<String>) {
        if let Some(id) = v["instance_id"].as_str() {
            out.push(id.to_ascii_uppercase());
        }
        for c in v["children"].as_array().into_iter().flatten() {
            instance_ids(c, out);
        }
    }

    /// One battery IOCTL (Windows battery class, poclass.h): `input` in, an `O` out.
    fn ioctl<I, O: Default>(h: HANDLE, code: u32, input: &I) -> Result<O, String> {
        let mut out = O::default();
        let mut got = 0u32;
        unsafe {
            DeviceIoControl(
                h,
                code,
                Some(input as *const I as *const _),
                std::mem::size_of::<I>() as u32,
                Some(&mut out as *mut O as *mut _),
                std::mem::size_of::<O>() as u32,
                Some(&mut got),
                None,
            )
        }
        .map_err(|e| format!("battery IOCTL {code:#x}: {e}"))?;
        Ok(out)
    }

    /// The battery as Windows' battery class reports it to apps and the battery flyout:
    /// IOCTL_BATTERY_QUERY_STATUS on the battery device HidBatt made of ours, found among
    /// the battery interfaces by its place in the device's PnP tree. Not the system's
    /// combined figure, which a computer's own battery would be part of.
    pub fn status(os: &Value) -> Result<Value, String> {
        let mut ours = Vec::new();
        instance_ids(&os["pnp"], &mut ours);
        let set = unsafe {
            SetupDiGetClassDevsW(
                Some(&GUID_DEVICE_BATTERY),
                PCWSTR::null(),
                None,
                DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
            )
        }
        .map_err(|e| format!("battery devices: {e}"))?;
        let mut result = Err(format!("no Windows battery device is in this device's tree (HidBatt has not made one?): {ours:?}"));
        for index in 0.. {
            let mut iface = SP_DEVICE_INTERFACE_DATA {
                cbSize: std::mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
                ..Default::default()
            };
            if unsafe {
                SetupDiEnumDeviceInterfaces(set, None, &GUID_DEVICE_BATTERY, index, &mut iface)
            }
            .is_err()
            {
                break;
            }
            // The detail is a cbSize header then the path; a u64 buffer keeps it aligned.
            let mut need = 0u32;
            let _ = unsafe {
                SetupDiGetDeviceInterfaceDetailW(set, &iface, None, 0, Some(&mut need), None)
            };
            let mut buf = vec![0u64; (need as usize).div_ceil(8) + 1];
            let detail = buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
            unsafe {
                (*detail).cbSize = std::mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32
            };
            let mut info = SP_DEVINFO_DATA {
                cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32,
                ..Default::default()
            };
            if unsafe {
                SetupDiGetDeviceInterfaceDetailW(
                    set,
                    &iface,
                    Some(detail),
                    need,
                    None,
                    Some(&mut info),
                )
            }
            .is_err()
            {
                continue;
            }
            let mut id = [0u16; 512];
            if unsafe { SetupDiGetDeviceInstanceIdW(set, &info, Some(&mut id), None) }.is_err() {
                continue;
            }
            let id = String::from_utf16_lossy(
                &id[..id.iter().position(|&c| c == 0).unwrap_or(id.len())],
            )
            .to_ascii_uppercase();
            if !ours.contains(&id) {
                continue;
            }
            let path = unsafe { PCWSTR((*detail).DevicePath.as_ptr()) };
            result = unsafe {
                CreateFileW(
                    path,
                    (GENERIC_READ | GENERIC_WRITE).0,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    None,
                    OPEN_EXISTING,
                    FILE_ATTRIBUTE_NORMAL,
                    None,
                )
            }
            .map_err(|e| format!("open battery {id}: {e}"))
            .and_then(|h| {
                let read = query(h, &id);
                unsafe {
                    let _ = CloseHandle(h);
                }
                read
            });
            break;
        }
        unsafe {
            let _ = SetupDiDestroyDeviceInfoList(set);
        }
        result
    }

    fn query(h: HANDLE, id: &str) -> Result<Value, String> {
        // A wait of 0: the tag now, or an error if no battery is in place.
        let tag: u32 = ioctl(h, IOCTL_BATTERY_QUERY_TAG, &0u32)?;
        let info: BATTERY_INFORMATION = ioctl(
            h,
            IOCTL_BATTERY_QUERY_INFORMATION,
            &BATTERY_QUERY_INFORMATION {
                BatteryTag: tag,
                InformationLevel: BatteryInformation,
                AtRate: 0,
            },
        )?;
        let status: BATTERY_STATUS = ioctl(
            h,
            IOCTL_BATTERY_QUERY_STATUS,
            &BATTERY_WAIT_STATUS {
                BatteryTag: tag,
                ..Default::default()
            },
        )?;
        let level = (info.FullChargedCapacity > 0).then(|| {
            (status.Capacity as f64 / info.FullChargedCapacity as f64 * 1000.0).round() / 1000.0
        });
        Ok(json!({
            "device": id,
            "level": level,
            "charging": status.PowerState & BATTERY_CHARGING != 0,
            "discharging": status.PowerState & BATTERY_DISCHARGING != 0,
            "plugged": status.PowerState & BATTERY_POWER_ON_LINE != 0,
            "relative": info.Capabilities & BATTERY_CAPACITY_RELATIVE != 0,
            "capacity": status.Capacity,
            "full": info.FullChargedCapacity,
        }))
    }
}

#[cfg(target_os = "macos")]
mod battery {
    use serde_json::{json, Value};
    use std::process::Command;

    /// The battery as macOS's power sources report it, which apps read through IOKit's
    /// IOPSCopyPowerSourcesInfo and pmset prints: powerd takes a HID power device for a UPS.
    /// It is the one power source that is not the computer's own (InternalBattery-N).
    pub fn status(os: &Value) -> Result<Value, String> {
        let out = Command::new("pmset")
            .args(["-g", "ps"])
            .output()
            .map_err(|e| format!("pmset: {e}"))?;
        let text = String::from_utf8_lossy(&out.stdout);
        let ups: Vec<(String, String)> = text
            .lines()
            .filter_map(|l| {
                // " -Battery (id=562888704)\t60%; discharging; 6:00 remaining present: true"
                let (name, rest) = l.trim().strip_prefix('-')?.split_once(" (id=")?;
                let (_, fields) = rest.split_once('\t')?;
                (!name.starts_with("InternalBattery"))
                    .then(|| (name.to_string(), fields.to_string()))
            })
            .collect();
        let [(name, fields)] = ups.as_slice() else {
            return Err(format!(
                "{} power sources besides the computer's own, not one (for {os}): {}",
                ups.len(),
                text.trim()
            ));
        };
        let parts: Vec<&str> = fields.split(';').map(str::trim).collect();
        let level = parts
            .first()
            .and_then(|p| p.trim_end_matches('%').parse::<f64>().ok())
            .map(|p| p / 100.0);
        let state = parts.get(1).copied().unwrap_or_default().to_string();
        Ok(json!({
            "device": name,
            "level": level,
            "state": state,
            "charging": state == "charging",
            "plugged": state != "discharging",
            "drawing_from": text.lines().next().unwrap_or_default(),
        }))
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod battery {
    use serde_json::{json, Value};
    use std::process::Command;

    /// The battery as UPower, which desktops and apps read it through, reports it. UPower
    /// names a USB power device after its hiddev node (`ups_hiddev0`) and reads it every
    /// 30 s, so a step that waits for a change tries for longer than that.
    pub fn status(os: &Value) -> Result<Value, String> {
        let node = os["hiddev_nodes"][0].as_str().ok_or_else(|| {
            format!("the battery has no hiddev node (usbhid has not bound it?): {os}")
        })?;
        let name = node.rsplit('/').next().unwrap_or(node);
        let path = format!("/org/freedesktop/UPower/devices/ups_{name}");
        let out = Command::new("upower")
            .args(["-i", &path])
            .output()
            .map_err(|e| format!("upower: {e} (is UPower installed?)"))?;
        let text = String::from_utf8_lossy(&out.stdout);
        let field = |key: &str| {
            text.lines().find_map(|l| {
                let (k, v) = l.trim().split_once(':')?;
                (k.trim() == key).then(|| v.trim().to_string())
            })
        };
        let state = field("state")
            .ok_or_else(|| format!("UPower has no device {path}: {}", text.trim()))?;
        let level = field("percentage")
            .and_then(|p| {
                p.trim_end_matches('%')
                    .trim()
                    .replace(',', ".")
                    .parse::<f64>()
                    .ok()
            })
            .map(|p| p / 100.0);
        Ok(json!({
            "device": path,
            "level": level,
            "state": state,
            "charging": state == "charging",
            "plugged": state != "discharging",
            "updated": field("updated"),
        }))
    }
}

// ---- displays ----

#[cfg(windows)]
mod display {
    use serde_json::{json, Value};
    use windows::core::PCWSTR;
    use windows::Win32::Graphics::Gdi::{EnumDisplaySettingsW, DEVMODEW, ENUM_CURRENT_SETTINGS};

    /// The mode Windows drives the display in, by its GDI name (\\.\DISPLAYn).
    pub fn mode(os: &Value) -> Result<Value, String> {
        let gdi = os["display"]["gdi_name"].as_str().ok_or_else(|| {
            format!(
                "the display has no GDI name (not part of the desktop?): {}",
                os["display"]
            )
        })?;
        let name: Vec<u16> = gdi.encode_utf16().chain([0]).collect();
        let mut dm = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        if !unsafe { EnumDisplaySettingsW(PCWSTR(name.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm) }
            .as_bool()
        {
            return Err(format!("EnumDisplaySettings {gdi}: no current mode"));
        }
        // The position is in the union's display member (dmPosition).
        let at = unsafe { dm.Anonymous1.Anonymous2.dmPosition };
        Ok(
            json!({ "name": gdi, "width": dm.dmPelsWidth, "height": dm.dmPelsHeight, "refresh": dm.dmDisplayFrequency, "x": at.x, "y": at.y }),
        )
    }
}

/// macOS: CoreGraphics' current mode for the display, by its display id, as an app that
/// asks for the screens' modes sees it.
#[cfg(target_os = "macos")]
mod display {
    use serde_json::{json, Value};
    use std::ffi::c_void;

    #[repr(C)]
    struct Rect {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGDisplayIsOnline(display: u32) -> u32;
        fn CGDisplayBounds(display: u32) -> Rect;
        fn CGDisplayCopyDisplayMode(display: u32) -> *const c_void;
        fn CGDisplayModeGetPixelWidth(mode: *const c_void) -> usize;
        fn CGDisplayModeGetPixelHeight(mode: *const c_void) -> usize;
        fn CGDisplayModeGetRefreshRate(mode: *const c_void) -> f64;
        fn CGDisplayModeRelease(mode: *const c_void);
    }

    pub fn mode(os: &Value) -> Result<Value, String> {
        let id = os["display_id"]
            .as_u64()
            .ok_or("the display has no display id")? as u32;
        // SAFETY: CoreGraphics calls on a display id; the copied mode is released.
        unsafe {
            if CGDisplayIsOnline(id) == 0 {
                return Err(format!("display {id} is not online"));
            }
            let m = CGDisplayCopyDisplayMode(id);
            if m.is_null() {
                return Err(format!("display {id} has no mode"));
            }
            let (w, h, hz) = (
                CGDisplayModeGetPixelWidth(m),
                CGDisplayModeGetPixelHeight(m),
                CGDisplayModeGetRefreshRate(m),
            );
            CGDisplayModeRelease(m);
            let b = CGDisplayBounds(id);
            Ok(
                json!({ "display_id": id, "width": w, "height": h, "refresh": hz.round(), "x": b.x, "y": b.y }),
            )
        }
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod display {
    use serde_json::{json, Value};

    /// The DRM connector of the display, from sysfs: whether it is connected and enabled, and
    /// its modes (the preferred first), as a compositor sees them.
    pub fn mode(os: &Value) -> Result<Value, String> {
        let sysfs = os["sysfs"]
            .as_str()
            .ok_or("the display has no sysfs path")?;
        let entries =
            std::fs::read_dir("/sys/class/drm").map_err(|e| format!("/sys/class/drm: {e}"))?;
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            // Connectors are cardN-<type>-<n>; their device is under the USB device's path.
            if !name.contains('-') {
                continue;
            }
            let Ok(real) = std::fs::canonicalize(entry.path()) else {
                continue;
            };
            if !real.to_string_lossy().starts_with(sysfs) {
                continue;
            }
            let read = |f: &str| {
                std::fs::read_to_string(entry.path().join(f))
                    .unwrap_or_default()
                    .trim()
                    .to_string()
            };
            let modes: Vec<String> = read("modes").lines().map(str::to_string).collect();
            let (width, height) = modes
                .first()
                .and_then(|m| m.split_once('x'))
                .map_or((None, None), |(w, h)| {
                    (w.parse::<u32>().ok(), h.parse::<u32>().ok())
                });
            return Ok(
                json!({ "name": name, "status": read("status"), "enabled": read("enabled"), "modes": modes, "width": width, "height": height }),
            );
        }
        Err(format!(
            "no DRM connector under {sysfs}: no driver (gud) bound the display"
        ))
    }
}

// ---- X input devices ----

/// An input device as the X server has it, read with `xinput`: whether X lists it, whether it
/// is enabled (X reads its events only from then on), and whether X has made a tool device
/// for it. xf86-input-libinput makes a tablet's tool device ("<name> Pen (0)") only when a
/// tool first comes into proximity, so `tool` says that proximity reached X.
mod x_input {
    use serde_json::{json, Value};
    use std::process::Command;

    fn xinput(args: &[&str]) -> Result<String, String> {
        let out = Command::new("xinput")
            .args(args)
            .output()
            .map_err(|e| format!("xinput: {e} (is the xinput package installed?)"))?;
        if !out.status.success() {
            return Err(format!(
                "xinput {}: {}",
                args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    pub fn device(name: &str) -> Result<Value, String> {
        let names = xinput(&["list", "--name-only"])?;
        let listed = names.lines().any(|n| n.trim() == name);
        let tool = names.lines().any(|n| {
            n.trim()
                .strip_prefix(name)
                .is_some_and(|rest| rest.starts_with(' '))
        });
        // `Device Enabled (<atom>):	1` (xinput(1), list-props).
        let enabled = listed
            && xinput(&["list-props", name])?.lines().any(|l| {
                l.trim_start().starts_with("Device Enabled (")
                    && l.rsplit_once(':').is_some_and(|(_, v)| v.trim() == "1")
            });
        Ok(json!({ "listed": listed, "enabled": enabled, "tool": tool }))
    }
}

// ---- XInput ----

/// Xbox controllers as a Windows game reads them: XInput's four slots.
#[cfg(windows)]
mod xinput {
    use serde_json::{json, Value};
    use windows::Win32::UI::Input::XboxController::{
        XInputGetState, XInputSetState, XINPUT_STATE, XINPUT_VIBRATION, XUSER_MAX_COUNT,
    };

    /// The controllers connected: each one's `index`, its `buttons` as XInput's bit mask, its
    /// triggers 0 to 1 and its sticks -1 to 1, up and right positive.
    pub fn pads() -> Result<Value, String> {
        let stick = |v: i16| f64::from(v) / 32767.0;
        let pads = (0..XUSER_MAX_COUNT).filter_map(|index| {
            let mut state = XINPUT_STATE::default();
            // SAFETY: fills `state`; an empty slot is an error code.
            if unsafe { XInputGetState(index, &mut state) } != 0 {
                return None;
            }
            let p = state.Gamepad;
            Some(json!({
                "index": index,
                "buttons": p.wButtons.0,
                "lt": f64::from(p.bLeftTrigger) / 255.0,
                "rt": f64::from(p.bRightTrigger) / 255.0,
                "left": [stick(p.sThumbLX), stick(p.sThumbLY)],
                "right": [stick(p.sThumbRX), stick(p.sThumbRY)],
            }))
        });
        Ok(json!({ "pads": pads.collect::<Vec<_>>() }))
    }

    /// Run the motors of the controller in slot `index`, 0 to 1 each.
    pub fn rumble(index: u32, strong: f64, weak: f64) -> Result<Value, String> {
        let speed = |v: f64| (v.clamp(0.0, 1.0) * 65535.0).round() as u16;
        let vibration = XINPUT_VIBRATION {
            wLeftMotorSpeed: speed(strong),
            wRightMotorSpeed: speed(weak),
        };
        // SAFETY: reads `vibration` during the call.
        match unsafe { XInputSetState(index, &vibration) } {
            0 => Ok(json!({})),
            e => Err(format!("XInputSetState({index}): error {e}")),
        }
    }
}

#[cfg(not(windows))]
mod xinput {
    use serde_json::Value;

    pub fn pads() -> Result<Value, String> {
        Err("XInput is Windows' alone".into())
    }

    pub fn rumble(_: u32, _: f64, _: f64) -> Result<Value, String> {
        pads()
    }
}

// ---- input devices ----

/// An input device as a Linux app reads it: its event nodes (`/dev/input/eventN`), found by
/// the name the kernel gave it in `/proc/bus/input/devices`. Reading them needs root or the
/// `input` group. The events are those of linux/input-event-codes.h.
#[cfg(target_os = "linux")]
mod input {
    use serde_json::{json, Value};
    use std::io::{Read, Write};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    const EV_SYN: u16 = 0x00;
    const EV_KEY: u16 = 0x01;
    const EV_REL: u16 = 0x02;
    const EV_LED: u16 = 0x11;
    const REL_X: u16 = 0x00;
    const REL_Y: u16 = 0x01;
    const REL_WHEEL: u16 = 0x08;
    /// Mouse buttons start at BTN_MOUSE; codes below are keys.
    const BTN_MOUSE: u16 = 0x110;
    /// One `struct input_event` on a 64-bit kernel: a timeval, the type, the code, the value.
    const EVENT_LEN: usize = 24;

    /// An input device's nodes, each read on its own thread, and what they gave.
    pub struct Reader {
        nodes: Vec<String>,
        events: Arc<Mutex<Vec<(u16, u16, i32)>>>,
    }

    /// The input devices of this name: each one's bus and event node, from the blocks of
    /// `/proc/bus/input/devices` (`I: Bus=0005 ...`, `N: Name="..."`, `H: Handlers=... eventN`).
    fn find(name: &str) -> Vec<(String, String)> {
        let text = std::fs::read_to_string("/proc/bus/input/devices").unwrap_or_default();
        text.split("\n\n")
            .filter(|block| {
                block
                    .lines()
                    .any(|l| l.strip_prefix("N: Name=").map(|n| n.trim_matches('"')) == Some(name))
            })
            .filter_map(|block| {
                let bus = block
                    .lines()
                    .find_map(|l| l.strip_prefix("I: Bus="))?
                    .split_whitespace()
                    .next()?
                    .to_string();
                let handlers = block.lines().find_map(|l| l.strip_prefix("H: Handlers="))?;
                let event = handlers
                    .split_whitespace()
                    .find(|h| h.starts_with("event"))?;
                Some((bus, format!("/dev/input/{event}")))
            })
            .collect()
    }

    /// Wait for the input devices named `name` and start reading them.
    pub fn open(name: &str, timeout: Duration) -> Result<(Value, Reader), String> {
        let start = Instant::now();
        let found = loop {
            let found = find(name);
            if !found.is_empty() {
                break found;
            }
            if start.elapsed() > timeout {
                return Err(format!("the kernel has no input device named {name:?}: did the OS's Bluetooth stack make one (uhid)?"));
            }
            std::thread::sleep(Duration::from_millis(200));
        };
        let events = Arc::new(Mutex::new(Vec::new()));
        for (_, node) in &found {
            // udev grants access a moment after the node appears.
            let file = (0..40)
                .find_map(|_| {
                    std::fs::File::open(node)
                        .map_err(|_| std::thread::sleep(Duration::from_millis(50)))
                        .ok()
                })
                .ok_or_else(|| {
                    format!(
                        "cannot open {node}: reading input devices needs root or the input group"
                    )
                })?;
            let into = events.clone();
            std::thread::spawn(move || read(file, into));
        }
        let buses: Vec<&str> = found.iter().map(|(bus, _)| bus.as_str()).collect();
        let nodes: Vec<String> = found.iter().map(|(_, node)| node.clone()).collect();
        Ok((
            json!({ "found": true, "bus": buses[0], "nodes": nodes }),
            Reader { nodes, events },
        ))
    }

    /// Read events until the device goes (ENODEV).
    fn read(mut file: std::fs::File, into: Arc<Mutex<Vec<(u16, u16, i32)>>>) {
        let mut buf = [0u8; EVENT_LEN * 64];
        while let Ok(n) = file.read(&mut buf) {
            if n == 0 {
                return;
            }
            let mut events = into.lock().unwrap_or_else(|e| e.into_inner());
            for e in buf[..n].chunks_exact(EVENT_LEN) {
                let kind = u16::from_ne_bytes([e[16], e[17]]);
                if kind != EV_SYN {
                    events.push((
                        kind,
                        u16::from_ne_bytes([e[18], e[19]]),
                        i32::from_ne_bytes([e[20], e[21], e[22], e[23]]),
                    ));
                }
            }
        }
    }

    impl Reader {
        /// What the device gave since the last call, once it has given `count` presses and gone
        /// quiet for 300 ms, or `timeout` is up: the keys and buttons pressed, by code, in
        /// order, and the relative motion summed.
        pub fn events(&self, count: usize, timeout: Duration) -> Value {
            let start = Instant::now();
            let presses = |e: &[(u16, u16, i32)]| {
                e.iter()
                    .filter(|(kind, _, value)| *kind == EV_KEY && *value == 1)
                    .count()
            };
            let mut seen = (0, Instant::now());
            while start.elapsed() < timeout {
                let events = self.events.lock().unwrap_or_else(|e| e.into_inner());
                let (len, enough) = (events.len(), presses(&events) >= count);
                drop(events);
                if len != seen.0 {
                    seen = (len, Instant::now());
                } else if len > 0 && enough && seen.1.elapsed() >= Duration::from_millis(300) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            let events =
                std::mem::take(&mut *self.events.lock().unwrap_or_else(|e| e.into_inner()));
            let pressed = |buttons: bool| -> Vec<u16> {
                events
                    .iter()
                    .filter(|(kind, code, value)| {
                        *kind == EV_KEY && *value == 1 && (*code >= BTN_MOUSE) == buttons
                    })
                    .map(|(_, code, _)| *code)
                    .collect()
            };
            let rel = |axis: u16| -> i32 {
                events
                    .iter()
                    .filter(|(kind, code, _)| *kind == EV_REL && *code == axis)
                    .map(|(_, _, value)| *value)
                    .sum()
            };
            json!({ "keys": pressed(false), "buttons": pressed(true), "x": rel(REL_X), "y": rel(REL_Y), "wheel": rel(REL_WHEEL), "events": events.len() })
        }

        /// Turn an LED on or off as an app does, by writing an EV_LED event to the device's
        /// node: the kernel sends the device its output report.
        pub fn led(&self, led: &str, on: bool) -> Result<Value, String> {
            let code: u16 = match led {
                "numlock" => 0,
                "capslock" => 1,
                "scrolllock" => 2,
                other => {
                    return Err(format!(
                        "unknown LED {other:?}: numlock, capslock or scrolllock"
                    ))
                }
            };
            let event = |kind: u16, code: u16, value: i32| {
                [
                    &[0u8; 16][..],
                    &kind.to_ne_bytes(),
                    &code.to_ne_bytes(),
                    &value.to_ne_bytes(),
                ]
                .concat()
            };
            let node = &self.nodes[0];
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .open(node)
                .map_err(|e| format!("open {node} for writing: {e}"))?;
            file.write_all(&[event(EV_LED, code, on as i32), event(EV_SYN, 0, 0)].concat())
                .map_err(|e| format!("write {node}: {e}"))?;
            Ok(json!({ "led": led, "on": on }))
        }
    }
}

/// Elsewhere an input device is not read: Windows and macOS give an app no raw device's
/// events but through the page, which the keyboard and mouse scenarios use.
#[cfg(not(target_os = "linux"))]
mod input {
    use serde_json::Value;
    use std::time::Duration;

    pub struct Reader;

    pub fn open(_name: &str, _timeout: Duration) -> Result<(Value, Reader), String> {
        Err("input-open reads evdev, on Linux only".into())
    }

    impl Reader {
        pub fn events(&self, _count: usize, _timeout: Duration) -> Value {
            Value::Null
        }

        pub fn led(&self, _led: &str, _on: bool) -> Result<Value, String> {
            Err("input-led writes evdev, on Linux only".into())
        }
    }
}

// ---- printers ----

/// A printer as an app finds it and prints to it: through the spooler on Windows (where the
/// Microsoft IPP Class Driver made a queue of it) and through CUPS on Linux (where ipp-usb
/// shares it and CUPS makes a driverless queue). Both are the tools an app or a user prints
/// with, run as commands, so the probe needs no printing API of its own.
mod printing {
    use serde_json::{json, Value};
    use std::process::Command;

    fn run(cmd: &mut Command) -> Result<String, String> {
        let what = format!("{cmd:?}");
        let out = cmd.output().map_err(|e| format!("{what}: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "{what}: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    #[cfg(windows)]
    fn powershell(script: &str) -> Result<String, String> {
        run(Command::new("powershell.exe").args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            script,
        ]))
    }

    /// PowerShell's single-quoted string: a quote is doubled.
    #[cfg(windows)]
    fn quoted(s: &str) -> String {
        format!("'{}'", s.replace('\'', "''"))
    }

    /// The queue Windows made of the printer named `name`. Windows names a queue after the
    /// printer's model and keeps it after the printer is unplugged, so a later printer of the
    /// same name gets "name (Copy 1)": the queue taken is the one whose USB port is there.
    #[cfg(windows)]
    pub fn queue(name: &str) -> Result<Value, String> {
        let script = format!(
            "Get-Printer | Where-Object {{ $_.Name -eq {n} -or $_.Name -like ({n} + ' (Copy *)') }} | Where-Object {{ $_.PrinterStatus -ne 'Offline' -and (Get-PrinterPort -Name $_.PortName -ErrorAction SilentlyContinue) }} | Select-Object -ExpandProperty Name",
            n = quoted(name)
        );
        let found = powershell(&script)?;
        let queue = found
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .ok_or_else(|| format!("Windows has no ready print queue named {name:?} yet"))?;
        Ok(json!({ "queue": queue }))
    }

    /// The queue CUPS made of the printer named `name`: ipp-usb advertises it by its model, and
    /// CUPS names the driverless queue after that, with each other character an underscore
    /// ("agent_hardware_Printer_USB").
    #[cfg(unix)]
    pub fn queue(name: &str) -> Result<Value, String> {
        let plain = |s: &str| {
            s.chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                .collect::<String>()
        };
        let want = plain(name);
        let listed = run(Command::new("lpstat").arg("-e")).map_err(|e| format!("{e} (CUPS and ipp-usb print to the printer: `agent-hardware setup --print` lists them)"))?;
        let queue = listed
            .lines()
            .map(str::trim)
            .find(|q| plain(q).starts_with(&want))
            .ok_or_else(|| format!("CUPS has no queue for {name:?} yet: {}", listed.trim()))?;
        Ok(json!({ "queue": queue }))
    }

    /// Print `text` on `queue`, as an app does: Out-Printer renders it through the spooler,
    /// `lp` hands it to CUPS, which filters it to a format the printer takes.
    pub fn print(queue: &str, text: &str) -> Result<Value, String> {
        #[cfg(windows)]
        powershell(&format!(
            "{} | Out-Printer -Name {}",
            quoted(text),
            quoted(queue)
        ))?;
        #[cfg(unix)]
        {
            let path = std::env::temp_dir().join("agent-hardware-probe-print.txt");
            std::fs::write(&path, text).map_err(|e| format!("write {}: {e}", path.display()))?;
            let sent = run(Command::new("lp")
                .args(["-d", queue, "-t", "agent-hardware-probe"])
                .arg(&path));
            let _ = std::fs::remove_file(&path);
            sent?;
        }
        Ok(json!({ "queue": queue }))
    }
}

// ---- scanners ----

/// A scanner as an app finds it and scans from it: through WIA on Windows (where Windows'
/// eSCL-over-USB driver made a WIA scanner of it), through SANE on Linux (where ipp-usb
/// shares it and sane-airscan finds it), and through ImageCaptureCore on macOS (which finds
/// the scanner Bonjour announces). The page comes back uncompressed, as BMP from WIA and from
/// macOS's `sips`, and PNM from scanimage, so the probe reads its pixels without an image
/// library.
mod scanning {
    use serde_json::{json, Value};
    use std::process::Command;

    /// The pixels of a scanned page: RGB, top row first.
    struct Page {
        width: usize,
        height: usize,
        rgb: Vec<u8>,
    }

    impl Page {
        /// The colour at `x`, `y` inches from the top left, at `dpi`.
        fn at(&self, x: f64, y: f64, dpi: u32) -> Option<[u8; 3]> {
            let (px, py) = ((x * f64::from(dpi)) as usize, (y * f64::from(dpi)) as usize);
            if px >= self.width || py >= self.height {
                return None;
            }
            let i = (py * self.width + px) * 3;
            Some([self.rgb[i], self.rgb[i + 1], self.rgb[i + 2]])
        }
    }

    fn u16_le(b: &[u8], at: usize) -> Option<u16> {
        Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
    }

    fn u32_le(b: &[u8], at: usize) -> Option<u32> {
        Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
    }

    /// A 24- or 32-bit BMP (BITMAPINFOHEADER or later): BGR or BGRA rows padded to four bytes,
    /// bottom row first unless the height is negative. WIA writes 24 bits, `sips` 32.
    #[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
    fn bmp(data: &[u8]) -> Result<Page, String> {
        let bad = || "the page is not a 24- or 32-bit BMP".to_string();
        if !data.starts_with(b"BM") {
            return Err(bad());
        }
        let offset = u32_le(data, 10).ok_or_else(bad)? as usize;
        let width = u32_le(data, 18).ok_or_else(bad)? as i32;
        let height = u32_le(data, 22).ok_or_else(bad)? as i32;
        let bytes = match u16_le(data, 28) {
            Some(24) => 3,
            Some(32) => 4,
            _ => return Err(bad()),
        };
        if width <= 0 || height == 0 {
            return Err(bad());
        }
        let (width, rows) = (width as usize, height.unsigned_abs() as usize);
        let stride = (width * bytes).div_ceil(4) * 4;
        let mut rgb = Vec::with_capacity(width * rows * 3);
        for y in 0..rows {
            let row = if height > 0 { rows - 1 - y } else { y };
            let line = data
                .get(offset + row * stride..offset + row * stride + width * bytes)
                .ok_or_else(bad)?;
            rgb.extend(line.chunks_exact(bytes).flat_map(|p| [p[2], p[1], p[0]]));
        }
        Ok(Page {
            width,
            height: rows,
            rgb,
        })
    }

    /// A binary PPM (P6, 8 bits), which `scanimage --format=pnm` writes in colour.
    #[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
    fn ppm(data: &[u8]) -> Result<Page, String> {
        let bad = || "scanimage's page is not an 8-bit PPM".to_string();
        let mut fields = Vec::new();
        let mut i = 2;
        if !data.starts_with(b"P6") {
            return Err(bad());
        }
        while fields.len() < 3 {
            match data.get(i) {
                Some(b'#') => i += data[i..].iter().position(|&b| b == b'\n').ok_or_else(bad)?,
                Some(b) if b.is_ascii_whitespace() => i += 1,
                Some(_) => {
                    let end = i + data[i..]
                        .iter()
                        .position(|b| b.is_ascii_whitespace())
                        .ok_or_else(bad)?;
                    fields.push(
                        std::str::from_utf8(&data[i..end])
                            .ok()
                            .and_then(|s| s.parse::<usize>().ok())
                            .ok_or_else(bad)?,
                    );
                    i = end;
                }
                None => return Err(bad()),
            }
        }
        let (width, height) = (fields[0], fields[1]);
        if fields[2] != 255 {
            return Err(bad());
        }
        // One whitespace byte ends the header.
        let rgb = data
            .get(i + 1..i + 1 + width * height * 3)
            .ok_or_else(bad)?
            .to_vec();
        Ok(Page { width, height, rgb })
    }

    fn run(cmd: &mut Command) -> Result<Vec<u8>, String> {
        let what = format!("{cmd:?}");
        let out = cmd.output().map_err(|e| format!("{what}: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "{what}: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(out.stdout)
    }

    /// Scan one page through WIA's scripting API, as an app does: the WIA scanner named
    /// `name`, from the glass or the feeder, saved as BMP.
    #[cfg(windows)]
    fn page(name: &str, source: &str, dpi: u32) -> Result<Page, String> {
        let path = std::env::temp_dir().join("agent-hardware-probe-scan.bmp");
        let _ = std::fs::remove_file(&path);
        // WIA_DPS_DOCUMENT_HANDLING_SELECT (3088): 1 is the feeder, 2 the glass. 6147 and
        // 6148 are the item's horizontal and vertical resolution. The format is wiaFormatBMP.
        let script = format!(
            "$ErrorActionPreference = 'Stop'; $m = New-Object -ComObject WIA.DeviceManager; \
             $info = @($m.DeviceInfos | Where-Object {{ $_.Type -eq 1 -and $_.Properties.Item('Name').Value -eq '{name}' }})[0]; \
             if (-not $info) {{ throw 'WIA has no scanner named {name} yet' }}; $d = $info.Connect(); \
             $d.Properties.Item('3088').Value = {handling}; $i = $d.Items.Item(1); \
             $i.Properties.Item('6147').Value = {dpi}; $i.Properties.Item('6148').Value = {dpi}; \
             $i.Transfer('{{B96B3CAB-0728-11D3-9D7B-0000F81EF32E}}').SaveFile('{path}')",
            name = name.replace('\'', "''"),
            handling = if source == "feeder" { 1 } else { 2 },
            path = path.display().to_string().replace('\'', "''"),
        );
        run(Command::new("powershell.exe").args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &script,
        ]))?;
        let data = std::fs::read(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
        let _ = std::fs::remove_file(&path);
        bmp(&data)
    }

    /// Scan one page through ImageCaptureCore, as Image Capture does: the scanner whose name
    /// has `name` in it, from the glass or the feeder, saved as PNG, which `sips` turns into
    /// BMP. JavaScript for Automation runs the scan (`scan.js`), as it can implement
    /// ImageCaptureCore's delegates with nothing macOS lacks. A feeder scan takes every page
    /// in the feeder; the first is read.
    #[cfg(target_os = "macos")]
    fn page(name: &str, source: &str, dpi: u32) -> Result<Page, String> {
        let dir =
            std::env::temp_dir().join(format!("agent-hardware-probe-scan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
        let script = dir.join("scan.js");
        let scanned = std::fs::write(&script, include_str!("scan.js"))
            .map_err(|e| format!("write {}: {e}", script.display()))
            .and_then(|()| {
                run(Command::new("osascript")
                    .args(["-l", "JavaScript"])
                    .arg(&script)
                    .args([name, source, &dpi.to_string()])
                    .arg(&dir))
            })
            .and_then(|out| {
                let reply: Value = serde_json::from_slice(&out).map_err(|e| {
                    format!("scan.js said {:?}: {e}", String::from_utf8_lossy(&out))
                })?;
                if let Some(error) = reply["error"].as_str() {
                    return Err(error.to_string());
                }
                let first = reply["files"][0]
                    .as_str()
                    .ok_or("the scanner wrote no page")?
                    .to_string();
                let bmp_path = dir.join("page.bmp");
                run(Command::new("sips")
                    .args(["-s", "format", "bmp", &first, "--out"])
                    .arg(&bmp_path))?;
                std::fs::read(&bmp_path).map_err(|e| format!("read {}: {e}", bmp_path.display()))
            });
        let _ = std::fs::remove_dir_all(&dir);
        bmp(&scanned?)
    }

    /// Scan one page with scanimage, as simple-scan does through SANE: the sane-airscan device
    /// whose name has `name` in it, from the glass (Flatbed) or the feeder (ADF).
    #[cfg(all(unix, not(target_os = "macos")))]
    fn page(name: &str, source: &str, dpi: u32) -> Result<Page, String> {
        let hint = " (ipp-usb, SANE and sane-airscan scan from the scanner: `agent-hardware setup --print` lists them)";
        let listed =
            run(Command::new("scanimage").args(["-L"])).map_err(|e| format!("{e}{hint}"))?;
        let listed = String::from_utf8_lossy(&listed);
        // "device `airscan:e0:agent-hardware Scanner' is a eSCL agent-hardware Scanner ...".
        // SANE's own escl backend lists the scanner too, often first; sane-airscan's line is
        // the one an app on a desktop uses.
        let device = listed
            .lines()
            .filter(|l| l.contains(name))
            .filter_map(|l| {
                l.split_once('`')
                    .and_then(|(_, rest)| rest.split_once('\''))
                    .map(|(d, _)| d.to_string())
            })
            .find(|d| d.starts_with("airscan:"))
            .ok_or_else(|| {
                format!(
                    "SANE has no airscan device for {name:?} yet: {}",
                    listed.trim()
                )
            })?;
        let data = run(Command::new("scanimage").args([
            "-d",
            &device,
            "--format=pnm",
            "--mode",
            "Color",
            "--resolution",
            &dpi.to_string(),
            "--source",
            if source == "feeder" { "ADF" } else { "Flatbed" },
        ]))?;
        ppm(&data)
    }

    /// Scan a page and read back the colours at the inch points `at` names, with its size.
    pub fn scan(name: &str, source: &str, dpi: u32, at: &Value) -> Result<Value, String> {
        let page = page(name, source, dpi)?;
        let mut out = json!({ "width": page.width, "height": page.height });
        for (key, point) in at.as_object().into_iter().flatten() {
            let (x, y) = (
                point[0].as_f64().unwrap_or(-1.0),
                point[1].as_f64().unwrap_or(-1.0),
            );
            out[key] = json!(page.at(x, y, dpi));
        }
        Ok(out)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn reads_bmp_and_ppm() {
            // 2x2: red, green / blue, white. BMP rows are bottom first and padded to 8 bytes.
            let mut bmp_bytes = b"BM".to_vec();
            bmp_bytes.resize(54, 0);
            bmp_bytes[10] = 54;
            bmp_bytes[18] = 2;
            bmp_bytes[22] = 2;
            bmp_bytes[28] = 24;
            bmp_bytes.extend([255, 0, 0, 255, 255, 255, 0, 0]);
            bmp_bytes.extend([0, 0, 255, 0, 255, 0, 0, 0]);
            let page = bmp(&bmp_bytes).unwrap();
            assert_eq!(page.rgb, [255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255]);
            assert_eq!(page.at(1.0, 1.0, 1), Some([255, 255, 255]));
            assert_eq!(page.at(2.0, 0.0, 1), None);

            let mut ppm_bytes = b"P6\n# made by a test\n2 1\n255\n".to_vec();
            ppm_bytes.extend([1, 2, 3, 4, 5, 6]);
            let page = ppm(&ppm_bytes).unwrap();
            assert_eq!(
                (page.width, page.height, page.rgb.as_slice()),
                (2, 1, &[1, 2, 3, 4, 5, 6][..])
            );
        }
    }
}

/// A network adapter as apps meet it: the interface the OS made of it and its addresses, a
/// name looked up through the OS's resolver (getaddrinfo, as every app's is), and a TCP
/// connection's outcome.
mod net {
    use serde_json::{json, Value};
    use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
    use std::process::Command;
    use std::time::{Duration, Instant};

    fn run(cmd: &mut Command) -> Result<String, String> {
        let what = format!("{cmd:?}");
        let out = cmd.output().map_err(|e| format!("{what}: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "{what}: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    #[cfg(not(target_os = "macos"))]
    fn mac(os: &Value) -> Result<String, String> {
        os["mac"]
            .as_str()
            .map(str::to_ascii_lowercase)
            .ok_or_else(|| format!("the device has no MAC address: {os}"))
    }

    /// What this run set up for an interface, undone when the run ends.
    pub struct Configured {
        #[cfg(all(unix, not(target_os = "macos")))]
        file: std::path::PathBuf,
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    impl Drop for Configured {
        fn drop(&mut self) {
            let _ = Command::new("sudo")
                .args(["-n", "rm", "-f"])
                .arg(&self.file)
                .output();
            let _ = Command::new("sudo")
                .args(["-n", "networkctl", "reload"])
                .output();
        }
    }

    /// The interface with the adapter's MAC address: its name, whether it is up, and its
    /// addresses. `lease` is its first IPv4 address, or empty. An address still being checked
    /// for duplicates (tentative, RFC 4862 §5.4) is left out: until it is settled, the OS
    /// may change the interface again, and Chrome on Linux fails a request in flight when an
    /// address changes (ERR_NETWORK_CHANGED).
    #[cfg(windows)]
    pub fn adapter(os: &Value, _configure: bool) -> Result<(Value, Option<Configured>), String> {
        let mac = mac(os)?.replace(':', "-");
        let script = format!(
            "$a = Get-NetAdapter | Where-Object {{ $_.MacAddress -eq '{mac}' }} | Select-Object -First 1; if (-not $a) {{ exit 0 }}; \
             $ip = {{ param($f) @(Get-NetIPAddress -InterfaceIndex $a.ifIndex -AddressFamily $f -AddressState Preferred -ErrorAction SilentlyContinue | ForEach-Object {{ $_.IPAddress }}) }}; \
             [pscustomobject]@{{ name = $a.Name; up = ($a.Status -eq 'Up'); ipv4 = @(& $ip IPv4); ipv6 = @(& $ip IPv6) }} | ConvertTo-Json -Compress"
        );
        let out = run(Command::new("powershell.exe").args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &script,
        ]))?;
        let found: Value = serde_json::from_str(out.trim())
            .map_err(|_| format!("Windows lists no adapter with MAC {mac} yet"))?;
        Ok((with_lease(found), None))
    }

    /// Linux: the interface under /sys/class/net with the MAC, and its addresses from `ip`.
    /// With `configure`, an interface that has no IPv4 address gets one by DHCP, as a desktop's
    /// network manager would: systemd-networkd is given a `.network` file for it, through
    /// `sudo -n`. NetworkManager configures a new wired interface on its own.
    #[cfg(all(unix, not(target_os = "macos")))]
    pub fn adapter(os: &Value, configure: bool) -> Result<(Value, Option<Configured>), String> {
        let mac = mac(os)?;
        let name = std::fs::read_dir("/sys/class/net")
            .map_err(|e| format!("/sys/class/net: {e}"))?
            .flatten()
            .find(|e| {
                std::fs::read_to_string(e.path().join("address"))
                    .is_ok_and(|a| a.trim().eq_ignore_ascii_case(&mac))
            })
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .ok_or_else(|| format!("no interface has MAC {mac} yet"))?;
        let found = linux_addresses(&name)?;
        if !configure || found["ipv4"].as_array().is_some_and(|a| !a.is_empty()) {
            return Ok((with_lease(found), None));
        }
        let file = std::path::PathBuf::from(format!(
            "/run/systemd/network/10-agent-hardware-probe-{name}.network"
        ));
        // Written on an earlier try: networkd is still to take the lease.
        if file.exists() {
            return Ok((with_lease(found), None));
        }
        let unit = format!("[Match]\nMACAddress={mac}\n[Network]\nDHCP=yes\nIPv6AcceptRA=yes\n");
        let wrote = Command::new("sh")
            .args([
                "-c",
                &format!(
                    "printf '%s' \"$1\" | sudo -n tee {} >/dev/null",
                    file.display()
                ),
                "sh",
                &unit,
            ])
            .output()
            .map_err(|e| format!("sh: {e}"))?;
        if !wrote.status.success() {
            return Err(format!(
                "{name} has no address, and NetworkManager did not configure it; writing a systemd-networkd file for it needs `sudo -n`, which said {:?}",
                String::from_utf8_lossy(&wrote.stderr).trim()
            ));
        }
        let configured = Configured { file };
        // Reloading takes root too: without it, polkit asks for a password.
        run(Command::new("sudo").args(["-n", "networkctl", "reload"]))?;
        Ok((
            json!({ "name": name, "up": false, "ipv4": [], "ipv6": [], "lease": "", "configured_by": "systemd-networkd" }),
            Some(configured),
        ))
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    fn linux_addresses(name: &str) -> Result<Value, String> {
        let out = run(Command::new("ip").args(["-j", "addr", "show", "dev", name]))?;
        let parsed: Value = serde_json::from_str(&out).map_err(|e| format!("ip -j addr: {e}"))?;
        let link = &parsed[0];
        let of = |family: &str| -> Vec<Value> {
            let settled = |a: &&Value| a["family"] == family && a["tentative"] != true;
            link["addr_info"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(settled)
                .map(|a| a["local"].clone())
                .collect()
        };
        let up = link["operstate"] == "UP";
        Ok(json!({ "name": name, "up": up, "ipv4": of("inet"), "ipv6": of("inet6") }))
    }

    /// macOS: the interface `get` named (`enN` for `dext`, `utunN` for `tunnel`), and its
    /// addresses from `ifconfig`. macOS configures both itself, so `configure` does nothing.
    /// A tunnel that `up` started again may be another `utunN`, so the interface holding the
    /// tunnel's IPv4 address stands in for one that has gone. One that is not there at all is
    /// down: the tunnel's goes with `down`.
    #[cfg(target_os = "macos")]
    pub fn adapter(os: &Value, _configure: bool) -> Result<(Value, Option<Configured>), String> {
        let name = os["interface"]
            .as_str()
            .ok_or_else(|| format!("the device names no interface: {os}"))?;
        let all = run(&mut Command::new("/sbin/ifconfig"))?;
        let blocks = ifconfig_blocks(&all);
        let tunnel = os["settings"]["ipv4"]["address"]
            .as_str()
            .map(|a| format!("inet {a} "));
        let found = blocks.iter().find(|(n, _)| *n == name).or_else(|| {
            tunnel
                .as_ref()
                .and_then(|t| blocks.iter().find(|(_, b)| b.contains(t.as_str())))
        });
        let Some((name, block)) = found else {
            return Ok((
                json!({ "name": name, "up": false, "ipv4": [], "ipv6": [], "lease": "" }),
                None,
            ));
        };
        Ok((with_lease(ifconfig_addresses(name, block)), None))
    }

    /// `ifconfig`'s output as each interface's name and its lines.
    #[cfg(target_os = "macos")]
    fn ifconfig_blocks(all: &str) -> Vec<(&str, String)> {
        let mut blocks: Vec<(&str, String)> = Vec::new();
        for line in all.lines() {
            match (line.starts_with(['\t', ' ']), blocks.last_mut()) {
                (true, Some((_, block))) => {
                    block.push_str(line);
                    block.push('\n');
                }
                _ => blocks.push((line.split(':').next().unwrap_or(""), format!("{line}\n"))),
            }
        }
        blocks
    }

    /// An interface's state from its `ifconfig` lines. An Ethernet interface says `status:
    /// active` or `inactive` (its link, as the driver reports it); a tunnel has no status line,
    /// and is up while its flags say RUNNING. A tentative IPv6 address is left out, as on Linux.
    #[cfg(target_os = "macos")]
    fn ifconfig_addresses(name: &str, block: &str) -> Value {
        let flags = block.lines().next().unwrap_or("");
        let up = match block
            .lines()
            .find_map(|l| l.trim().strip_prefix("status: "))
        {
            Some(status) => status == "active",
            None => flags.contains("RUNNING"),
        };
        let of = |family: &str| -> Vec<Value> {
            block
                .lines()
                .filter_map(|l| l.trim().strip_prefix(family))
                .filter(|rest| !rest.contains("tentative"))
                .filter_map(|rest| rest.split_whitespace().next())
                .map(|a| json!(a.split('%').next().unwrap_or(a)))
                .collect()
        };
        json!({ "name": name, "up": up, "ipv4": of("inet "), "ipv6": of("inet6 ") })
    }

    fn with_lease(mut found: Value) -> Value {
        // PowerShell's ConvertTo-Json writes a one-element list as the element alone.
        for key in ["ipv4", "ipv6"] {
            if let Value::String(one) = &found[key] {
                found[key] = json!([one]);
            }
        }
        found["lease"] = found["ipv4"].get(0).cloned().unwrap_or(json!(""));
        found
    }

    /// A name through the OS's resolver. A failure is a result, not an error: a step checks
    /// that a name does not resolve as much as that one does.
    pub fn resolve(name: &str) -> Value {
        match (name, 0).to_socket_addrs() {
            Ok(found) => {
                let mut addresses: Vec<String> = found.map(|a| a.ip().to_string()).collect();
                addresses.sort();
                addresses.dedup();
                json!({ "name": name, "addresses": addresses, "error": null })
            }
            Err(e) => json!({ "name": name, "addresses": [], "error": e.to_string() }),
        }
    }

    /// A multipart form's Content-Type header and body (RFC 7578); neither for no form.
    fn form(fields: &Value) -> (String, String) {
        const BOUNDARY: &str = "agent-hardware-probe-form";
        let Some(fields) = fields.as_object() else {
            return Default::default();
        };
        let mut body = String::new();
        for (name, value) in fields {
            let (file, text) = match value["filename"].as_str() {
                Some(f) => (format!("; filename=\"{f}\""), &value["text"]),
                None => (String::new(), value),
            };
            let text = text.as_str().unwrap_or_default();
            body.push_str(&format!("--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{name}\"{file}\r\n\r\n{text}\r\n"));
        }
        body.push_str(&format!("--{BOUNDARY}--\r\n"));
        (
            format!("Content-Type: multipart/form-data; boundary={BOUNDARY}\r\n"),
            body,
        )
    }

    /// A plain-HTTP request to `address` (an IP address, or a name the OS resolves; `port`,
    /// default 80), with `host` as its Host header (default the address): `method` (default
    /// GET) and `path` (default /), and `headers` beside. `form` is sent as a multipart form:
    /// each field its text, or `{"filename", "text"}` for a file. Returns the `status`, the `location` header, and the `body`
    /// as text, read until the server closes.
    pub fn http(cmd: &Value, timeout: Duration) -> Result<Value, String> {
        use std::io::{Read, Write};
        use std::net::ToSocketAddrs;
        let address = cmd["address"].as_str().ok_or("http needs an address")?;
        let port = cmd["port"].as_u64().unwrap_or(80) as u16;
        let host = cmd["host"].as_str().unwrap_or(address);
        let method = cmd["method"].as_str().unwrap_or("GET");
        let path = cmd["path"].as_str().unwrap_or("/");
        let to = (address, port)
            .to_socket_addrs()
            .map_err(|e| format!("resolve {address}: {e}"))?
            .next()
            .ok_or_else(|| format!("{address} has no address"))?;
        let mut stream = TcpStream::connect_timeout(&to, timeout)
            .map_err(|e| format!("connect {address}:{port}: {e}"))?;
        stream
            .set_read_timeout(Some(timeout))
            .map_err(|e| e.to_string())?;
        let (kind, body) = form(&cmd["form"]);
        let headers: String = cmd["headers"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(k, v)| Some(format!("{k}: {}\r\n", v.as_str()?)))
            .chain([kind])
            .collect();
        let request = format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        stream
            .write_all(request.as_bytes())
            .map_err(|e| format!("send: {e}"))?;
        let mut got = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => got.extend_from_slice(&buf[..n]),
                Err(e) if got.is_empty() => return Err(format!("read: {e}")),
                Err(_) => break,
            }
        }
        let text = String::from_utf8_lossy(&got).into_owned();
        let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
        let status = head
            .split(' ')
            .nth(1)
            .and_then(|s| s.parse::<u16>().ok())
            .ok_or_else(|| format!("not an HTTP response: {head:?}"))?;
        let location = head.lines().find_map(|l| {
            l.split_once(':')
                .filter(|(n, _)| n.eq_ignore_ascii_case("location"))
                .map(|(_, v)| v.trim().to_string())
        });
        Ok(json!({ "status": status, "location": location, "body": body }))
    }

    /// A TCP connection as an app opens one: `connected`, `refused` (a reset), `timeout`
    /// (nothing came back) or `unreachable` (an ICMP error), with how long it took.
    pub fn connect(address: &str, port: u16, timeout: Duration) -> Result<Value, String> {
        let ip = address
            .parse()
            .map_err(|_| format!("{address:?} is not an IP address"))?;
        let start = Instant::now();
        let outcome = match TcpStream::connect_timeout(&SocketAddr::new(ip, port), timeout) {
            Ok(_) => "connected".to_string(),
            Err(e) => match e.kind() {
                std::io::ErrorKind::ConnectionRefused => "refused".into(),
                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock => "timeout".into(),
                std::io::ErrorKind::HostUnreachable | std::io::ErrorKind::NetworkUnreachable => {
                    "unreachable".into()
                }
                _ => format!("error: {e}"),
            },
        };
        Ok(json!({ "outcome": outcome, "ms": start.elapsed().as_millis() as u64 }))
    }
}

// ---- Bluetooth LE peripherals ----

/// A BLE peripheral as an app finds and uses it through BlueZ's D-Bus API (BlueZ's
/// doc/org.bluez.Adapter.rst, org.bluez.Device.rst and org.bluez.GattCharacteristic.rst).
/// `busctl` makes the calls and reads the properties. A discovery or notification session
/// belongs to the D-Bus client that started it, and ends when that client leaves the bus. So
/// a `bluetoothctl` that the run keeps open holds each one, and `gdbus monitor` reads the
/// values notified, from the PropertiesChanged signals BlueZ sends for them.
#[cfg(all(unix, not(target_os = "macos")))]
mod ble {
    use serde_json::{json, Value};
    use std::collections::HashMap;
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Child, Command, Stdio};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    const DEVICE: &str = "org.bluez.Device1";
    const CHARACTERISTIC: &str = "org.bluez.GattCharacteristic1";

    /// A process the run keeps until the step that started it is done with it.
    struct Held(Child);

    impl Drop for Held {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// A characteristic's notification session, and the values it brought.
    pub struct Subscription {
        _monitor: Held,
        _session: Held,
        values: Arc<Mutex<Vec<String>>>,
    }

    /// The notification sessions, by the characteristic's object.
    pub type State = HashMap<String, Subscription>;

    /// `busctl --json=short` with these arguments: its `data`, or the error BlueZ gave.
    fn busctl(args: &[&str]) -> Result<Value, String> {
        let out = Command::new("busctl")
            .arg("--json=short")
            .args(args)
            .output()
            .map_err(|e| format!("busctl: {e}"))?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr)
                .trim()
                .trim_start_matches("Call failed: ")
                .to_string());
        }
        let text = String::from_utf8_lossy(&out.stdout);
        match text.trim() {
            "" => Ok(Value::Null),
            line => serde_json::from_str::<Value>(line)
                .map(|v| v["data"].clone())
                .map_err(|e| format!("busctl said {line:?}: {e}")),
        }
    }

    fn property(path: &str, interface: &str, name: &str) -> Result<Value, String> {
        busctl(&["get-property", "org.bluez", path, interface, name])
    }

    /// The peripheral's object: `/org/bluez/<controller>/dev_<address>`.
    fn device(cmd: &Value) -> Result<String, String> {
        Ok(format!(
            "/org/bluez/{}/dev_{}",
            super::text(cmd, "controller")?,
            super::text(cmd, "address")?.replace(':', "_")
        ))
    }

    /// A 16-bit UUID in its short form, as `get` reports services and characteristics.
    fn short(uuid: &str) -> String {
        let uuid = uuid.to_ascii_lowercase();
        match uuid
            .strip_suffix("-0000-1000-8000-00805f9b34fb")
            .and_then(|u| u.strip_prefix("0000"))
        {
            Some(short) => short.to_string(),
            None => uuid,
        }
    }

    fn hex(bytes: &Value) -> String {
        bytes
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_u64)
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    /// Start a `bluetoothctl` and give it these commands. It reads them as it would from a
    /// terminal, once it has found the controllers, and keeps its sessions while it runs.
    fn bluetoothctl(commands: &[String]) -> Result<Held, String> {
        let mut child = Command::new("bluetoothctl")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("bluetoothctl: {e} (is the bluez package installed?)"))?;
        let stdin = child.stdin.as_mut().expect("piped");
        for command in commands {
            std::thread::sleep(Duration::from_millis(500));
            writeln!(stdin, "{command}").map_err(|e| format!("bluetoothctl: {e}"))?;
        }
        Ok(Held(child))
    }

    fn wait<T>(timeout: Duration, mut done: impl FnMut() -> Option<T>) -> Option<T> {
        let start = Instant::now();
        loop {
            if let Some(v) = done() {
                return Some(v);
            }
            if start.elapsed() > timeout {
                return None;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    fn info(path: &str) -> Value {
        let Ok(connected) = property(path, DEVICE, "Connected") else {
            return json!({ "known": false });
        };
        json!({
            "known": true,
            "connected": connected,
            "services_resolved": property(path, DEVICE, "ServicesResolved").unwrap_or(Value::Null),
            "paired": property(path, DEVICE, "Paired").unwrap_or(Value::Null),
            "name": property(path, DEVICE, "Name").unwrap_or(Value::Null),
        })
    }

    /// Scan as an app does: discovery on the controller, until the peripheral's advertising
    /// is heard. BlueZ clears a device's RSSI when discovery stops, so the RSSI is this scan's.
    fn scan(cmd: &Value, timeout: Duration) -> Result<Value, String> {
        let adapter = format!("/org/bluez/{}", super::text(cmd, "controller")?);
        // A controller just plugged is BlueZ's once it has set it up and powered it.
        wait(timeout, || {
            (property(&adapter, "org.bluez.Adapter1", "Powered").ok()? == true).then_some(())
        })
        .ok_or_else(|| format!("BlueZ has no powered {adapter}: is bluetoothd running?"))?;
        let address = property(&adapter, "org.bluez.Adapter1", "Address")?;
        let path = device(cmd)?;
        // A bond from an earlier run would have BlueZ encrypt with a key the new peripheral
        // lacks: forget it, as a user removes a device.
        if property(&path, DEVICE, "Paired").ok() == Some(Value::Bool(true)) {
            busctl(&[
                "call",
                "org.bluez",
                &adapter,
                "org.bluez.Adapter1",
                "RemoveDevice",
                "o",
                &path,
            ])?;
        }
        let _discovery = bluetoothctl(&[
            format!("select {}", address.as_str().unwrap_or_default()),
            "scan le".into(),
        ])?;
        let Some(rssi) = wait(timeout, || property(&path, DEVICE, "RSSI").ok()) else {
            return Ok(json!({ "found": false }));
        };
        // The scan response, with the name, comes just after the advertising.
        std::thread::sleep(Duration::from_millis(500));
        let services: Vec<String> = property(&path, DEVICE, "UUIDs")?
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(short)
            .collect();
        Ok(
            json!({ "found": true, "rssi": rssi, "name": property(&path, DEVICE, "Name").unwrap_or(Value::Null), "services": services }),
        )
    }

    /// Connect, and wait for BlueZ to have discovered the services.
    fn connect(cmd: &Value, timeout: Duration) -> Result<Value, String> {
        let path = device(cmd)?;
        busctl(&[
            &format!("--timeout={}", timeout.as_secs().max(1)),
            "call",
            "org.bluez",
            &path,
            DEVICE,
            "Connect",
        ])?;
        wait(timeout, || {
            (property(&path, DEVICE, "ServicesResolved").ok()? == true).then_some(())
        });
        Ok(info(&path))
    }

    /// Pair as an app asks BlueZ to, with an agent that can neither show nor take a passkey,
    /// so the pairing is Just Works. BlueZ then encrypts the link with the key.
    fn pair(cmd: &Value, timeout: Duration) -> Result<Value, String> {
        let adapter = format!("/org/bluez/{}", super::text(cmd, "controller")?);
        let address = property(&adapter, "org.bluez.Adapter1", "Address")?;
        let path = device(cmd)?;
        let _agent = bluetoothctl(&[
            format!("select {}", address.as_str().unwrap_or_default()),
            "agent NoInputNoOutput".into(),
            "default-agent".into(),
            format!("pair {}", super::text(cmd, "address")?),
        ])?;
        wait(timeout, || {
            (property(&path, DEVICE, "Paired").ok()? == true).then_some(())
        });
        Ok(info(&path))
    }

    /// The object of the peripheral's characteristic with this UUID, or `<service>/<uuid>` as
    /// `ble` names one whose UUID is in several services.
    fn characteristic(cmd: &Value) -> Result<String, String> {
        let path = device(cmd)?;
        let name = super::text(cmd, "uuid")?;
        let (service, uuid) = match name.split_once('/') {
            Some((service, uuid)) => (Some(short(service)), short(uuid)),
            None => (None, short(name)),
        };
        let uuid_of = |object: &str, interface: &str| {
            property(object, interface, "UUID")
                .ok()
                .and_then(|u| u.as_str().map(short))
        };
        let out = Command::new("busctl")
            .args(["tree", "--list", "org.bluez"])
            .output()
            .map_err(|e| format!("busctl: {e}"))?;
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::trim)
            .filter(|l| l.starts_with(&format!("{path}/service")) && l.rsplit('/').next().is_some_and(|last| last.starts_with("char")))
            .filter(|l| service.as_ref().is_none_or(|s| l.rsplit_once('/').and_then(|(parent, _)| uuid_of(parent, "org.bluez.GattService1")).as_ref() == Some(s)))
            .find(|l| uuid_of(l, CHARACTERISTIC).as_deref() == Some(uuid.as_str()))
            .map(String::from)
            .ok_or_else(|| format!("BlueZ has no characteristic {name} under {path}: is it connected, with its services resolved?"))
    }

    /// The values that PropertiesChanged signals give a characteristic, as `gdbus monitor`
    /// prints them: `{'Value': <[byte 0x00, 0x50]>}`.
    fn notified(line: &str) -> Option<String> {
        let rest = &line[line.find("'Value': <")? + 10..];
        let list = &rest[..rest.find(']')?];
        Some(
            list.split(|c: char| !c.is_ascii_alphanumeric())
                .filter_map(|w| w.strip_prefix("0x"))
                .collect(),
        )
    }

    fn subscribe(path: &str, timeout: Duration) -> Result<Subscription, String> {
        let mut monitor = Command::new("gdbus")
            .args([
                "monitor",
                "--system",
                "--dest",
                "org.bluez",
                "--object-path",
                path,
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("gdbus: {e} (is the libglib2.0-bin package installed?)"))?;
        let values = Arc::new(Mutex::new(Vec::new()));
        let (started, watching) = std::sync::mpsc::channel();
        let lines = BufReader::new(monitor.stdout.take().expect("piped"));
        let into = values.clone();
        std::thread::spawn(move || {
            for line in lines.lines().map_while(Result::ok) {
                let _ = started.send(());
                into.lock().unwrap().extend(notified(&line));
            }
        });
        let monitor = Held(monitor);
        // gdbus prints what it monitors once its match rule is in, before any signal.
        watching
            .recv_timeout(timeout)
            .map_err(|_| "gdbus monitor printed nothing".to_string())?;
        let session = bluetoothctl(&[
            format!("gatt.select-attribute {path}"),
            "gatt.notify on".into(),
        ])?;
        wait(timeout, || (property(path, CHARACTERISTIC, "Notifying").ok()? == true).then_some(()))
            .ok_or_else(|| format!("{path} is not notifying: the peripheral refused the subscription, or bluetoothctl could not select it"))?;
        Ok(Subscription {
            _monitor: monitor,
            _session: session,
            values,
        })
    }

    pub fn run(what: &str, cmd: &Value, subscriptions: &mut State) -> Result<Value, String> {
        let timeout = super::timeout(cmd, 10_000);
        match what {
            "ble-scan" => scan(cmd, timeout),
            "ble-connect" => connect(cmd, timeout),
            "ble-pair" => pair(cmd, timeout),
            "ble-info" => Ok(info(&device(cmd)?)),
            "ble-disconnect" => {
                let path = device(cmd)?;
                busctl(&["call", "org.bluez", &path, DEVICE, "Disconnect"])?;
                wait(timeout, || {
                    (property(&path, DEVICE, "Connected").ok()? == false).then_some(())
                });
                Ok(info(&path))
            }
            "ble-read" => {
                let path = characteristic(cmd)?;
                Ok(
                    match busctl(&[
                        "call",
                        "org.bluez",
                        &path,
                        CHARACTERISTIC,
                        "ReadValue",
                        "a{sv}",
                        "0",
                    ]) {
                        Ok(data) => json!({ "value": hex(&data[0]) }),
                        Err(e) => json!({ "error": e }),
                    },
                )
            }
            "ble-write" => {
                let path = characteristic(cmd)?;
                let value = super::text(cmd, "value")?;
                let bytes: Vec<String> = (0..value.len() / 2)
                    .map(|i| {
                        u8::from_str_radix(&value[i * 2..i * 2 + 2], 16).map(|b| b.to_string())
                    })
                    .collect::<Result<_, _>>()
                    .map_err(|e| format!("value {value}: {e}"))?;
                let mut args: Vec<String> = [
                    "call",
                    "org.bluez",
                    &path,
                    CHARACTERISTIC,
                    "WriteValue",
                    "aya{sv}",
                ]
                .map(String::from)
                .to_vec();
                args.push(bytes.len().to_string());
                args.extend(bytes);
                // A write without response is asked for by the option "type": "command".
                args.extend(
                    if cmd["command"] == true {
                        ["1", "type", "s", "command"].as_slice()
                    } else {
                        ["0"].as_slice()
                    }
                    .iter()
                    .map(|s| s.to_string()),
                );
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                Ok(match busctl(&args) {
                    Ok(_) => json!({ "written": true }),
                    Err(e) => json!({ "error": e }),
                })
            }
            "ble-subscribe" => {
                let path = characteristic(cmd)?;
                let subscription = subscribe(&path, timeout)?;
                subscriptions.insert(path.clone(), subscription);
                Ok(json!({ "notifying": true, "path": path }))
            }
            "ble-notifications" => {
                let path = characteristic(cmd)?;
                let s = subscriptions.get(&path).ok_or_else(|| {
                    format!("{path} has no subscription: a ble-subscribe step comes first")
                })?;
                let count = cmd["count"].as_u64().unwrap_or(1) as usize;
                wait(timeout, || {
                    (s.values.lock().unwrap().len() >= count).then_some(())
                });
                Ok(json!({ "values": *s.values.lock().unwrap() }))
            }
            other => Err(format!("unknown native command {other:?}")),
        }
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn names_and_values() {
            assert_eq!(super::short("0000180D-0000-1000-8000-00805F9B34FB"), "180d");
            assert_eq!(
                super::short("6e400001-b5a3-f393-e0a9-e50e24dcca9e"),
                "6e400001-b5a3-f393-e0a9-e50e24dcca9e"
            );
            let line = "/org/bluez/hci0/dev_F6/service000f/char0010: org.freedesktop.DBus.Properties.PropertiesChanged ('org.bluez.GattCharacteristic1', {'Value': <[byte 0x00, 0x50]>}, @as [])";
            assert_eq!(super::notified(line).as_deref(), Some("0050"));
            assert_eq!(super::notified("... {'Notifying': <true>}, @as [])"), None);
        }
    }
}

/// A BLE peripheral as a Windows app finds and uses it: through WinRT's Bluetooth LE API
/// (Windows.Devices.Bluetooth). An advertisement watcher scans; `BluetoothLEDevice` connects
/// when its services are asked for, and stays connected while the app holds it, so the run
/// keeps each device it connected and its services. Pairing is custom pairing that accepts
/// Just Works (ConfirmOnly), as an app pairs without the Settings dialog. Windows uses its
/// default radio, the only one there: the adapter plugs only on a Windows machine without a
/// radio of its own, so `controller` is not needed.
#[cfg(windows)]
mod ble {
    use serde_json::{json, Value};
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    use windows::core::GUID;
    use windows::Devices::Bluetooth::Advertisement::{
        BluetoothLEAdvertisementReceivedEventArgs, BluetoothLEAdvertisementWatcher,
        BluetoothLEScanningMode,
    };
    use windows::Devices::Bluetooth::GenericAttributeProfile::{
        GattCharacteristic, GattCharacteristicProperties,
        GattClientCharacteristicConfigurationDescriptorValue, GattCommunicationStatus,
        GattDeviceService, GattValueChangedEventArgs, GattWriteOption,
    };
    use windows::Devices::Bluetooth::{
        BluetoothAdapter, BluetoothCacheMode, BluetoothConnectionStatus, BluetoothLEDevice,
    };
    use windows::Devices::Enumeration::{
        DeviceInformationCustomPairing, DevicePairingKinds, DevicePairingRequestedEventArgs,
        DevicePairingResultStatus,
    };
    use windows::Devices::Radios::RadioState;
    use windows::Foundation::{EventRegistrationToken, IReference, TypedEventHandler};
    use windows::Storage::Streams::{DataReader, DataWriter, IBuffer};
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

    /// A device the run connected, and the services it found.
    struct Connected {
        device: BluetoothLEDevice,
        services: Vec<GattDeviceService>,
    }

    /// A characteristic's notification session, and the values it brought.
    pub struct Subscription {
        characteristic: GattCharacteristic,
        token: EventRegistrationToken,
        values: Arc<Mutex<Vec<String>>>,
    }

    impl Drop for Subscription {
        fn drop(&mut self) {
            let _ = self.characteristic.RemoveValueChanged(self.token);
        }
    }

    #[derive(Default)]
    pub struct State {
        devices: HashMap<u64, Connected>,
        subscriptions: HashMap<String, Subscription>,
    }

    fn err(what: &str) -> impl Fn(windows::core::Error) -> String + '_ {
        move |e| format!("{what}: {}", e.message())
    }

    /// The peripheral's address as WinRT takes it: the six octets in one integer.
    fn address(cmd: &Value) -> Result<u64, String> {
        let text = super::text(cmd, "address")?;
        u64::from_str_radix(&text.replace(':', ""), 16).map_err(|e| format!("address {text}: {e}"))
    }

    /// A UUID as `get` names it: a 16-bit one in its short form.
    fn short(g: GUID) -> String {
        let text = format!(
            "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            g.data1,
            g.data2,
            g.data3,
            g.data4[0],
            g.data4[1],
            g.data4[2],
            g.data4[3],
            g.data4[4],
            g.data4[5],
            g.data4[6],
            g.data4[7]
        );
        match text
            .strip_suffix("-0000-1000-8000-00805f9b34fb")
            .and_then(|u| u.strip_prefix("0000"))
        {
            Some(short) => short.to_string(),
            None => text,
        }
    }

    /// A UUID from its short form or its full one.
    fn guid(text: &str) -> Result<GUID, String> {
        let full = if text.len() == 4 {
            format!("0000{text}00001000800000805f9b34fb")
        } else {
            text.replace('-', "")
        };
        u128::from_str_radix(&full, 16)
            .map(GUID::from_u128)
            .map_err(|e| format!("UUID {text}: {e}"))
    }

    fn bytes(buffer: &IBuffer) -> Result<Vec<u8>, String> {
        let reader = DataReader::FromBuffer(buffer).map_err(err("DataReader"))?;
        let mut out = vec![0; buffer.Length().map_err(err("IBuffer"))? as usize];
        reader.ReadBytes(&mut out).map_err(err("ReadBytes"))?;
        Ok(out)
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// An ATT error (Core 5.4 Vol 3 Part F §3.4.1.1), worded as BlueZ words the common ones.
    fn att_error(code: Option<IReference<u8>>) -> String {
        let Some(code) = code.and_then(|c| c.Value().ok()) else {
            return "the device is unreachable".into();
        };
        let name = match code {
            0x01 => "invalid handle",
            0x02 => "read not permitted",
            0x03 => "write not permitted",
            0x05 => "insufficient authentication",
            0x06 => "request not supported",
            0x08 => "insufficient authorization",
            0x0D => "invalid attribute value length",
            0x0E => "unlikely error",
            0x0F => "insufficient encryption",
            _ => "error",
        };
        format!("ATT error 0x{code:02x}: {name}")
    }

    fn wait<T>(timeout: Duration, mut done: impl FnMut() -> Option<T>) -> Option<T> {
        let start = Instant::now();
        loop {
            if let Some(v) = done() {
                return Some(v);
            }
            if start.elapsed() > timeout {
                return None;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// The device as WinRT knows it, or None if it has never seen it.
    fn device(state: &State, address: u64) -> Option<BluetoothLEDevice> {
        if let Some(c) = state.devices.get(&address) {
            return Some(c.device.clone());
        }
        BluetoothLEDevice::FromBluetoothAddressAsync(address)
            .ok()?
            .get()
            .ok()
    }

    fn info(state: &State, address: u64) -> Value {
        let Some(d) = device(state, address) else {
            return json!({ "known": false });
        };
        let connected = d.ConnectionStatus().ok() == Some(BluetoothConnectionStatus::Connected);
        // A device object's DeviceInformation is of when it was made, so a new object says
        // whether it is paired now.
        let paired = BluetoothLEDevice::FromBluetoothAddressAsync(address)
            .and_then(|d| d.get())
            .and_then(|d| d.DeviceInformation())
            .and_then(|i| i.Pairing())
            .and_then(|p| p.IsPaired())
            .ok();
        json!({
            "known": true,
            "connected": connected,
            "services_resolved": connected && state.devices.get(&address).is_some_and(|c| !c.services.is_empty()),
            "paired": paired,
            "name": d.Name().map(|n| n.to_string()).ok(),
        })
    }

    /// What a scan heard of the peripheral: the latest signal strength, the name from its scan
    /// response, and every service UUID it advertised.
    #[derive(Default)]
    struct Heard {
        rssi: Option<i16>,
        name: String,
        services: Vec<String>,
    }

    /// Scan as an app does, with an active watcher, until the peripheral's advertising and scan
    /// response are heard. The default radio must be on first: one just plugged is Windows'
    /// once BthUSB has started it.
    fn scan(cmd: &Value, state: &mut State, timeout: Duration) -> Result<Value, String> {
        let target = address(cmd)?;
        wait(timeout, || {
            let adapter = BluetoothAdapter::GetDefaultAsync().ok()?.get().ok()?;
            (adapter.GetRadioAsync().ok()?.get().ok()?.State().ok()? == RadioState::On)
                .then_some(())
        })
        .ok_or("Windows has no Bluetooth radio that is on: did BthUSB start the adapter?")?;
        // A bond from an earlier run would have Windows encrypt with a key the new
        // peripheral lacks: forget it, as a user removes a device.
        state.devices.remove(&target);
        if let Some(d) = device(state, target) {
            let pairing = d
                .DeviceInformation()
                .and_then(|i| i.Pairing())
                .map_err(err("DeviceInformation"))?;
            if pairing.IsPaired().unwrap_or(false) {
                pairing
                    .UnpairAsync()
                    .map_err(err("UnpairAsync"))?
                    .get()
                    .map_err(err("UnpairAsync"))?;
            }
        }
        let heard: Arc<Mutex<Heard>> = Arc::default();
        let into = heard.clone();
        let watcher = BluetoothLEAdvertisementWatcher::new().map_err(err("watcher"))?;
        watcher
            .SetScanningMode(BluetoothLEScanningMode::Active)
            .map_err(err("watcher"))?;
        let handler = TypedEventHandler::new(
            move |_: &Option<BluetoothLEAdvertisementWatcher>,
                  args: &Option<BluetoothLEAdvertisementReceivedEventArgs>| {
                let Some(args) = args else { return Ok(()) };
                if args.BluetoothAddress()? != target {
                    return Ok(());
                }
                let ad = args.Advertisement()?;
                let mut h = into.lock().unwrap();
                h.rssi = Some(args.RawSignalStrengthInDBm()?);
                let name = ad.LocalName()?.to_string();
                if !name.is_empty() {
                    h.name = name;
                }
                for uuid in ad.ServiceUuids()? {
                    let uuid = short(uuid);
                    if !h.services.contains(&uuid) {
                        h.services.push(uuid);
                    }
                }
                Ok(())
            },
        );
        let token = watcher.Received(&handler).map_err(err("watcher"))?;
        watcher.Start().map_err(err("watcher"))?;
        let found = wait(timeout, || heard.lock().unwrap().rssi);
        // The scan response, with the name, comes just after the advertising.
        std::thread::sleep(Duration::from_millis(500));
        let _ = watcher.Stop();
        let _ = watcher.RemoveReceived(token);
        let Some(_) = found else {
            return Ok(json!({ "found": false }));
        };
        let h = heard.lock().unwrap();
        Ok(json!({ "found": true, "rssi": h.rssi, "name": h.name, "services": h.services }))
    }

    /// Connect, as WinRT does when an app asks for the services: uncached, so over GATT.
    fn connect(cmd: &Value, state: &mut State, timeout: Duration) -> Result<Value, String> {
        let target = address(cmd)?;
        let device = BluetoothLEDevice::FromBluetoothAddressAsync(target)
            .map_err(err("FromBluetoothAddressAsync"))?
            .get()
            .map_err(err("FromBluetoothAddressAsync"))?;
        let services =
            wait(timeout, || services(&device)).ok_or("Windows found no GATT services on it")?;
        state.devices.insert(target, Connected { device, services });
        Ok(info(state, target))
    }

    /// The device's services, uncached, or None until Windows has some. While it is still
    /// discovering them it can give none and say it succeeded. Every device has some: Generic
    /// Access is mandatory (Vol 3 Part C §12).
    fn services(device: &BluetoothLEDevice) -> Option<Vec<GattDeviceService>> {
        let result = device
            .GetGattServicesWithCacheModeAsync(BluetoothCacheMode::Uncached)
            .ok()?
            .get()
            .ok()?;
        let services: Vec<GattDeviceService> = result.Services().ok()?.into_iter().collect();
        (result.Status().ok()? == GattCommunicationStatus::Success && !services.is_empty())
            .then_some(services)
    }

    /// Pair as an app does with custom pairing, accepting Just Works.
    fn pair(cmd: &Value, state: &mut State, timeout: Duration) -> Result<Value, String> {
        let target = address(cmd)?;
        let d = device(state, target)
            .ok_or("Windows does not know the device: a ble-scan step comes first")?;
        let custom = d
            .DeviceInformation()
            .and_then(|i| i.Pairing())
            .and_then(|p| p.Custom())
            .map_err(err("DeviceInformationCustomPairing"))?;
        let accept = TypedEventHandler::new(
            |_: &Option<DeviceInformationCustomPairing>,
             args: &Option<DevicePairingRequestedEventArgs>| {
                if let Some(args) = args {
                    args.Accept()?;
                }
                Ok(())
            },
        );
        let token = custom
            .PairingRequested(&accept)
            .map_err(err("PairingRequested"))?;
        let result = custom
            .PairAsync(DevicePairingKinds::ConfirmOnly)
            .map_err(err("PairAsync"))?
            .get()
            .map_err(err("PairAsync"));
        let _ = custom.RemovePairingRequested(token);
        let status = result?.Status().map_err(err("PairAsync"))?;
        if status != DevicePairingResultStatus::Paired
            && status != DevicePairingResultStatus::AlreadyPaired
        {
            return Err(format!(
                "pairing failed: DevicePairingResultStatus {}",
                status.0
            ));
        }
        wait(timeout, || {
            (info(state, target)["paired"] == true).then_some(())
        });
        Ok(info(state, target))
    }

    /// The characteristic with this UUID, or `<service>/<uuid>`, of a connected device.
    fn characteristic(
        cmd: &Value,
        state: &State,
        timeout: Duration,
    ) -> Result<GattCharacteristic, String> {
        let target = address(cmd)?;
        let name = super::text(cmd, "uuid")?;
        let (service, uuid) = match name.split_once('/') {
            Some((service, uuid)) => (Some(guid(service)?), guid(uuid)?),
            None => (None, guid(name)?),
        };
        let connected = state
            .devices
            .get(&target)
            .ok_or("the device is not connected: a ble-connect step comes first")?;
        let find = |services: &[GattDeviceService]| {
            services
                .iter()
                .filter(|s| service.is_none_or(|g| s.Uuid().ok() == Some(g)))
                .find_map(|s| {
                    let result = s
                        .GetCharacteristicsForUuidWithCacheModeAsync(
                            uuid,
                            BluetoothCacheMode::Uncached,
                        )
                        .ok()?
                        .get()
                        .ok()?;
                    result.Characteristics().ok()?.into_iter().next()
                })
        };
        // Windows discovers a new device's services more than once, and those listed before it
        // was done no longer answer: ask for them again.
        find(&connected.services)
            .or_else(|| wait(timeout, || find(&services(&connected.device)?)))
            .ok_or_else(|| format!("Windows has no characteristic {name} on the device"))
    }

    fn subscribe(c: GattCharacteristic) -> Result<Subscription, String> {
        let indicate = c
            .CharacteristicProperties()
            .map_err(err("CharacteristicProperties"))?
            .0
            & GattCharacteristicProperties::Indicate.0
            != 0;
        let values: Arc<Mutex<Vec<String>>> = Arc::default();
        let into = values.clone();
        let handler = TypedEventHandler::new(
            move |_: &Option<GattCharacteristic>, args: &Option<GattValueChangedEventArgs>| {
                if let Some(args) = args {
                    if let Ok(value) = bytes(&args.CharacteristicValue()?) {
                        into.lock().unwrap().push(hex(&value));
                    }
                }
                Ok(())
            },
        );
        let token = c.ValueChanged(&handler).map_err(err("ValueChanged"))?;
        let kind = if indicate {
            GattClientCharacteristicConfigurationDescriptorValue::Indicate
        } else {
            GattClientCharacteristicConfigurationDescriptorValue::Notify
        };
        let status = c
            .WriteClientCharacteristicConfigurationDescriptorAsync(kind)
            .map_err(err("CCCD"))?
            .get()
            .map_err(err("CCCD"))?;
        if status != GattCommunicationStatus::Success {
            let _ = c.RemoveValueChanged(token);
            return Err(format!(
                "the peripheral refused the subscription: GattCommunicationStatus {}",
                status.0
            ));
        }
        Ok(Subscription {
            characteristic: c,
            token,
            values,
        })
    }

    pub fn run(what: &str, cmd: &Value, state: &mut State) -> Result<Value, String> {
        // WinRT needs COM on the calling thread; a second call is harmless.
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let timeout = super::timeout(cmd, 10_000);
        match what {
            "ble-scan" => scan(cmd, state, timeout),
            "ble-connect" => connect(cmd, state, timeout),
            "ble-pair" => pair(cmd, state, timeout),
            "ble-info" => Ok(info(state, address(cmd)?)),
            "ble-disconnect" => {
                // WinRT has no disconnect: a device goes once no app holds it.
                let target = address(cmd)?;
                if let Some(c) = state.devices.remove(&target) {
                    for s in c.services {
                        let _ = s.Close();
                    }
                    let _ = c.device.Close();
                }
                state
                    .subscriptions
                    .retain(|key, _| !key.starts_with(&format!("{target:012x}/")));
                wait(timeout, || {
                    (info(state, target)["connected"] == false).then_some(())
                });
                Ok(info(state, target))
            }
            "ble-read" => {
                let c = characteristic(cmd, state, timeout)?;
                let result = c
                    .ReadValueWithCacheModeAsync(BluetoothCacheMode::Uncached)
                    .map_err(err("ReadValue"))?
                    .get()
                    .map_err(err("ReadValue"))?;
                Ok(match result.Status().map_err(err("ReadValue"))? {
                    GattCommunicationStatus::Success => {
                        json!({ "value": hex(&bytes(&result.Value().map_err(err("ReadValue"))?)?) })
                    }
                    _ => json!({ "error": att_error(result.ProtocolError().ok()) }),
                })
            }
            "ble-write" => {
                let c = characteristic(cmd, state, timeout)?;
                let value = super::text(cmd, "value")?;
                let data: Vec<u8> = (0..value.len() / 2)
                    .map(|i| u8::from_str_radix(&value[i * 2..i * 2 + 2], 16))
                    .collect::<Result<_, _>>()
                    .map_err(|e| format!("value {value}: {e}"))?;
                let writer = DataWriter::new().map_err(err("DataWriter"))?;
                writer.WriteBytes(&data).map_err(err("DataWriter"))?;
                let buffer = writer.DetachBuffer().map_err(err("DataWriter"))?;
                let option = if cmd["command"] == true {
                    GattWriteOption::WriteWithoutResponse
                } else {
                    GattWriteOption::WriteWithResponse
                };
                let result = c
                    .WriteValueWithResultAndOptionAsync(&buffer, option)
                    .map_err(err("WriteValue"))?
                    .get()
                    .map_err(err("WriteValue"))?;
                Ok(match result.Status().map_err(err("WriteValue"))? {
                    GattCommunicationStatus::Success => json!({ "written": true }),
                    _ => json!({ "error": att_error(result.ProtocolError().ok()) }),
                })
            }
            "ble-subscribe" => {
                let key = format!("{:012x}/{}", address(cmd)?, super::text(cmd, "uuid")?);
                let subscription = subscribe(characteristic(cmd, state, timeout)?)?;
                state.subscriptions.insert(key.clone(), subscription);
                Ok(json!({ "notifying": true, "path": key }))
            }
            "ble-notifications" => {
                let key = format!("{:012x}/{}", address(cmd)?, super::text(cmd, "uuid")?);
                let s = state.subscriptions.get(&key).ok_or_else(|| {
                    format!("{key} has no subscription: a ble-subscribe step comes first")
                })?;
                let count = cmd["count"].as_u64().unwrap_or(1) as usize;
                wait(timeout, || {
                    (s.values.lock().unwrap().len() >= count).then_some(())
                });
                Ok(json!({ "values": *s.values.lock().unwrap() }))
            }
            other => Err(format!("unknown native command {other:?}")),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn uuids_both_ways() {
            assert_eq!(short(guid("2a38").unwrap()), "2a38");
            assert_eq!(
                short(guid("6e400001-b5a3-f393-e0a9-e50e24dcca9e").unwrap()),
                "6e400001-b5a3-f393-e0a9-e50e24dcca9e"
            );
            assert_eq!(
                address(&json!({ "address": "CE:A5:E3:1C:C4:4B" })).unwrap(),
                0xCEA5E31CC44B
            );
        }
    }
}

/// On macOS the BLE steps have nothing to talk to: the adapter does not work on a Mac itself,
/// since macOS has no USB/IP client and its Bluetooth stack takes no other controller.
#[cfg(target_os = "macos")]
mod ble {
    use serde_json::Value;

    pub type State = ();

    pub fn run(what: &str, _cmd: &Value, _state: &mut State) -> Result<Value, String> {
        Err(format!(
            "{what}: the Bluetooth adapter does not work on a Mac itself"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nmea_coordinates() {
        // 41°00.4920'N 28°58.7040'E, and the southern and western hemispheres.
        let near = |a: Option<f64>, b: f64| (a.unwrap() - b).abs() < 1e-6;
        assert!(near(
            coordinate(Some(&"4100.4920".into()), Some(&"N".into()), 2),
            41.0082
        ));
        assert!(near(
            coordinate(Some(&"02858.7040".into()), Some(&"E".into()), 3),
            28.9784
        ));
        assert!(near(
            coordinate(Some(&"3351.4080".into()), Some(&"S".into()), 2),
            -33.8568
        ));
        assert!(near(
            coordinate(Some(&"15112.9180".into()), Some(&"W".into()), 3),
            -151.2153
        ));
        assert_eq!(coordinate(Some(&String::new()), Some(&"N".into()), 2), None);
    }

    #[test]
    fn escapes() {
        assert_eq!(unescape(r"ping\r\n"), b"ping\r\n");
        assert_eq!(unescape(r"a\\b\q"), br"a\b\q");
    }

    #[test]
    fn ports_and_roots() {
        assert_eq!(port_path(&json!({"com_ports": ["COM6"]})).unwrap(), "COM6");
        assert_eq!(
            port_path(&json!({"tty_nodes": ["/dev/ttyACM0"]})).unwrap(),
            "/dev/ttyACM0"
        );
        assert!(port_path(&json!({})).is_err());
        assert_eq!(
            storage_root(&json!({"disks": [{"drive_letters": ["D:"]}]})).unwrap(),
            PathBuf::from("D:\\")
        );
    }
}
