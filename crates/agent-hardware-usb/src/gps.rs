//! A GPS receiver: a USB serial port (CDC-ACM, as u-blox and most USB receivers are) that
//! writes NMEA 0183 sentences once a second, as gpsd, navigation software and GNSS tools
//! expect. The agent sets the fix and route; the receiver works out where it is each second.
//!
//! Each epoch is RMC, GGA, GSA, GSV (the satellites in view) and VTG, in that order, all with
//! talker GP. Sentence layouts are NMEA 0183 v3.01's, with the mode indicator fields that
//! version added; a fix-less epoch keeps every sentence with its data fields empty.

use crate::cdc::CdcAcm;
use crate::descriptors::Identity;
use agent_hardware_core::{travel, Fix, GpsState};
use serde_json::{json, Value};
use std::fmt::Write as _;
use std::sync::{Arc, Mutex, MutexGuard};
use web_time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// One epoch a second: the default output rate of consumer receivers.
pub const EPOCH: Duration = Duration::from_secs(1);
/// Metres a second in a knot (international nautical mile, 1852 m, an hour).
const KNOT: f64 = 1852.0 / 3600.0;

struct Track {
    state: GpsState,
    /// When the receiver set off along the route.
    since: Instant,
    epochs: u64,
}

pub struct GpsDevice {
    port: Arc<CdcAcm>,
    track: Mutex<Track>,
}

impl GpsDevice {
    pub fn new(identity: Identity) -> Arc<Self> {
        let gps = Arc::new(GpsDevice {
            port: CdcAcm::new(identity),
            track: Mutex::new(Track {
                state: GpsState {
                    fix: None,
                    route: Vec::new(),
                },
                since: Instant::now(),
                epochs: 0,
            }),
        });
        // A web page has no threads: there agent-hardware-wasm calls `epoch` each second.
        #[cfg(not(target_arch = "wasm32"))]
        {
            let weak = Arc::downgrade(&gps);
            std::thread::Builder::new()
                .name("gps".into())
                .spawn(move || run(weak))
                .expect("spawning the GPS thread");
        }
        gps
    }

    pub fn port(&self) -> &Arc<CdcAcm> {
        &self.port
    }

    pub fn identity(&self) -> &Identity {
        self.port.identity()
    }

    fn lock(&self) -> MutexGuard<'_, Track> {
        self.track.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Report this fix and route from the next epoch on; a route starts now.
    pub fn follow(&self, state: &GpsState) {
        let mut t = self.lock();
        t.state = state.clone();
        t.since = Instant::now();
    }

    /// Where the receiver is now, and whether it has reached the end of its route.
    pub fn now(&self) -> (Option<Fix>, bool) {
        let t = self.lock();
        match &t.state.fix {
            Some(fix) => {
                let (at, arrived) = travel(fix, &t.state.route, t.since.elapsed().as_secs_f64());
                (Some(at), arrived)
            }
            None => (None, false),
        }
    }

    pub fn view(&self) -> Value {
        let serial = self.port.view();
        let (fix, arrived) = self.now();
        // As a receiver reports them: about a centimetre, a tenth of a degree, a centimetre a second.
        let round = |v: f64, places: i32| (v * 10f64.powi(places)).round() / 10f64.powi(places);
        let fix = fix.map(|f| Fix {
            lat: round(f.lat, 7),
            lon: round(f.lon, 7),
            speed: round(f.speed, 2),
            heading: f.heading.map(|h| round(h, 1)),
            ..f
        });
        let mut v = json!({
            "configured": serial.configured,
            "open": serial.dtr,
            "line": serial.line.summary(),
            "epochs": self.lock().epochs,
            "delivered": serial.delivered,
            "position": fix,
        });
        if !self.lock().state.route.is_empty() {
            v["arrived"] = json!(arrived);
        }
        v
    }

    /// Write one epoch's sentences. What the host has not read of the last epoch is dropped
    /// first: with no program reading the port, the newest position is the one to keep, as a
    /// receiver's small output buffer overflows the old.
    pub fn epoch(&self, now: SystemTime) {
        let (fix, _) = self.now();
        let text = sentences(fix.as_ref(), now);
        self.port.replace_pending(text.as_bytes());
        self.lock().epochs += 1;
    }
}

/// Write an epoch at the top of each second until the device is gone.
#[cfg(not(target_arch = "wasm32"))]
fn run(gps: std::sync::Weak<GpsDevice>) {
    loop {
        let now = SystemTime::now();
        let into = now
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .subsec_nanos();
        std::thread::sleep(EPOCH.saturating_sub(Duration::from_nanos(into as u64)));
        let Some(gps) = gps.upgrade() else { return };
        gps.epoch(SystemTime::now());
    }
}

/// `$<body>*<checksum>\r\n`: the checksum is the XOR of every byte between `$` and `*`
/// (NMEA 0183 §5.2.1), two upper-case hex digits.
pub fn sentence(body: &str) -> String {
    let sum = body.bytes().fold(0u8, |a, b| a ^ b);
    format!("${body}*{sum:02X}\r\n")
}

/// `ddmm.mmmmm,N` or `dddmm.mmmmm,E`: degrees, then minutes to five places (about 2 cm).
fn angle(value: f64, degree_digits: usize, positive: char, negative: char) -> String {
    let hemisphere = if value < 0.0 { negative } else { positive };
    let v = value.abs();
    let mut degrees = v.trunc();
    let mut minutes = ((v - degrees) * 60.0 * 1e5).round() / 1e5;
    if minutes >= 60.0 {
        degrees += 1.0;
        minutes -= 60.0;
    }
    format!(
        "{:0width$}{:08.5},{hemisphere}",
        degrees as u32,
        minutes,
        width = degree_digits
    )
}

/// The UTC time and date fields: `hhmmss.ss` and `ddmmyy`.
fn utc(now: SystemTime) -> (String, String) {
    let since = now.duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = since.as_secs();
    let (days, rest) = ((secs / 86_400) as i64, secs % 86_400);
    let (y, m, d) = civil(days);
    let time = format!(
        "{:02}{:02}{:02}.{:02}",
        rest / 3600,
        rest / 60 % 60,
        rest % 60,
        since.subsec_millis() / 10
    );
    (time, format!("{d:02}{m:02}{:02}", y % 100))
}

/// Year, month and day of a day count since 1970-01-01 (proleptic Gregorian; H. Hinnant,
/// "chrono-Compatible Low-Level Date Algorithms", civil_from_days).
pub(crate) fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// The satellites in view: GPS PRNs 1..=n spread around the sky, all used in the fix.
fn satellites(n: u8) -> Vec<(u8, u8, u16, u8)> {
    (0..n)
        .map(|i| {
            (
                i + 1,
                (15 + (i as u16 * 53) % 70) as u8,
                (i as u16 * 137 + 20) % 360,
                32 + (i * 7) % 15,
            )
        })
        .collect()
}

/// One epoch: RMC, GGA, GSA, GSV and VTG.
pub fn sentences(fix: Option<&Fix>, now: SystemTime) -> String {
    let (time, date) = utc(now);
    let mut out = String::new();
    match fix {
        Some(f) => {
            let at = format!(
                "{},{}",
                angle(f.lat, 2, 'N', 'S'),
                angle(f.lon, 3, 'E', 'W')
            );
            let knots = f.speed / KNOT;
            let course = f.heading.map(|h| format!("{h:.1}")).unwrap_or_default();
            // Mode A, autonomous: a fix from the satellites alone.
            out += &sentence(&format!(
                "GPRMC,{time},A,{at},{knots:.2},{course},{date},,,A"
            ));
            // Quality 1 (GPS fix); geoid separation left empty, so altitude is above the
            // ellipsoid's stand-in, mean sea level, as the agent gave it.
            out += &sentence(&format!(
                "GPGGA,{time},{at},1,{:02},{:.1},{:.1},M,,M,,",
                f.satellites, f.hdop, f.alt
            ));
            let sats = satellites(f.satellites);
            let mut used: Vec<String> = sats.iter().map(|s| format!("{:02}", s.0)).collect();
            used.resize(12, String::new());
            // Mode 3 (3D fix); VDOP and PDOP from HDOP by the usual ratio for a sky this open.
            let (vdop, pdop) = (
                f.hdop * 1.5,
                (f.hdop.powi(2) + (f.hdop * 1.5).powi(2)).sqrt(),
            );
            out += &sentence(&format!(
                "GPGSA,A,3,{},{pdop:.1},{:.1},{vdop:.1}",
                used.join(","),
                f.hdop
            ));
            gsv(&mut out, &sats);
            out += &sentence(&format!(
                "GPVTG,{course},T,,M,{knots:.2},N,{:.2},K,A",
                f.speed * 3.6
            ));
        }
        None => {
            // Status V and mode N: no valid fix.
            out += &sentence(&format!("GPRMC,{time},V,,,,,,,{date},,,N"));
            out += &sentence(&format!("GPGGA,{time},,,,,0,00,99.9,,M,,M,,"));
            out += &sentence(&format!("GPGSA,A,1,{}99.9,99.9,99.9", ",".repeat(12)));
            gsv(&mut out, &[]);
            out += &sentence("GPVTG,,T,,M,,N,,K,N");
        }
    }
    out
}

/// GSV: four satellites a sentence; with none in view, one sentence saying so.
fn gsv(out: &mut String, sats: &[(u8, u8, u16, u8)]) {
    let total = sats.len().div_ceil(4).max(1);
    for (n, chunk) in sats
        .chunks(4)
        .map(Some)
        .chain((sats.is_empty()).then_some(None))
        .enumerate()
    {
        let mut body = format!("GPGSV,{total},{},{:02}", n + 1, sats.len());
        for (prn, elevation, azimuth, snr) in chunk.unwrap_or_default() {
            let _ = write!(body, ",{prn:02},{elevation:02},{azimuth:03},{snr:02}");
        }
        *out += &sentence(&body);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksums_and_fields() {
        // NMEA 0183's own GGA example.
        assert_eq!(
            sentence("GPGGA,123519,4807.038,N,01131.000,E,1,08,0.9,545.4,M,46.9,M,,"),
            "$GPGGA,123519,4807.038,N,01131.000,E,1,08,0.9,545.4,M,46.9,M,,*47\r\n"
        );
        assert_eq!(angle(48.1173, 2, 'N', 'S'), "4807.03800,N");
        assert_eq!(angle(-0.5, 3, 'E', 'W'), "00030.00000,W");
        assert_eq!(
            angle(11.99999999999, 3, 'E', 'W'),
            "01200.00000,E",
            "minutes that round to 60 carry"
        );
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(19_723), (2024, 1, 1));
        assert_eq!(civil(19_782), (2024, 2, 29));
    }

    #[test]
    fn an_epoch_with_and_without_a_fix() {
        let at = UNIX_EPOCH + Duration::from_millis(1_704_067_200_250); // 2024-01-01 00:00:00.25
        let fix = Fix {
            speed: 10.0,
            heading: Some(90.0),
            ..Fix::at([51.5, -0.125])
        };
        let text = sentences(Some(&fix), at);
        let lines: Vec<&str> = text.lines().collect();
        assert!(
            lines[0].starts_with(
                "$GPRMC,000000.25,A,5130.00000,N,00007.50000,W,19.44,90.0,010124,,,A*"
            ),
            "{}",
            lines[0]
        );
        assert!(
            lines[1].starts_with("$GPGGA,000000.25,5130.00000,N,00007.50000,W,1,09,0.9,0.0,M"),
            "{}",
            lines[1]
        );
        assert!(
            lines[2].starts_with("$GPGSA,A,3,01,02,03,04,05,06,07,08,09,,,,"),
            "{}",
            lines[2]
        );
        assert_eq!(
            lines.iter().filter(|l| l.starts_with("$GPGSV,3,")).count(),
            3,
            "nine satellites, four a sentence"
        );
        assert!(lines
            .last()
            .unwrap()
            .starts_with("$GPVTG,90.0,T,,M,19.44,N,36.00,K,A*"));
        // Every sentence checks out.
        for l in &lines {
            let (body, sum) = l[1..].split_once('*').unwrap();
            assert_eq!(
                u8::from_str_radix(sum, 16).unwrap(),
                body.bytes().fold(0, |a, b| a ^ b)
            );
        }
        let lost = sentences(None, at);
        assert!(lost.starts_with("$GPRMC,000000.25,V,,,,,,,010124,,,N*"));
        assert!(lost.contains("$GPGSV,1,1,00*"));
    }
}
