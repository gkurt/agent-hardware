//! macOS backends. macOS has no USB/IP client and gives virtual HID devices only to apps Apple
//! has entitled (`com.apple.developer.hid.virtual.device`), so its devices are the OS's own
//! virtual ones, and its keyboards and mice posted input:
//!
//! - [`pty`]: serial ports and GPS receivers as pseudo-terminals.
//! - [`diskimage`]: USB sticks as disk images attached as removable disks.
//! - [`cgvirtual`]: monitors as CoreGraphics virtual displays.
//! - [`cgevent`]: keyboards and mice as input posted into the WindowServer's event stream
//!   (apps get it; no device appears).
//! - [`hal`]: microphones, speakers and headsets' sound from agent-hardware's Audio Server
//!   Plug-in, which `agent-hardware setup` installs into coreaudiod.
//! - [`ifd`]: smart cards in the readers of agent-hardware's reader driver, which `setup`
//!   installs for macOS's reader service.
//! - [`iohid`]: HID devices (keyboards and mice that are devices, gamepads, touchscreens,
//!   pens, security keys, sensors, batteries) as `IOHIDUserDevice`s, for a build signed with
//!   the entitlement Apple grants for them; unavailable, saying so, without it.
//! - [`cmio`]: cameras of agent-hardware's camera extension, a CoreMediaIO system extension,
//!   which macOS activates only for an app signed with a provisioning profile that grants it;
//!   unavailable, saying so, until it is active.
//! - [`coremidi`]: MIDI devices as CoreMIDI virtual sources and destinations, one of each per
//!   port.
//! - [`network`]: printers and scanners as network ones on a localhost port, announced with
//!   Bonjour on this Mac only.
//! - [`dext`]: network adapters as Ethernet interfaces of agent-hardware's DriverKit driver,
//!   which macOS runs only for an app signed with provisioning profiles that grant DriverKit
//!   networking; unavailable, saying so, until it is active.
//! - [`tunnel`]: network adapters as packet tunnels of agent-hardware's network extension, a
//!   NetworkExtension system extension, which macOS runs only for an app signed with
//!   provisioning profiles that grant it; unavailable, saying so, until it is active.
#![cfg(target_os = "macos")]

mod cf;
pub mod cg;
mod cgevent;
mod cgvirtual;
pub mod cmio;
mod coreaudio;
mod coremidi;
mod dext;
mod diskimage;
mod hal;
mod host;
mod ifd;
mod iohid;
pub mod netprefs;
mod network;
mod pty;
pub mod setup;
mod sys;
pub mod sysext;
mod tunnel;

use agent_hardware_core::{Backend, HostSettings};

pub use sys::{default_interface, ipv4_routes, keyboard_layout, platform, process_started, with_main_run_loop};

/// Every backend this OS has, most faithful first.
pub fn backends() -> Vec<Box<dyn Backend>> {
    vec![
        Box::new(pty::PtyBackend),
        Box::new(diskimage::DiskImageBackend),
        Box::new(cgvirtual::CgVirtualBackend),
        Box::new(hal::HalBackend),
        // Before cgevent: a keyboard or mouse that is a device, where the build is entitled.
        Box::new(iohid::IoHidBackend),
        Box::new(cgevent::CgEventBackend),
        Box::new(ifd::IfdBackend),
        Box::new(cmio::CmioBackend),
        Box::new(coremidi::CoreMidiBackend),
        Box::new(network::NetworkBackend),
        // Before tunnel: an Ethernet adapter is what the other OSes get, where a tunnel is a VPN.
        Box::new(dext::DextBackend),
        Box::new(tunnel::TunnelBackend),
    ]
}

/// The default microphone and speaker, through CoreAudio.
pub fn host_settings() -> Box<dyn HostSettings> {
    Box::new(host::MacHost)
}
