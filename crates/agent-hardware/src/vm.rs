//! The VM tier: QEMU guests owned by the session daemon, with agent-hardware's USB devices
//! plugged into them.
//!
//! - A guest is a QEMU process (KVM when `/dev/kvm` is usable; on Windows, WHPX when the
//!   Windows Hypervisor Platform is on) on a q35 machine with an xHCI controller. The daemon
//!   is its parent, and the OS kills it if the daemon dies (Linux: `PR_SET_PDEATHSIG`;
//!   Windows: a job object that kills its processes when its last handle closes), so a VM
//!   never outlives its session, like every other device.
//! - QEMU's control channels are Unix sockets in the VM's directory, or on Windows loopback
//!   TCP ports: Rust's standard library has no AF_UNIX there, and QEMU builds for Windows
//!   older than 7.1 have none either.
//! - The daemon drives QEMU over QMP (its JSON control socket): devices are hot-plugged as
//!   `usb-redir` devices whose chardev is a socket the daemon serves with
//!   [`agent_hardware_usb::serve_redir`], so the guest's own USB stack enumerates the same
//!   class functions the host gets through vhci-hcd, and binds its own in-box drivers.
//! - `vm exec` runs commands through the QEMU guest agent (`qemu-ga`) on a virtio-serial
//!   channel; `vm screenshot` is QMP's `screendump`.
//! - Unless told otherwise, a guest also gets a small FAT disk labelled `CIDATA`: cloud-init's
//!   NoCloud seed, which makes a stock cloud image create an `agent` user and install the
//!   guest agent on first boot. Images without cloud-init ignore it.
//! - A Windows guest (`--os windows`) gets hardware that Windows has drivers for in the box: a
//!   SATA disk, an Intel network card, and a serial port for the guest agent, in place of
//!   virtio. Its seed is a removable disk with Windows Setup's answer file.

use crate::paths;
use agent_hardware_core::{
    AudioSink, Device, Error, ErrorCode, InputEvent, PlugSpec, Recorder, Result, SerialPort, State,
    VideoSink,
};
use agent_hardware_usb::{serve_redir, UsbFunction};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const QEMU: &str = "qemu-system-x86_64";
#[cfg(unix)]
const INSTALL_FIX: &str = "`sudo agent-hardware install qemu` (Debian/Ubuntu: qemu-system-x86 qemu-utils; Fedora: qemu-kvm qemu-img)";
#[cfg(windows)]
const INSTALL_FIX: &str =
    "`agent-hardware install qemu` (winget's SoftwareFreedomConservancy.QEMU)";

/// QEMU's executable: on PATH, or on Windows where its installer puts it, since that
/// installer does not add itself to PATH.
fn qemu() -> PathBuf {
    #[cfg(windows)]
    {
        let on_path = std::env::var_os("PATH").is_some_and(|p| {
            std::env::split_paths(&p).any(|d| d.join("qemu-system-x86_64.exe").is_file())
        });
        if !on_path {
            for base in [
                std::env::var_os("ProgramFiles"),
                std::env::var_os("ProgramW6432"),
            ]
            .into_iter()
            .flatten()
            {
                let exe = PathBuf::from(base)
                    .join("qemu")
                    .join("qemu-system-x86_64.exe");
                if exe.is_file() {
                    return exe;
                }
            }
        }
    }
    PathBuf::from(QEMU)
}

/// A local stream to QEMU: a Unix socket, or on Windows a loopback TCP connection.
#[cfg(unix)]
type Stream = std::os::unix::net::UnixStream;
#[cfg(windows)]
type Stream = std::net::TcpStream;

/// Where one of QEMU's server sockets listens.
#[derive(Debug, Clone)]
enum Endpoint {
    #[cfg(unix)]
    Unix(PathBuf),
    #[cfg(windows)]
    Tcp(std::net::SocketAddr),
}

impl Endpoint {
    /// A new endpoint named `name` in the VM's directory. On Windows a free loopback port,
    /// found by binding port 0 and letting it go: QEMU binds it a moment later, and another
    /// program taking it in between makes QEMU fail at start with the reason in its log.
    fn new(dir: &Path, name: &str) -> Result<Endpoint> {
        #[cfg(unix)]
        {
            Ok(Endpoint::Unix(dir.join(format!("{name}.sock"))))
        }
        #[cfg(windows)]
        {
            let _ = (dir, name);
            let probe = std::net::TcpListener::bind(("127.0.0.1", 0))
                .map_err(|e| Error::from_io("finding a free port", &e))?;
            let addr = probe
                .local_addr()
                .map_err(|e| Error::from_io("finding a free port", &e))?;
            Ok(Endpoint::Tcp(addr))
        }
    }

    /// The `-chardev socket,...` address options for a server QEMU listens on.
    fn chardev(&self) -> String {
        match self {
            #[cfg(unix)]
            Endpoint::Unix(p) => format!("path={}", p.display()),
            #[cfg(windows)]
            Endpoint::Tcp(a) => format!("host={},port={}", a.ip(), a.port()),
        }
    }

    /// The `-qmp` argument's address.
    fn qmp(&self) -> String {
        match self {
            #[cfg(unix)]
            Endpoint::Unix(p) => format!("unix:{}", p.display()),
            #[cfg(windows)]
            Endpoint::Tcp(a) => format!("tcp:{a}"),
        }
    }

    fn connect(&self) -> std::io::Result<Stream> {
        match self {
            #[cfg(unix)]
            Endpoint::Unix(p) => Stream::connect(p),
            #[cfg(windows)]
            Endpoint::Tcp(a) => Stream::connect_timeout(a, Duration::from_secs(1)),
        }
    }
}
const QMP_TIMEOUT: Duration = Duration::from_secs(10);
/// How long `plug --vm` waits for the guest to configure the device before returning anyway
/// (a guest still booting configures it later).
const CONFIGURE_WAIT: Duration = Duration::from_secs(5);
pub const MAX_WAIT_MS: u64 = 1_800_000;
/// The guest agent's output is base64 in JSON; keep what an agent reads bounded.
const MAX_OUTPUT: usize = 1 << 20;

/// The guest's OS, which decides the hardware it gets and what its seed disk holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuestOs {
    Linux,
    Windows,
}

impl GuestOs {
    pub fn parse(input: &str) -> Result<Self> {
        match input.trim().to_ascii_lowercase().as_str() {
            "linux" => Ok(GuestOs::Linux),
            "windows" => Ok(GuestOs::Windows),
            other => Err(Error::invalid(format!(
                "unknown guest OS '{other}' (expected linux or windows)"
            ))),
        }
    }

    fn name(self) -> &'static str {
        match self {
            GuestOs::Linux => "linux",
            GuestOs::Windows => "windows",
        }
    }

    /// The disk, network card and serial ports: `disk` is the image's `-drive` options, `ga`
    /// the guest agent's chardev address, and `log` where the console's output goes.
    fn hardware(self, disk: &str, ga: &str, log: &Path) -> Vec<String> {
        match self {
            GuestOs::Linux => vec![
                "-drive".to_string(),
                format!("{disk},if=virtio"),
                "-nic".into(),
                "user,model=virtio-net-pci".into(),
                "-serial".into(),
                format!("file:{}", log.display()),
                "-chardev".into(),
                format!("socket,id=ga,{ga},server=on,wait=off"),
                "-device".into(),
                "virtio-serial-pci".into(),
                "-device".into(),
                "virtserialport,chardev=ga,name=org.qemu.guest_agent.0".into(),
            ],
            GuestOs::Windows => vec![
                "-drive".to_string(),
                format!("{disk},if=none,id=disk"),
                "-device".into(),
                "ide-hd,drive=disk,bus=ide.0".into(),
                "-nic".into(),
                "user,model=e1000e".into(),
                // COM1 is the guest agent's, and COM2 the console log, for what writes one.
                "-chardev".into(),
                format!("socket,id=ga,{ga},server=on,wait=off"),
                "-device".into(),
                "isa-serial,chardev=ga,index=0".into(),
                "-chardev".into(),
                format!(
                    "file,id=console,path={}",
                    escape_opt(&log.display().to_string())
                ),
                "-device".into(),
                "isa-serial,chardev=console,index=1".into(),
                // Windows keeps the hardware clock in local time.
                "-rtc".into(),
                "base=localtime".into(),
            ],
        }
    }

    /// How the seed disk at `seed` is attached. Windows Setup looks for an answer file on
    /// removable drives.
    fn seed_drive(self, seed: &Path) -> Vec<String> {
        let file = format!(
            "file={},format=raw,readonly=on",
            escape_opt(&seed.display().to_string())
        );
        match self {
            GuestOs::Linux => vec!["-drive".into(), format!("{file},if=virtio")],
            GuestOs::Windows => vec![
                "-drive".into(),
                format!("{file},if=none,id=seed"),
                "-device".into(),
                "usb-storage,bus=xhci.0,drive=seed,removable=on".into(),
            ],
        }
    }
}

/// What `vm start` was asked for.
pub struct StartSpec {
    pub name: String,
    pub os: GuestOs,
    pub image: PathBuf,
    pub memory_mb: u64,
    pub cpus: u32,
    /// Write to the image instead of a throwaway overlay.
    pub persist: bool,
    /// cloud-init user-data, or a Windows answer file, to seed instead of the default;
    /// ignored with `seed: false`.
    pub user_data: Option<String>,
    /// A Windows guest agent's installer, for the seed disk.
    pub guest_agent: Option<PathBuf>,
    pub seed: bool,
    pub cdrom: Option<PathBuf>,
    /// `auto`, `kvm` or `tcg`.
    pub accel: String,
}

/// A running guest.
pub struct Vm {
    pub name: String,
    pub os: GuestOs,
    dir: PathBuf,
    child: Mutex<Child>,
    qmp: Mutex<Qmp>,
    /// Serializes guest agent conversations: its channel takes one client at a time.
    ga: Mutex<()>,
    rt: tokio::runtime::Handle,
    info: Value,
    serial_log: PathBuf,
    /// The guest agent's channel.
    ga_at: Endpoint,
}

/// The hardware accelerator this OS offers QEMU: KVM on Linux, WHPX (the Windows Hypervisor
/// Platform) on Windows.
#[cfg(unix)]
const HW_ACCEL: &str = "kvm";
#[cfg(windows)]
const HW_ACCEL: &str = "whpx";

/// Whether hardware acceleration can be used, and why not if not.
#[cfg(windows)]
fn hw_accel() -> std::result::Result<(), String> {
    if agent_hardware_windows::whpx() {
        Ok(())
    } else {
        Err("the Windows Hypervisor Platform feature is off (WinHvPlatform.dll is missing)".into())
    }
}

#[cfg(unix)]
fn hw_accel() -> std::result::Result<(), String> {
    kvm()
}

/// Whether KVM can be used, and why not if not.
#[cfg(unix)]
fn kvm() -> std::result::Result<(), String> {
    let path = Path::new("/dev/kvm");
    if !path.exists() {
        return Err(
            "/dev/kvm does not exist (no hardware virtualization, or nested virtualization is off)"
                .into(),
        );
    }
    let c = std::ffi::CString::new("/dev/kvm").expect("no NUL");
    // SAFETY: a valid NUL-terminated path.
    if unsafe { libc::access(c.as_ptr(), libc::R_OK | libc::W_OK) } != 0 {
        return Err("no permission to open /dev/kvm".into());
    }
    Ok(())
}

/// QEMU's name for an image's format, from its magic number (QEMU refuses to guess raw images
/// safely: a guest could write a header that changes the guess).
fn image_format(path: &Path) -> Result<&'static str> {
    let mut head = [0u8; 64];
    let mut f = std::fs::File::open(path)
        .map_err(|e| Error::from_io(&format!("opening {}", path.display()), &e))?;
    let n = f
        .read(&mut head)
        .map_err(|e| Error::from_io(&format!("reading {}", path.display()), &e))?;
    let head = &head[..n];
    Ok(if head.starts_with(b"QFI\xfb") {
        "qcow2"
    } else if head.starts_with(b"vhdxfile") {
        "vhdx"
    } else if head.starts_with(b"KDMV") {
        "vmdk"
    } else if head.starts_with(b"<<< Oracle VM VirtualBox Disk Image >>>") {
        "vdi"
    } else {
        "raw"
    })
}

fn default_user_data(name: &str) -> String {
    format!(
        "#cloud-config\n\
         hostname: {name}\n\
         users:\n\
         \x20 - name: agent\n\
         \x20   sudo: \"ALL=(ALL) NOPASSWD:ALL\"\n\
         \x20   shell: /bin/bash\n\
         \x20   lock_passwd: true\n\
         packages: [qemu-guest-agent, usbutils]\n\
         runcmd:\n\
         \x20 - [systemctl, enable, --now, qemu-guest-agent]\n"
    )
}

/// Windows Setup's answer file for a guest named `name`.
fn default_answers(name: &str) -> String {
    // A computer name is at most 15 characters, and takes no underscore.
    let computer: String = name.replace('_', "-").chars().take(15).collect();
    include_str!("windows-answers.xml")
        .replace("<ComputerName>NAME<", &format!("<ComputerName>{computer}<"))
}

/// What the seed disk holds. For Linux it is cloud-init's `meta-data` and `user-data` (its docs,
/// "NoCloud"); for Windows, Setup's answer file, and the guest agent's installer if given.
fn seed_files(spec: &StartSpec) -> Result<Vec<(&'static str, Vec<u8>)>> {
    let name = &spec.name;
    Ok(match spec.os {
        GuestOs::Linux => vec![
            (
                "meta-data",
                format!("instance-id: {name}\nlocal-hostname: {name}\n").into_bytes(),
            ),
            (
                "user-data",
                spec.user_data
                    .clone()
                    .unwrap_or_else(|| default_user_data(name))
                    .into_bytes(),
            ),
        ],
        GuestOs::Windows => {
            let mut files = vec![(
                "Autounattend.xml",
                spec.user_data
                    .clone()
                    .unwrap_or_else(|| default_answers(name))
                    .into_bytes(),
            )];
            if let Some(p) = &spec.guest_agent {
                files.push((
                    "qemu-ga.msi",
                    std::fs::read(p)
                        .map_err(|e| Error::from_io(&format!("reading {}", p.display()), &e))?,
                ));
            }
            files
        }
    })
}

/// A seed disk: a FAT volume labelled CIDATA, as cloud-init wants it. FAT rather than ISO 9660
/// because it needs no external tool.
fn write_seed(path: &Path, files: &[(&str, Vec<u8>)]) -> Result<()> {
    let io = |e: std::io::Error| Error::internal(format!("writing the seed disk: {e}"));
    let size: u64 = files.iter().map(|(_, body)| body.len() as u64).sum();
    let mut file = paths::private_file()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)
        .map_err(io)?;
    // Room for the files and the file system's own tables, in whole megabytes.
    file.set_len((size + size / 8 + (2 << 20)) >> 20 << 20)
        .map_err(io)?;
    fatfs::format_volume(
        &mut file,
        fatfs::FormatVolumeOptions::new().volume_label(*b"CIDATA     "),
    )
    .map_err(io)?;
    use std::io::Seek;
    file.rewind().map_err(io)?;
    let fs = fatfs::FileSystem::new(&mut file, fatfs::FsOptions::new()).map_err(io)?;
    for (file_name, body) in files {
        let mut f = fs.root_dir().create_file(file_name).map_err(io)?;
        f.write_all(body).map_err(io)?;
    }
    fs.unmount().map_err(io)
}

/// Keep at most the last `n` lines of a log file.
fn tail(path: &Path, n: usize) -> Vec<String> {
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    let start = bytes.len().saturating_sub(64 * 1024);
    let text = String::from_utf8_lossy(&bytes[start..]);
    let lines: Vec<String> = text
        .lines()
        .map(|l| l.trim_end_matches('\r').to_string())
        .filter(|l| !l.trim().is_empty())
        .collect();
    lines[lines.len().saturating_sub(n)..].to_vec()
}

impl Vm {
    /// Boot a guest. Returns once QEMU answers on QMP, not when the guest has booted.
    pub fn start(session: &str, spec: StartSpec, rt: tokio::runtime::Handle) -> Result<Vm> {
        let qemu = qemu();
        if Command::new(&qemu)
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_err()
        {
            return Err(Error::new(
                ErrorCode::BackendUnavailable,
                format!("{QEMU} is not installed"),
            )
            .with_fix(INSTALL_FIX));
        }
        if !spec.image.is_file() {
            return Err(Error::invalid(format!(
                "no disk image at {}",
                spec.image.display()
            )));
        }
        if let Some(c) = &spec.cdrom {
            if !c.is_file() {
                return Err(Error::invalid(format!("no ISO at {}", c.display())));
            }
        }
        #[cfg(unix)]
        let accel_fix = "sudo agent-hardware setup (adds you to the kvm group), or --accel tcg";
        #[cfg(windows)]
        let accel_fix = "turn on the Windows Hypervisor Platform (elevated: Enable-WindowsOptionalFeature -Online -FeatureName HypervisorPlatform, then restart), or --accel tcg";
        let (accel, warning) = match (spec.accel.as_str(), hw_accel()) {
            ("auto", Ok(())) => (HW_ACCEL, None),
            (a, Ok(())) if a == HW_ACCEL => (HW_ACCEL, None),
            (a, Err(why)) if a == HW_ACCEL => {
                return Err(Error::new(
                    ErrorCode::BackendUnavailable,
                    format!("{HW_ACCEL} is unavailable: {why}"),
                )
                .with_fix(accel_fix))
            }
            ("auto", Err(why)) => (
                "tcg",
                Some(format!(
                    "{why}; the guest is emulated, many times slower (fix: {accel_fix})"
                )),
            ),
            ("tcg", _) => ("tcg", None),
            (other, _) => {
                return Err(Error::invalid(format!(
                    "unknown --accel '{other}' (auto, {HW_ACCEL} or tcg)"
                )))
            }
        };
        let format = image_format(&spec.image)?;

        let dir = paths::runtime_dir().join(format!("vm-{session}-{}", spec.name));
        let _ = std::fs::remove_dir_all(&dir);
        paths::private_dir(&dir, false)
            .map_err(|e| Error::from_io(&format!("creating {}", dir.display()), &e))?;
        let qmp_at = Endpoint::new(&dir, "qmp")?;
        let ga_at = Endpoint::new(&dir, "ga")?;
        let serial_log = dir.join("console.log");
        let qemu_log = dir.join("qemu.log");

        let mut args: Vec<String> = vec![
            "-name".into(),
            // `process=` names the process on Linux (prctl); QEMU has no such thing elsewhere.
            if cfg!(target_os = "linux") {
                format!("agent-hardware-{},process=agent-hardware-vm-{}", spec.name, spec.name)
            } else {
                format!("agent-hardware-{}", spec.name)
            },
            "-machine".into(),
            format!("q35,accel={accel}"),
            "-cpu".into(),
            // WHPX does not implement `-cpu host`. Nor does it give its guests nested
            // virtualization, yet `max` offers them VMX: QEMU 11.1 on an i9-12900K stopped
            // before the firmware printed anything, with "WHPX: Unexpected VP exit code 4".
            // Without VMX (and SVM, its AMD twin) the guest boots.
            match accel {
                // Windows paces itself by Hyper-V's clocks where it finds them, and is slow
                // on a virtual CPU without them.
                "kvm" if spec.os == GuestOs::Windows => "host,hv_relaxed,hv_vapic,hv_spinlocks=0x1fff,hv_vpindex,hv_synic,hv_stimer,hv_time",
                "kvm" => "host",
                "whpx" => "max,-vmx,-svm",
                _ => "max",
            }
            .into(),
            "-m".into(),
            format!("{}M", spec.memory_mb),
            "-smp".into(),
            spec.cpus.to_string(),
            "-nodefaults".into(),
            "-no-user-config".into(),
            // Bochs VGA: every guest has a driver for it, and QMP can screenshot it.
            "-vga".into(),
            "std".into(),
            "-display".into(),
            "none".into(),
            // 15 USB 2 and 15 USB 3 root ports, the most xHCI allows (QEMU defaults to 4). A
            // device beyond the root ports lands behind a hub QEMU adds by itself, and that hub
            // is full speed: a high-speed camera behind it enumerates at 12 Mbit/s, too slow
            // for its isochronous stream, and the guest gets no frames.
            "-device".into(),
            "qemu-xhci,id=xhci,p2=15,p3=15".into(),
            "-qmp".into(),
            format!("{},server=on,wait=off", qmp_at.qmp()),
        ];
        let disk = format!(
            "file={},format={format},snapshot={}",
            escape_opt(&spec.image.display().to_string()),
            if spec.persist { "off" } else { "on" }
        );
        args.extend(spec.os.hardware(&disk, &ga_at.chardev(), &serial_log));
        if spec.seed {
            let seed = dir.join("seed.img");
            write_seed(&seed, &seed_files(&spec)?)?;
            args.extend(spec.os.seed_drive(&seed));
        }
        if let Some(c) = &spec.cdrom {
            args.extend(["-cdrom".into(), escape_opt(&c.display().to_string())]);
        }

        let log = std::fs::File::create(&qemu_log)
            .map_err(|e| Error::from_io("creating the QEMU log", &e))?;
        let log_err = log
            .try_clone()
            .map_err(|e| Error::from_io("creating the QEMU log", &e))?;
        let mut cmd = Command::new(&qemu);
        cmd.args(&args)
            .stdin(Stdio::null())
            .stdout(log)
            .stderr(log_err);
        let mut child = spawn(cmd).map_err(|e| Error::from_io(&format!("starting {QEMU}"), &e))?;

        // Wait for QMP, or for QEMU to give up and say why.
        let started = Instant::now();
        let qmp = loop {
            if let Ok(Some(status)) = child.try_wait() {
                let log = std::fs::read_to_string(&qemu_log).unwrap_or_default();
                return Err(Error::internal(format!("QEMU exited at start ({status})"))
                    .with_details(json!({ "qemu_log": log.lines().rev().take(20).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>() })));
            }
            if let Ok(q) = Qmp::connect(&qmp_at) {
                break q;
            }
            if started.elapsed() > QMP_TIMEOUT {
                let _ = child.kill();
                return Err(Error::internal(
                    "QEMU did not open its QMP socket within 10 seconds",
                ));
            }
            std::thread::sleep(Duration::from_millis(25));
        };

        let mut info = json!({
            "name": spec.name,
            "os": spec.os.name(),
            "pid": child.id(),
            "accel": accel,
            "image": spec.image,
            "format": format,
            "persist": spec.persist,
            "memory_mb": spec.memory_mb,
            "cpus": spec.cpus,
            "seed": spec.seed,
            "console_log": serial_log,
            "qemu_log": qemu_log,
        });
        if let Some(c) = &spec.cdrom {
            info["cdrom"] = json!(c);
        }
        if let Some(w) = warning {
            info["warning"] = json!(w);
        }
        Ok(Vm {
            name: spec.name,
            os: spec.os,
            dir,
            child: Mutex::new(child),
            qmp: Mutex::new(qmp),
            ga: Mutex::new(()),
            rt,
            info,
            serial_log,
            ga_at,
        })
    }

    pub fn running(&self) -> bool {
        matches!(
            self.child
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .try_wait(),
            Ok(None)
        )
    }

    fn qmp(&self, command: &str, arguments: Value) -> Result<Value> {
        if !self.running() {
            return Err(Error::new(
                ErrorCode::DeviceGone,
                format!("VM '{}' is not running", self.name),
            ));
        }
        self.qmp
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .execute(command, arguments)
    }

    /// `vm list` and `vm get`: what was started, and whether it still runs.
    pub fn describe(&self, devices: Vec<String>) -> Value {
        let mut v = self.info.clone();
        v["running"] = json!(self.running());
        v["devices"] = json!(devices);
        if let Ok(status) = self.qmp("query-status", json!({})) {
            v["status"] = status["status"].clone();
        }
        v
    }

    /// `describe`, plus the console's last lines and whether the guest agent answers.
    pub fn details(&self, devices: Vec<String>) -> Value {
        let mut v = self.describe(devices);
        v["console_tail"] = json!(tail(&self.serial_log, 20));
        v["guest_agent"] = json!(self.ga_ping(Duration::from_secs(1)).is_ok());
        v
    }

    /// Wait until the guest agent answers.
    pub fn wait(&self, timeout: Duration) -> Result<Value> {
        let start = Instant::now();
        loop {
            match self.ga_ping(Duration::from_secs(2)) {
                Ok(()) => {
                    return Ok(
                        json!({ "name": self.name, "guest_agent": true, "waited_ms": start.elapsed().as_millis() as u64 }),
                    )
                }
                Err(e) if e.code == ErrorCode::DeviceGone => return Err(e),
                Err(_) if start.elapsed() < timeout => {
                    std::thread::sleep(Duration::from_millis(500))
                }
                Err(_) => {
                    return Err(Error::new(
                        ErrorCode::Timeout,
                        format!(
                            "the guest agent in '{}' did not answer within {} ms",
                            self.name,
                            timeout.as_millis()
                        ),
                    )
                    .with_details(json!({ "console_tail": tail(&self.serial_log, 20) })))
                }
            }
        }
    }

    fn ga_ping(&self, timeout: Duration) -> Result<()> {
        if !self.running() {
            return Err(Error::new(
                ErrorCode::DeviceGone,
                format!("VM '{}' is not running", self.name),
            ));
        }
        let _one = self.ga.lock().unwrap_or_else(|e| e.into_inner());
        GuestAgent::connect(&self.ga_at, timeout)?;
        Ok(())
    }

    /// Run a program in the guest and wait for it.
    pub fn exec(&self, command: &[String], timeout: Duration) -> Result<Value> {
        let Some((program, args)) = command.split_first() else {
            return Err(Error::invalid(
                "name a program to run: agent-hardware vm exec <vm> -- <program> [args...]",
            ));
        };
        if !self.running() {
            return Err(Error::new(
                ErrorCode::DeviceGone,
                format!("VM '{}' is not running", self.name),
            ));
        }
        let _one = self.ga.lock().unwrap_or_else(|e| e.into_inner());
        let mut ga = GuestAgent::connect(&self.ga_at, Duration::from_secs(3)).map_err(|e| {
            Error::new(
                ErrorCode::BackendUnavailable,
                format!(
                    "the guest agent in '{}' is not answering ({})",
                    self.name, e.message
                ),
            )
            .with_fix(format!(
                "agent-hardware vm wait {} (a fresh cloud image installs it on first boot)",
                self.name
            ))
        })?;
        let started = ga.call(
            "guest-exec",
            json!({ "path": program, "arg": args, "capture-output": true }),
        )?;
        let pid = started["pid"]
            .as_i64()
            .ok_or_else(|| Error::internal(format!("guest-exec returned {started}")))?;
        let start = Instant::now();
        loop {
            let status = ga.call("guest-exec-status", json!({ "pid": pid }))?;
            if status["exited"] == true {
                let decode = |key: &str| {
                    let mut bytes = status[key].as_str().map(base64).unwrap_or_default();
                    let truncated = bytes.len() > MAX_OUTPUT;
                    bytes.truncate(MAX_OUTPUT);
                    (String::from_utf8_lossy(&bytes).into_owned(), truncated)
                };
                let (stdout, out_cut) = decode("out-data");
                let (stderr, err_cut) = decode("err-data");
                let mut v = json!({
                    "exit_code": status["exitcode"],
                    "stdout": stdout,
                    "stderr": stderr,
                    "ms": start.elapsed().as_millis() as u64,
                });
                if !status["signal"].is_null() {
                    v["signal"] = status["signal"].clone();
                }
                if out_cut
                    || err_cut
                    || status["out-truncated"] == true
                    || status["err-truncated"] == true
                {
                    v["truncated"] = json!(true);
                }
                return Ok(v);
            }
            if start.elapsed() > timeout {
                return Err(Error::new(
                    ErrorCode::Timeout,
                    format!(
                        "'{program}' was still running after {} ms",
                        timeout.as_millis()
                    ),
                )
                .with_details(json!({ "pid": pid })));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// The guest's screen as a PNG.
    pub fn screenshot(&self, out: &Path) -> Result<Value> {
        self.qmp("screendump", json!({ "filename": out, "format": "png" }))?;
        Ok(json!({ "name": self.name, "saved": out }))
    }

    /// Plug a device into the guest's xHCI controller.
    pub fn plug(self: &Arc<Self>, spec: &PlugSpec) -> Result<Box<dyn Device>> {
        let (func, speed) = UsbFunction::new(spec)?;
        let qemu_id = format!("ah-{}", spec.id);
        let socket = DeviceSocket::bind(&self.dir, &spec.id)?;
        // QEMU connects as the client when the chardev is added; the device then speaks
        // usbredir on it once `device_add` creates it.
        self.qmp("chardev-add", json!({ "id": qemu_id, "backend": { "type": "socket", "data": { "addr": socket.addr(), "server": false } } }))?;
        let accepted = sys_wait(Duration::from_secs(5), || socket.accept());
        let Some(stream) = accepted else {
            let _ = self.qmp("chardev-remove", json!({ "id": qemu_id }));
            return Err(Error::internal("QEMU did not connect to the device socket"));
        };
        stream
            .set_nonblocking(true)
            .map_err(|e| Error::from_io("device socket", &e))?;
        let stream = {
            let _guard = self.rt.enter();
            #[cfg(unix)]
            let stream = tokio::net::UnixStream::from_std(stream);
            #[cfg(windows)]
            let stream = tokio::net::TcpStream::from_std(stream);
            stream.map_err(|e| Error::from_io("device socket", &e))?
        };
        let served = func.function();
        let task = self.rt.spawn(async move {
            let _ = serve_redir(stream, served, speed).await;
        });
        if let Err(e) = self.qmp(
            "device_add",
            json!({ "driver": "usb-redir", "chardev": qemu_id, "id": qemu_id, "bus": "xhci.0" }),
        ) {
            task.abort();
            let _ = self.qmp("chardev-remove", json!({ "id": qemu_id }));
            return Err(e);
        }
        let device = VmDevice {
            vm: self.clone(),
            qemu_id,
            func,
            task: Mutex::new(Some(task)),
        };
        // A booted guest configures a new device within a second; a booting one, later.
        sys_wait(CONFIGURE_WAIT, || device.func.configured().then_some(()));
        Ok(Box::new(device))
    }

    /// Power off at once, as pulling the plug: QMP `quit`, then kill if it lingers.
    pub fn stop(&self) {
        let _ = self
            .qmp
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .execute("quit", json!({}));
        let mut child = self.child.lock().unwrap_or_else(|e| e.into_inner());
        let start = Instant::now();
        while matches!(child.try_wait(), Ok(None)) {
            if start.elapsed() > Duration::from_secs(5) {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Drop for Vm {
    fn drop(&mut self) {
        if self.running() {
            self.stop();
        }
    }
}

/// The socket a device's usbredir stream comes in on: QEMU connects to it.
struct DeviceSocket {
    #[cfg(unix)]
    listener: std::os::unix::net::UnixListener,
    #[cfg(unix)]
    path: PathBuf,
    #[cfg(windows)]
    listener: std::net::TcpListener,
}

impl DeviceSocket {
    fn bind(dir: &Path, id: &str) -> Result<DeviceSocket> {
        let fail = |e: std::io::Error| Error::from_io("creating the device socket", &e);
        #[cfg(unix)]
        let socket = {
            let path = dir.join(format!("{id}.sock"));
            let _ = std::fs::remove_file(&path);
            DeviceSocket {
                listener: std::os::unix::net::UnixListener::bind(&path).map_err(fail)?,
                path,
            }
        };
        #[cfg(windows)]
        let socket = {
            let _ = (dir, id);
            DeviceSocket {
                listener: std::net::TcpListener::bind(("127.0.0.1", 0)).map_err(fail)?,
            }
        };
        socket.listener.set_nonblocking(true).map_err(fail)?;
        Ok(socket)
    }

    /// QMP's `SocketAddressLegacy` for it.
    fn addr(&self) -> Value {
        #[cfg(unix)]
        {
            json!({ "type": "unix", "data": { "path": self.path } })
        }
        #[cfg(windows)]
        {
            let port = self.listener.local_addr().map(|a| a.port()).unwrap_or(0);
            json!({ "type": "inet", "data": { "host": "127.0.0.1", "port": port.to_string() } })
        }
    }

    fn accept(&self) -> Option<Stream> {
        self.listener.accept().ok().map(|(s, _)| s)
    }
}

#[cfg(unix)]
impl Drop for DeviceSocket {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Start a process that dies with the daemon.
///
/// On Linux the child asks for SIGKILL when its parent goes (`PR_SET_PDEATHSIG`). The kernel
/// means the parent *thread*, so the fork happens on one thread that lives as long as the
/// daemon: forked from a pool thread, QEMU would be killed when the pool retired the thread.
/// On Windows the child joins a job object whose only handle the daemon holds, marked to
/// kill its processes when that handle closes, which it does when the daemon exits however
/// it exits.
#[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
fn spawn(mut cmd: Command) -> std::io::Result<Child> {
    type Job = (Command, std::sync::mpsc::Sender<std::io::Result<Child>>);
    static SPAWNER: std::sync::OnceLock<Mutex<std::sync::mpsc::Sender<Job>>> =
        std::sync::OnceLock::new();
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: only async-signal-safe calls between fork and exec.
        let parent = unsafe { libc::getpid() };
        unsafe {
            cmd.pre_exec(move || {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                // The daemon may have died before the prctl took effect.
                if libc::getppid() != parent {
                    libc::_exit(1);
                }
                Ok(())
            });
        }
    }
    let jobs = SPAWNER.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("vm-spawner".into())
            .spawn(move || {
                for (mut cmd, reply) in rx {
                    let _ = reply.send(cmd.spawn());
                }
            })
            .expect("spawning a thread");
        Mutex::new(tx)
    });
    let (reply, result) = std::sync::mpsc::channel();
    jobs.lock()
        .unwrap_or_else(|e| e.into_inner())
        .send((cmd, reply))
        .map_err(|_| std::io::Error::other("the VM spawner thread is gone"))?;
    let child = result
        .recv()
        .map_err(|_| std::io::Error::other("the VM spawner thread is gone"))??;
    #[cfg(windows)]
    if let Err(e) = kill_with_daemon(&child) {
        let mut child = child;
        let _ = child.kill();
        return Err(e);
    }
    Ok(child)
}

/// Put `child` in the daemon's kill-on-close job.
#[cfg(windows)]
fn kill_with_daemon(child: &Child) -> std::io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    /// The job's handle, as an integer so the static is `Sync`; never closed, so the job lives
    /// exactly as long as the daemon's process.
    static JOB: std::sync::OnceLock<std::result::Result<isize, String>> =
        std::sync::OnceLock::new();
    let job = JOB.get_or_init(|| {
        // SAFETY: creating an unnamed job and setting its limits; the struct is fully
        // initialized and its size given.
        unsafe {
            let job = CreateJobObjectW(None, None).map_err(|e| e.to_string())?;
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                &limits as *const _ as *const std::ffi::c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
            .map_err(|e| e.to_string())?;
            Ok(job.0 as isize)
        }
    });
    let job = job
        .as_ref()
        .map_err(|e| std::io::Error::other(format!("creating the VM job object: {e}")))?;
    // SAFETY: both handles are live: the job's is never closed, the child's is owned by `child`.
    unsafe {
        AssignProcessToJobObject(
            HANDLE(*job as *mut std::ffi::c_void),
            HANDLE(child.as_raw_handle()),
        )
    }
    .map_err(|e| std::io::Error::other(format!("adding QEMU to the VM job object: {e}")))
}

/// QEMU's `-drive file=` and `-cdrom` values separate options with commas; a literal comma
/// is written twice.
fn escape_opt(s: &str) -> String {
    s.replace(',', ",,")
}

fn sys_wait<T>(limit: Duration, mut probe: impl FnMut() -> Option<T>) -> Option<T> {
    let start = Instant::now();
    loop {
        if let Some(v) = probe() {
            return Some(v);
        }
        if start.elapsed() >= limit {
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A device plugged into a guest.
struct VmDevice {
    vm: Arc<Vm>,
    qemu_id: String,
    func: UsbFunction,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl VmDevice {
    fn alive(&self) -> Result<()> {
        let finished = self
            .task
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_none_or(|t| t.is_finished());
        if finished || !self.vm.running() {
            return Err(Error::new(
                ErrorCode::DeviceGone,
                format!("the device left VM '{}'", self.vm.name),
            )
            .unsafe_retry());
        }
        Ok(())
    }
}

impl Device for VmDevice {
    fn send(&self, event: &InputEvent, state: &State) -> Result<()> {
        self.alive()?;
        self.func.send(event, state)
    }

    fn details(&self) -> Value {
        let mut d = self.func.details();
        d["vm"] = json!(self.vm.name);
        d["qemu_id"] = json!(self.qemu_id);
        d
    }

    fn observed(&self) -> Value {
        self.func.observed()
    }

    fn video(&self) -> Option<&dyn VideoSink> {
        self.func.video()
    }

    fn audio(&self) -> Option<&dyn AudioSink> {
        self.func.audio()
    }

    fn recorder(&self) -> Option<&dyn Recorder> {
        self.func.recorder()
    }

    fn serial(&self) -> Option<&dyn SerialPort> {
        self.func.serial()
    }

    fn security_key(&self) -> Option<&dyn agent_hardware_core::SecurityKey> {
        self.func.security_key()
    }

    fn monitor(&self) -> Option<&dyn agent_hardware_core::Monitor> {
        self.func.monitor()
    }

    fn printer(&self) -> Option<&dyn agent_hardware_core::Printer> {
        self.func.printer()
    }

    fn midi(&self) -> Option<&dyn agent_hardware_core::MidiPort> {
        self.func.midi()
    }

    fn printer3d(&self) -> Option<&dyn agent_hardware_core::Printer3d> {
        self.func.printer3d()
    }

    fn scanner(&self) -> Option<&dyn agent_hardware_core::Scanner> {
        self.func.scanner()
    }

    fn network(&self) -> Option<&dyn agent_hardware_core::NetworkPort> {
        self.func.network()
    }

    fn radio(&self) -> Option<std::sync::Arc<dyn agent_hardware_core::Radio>> {
        self.func.radio()
    }

    fn report(&self, state: &State) -> Result<()> {
        self.alive()?;
        self.func.report(state)
    }

    fn unplug(&self) -> Result<()> {
        let task = self.task.lock().unwrap_or_else(|e| e.into_inner()).take();
        if self.vm.running() {
            // USB device removal is immediate in QEMU (no guest handshake, unlike PCI); the
            // chardev is free once the device is gone.
            let _ = self.vm.qmp("device_del", json!({ "id": self.qemu_id }));
            let removed = sys_wait(Duration::from_secs(2), || {
                self.vm
                    .qmp("chardev-remove", json!({ "id": self.qemu_id }))
                    .ok()
            });
            if removed.is_none() {
                eprintln!("{}: chardev {} not removed", self.vm.name, self.qemu_id);
            }
        }
        if let Some(t) = task {
            t.abort();
        }
        Ok(())
    }
}

/// A QMP connection (QEMU's docs/interop/qmp-spec): one JSON object per line; events arrive
/// between replies and are skipped.
struct Qmp {
    reader: BufReader<Stream>,
    writer: Stream,
}

impl Qmp {
    fn connect(at: &Endpoint) -> std::io::Result<Qmp> {
        let stream = at.connect()?;
        stream.set_read_timeout(Some(QMP_TIMEOUT))?;
        let writer = stream.try_clone()?;
        let mut q = Qmp {
            reader: BufReader::new(stream),
            writer,
        };
        let mut greeting = String::new();
        q.reader.read_line(&mut greeting)?;
        q.execute("qmp_capabilities", json!({}))
            .map_err(|e| std::io::Error::other(e.message))?;
        Ok(q)
    }

    fn execute(&mut self, command: &str, arguments: Value) -> Result<Value> {
        let io = |e: std::io::Error| Error::internal(format!("QMP {command}: {e}"));
        let mut line = serde_json::to_vec(&json!({ "execute": command, "arguments": arguments }))
            .expect("serializable");
        line.push(b'\n');
        self.writer.write_all(&line).map_err(io)?;
        loop {
            let mut reply = String::new();
            if self.reader.read_line(&mut reply).map_err(io)? == 0 {
                // `quit` closes the socket as its answer.
                return if command == "quit" {
                    Ok(Value::Null)
                } else {
                    Err(Error::internal(format!(
                        "QMP {command}: QEMU closed the connection"
                    )))
                };
            }
            let v: Value = serde_json::from_str(&reply)
                .map_err(|e| Error::internal(format!("QMP {command}: {e}")))?;
            if v.get("event").is_some() {
                continue;
            }
            if let Some(r) = v.get("return") {
                return Ok(r.clone());
            }
            if let Some(e) = v.get("error") {
                return Err(Error::internal(format!(
                    "QMP {command}: {}",
                    e["desc"].as_str().unwrap_or("failed")
                ))
                .with_details(e.clone()));
            }
        }
    }
}

/// JSON in ASCII alone, every other character a `\u` escape in UTF-16 (RFC 8259 §7). A Windows
/// guest's agent reads a serial port that drops the top bit of each byte.
fn ascii_json(v: &Value) -> String {
    let mut out = String::new();
    for c in v.to_string().chars() {
        if c.is_ascii() {
            out.push(c);
            continue;
        }
        for unit in c.encode_utf16(&mut [0; 2]) {
            out.push_str(&format!("\\u{unit:04x}"));
        }
    }
    out
}

/// The QEMU guest agent's protocol (qemu-ga, docs/interop/qemu-ga-ref): JSON commands over the
/// virtio-serial channel. A reconnecting client first sends `guest-sync-delimited`, whose
/// reply is preceded by a 0xFF byte, to discard anything a previous client left unread.
struct GuestAgent {
    stream: Stream,
    buf: Vec<u8>,
}

impl GuestAgent {
    fn connect(at: &Endpoint, timeout: Duration) -> Result<GuestAgent> {
        let stream = at
            .connect()
            .map_err(|e| Error::from_io("connecting to the guest agent channel", &e))?;
        stream
            .set_read_timeout(Some(Duration::from_millis(200)))
            .map_err(|e| Error::from_io("guest agent", &e))?;
        let mut ga = GuestAgent {
            stream,
            buf: Vec::new(),
        };
        // A fresh id per connection, so a reply meant for an earlier client is never taken
        // for ours.
        let id = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(1, |d| d.as_nanos() as u64 & 0x7FFF_FFFF_FFFF);
        let request = json!({ "execute": "guest-sync-delimited", "arguments": { "id": id } });
        ga.send(&request)?;
        let start = Instant::now();
        loop {
            // Skip to the delimiter, then read replies until ours.
            if let Some(at) = ga.buf.iter().position(|&b| b == 0xFF) {
                ga.buf.drain(..=at);
                while let Some(v) = ga.next_reply(start, timeout)? {
                    if v["return"].as_u64() == Some(id) {
                        return Ok(ga);
                    }
                }
            }
            if start.elapsed() > timeout {
                return Err(Error::new(
                    ErrorCode::Timeout,
                    "the guest agent did not answer",
                ));
            }
            ga.fill()?;
        }
    }

    fn send(&mut self, v: &Value) -> Result<()> {
        let line = ascii_json(v) + "\n";
        self.stream
            .write_all(line.as_bytes())
            .map_err(|e| Error::from_io("writing to the guest agent", &e))
    }

    fn fill(&mut self) -> Result<()> {
        let mut chunk = [0u8; 65536];
        match self.stream.read(&mut chunk) {
            Ok(0) => Err(Error::internal("the guest agent channel closed")),
            Ok(n) => {
                self.buf.extend_from_slice(&chunk[..n]);
                Ok(())
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                Ok(())
            }
            Err(e) => Err(Error::from_io("reading from the guest agent", &e)),
        }
    }

    /// The next complete reply line, or `None` if none is complete yet.
    fn next_reply(&mut self, start: Instant, timeout: Duration) -> Result<Option<Value>> {
        loop {
            if let Some(at) = self.buf.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = self.buf.drain(..=at).collect();
                let text = String::from_utf8_lossy(&line);
                if text.trim().is_empty() {
                    continue;
                }
                return serde_json::from_str(text.trim())
                    .map(Some)
                    .map_err(|e| Error::internal(format!("guest agent reply: {e}")));
            }
            if start.elapsed() > timeout {
                return Ok(None);
            }
            self.fill()?;
        }
    }

    fn call(&mut self, command: &str, arguments: Value) -> Result<Value> {
        self.send(&json!({ "execute": command, "arguments": arguments }))?;
        let start = Instant::now();
        match self.next_reply(start, Duration::from_secs(10))? {
            Some(v) if v.get("return").is_some() => Ok(v["return"].clone()),
            Some(v) => Err(Error::internal(format!(
                "guest agent {command}: {}",
                v["error"]["desc"].as_str().unwrap_or("failed")
            ))
            .with_details(v["error"].clone())),
            None => Err(Error::new(
                ErrorCode::Timeout,
                format!("the guest agent did not answer {command}"),
            )),
        }
    }
}

/// Standard base64 (RFC 4648 §4), as qemu-ga encodes output; invalid characters are skipped.
fn base64(text: &str) -> Vec<u8> {
    let value = |c: u8| match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    };
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0);
    for v in text.bytes().filter_map(value) {
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_decodes() {
        assert_eq!(base64("aGVsbG8gd29ybGQK"), b"hello world\n");
        assert_eq!(base64("YQ=="), b"a");
        assert_eq!(base64("YWI="), b"ab");
        assert_eq!(base64(""), b"");
    }

    #[test]
    fn guest_agent_commands_are_ascii() {
        let v = json!({ "arg": "\"Ünïcode\" ş 🎧\n" });
        let text = ascii_json(&v);
        assert!(text.is_ascii() && text.contains("\\ud83c\\udfa7"), "{text}");
        assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), v);
    }

    fn spec(os: GuestOs) -> StartSpec {
        StartSpec {
            name: "win_guest-of-tests".into(),
            os,
            image: "disk".into(),
            memory_mb: 4096,
            cpus: 2,
            persist: false,
            user_data: None,
            guest_agent: None,
            seed: true,
            cdrom: None,
            accel: "auto".into(),
        }
    }

    #[test]
    fn a_windows_seed_has_the_answer_file_and_the_guest_agent() {
        let dir = std::env::temp_dir();
        let (path, msi) = (
            dir.join(format!("ah-winseed-{}.img", std::process::id())),
            dir.join(format!("ah-winseed-{}.msi", std::process::id())),
        );
        std::fs::write(&msi, vec![7u8; 12 << 20]).unwrap();
        let files = seed_files(&StartSpec {
            guest_agent: Some(msi.clone()),
            ..spec(GuestOs::Windows)
        })
        .unwrap();
        write_seed(&path, &files).unwrap();
        let mut f = std::fs::File::open(&path).unwrap();
        let fs = fatfs::FileSystem::new(&mut f, fatfs::FsOptions::new()).unwrap();
        let mut answers = String::new();
        fs.root_dir()
            .open_file("Autounattend.xml")
            .unwrap()
            .read_to_string(&mut answers)
            .unwrap();
        assert!(answers.contains("<ComputerName>win-guest-of-te</ComputerName>"));
        let mut agent = Vec::new();
        fs.root_dir()
            .open_file("qemu-ga.msi")
            .unwrap()
            .read_to_end(&mut agent)
            .unwrap();
        assert_eq!(agent.len(), 12 << 20);
        drop(fs);
        std::fs::remove_file(path).unwrap();
        std::fs::remove_file(msi).unwrap();
    }

    #[test]
    fn a_windows_guest_gets_no_virtio() {
        let log = Path::new("console.log");
        let args = |os: GuestOs| {
            [
                os.hardware("file=disk", "path=ga", log),
                os.seed_drive(Path::new("seed.img")),
            ]
            .concat()
            .join(" ")
        };
        assert!(args(GuestOs::Linux).contains("virtio"));
        assert!(!args(GuestOs::Windows).contains("virt"));
    }

    #[test]
    fn seed_is_a_cidata_volume() {
        let path = std::env::temp_dir().join(format!("ah-seed-test-{}.img", std::process::id()));
        write_seed(&path, &seed_files(&spec(GuestOs::Linux)).unwrap()).unwrap();
        let mut f = std::fs::File::open(&path).unwrap();
        let fs = fatfs::FileSystem::new(&mut f, fatfs::FsOptions::new()).unwrap();
        assert_eq!(fs.volume_label().trim_end(), "CIDATA");
        let mut user_data = String::new();
        fs.root_dir()
            .open_file("user-data")
            .unwrap()
            .read_to_string(&mut user_data)
            .unwrap();
        assert!(user_data.starts_with("#cloud-config\n"));
        assert!(user_data.contains("qemu-guest-agent"));
        drop(fs);
        assert_eq!(image_format(&path).unwrap(), "raw");
        std::fs::remove_file(path).unwrap();
    }
}
