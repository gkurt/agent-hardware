//! The OS-independent half of agent-hardware: what a device is, what can be done to it, how
//! results are reported, and the [`Backend`] trait each OS adapter implements.
//!
//! Nothing here touches the OS. The daemon owns a [`State`] per device and applies every
//! [`InputEvent`] to it before handing both to the backend, so the state an agent reads back
//! (`get`) is the same whichever backend renders it.

mod audio;
mod battery;
mod bluetooth;
mod device;
mod display;
mod envelope;
mod error;
pub mod gcode;
mod gps;
mod host;
pub mod http;
#[macro_use]
mod input;
mod layout;
mod midi;
mod network;
mod placement;
mod printer;
mod printer3d;
mod protocol;
mod requirement;
mod scanner;
mod sensor;
mod serial;
mod smartcard;
mod storage;
mod video;
mod wear;

pub use audio::*;
pub use battery::*;
pub use bluetooth::*;
pub use device::*;
pub use display::*;
pub use envelope::*;
pub use error::*;
pub use gps::*;
pub use host::*;
pub use input::*;
pub use layout::*;
pub use midi::*;
pub use network::*;
pub use placement::*;
pub use printer::*;
pub use printer3d::*;
pub use protocol::*;
pub use requirement::*;
pub use scanner::*;
pub use sensor::*;
pub use serial::*;
pub use smartcard::*;
pub use storage::*;
pub use video::*;
pub use wear::*;
