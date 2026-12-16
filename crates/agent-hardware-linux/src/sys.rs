use serde_json::{json, Value};
use std::ffi::CString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The group that may create devices. Membership is granted by [`setup_script`].
pub const GROUP: &str = "agent-hardware";

pub const FIX: &str = "sudo agent-hardware setup";

/// The fix when the kernel lacks a module and cannot load one: setup could only fail, so the
/// way left is a guest whose own kernel has the drivers. `vm start` falls back to emulation
/// (TCG) where there is no /dev/kvm.
pub const NO_MODULES_FIX: &str = "this kernel cannot be given the module: plug the device into a QEMU guest instead \
     (`agent-hardware vm start <image>`, then `agent-hardware plug <kind> --vm <name>`), or use a machine whose kernel has it";

/// Set to 1, module loading is off until the next boot: the sysctl cannot be set back to 0
/// (Documentation/admin-guide/sysctl/kernel.rst, modules_disabled). Vercel's sandboxes boot so.
const MODULES_DISABLED: &str = "/proc/sys/kernel/modules_disabled";

/// Where modprobe looks for the running kernel's modules, `/lib/modules/<release>`.
fn modules_dir() -> Option<PathBuf> {
    let release = std::fs::read_to_string("/proc/sys/kernel/osrelease").ok()?;
    Some(Path::new("/lib/modules").join(release.trim()))
}

/// Whether the running kernel can load modules. A kernel built without `CONFIG_MODULES`, such
/// as a Firecracker microVM's, has no `/proc/modules` (kernel/module/procfs.c). One built with
/// it may still have loading switched off for good, with `modules_disabled`. And with no
/// `/lib/modules/<release>`, modprobe has nothing to load: gVisor shows an empty
/// `/proc/modules` and has none, and a container rarely has its host's. Each way, only the
/// drivers already there are.
pub fn loads_modules() -> bool {
    Path::new("/proc/modules").exists()
        && std::fs::read_to_string(MODULES_DISABLED).map_or(true, |s| s.trim() != "1")
        && modules_dir().is_some_and(|d| d.is_dir())
}

/// Why a backend is unavailable when the device `module` makes is missing, and its fix:
/// setup when the kernel can load the module, a guest when it cannot.
pub fn module_missing(module: &str) -> (String, &'static str) {
    if loads_modules() {
        (format!("the {module} kernel module is not loaded"), FIX)
    } else {
        (
            format!("this kernel has no {module} built in and cannot load modules"),
            NO_MODULES_FIX,
        )
    }
}

/// `/dev/uinput`, which the uinput module makes.
pub const UINPUT: &str = "/dev/uinput";
/// The USB/IP virtual host controller, which the vhci-hcd module makes.
pub const VHCI: &str = "/sys/devices/platform/vhci_hcd.0";

/// The modules setup loads that this kernel lacks and cannot load, so that setup can say so
/// before changing anything. Empty wherever modules can be loaded: there, modprobe decides.
pub fn modules_out_of_reach() -> Vec<&'static str> {
    if loads_modules() {
        return Vec::new();
    }
    [("uinput", UINPUT), ("vhci-hcd", VHCI)]
        .into_iter()
        .filter(|(_, path)| !Path::new(path).exists())
        .map(|(m, _)| m)
        .collect()
}

/// What the OS is, for `status`.
pub fn platform() -> Value {
    let read = |p: &str| {
        std::fs::read_to_string(p)
            .map(|s| s.trim().to_string())
            .ok()
    };
    let release = read("/proc/sys/kernel/osrelease");
    let wsl = release
        .as_deref()
        .is_some_and(|r| r.to_ascii_lowercase().contains("microsoft"));
    let distro = read("/etc/os-release").and_then(|s| {
        s.lines().find_map(|l| {
            l.strip_prefix("PRETTY_NAME=")
                .map(|v| v.trim_matches('"').to_string())
        })
    });
    json!({ "os": "linux", "kernel": release, "distro": distro, "wsl": wsl })
}

/// What UPower does on battery when it runs out, from `/etc/UPower/UPower.conf`: its
/// critical action at `PercentageAction`, or at `TimeAction` seconds left when
/// `UsePercentageForPolicy` is false, with UPower's defaults for what the file leaves out.
/// None without UPower, which is what acts on a battery on Linux (setup tags agent-hardware's
/// battery as a UPS for it).
pub fn critical_battery() -> Option<agent_hardware_core::CriticalPolicy> {
    const CONF: &str = "/etc/UPower/UPower.conf";
    if !Path::new(CONF).exists() {
        return None;
    }
    let text = std::fs::read_to_string(CONF).unwrap_or_default();
    Some(upower_policy(&text))
}

/// The IPv4 subnets this computer routes, from `/proc/net/route`: a network adapter's subnet
/// is chosen clear of them. Its Destination and Mask columns are hex in the kernel's byte
/// order, little-endian on every architecture we build for.
pub fn ipv4_routes() -> Vec<agent_hardware_core::Subnet> {
    parse_routes(&std::fs::read_to_string("/proc/net/route").unwrap_or_default())
}

fn parse_routes(table: &str) -> Vec<agent_hardware_core::Subnet> {
    let hex = |s: &str| {
        u32::from_str_radix(s, 16)
            .ok()
            .map(|n| std::net::Ipv4Addr::from(n.swap_bytes()))
    };
    table
        .lines()
        .skip(1)
        .filter_map(|line| {
            let cols: Vec<&str> = line.split_whitespace().collect();
            let (destination, mask) = (hex(cols.get(1)?)?, hex(cols.get(7)?)?);
            Some(agent_hardware_core::Subnet::new(
                destination,
                u32::from(mask).count_ones() as u8,
            ))
        })
        .collect()
}

/// The interface the default route goes through, IPv4's, or IPv6's if there is none: where
/// `--internet nat` pins its sockets, so they do not route into the adapter.
pub fn default_interface() -> Option<String> {
    let read = |path: &str| std::fs::read_to_string(path).unwrap_or_default();
    parse_default_interface(&read("/proc/net/route"), &read("/proc/net/ipv6_route"))
}

/// The lowest-metric default in the IPv4 table (destination and mask zero), or else the IPv6
/// table's ::/0 that is not the kernel's own unreachable one on `lo`. The IPv6 table's columns
/// are destination, prefix length, source, its length, next hop, metric, use, refcount, flags
/// and interface.
fn parse_default_interface(v4: &str, v6: &str) -> Option<String> {
    let from_v4 = v4
        .lines()
        .skip(1)
        .filter_map(|line| {
            let cols: Vec<&str> = line.split_whitespace().collect();
            let default = *cols.get(1)? == "00000000" && *cols.get(7)? == "00000000";
            default.then(|| Some((cols.get(6)?.parse::<u32>().ok()?, cols[0].to_string())))?
        })
        .min()
        .map(|(_, name)| name);
    from_v4.or_else(|| {
        v6.lines().find_map(|line| {
            let cols: Vec<&str> = line.split_whitespace().collect();
            let default =
                *cols.first()? == "00000000000000000000000000000000" && *cols.get(1)? == "00";
            (default && *cols.get(9)? != "lo").then(|| cols[9].to_string())
        })
    })
}

fn upower_policy(conf: &str) -> agent_hardware_core::CriticalPolicy {
    let value = |key: &str| {
        conf.lines()
            .map(str::trim)
            .filter(|l| !l.starts_with('#'))
            .find_map(|l| {
                let (k, v) = l.split_once('=')?;
                (k.trim() == key).then(|| v.trim().to_string())
            })
    };
    // UPower's defaults (etc/UPower.conf in its source).
    let by_percent = value("UsePercentageForPolicy").as_deref() != Some("false");
    let level = value("PercentageAction")
        .and_then(|v| v.parse::<f32>().ok())
        .unwrap_or(2.0);
    let seconds = value("TimeAction")
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(120);
    agent_hardware_core::CriticalPolicy {
        level: level.clamp(0.0, 100.0) as u8,
        minutes: (!by_percent).then_some(seconds / 60),
        action: value("CriticalPowerAction").unwrap_or_else(|| "HybridSleep".into()),
        source: "UPower's PercentageAction / TimeAction and CriticalPowerAction in /etc/UPower/UPower.conf".into(),
    }
}

#[cfg(test)]
mod route_tests {
    // A default route through eth0 and WSL's 172.24.0.0/20: the default is kept with prefix 0,
    // and the /20 with its own.
    #[test]
    fn reads_the_route_table() {
        let table =
            "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n\
                     eth0\t00000000\t011018AC\t0003\t0\t0\t0\t00000000\t0\t0\t0\n\
                     eth0\t000018AC\t00000000\t0001\t0\t0\t0\t00F0FFFF\t0\t0\t0\n";
        let routes: Vec<String> = super::parse_routes(table)
            .iter()
            .map(|r| r.to_string())
            .collect();
        assert_eq!(routes, ["0.0.0.0/0", "172.24.0.0/20"]);
    }

    #[test]
    fn finds_the_default_interface() {
        let v4 =
            "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n\
                  wlan0\t00000000\t0101A8C0\t0003\t0\t0\t600\t00000000\t0\t0\t0\n\
                  eth0\t00000000\t011018AC\t0003\t0\t0\t100\t00000000\t0\t0\t0\n";
        assert_eq!(
            super::parse_default_interface(v4, "").as_deref(),
            Some("eth0")
        );
        let v6 = "00000000000000000000000000000000 00 00000000000000000000000000000000 00 00000000000000000000000000000000 ffffffff 00000001 00000000 00200200       lo\n\
                  00000000000000000000000000000000 00 00000000000000000000000000000000 00 fe800000000000000000000000000001 00000400 00000001 00000000 00000003     eth1\n";
        assert_eq!(
            super::parse_default_interface("Iface\n", v6).as_deref(),
            Some("eth1")
        );
    }
}

#[cfg(test)]
mod upower_tests {
    #[test]
    fn reads_upower_policy_with_its_defaults() {
        let p =
            super::upower_policy("[UPower]\n# PercentageAction=9\nCriticalPowerAction=PowerOff\n");
        assert_eq!(
            (p.level, p.minutes, p.action.as_str()),
            (2, None, "PowerOff")
        );
        let p = super::upower_policy(
            "[UPower]\nUsePercentageForPolicy=false\nTimeAction=300\nPercentageAction=4\n",
        );
        assert_eq!(
            (p.level, p.minutes, p.action.as_str()),
            (4, Some(5), "HybridSleep")
        );
    }
}

/// Whether the running kernel has a driver module, loaded, built in or loadable on demand.
/// `name` as modprobe spells it (`hid-multitouch`).
pub fn has_module(name: &str) -> bool {
    if Path::new("/sys/module")
        .join(name.replace('-', "_"))
        .exists()
    {
        return true;
    }
    let Some(dir) = modules_dir() else {
        return false;
    };
    let file = format!("/{name}.ko");
    ["modules.dep", "modules.builtin"].iter().any(|list| {
        std::fs::read_to_string(dir.join(list)).is_ok_and(|s| {
            s.lines()
                .any(|l| l.split(':').next().is_some_and(|m| m.contains(&file)))
        })
    })
}

/// `access(2)` for writing, as the calling user.
pub fn writable(path: &Path) -> bool {
    let Ok(c) = CString::new(path.as_os_str().as_encoded_bytes()) else {
        return false;
    };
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
#[derive(Debug, Default, Clone)]
pub struct Nodes {
    pub events: Vec<PathBuf>,
    pub hidraw: Vec<PathBuf>,
    /// V4L2 nodes, the capture node first (uvcvideo adds a metadata node after it).
    pub video: Vec<PathBuf>,
    /// ALSA sound cards: number and id (`hw:CARD=<id>`).
    pub cards: Vec<(u32, String)>,
    /// ALSA PCM nodes, `/dev/snd/pcmC<card>D<device><c or p>`.
    pub pcm: Vec<PathBuf>,
    /// ALSA rawmidi nodes, `/dev/snd/midiC<card>D<device>`.
    pub midi: Vec<PathBuf>,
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
    /// Printer nodes (`/dev/usb/lp0`), as usblp makes them for a printer's raw interface.
    pub lp: Vec<PathBuf>,
    /// Network interfaces (`enx024148...`), from `.../net/<name>` in sysfs. They have no
    /// `/dev` node: apps reach them by name.
    pub net: Vec<String>,
    /// Bluetooth controllers (`hci0`), from `.../bluetooth/<name>` in sysfs. No `/dev` node
    /// either: BlueZ and apps reach them by index.
    pub bluetooth: Vec<String>,
}

/// `name` is `prefix` followed by a number.
fn numbered(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix)
        .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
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
        } else if numbered(name, "lp")
            && path
                .parent()
                .and_then(|p| p.file_name())
                .is_some_and(|p| p == "usbmisc")
        {
            nodes.lp.push(PathBuf::from("/dev/usb").join(name));
        } else if numbered(name, "iio:device") {
            nodes.iio.push(PathBuf::from("/dev").join(name));
        } else if numbered(name, "card")
            && path
                .parent()
                .and_then(|p| p.file_name())
                .is_some_and(|p| p == "drm")
        {
            // A DRM device is "card<N>" too, under "drm" where an ALSA card is under "sound".
            nodes.drm.push(PathBuf::from("/dev/dri").join(name));
        } else if numbered(name, "fb")
            && path
                .parent()
                .and_then(|p| p.file_name())
                .is_some_and(|p| p == "graphics")
        {
            nodes.fb.push(PathBuf::from("/dev").join(name));
        } else if numbered(name, "card") {
            let id = std::fs::read_to_string(path.join("id"))
                .map(|s| s.trim().to_string())
                .unwrap_or_default();
            nodes.cards.push((name[4..].parse().unwrap_or(0), id));
        } else if name.starts_with("pcmC") && (name.ends_with('c') || name.ends_with('p')) {
            nodes.pcm.push(PathBuf::from("/dev/snd").join(name));
        } else if name.starts_with("midiC")
            && name[5..]
                .split_once('D')
                .is_some_and(|(c, d)| numbered(c, "") && numbered(d, ""))
        {
            nodes.midi.push(PathBuf::from("/dev/snd").join(name));
        } else if path
            .parent()
            .and_then(|p| p.file_name())
            .is_some_and(|p| p == "block")
        {
            nodes.block.push(PathBuf::from("/dev").join(name));
        } else if path
            .parent()
            .and_then(|p| p.file_name())
            .is_some_and(|p| p == "net")
        {
            nodes.net.push(name.to_string());
        } else if numbered(name, "hci")
            && path
                .parent()
                .and_then(|p| p.file_name())
                .is_some_and(|p| p == "bluetooth")
        {
            nodes.bluetooth.push(name.to_string());
        } else if path
            .parent()
            .and_then(|p| p.file_name())
            .is_some_and(|p| p == "tty")
        {
            nodes.tty.push(PathBuf::from("/dev").join(name));
        } else if numbered(name, "video") {
            let index = std::fs::read_to_string(path.join("index"))
                .ok()
                .and_then(|s| s.trim().parse().ok());
            video.push((index.unwrap_or(u32::MAX), PathBuf::from("/dev").join(name)));
        }
    });
    nodes.cards.sort();
    nodes.cards.dedup();
    for list in [
        &mut nodes.events,
        &mut nodes.hidraw,
        &mut nodes.pcm,
        &mut nodes.midi,
        &mut nodes.block,
        &mut nodes.tty,
        &mut nodes.iio,
        &mut nodes.hiddev,
        &mut nodes.drm,
        &mut nodes.fb,
        &mut nodes.lp,
    ] {
        list.sort();
        list.dedup();
    }
    for list in [&mut nodes.net, &mut nodes.bluetooth] {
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
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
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
/// - read and write access to the usblp nodes of agent-hardware's own printers, so a job
///   written there can be checked as it arrives;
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
/// and loads both modules now and at every boot, unless the kernel has them built in or cannot
/// load modules (see [`modules_out_of_reach`], which setup checks first). With `pcsc`, a polkit rule lets the group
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
SUBSYSTEM=="usbmisc", KERNEL=="lp*", ATTRS{{serial}}=="AH*", GROUP="{GROUP}", MODE="0660"
SUBSYSTEM=="usbmisc", KERNEL=="hiddev*", ATTRS{{serial}}=="AH*", ATTRS{{idVendor}}=="1209", ATTRS{{idProduct}}=="000e", ENV{{UPOWER_BATTERY_TYPE}}="ups", ENV{{UPOWER_VENDOR}}="agent-hardware"
SUBSYSTEM=="usb", ENV{{DEVTYPE}}=="usb_device", ATTR{{serial}}=="AH*", GROUP="{GROUP}", MODE="0660"
SUBSYSTEM=="block", ATTRS{{serial}}=="AH*", GROUP="{GROUP}", MODE="0660"
SUBSYSTEM=="tty", ATTRS{{serial}}=="AH*", GROUP="{GROUP}", MODE="0660", ENV{{ID_MM_DEVICE_IGNORE}}="1"
KERNEL=="kvm", SUBSYSTEM=="misc", RUN+="/bin/sh -c 'command -v setfacl >/dev/null && setfacl -m g:{GROUP}:rw /dev/kvm || true'"
EOF
# Nothing to load where a module is built in, or where the kernel cannot load modules.
[ -e {UINPUT} ] || [ ! -e /proc/modules ] || grep -qsx 1 {MODULES_DISABLED} || [ ! -d /lib/modules/"$(uname -r)" ] || modprobe uinput
[ -e {VHCI} ] || [ ! -e /proc/modules ] || grep -qsx 1 {MODULES_DISABLED} || [ ! -d /lib/modules/"$(uname -r)" ] || modprobe vhci-hcd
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

const UDEV_RULES_PATH: &str = "/etc/udev/rules.d/70-agent-hardware.rules";
const MODULES_LOAD_PATH: &str = "/etc/modules-load.d/agent-hardware.conf";
const CCID_PLIST: &str = "/usr/lib/pcsc/drivers/ifd-ccid.bundle/Contents/Info.plist";

/// [`CCID_READER_SCRIPT`] backwards: drop the entry it put first in each of libccid's three
/// parallel arrays, and only when the name array's first entry is still ours, so the arrays
/// stay parallel. A libccid update rewrites the file, taking the entry with it, and then
/// there is nothing to do.
const CCID_UNLIST_SCRIPT: &str = r#"# >>> libccid
plist=/usr/lib/pcsc/drivers/ifd-ccid.bundle/Contents/Info.plist
if [ -f "$plist" ] && sed -n '/<key>ifdFriendlyName<\/key>/,/<array>/{/<array>/{n;p;}}' "$plist" | grep -q '<string>agent-hardware Smart Card Reader</string>'; then
  sed -i -e '/<key>ifdVendorID<\/key>/,/<array>/{/<array>/{n;/<string>0x1209<\/string>/d;}}' \
    -e '/<key>ifdProductID<\/key>/,/<array>/{/<array>/{n;/<string>0x000F<\/string>/d;}}' \
    -e '/<key>ifdFriendlyName<\/key>/,/<array>/{/<array>/{n;/<string>agent-hardware Smart Card Reader<\/string>/d;}}' "$plist"
  systemctl try-restart pcscd.service 2>/dev/null || true
fi
# <<< libccid
"#;

/// What [`teardown_script`] would remove on this machine now, in words; empty when setup left
/// nothing here.
pub fn teardown_found() -> Vec<String> {
    let mut found = Vec::new();
    for path in [UDEV_RULES_PATH, MODULES_LOAD_PATH, PCSC_RULE_PATH] {
        if Path::new(path).exists() {
            found.push(format!("the file {path}"));
        }
    }
    let group = std::process::Command::new("getent")
        .args(["group", GROUP])
        .output();
    if let Some(out) = group.ok().filter(|o| o.status.success()) {
        let members = String::from_utf8_lossy(&out.stdout)
            .trim()
            .rsplit(':')
            .next()
            .unwrap_or("")
            .to_string();
        found.push(if members.is_empty() {
            format!("the {GROUP} group")
        } else {
            format!("the {GROUP} group (members: {members})")
        });
    }
    if std::fs::read_to_string(CCID_PLIST)
        .is_ok_and(|s| s.contains("agent-hardware Smart Card Reader"))
    {
        found.push(format!(
            "agent-hardware's reader in libccid's list ({CCID_PLIST})"
        ));
    }
    found
}

/// The script that undoes [`setup_script`]: the udev rules, the modules list, the polkit rule,
/// the group (with the ACL setup gave it on /dev/kvm) and the libccid entry. The device nodes
/// go back to their default owners. The modules stay loaded until the next boot, since
/// something else may be using them; setup's own `modprobe` is the only thing not undone.
pub fn teardown_script() -> String {
    format!(
        r#"set -eu
rm -f {UDEV_RULES_PATH} {MODULES_LOAD_PATH} {PCSC_RULE_PATH}
udevadm control --reload 2>/dev/null || true
udevadm trigger --action=add --subsystem-match=misc --sysname-match=uinput 2>/dev/null || true
# vhci-hcd's attach and detach are root's, write-only (drivers/usb/usbip/vhci_sysfs.c).
for f in /sys/devices/platform/vhci_hcd.*/attach /sys/devices/platform/vhci_hcd.*/detach; do
  if [ -e "$f" ]; then chgrp root "$f"; chmod 0200 "$f"; fi
done
if getent group {GROUP} >/dev/null; then
  if [ -e /dev/kvm ] && command -v setfacl >/dev/null; then setfacl -x g:{GROUP} /dev/kvm 2>/dev/null || true; fi
  groupdel {GROUP}
fi
{CCID_UNLIST_SCRIPT}"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The libccid part of a script, run on a copy of a plist instead of the real one.
    fn run_on(script: &str, plist: &Path) {
        let part =
            &script[script.find("# >>> libccid").unwrap()..script.find("# <<< libccid").unwrap()];
        let part = part
            .replace(CCID_PLIST, &plist.display().to_string())
            .replace("systemctl", "true");
        let status = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!("set -eu\n{part}"))
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[test]
    fn teardown_unlists_exactly_what_setup_listed() {
        // The shape of libccid's Info.plist: three parallel arrays, and another reader with
        // pid.codes' vendor id, which must stay.
        let original = "<dict>\n\t<key>ifdVendorID</key>\n\t<array>\n\t\t<string>0x1209</string>\n\t\t<string>0x072F</string>\n\t</array>\n\
                        \t<key>ifdProductID</key>\n\t<array>\n\t\t<string>0x0001</string>\n\t\t<string>0x90CC</string>\n\t</array>\n\
                        \t<key>ifdFriendlyName</key>\n\t<array>\n\t\t<string>Some Reader</string>\n\t\t<string>ACR38U</string>\n\t</array>\n</dict>\n";
        let dir = std::env::temp_dir().join(format!("agent-hardware-ccid-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let plist = dir.join("Info.plist");
        std::fs::write(&plist, original).unwrap();

        run_on(&setup_script(None, false), &plist);
        let listed = std::fs::read_to_string(&plist).unwrap();
        assert!(listed.contains("<array>\n\t\t<string>agent-hardware Smart Card Reader</string>\n\t\t<string>Some Reader</string>"), "{listed}");
        run_on(&setup_script(None, false), &plist);
        assert_eq!(
            std::fs::read_to_string(&plist).unwrap(),
            listed,
            "setup lists it once"
        );

        run_on(&teardown_script(), &plist);
        assert_eq!(std::fs::read_to_string(&plist).unwrap(), original);
        run_on(&teardown_script(), &plist);
        assert_eq!(
            std::fs::read_to_string(&plist).unwrap(),
            original,
            "a second teardown changes nothing"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn setup_runs_no_modprobe_on_a_kernel_that_cannot_load_modules() {
        // The script's module lines, with a modprobe that always fails and neither module's
        // device present; /proc/modules missing is a kernel without CONFIG_MODULES,
        // modules_disabled at 1 is one that has switched loading off, and no /lib/modules is
        // one with nothing to load (gVisor's, a container's).
        let script = setup_script(None, false);
        let lines: Vec<&str> = script.lines().filter(|l| l.contains("modprobe")).collect();
        assert_eq!(lines.len(), 2, "{script}");
        let missing = "/nonexistent/agent-hardware";
        let disabled = std::env::temp_dir().join(format!(
            "agent-hardware-modules-disabled-{}",
            std::process::id()
        ));
        std::fs::write(&disabled, "1\n").unwrap();
        let part = lines
            .join("\n")
            .replace(UINPUT, missing)
            .replace(VHCI, missing);
        let run_in = |proc_modules: &str, modules_disabled: &str, lib_modules: &str| {
            let part = part
                .replace("/proc/modules", proc_modules)
                .replace(MODULES_DISABLED, modules_disabled)
                .replace("/lib/modules/\"$(uname -r)\"", lib_modules);
            let part = format!("set -eu\nmodprobe() {{ return 1; }}\n{part}");
            std::process::Command::new("sh")
                .arg("-c")
                .arg(part)
                .status()
                .unwrap()
                .success()
        };
        let run = |proc_modules: &str, modules_disabled: &str| {
            run_in(proc_modules, modules_disabled, "/")
        };
        assert!(
            run(missing, missing),
            "no /proc/modules: nothing to modprobe"
        );
        assert!(
            run("/", disabled.to_str().unwrap()),
            "modules_disabled at 1: nothing to modprobe"
        );
        assert!(
            run_in("/", missing, missing),
            "no /lib/modules/<release>: nothing to modprobe"
        );
        assert!(
            !run("/", missing),
            "with /proc/modules, a missing module is still modprobed (and its failure stops setup)"
        );
        let _ = std::fs::remove_file(&disabled);
    }

    #[test]
    fn teardown_removes_every_file_setup_writes() {
        let setup = setup_script(Some("someone"), true);
        let teardown = teardown_script();
        for path in [UDEV_RULES_PATH, MODULES_LOAD_PATH, PCSC_RULE_PATH] {
            assert!(setup.contains(path) && teardown.contains(path), "{path}");
        }
        assert!(
            setup.contains(&format!("groupadd -f -r {GROUP}"))
                && teardown.contains(&format!("groupdel {GROUP}"))
        );
    }
}

/// The system's keyboard layout as XKB names it, (layout, variant): the first of
/// `/etc/default/keyboard` (Debian, Ubuntu) or the X11 config `localectl set-x11-keymap`
/// writes. A desktop's own per-user setting (GNOME's input sources) can differ and is not
/// read; with several layouts, the first is the one a session starts with.
pub fn keyboard_layout() -> Option<(String, String)> {
    if let Ok(text) = std::fs::read_to_string("/etc/default/keyboard") {
        let value = |name: &str| {
            text.lines()
                .find_map(|l| l.trim().strip_prefix(name)?.strip_prefix('='))
                .map(|v| v.trim().trim_matches('"').to_string())
                .unwrap_or_default()
        };
        if let Some(found) = first_layout(&value("XKBLAYOUT"), &value("XKBVARIANT")) {
            return Some(found);
        }
    }
    let text = std::fs::read_to_string("/etc/X11/xorg.conf.d/00-keyboard.conf").ok()?;
    // Option "XkbLayout" "tr"
    let option = |name: &str| {
        text.lines()
            .find_map(|l| {
                let mut words = l.split('"').map(str::trim).filter(|w| !w.is_empty());
                (words.next()? == "Option" && words.next()? == name)
                    .then(|| words.next().unwrap_or("").to_string())
            })
            .unwrap_or_default()
    };
    first_layout(&option("XkbLayout"), &option("XkbVariant"))
}

/// The first of XKB's comma-separated layouts, with its variant.
fn first_layout(layouts: &str, variants: &str) -> Option<(String, String)> {
    let layout = layouts.split(',').next()?.trim();
    (!layout.is_empty()).then(|| {
        (
            layout.to_string(),
            variants.split(',').next().unwrap_or("").trim().to_string(),
        )
    })
}
