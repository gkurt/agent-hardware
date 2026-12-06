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

/// `/dev` nodes of the input and hidraw interfaces under a sysfs device directory.
pub fn device_nodes(sysfs: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut events = Vec::new();
    let mut hidraw = Vec::new();
    walk(sysfs, 0, &mut |name, _| {
        if name.starts_with("event") && name[5..].chars().all(|c| c.is_ascii_digit()) && name.len() > 5 {
            events.push(PathBuf::from("/dev/input").join(name));
        } else if name.starts_with("hidraw") && name.len() > 6 && name[6..].chars().all(|c| c.is_ascii_digit()) {
            hidraw.push(PathBuf::from("/dev").join(name));
        }
    });
    events.sort();
    events.dedup();
    hidraw.sort();
    hidraw.dedup();
    (events, hidraw)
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
///   the kernel received. Those nodes carry nothing but what agent-hardware itself sent.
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
EOF
modprobe uinput
modprobe vhci-hcd
udevadm control --reload
udevadm trigger --action=add --subsystem-match=misc --sysname-match=uinput
udevadm trigger --action=add --subsystem-match=platform --sysname-match='vhci_hcd.*'
udevadm settle
"#
    )
}
