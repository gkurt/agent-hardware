//! Gestures as frames: where each finger (or the pen) is at each step of a tap, swipe or
//! pinch. The daemon sends one frame every [`FRAME`], a touch panel's usual report rate, so an
//! app sees a gesture's speed as well as its path.

use agent_hardware_core::{point, Error, Point, Result};
use std::time::Duration;

/// Time between frames: 125 Hz.
pub const FRAME: Duration = Duration::from_millis(8);

/// The most a gesture may take.
pub const MAX_MS: u64 = 60_000;

/// How many steps a gesture of `ms` takes: at least one.
pub fn steps(ms: u64) -> usize {
    (ms.min(MAX_MS) / FRAME.as_millis() as u64).max(1) as usize
}

/// `steps + 1` points along the path through `points`, evenly spaced by distance: the path's
/// start, then one point per step, ending on its last point.
pub fn along(points: &[Point], steps: usize) -> Vec<Point> {
    let lengths: Vec<f32> = points.windows(2).map(|w| dist(w[0], w[1])).collect();
    let total: f32 = lengths.iter().sum();
    (0..=steps)
        .map(|i| {
            let mut left = total * i as f32 / steps as f32;
            for (seg, len) in lengths.iter().enumerate() {
                if left <= *len || seg + 1 == lengths.len() {
                    let t = if *len > 0.0 {
                        (left / len).min(1.0)
                    } else {
                        1.0
                    };
                    return lerp(points[seg], points[seg + 1], t);
                }
                left -= len;
            }
            points[0]
        })
        .collect()
}

/// `n` fingers side by side across the screen, `spacing` apart, centered on `at`.
pub fn side_by_side(at: Point, n: usize, spacing: f32) -> Result<Vec<Point>> {
    (0..n)
        .map(|k| {
            let dx = (k as f32 - (n - 1) as f32 / 2.0) * spacing;
            point([at[0] + dx, at[1]]).map_err(|_| {
                Error::invalid(format!(
                    "{n} fingers {spacing} apart around {},{} go off the screen",
                    at[0], at[1]
                ))
            })
        })
        .collect()
}

/// Two fingers `apart` apart about `center`, on a line `angle` degrees from horizontal.
/// Distances are in screen widths along x and screen heights along y.
pub fn pair(center: Point, apart: f32, angle: f32) -> Result<[Point; 2]> {
    let (sin, cos) = angle.to_radians().sin_cos();
    let (dx, dy) = (cos * apart / 2.0, sin * apart / 2.0);
    let off = |_| {
        Error::invalid(format!(
            "fingers {apart} apart around {},{} go off the screen",
            center[0], center[1]
        ))
    };
    Ok([
        point([center[0] - dx, center[1] - dy]).map_err(off)?,
        point([center[0] + dx, center[1] + dy]).map_err(off)?,
    ])
}

fn dist(a: Point, b: Point) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt()
}

fn lerp(a: Point, b: Point, t: f32) -> Point {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: Point, b: Point) -> bool {
        dist(a, b) < 1e-5
    }

    #[test]
    fn paths_are_even_by_distance() {
        // An L: 0.4 right, then 0.2 down. Six steps of 0.1 each.
        let p = along(&[[0.1, 0.1], [0.5, 0.1], [0.5, 0.3]], 6);
        assert_eq!(p.len(), 7);
        assert!(
            close(p[0], [0.1, 0.1])
                && close(p[4], [0.5, 0.1])
                && close(p[5], [0.5, 0.2])
                && close(p[6], [0.5, 0.3]),
            "{p:?}"
        );
        // A path that stays put.
        assert!(along(&[[0.5, 0.5], [0.5, 0.5]], 3)
            .iter()
            .all(|q| close(*q, [0.5, 0.5])));
    }

    #[test]
    fn fingers_and_pairs() {
        let f = side_by_side([0.5, 0.5], 3, 0.1).unwrap();
        assert!(close(f[0], [0.4, 0.5]) && close(f[2], [0.6, 0.5]));
        assert!(side_by_side([0.98, 0.5], 2, 0.1).is_err());
        let [a, b] = pair([0.5, 0.5], 0.2, 90.0).unwrap();
        assert!(close(a, [0.5, 0.4]) && close(b, [0.5, 0.6]), "{a:?} {b:?}");
        assert!(pair([0.5, 0.5], 1.2, 0.0).is_err());
        assert_eq!(steps(300), 37);
        assert_eq!(steps(0), 1);
    }
}
