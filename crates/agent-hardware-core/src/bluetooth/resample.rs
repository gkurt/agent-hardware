//! 44.1 kHz stereo to 48 kHz, for what a host plays to an A2DP sink at 44.1 kHz: recordings are
//! at 48 kHz. Each output sample is a windowed sinc over the input around it, so a tone keeps
//! its level and its images stay out of the recording.

use std::f64::consts::PI;

/// 48,000 / 44,100 is 160 / 147: an output sample every 147/160 of an input one.
const UP: usize = 160;
const DOWN: usize = 147;
/// Input frames on each side of an output sample.
const HALF: usize = 16;
const CHANNELS: usize = 2;

#[derive(Debug)]
pub struct Resampler {
    /// The filter for each of the positions an output sample has between two input frames.
    phases: Vec<[f64; 2 * HALF]>,
    /// Interleaved input not yet done with: from `HALF - 1` frames before the next output.
    input: Vec<i16>,
    /// The next output's position after the frame at `HALF - 1`, in 160ths of a frame.
    phase: usize,
}

impl Default for Resampler {
    fn default() -> Self {
        let phases = (0..UP)
            .map(|p| {
                let mut taps = [0.0; 2 * HALF];
                for (k, t) in taps.iter_mut().enumerate() {
                    // The distance from the output sample to this input frame, at most HALF.
                    let x = k as f64 - (HALF - 1) as f64 - p as f64 / UP as f64;
                    let sinc = if x == 0.0 {
                        1.0
                    } else {
                        (PI * x).sin() / (PI * x)
                    };
                    *t = sinc * (0.5 + 0.5 * (PI * x / HALF as f64).cos());
                }
                // A level of 1 at every position, so a steady input stays steady.
                let sum: f64 = taps.iter().sum();
                taps.map(|t| t / sum)
            })
            .collect();
        // Silence before the first frame.
        Resampler {
            phases,
            input: vec![0; (HALF - 1) * CHANNELS],
            phase: 0,
        }
    }
}

impl Resampler {
    /// More interleaved stereo at 44.1 kHz; what can be made of it at 48 kHz. The last 16
    /// frames wait for those after them.
    pub fn push(&mut self, pcm: &[i16]) -> Vec<i16> {
        self.input.extend_from_slice(pcm);
        let mut out = Vec::with_capacity((pcm.len() * UP).div_ceil(DOWN) + CHANNELS);
        let mut at = 0;
        while let Some(window) = self.input.get(at..at + 2 * HALF * CHANNELS) {
            for c in 0..CHANNELS {
                let y: f64 = self.phases[self.phase]
                    .iter()
                    .zip(window[c..].iter().step_by(CHANNELS))
                    .map(|(t, &x)| t * f64::from(x))
                    .sum();
                // A float cast saturates, as clipping does.
                out.push(y.round() as i16);
            }
            self.phase += DOWN;
            if self.phase >= UP {
                self.phase -= UP;
                at += CHANNELS;
            }
        }
        self.input.drain(..at);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tones_keep_their_pitch_and_level_however_the_input_is_split() {
        // 1 kHz on the left and 10 kHz on the right.
        let tone =
            |hz: f64, rate: f64, n: usize| 10_000.0 * (2.0 * PI * hz * n as f64 / rate).sin();
        let input: Vec<i16> = (0..44_100)
            .flat_map(|n| {
                [
                    tone(1000.0, 44_100.0, n).round() as i16,
                    tone(10_000.0, 44_100.0, n).round() as i16,
                ]
            })
            .collect();
        let mut r = Resampler::default();
        let out: Vec<i16> = input.chunks(254).flat_map(|c| r.push(c)).collect();
        let frames = out.len() / 2;
        assert!(
            (47_980..=48_000).contains(&frames),
            "{frames} frames for a second"
        );
        // Past the silence before the first frame.
        for n in 100..frames {
            let (l, r) = (f64::from(out[2 * n]), f64::from(out[2 * n + 1]));
            assert!((l - tone(1000.0, 48_000.0, n)).abs() < 5.0, "left {n}: {l}");
            assert!(
                (r - tone(10_000.0, 48_000.0, n)).abs() < 50.0,
                "right {n}: {r}"
            );
        }
    }
}
