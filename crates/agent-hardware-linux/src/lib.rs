//! Linux backends, in order of preference:
//!
//! - [`usb`]: standard USB devices through the kernel's USB/IP virtual host controller
//!   (`vhci-hcd`). The kernel enumerates them and binds its real class drivers (`usbhid`,
//!   later `uvcvideo`, `snd-usb-audio`, `usb-storage`, `cdc-acm`).
//! - [`uinput`]: input devices created through `/dev/uinput`. Lighter and more widely
//!   available (containers, kernels without USB/IP), but visibly virtual (`BUS_VIRTUAL`) and
//!   input-only.
//!
//! Both need a one-time grant from root; [`setup_script`] is that grant.
#![cfg(target_os = "linux")]

mod sys;
mod uinput;
mod usb;

use agent_hardware_core::Backend;

pub use sys::{platform, setup_script};

/// Every backend this OS has, most faithful first.
pub fn backends(rt: tokio::runtime::Handle) -> Vec<Box<dyn Backend>> {
    vec![Box::new(usb::UsbBackend::new(rt)), Box::new(uinput::UinputBackend)]
}
