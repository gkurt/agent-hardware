//! What the Linux backends and commands need beyond the kernel and agent-hardware, for
//! `install` and `setup --print`: each as a package of the distribution's package manager.

use agent_hardware_core::{Install, Requirement};
use std::path::Path;
use std::process::{Command, Stdio};

/// The package manager this distribution has; its commands are core's [`Manager`] templates.
///
/// [`Manager`]: agent_hardware_core::Manager
fn manager() -> Option<&'static str> {
    ["apt-get", "dnf", "pacman"]
        .into_iter()
        .find(|name| on_path(name))
}

fn on_path(exe: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(exe).is_file()))
}

/// The packages for `manager`: `[apt, dnf, pacman]`.
fn packages(manager: &str, per: [&[&str]; 3]) -> Vec<String> {
    let list = match manager {
        "apt-get" => per[0],
        "dnf" => per[1],
        _ => per[2],
    };
    list.iter().map(|p| p.to_string()).collect()
}

/// `install` for these packages, or the manual way when no known package manager is here or
/// it has no package for this.
fn package(per: [&[&str]; 3]) -> Install {
    const MANUAL: Install = Install::Manual {
        url: "https://github.com/gkurt/agent-hardware#install-from-source",
        steps: "install it with your distribution's package manager",
    };
    let Some(name) = manager() else { return MANUAL };
    Install::package(name, packages(name, per)).unwrap_or(MANUAL)
}

/// Whether SANE's airscan backend is installed: its library, where distributions put SANE
/// backends.
fn airscan() -> bool {
    [
        "/usr/lib/sane",
        "/usr/lib64/sane",
        "/usr/lib/x86_64-linux-gnu/sane",
        "/usr/lib/aarch64-linux-gnu/sane",
    ]
    .iter()
    .filter_map(|d| std::fs::read_dir(d).ok())
    .flatten()
    .flatten()
    .any(|e| {
        e.file_name()
            .to_string_lossy()
            .starts_with("libsane-airscan.so")
    })
}

/// Whether the kernel has `module`, loaded or loadable.
fn module(module: &str) -> bool {
    Path::new("/sys/module")
        .join(module.replace('-', "_"))
        .exists()
        || Command::new("modinfo")
            .arg(module)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
}

/// The running kernel's release, for its modules package.
fn kernel_release() -> String {
    std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// What the Linux backends and commands need, and whether this machine has it.
pub fn requirements() -> Vec<Requirement> {
    let release = kernel_release();
    let wsl = release.to_ascii_lowercase().contains("microsoft");
    let extra = format!("linux-modules-extra-{release}");
    let modules = |name: &'static str, purpose: &'static str, needs: &str| Requirement {
        name,
        purpose,
        needs: needs.into(),
        installed: Some(module(name)),
        // WSL's kernel is Microsoft's, and its modules come with it, not from the distribution.
        install: if wsl {
            Install::Manual {
                url: "https://learn.microsoft.com/windows/wsl/wsl-config",
                steps:
                    "WSL's kernel has no such module; use a full Linux VM or a custom WSL kernel",
            }
        } else if !crate::sys::loads_modules() {
            // A kernel without module support (a Firecracker microVM's, say) loads no package's
            // modules, and its release has no modules package to install anyway.
            Install::Manual {
                url: "https://github.com/gkurt/agent-hardware/blob/main/API.md#virtual-machines",
                steps: "this kernel cannot load modules; plug devices into a QEMU guest (vm start, then plug --vm), or use a machine whose kernel has the module",
            }
        } else {
            package([&[extra.as_str()], &["kernel-modules-extra"], &[]])
        },
        // On WSL no distribution package carries the module, so naming one would mislead.
        note: (!wsl).then(|| {
            "Debian and Ubuntu ship it in linux-modules-extra; Arch's kernel has it built in".into()
        }),
    };
    vec![
        modules("vhci-hcd", "--via usb: every device kind as a standard USB device", "the kernel's USB/IP host controller module"),
        modules("gud", "plug display: a USB display", "the kernel's GUD display driver (Linux 5.13+)"),
        modules("cdc_ncm", "plug network: a USB Ethernet adapter", "the kernel's CDC NCM driver"),
        Requirement {
            name: "pulse",
            purpose: "--via pulse: microphones and speakers in the sound server",
            needs: "pactl, pacat and parec".into(),
            installed: Some(on_path("pactl") && on_path("pacat") && on_path("parec")),
            install: package([&["pulseaudio-utils"], &["pulseaudio-utils"], &["libpulse"]]),
            note: None,
        },
        Requirement {
            name: "busctl",
            purpose: "placing displays on GNOME: Mutter's DisplayConfig on the session bus",
            needs: "systemd's busctl".into(),
            installed: Some(on_path("busctl")),
            install: package([&["systemd"], &["systemd"], &["systemd"]]),
            note: Some("only GNOME (Mutter) needs it; X11, KDE and wlroots compositors are spoken to directly".into()),
        },
        Requirement {
            name: "pcscd",
            purpose: "plug smartcard: apps reach the reader through pcsc-lite",
            needs: "pcscd and its CCID driver".into(),
            installed: Some(Path::new("/usr/sbin/pcscd").is_file() || on_path("pcscd")),
            install: package([&["pcscd", "libccid"], &["pcsc-lite", "pcsc-lite-ccid"], &["pcsclite", "ccid"]]),
            note: Some("rerun `sudo agent-hardware setup` afterwards, so libccid lists agent-hardware's reader".into()),
        },
        Requirement {
            name: "ipp-usb",
            purpose: "plug printer: apps print to it through CUPS, which reaches a USB printer's IPP interfaces through ipp-usb",
            needs: "CUPS and ipp-usb".into(),
            installed: Some(on_path("ipp-usb") && (Path::new("/usr/sbin/cupsd").is_file() || on_path("cupsd"))),
            install: package([&["cups", "ipp-usb"], &["cups", "ipp-usb"], &["cups", "ipp-usb"]]),
            note: Some("without them the printer still takes raw jobs on /dev/usb/lpN (usblp)".into()),
        },
        Requirement {
            name: "sane-airscan",
            purpose: "plug scanner (or printer --scanner): apps scan through SANE's airscan backend, which reaches a USB scanner's eSCL through ipp-usb",
            needs: "ipp-usb, SANE and sane-airscan".into(),
            installed: Some(on_path("ipp-usb") && airscan()),
            install: package([&["ipp-usb", "sane-utils", "sane-airscan"], &["ipp-usb", "sane-backends", "sane-airscan"], &["ipp-usb", "sane", "sane-airscan"]]),
            note: Some("ipp-usb advertises the scanner over DNS-SD on localhost, which sane-airscan finds through Avahi; without Avahi, list http://localhost:60000/eSCL in airscan.conf".into()),
        },
        Requirement {
            name: "ffmpeg",
            purpose: "feeding files to cameras and microphones, recording displays",
            needs: "ffmpeg on PATH".into(),
            installed: Some(on_path("ffmpeg")),
            install: package([&["ffmpeg"], &["ffmpeg-free"], &["ffmpeg"]]),
            note: None,
        },
        Requirement {
            name: "qemu",
            purpose: "vm start",
            needs: "qemu-system-x86_64 and qemu-img".into(),
            installed: Some(on_path("qemu-system-x86_64") && on_path("qemu-img")),
            install: package([&["qemu-system-x86", "qemu-utils"], &["qemu-kvm", "qemu-img"], &["qemu-desktop"]]),
            note: None,
        },
    ]
}
