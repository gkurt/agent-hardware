use serde_json::{json, Value};
use std::ffi::CString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The group that may create devices. Membership is granted by [`setup_script`].
pub const GROUP: &str = "agent-hardware";

pub const FIX: &str = "sudo agent-hardware setup";

/// What the OS is, for `status`.
pub fn platform() -> Value {
    let read = |p: &str| std::fs::read_to_string(p).map(|s| s.trim().to_string()).ok();
    let release = read("/proc/sys/kernel/osrelease");
    let wsl = release.as_deref().is_some_and(|r| r.to_ascii_lowercase().contains("microsoft"));
    let distro = read("/etc/os-release").and_then(|s| {
        s.lines().find_map(|l| l.strip_prefix("PRETTY_NAME=").map(|v| v.trim_matches('"').to_string()))
    });
    json!({ "os": "linux", "kernel": release, "distro": distro, "wsl": wsl })
}

/// Whether the running kernel has a driver module, loaded, built in or loadable on demand.
/// `name` as modprobe spells it (`hid-multitouch`).
pub fn has_module(name: &str) -> bool {
    if Path::new("/sys/module").join(name.replace('-', "_")).exists() {
        return true;
    }
    let Ok(release) = std::fs::read_to_string("/proc/sys/kernel/osrelease") else { return false };
    let dir = Path::new("/lib/modules").join(release.trim());
    let file = format!("/{name}.ko");
    ["modules.dep", "modules.builtin"].iter().any(|list| {
        std::fs::read_to_string(dir.join(list)).is_ok_and(|s| s.lines().any(|l| l.split(':').next().is_some_and(|m| m.contains(&file))))
    })
}

/// `access(2)` for writing, as the calling user.
pub fn writable(path: &Path) -> bool {
    let Ok(c) = CString::new(path.as_os_str().as_encoded_bytes()) else { return false };
    // SAFETY: `c` is a valid NUL-terminated path for the duration of the call.
    unsafe { libc::access(c.as_ptr(), libc::W_OK) == 0 }
}

/// Poll `probe` until it yields or `limit` passes. Drivers bind asynchronously after a device
/// appears, so nodes like `/dev/input/eventN` show up a little later than the device itself.
pub fn wait_for<T>(limit: Duration, mut probe: impl FnMut() -> Option<T>) -> Option<T> {
    let start = Instant::now();
    loop {
        if let Some(v) = probe() {
            return Some(v);
        }
        if start.elapsed() >= limit {
            return None;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// The `/dev` nodes drivers created for one device.
#[derive(Debug, Default)]
pub struct Nodes {
    pub events: Vec<PathBuf>,
    pub hidraw: Vec<PathBuf>,
    /// V4L2 nodes, the capture node first (uvcvideo adds a metadata node after it).
    pub video: Vec<PathBuf>,
    /// ALSA sound cards: number and id (`hw:CARD=<id>`).
    pub cards: Vec<(u32, String)>,
    /// ALSA PCM nodes, `/dev/snd/pcmC<card>D<device><c or p>`.
    pub pcm: Vec<PathBuf>,
    /// Whole-disk block devices (`/dev/sdX`), from `.../block/<name>` in sysfs.
    pub block: Vec<PathBuf>,
    /// TTY nodes (`/dev/ttyACM0`), from `.../tty/<name>` in sysfs.
    pub tty: Vec<PathBuf>,
}

/// `name` is `prefix` followed by a number.
fn numbered(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix).is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
}

/// Find the input, hidraw, V4L2, ALSA, block and tty nodes under a sysfs device directory.
pub fn device_nodes(sysfs: &Path) -> Nodes {
    let mut nodes = Nodes::default();
    let mut video: Vec<(u32, PathBuf)> = Vec::new();
    walk(sysfs, 0, &mut |name, path| {
        if numbered(name, "event") {
            nodes.events.push(PathBuf::from("/dev/input").join(name));
        } else if numbered(name, "hidraw") {
            nodes.hidraw.push(PathBuf::from("/dev").join(name));
        } else if numbered(name, "card") {
            let id = std::fs::read_to_string(path.join("id")).map(|s| s.trim().to_string()).unwrap_or_default();
            nodes.cards.push((name[4..].parse().unwrap_or(0), id));
        } else if name.starts_with("pcmC") && (name.ends_with('c') || name.ends_with('p')) {
            nodes.pcm.push(PathBuf::from("/dev/snd").join(name));
        } else if path.parent().and_then(|p| p.file_name()).is_some_and(|p| p == "block") {
            nodes.block.push(PathBuf::from("/dev").join(name));
        } else if path.parent().and_then(|p| p.file_name()).is_some_and(|p| p == "tty") {
            nodes.tty.push(PathBuf::from("/dev").join(name));
        } else if numbered(name, "video") {
            let index = std::fs::read_to_string(path.join("index")).ok().and_then(|s| s.trim().parse().ok());
            video.push((index.unwrap_or(u32::MAX), PathBuf::from("/dev").join(name)));
        }
    });
    nodes.cards.sort();
    nodes.cards.dedup();
    for list in [&mut nodes.events, &mut nodes.hidraw, &mut nodes.pcm, &mut nodes.block, &mut nodes.tty] {
        list.sort();
        list.dedup();
    }
    video.sort();
    video.dedup();
    nodes.video = video.into_iter().map(|(_, p)| p).collect();
    nodes
}

fn walk(dir: &Path, depth: usize, visit: &mut dyn FnMut(&str, &Path)) {
    if depth > 6 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        // Real directories only: sysfs is full of symlinks back up the tree.
        if !ft.is_dir() || ft.is_symlink() {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        visit(&name, &entry.path());
        walk(&entry.path(), depth + 1, visit);
    }
}

/// The root script behind `sudo agent-hardware setup`. Idempotent. It grants the `agent-hardware`
/// group, and nobody else:
///
/// - write access to `/dev/uinput`;
/// - write access to vhci-hcd's `attach` and `detach` files (attaching a device needs no
///   capability beyond that: the kernel takes a socket the caller already owns);
/// - read access to the event and hidraw nodes of agent-hardware's own devices (USB serial
///   `AH…`, or a uinput name starting "agent-hardware"), so tests and agents can confirm what
///   the kernel received. Those nodes carry nothing but what agent-hardware itself sent;
/// - read and write access to the block devices of agent-hardware's own USB sticks (serial
///   `AH…`): their disks are image files this user already owns;
/// - read and write access to the tty nodes of agent-hardware's own serial ports, which
///   ModemManager is told to leave alone (it would otherwise probe them with AT commands);
/// - read and write access to `/dev/kvm`, by an ACL entry beside the distribution's own `kvm`
///   group, so `vm start` runs guests with hardware virtualization. An ACL rather than
///   membership of `kvm` because group membership only applies to new logins.
///
/// and loads both modules now and at every boot.
pub fn setup_script(user: Option<&str>) -> String {
    let add_user = match user {
        Some(u) if !u.is_empty() && u != "root" => format!("usermod -aG {GROUP} {u}\n"),
        _ => String::new(),
    };
    format!(
        r#"set -eu
groupadd -f -r {GROUP}
{add_user}cat > /etc/modules-load.d/agent-hardware.conf <<'EOF'
uinput
vhci-hcd
EOF
cat > /etc/udev/rules.d/70-agent-hardware.rules <<'EOF'
# agent-hardware: let the {GROUP} group create virtual devices.
KERNEL=="uinput", SUBSYSTEM=="misc", GROUP="{GROUP}", MODE="0660", OPTIONS+="static_node=uinput"
ACTION=="add", SUBSYSTEM=="platform", KERNEL=="vhci_hcd.*", RUN+="/bin/sh -c 'chgrp {GROUP} /sys%p/attach /sys%p/detach && chmod 0220 /sys%p/attach /sys%p/detach'"
SUBSYSTEM=="input", KERNEL=="event*", ATTRS{{serial}}=="AH*", GROUP="{GROUP}", MODE="0660"
SUBSYSTEM=="input", KERNEL=="event*", ATTRS{{name}}=="agent-hardware*", GROUP="{GROUP}", MODE="0660"
SUBSYSTEM=="hidraw", ATTRS{{serial}}=="AH*", GROUP="{GROUP}", MODE="0660"
SUBSYSTEM=="block", ATTRS{{serial}}=="AH*", GROUP="{GROUP}", MODE="0660"
SUBSYSTEM=="tty", ATTRS{{serial}}=="AH*", GROUP="{GROUP}", MODE="0660", ENV{{ID_MM_DEVICE_IGNORE}}="1"
KERNEL=="kvm", SUBSYSTEM=="misc", RUN+="/bin/sh -c 'command -v setfacl >/dev/null && setfacl -m g:{GROUP}:rw /dev/kvm || true'"
EOF
modprobe uinput
modprobe vhci-hcd
udevadm control --reload
udevadm trigger --action=add --subsystem-match=misc --sysname-match=uinput
udevadm trigger --action=add --subsystem-match=misc --sysname-match=kvm
udevadm trigger --action=add --subsystem-match=platform --sysname-match='vhci_hcd.*'
udevadm settle
"#
    )
}
