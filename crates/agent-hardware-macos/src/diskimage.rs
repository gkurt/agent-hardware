//! Storage as a disk image the OS attaches as a removable disk (`--via diskimage`). macOS's
//! DiskImages framework turns the daemon's FAT image into `/dev/diskN`, which Disk
//! Arbitration mounts under /Volumes as it mounts a USB stick: Finder lists it with an eject
//! button, and apps read and write it through the file system. It is not a USB device:
//! System Information lists it as a disk image, and its protocol is "Disk Image".
//!
//! Attaching is `diskutil image attach` (macOS 26 and later), or `hdiutil attach`, which
//! macOS 26 deprecates, before it; neither needs an administrator. The host's eject detaches
//! the image, so the device is then present with no medium, as the USB stick is after an
//! eject; unplugging detaches it, forcibly, as pulling a stick is.
//!
//! Which image a disk is comes from the registry, not from the disk's number, which macOS
//! hands to the next disk once ours is gone: the disk image device above the BSD disk carries
//! the image's URL (`DiskImageURL`), and the block driver above that its byte counts.
//!
//! A disk image outlives the process that attached it, unlike every other device, so a
//! daemon that died leaves its disks attached. The next daemon detaches each one whose image
//! is a daemon's temporary image (named after that daemon's pid) when that daemon is gone.

use crate::cf::disk_property;
use agent_hardware_core::{
    Backend, BackendStatus, Device, DeviceKind, Error, ErrorCode, InputEvent, PlugSpec, Result,
    State, Via,
};
use serde_json::{json, Value};
use std::ffi::CStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Once;
use std::time::{Duration, Instant};

const DISKUTIL: &str = "/usr/sbin/diskutil";
const HDIUTIL: &str = "/usr/bin/hdiutil";
/// How long Disk Arbitration may take to mount a new disk before `plug` returns without it.
const MOUNT_WAIT: Duration = Duration::from_secs(5);

pub struct DiskImageBackend;

impl Backend for DiskImageBackend {
    fn via(&self) -> Via {
        Via::DiskImage
    }

    fn kinds(&self) -> &'static [DeviceKind] {
        &[DeviceKind::Storage]
    }

    fn status(&self) -> BackendStatus {
        static RECOVER: Once = Once::new();
        RECOVER.call_once(recover);
        let available = Path::new(HDIUTIL).exists() || Path::new(DISKUTIL).exists();
        BackendStatus {
            via: Via::DiskImage,
            available,
            kinds: self.kinds().to_vec(),
            reason: (!available).then(|| "neither diskutil nor hdiutil is here".into()),
            fix: None,
        }
    }

    fn plug(&self, spec: &PlugSpec) -> Result<Box<dyn Device>> {
        if spec.kind != DeviceKind::Storage {
            return Err(Error::new(
                ErrorCode::Unsupported,
                format!("a disk image cannot be a {}", spec.kind.name()),
            ));
        }
        let disk = spec
            .disk
            .as_ref()
            .ok_or_else(|| Error::internal("storage plugged without a disk"))?;
        let image = std::fs::canonicalize(&disk.path)
            .map_err(|e| Error::from_io(&format!("reading {}", disk.path.display()), &e))?;
        let bsd = attach(&image, disk.read_only)?;
        let device = DiskImageDevice {
            image,
            bsd,
            read_only: disk.read_only,
        };
        // Disk Arbitration mounts it on its own; `plug` waits for that, briefly, so an agent's
        // next step finds the files. A disk it cannot mount is still plugged, as a stick is.
        let start = Instant::now();
        while device.mount_point().is_none() && start.elapsed() < MOUNT_WAIT {
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(Box::new(device))
    }
}

/// Whether this macOS has `diskutil image`, which replaces `hdiutil attach` from macOS 26.
fn has_diskutil_image() -> bool {
    Command::new(DISKUTIL)
        .args(["image", "attach", "--help"])
        .output()
        .is_ok_and(|o| o.status.success())
}

/// Attach `image` as a disk and return its BSD name (`disk6`). The image is a raw disk of
/// 512-byte blocks: one FAT file system across the whole disk, which macOS mounts as it
/// mounts such a stick.
fn attach(image: &Path, read_only: bool) -> Result<String> {
    let mut cmd;
    if has_diskutil_image() {
        cmd = Command::new(DISKUTIL);
        cmd.args(["image", "attach", "--plist"]);
        if read_only {
            cmd.arg("--readOnly");
        }
    } else {
        cmd = Command::new(HDIUTIL);
        cmd.args([
            "attach",
            "-plist",
            "-imagekey",
            "diskimage-class=CRawDiskImage",
        ]);
        if read_only {
            cmd.arg("-readonly");
        }
    }
    let out = cmd
        .arg(image)
        .output()
        .map_err(|e| Error::from_io("running diskutil", &e))?;
    let text = String::from_utf8_lossy(&out.stdout);
    if !out.status.success() {
        return Err(Error::new(
            ErrorCode::BackendUnavailable,
            format!("attaching {} failed", image.display()),
        )
        .with_details(json!({
            "stdout": text.trim(),
            "stderr": String::from_utf8_lossy(&out.stderr).trim(),
        })));
    }
    dev_entry(&text).ok_or_else(|| {
        Error::internal(format!(
            "attaching {} named no disk: {text}",
            image.display()
        ))
    })
}

/// The whole disk an attach made, from its plist: the shortest `dev-entry` (`disk6`, not a
/// partition `disk6s1`), without `/dev/`.
fn dev_entry(plist: &str) -> Option<String> {
    plist
        .lines()
        .filter_map(|l| l.trim().strip_prefix("<string>")?.strip_suffix("</string>"))
        .map(|s| s.trim_start_matches("/dev/"))
        .filter(|s| {
            s.starts_with("disk") && s[4..].chars().next().is_some_and(|c| c.is_ascii_digit())
        })
        .min_by_key(|s| s.len())
        .map(str::to_string)
}

/// Detach a disk, forcibly: an app with a file open on it does not keep it, as a stick
/// pulled out does not wait for one.
pub(crate) fn detach(bsd: &str) -> Result<()> {
    let dev = format!("/dev/{bsd}");
    let out = Command::new(HDIUTIL)
        .args(["detach", "-force", &dev])
        .output();
    if out.as_ref().is_ok_and(|o| o.status.success()) {
        return Ok(());
    }
    let out = Command::new(DISKUTIL)
        .args(["eject", &dev])
        .output()
        .map_err(|e| Error::from_io("running diskutil", &e))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(Error::internal(format!(
            "detaching {dev}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )))
    }
}

/// The image file behind a BSD disk, if a disk image is.
fn image_of(bsd: &str) -> Option<PathBuf> {
    let url = disk_property(bsd, "DiskImageURL")?.to_string()?;
    let path = url.strip_prefix("file://")?;
    Some(PathBuf::from(percent_decode(path)))
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(b) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Where a BSD disk is mounted, from the kernel's mount table.
pub(crate) fn mount_point_of(bsd: &str) -> Option<String> {
    let dev = format!("/dev/{bsd}");
    let mut list: *mut libc::statfs = std::ptr::null_mut();
    // SAFETY: getmntinfo points `list` at `n` statfs records it owns (valid until the next
    // call on this thread); MNT_NOWAIT reads the cached table without blocking on a mount.
    unsafe {
        let n = libc::getmntinfo(&mut list, libc::MNT_NOWAIT);
        (0..n.max(0) as usize).find_map(|i| {
            let m = &*list.add(i);
            let from = CStr::from_ptr(m.f_mntfromname.as_ptr()).to_string_lossy();
            (from == dev).then(|| {
                CStr::from_ptr(m.f_mntonname.as_ptr())
                    .to_string_lossy()
                    .into_owned()
            })
        })
    }
}

struct DiskImageDevice {
    image: PathBuf,
    bsd: String,
    read_only: bool,
}

impl DiskImageDevice {
    /// Whether the disk is still ours: the host has not ejected it (and its number has not
    /// gone to another disk since).
    fn attached(&self) -> bool {
        image_of(&self.bsd).is_some_and(|p| std::fs::canonicalize(&p).unwrap_or(p) == self.image)
    }

    fn mount_point(&self) -> Option<String> {
        self.attached().then(|| mount_point_of(&self.bsd)).flatten()
    }
}

impl Device for DiskImageDevice {
    fn send(&self, _event: &InputEvent, _state: &State) -> Result<()> {
        Err(Error::new(
            ErrorCode::WrongKind,
            "a storage device has nothing to press; use files",
        ))
    }

    fn details(&self) -> Value {
        let attached = self.attached();
        let mount = attached.then(|| mount_point_of(&self.bsd)).flatten();
        // `block_nodes` as the USB stick has on Linux, and where it is mounted, so scripts
        // find the files either way.
        json!({
            "block_nodes": if attached { vec![format!("/dev/{}", self.bsd)] } else { Vec::new() },
            "mount_points": mount.into_iter().collect::<Vec<_>>(),
            "image": self.image,
        })
    }

    fn observed(&self) -> Value {
        let attached = self.attached();
        let stat = |key: &str| {
            attached
                .then(|| disk_property(&self.bsd, "Statistics"))
                .flatten()
                .and_then(|s| s.get(key))
                .and_then(|n| n.to_f64())
                .map(|n| n as u64)
        };
        json!({
            // Ejected by the host: the image is detached, so the disk has no medium.
            "ejected": !attached,
            "mounted": attached && mount_point_of(&self.bsd).is_some(),
            "read_only": self.read_only,
            "capacity": std::fs::metadata(&self.image).map(|m| m.len()).unwrap_or(0),
            "bytes_read": stat("Bytes (Read)"),
            "bytes_written": stat("Bytes (Write)"),
        })
    }

    fn unplug(&self) -> Result<()> {
        if self.attached() {
            detach(&self.bsd)?;
        }
        Ok(())
    }
}

/// Detach the disks of daemons that died: each disk image device whose image is a daemon's
/// temporary image (`agent-hardware-<session>-<id>-<pid>.img` in the temporary directory)
/// whose daemon is gone, and remove the image.
fn recover() {
    let temp = std::fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
    for n in 0..64 {
        let bsd = format!("disk{n}");
        let Some(image) = image_of(&bsd) else {
            continue;
        };
        if image.parent() != Some(temp.as_path()) {
            continue;
        }
        let Some(pid) = daemon_pid(&image) else {
            continue;
        };
        // SAFETY: kill with signal 0 only checks that the process exists.
        if pid == std::process::id() || unsafe { libc::kill(pid as libc::pid_t, 0) } == 0 {
            continue;
        }
        if detach(&bsd).is_ok() {
            eprintln!("detached {bsd}, the disk of a daemon (pid {pid}) that is gone");
            let _ = std::fs::remove_file(&image);
        }
    }
}

/// The pid of the daemon whose temporary image this is, from its name.
fn daemon_pid(image: &Path) -> Option<u32> {
    let name = image.file_name()?.to_str()?;
    let rest = name.strip_prefix("agent-hardware-")?.strip_suffix(".img")?;
    rest.rsplit_once('-')?.1.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        let plist = "<key>dev-entry</key>\n\t\t\t<string>/dev/disk6s1</string>\n<key>dev-entry</key>\n<string>/dev/disk6</string>\n<string>/Volumes/AGENT HW</string>";
        assert_eq!(dev_entry(plist).as_deref(), Some("disk6"));
        assert_eq!(
            dev_entry("<string>disk12</string>").as_deref(),
            Some("disk12")
        );
        assert_eq!(dev_entry("<string>diskette</string>"), None);
        assert_eq!(
            daemon_pid(Path::new("/tmp/agent-hardware-default-disk1-4242.img")),
            Some(4242)
        );
        assert_eq!(daemon_pid(Path::new("/tmp/other-4242.img")), None);
        assert_eq!(
            percent_decode("/private/tmp/a%20b.img"),
            "/private/tmp/a b.img"
        );
    }
}
