//! Linux backends, in order of preference:
//!
//! - [`usb`]: standard USB devices through the kernel's USB/IP virtual host controller
//!   (`vhci-hcd`). The kernel enumerates them and binds its real class drivers (`usbhid`,
//!   later `uvcvideo`, `snd-usb-audio`, `usb-storage`, `cdc-acm`).
//! - [`pty`]: serial ports as pseudo-terminals, and [`pulse`]: microphones and speakers in
//!   the sound server (PipeWire or PulseAudio). No kernel module or grant, so they work in
//!   containers and without vhci-hcd, but they are visibly virtual: a pty has no modem
//!   lines, and the sound devices have no sound card.
//! - [`uinput`]: input devices created through `/dev/uinput`. Lighter and more widely
//!   available (containers, kernels without USB/IP), but visibly virtual (`BUS_VIRTUAL`) and
//!   input-only.
//!
//! `usb` and `uinput` need a one-time grant from root; [`setup_script`] is that grant.
#![cfg(target_os = "linux")]

mod displays;
mod host;
mod pty;
mod pulse;
mod requirements;
mod sys;
mod uinput;
mod usb;

use agent_hardware_core::{Backend, HostSettings};

pub use requirements::requirements;
pub use sys::{
    critical_battery, default_interface, ipv4_routes, keyboard_layout, modules_out_of_reach,
    platform, setup_script, teardown_found, teardown_script, NO_MODULES_FIX,
};

/// Every backend this OS has, most faithful first.
pub fn backends(rt: tokio::runtime::Handle) -> Vec<Box<dyn Backend>> {
    vec![
        Box::new(usb::UsbBackend::new(rt)),
        Box::new(pty::PtyBackend),
        Box::new(pulse::PulseBackend),
        Box::new(uinput::UinputBackend),
        Box::new(agent_hardware_usb::octoprint::PrintServerBackend),
    ]
}

/// This OS's host settings: the sound server's defaults, and the compositor's display layout.
pub fn host_settings() -> Box<dyn HostSettings> {
    Box::new(host::LinuxHost)
}
