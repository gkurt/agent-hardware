//! Windows backends, in order of preference:
//!
//! - [`usb`]: standard USB devices through usbip-win2's virtual host controller. Windows
//!   enumerates them and binds its in-box class drivers (HidUsb, usbvideo, usbaudio, USBSTOR,
//!   usbser, WUDFRd for CCID), as for any USB hardware.
//! - [`dshow`]: a camera as a DirectShow capture source registered for this user. No driver
//!   and no administrator, but only apps that list DirectShow cameras see it.
//! - [`mf`]: a camera as a Windows 11 Media Foundation virtual camera, which every app sees.
//! - [`cable`]: a microphone or speaker on a virtual audio cable the user installed
//!   (VB-CABLE, Virtual Audio Cable).
//! - [`com0com`]: a serial port as one end of a com0com null-modem pair.
//! - [`idd`]: a monitor on agent-hardware's Indirect Display driver (test-signed).
//! - [`sendinput`]: a keyboard or mouse as input injected with `SendInput`. No driver and no
//!   administrator, but no device either: Windows marks the input as injected.
//! - [`pointer`]: a touchscreen or pen as a synthetic pointer device (Windows 10 1809+),
//!   likewise driver-free and visibly injected.
#![cfg(windows)]

pub mod broker;
mod cable;
mod com0com;
mod displays;
mod dshow;
mod host;
mod idd;
mod mf;
mod net;
mod pointer;
mod sendinput;
pub mod setup;
mod sys;
mod usb;

use agent_hardware_core::{Backend, HostSettings};

pub use agent_hardware_vcam::registry::process_started;
pub use net::{ipv4_routes, way_out, WayOut};
pub use sys::{critical_battery, elevated, keyboard_layout, platform, whpx};
pub use usb::describe_in_guest;

/// Every backend this OS has, most faithful first.
pub fn backends(rt: tokio::runtime::Handle) -> Vec<Box<dyn Backend>> {
    let mut all: Vec<Box<dyn Backend>> = vec![Box::new(usb::UsbBackend::new(rt.clone()))];
    all.push(Box::new(mf::MfBackend::new()));
    all.push(Box::new(dshow::DshowBackend::new()));
    all.push(Box::new(cable::CableBackend::new()));
    all.push(Box::new(com0com::Com0comBackend::new()));
    all.push(Box::new(idd::IddBackend::new()));
    // After usb, so a machine with usbip-win2 keeps real USB input devices.
    all.push(Box::new(sendinput::SendInputBackend));
    all.push(Box::new(pointer::PointerBackend));
    all.push(Box::new(agent_hardware_usb::octoprint::PrintServerBackend));
    let _ = rt;
    all
}

/// This OS's host settings: the default audio endpoints, and where displays go.
pub fn host_settings() -> Box<dyn HostSettings> {
    Box::new(host::PolicySettings)
}
