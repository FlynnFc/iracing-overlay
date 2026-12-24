// Rust guideline compliant 2026-02-16

//! The One Euro filter: the only smoothing anywhere in head tracking.
//!
//! A webcam pose jitters by a fraction of a degree frame to frame even with
//! the head perfectly still, and smoothing that away with a fixed low-pass
//! filter makes every deliberate turn lag. The One Euro filter (Casiez,
//! Roussel and Vogel, 2012) is a low-pass whose cutoff rises with the speed of
//! the signal: at rest it filters hard, so the view is still; in a quick look
//! into a corner it opens up, so the view keeps up. One filter per axis, run
//! on every frame that has a pose regardless of the attention state, so a
//! return to tracking blends from a value the filter has kept current.
//!
//! The rest cutoff, `min_cutoff`, is the user's **Smoothing** slider; the
//! derivative cutoff and the speed coefficient are fixed at the plan's values.
//! Hand-rolled rather than a crate: it is a dozen lines of arithmetic.

use std::f32::consts::TAU;

/// The derivative's own low-pass cutoff, in hertz.
///
/// The filter's response to speed is driven by this smoothed derivative; 1 Hz
/// is the value the One Euro authors recommend and the plan fixes.
const DERIVATIVE_CUTOFF_HZ: f32 = 1.0;

/// How much the cutoff rises per unit of speed.
///
/// With the pose in degrees, a 100°/s turn adds 3 Hz to the cutoff, which is
/// what lets a quick glance through without the at-rest smoothing. Raising it
/// trades rest stability for less lag in motion.
const SPEED_COEFFICIENT: f32 = 0.015;

/// The rest cutoff at Smoothing 0, in hertz: light smoothing.
const LIGHTEST_CUTOFF_HZ: f32 = 4.0;

/// The rest cutoff at Smoothing 100, in hertz: heavy smoothing.
const HEAVIEST_CUTOFF_HZ: f32 = 0.4;

/// The rest cutoff a Smoothing slider position (0–100) stands for.
///
/// Log scale from 4 Hz at 0 to 0.4 Hz at 100, because perceived smoothness
/// goes with the ratio of cutoffs, not their difference: the default 45 is
/// about 1.4 Hz. Out-of-range values are clamped.
pub fn min_cutoff_for(smoothing: f32) -> f32 {
    let position = if smoothing.is_finite() { smoothing.clamp(0.0, 100.0) / 100.0 } else { 0.45 };
    LIGHTEST_CUTOFF_HZ * (HEAVIEST_CUTOFF_HZ / LIGHTEST_CUTOFF_HZ).powf(position)
}

/// One axis's filter state.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct OneEuro {
    /// The last filtered value and the last smoothed derivative, once seeded.
    previous: Option<(f32, f32)>,
}

impl OneEuro {
    /// Filters one pose sample taken `dt_secs` after the previous one, with
    /// the pose's own speed coefficient — see [`Self::step`].
    fn filter(&mut self, value: f32, dt_secs: f32, min_cutoff_hz: f32) -> f32 {
        self.step(value, dt_secs, min_cutoff_hz, SPEED_COEFFICIENT)
    }

    /// Filters one sample taken `dt_secs` after the previous one, the cutoff
    /// rising by `speed_coefficient` hertz per unit of speed.
    ///
    /// The first sample passes straight through and seeds the filter. A
    /// non-finite sample or a non-positive interval changes nothing and
    /// returns the last value, so one bad frame cannot poison the state.
    pub(super) fn step(&mut self, value: f32, dt_secs: f32, min_cutoff_hz: f32, speed_coefficient: f32) -> f32 {
        let Some((previous, derivative)) = self.previous else {
            if value.is_finite() {
                self.previous = Some((value, 0.0));
            }
            return value;
        };
        if !value.is_finite() || dt_secs.is_nan() || dt_secs <= 0.0 {
            return previous;
        }
        let raw_derivative = (value - previous) / dt_secs;
        let derivative = lerp(derivative, raw_derivative, smoothing_factor(DERIVATIVE_CUTOFF_HZ, dt_secs));
        let cutoff = min_cutoff_hz + speed_coefficient * derivative.abs();
        let filtered = lerp(previous, value, smoothing_factor(cutoff, dt_secs));
        self.previous = Some((filtered, derivative));
        filtered
    }
}

/// The six axes' filters, `[yaw, pitch, roll, x, y, z]`, and their clock.
#[derive(Debug, Clone, Default)]
pub struct PoseFilter {
    axes: [OneEuro; 6],
    /// When the last sample was filtered, in tracker milliseconds.
    last_ms: Option<u64>,
}

impl PoseFilter {
    /// Filters one pose sampled at `now_ms` with the given rest cutoff.
    pub fn filter(&mut self, now_ms: u64, pose: [f32; 6], min_cutoff_hz: f32) -> [f32; 6] {
        let dt_secs = self.last_ms.map_or(0.0, |last| millis_to_secs(now_ms.saturating_sub(last)));
        self.last_ms = Some(now_ms);
        let mut filtered = pose;
        for (value, axis) in filtered.iter_mut().zip(self.axes.iter_mut()) {
            *value = axis.filter(*value, dt_secs, min_cutoff_hz);
        }
        filtered
    }
}

/// The exponential-smoothing weight for `cutoff_hz` over `dt_secs`.
fn smoothing_factor(cutoff_hz: f32, dt_secs: f32) -> f32 {
    let time_constant = 1.0 / (TAU * cutoff_hz.max(f32::EPSILON));
    1.0 / (1.0 + time_constant / dt_secs)
}

/// Linear interpolation from `from` toward `to` by `weight`.
fn lerp(from: f32, to: f32, weight: f32) -> f32 {
    from + (to - from) * weight
}

/// Milliseconds to seconds, for the short intervals between frames.
#[expect(clippy::cast_precision_loss, reason = "a gap between frames is far inside f32's exact-integer range")]
fn millis_to_secs(millis: u64) -> f32 {
    millis as f32 / 1000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_smoothing_slider_spans_four_hertz_to_point_four() {
        assert!((min_cutoff_for(0.0) - 4.0).abs() < 1e-4);
        assert!((min_cutoff_for(100.0) - 0.4).abs() < 1e-4);
        assert!((min_cutoff_for(45.0) - 1.419).abs() < 0.01, "{}", min_cutoff_for(45.0));
        assert!((min_cutoff_for(-10.0) - 4.0).abs() < 1e-4, "clamped");
    }

    #[test]
    fn the_first_sample_passes_through() {
        let mut filter = PoseFilter::default();
        let pose = [10.0, -5.0, 1.0, 20.0, 0.0, -30.0];
        assert_eq!(filter.filter(0, pose, 1.4).map(f32::to_bits), pose.map(f32::to_bits));
    }

    #[test]
    fn a_still_head_stays_exactly_still() {
        let mut filter = PoseFilter::default();
        for frame in 0..100 {
            let out = filter.filter(frame * 33, [7.0; 6], 1.4);
            assert!(out.iter().all(|value| (value - 7.0).abs() < 1e-5));
        }
    }

    #[test]
    fn a_step_converges_without_overshoot() {
        let mut filter = PoseFilter::default();
        filter.filter(0, [0.0; 6], 1.4);
        let mut previous = 0.0;
        let mut after_one_second = 0.0;
        for frame in 1..=90 {
            let yaw = filter.filter(frame * 33, [20.0, 0.0, 0.0, 0.0, 0.0, 0.0], 1.4)[0];
            assert!(yaw >= previous - 1e-4, "monotonic toward the target");
            assert!(yaw <= 20.0 + 1e-4, "never overshoots");
            previous = yaw;
            if frame == 30 {
                after_one_second = yaw;
            }
        }
        assert!(after_one_second > 15.0, "most of a step lands within a second: {after_one_second}");
        assert!((previous - 20.0).abs() < 0.1, "converged: {previous}");
    }

    #[test]
    fn heavier_smoothing_lags_more() {
        let mut light = PoseFilter::default();
        let mut heavy = PoseFilter::default();
        light.filter(0, [0.0; 6], min_cutoff_for(0.0));
        heavy.filter(0, [0.0; 6], min_cutoff_for(100.0));
        let light_yaw = light.filter(33, [1.0; 6], min_cutoff_for(0.0))[0];
        let heavy_yaw = heavy.filter(33, [1.0; 6], min_cutoff_for(100.0))[0];
        assert!(light_yaw > heavy_yaw);
    }

    #[test]
    fn a_bad_sample_changes_nothing() {
        let mut filter = PoseFilter::default();
        filter.filter(0, [3.0; 6], 1.4);
        let out = filter.filter(33, [f32::NAN; 6], 1.4);
        assert!(out.iter().all(|value| (value - 3.0).abs() < 1e-6));
    }
}
