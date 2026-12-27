//! Standard USB devices, emulated in userspace and served over USB/IP.
//!
//! A USB/IP *client* (Linux's `vhci-hcd`, usbip-win2 on Windows, a VM's USB redirection)
//! presents the device to its OS as if it were plugged into a real port, and the OS binds its
//! own in-box class driver. That is the point: one implementation here, every OS's real
//! driver stack above it.
//!
//! - [`descriptors`]: device, configuration and string descriptors.
//! - [`hid`] and [`HidDevice`]: the HID class (keyboard, mouse, gamepad).
//! - [`uvc`] and [`UvcDevice`]: the video class (camera).
//! - [`uac`] and [`UacDevice`]: the audio class, microphone.
//! - [`speaker`] and [`UacSpeaker`]: the audio class, speaker.
//! - [`headset`] and [`UacHeadset`]: a headset, the audio class both ways with HID call
//!   controls, in one composite device.
//! - [`msc`] and [`MscDevice`]: mass storage (a USB stick).
//! - [`cdc`] and [`CdcAcm`]: a serial port (CDC-ACM).
//! - [`fido`] and [`FidoKey`]: a FIDO2 security key (CTAPHID), with [`ctap`] its authenticator.
//! - [`gps`] and [`GpsDevice`]: a GPS receiver (NMEA over CDC-ACM).
//! - [`sensors`] and [`SensorHub`]: a HID sensor hub (accelerometer, gyroscope, magnetometer,
//!   ambient light).
//! - [`battery`] and [`BatteryDevice`]: a HID Power Device battery.
//! - [`ccid`] and [`CardReader`]: a smart card reader (CCID) holding a PIV card ([`piv`]).
//! - [`gud`] and [`GudDisplay`]: a monitor (Generic USB Display).
//! - [`midi`] and [`UsbMidi`]: a MIDI interface (USB MIDI 1.0), one or more ports both ways.
//! - [`ncm`] and [`UsbNcm`]: an Ethernet adapter (CDC NCM) whose cable leads to a network the
//!   agent controls.
//! - [`bluetooth`] and [`UsbBluetooth`]: a Bluetooth adapter (HCI over USB) whose radio the
//!   daemon runs.
//! - [`printer`] and [`UsbPrinter`]: a printer (Printer Class, IPP over USB), with [`ipp`] its
//!   protocol; and a scanner, alone or in the same device, with [`escl`] its protocol.
//! - [`printer3d`] and [`UsbPrinter3d`]: a 3D printer (Marlin's G-code over CDC-ACM), and
//!   [`octoprint`]: the same printer as a print server on a localhost port.
//! - [`pad`]: game controllers that speak their own protocol: [`xbox`] (Xbox 360, XInput),
//!   [`gip`] (Xbox One, Series and Elite 2), [`playstation`] (DualSense, DualSense Edge,
//!   DualShock 4), [`switch`] (Switch Pro Controller), [`switch2`] (Switch 2 Pro Controller)
//!   and [`steam`] (the 2026 Steam Controller); and [`xbox_bluetooth`], the Xbox Series and
//!   Elite 2 pads as the HID devices they are over Bluetooth, for transports that carry only HID.
//! - [`usbip`]: the USB/IP wire format from the moment a device is attached, and
//!   [`usbip_net`]: the import handshake before it on a network connection.
//! - [`usbredir`]: QEMU's USB redirection protocol, to plug a device into a VM.
//! - [`UsbFunction`]: the class function for a device kind, whichever transport serves it.
//! - [`serve`]: drives any [`Function`] over a byte stream.

pub mod battery;
pub mod bluetooth;
pub mod ccid;
pub mod cdc;
mod class;
pub mod ctap;
pub mod descriptors;
pub mod escl;
pub mod fido;
pub mod gip;
pub mod gps;
pub mod gud;
pub mod headset;
pub mod hid;
pub mod hid_bridge;
pub mod hid_reports;
pub mod ipp;
#[cfg(not(target_arch = "wasm32"))]
pub mod loopback;
pub mod midi;
pub mod msc;
pub mod ncm;
#[cfg(not(target_arch = "wasm32"))]
pub mod octoprint;
pub mod pad;
pub mod piv;
pub mod playstation;
pub mod printer;
pub mod printer3d;
pub mod sensors;
pub mod speaker;
pub mod steam;
pub mod switch;
pub mod switch2;
pub mod uac;
pub mod usbip;
pub mod usbip_net;
pub mod usbredir;
pub mod uvc;
pub mod xbox;
pub mod xbox_bluetooth;

mod hid_device;
mod ms_os;
mod server;

pub use battery::BatteryDevice;
pub use bluetooth::UsbBluetooth;
pub use ccid::CardReader;
pub use cdc::{CdcAcm, SerialView};
pub use class::{identity, UsbFunction};
pub use escl::ScanService;
pub use fido::FidoKey;
pub use gip::GipPad;
pub use gps::GpsDevice;
pub use gud::GudDisplay;
pub use headset::{HeadsetView, Leds, UacHeadset};
pub use hid_device::{HidDevice, HostView};
pub use midi::{MidiView, UsbMidi};
pub use msc::{BlockStore, FileStore, MemStore, MscDevice, MscView};
pub use ncm::UsbNcm;
pub use pad::Controller;
pub use playstation::{PlayStationPad, Sony};
pub use printer::{PrintService, PrinterServices, UsbPrinter};
pub use printer3d::{SerialPrinter, SharedMachine, UsbPrinter3d};
pub use sensors::SensorHub;
pub use server::{serve, standard, ControlReply, Function, Setup};
pub use speaker::{SpeakerView, UacSpeaker};
pub use steam::SteamController;
pub use switch::SwitchPro;
pub use switch2::Switch2Pro;
pub use uac::{MicrophoneView, UacDevice};
pub use usbredir::serve_redir;
pub use uvc::{CameraView, UvcDevice};
pub use xbox::XboxPad;
pub use xbox_bluetooth::XboxBluetoothPad;

/// The USB speed a device reports to the host controller, as `enum usb_device_speed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum Speed {
    Full = 2,
    High = 3,
}
