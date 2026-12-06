//! Standard USB devices, emulated in userspace and served over USB/IP.
//!
//! A USB/IP *client* — Linux's `vhci-hcd`, usbip-win2 on Windows, a VM's USB redirection —
//! presents the device to its OS as if it were plugged into a real port, and the OS binds its
//! own in-box class driver. That is the point: one implementation here, every OS's real
//! driver stack above it.
//!
//! - [`descriptors`]: device, configuration and string descriptors.
//! - [`hid`]: the HID class functions (keyboard, mouse, gamepad) and their reports.
//! - [`usbip`]: the USB/IP wire format from the moment a device is attached
//!   (`CMD_SUBMIT`/`RET_SUBMIT`, `CMD_UNLINK`/`RET_UNLINK`).
//! - [`serve`]: drives one attached device over any byte stream.

pub mod descriptors;
pub mod hid;
pub mod usbip;

mod server;

pub use server::{serve, ControlReply, HidDevice, Setup};

/// The USB speed a device reports to the host controller, as `enum usb_device_speed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum Speed {
    Full = 2,
    High = 3,
}
