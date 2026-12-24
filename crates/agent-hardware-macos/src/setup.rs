//! What `agent-hardware setup` does on macOS, and what the backends stand on.
//!
//! Two machine-wide steps, both drivers compiled into this binary (build.rs), which setup
//! writes out next to its script for the script to install:
//!
//! - the audio plug-in: coreaudiod loads HAL plug-ins only from /Library/Audio/Plug-Ins/HAL,
//!   which root owns;
//! - the smart card reader driver: macOS's reader service loads drivers for readers that are
//!   not USB devices from those /etc/reader.conf lists, and setup adds [`CARD_READERS`] of
//!   them, each listening on a localhost port for a daemon's card.
//!
//! Every other macOS backend runs as the user.

use crate::hal::BUNDLE;
use agent_hardware_core::{Install, Requirement};
use std::path::Path;
use std::time::{Duration, Instant};

/// The plug-in's executable, universal; empty when the build had no macOS SDK.
pub static PLUGIN_BINARY: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/AgentHardwareAudio"));
/// The plug-in bundle's Info.plist.
pub static PLUGIN_INFO_PLIST: &str = include_str!("../../../drivers/macos-audio/Info.plist");
/// The reader driver's executable, universal; empty when the build had no macOS SDK.
pub static CARD_DRIVER_BINARY: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/AgentHardwareCard"));
/// The reader driver bundle's Info.plist.
pub static CARD_DRIVER_INFO_PLIST: &str =
    include_str!("../../../drivers/macos-smartcard/Info.plist");
/// Where setup installs the reader driver: the directory macOS's reader service takes
/// third-party drivers from.
pub const CARD_DRIVER: &str =
    "/usr/local/libexec/SmartCardServices/drivers/ifd-agent-hardware.bundle";
/// The reader list macOS's reader service reads (pcsc-lite's format).
pub const READER_CONF: &str = "/etc/reader.conf";
/// How many readers setup adds, and so how many smart cards can be plugged at once.
pub const CARD_READERS: u16 = 2;
/// The first reader's port; the others follow it.
pub const CARD_PORT: u16 = 35990;
/// macOS's reader service, which reads /etc/reader.conf and loads the drivers it lists: its
/// own process, and com.apple.ifdbundle, which has the drivers in it.
const IFDREADER: &str = "/System/Library/CryptoTokenKit/com.apple.ifdreader.slotd/";
const CONF_BEGIN: &str =
    "# agent-hardware: begin (added by `agent-hardware setup`, removed by `teardown`)";
const CONF_END: &str = "# agent-hardware: end";

fn on_path(program: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(program).is_file()))
}

pub fn requirements() -> Vec<Requirement> {
    vec![
        Requirement {
            name: "audio-plugin",
            purpose: "--via hal: microphones and speakers",
            needs: format!("agent-hardware's Audio Server Plug-in in {BUNDLE}"),
            installed: Some(installed_plugin_matches()),
            install: Install::Setup,
            note: Some("installing it restarts coreaudiod, which interrupts sound for a moment".into()),
        },
        Requirement {
            name: "card-reader-driver",
            purpose: "--via ifd: smart cards",
            needs: format!("agent-hardware's smart card reader driver in {CARD_DRIVER}, and its readers in {READER_CONF}"),
            installed: Some(installed_card_driver_matches() && readers_listed()),
            install: Install::Setup,
            note: Some(format!("adds {CARD_READERS} smart card readers, empty until a card is plugged")),
        },
        Requirement {
            name: "hid-entitlement",
            purpose: "--via iohid: keyboards, mice, gamepads, touchscreens, pens, security keys, sensors and batteries as HID devices, and a headset's call buttons and battery",
            needs: "AgentHardware.app, signed with a provisioning profile granting HID Virtual Device, as a release is".into(),
            installed: Some(crate::iohid::entitled()),
            install: Install::Manual {
                url: "https://github.com/gkurt/agent-hardware/releases",
                steps: "use a release (npm, Homebrew or AgentHardware.app from GitHub), or build AgentHardware.app with `packaging/macos/build-app.sh --identity ... --profile ...` and a profile that grants it",
            },
            note: Some("without it keyboards and mice are posted input (--via cgevent), and the other kinds need a VM".into()),
        },
        Requirement {
            name: "camera-extension",
            purpose: "--via cmio: cameras",
            needs: "agent-hardware's camera extension, active: AgentHardware.app (packaging/macos/build-app.sh), signed with a provisioning profile granting System Extensions, its setup run (which copies it to /Applications)".into(),
            installed: Some(crate::cmio::probe().is_ok_and(|p| p.slots.iter().any(|s| s.sink))),
            install: Install::Manual {
                url: "https://developer.apple.com/account/resources/profiles/list",
                steps: "make a provisioning profile with the System Extension capability, build AgentHardware.app with `packaging/macos/build-app.sh --identity ... --profile ...`, run its `sudo AgentHardware.app/Contents/MacOS/agent-hardware setup` (which copies it to /Applications), and allow the extension in System Settings > General > Login Items & Extensions",
            },
            note: Some(format!("adds {} cameras, black until a camera is plugged", crate::cmio::SLOT_UIDS.len())),
        },
        Requirement {
            name: "network-extension",
            purpose: "--via tunnel: network adapters",
            needs: "agent-hardware's network extension, active: AgentHardware.app (packaging/macos/build-app.sh), signed with provisioning profiles granting System Extensions and Network Extensions (the app's, and the extension's own), its setup run (which copies it to /Applications)".into(),
            installed: Some(crate::tunnel::available()),
            install: Install::Manual {
                url: "https://developer.apple.com/account/resources/profiles/list",
                steps: "give the app's id the System Extension and Network Extensions capabilities, and register its id + \".tunnel\" with Network Extensions; make a provisioning profile for each; build AgentHardware.app with `packaging/macos/build-app.sh --identity ... --profile ... --tunnel-profile ...`, run its `sudo AgentHardware.app/Contents/MacOS/agent-hardware setup` (which copies it to /Applications), and allow the extension in System Settings > General > Login Items & Extensions > Network Extensions",
            },
            note: Some("the first `plug network` asks once to add agent-hardware's VPN configuration, \"agent-hardware network\"".into()),
        },
        Requirement {
            name: "lpadmin",
            purpose: "--via network: a print queue for each printer, which apps list",
            needs: "membership in macOS's _lpadmin group, which every admin has".into(),
            installed: Some(in_lpadmin_group()),
            install: Install::Manual {
                url: "https://openprinting.github.io/cups/doc/man-lpadmin.html",
                steps: "an admin adds the user to the group: `sudo dseditgroup -o edit -a <user> -t user _lpadmin`",
            },
            note: Some("without it a printer is still announced with Bonjour, and `lp -d <queue>` prints to it, but apps list no queue for it".into()),
        },
        Requirement {
            name: "ffmpeg",
            purpose: "feeding files to microphones, recording displays",
            needs: "ffmpeg on PATH".into(),
            installed: Some(on_path("ffmpeg")),
            install: Install::package("brew", vec!["ffmpeg".into()])
                .unwrap_or(Install::Manual { url: "https://brew.sh", steps: "install Homebrew, then `brew install ffmpeg`" }),
            note: None,
        },
    ]
}

/// Whether this user may add print queues: macOS's CUPS lets the members of `_lpadmin` run
/// lpadmin without sudo.
fn in_lpadmin_group() -> bool {
    std::process::Command::new("id")
        .arg("-Gn")
        .output()
        .is_ok_and(|o| {
            String::from_utf8_lossy(&o.stdout)
                .split_whitespace()
                .any(|g| g == "_lpadmin")
        })
}

/// Where setup stamps which build of a driver it installed. The executable itself cannot
/// be compared: signing the bundle rewrites its signature.
const STAMP: &str = "Contents/Resources/build";

/// FNV-1a of a driver this binary carries.
fn build_stamp(binary: &[u8]) -> String {
    let hash = binary.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| {
        (h ^ b as u64).wrapping_mul(0x0100_0000_01b3)
    });
    format!("{hash:016x}\n")
}

/// Whether the bundle in place carries this build's plug-in.
pub fn installed_plugin_matches() -> bool {
    !PLUGIN_BINARY.is_empty()
        && std::fs::read_to_string(Path::new(BUNDLE).join(STAMP))
            .is_ok_and(|s| s == build_stamp(PLUGIN_BINARY))
}

/// Whether the bundle in place carries this build's reader driver.
pub fn installed_card_driver_matches() -> bool {
    !CARD_DRIVER_BINARY.is_empty()
        && std::fs::read_to_string(Path::new(CARD_DRIVER).join(STAMP))
            .is_ok_and(|s| s == build_stamp(CARD_DRIVER_BINARY))
}

/// Whether /etc/reader.conf lists the readers this build expects.
pub fn readers_listed() -> bool {
    std::fs::read_to_string(READER_CONF).is_ok_and(|c| c.contains(&reader_entries()))
}

/// The readers setup adds to /etc/reader.conf, between markers teardown finds them by.
/// LIBPATH is the driver's bundle (macOS loads drivers as bundles, where pcsc-lite took the
/// library itself); DEVICENAME and CHANNELID both give its port, as macOS's reader service
/// passes one or the other.
pub fn reader_entries() -> String {
    let lib = CARD_DRIVER;
    let mut out = format!("{CONF_BEGIN}\n");
    for i in 0..CARD_READERS {
        let port = CARD_PORT + i;
        out += &format!("FRIENDLYNAME \"agent-hardware Reader {}\"\nDEVICENAME localhost:{port}\nLIBPATH {lib}\nCHANNELID {port}\n", i + 1);
    }
    out + CONF_END + "\n"
}

/// Write both drivers' files into `dir`, for [`setup_script`] to install from.
pub fn stage(dir: &Path) -> std::io::Result<()> {
    if PLUGIN_BINARY.is_empty() || CARD_DRIVER_BINARY.is_empty() {
        return Err(std::io::Error::other("this agent-hardware was built without the macOS SDK, so it carries no drivers to install"));
    }
    std::fs::write(dir.join("AgentHardwareAudio"), PLUGIN_BINARY)?;
    std::fs::write(dir.join("build"), build_stamp(PLUGIN_BINARY))?;
    std::fs::write(dir.join("Info.plist"), PLUGIN_INFO_PLIST)?;
    std::fs::write(dir.join("AgentHardwareCard"), CARD_DRIVER_BINARY)?;
    std::fs::write(dir.join("card-build"), build_stamp(CARD_DRIVER_BINARY))?;
    std::fs::write(dir.join("card-Info.plist"), CARD_DRIVER_INFO_PLIST)?;
    std::fs::write(dir.join("readers"), reader_entries())
}

/// A shell command that succeeds when every port in `ports` has a listener on localhost, for
/// root: anyone else's lsof does not see the reader service's sockets. It does not connect,
/// as that would put a card in the reader. Not netstat, which on macOS 27 leaves some
/// listeners out.
fn listening_check(ports: impl IntoIterator<Item = u16>) -> String {
    ports
        .into_iter()
        .map(|port| format!("lsof -nP -iTCP@127.0.0.1:{port} -sTCP:LISTEN >/dev/null 2>&1"))
        .collect::<Vec<_>>()
        .join(" && ")
}

fn reader_ports() -> std::ops::Range<u16> {
    CARD_PORT..CARD_PORT + CARD_READERS
}

/// Wait for the readers to listen, up to `patience`: whether they do. Only for root. The
/// reader service takes a few seconds to load the driver after setup restarts it.
pub fn wait_for_readers(patience: Duration) -> bool {
    let check = listening_check(reader_ports());
    let deadline = Instant::now() + patience;
    loop {
        let listening = std::process::Command::new("sh")
            .args(["-c", &check])
            .status()
            .is_ok_and(|s| s.success());
        if listening || Instant::now() >= deadline {
            return listening;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// The script that installs the drivers staged in `staged` (see [`stage`]). A driver already
/// in place from this build is left alone, so running setup again does not restart
/// coreaudiod for nothing. The reader service restarts for a change too, and when its readers
/// do not listen, so that setup mends a service that is up without them.
pub fn setup_script(staged: &str) -> String {
    let listening = listening_check(reader_ports());
    format!(
        r#"set -e
S='{staged}'
B='{BUNDLE}'
if ! cmp -s "$S/build" "$B/{STAMP}"; then
  rm -rf "$B"
  mkdir -p "$B/Contents/MacOS" "$B/Contents/Resources"
  cp "$S/Info.plist" "$B/Contents/Info.plist"
  cp "$S/build" "$B/{STAMP}"
  cp "$S/AgentHardwareAudio" "$B/Contents/MacOS/AgentHardwareAudio"
  chmod 755 "$B/Contents/MacOS/AgentHardwareAudio"
  chown -R root:wheel "$B"
  chmod -R go-w "$B"
  # Ad hoc: Apple silicon runs only signed code, and a bundle signature covers Info.plist too.
  codesign --force --sign - "$B"
  # coreaudiod loads plug-ins when it starts; launchd starts it again at once.
  killall coreaudiod
fi
C='{CARD_DRIVER}'
if ! cmp -s "$S/card-build" "$C/{STAMP}"; then
  rm -rf "$C"
  mkdir -p "$C/Contents/MacOS" "$C/Contents/Resources"
  cp "$S/card-Info.plist" "$C/Contents/Info.plist"
  cp "$S/card-build" "$C/{STAMP}"
  cp "$S/AgentHardwareCard" "$C/Contents/MacOS/AgentHardwareCard"
  chmod 755 "$C/Contents/MacOS/AgentHardwareCard"
  chown -R root:wheel "$C"
  chmod -R go-w "$C"
  codesign --force --sign - "$C"
  CHANGED=1
fi
# The readers: this build's entries in place of any earlier ones, the rest of the file kept.
R='{READER_CONF}'
touch "$R"
sed '/^{CONF_BEGIN}$/,/^{CONF_END}$/d' "$R" > "$S/reader.conf"
cat "$S/readers" >> "$S/reader.conf"
if ! cmp -s "$S/reader.conf" "$R"; then
  cat "$S/reader.conf" > "$R"
  chmod 644 "$R"
  CHANGED=1
fi
# The reader service reads reader.conf and loads drivers when it starts, and launchd starts
# it again at once while reader.conf exists. By its path: killall would miss it, as a
# process name is cut to 16 characters, and SIP refuses `launchctl kickstart` for it. KILL:
# it lets a TERM wait, and holds nothing but the readers it makes again. Also when a reader
# does not listen: the service can be running, and list the readers, without that.
if [ -n "$CHANGED" ] || ! {{ {listening}; }}; then pkill -KILL -f '^{IFDREADER}' || true; fi
"#
    )
}

/// What setup left that teardown would remove.
pub fn teardown_found() -> Vec<String> {
    let mut found: Vec<String> = [BUNDLE, CARD_DRIVER]
        .into_iter()
        .filter(|p| Path::new(p).exists())
        .map(String::from)
        .collect();
    if std::fs::read_to_string(READER_CONF).is_ok_and(|c| c.contains(CONF_BEGIN)) {
        found.push(format!("{READER_CONF} (agent-hardware's readers)"));
    }
    found
}

pub fn teardown_script() -> String {
    format!(
        r#"set -e
if [ -e '{BUNDLE}' ]; then
  rm -rf '{BUNDLE}'
  killall coreaudiod
fi
rm -rf '{CARD_DRIVER}'
R='{READER_CONF}'
if [ -f "$R" ]; then
  sed '/^{CONF_BEGIN}$/,/^{CONF_END}$/d' "$R" > "$R.agent-hardware" && cat "$R.agent-hardware" > "$R" && rm -f "$R.agent-hardware"
  # Setup made it if nothing else is in it.
  if ! grep -q '[^[:space:]]' "$R"; then rm -f "$R"; fi
fi
# Stop the reader service, which drops the readers: launchd starts it again only while
# reader.conf exists, or for a USB reader.
pkill -KILL -f '^{IFDREADER}' || true
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readers_go_in_between_markers_teardown_finds() {
        let e = reader_entries();
        assert!(e.starts_with(CONF_BEGIN) && e.trim_end().ends_with(CONF_END));
        assert_eq!(e.matches("FRIENDLYNAME").count(), CARD_READERS as usize);
        assert!(
            e.contains(&format!("CHANNELID {CARD_PORT}"))
                && e.contains(&format!("LIBPATH {CARD_DRIVER}\n"))
        );
        // sed addresses the markers as basic regular expressions: no character in them may
        // mean anything there.
        for m in [CONF_BEGIN, CONF_END] {
            assert!(!m.contains(['[', '*', '.', '^', '$', '\\', '/']), "{m}");
        }
    }

    #[test]
    fn the_listening_check_needs_every_port_and_takes_no_connection() {
        use std::net::TcpListener;
        let listening = |ports: &[u16]| {
            std::process::Command::new("sh")
                .args(["-c", &listening_check(ports.iter().copied())])
                .status()
                .unwrap()
                .success()
        };
        let a = TcpListener::bind("127.0.0.1:0").unwrap();
        let b = TcpListener::bind("127.0.0.1:0").unwrap();
        let ports = [&a, &b].map(|l| l.local_addr().unwrap().port());
        assert!(listening(&ports));
        a.set_nonblocking(true).unwrap();
        assert!(a.accept().is_err(), "the check connected");
        drop(b);
        assert!(!listening(&ports));
        assert!(listening(&ports[..1]));
    }

    #[test]
    fn the_setup_script_is_valid_shell() {
        let ok = std::process::Command::new("sh")
            .args(["-n", "-c", &setup_script("/tmp/staged")])
            .status()
            .unwrap()
            .success();
        assert!(ok);
    }
}
