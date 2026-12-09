//! macOS backends. macOS has no USB/IP client and gives virtual HID devices only to apps Apple
//! has entitled (`com.apple.developer.hid.virtual.device`), so its devices are the OS's own
//! virtual ones:
//!
//! - [`pty`]: serial ports and GPS receivers as pseudo-terminals.
//! - [`diskimage`]: USB sticks as disk images attached as removable disks.
//! - [`cgvirtual`]: monitors as CoreGraphics virtual displays.
//! - [`hal`]: microphones and speakers from agent-hardware's Audio Server Plug-in, which
//!   `agent-hardware setup` installs into coreaudiod.
//!
//! Cameras need a CoreMedia I/O system extension, which macOS activates only for an app
//! signed with a provisioning profile that grants it; there is none here yet.
#![cfg(target_os = "macos")]

mod cf;
mod cg;
mod cgvirtual;
mod coreaudio;
mod diskimage;
mod hal;
mod pty;
pub mod setup;
mod sys;

use agent_hardware_core::{Backend, HostSettings};

pub use sys::{platform, process_started};

/// Every backend this OS has, most faithful first.
pub fn backends() -> Vec<Box<dyn Backend>> {
    vec![Box::new(pty::PtyBackend), Box::new(diskimage::DiskImageBackend), Box::new(cgvirtual::CgVirtualBackend), Box::new(hal::HalBackend)]
}

/// The default microphone and speaker, through CoreAudio.
pub fn host_settings() -> Box<dyn HostSettings> {
    Box::new(coreaudio::CoreAudioSettings)
}
