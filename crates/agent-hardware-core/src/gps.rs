//! GPS receivers: where the receiver is, and where it is going.
//!
//! The agent puts the receiver somewhere (a fix) and optionally sends it along a route at a
//! speed; the device works out its position each second and reports it as a receiver does.

use crate::{Error, Result};
use serde::Serialize;

/// Latitude and longitude in degrees (WGS 84): north and east positive.
pub type Coord = [f64; 2];

/// The most points one route takes.
pub const MAX_ROUTE: usize = 1000;

/// What the receiver reports while it has a fix.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Fix {
    pub lat: f64,
    pub lon: f64,
    /// Metres above mean sea level.
    pub alt: f64,
    /// Ground speed, metres a second.
    pub speed: f64,
    /// Course over ground, degrees clockwise from true north; `None` when it is not moving
    /// along a route and none was given (a receiver leaves the field empty).
    pub heading: Option<f64>,
    /// Satellites used in the fix.
    pub satellites: u8,
    /// Horizontal dilution of precision: about 1 for a good fix, 5 and above for a poor one.
    pub hdop: f64,
}

impl Fix {
    /// A fix at `at` with a good, stationary signal.
    pub fn at(at: Coord) -> Fix {
        Fix {
            lat: at[0],
            lon: at[1],
            alt: 0.0,
            speed: 0.0,
            heading: None,
            satellites: 9,
            hdop: 0.9,
        }
    }
}

/// The receiver as the agent set it: a fix (or none: no signal), and the points it still
/// travels through, at `fix.speed`, in order. With a route, `fix` is where it set off.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GpsState {
    pub fix: Option<Fix>,
    pub route: Vec<Coord>,
}

impl GpsState {
    /// Check the values a receiver can report, and that a route has somewhere to go.
    pub fn validate(&self) -> Result<()> {
        let Some(fix) = &self.fix else {
            if !self.route.is_empty() {
                return Err(Error::invalid(
                    "a receiver with no fix cannot follow a route",
                ));
            }
            return Ok(());
        };
        coord([fix.lat, fix.lon])?;
        if !fix.alt.is_finite() || !(-1000.0..=100_000.0).contains(&fix.alt) {
            return Err(Error::invalid(format!(
                "altitude {} is outside -1000..100000 m",
                fix.alt
            )));
        }
        // NMEA carries speed in knots with no fixed width; 1000 m/s is past any vehicle a
        // receiver reports for (they cut out at 515 m/s under export rules anyway).
        if !fix.speed.is_finite() || !(0.0..=1000.0).contains(&fix.speed) {
            return Err(Error::invalid(format!(
                "speed {} is outside 0..1000 m/s",
                fix.speed
            )));
        }
        if let Some(h) = fix.heading {
            if !h.is_finite() || !(0.0..360.0).contains(&h) {
                return Err(Error::invalid(format!(
                    "heading {h} is outside 0..360 degrees"
                )));
            }
        }
        // GSA lists at most 12 satellites used.
        if fix.satellites > 12 {
            return Err(Error::invalid("satellites is 0 to 12"));
        }
        if !fix.hdop.is_finite() || !(0.5..=99.0).contains(&fix.hdop) {
            return Err(Error::invalid(format!(
                "hdop {} is outside 0.5..99",
                fix.hdop
            )));
        }
        if self.route.len() > MAX_ROUTE {
            return Err(Error::invalid(format!(
                "a route has at most {MAX_ROUTE} points"
            )));
        }
        for p in &self.route {
            coord(*p)?;
        }
        if !self.route.is_empty() && fix.speed <= 0.0 {
            return Err(Error::invalid(
                "a route needs a speed above 0: --speed in m/s",
            ));
        }
        Ok(())
    }
}

/// A coordinate, checked to be on the globe.
pub fn coord(c: Coord) -> Result<Coord> {
    if c[0].is_finite()
        && c[1].is_finite()
        && (-90.0..=90.0).contains(&c[0])
        && (-180.0..=180.0).contains(&c[1])
    {
        Ok(c)
    } else {
        Err(Error::invalid(format!(
            "{},{} is not a place: latitude -90..90, longitude -180..180",
            c[0], c[1]
        )))
    }
}

/// Parse `lat,lon` in decimal degrees.
pub fn parse_coord(input: &str) -> Result<Coord> {
    let bad = || {
        Error::invalid(format!(
            "'{input}' is not a place: lat,lon in degrees (51.5007,-0.1246)"
        ))
    };
    let (lat, lon) = input.split_once(',').ok_or_else(bad)?;
    coord([
        lat.trim().parse().map_err(|_| bad())?,
        lon.trim().parse().map_err(|_| bad())?,
    ])
    .map_err(|_| bad())
}

/// Mean Earth radius (IUGG), metres.
const EARTH_RADIUS: f64 = 6_371_008.8;

/// Great-circle distance in metres (haversine).
pub fn distance(a: Coord, b: Coord) -> f64 {
    let (la1, la2) = (a[0].to_radians(), b[0].to_radians());
    let dla = la2 - la1;
    let dlo = (b[1] - a[1]).to_radians();
    let h = (dla / 2.0).sin().powi(2) + la1.cos() * la2.cos() * (dlo / 2.0).sin().powi(2);
    2.0 * EARTH_RADIUS * h.sqrt().min(1.0).asin()
}

/// Initial bearing from `a` to `b`, degrees clockwise from true north, 0..360.
pub fn bearing(a: Coord, b: Coord) -> f64 {
    let (la1, la2) = (a[0].to_radians(), b[0].to_radians());
    let dlo = (b[1] - a[1]).to_radians();
    let y = dlo.sin() * la2.cos();
    let x = la1.cos() * la2.sin() - la1.sin() * la2.cos() * dlo.cos();
    (y.atan2(x).to_degrees() + 360.0) % 360.0
}

/// Where a receiver that set off from `fix` along `route` is after `seconds`, and whether it
/// has arrived. Each leg is walked as a straight line in latitude and longitude, which is
/// within metres of the great circle over the few kilometres between turns of a real route.
pub fn travel(fix: &Fix, route: &[Coord], seconds: f64) -> (Fix, bool) {
    let mut from = [fix.lat, fix.lon];
    let mut left = fix.speed * seconds.max(0.0);
    for &to in route {
        let leg = distance(from, to);
        if leg <= 0.0 {
            continue;
        }
        let heading = Some(bearing(from, to));
        if left < leg {
            let t = left / leg;
            let at = [
                from[0] + (to[0] - from[0]) * t,
                from[1] + (to[1] - from[1]) * t,
            ];
            return (
                Fix {
                    lat: at[0],
                    lon: at[1],
                    heading,
                    ..*fix
                },
                false,
            );
        }
        left -= leg;
        from = to;
    }
    // Stopped at the end: no speed, and a receiver keeps no course standing still.
    let arrived = !route.is_empty();
    let speed = if arrived { 0.0 } else { fix.speed };
    let heading = if arrived { None } else { fix.heading };
    (
        Fix {
            lat: from[0],
            lon: from[1],
            speed,
            heading,
            ..*fix
        },
        arrived,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distances_and_bearings() {
        // One degree of latitude is about 111.2 km.
        assert!((distance([0.0, 0.0], [1.0, 0.0]) - 111_195.0).abs() < 10.0);
        assert!((bearing([0.0, 0.0], [0.0, 1.0]) - 90.0).abs() < 1e-9);
        assert!((bearing([0.0, 0.0], [-1.0, 0.0]) - 180.0).abs() < 1e-9);
    }

    #[test]
    fn travels_a_route_and_stops() {
        let fix = Fix {
            speed: 10.0,
            ..Fix::at([0.0, 0.0])
        };
        let route = [[0.0, 0.001], [0.001, 0.001]];
        let first = distance([0.0, 0.0], route[0]);
        let (halfway, arrived) = travel(&fix, &route, first / 20.0);
        assert!(!arrived);
        assert!((halfway.lon - 0.0005).abs() < 1e-9 && halfway.lat == 0.0);
        assert!((halfway.heading.unwrap() - 90.0).abs() < 1e-6);
        let (second_leg, _) = travel(&fix, &route, first / 10.0 + 1.0);
        assert!(
            (second_leg.heading.unwrap() - 0.0).abs() < 1e-3,
            "turned north: {second_leg:?}"
        );
        let (end, arrived) = travel(&fix, &route, 1e6);
        assert!(arrived);
        assert_eq!(
            (end.lat, end.lon, end.speed, end.heading),
            (0.001, 0.001, 0.0, None)
        );
        // No route: it stays put and keeps what it was given.
        let (still, arrived) = travel(
            &Fix {
                heading: Some(45.0),
                ..fix
            },
            &[],
            100.0,
        );
        assert!(!arrived);
        assert_eq!(
            (still.lat, still.speed, still.heading),
            (0.0, 10.0, Some(45.0))
        );
    }

    #[test]
    fn checks_values() {
        assert!(parse_coord("51.5,-0.12").is_ok());
        assert!(parse_coord("91,0").is_err());
        assert!(parse_coord("north").is_err());
        let ok = GpsState {
            fix: Some(Fix::at([1.0, 2.0])),
            route: vec![],
        };
        assert!(ok.validate().is_ok());
        let still_route = GpsState {
            route: vec![[1.0, 3.0]],
            ..ok.clone()
        };
        assert!(still_route.validate().is_err(), "a route needs a speed");
        let lost_route = GpsState {
            fix: None,
            route: vec![[1.0, 3.0]],
        };
        assert!(lost_route.validate().is_err());
        let fast = GpsState {
            fix: Some(Fix {
                speed: 2000.0,
                ..Fix::at([1.0, 2.0])
            }),
            route: vec![],
        };
        assert!(fast.validate().is_err());
    }
}
