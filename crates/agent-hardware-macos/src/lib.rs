//! macOS backends. macOS has no USB/IP client. It gives a process a USB host controller of its
//! own, and virtual HID devices, only where Apple has entitled the app
//! (`com.apple.developer.usb.host-controller-interface`, `com.apple.developer.hid.virtual.device`),
//! so its HID devices need the signed app, and most others are the OS's own virtual ones:
//!
//! - [`pty`]: serial ports and GPS receivers as pseudo-terminals.
//! - [`diskimage`]: USB sticks as disk images attached as removable disks.
//! - [`cgvirtual`]: monitors as CoreGraphics virtual displays.
//! - [`cgevent`]: keyboards and mice as input posted into the WindowServer's event stream
//!   (apps get it; no device appears), for a build that has no [`iohid`].
//! - [`hal`]: microphones, speakers and headsets' sound from agent-hardware's Audio Server
//!   Plug-in, which `agent-hardware setup` installs into coreaudiod; a headset's call buttons
//!   and battery are [`iohid`]'s.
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
//! - [`usbhost`]: standard USB devices (gamepads, USB sticks) on a USB host controller of
//!   agent-hardware's own, in a build signed with the entitlement Apple grants for it; not
//!   there at all without it.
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
mod usbhost;

use agent_hardware_core::{Backend, HostSettings, Via};

pub use sys::{
    default_interface, ipv4_routes, keyboard_layout, platform, process_started, with_main_run_loop,
};

/// Every backend this OS has, most faithful first.
pub fn backends() -> Vec<Box<dyn Backend>> {
    let mut backends: Vec<Box<dyn Backend>> = vec![
        Box::new(pty::PtyBackend),
        Box::new(diskimage::DiskImageBackend),
        Box::new(cgvirtual::CgVirtualBackend),
        Box::new(hal::HalBackend),
        // Before cgevent: a keyboard or mouse that is a device.
        Box::new(iohid::IoHidBackend),
        Box::new(cgevent::CgEventBackend),
        Box::new(ifd::IfdBackend),
        Box::new(cmio::CmioBackend),
        Box::new(coremidi::CoreMidiBackend),
        Box::new(network::NetworkBackend),
        Box::new(agent_hardware_usb::octoprint::PrintServerBackend),
        Box::new(tunnel::TunnelBackend),
    ];
    // Developer backends: each needs what Apple grants to development builds only, or not
    // yet at all, so a release has none of them, and its `status`, `plug` errors and `auto`
    // do not know them. A build that has what one needs gets it, in its place.
    // A development build carries the Ethernet driver signed with its own profile. A release
    // has no driver, and an ad hoc build one it cannot activate, unsigned, for its layout.
    if sysext::provisioned(sysext::Extension::Ethernet) {
        // Before tunnel: an Ethernet adapter is what the other OSes get, where a tunnel is a VPN.
        let at = backends
            .iter()
            .position(|b| b.via() == Via::Tunnel)
            .unwrap_or(backends.len());
        backends.insert(at, Box::new(dext::DextBackend));
    }
    // Only in a build Apple has entitled, which none is yet. Last: a gamepad and a USB stick
    // have backends that are known to work, and `auto` keeps them; `--via usb` chooses this
    // one.
    if usbhost::entitled() {
        backends.push(Box::new(usbhost::UsbHostBackend));
    }
    backends
}

/// The default microphone and speaker, through CoreAudio.
pub fn host_settings() -> Box<dyn HostSettings> {
    Box::new(host::MacHost)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn releases_have_no_developer_backends() {
        // Test binaries are signed with no entitlement and carry no driver, as releases.
        let vias: Vec<Via> = backends().iter().map(|b| b.via()).collect();
        for via in [Via::Dext, Via::Usb] {
            assert!(!vias.contains(&via), "{via:?} in {vias:?}");
        }
        // HID devices are preferred to posted input, which a build without the entitlement
        // falls back on.
        let at = |via| vias.iter().position(|v| *v == via);
        assert!(at(Via::IoHid) < at(Via::CgEvent) && at(Via::IoHid).is_some());
        // Keyboards and mice still have posted input, and network adapters a tunnel.
        assert!(vias.contains(&Via::CgEvent) && vias.contains(&Via::Tunnel));
    }
}
