//! Displays: a monitor the OS extends its desktop onto. The agent picks the monitor's native
//! mode at plug time; the OS picks the mode it drives and draws the pixels, which the device
//! keeps, so the agent sees exactly what the OS sent to the screen.

use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// A monitor's native resolution and refresh rate: what it offers the OS as its preferred mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayMode {
    pub width: u32,
    pub height: u32,
    /// Hz.
    pub refresh: u32,
}

impl Default for DisplayMode {
    fn default() -> Self {
        DisplayMode {
            width: 1920,
            height: 1080,
            refresh: 60,
        }
    }
}

impl DisplayMode {
    /// Parse `1920x1080` and a refresh rate.
    pub fn parse(size: Option<&str>, refresh: Option<u32>) -> Result<Self> {
        let mut m = DisplayMode::default();
        if let Some(size) = size {
            let (w, h) = size
                .to_ascii_lowercase()
                .split_once('x')
                .and_then(|(w, h)| {
                    Some((w.trim().parse::<u32>().ok()?, h.trim().parse::<u32>().ok()?))
                })
                .ok_or_else(|| Error::invalid(format!("size '{size}' is not WIDTHxHEIGHT")))?;
            (m.width, m.height) = (w, h);
        }
        if let Some(r) = refresh {
            m.refresh = r;
        }
        // 4K is the most an EDID's detailed timing describes (4095 pixels a side), and what a
        // compositor still updates briskly over USB; 640x480 is VGA, the least any OS assumes.
        if !(640..=3840).contains(&m.width) || !(480..=2160).contains(&m.height) || m.width % 2 != 0
        {
            return Err(Error::invalid(
                "display size must be 640x480 to 3840x2160, with an even width",
            ));
        }
        if !(24..=120).contains(&m.refresh) {
            return Err(Error::invalid("display refresh must be 24 to 120 Hz"));
        }
        Ok(m)
    }

    pub fn name(&self) -> String {
        format!("{}x{}@{}", self.width, self.height, self.refresh)
    }
}

/// What a display shows: the picture the OS last sent, as 8-bit RGB rows.
#[derive(Debug, Clone)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    /// `width * height * 3` bytes, red, green, blue.
    pub rgb: Vec<u8>,
    /// Screen updates the OS has sent since the mode was set.
    pub updates: u64,
    /// Time since the last update, `None` before the first.
    pub since_update: Option<Duration>,
    /// What the last update covered: x, y, width, height.
    pub last_rect: Option<[u32; 4]>,
    /// Whether the OS has the display turned on (not blanked or in power saving).
    pub on: bool,
}

/// A device the OS draws on: a monitor.
pub trait Monitor: Send + Sync {
    /// The picture now, or `None` while the OS has set no mode (it has not taken the display
    /// into use, or has turned it off as a monitor it does not use).
    fn picture(&self) -> Option<Picture>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_parse_with_limits() {
        assert_eq!(
            DisplayMode::parse(None, None).unwrap(),
            DisplayMode {
                width: 1920,
                height: 1080,
                refresh: 60
            }
        );
        assert_eq!(
            DisplayMode::parse(Some("1280x800"), Some(75))
                .unwrap()
                .name(),
            "1280x800@75"
        );
        for (size, refresh) in [
            (Some("4096x2160"), None),
            (Some("800"), None),
            (Some("1365x768"), None),
            (None, Some(200)),
        ] {
            assert!(
                DisplayMode::parse(size, refresh).is_err(),
                "{size:?} {refresh:?}"
            );
        }
    }
}
