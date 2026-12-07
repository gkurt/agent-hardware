//! The OS-independent half of agent-hardware: what a device is, what can be done to it, how
//! results are reported, and the [`Backend`] trait each OS adapter implements.
//!
//! Nothing here touches the OS. The daemon owns a [`State`] per device and applies every
//! [`InputEvent`] to it before handing both to the backend, so the state an agent reads back
//! (`get`) is the same whichever backend renders it.

mod audio;
mod device;
mod envelope;
mod error;
mod input;
mod protocol;
mod serial;
mod storage;
mod video;

pub use audio::*;
pub use device::*;
pub use envelope::*;
pub use error::*;
pub use input::*;
pub use protocol::*;
pub use serial::*;
pub use storage::*;
pub use video::*;
