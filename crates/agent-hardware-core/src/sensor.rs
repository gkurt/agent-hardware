//! Motion and environment sensors: what an accelerometer, gyroscope, magnetometer and
//! ambient light sensor read.
//!
//! Axes and signs are the HID sensor convention (HID Usage Tables, Sensors page; Windows
//! uses it unchanged): x to the right of the screen, y toward its top, z out of its face, and
//! the accelerometer reports the pull of gravity, so a device lying face up reads z = -1 g.

use crate::{Error, Result};
use serde::Serialize;

/// Standard gravity, m/s² (CGPM 1901).
pub const G: f32 = 9.806_65;

/// The sensors one sensor hub carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Sensor {
    /// m/s² on x, y, z.
    Accel,
    /// Degrees a second about x, y, z.
    Gyro,
    /// Magnetic field, microtesla on x, y, z.
    Magnet,
    /// Ambient light, lux.
    Light,
}

impl Sensor {
    pub const ALL: &'static [Sensor] =
        &[Sensor::Accel, Sensor::Gyro, Sensor::Magnet, Sensor::Light];

    pub fn name(self) -> &'static str {
        match self {
            Sensor::Accel => "accel",
            Sensor::Gyro => "gyro",
            Sensor::Magnet => "magnet",
            Sensor::Light => "light",
        }
    }

    pub fn parse(input: &str) -> Result<Sensor> {
        match input.trim().to_ascii_lowercase().as_str() {
            "accel" | "accelerometer" | "acceleration" => Ok(Sensor::Accel),
            "gyro" | "gyroscope" | "gyrometer" => Ok(Sensor::Gyro),
            "magnet" | "magnetometer" | "compass" | "mag" => Ok(Sensor::Magnet),
            "light" | "als" | "lux" | "ambient-light" => Ok(Sensor::Light),
            other => Err(Error::invalid(format!("unknown sensor '{other}'"))
                .with_details(serde_json::json!({ "valid": Sensor::ALL.iter().map(|s| s.name()).collect::<Vec<_>>() }))),
        }
    }

    /// The most a reading may be, in the sensor's units: the full scale of common parts
    /// (±16 g, ±2000 °/s, ±4900 µT), and full sunlight with room to spare.
    pub fn limit(self) -> f32 {
        match self {
            Sensor::Accel => 16.0 * G,
            Sensor::Gyro => 2000.0,
            Sensor::Magnet => 4900.0,
            Sensor::Light => 200_000.0,
        }
    }
}

/// What every sensor reads now.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Readings {
    #[serde(serialize_with = "rounded3")]
    pub accel: [f32; 3],
    #[serde(serialize_with = "rounded3")]
    pub gyro: [f32; 3],
    #[serde(serialize_with = "rounded3")]
    pub magnet: [f32; 3],
    #[serde(serialize_with = "crate::input::serialize_f32")]
    pub light: f32,
}

impl Default for Readings {
    /// At rest face up on a desk, top edge to magnetic north, in mid-latitude Earth field
    /// (about 20 µT north and 44 µT down), under office lighting.
    fn default() -> Self {
        Readings {
            accel: [0.0, 0.0, -G],
            gyro: [0.0; 3],
            magnet: [0.0, 20.0, -44.0],
            light: 320.0,
        }
    }
}

fn rounded3<S: serde::Serializer>(v: &[f32; 3], s: S) -> std::result::Result<S::Ok, S::Error> {
    serde::Serialize::serialize(&v.map(crate::rounded), s)
}

/// Gravity in each named pose, m/s²: the direction "down" points in device axes.
pub const POSES: &[(&str, [f32; 3])] = &[
    ("flat", [0.0, 0.0, -G]),
    ("face-down", [0.0, 0.0, G]),
    ("portrait", [0.0, -G, 0.0]),
    ("portrait-flipped", [0.0, G, 0.0]),
    // Turned a quarter counterclockwise: the left edge down.
    ("landscape-left", [-G, 0.0, 0.0]),
    // Turned a quarter clockwise: the right edge down.
    ("landscape-right", [G, 0.0, 0.0]),
];

impl Readings {
    /// Set one sensor from the agent's values: three numbers for a 3-axis sensor (or a pose
    /// name for the accelerometer), one for light.
    pub fn set(&mut self, sensor: Sensor, values: &[String]) -> Result<()> {
        let joined = values.join(",");
        let numbers: Vec<&str> = joined
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        let parse = |s: &str| {
            s.parse::<f32>()
                .map_err(|_| Error::invalid(format!("'{s}' is not a number")))
        };
        let limit = sensor.limit();
        let check = |v: f32| {
            if v.is_finite() && v.abs() <= limit {
                Ok(v)
            } else {
                Err(Error::invalid(format!(
                    "{v} is outside ±{limit} for the {}",
                    sensor.name()
                )))
            }
        };
        match sensor {
            Sensor::Light => {
                let [one] = numbers.as_slice() else {
                    return Err(Error::invalid("light takes one value, in lux"));
                };
                let lux = check(parse(one)?)?;
                if lux < 0.0 {
                    return Err(Error::invalid("light is 0 lux or more"));
                }
                self.light = lux;
            }
            Sensor::Accel | Sensor::Gyro | Sensor::Magnet => {
                let xyz = if let (Sensor::Accel, [name]) = (sensor, numbers.as_slice()) {
                    if let Some((_, g)) = POSES.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)) {
                        *g
                    } else {
                        return Err(Error::invalid(format!("'{name}' is neither x,y,z nor a pose"))
                            .with_details(serde_json::json!({ "poses": POSES.iter().map(|(n, _)| *n).collect::<Vec<_>>() })));
                    }
                } else {
                    let [x, y, z] = numbers.as_slice() else {
                        return Err(Error::invalid(format!(
                            "the {} takes three values: x y z (or x,y,z)",
                            sensor.name()
                        )));
                    };
                    [check(parse(x)?)?, check(parse(y)?)?, check(parse(z)?)?]
                };
                match sensor {
                    Sensor::Accel => self.accel = xyz,
                    Sensor::Gyro => self.gyro = xyz,
                    Sensor::Magnet => self.magnet = xyz,
                    Sensor::Light => unreachable!("handled above"),
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &[&str]) -> Vec<String> {
        s.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn sets_sensors() {
        let mut r = Readings::default();
        r.set(Sensor::Accel, &args(&["portrait"])).unwrap();
        assert_eq!(r.accel, [0.0, -G, 0.0]);
        r.set(Sensor::Accel, &args(&["1", "-2", "3.5"])).unwrap();
        assert_eq!(r.accel, [1.0, -2.0, 3.5]);
        r.set(Sensor::Gyro, &args(&["0,90,0"])).unwrap();
        assert_eq!(r.gyro, [0.0, 90.0, 0.0]);
        r.set(Sensor::Light, &args(&["1000"])).unwrap();
        assert_eq!(r.light, 1000.0);
        assert!(r.set(Sensor::Light, &args(&["-1"])).is_err());
        assert!(r.set(Sensor::Gyro, &args(&["1", "2"])).is_err());
        assert!(
            r.set(Sensor::Gyro, &args(&["portrait"])).is_err(),
            "poses are for the accelerometer"
        );
        assert!(
            r.set(Sensor::Accel, &args(&["0", "0", "1000"])).is_err(),
            "past 16 g"
        );
        assert!(r.set(Sensor::Accel, &args(&["sideways"])).is_err());
        assert_eq!(Sensor::parse("compass").unwrap(), Sensor::Magnet);
    }
}
