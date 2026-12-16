//! Batteries: how full, and whether the charger is plugged in. A `battery` device is the
//! host's own battery ([`BatteryState`]); a peripheral that runs on a battery of its own, such
//! as a wireless gamepad, carries a [`PeripheralBattery`] in its state instead.

use crate::{Error, Result};
use serde::Serialize;

/// Minutes a full battery runs, for the time left when the agent gives none: ten hours, a
/// laptop's usual claim.
pub const FULL_RUNTIME_MIN: u32 = 600;

/// The battery as the agent set it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct BatteryState {
    /// Charge, percent of full.
    pub level: u8,
    /// The charger (AC power) is connected.
    pub plugged: bool,
    /// The battery is taking charge: plugged in and not full, unless set otherwise.
    pub charging: bool,
    /// Minutes the charge lasts at the current draw.
    pub minutes: u32,
}

impl Default for BatteryState {
    /// Full and on the charger: the state that changes nothing about how the OS behaves.
    fn default() -> Self {
        BatteryState {
            level: 100,
            plugged: true,
            charging: false,
            minutes: FULL_RUNTIME_MIN,
        }
    }
}

impl BatteryState {
    /// The state after the agent's change. Unset values follow from the rest: charging while
    /// plugged in below full, and time left in proportion to the charge.
    pub fn with(
        self,
        level: Option<f32>,
        plugged: Option<bool>,
        charging: Option<bool>,
        minutes: Option<u32>,
    ) -> Result<BatteryState> {
        let (level, plugged, charging) =
            charge(self.level, self.plugged, level, plugged, charging)?;
        if let Some(m) = minutes {
            if m > 100 * FULL_RUNTIME_MIN {
                return Err(Error::invalid(format!(
                    "--minutes is at most {}",
                    100 * FULL_RUNTIME_MIN
                )));
            }
        }
        let minutes = minutes.unwrap_or(FULL_RUNTIME_MIN * level as u32 / 100);
        Ok(BatteryState {
            level,
            plugged,
            charging,
            minutes,
        })
    }
}

/// The level, charger and charging state after a change, the same way for every battery:
/// charging follows (plugged in and not full) unless the agent sets it.
fn charge(
    was_level: u8,
    was_plugged: bool,
    level: Option<f32>,
    plugged: Option<bool>,
    charging: Option<bool>,
) -> Result<(u8, bool, bool)> {
    let level = match level {
        Some(l) if !l.is_finite() || !(0.0..=100.0).contains(&l) => {
            return Err(Error::invalid(format!(
                "level {l} is outside 0..100 percent"
            )))
        }
        Some(l) => l.round() as u8,
        None => was_level,
    };
    let plugged = plugged.unwrap_or(was_plugged);
    let charging = charging.unwrap_or(plugged && level < 100);
    if charging && !plugged {
        return Err(Error::invalid("a battery charges only while plugged in"));
    }
    Ok((level, plugged, charging))
}

/// The battery inside a peripheral (`plug gamepad --battery`): the device's own charge, which
/// the OS shows beside the device and never acts on, unlike the host's battery. It goes to the
/// host as a HID report: Battery Strength (HID Usage Tables 1.5, Generic Device Controls page
/// 0x06, usage 0x20) and Charging (Battery System page 0x85, usage 0x44). Linux turns these
/// into a `power_supply` of scope Device; it has no field for the cable, so `plugged` reaches
/// the host only through `charging`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PeripheralBattery {
    /// Charge, percent of full.
    pub level: u8,
    /// Its charging cable or dock is connected.
    pub plugged: bool,
    /// The battery is taking charge: plugged in and not full, unless set otherwise.
    pub charging: bool,
}

impl Default for PeripheralBattery {
    /// Full and off the cable: a wireless device just taken off its charger.
    fn default() -> Self {
        PeripheralBattery {
            level: 100,
            plugged: false,
            charging: false,
        }
    }
}

impl PeripheralBattery {
    /// The state after the agent's change, derived as [`BatteryState::with`] derives it.
    pub fn with(
        self,
        level: Option<f32>,
        plugged: Option<bool>,
        charging: Option<bool>,
    ) -> Result<PeripheralBattery> {
        let (level, plugged, charging) =
            charge(self.level, self.plugged, level, plugged, charging)?;
        Ok(PeripheralBattery {
            level,
            plugged,
            charging,
        })
    }
}

/// What this computer's OS does to itself when its battery runs out, from its power
/// settings: a battery the agent plugs into this computer is its battery too.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CriticalPolicy {
    /// On battery at or under this percent, the OS acts.
    pub level: u8,
    /// Or, when the OS goes by time left instead (UPower's `UsePercentageForPolicy=false`), at
    /// or under this many minutes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub minutes: Option<u32>,
    /// What it does: `sleep`, `hibernate`, `hybrid-sleep`, `shut down`.
    pub action: String,
    /// Where the setting lives, so the user can find it.
    pub source: String,
}

impl CriticalPolicy {
    /// Whether the OS takes its action with the battery in `state`. On the charger it does
    /// not: it acts only on battery power.
    pub fn trips(&self, state: &BatteryState) -> bool {
        !state.plugged
            && match self.minutes {
                Some(m) => state.minutes <= m,
                None => state.level <= self.level,
            }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_critical_level_trips_only_on_battery() {
        let windows = CriticalPolicy {
            level: 5,
            minutes: None,
            action: "hibernate".into(),
            source: "power plan".into(),
        };
        let full = BatteryState::default();
        assert!(!windows.trips(&full.with(Some(6.0), Some(false), None, None).unwrap()));
        assert!(
            windows.trips(&full.with(Some(5.0), Some(false), None, None).unwrap()),
            "at the level"
        );
        assert!(
            !windows.trips(&full.with(Some(1.0), Some(true), None, None).unwrap()),
            "on the charger"
        );
        let by_time = CriticalPolicy {
            level: 0,
            minutes: Some(2),
            ..windows
        };
        assert!(by_time.trips(&full.with(Some(40.0), Some(false), None, Some(2)).unwrap()));
        assert!(
            !by_time.trips(&full.with(Some(1.0), Some(false), None, Some(3)).unwrap()),
            "time, not percent"
        );
    }

    #[test]
    fn derives_what_is_left_out() {
        let full = BatteryState::default();
        let low = full.with(Some(15.0), Some(false), None, None).unwrap();
        assert_eq!(
            low,
            BatteryState {
                level: 15,
                plugged: false,
                charging: false,
                minutes: 90
            }
        );
        let charging = low.with(None, Some(true), None, None).unwrap();
        assert!(charging.charging && charging.level == 15);
        let held = charging.with(None, None, Some(false), Some(30)).unwrap();
        assert!(!held.charging && held.minutes == 30);
        assert!(
            low.with(None, None, Some(true), None).is_err(),
            "charging on battery"
        );
        assert!(full.with(Some(101.0), None, None, None).is_err());
    }

    #[test]
    fn a_peripheral_battery_derives_charging_the_same_way() {
        let off = PeripheralBattery::default();
        let low = off.with(Some(20.0), None, None).unwrap();
        assert_eq!(
            low,
            PeripheralBattery {
                level: 20,
                plugged: false,
                charging: false
            }
        );
        assert!(
            low.with(None, Some(true), None).unwrap().charging,
            "on the cable below full"
        );
        assert!(
            !off.with(None, Some(true), None).unwrap().charging,
            "full on the cable"
        );
        assert!(
            low.with(None, None, Some(true)).is_err(),
            "charging off the cable"
        );
    }
}
