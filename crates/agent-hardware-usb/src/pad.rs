//! What a game controller's own protocol shares, whichever controller it is: the Xbox 360
//! pad ([`crate::xbox`]), the Xbox One/Series GIP pad ([`crate::gip`]), the DualSense and
//! DualShock 4 ([`crate::playstation`]) and the Switch Pro Controller ([`crate::switch`]).
//! Each sends the pad's whole state in every input report, and takes rumble and lights from
//! the host.

use crate::descriptors::Identity;
use crate::Function;
use agent_hardware_core::{Motion, State, G};
use serde_json::Value;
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

/// A Bluetooth address for a controller that reports one (a PlayStation pad's pairing report,
/// a Switch pad's device info), made from its serial: the same device gets the same address
/// each time, and two devices different ones, as drivers refuse a second pad with an address
/// they already have (hid-playstation's `ps_devices_list_add`). Byte 0 is the first octet
/// printed; it is locally administered and unicast (IEEE 802 §8.2.2: bit 1 set, bit 0 clear).
pub fn bluetooth_address(serial: &str) -> [u8; 6] {
    // FNV-1a, 64-bit: stable across builds and platforms, unlike std's hasher.
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in serial.bytes() {
        h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    let b = h.to_be_bytes();
    [(b[0] & 0xFC) | 0x02, b[1], b[2], b[3], b[4], b[5]]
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

/// `v` scaled to a signed 16-bit field, saturating as a sensor at full scale does.
pub fn saturate(v: f32) -> i16 {
    v.round().clamp(i16::MIN as f32, i16::MAX as f32) as i16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_are_stable_local_and_distinct() {
        let a = bluetooth_address("AH0001-pad1");
        assert_eq!(a, bluetooth_address("AH0001-pad1"));
        assert_ne!(a, bluetooth_address("AH0001-pad2"));
        assert_eq!(a[0] & 0x03, 0x02, "locally administered, unicast");
    }

    #[test]
    fn a_pad_face_up_feels_gravity_up_its_y() {
        let (accel, gyro) = controller_frame(&Motion { accel: [0.0, 0.0, -G], gyro: [10.0, 20.0, 30.0] });
        assert_eq!(accel, [0.0, 1.0, 0.0]);
        assert_eq!(gyro, [10.0, 30.0, -20.0]);
    }
}
