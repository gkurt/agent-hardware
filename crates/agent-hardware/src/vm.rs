//! The VM tier: QEMU guests owned by the session daemon, with agent-hardware's USB devices
//! plugged into them.
//!
//! - A guest is a QEMU process (KVM when `/dev/kvm` is usable) on a q35 machine with an xHCI
//!   controller. The daemon is its parent, and on Linux the kernel kills it if the daemon
//!   dies, so a VM never outlives its session, like every other device.
//! - The daemon drives QEMU over QMP (its JSON control socket): devices are hot-plugged as
//!   `usb-redir` devices whose chardev is a socket the daemon serves with
//!   [`agent_hardware_usb::serve_redir`], so the guest's own USB stack enumerates the same
//!   class functions the host gets through vhci-hcd, and binds its own in-box drivers.
//! - `vm exec` runs commands through the QEMU guest agent (`qemu-ga`) on a virtio-serial
//!   channel; `vm screenshot` is QMP's `screendump`.
//! - Unless told otherwise, a guest also gets a small FAT disk labelled `CIDATA`: cloud-init's
//!   NoCloud seed, which makes a stock cloud image create an `agent` user and install the
//!   guest agent on first boot. Images without cloud-init ignore it.

use crate::paths;
use agent_hardware_core::{
    AudioSink, Device, Error, ErrorCode, InputEvent, PlugSpec, Recorder, Result, SerialPort, State, VideoSink,
};
use agent_hardware_usb::{serve_redir, UsbFunction};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const QEMU: &str = "qemu-system-x86_64";
const INSTALL_FIX: &str = "install QEMU (Debian/Ubuntu: sudo apt install qemu-system-x86 qemu-utils; Fedora: sudo dnf install qemu-kvm)";
const QMP_TIMEOUT: Duration = Duration::from_secs(10);
/// How long `plug --vm` waits for the guest to configure the device before returning anyway
/// (a guest still booting configures it later).
const CONFIGURE_WAIT: Duration = Duration::from_secs(5);
pub const MAX_WAIT_MS: u64 = 1_800_000;
/// The guest agent's output is base64 in JSON; keep what an agent reads bounded.
const MAX_OUTPUT: usize = 1 << 20;

/// What `vm start` was asked for.
pub struct StartSpec {
    pub name: String,
    pub image: PathBuf,
    pub memory_mb: u64,
    pub cpus: u32,
    /// Write to the image instead of a throwaway overlay.
    pub persist: bool,
    /// cloud-init user-data to seed instead of the default; ignored with `seed: false`.
    pub user_data: Option<String>,
    pub seed: bool,
    pub cdrom: Option<PathBuf>,
    /// `auto`, `kvm` or `tcg`.
    pub accel: String,
}

/// A running guest.
pub struct Vm {
    pub name: String,
    dir: PathBuf,
    child: Mutex<Child>,
    qmp: Mutex<Qmp>,
    /// Serializes guest agent conversations: its channel takes one client at a time.
    ga: Mutex<()>,
    rt: tokio::runtime::Handle,
    info: Value,
    serial_log: PathBuf,
}

/// Whether KVM can be used, and why not if not.
fn kvm() -> std::result::Result<(), String> {
    let path = Path::new("/dev/kvm");
    if !path.exists() {
        return Err("/dev/kvm does not exist (no hardware virtualization, or nested virtualization is off)".into());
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
    let mut f = std::fs::File::open(path).map_err(|e| Error::from_io(&format!("opening {}", path.display()), &e))?;
    let n = f.read(&mut head).map_err(|e| Error::from_io(&format!("reading {}", path.display()), &e))?;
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

/// A NoCloud seed: a FAT volume labelled CIDATA holding `meta-data` and `user-data`
/// (cloud-init docs, "NoCloud"). FAT rather than ISO 9660 because it needs no external tool.
fn write_seed(path: &Path, name: &str, user_data: &str) -> Result<()> {
    let io = |e: std::io::Error| Error::internal(format!("writing the cloud-init seed: {e}"));
    let mut file = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).mode(0o600).open(path)
    }
    .map_err(io)?;
    file.set_len(2 << 20).map_err(io)?;
    fatfs::format_volume(&mut file, fatfs::FormatVolumeOptions::new().volume_label(*b"CIDATA     ")).map_err(io)?;
    use std::io::Seek;
    file.rewind().map_err(io)?;
    let fs = fatfs::FileSystem::new(&mut file, fatfs::FsOptions::new()).map_err(io)?;
    for (file_name, body) in [("meta-data", format!("instance-id: {name}\nlocal-hostname: {name}\n")), ("user-data", user_data.to_string())] {
        let mut f = fs.root_dir().create_file(file_name).map_err(io)?;
        f.write_all(body.as_bytes()).map_err(io)?;
    }
    fs.unmount().map_err(io)
}

/// Keep at most the last `n` lines of a log file.
fn tail(path: &Path, n: usize) -> Vec<String> {
    let Ok(bytes) = std::fs::read(path) else { return Vec::new() };
    let start = bytes.len().saturating_sub(64 * 1024);
    let text = String::from_utf8_lossy(&bytes[start..]);
    let lines: Vec<String> = text.lines().map(|l| l.trim_end_matches('\r').to_string()).filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(n)..].to_vec()
}

impl Vm {
    /// Boot a guest. Returns once QEMU answers on QMP, not when the guest has booted.
    pub fn start(session: &str, spec: StartSpec, rt: tokio::runtime::Handle) -> Result<Vm> {
        if Command::new(QEMU).arg("--version").stdout(Stdio::null()).stderr(Stdio::null()).status().is_err() {
            return Err(Error::new(ErrorCode::BackendUnavailable, format!("{QEMU} is not installed")).with_fix(INSTALL_FIX));
        }
        if !spec.image.is_file() {
            return Err(Error::invalid(format!("no disk image at {}", spec.image.display())));
        }
        if let Some(c) = &spec.cdrom {
            if !c.is_file() {
                return Err(Error::invalid(format!("no ISO at {}", c.display())));
            }
        }
        let (accel, warning) = match (spec.accel.as_str(), kvm()) {
            ("auto" | "kvm", Ok(())) => ("kvm", None),
            ("kvm", Err(why)) => {
                return Err(Error::new(ErrorCode::BackendUnavailable, format!("KVM is unavailable: {why}"))
                    .with_fix("sudo agent-hardware setup (adds you to the kvm group), or --accel tcg"))
            }
            ("auto", Err(why)) => ("tcg", Some(format!("{why}; the guest is emulated, many times slower (fix: sudo agent-hardware setup)"))),
            ("tcg", _) => ("tcg", None),
            (other, _) => return Err(Error::invalid(format!("unknown --accel '{other}' (auto, kvm or tcg)"))),
        };
        let format = image_format(&spec.image)?;

        let dir = paths::runtime_dir().join(format!("vm-{session}-{}", spec.name));
        let _ = std::fs::remove_dir_all(&dir);
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new().mode(0o700).create(&dir).map_err(|e| Error::from_io(&format!("creating {}", dir.display()), &e))?;
        }
        let qmp_path = dir.join("qmp.sock");
        let ga_path = dir.join("ga.sock");
        let serial_log = dir.join("console.log");
        let qemu_log = dir.join("qemu.log");

        let mut args: Vec<String> = vec![
            "-name".into(),
            format!("agent-hardware-{},process=agent-hardware-vm-{}", spec.name, spec.name),
            "-machine".into(),
            format!("q35,accel={accel}"),
            "-cpu".into(),
            if accel == "kvm" { "host" } else { "max" }.into(),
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
            "-drive".into(),
            format!(
                "file={},format={format},if=virtio,snapshot={}",
                escape_opt(&spec.image.display().to_string()),
                if spec.persist { "off" } else { "on" }
            ),
            "-nic".into(),
            "user,model=virtio-net-pci".into(),
            "-serial".into(),
            format!("file:{}", serial_log.display()),
            "-chardev".into(),
            format!("socket,id=ga,path={},server=on,wait=off", ga_path.display()),
            "-device".into(),
            "virtio-serial-pci".into(),
            "-device".into(),
            "virtserialport,chardev=ga,name=org.qemu.guest_agent.0".into(),
            "-qmp".into(),
            format!("unix:{},server=on,wait=off", qmp_path.display()),
        ];
        if spec.seed {
            let seed = dir.join("seed.img");
            let user_data = spec.user_data.clone().unwrap_or_else(|| default_user_data(&spec.name));
            write_seed(&seed, &spec.name, &user_data)?;
            args.extend(["-drive".into(), format!("file={},format=raw,if=virtio,readonly=on", seed.display())]);
        }
        if let Some(c) = &spec.cdrom {
            args.extend(["-cdrom".into(), escape_opt(&c.display().to_string())]);
        }

        let log = std::fs::File::create(&qemu_log).map_err(|e| Error::from_io("creating the QEMU log", &e))?;
        let log_err = log.try_clone().map_err(|e| Error::from_io("creating the QEMU log", &e))?;
        let mut cmd = Command::new(QEMU);
        cmd.args(&args).stdin(Stdio::null()).stdout(log).stderr(log_err);
        let mut child = spawn(cmd).map_err(|e| Error::from_io(&format!("starting {QEMU}"), &e))?;

        // Wait for QMP, or for QEMU to give up and say why.
        let started = Instant::now();
        let qmp = loop {
            if let Ok(Some(status)) = child.try_wait() {
                let log = std::fs::read_to_string(&qemu_log).unwrap_or_default();
                return Err(Error::internal(format!("QEMU exited at start ({status})"))
                    .with_details(json!({ "qemu_log": log.lines().rev().take(20).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>() })));
            }
            if let Ok(q) = Qmp::connect(&qmp_path) {
                break q;
            }
            if started.elapsed() > QMP_TIMEOUT {
                let _ = child.kill();
                return Err(Error::internal("QEMU did not open its QMP socket within 10 seconds"));
            }
            std::thread::sleep(Duration::from_millis(25));
        };

        let mut info = json!({
            "name": spec.name,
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
        Ok(Vm { name: spec.name, dir, child: Mutex::new(child), qmp: Mutex::new(qmp), ga: Mutex::new(()), rt, info, serial_log })
    }

    pub fn running(&self) -> bool {
        matches!(self.child.lock().unwrap_or_else(|e| e.into_inner()).try_wait(), Ok(None))
    }

    fn qmp(&self, command: &str, arguments: Value) -> Result<Value> {
        if !self.running() {
            return Err(Error::new(ErrorCode::DeviceGone, format!("VM '{}' is not running", self.name)));
        }
        self.qmp.lock().unwrap_or_else(|e| e.into_inner()).execute(command, arguments)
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
                Ok(()) => return Ok(json!({ "name": self.name, "guest_agent": true, "waited_ms": start.elapsed().as_millis() as u64 })),
                Err(e) if e.code == ErrorCode::DeviceGone => return Err(e),
                Err(_) if start.elapsed() < timeout => std::thread::sleep(Duration::from_millis(500)),
                Err(_) => {
                    return Err(Error::new(ErrorCode::Timeout, format!("the guest agent in '{}' did not answer within {} ms", self.name, timeout.as_millis()))
                        .with_details(json!({ "console_tail": tail(&self.serial_log, 20) })))
                }
            }
        }
    }

    fn ga_ping(&self, timeout: Duration) -> Result<()> {
        if !self.running() {
            return Err(Error::new(ErrorCode::DeviceGone, format!("VM '{}' is not running", self.name)));
        }
        let _one = self.ga.lock().unwrap_or_else(|e| e.into_inner());
        GuestAgent::connect(&self.dir.join("ga.sock"), timeout)?;
        Ok(())
    }

    /// Run a program in the guest and wait for it.
    pub fn exec(&self, command: &[String], timeout: Duration) -> Result<Value> {
        let Some((program, args)) = command.split_first() else {
            return Err(Error::invalid("name a program to run: agent-hardware vm exec <vm> -- <program> [args...]"));
        };
        if !self.running() {
            return Err(Error::new(ErrorCode::DeviceGone, format!("VM '{}' is not running", self.name)));
        }
        let _one = self.ga.lock().unwrap_or_else(|e| e.into_inner());
        let mut ga = GuestAgent::connect(&self.dir.join("ga.sock"), Duration::from_secs(3)).map_err(|e| {
            Error::new(ErrorCode::BackendUnavailable, format!("the guest agent in '{}' is not answering ({})", self.name, e.message))
                .with_fix(format!("agent-hardware vm wait {} (a fresh cloud image installs it on first boot)", self.name))
        })?;
        let started = ga.call("guest-exec", json!({ "path": program, "arg": args, "capture-output": true }))?;
        let pid = started["pid"].as_i64().ok_or_else(|| Error::internal(format!("guest-exec returned {started}")))?;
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
                if out_cut || err_cut || status["out-truncated"] == true || status["err-truncated"] == true {
                    v["truncated"] = json!(true);
                }
                return Ok(v);
            }
            if start.elapsed() > timeout {
                return Err(Error::new(ErrorCode::Timeout, format!("'{program}' was still running after {} ms", timeout.as_millis()))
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
        let path = self.dir.join(format!("{}.sock", spec.id));
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).map_err(|e| Error::from_io("creating the device socket", &e))?;
        listener.set_nonblocking(true).map_err(|e| Error::from_io("device socket", &e))?;
        // QEMU connects as the client when the chardev is added; the device then speaks
        // usbredir on it once `device_add` creates it.
        self.qmp(
            "chardev-add",
            json!({ "id": qemu_id, "backend": { "type": "socket", "data": {
                "addr": { "type": "unix", "data": { "path": path } }, "server": false } } }),
        )?;
        let accepted = sys_wait(Duration::from_secs(5), || listener.accept().ok().map(|(s, _)| s));
        let _ = std::fs::remove_file(&path);
        let Some(stream) = accepted else {
            let _ = self.qmp("chardev-remove", json!({ "id": qemu_id }));
            return Err(Error::internal("QEMU did not connect to the device socket"));
        };
        stream.set_nonblocking(true).map_err(|e| Error::from_io("device socket", &e))?;
        let stream = {
            let _guard = self.rt.enter();
            tokio::net::UnixStream::from_std(stream).map_err(|e| Error::from_io("device socket", &e))?
        };
        let served = func.function();
        let task = self.rt.spawn(async move {
            let _ = serve_redir(stream, served, speed).await;
        });
        if let Err(e) = self.qmp("device_add", json!({ "driver": "usb-redir", "chardev": qemu_id, "id": qemu_id, "bus": "xhci.0" })) {
            task.abort();
            let _ = self.qmp("chardev-remove", json!({ "id": qemu_id }));
            return Err(e);
        }
        let device = VmDevice { vm: self.clone(), qemu_id, func, task: Mutex::new(Some(task)) };
        // A booted guest configures a new device within a second; a booting one, later.
        sys_wait(CONFIGURE_WAIT, || device.func.configured().then_some(()));
        Ok(Box::new(device))
    }

    /// Power off at once, as pulling the plug: QMP `quit`, then kill if it lingers.
    pub fn stop(&self) {
        let _ = self.qmp.lock().unwrap_or_else(|e| e.into_inner()).execute("quit", json!({}));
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

/// Start a process that dies with the daemon.
///
/// On Linux the child asks for SIGKILL when its parent goes (`PR_SET_PDEATHSIG`). The kernel
/// means the parent *thread*, so the fork happens on one thread that lives as long as the
/// daemon: forked from a pool thread, QEMU would be killed when the pool retired the thread.
fn spawn(mut cmd: Command) -> std::io::Result<Child> {
    type Job = (Command, std::sync::mpsc::Sender<std::io::Result<Child>>);
    static SPAWNER: std::sync::OnceLock<Mutex<std::sync::mpsc::Sender<Job>>> = std::sync::OnceLock::new();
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
    result.recv().map_err(|_| std::io::Error::other("the VM spawner thread is gone"))?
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
        let finished = self.task.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_none_or(|t| t.is_finished());
        if finished || !self.vm.running() {
            return Err(Error::new(ErrorCode::DeviceGone, format!("the device left VM '{}'", self.vm.name)).unsafe_retry());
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
            let removed = sys_wait(Duration::from_secs(2), || self.vm.qmp("chardev-remove", json!({ "id": self.qemu_id })).ok());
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
    reader: BufReader<UnixStream>,
    writer: UnixStream,
}

impl Qmp {
    fn connect(path: &Path) -> std::io::Result<Qmp> {
        let stream = UnixStream::connect(path)?;
        stream.set_read_timeout(Some(QMP_TIMEOUT))?;
        let writer = stream.try_clone()?;
        let mut q = Qmp { reader: BufReader::new(stream), writer };
        let mut greeting = String::new();
        q.reader.read_line(&mut greeting)?;
        q.execute("qmp_capabilities", json!({})).map_err(|e| std::io::Error::other(e.message))?;
        Ok(q)
    }

    fn execute(&mut self, command: &str, arguments: Value) -> Result<Value> {
        let io = |e: std::io::Error| Error::internal(format!("QMP {command}: {e}"));
        let mut line = serde_json::to_vec(&json!({ "execute": command, "arguments": arguments })).expect("serializable");
        line.push(b'\n');
        self.writer.write_all(&line).map_err(io)?;
        loop {
            let mut reply = String::new();
            if self.reader.read_line(&mut reply).map_err(io)? == 0 {
                // `quit` closes the socket as its answer.
                return if command == "quit" { Ok(Value::Null) } else { Err(Error::internal(format!("QMP {command}: QEMU closed the connection"))) };
            }
            let v: Value = serde_json::from_str(&reply).map_err(|e| Error::internal(format!("QMP {command}: {e}")))?;
            if v.get("event").is_some() {
                continue;
            }
            if let Some(r) = v.get("return") {
                return Ok(r.clone());
            }
            if let Some(e) = v.get("error") {
                return Err(Error::internal(format!("QMP {command}: {}", e["desc"].as_str().unwrap_or("failed"))).with_details(e.clone()));
            }
        }
    }
}

/// The QEMU guest agent's protocol (qemu-ga, docs/interop/qemu-ga-ref): JSON commands over the
/// virtio-serial channel. A reconnecting client first sends `guest-sync-delimited`, whose
/// reply is preceded by a 0xFF byte, to discard anything a previous client left unread.
struct GuestAgent {
    stream: UnixStream,
    buf: Vec<u8>,
}

impl GuestAgent {
    fn connect(path: &Path, timeout: Duration) -> Result<GuestAgent> {
        let stream = UnixStream::connect(path).map_err(|e| Error::from_io("connecting to the guest agent channel", &e))?;
        stream.set_read_timeout(Some(Duration::from_millis(200))).map_err(|e| Error::from_io("guest agent", &e))?;
        let mut ga = GuestAgent { stream, buf: Vec::new() };
        // A fresh id per connection, so a reply meant for an earlier client is never taken
        // for ours.
        let id = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64 & 0x7FFF_FFFF_FFFF);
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
                return Err(Error::new(ErrorCode::Timeout, "the guest agent did not answer"));
            }
            ga.fill()?;
        }
    }

    fn send(&mut self, v: &Value) -> Result<()> {
        let mut line = serde_json::to_vec(v).expect("serializable");
        line.push(b'\n');
        self.stream.write_all(&line).map_err(|e| Error::from_io("writing to the guest agent", &e))
    }

    fn fill(&mut self) -> Result<()> {
        let mut chunk = [0u8; 65536];
        match self.stream.read(&mut chunk) {
            Ok(0) => Err(Error::internal("the guest agent channel closed")),
            Ok(n) => {
                self.buf.extend_from_slice(&chunk[..n]);
                Ok(())
            }
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => Ok(()),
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
                return serde_json::from_str(text.trim()).map(Some).map_err(|e| Error::internal(format!("guest agent reply: {e}")));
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
            Some(v) => Err(Error::internal(format!("guest agent {command}: {}", v["error"]["desc"].as_str().unwrap_or("failed")))
                .with_details(v["error"].clone())),
            None => Err(Error::new(ErrorCode::Timeout, format!("the guest agent did not answer {command}"))),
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
    fn seed_is_a_cidata_volume() {
        let path = std::env::temp_dir().join(format!("ah-seed-test-{}.img", std::process::id()));
        write_seed(&path, "vm1", &default_user_data("vm1")).unwrap();
        let mut f = std::fs::File::open(&path).unwrap();
        let fs = fatfs::FileSystem::new(&mut f, fatfs::FsOptions::new()).unwrap();
        assert_eq!(fs.volume_label().trim_end(), "CIDATA");
        let mut user_data = String::new();
        fs.root_dir().open_file("user-data").unwrap().read_to_string(&mut user_data).unwrap();
        assert!(user_data.starts_with("#cloud-config\n"));
        assert!(user_data.contains("qemu-guest-agent"));
        drop(fs);
        assert_eq!(image_format(&path).unwrap(), "raw");
        std::fs::remove_file(path).unwrap();
    }
}
