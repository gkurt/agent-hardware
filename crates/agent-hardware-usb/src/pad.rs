//! What a game controller's own protocol shares, whichever controller it is: the Xbox 360
//! pad ([`crate::xbox`]), the Xbox One/Series GIP pad ([`crate::gip`]), the PlayStation pads
//! ([`crate::playstation`]), the Switch Pro Controllers ([`crate::switch`] and
//! [`crate::switch2`]) and the Steam Controller ([`crate::steam`]).
//! Each sends the pad's whole state in every input report, and takes rumble and lights from
//! the host.

use crate::descriptors::Identity;
use crate::Function;
use agent_hardware_core::{Motion, State, G};
use serde_json::Value;
use std::collections::VecDeque;
use std::sync::Arc;

/// A controller speaking its own protocol to its own driver.
pub trait Controller: Function {
    fn identity(&self) -> &Identity;
    /// Whether the host has selected its configuration.
    fn configured(&self) -> bool;
    /// Queue the input report for `state`, the pad's whole state after an event or a new
    /// battery level.
    fn push(&self, state: &State);
    /// What the host has told it: rumble, lights, trigger effects, as `get` shows them.
    fn observed(&self) -> Value;
    /// The protocol its driver speaks, for `get`.
    fn protocol(&self) -> &'static str;
    fn function(self: Arc<Self>) -> Arc<dyn Function>;
}

/// `motion` in the frame SDL defines for game controllers, which PlayStation pads report
/// raw (SDL_sensor.h; hid-playstation passes the axes through): x to the right, y up out of
/// the face, z toward the player; acceleration in g as the reaction to gravity (lying face up
/// reads +1 on y), rotation in degrees a second. Agent-hardware's [`Motion`] is the sensor
/// hub's frame (y toward the far edge, z out of the face, the pull of gravity), so y and z
/// swap and the acceleration changes sign.
pub fn controller_frame(motion: &Motion) -> ([f32; 3], [f32; 3]) {
    let [ax, ay, az] = motion.accel.map(|v| v / G);
    let [gx, gy, gz] = motion.gyro;
    ([-ax, -az, ay], [gx, gz, -gy])
}

/// `motion` in the axes the Switch 2 Pro and the Steam Controller report raw, which are the
/// sensor hub's: acceleration in g, as the reaction to gravity (lying face up reads +1 on z),
/// and rotation in degrees a second. SDL's drivers for both turn it into its own frame as
/// [`controller_frame`] does.
pub fn sensor_frame(motion: &Motion) -> ([f32; 3], [f32; 3]) {
    (motion.accel.map(|v| -v / G), motion.gyro)
}

/// `a` and `b`, 12 bits each, in three bytes, as Nintendo's controllers pack their sticks.
pub fn pack_12_bits(a: u16, b: u16) -> [u8; 3] {
    [
        a as u8,
        ((a >> 8) as u8 & 0x0F) | ((b as u8 & 0x0F) << 4),
        (b >> 4) as u8,
    ]
}

/// A streaming pad's state, and the states still waiting for their turn in the stream. Each
/// goes out in a report of its own, so a tap shorter than the gap between reports is still
/// seen.
pub struct Changes<T> {
    now: T,
    waiting: VecDeque<T>,
}

impl<T: Clone> Changes<T> {
    /// Past this many waiting, the oldest go.
    const MAX: usize = 32;

    pub fn new(now: T) -> Self {
        Changes {
            now,
            waiting: VecDeque::new(),
        }
    }

    pub fn now(&self) -> &T {
        &self.now
    }

    /// `next` is the state now. It waits for a report of its own if the stream is `running`.
    pub fn push(&mut self, next: T, running: bool) {
        if running {
            if self.waiting.len() >= Self::MAX {
                self.waiting.pop_front();
            }
            self.waiting.push_back(next.clone());
        }
        self.now = next;
    }

    /// The state for the stream's next report: the oldest waiting, or the one now.
    pub fn take(&mut self) -> T {
        self.waiting.pop_front().unwrap_or_else(|| self.now.clone())
    }
}

/// `v` scaled to a signed 16-bit field, saturating as a sensor at full scale does.
pub fn saturate(v: f32) -> i16 {
    v.round().clamp(i16::MIN as f32, i16::MAX as f32) as i16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pad_face_up_feels_gravity_up_its_y() {
        let (accel, gyro) = controller_frame(&Motion {
            accel: [0.0, 0.0, -G],
            gyro: [10.0, 20.0, 30.0],
        });
        assert_eq!(accel, [0.0, 1.0, 0.0]);
        assert_eq!(gyro, [10.0, 30.0, -20.0]);
    }
}
