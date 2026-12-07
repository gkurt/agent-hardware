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
    /// IIO devices (`/dev/iio:device0`), as the HID sensor drivers make them.
    pub iio: Vec<PathBuf>,
    /// hiddev nodes (`/dev/usb/hiddev0`), for HID devices that are not input devices.
    pub hiddev: Vec<PathBuf>,
    /// DRM devices (`/dev/dri/card1`), from `.../drm/<name>` in sysfs.
    pub drm: Vec<PathBuf>,
    /// Framebuffer devices (`/dev/fb0`) a DRM driver emulates, from `.../graphics/<name>`.
    pub fb: Vec<PathBuf>,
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
        } else if numbered(name, "hiddev") {
            nodes.hiddev.push(PathBuf::from("/dev/usb").join(name));
        } else if numbered(name, "iio:device") {
            nodes.iio.push(PathBuf::from("/dev").join(name));
        } else if numbered(name, "card") && path.parent().and_then(|p| p.file_name()).is_some_and(|p| p == "drm") {
            // A DRM device is "card<N>" too, under "drm" where an ALSA card is under "sound".
            nodes.drm.push(PathBuf::from("/dev/dri").join(name));
        } else if numbered(name, "fb") && path.parent().and_then(|p| p.file_name()).is_some_and(|p| p == "graphics") {
            nodes.fb.push(PathBuf::from("/dev").join(name));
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
    for list in [&mut nodes.events, &mut nodes.hidraw, &mut nodes.pcm, &mut nodes.block, &mut nodes.tty, &mut nodes.iio, &mut nodes.hiddev, &mut nodes.drm, &mut nodes.fb] {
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
/// - read and write access to the tty nodes of agent-hardware's own serial ports (and GPS
///   receivers), which ModemManager is told to leave alone (it would otherwise probe them
///   with AT commands);
/// - read access to the hiddev nodes of agent-hardware's own HID devices, and for its battery
///   (product 1209:000e) the tag that makes UPower read it as a UPS;
/// - read and write access to the usbfs nodes of agent-hardware's own devices (serial `AH…`),
///   which are this user's already: a smart card reader has no kernel driver, and programs of
///   this user talk CCID to it through usbfs as pcscd does;
/// - where libccid (pcscd's CCID driver) is installed, its list of readers gains
///   agent-hardware's (1209:000f): libccid runs only readers its Info.plist names, so a
///   new reader, real or not, is added there (libccid's README, "unsupported readers"). A
///   libccid upgrade replaces the file; setup puts the reader back;
/// - read and write access to `/dev/kvm`, by an ACL entry beside the distribution's own `kvm`
///   group, so `vm start` runs guests with hardware virtualization. An ACL rather than
///   membership of `kvm` because group membership only applies to new logins.
///
/// and loads both modules now and at every boot. With `pcsc`, a polkit rule lets the group
/// use pcscd from any session (see [`PCSC_RULE`]); without it, setup removes that rule.
pub fn setup_script(user: Option<&str>, pcsc: bool) -> String {
    let add_user = match user {
        Some(u) if !u.is_empty() && u != "root" => format!("usermod -aG {GROUP} {u}\n"),
        _ => String::new(),
    };
    let pcsc = if pcsc {
        format!("mkdir -p /etc/polkit-1/rules.d\ncat > {PCSC_RULE_PATH} <<'EOF'\n{PCSC_RULE}EOF\n")
    } else {
        format!("rm -f {PCSC_RULE_PATH}\n")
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
SUBSYSTEM=="usbmisc", KERNEL=="hiddev*", ATTRS{{serial}}=="AH*", GROUP="{GROUP}", MODE="0660"
SUBSYSTEM=="usbmisc", KERNEL=="hiddev*", ATTRS{{serial}}=="AH*", ATTRS{{idVendor}}=="1209", ATTRS{{idProduct}}=="000e", ENV{{UPOWER_BATTERY_TYPE}}="ups", ENV{{UPOWER_VENDOR}}="agent-hardware"
SUBSYSTEM=="usb", ENV{{DEVTYPE}}=="usb_device", ATTR{{serial}}=="AH*", GROUP="{GROUP}", MODE="0660"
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
{CCID_READER_SCRIPT}{pcsc}"#
    )
}

const PCSC_RULE_PATH: &str = "/etc/polkit-1/rules.d/70-agent-hardware-pcsc.rules";

/// pcsc-lite asks polkit before serving a client, and its policy
/// (org.debian.pcsc-lite.policy) allows only active local sessions: a shell in WSL, over SSH
/// or in a container is turned away, root aside. This rule, written only with `setup --pcsc`,
/// allows the agent-hardware group both of pcscd's actions (the daemon, and a card) from any
/// session. polkit takes it at once; pcscd needs no restart.
const PCSC_RULE: &str = r#"// agent-hardware setup --pcsc: the agent-hardware group may use pcscd from any session,
// not only a local login. Applies to every reader. `agent-hardware setup` without --pcsc
// removes this file.
polkit.addRule(function(action, subject) {
    if ((action.id == "org.debian.pcsc-lite.access_pcsc" || action.id == "org.debian.pcsc-lite.access_card")
        && subject.isInGroup("agent-hardware")) {
        return polkit.Result.YES;
    }
});
"#;

/// The part of [`setup_script`] that lists agent-hardware's smart card reader with libccid:
/// as the first entry of each of the three parallel arrays (vendor, product, name), once.
/// Between markers, so a test can run it in a VM guest.
const CCID_READER_SCRIPT: &str = r#"# >>> libccid
plist=/usr/lib/pcsc/drivers/ifd-ccid.bundle/Contents/Info.plist
if [ -f "$plist" ] && ! grep -q 'agent-hardware Smart Card Reader' "$plist"; then
  sed -i -e '/<key>ifdVendorID<\/key>/,/<array>/s|<array>|<array>\n\t\t<string>0x1209</string>|' \
    -e '/<key>ifdProductID<\/key>/,/<array>/s|<array>|<array>\n\t\t<string>0x000F</string>|' \
    -e '/<key>ifdFriendlyName<\/key>/,/<array>/s|<array>|<array>\n\t\t<string>agent-hardware Smart Card Reader</string>|' "$plist"
  systemctl try-restart pcscd.service 2>/dev/null || true
fi
# <<< libccid
"#;
