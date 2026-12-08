//! Batteries: how full, and whether the charger is plugged in.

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
        BatteryState { level: 100, plugged: true, charging: false, minutes: FULL_RUNTIME_MIN }
    }
}

impl BatteryState {
    /// The state after the agent's change. Unset values follow from the rest: charging while
    /// plugged in below full, and time left in proportion to the charge.
    pub fn with(self, level: Option<f32>, plugged: Option<bool>, charging: Option<bool>, minutes: Option<u32>) -> Result<BatteryState> {
        let level = match level {
            Some(l) if !l.is_finite() || !(0.0..=100.0).contains(&l) => {
                return Err(Error::invalid(format!("level {l} is outside 0..100 percent")))
            }
            Some(l) => l.round() as u8,
            None => self.level,
        };
        let plugged = plugged.unwrap_or(self.plugged);
        let charging = charging.unwrap_or(plugged && level < 100);
        if charging && !plugged {
            return Err(Error::invalid("a battery charges only while plugged in"));
        }
        if let Some(m) = minutes {
            if m > 100 * FULL_RUNTIME_MIN {
                return Err(Error::invalid(format!("--minutes is at most {}", 100 * FULL_RUNTIME_MIN)));
            }
        }
        let minutes = minutes.unwrap_or(FULL_RUNTIME_MIN * level as u32 / 100);
        Ok(BatteryState { level, plugged, charging, minutes })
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
        let windows = CriticalPolicy { level: 5, minutes: None, action: "hibernate".into(), source: "power plan".into() };
        let full = BatteryState::default();
        assert!(!windows.trips(&full.with(Some(6.0), Some(false), None, None).unwrap()));
        assert!(windows.trips(&full.with(Some(5.0), Some(false), None, None).unwrap()), "at the level");
        assert!(!windows.trips(&full.with(Some(1.0), Some(true), None, None).unwrap()), "on the charger");
        let by_time = CriticalPolicy { level: 0, minutes: Some(2), ..windows };
        assert!(by_time.trips(&full.with(Some(40.0), Some(false), None, Some(2)).unwrap()));
        assert!(!by_time.trips(&full.with(Some(1.0), Some(false), None, Some(3)).unwrap()), "time, not percent");
    }

    #[test]
    fn derives_what_is_left_out() {
        let full = BatteryState::default();
        let low = full.with(Some(15.0), Some(false), None, None).unwrap();
        assert_eq!(low, BatteryState { level: 15, plugged: false, charging: false, minutes: 90 });
        let charging = low.with(None, Some(true), None, None).unwrap();
        assert!(charging.charging && charging.level == 15);
        let held = charging.with(None, None, Some(false), Some(30)).unwrap();
        assert!(!held.charging && held.minutes == 30);
        assert!(low.with(None, None, Some(true), None).is_err(), "charging on battery");
        assert!(full.with(Some(101.0), None, None, None).is_err());
    }
}
