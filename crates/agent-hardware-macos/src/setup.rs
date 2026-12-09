//! What `agent-hardware setup` does on macOS, and what the backends stand on.
//!
//! The one machine-wide step is the audio plug-in: coreaudiod loads HAL plug-ins only from
//! /Library/Audio/Plug-Ins/HAL, which root owns. The plug-in is compiled into this binary
//! (build.rs), so setup writes it out next to the script and the script installs it. Every
//! other macOS backend runs as the user.

use crate::hal::BUNDLE;
use agent_hardware_core::{Install, Requirement};
use std::path::Path;

/// The plug-in's executable, universal; empty when the build had no macOS SDK.
pub static PLUGIN_BINARY: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/AgentHardwareAudio"));
/// The plug-in bundle's Info.plist.
pub static PLUGIN_INFO_PLIST: &str = include_str!("../../../drivers/macos-audio/Info.plist");

fn on_path(program: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(program).is_file()))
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

/// Where setup stamps which build of the plug-in it installed. The executable itself cannot
/// be compared: signing the bundle rewrites its signature.
const STAMP: &str = "Contents/Resources/build";

/// FNV-1a of the plug-in this binary carries.
fn build_stamp() -> String {
    let hash = PLUGIN_BINARY.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3));
    format!("{hash:016x}\n")
}

/// Whether the bundle in place carries this build's plug-in.
pub fn installed_plugin_matches() -> bool {
    !PLUGIN_BINARY.is_empty() && std::fs::read_to_string(Path::new(BUNDLE).join(STAMP)).is_ok_and(|s| s == build_stamp())
}

/// Write the plug-in's two files into `dir`, for [`setup_script`] to install from.
pub fn stage(dir: &Path) -> std::io::Result<()> {
    if PLUGIN_BINARY.is_empty() {
        return Err(std::io::Error::other("this agent-hardware was built without the macOS SDK, so it carries no audio plug-in"));
    }
    std::fs::write(dir.join("AgentHardwareAudio"), PLUGIN_BINARY)?;
    std::fs::write(dir.join("build"), build_stamp())?;
    std::fs::write(dir.join("Info.plist"), PLUGIN_INFO_PLIST)
}

/// The script that installs the plug-in staged in `staged` (see [`stage`]).
pub fn setup_script(staged: &str) -> String {
    format!(
        r#"set -e
B='{BUNDLE}'
S='{staged}'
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
"#
    )
}

/// What setup left that teardown would remove.
pub fn teardown_found() -> Vec<String> {
    if Path::new(BUNDLE).exists() {
        vec![BUNDLE.to_string()]
    } else {
        Vec::new()
    }
}

pub fn teardown_script() -> String {
    format!(
        r#"set -e
rm -rf '{BUNDLE}'
killall coreaudiod
"#
    )
}
