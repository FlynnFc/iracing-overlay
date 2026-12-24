// Rust guideline compliant 2026-02-16

//! From where the head is to where the view should look: centre and curve.
//!
//! iRacing applies `TrackIR` data raw — no curve, no deadzone, no smoothing of
//! its own — so everything that makes a webcam pose usable as a view lives
//! here. Two pure pieces:
//!
//! - [`Centre`] is the pose the driver calls "straight ahead", subtracted from
//!   every raw pose. It is set automatically from the first second of steady
//!   tracking, instantly on a recentre, and nudged by the drift guard when the
//!   driver settles into the seat a little differently mid-stint.
//! - [`map_pose`] shapes each centred axis — deadzone, expo, gain, input limit
//!   and output cap — into what the sim is sent.
//! - [`Lean`] is the eyes' share: the windscreen look. Flynn, 2026-10-10:
//!   "use my eyes to look left/right within the view of the windscreen, like
//!   into an apex or at a brake board, and if I turn my head it's more to
//!   look further." So the eyes get a bounded pan — nothing in the middle
//!   third of the screen, up to ±10° of view at its edges — that follows
//!   fixations only and settles at 0.4 Hz, and hands over to the head as the
//!   head turns from 10° to 20°. Head and eyes add. [`soften_glance`] takes
//!   the edge off the first degrees of head turn while the eyes lean, so the
//!   small head drift that goes with a glance does not double it.
//! - [`Zones`] is the rough lean, for a camera that cannot place the eyes
//!   within the precise lean's 2.5° (`head::optics`): where the eyes rest is
//!   only ever the left third of the screen, the middle or the right third,
//!   from fixations of at least 300 ms read with both eyes, and a zone
//!   changes only when a fixation has sat 15 % of the half-screen past a
//!   boundary for 200 ms. The lean's target is then the full lean left,
//!   none, or the full lean right, reached with the same 0.4 Hz settle.
//!
//! The lean feeds back, and is meant to: the view pans toward an apex near
//! the screen's edge, the apex moves toward the middle, the eyes follow it
//! and the lean eases. With a sim field of view of 90° the apex settles
//! about a sixth of the way in from the edge — a drift, never a chase, since
//! the loop's gain is a third.
//!
//! Every axis is `[yaw, pitch, roll, x, y, z]`, degrees then millimetres, in
//! the overlay's sign convention (see `head_link`).

use std::f32::consts::TAU;

use crate::config::{AxisConfig, GazeConfig, HeadConfig};

/// The rotation axes are the first three of the six.
const ROTATION_AXES: usize = 3;

/// How long the automatic centre samples steady tracking, in milliseconds.
///
/// A second at 30–60 fps is 30–60 poses, enough for a median to ignore the
/// odd bad solve, and short enough that the driver is still looking ahead.
const AUTO_CENTRE_MS: u64 = 1000;

/// The fewest samples the automatic centre takes a median of.
const AUTO_CENTRE_MIN_SAMPLES: usize = 5;

/// A gap in steady tracking longer than this restarts the automatic centre's
/// sampling, in milliseconds: "the first second" means a continuous one.
const AUTO_CENTRE_GAP_MS: u64 = 500;

/// How still the head must stay for the drift guard: ±2° on each rotation,
/// ±10 mm on each translation, from where the rest began.
const DRIFT_STILL: [f32; 6] = [2.0, 2.0, 2.0, 10.0, 10.0, 10.0];

/// How long the head must stay that still before the drift guard acts, in
/// milliseconds.
///
/// Thirty seconds: long enough that holding a look into a long corner never
/// counts as a new resting position.
const DRIFT_REST_MS: u64 = 30_000;

/// The largest resting offset the drift guard will absorb: 10° per rotation,
/// 60 mm per translation.
///
/// A driver who has merely shifted in the seat sits within this; one holding
/// a deliberate 20° look does not, and is left alone.
const DRIFT_MAX_OFFSET: [f32; 6] = [10.0, 10.0, 10.0, 60.0, 60.0, 60.0];

/// The eyes' lean settles at this rate, in hertz: a settle, not a track —
/// webcam gaze noise is the price, and a quick lean would show it.
const LEAN_SETTLE_HZ: f32 = 0.4;

/// The eyes lean fully while the head is turned less than this, in degrees…
const LEAN_FULL_BELOW_DEG: f32 = 10.0;

/// …and not at all past this: the head is looking, and the eye crops are
/// foreshortened. The weight fades linearly between the two.
const LEAN_NONE_ABOVE_DEG: f32 = 20.0;

/// While the eyes lean, head turn under this, in degrees, comes in as a
/// square: half strength at half of it, full strength from it on.
const GLANCE_SOFT_DEG: f32 = 5.0;

/// The drift guard's time constant, in seconds.
///
/// The centre closes 63 % of the gap to the resting pose each minute: far too
/// slow to see as motion (under 0.2°/s even at the 10° limit).
const DRIFT_TIME_CONSTANT_SECS: f32 = 60.0;

/// The rough lean's zones meet this far either side of the screen's middle,
/// in half-screens: the screen in thirds.
const ZONE_EDGE: f32 = 1.0 / 3.0;

/// A fixation counts for the rough lean once it has lasted this long, in
/// milliseconds, with both eyes in: twice the shortest fixation, so its
/// average is of nine frames or more at 30 fps — a third of one frame's
/// noise if that noise were all independent.
const ZONE_FIXATION_MS: u64 = 300;

/// The fewest frames a fixation's average is taken from.
const ZONE_MIN_FRAMES: usize = 5;

/// A gap in the both-eye frames longer than this, in milliseconds — a
/// blink, an eye lost — ends the fixation being averaged.
const ZONE_GAP_MS: u64 = 250;

/// A fixation must sit this far past a zone's boundary, in half-screens,
/// to move the lean there: the hysteresis that keeps eyes resting on a
/// boundary from flicking the view between two zones. About half a zone's
/// half-width, so a look at a zone's middle clears it with room to spare.
const ZONE_MARGIN: f32 = 0.15;

/// …and point there for this long, in milliseconds, before the lean moves.
const ZONE_HOLD_MS: u64 = 200;

/// Shapes one centred axis value into its output.
///
/// With `v = |x| − deadzone` clamped to `[0, limit − deadzone]` and
/// `u = v / (limit − deadzone)`, the output is
/// `sign(x) · gain · (limit − deadzone) · (u·(1 − expo) + u²·expo)`, clamped to
/// ±cap. That makes it odd, monotonic, exactly zero inside the deadzone and
/// continuous at its edge. A disabled axis and a non-finite input give zero.
pub fn map_axis(value: f32, axis: &AxisConfig, expo: f32) -> f32 {
    if !axis.enabled || !value.is_finite() {
        return 0.0;
    }
    let deadzone = axis.deadzone.abs();
    let span = (axis.limit.abs() - deadzone).max(f32::EPSILON);
    let beyond = (value.abs() - deadzone).clamp(0.0, span);
    let unit = beyond / span;
    let expo = if expo.is_finite() { expo.clamp(0.0, 1.0) } else { 0.0 };
    let shaped = unit * (1.0 - expo) + unit * unit * expo;
    let cap = axis.cap.abs();
    (value.signum() * axis.gain * span * shaped).clamp(-cap, cap)
}

/// Shapes a whole centred pose with the configured axes and expo.
pub fn map_pose(centred: [f32; 6], config: &HeadConfig) -> [f32; 6] {
    let axes = config.axes.as_array();
    let mut mapped = [0.0; 6];
    for ((out, value), axis) in mapped.iter_mut().zip(centred).zip(axes) {
        *out = map_axis(value, axis, config.expo);
    }
    mapped
}

/// The yaw the eyes lean the view by, in degrees, for a fixation `across`
/// the screen (−1 left edge, 1 right): nothing inside `dead_zone`, then
/// linear to `edge_deg` at the edge, toward where the eyes are — left is
/// positive yaw.
pub fn lean_yaw(across: f32, dead_zone: f32, edge_deg: f32) -> f32 {
    if !across.is_finite() {
        return 0.0;
    }
    let dead_zone = if dead_zone.is_finite() { dead_zone.clamp(0.0, 0.9) } else { 1.0 / 3.0 };
    let beyond = ((across.abs().min(1.0) - dead_zone) / (1.0 - dead_zone)).max(0.0);
    -across.signum() * edge_deg * beyond
}

/// How much of the eyes' lean applies with the head turned `yaw` degrees:
/// all of it up to 10°, none past 20°, linear between.
pub fn lean_weight(yaw: f32) -> f32 {
    if !yaw.is_finite() {
        return 0.0;
    }
    1.0 - ((yaw.abs() - LEAN_FULL_BELOW_DEG) / (LEAN_NONE_ABOVE_DEG - LEAN_FULL_BELOW_DEG)).clamp(0.0, 1.0)
}

/// `centred` with the first [`GLANCE_SOFT_DEG`] of yaw taken as a square —
/// continuous, monotonic and unchanged past it.
pub fn soften_glance(centred: [f32; 6]) -> [f32; 6] {
    let mut softened = centred;
    let yaw = centred[0];
    if yaw.abs() < GLANCE_SOFT_DEG {
        softened[0] = yaw * yaw.abs() / GLANCE_SOFT_DEG;
    }
    softened
}

/// What the lean reads of the eyes on one frame.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LeanEyes {
    /// The fixation in force, held between jumps; `None` before the first.
    /// What the precise lean follows.
    pub fixation: Option<[f32; 2]>,
    /// Where the eyes look across this frame, when both are in and it is
    /// not a blink. What the rough lean's fixations are averaged from.
    pub both_across: Option<f32>,
    /// Whether the eyes are between fixations: a saccade under way, or a
    /// new run still settling.
    pub moving: bool,
}

/// The eyes' lean between frames.
#[derive(Debug, Clone, Copy, Default)]
pub struct Lean {
    /// Where the lean has settled across the screen, in half-screens — for
    /// the rough lean, between its zones' −1, 0 and 1.
    settled: f32,
    /// When the last step ran.
    last_ms: Option<u64>,
    /// The rough lean's zones, kept current whichever lean is in force.
    zones: Zones,
}

impl Lean {
    /// One step: `eyes` is what the eyes did this frame, `head_yaw` the
    /// centred head yaw. Returns the yaw to add to the view, in degrees.
    ///
    /// The precise lean follows the fixation through the dead zone
    /// ([`lean_yaw`]); the rough lean ([`GazeConfig::rough`]) the zone the
    /// fixations rest in ([`Zones`]), all or nothing of the lean's amount
    /// either way. Without a lean in force — the eyes off, no fit passing
    /// its gate, or the strength Off — the settled point glides back to the
    /// middle, so switching the lean off eases the view rather than jumping
    /// it.
    pub fn step(&mut self, now_ms: u64, eyes: &LeanEyes, head_yaw: f32, gaze: &GazeConfig) -> f32 {
        let dt_ms = self.last_ms.map_or(0, |last| now_ms.saturating_sub(last));
        self.last_ms = Some(now_ms);
        let zone = self.zones.step(now_ms, eyes.both_across, eyes.moving);
        let leans = gaze.leans();
        let target = match (leans, gaze.rough) {
            (false, _) => 0.0,
            (true, true) => zone.across(),
            (true, false) => eyes.fixation.map_or(self.settled, |[across, _]| across),
        };
        let pull = 1.0 - (-TAU * LEAN_SETTLE_HZ * millis_to_secs(dt_ms)).exp();
        if target.is_finite() {
            self.settled += (target - self.settled) * pull;
        }
        let edge = if leans { gaze.lean.edge_degrees() } else { crate::config::GazeLean::Natural.edge_degrees() };
        let yaw = if gaze.rough {
            -self.settled.clamp(-1.0, 1.0) * edge
        } else {
            lean_yaw(self.settled, gaze.dead_zone, edge)
        };
        yaw * lean_weight(head_yaw)
    }

    /// The rough lean's zone in force.
    #[cfg(test)]
    #[must_use]
    pub fn zone(&self) -> Zone {
        self.zones.zone
    }
}

/// A third of the screen, for the rough lean.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Zone {
    Left,
    #[default]
    Middle,
    Right,
}

impl Zone {
    /// Where the rough lean's target sits for it, in half-screens: the
    /// edge's full lean either side, none in the middle.
    #[must_use]
    pub fn across(self) -> f32 {
        match self {
            Self::Left => -1.0,
            Self::Middle => 0.0,
            Self::Right => 1.0,
        }
    }
}

/// The rough lean's zones between frames — see the module docs.
#[derive(Debug, Clone, Copy, Default)]
pub struct Zones {
    /// The zone in force.
    zone: Zone,
    /// The fixation being averaged.
    run: Option<Run>,
    /// Another zone the fixation points to, and since when it has.
    pending: Option<(Zone, u64)>,
}

/// One fixation's frames, as the rough lean averages them: all of them for
/// its first [`ZONE_FIXATION_MS`], then the last few hundred milliseconds,
/// so eyes drifting across a long fixation are followed, not outvoted by
/// where it began.
#[derive(Debug, Clone, Copy)]
struct Run {
    since_ms: u64,
    last_ms: u64,
    mean: f32,
    frames: usize,
}

impl Run {
    fn add(&mut self, now_ms: u64, across: f32) {
        self.frames += 1;
        let share = if now_ms.saturating_sub(self.since_ms) < ZONE_FIXATION_MS {
            1.0 / f32::from(u16::try_from(self.frames).unwrap_or(u16::MAX))
        } else {
            1.0 - (-millis_to_secs(now_ms.saturating_sub(self.last_ms)) / millis_to_secs(ZONE_FIXATION_MS)).exp()
        };
        self.mean += (across - self.mean) * share;
        self.last_ms = now_ms;
    }
}

impl Zones {
    /// One frame: where both eyes look across (`None` unless both are in),
    /// and whether the eyes are between fixations. Returns the zone in
    /// force.
    pub fn step(&mut self, now_ms: u64, both_across: Option<f32>, moving: bool) -> Zone {
        let ended = moving || self.run.is_some_and(|run| now_ms.saturating_sub(run.last_ms) > ZONE_GAP_MS);
        if ended {
            // A jump or a gap ends the fixation, and with it the evidence
            // for a zone not yet taken.
            self.run = None;
            self.pending = None;
        }
        if let Some(across) = both_across.filter(|across| across.is_finite() && !moving) {
            self.run
                .get_or_insert(Run { since_ms: now_ms, last_ms: now_ms, mean: across, frames: 0 })
                .add(now_ms, across);
        }
        let average = self
            .run
            .filter(|run| now_ms.saturating_sub(run.since_ms) >= ZONE_FIXATION_MS && run.frames >= ZONE_MIN_FRAMES)
            .map(|run| run.mean);
        let Some(average) = average else {
            return self.zone;
        };
        let wanted = self.wanted(average);
        if wanted == self.zone {
            self.pending = None;
            return self.zone;
        }
        let since = match self.pending {
            Some((zone, since)) if zone == wanted => since,
            _ => now_ms,
        };
        if now_ms.saturating_sub(since) >= ZONE_HOLD_MS {
            self.zone = wanted;
            self.pending = None;
        } else {
            self.pending = Some((wanted, since));
        }
        self.zone
    }

    /// The zone a fixation averaging `across` asks for: past a boundary of
    /// the zone in force by [`ZONE_MARGIN`], the zone beyond it.
    fn wanted(&self, across: f32) -> Zone {
        // Past either side's boundary by the margin, from wherever: that
        // side. Back toward the middle, past its boundary by the margin.
        let (far, near) = (ZONE_EDGE + ZONE_MARGIN, ZONE_EDGE - ZONE_MARGIN);
        if across > far {
            return Zone::Right;
        }
        if across < -far {
            return Zone::Left;
        }
        match self.zone {
            Zone::Right if across < near => Zone::Middle,
            Zone::Left if across > -near => Zone::Middle,
            zone => zone,
        }
    }
}

/// The "straight ahead" pose, and how it is kept.
#[derive(Debug, Clone, Default)]
pub struct Centre {
    /// The raw pose that counts as zero.
    offset: [f32; 6],
    /// Whether `offset` has been set — automatically or by a recentre.
    established: bool,
    /// The automatic centre's samples while it is still collecting.
    samples: Vec<[f32; 6]>,
    /// When the current run of samples began, and when the last one came.
    sampling: Option<(u64, u64)>,
    /// The drift guard's current resting pose and since when it has held.
    rest: Option<([f32; 6], u64)>,
    /// When [`Centre::observe`] last ran, for the drift guard's time step.
    last_ms: Option<u64>,
}

impl Centre {
    /// Whether there is a centre yet. Until there is, the view stays centred.
    pub fn is_established(&self) -> bool {
        self.established
    }

    /// The raw pose made relative to the centre.
    pub fn centred(&self, raw: [f32; 6]) -> [f32; 6] {
        let mut centred = raw;
        for (value, offset) in centred.iter_mut().zip(self.offset) {
            *value -= offset;
        }
        centred
    }

    /// Takes `raw` as the new centre, instantly.
    ///
    /// The bind, the settings button and the sim's own recentre all land here.
    pub fn recentre(&mut self, raw: [f32; 6]) {
        self.offset = raw;
        self.established = true;
        self.samples.clear();
        self.sampling = None;
        self.rest = None;
    }

    /// Forgets the centre so the next steady second sets it again — what
    /// switching head tracking on does.
    pub fn restart(&mut self) {
        *self = Self::default();
    }

    /// Feeds one filtered raw pose.
    ///
    /// `steady` says the face is confidently tracked, which is what the
    /// automatic centre samples; `tracking` says the attention state is
    /// Tracking, the only state the drift guard watches; `drift_guard` is the
    /// setting.
    pub fn observe(&mut self, now_ms: u64, raw: [f32; 6], steady: bool, tracking: bool, drift_guard: bool) {
        let dt_ms = self.last_ms.map_or(0, |last| now_ms.saturating_sub(last));
        self.last_ms = Some(now_ms);
        if !self.established {
            self.collect(now_ms, raw, steady);
            return;
        }
        if tracking && drift_guard {
            self.guard_drift(now_ms, raw, dt_ms);
        } else {
            self.rest = None;
        }
    }

    /// The automatic centre: a median over one continuous steady second.
    fn collect(&mut self, now_ms: u64, raw: [f32; 6], steady: bool) {
        if !steady {
            return;
        }
        let continuing = self.sampling.filter(|(_, last)| now_ms.saturating_sub(*last) <= AUTO_CENTRE_GAP_MS);
        let started = if let Some((started, _)) = continuing {
            started
        } else {
            self.samples.clear();
            now_ms
        };
        self.sampling = Some((started, now_ms));
        self.samples.push(raw);
        if now_ms.saturating_sub(started) >= AUTO_CENTRE_MS && self.samples.len() >= AUTO_CENTRE_MIN_SAMPLES {
            let median = median_pose(&self.samples);
            self.recentre(median);
        }
    }

    /// The drift guard: pull the centre toward a small, long-held rest.
    fn guard_drift(&mut self, now_ms: u64, raw: [f32; 6], dt_ms: u64) {
        let still = self.rest.is_some_and(|(anchor, _)| {
            anchor.iter().zip(raw).zip(DRIFT_STILL).all(|((held, value), tolerance)| (value - held).abs() <= tolerance)
        });
        if !still {
            self.rest = Some((raw, now_ms));
            return;
        }
        let Some((anchor, since)) = self.rest else { return };
        if now_ms.saturating_sub(since) < DRIFT_REST_MS {
            return;
        }
        let small = anchor
            .iter()
            .zip(self.offset)
            .zip(DRIFT_MAX_OFFSET)
            .all(|((held, offset), limit)| (held - offset).abs() < limit);
        if !small {
            return;
        }
        let pull = 1.0 - (-millis_to_secs(dt_ms) / DRIFT_TIME_CONSTANT_SECS).exp();
        for (offset, anchor) in self.offset.iter_mut().zip(anchor) {
            *offset += (anchor - *offset) * pull;
        }
    }
}

/// The per-axis median of a set of poses.
fn median_pose(samples: &[[f32; 6]]) -> [f32; 6] {
    let mut median = [0.0; 6];
    let mut column = Vec::with_capacity(samples.len());
    for (axis, out) in median.iter_mut().enumerate() {
        column.clear();
        column.extend(samples.iter().filter_map(|sample| sample.get(axis).copied()));
        column.sort_by(f32::total_cmp);
        *out = column.get(column.len() / 2).copied().unwrap_or(0.0);
    }
    median
}

/// Whether axis `index` of `[yaw, pitch, roll, x, y, z]` is a rotation.
pub fn is_rotation(index: usize) -> bool {
    index < ROTATION_AXES
}

/// Milliseconds to seconds for the drift guard's short steps.
#[expect(clippy::cast_precision_loss, reason = "a gap between frames is far inside f32's exact-integer range")]
fn millis_to_secs(millis: u64) -> f32 {
    millis as f32 / 1000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn axis() -> AxisConfig {
        AxisConfig { enabled: true, deadzone: 1.0, gain: 3.0, limit: 40.0, cap: 120.0 }
    }

    #[test]
    fn the_curve_is_exactly_zero_inside_the_deadzone() {
        for value in [0.0, 0.5, -0.99, 1.0, -1.0] {
            assert!(map_axis(value, &axis(), 0.35).abs() < f32::EPSILON, "{value}");
        }
    }

    #[test]
    fn the_curve_is_odd() {
        for value in [1.5, 5.0, 17.0, 39.0, 80.0] {
            let sum = map_axis(value, &axis(), 0.35) + map_axis(-value, &axis(), 0.35);
            assert!(sum.abs() < 1e-4, "{value}");
        }
    }

    #[test]
    fn the_curve_is_monotonic_and_continuous_at_the_deadzone_edge() {
        let mut previous = 0.0;
        let mut value = 0.0;
        while value <= 60.0 {
            let mapped = map_axis(value, &axis(), 0.35);
            assert!(mapped >= previous - 1e-5, "monotonic at {value}");
            assert!(mapped - previous < 0.5, "no step at {value}");
            previous = mapped;
            value += 0.05;
        }
        let just_past = map_axis(1.0 + 1e-3, &axis(), 0.35);
        assert!(just_past > 0.0 && just_past < 1e-2, "continuous at the edge: {just_past}");
    }

    #[test]
    fn the_curve_reaches_gain_times_span_at_the_limit_and_is_capped() {
        let at_limit = map_axis(40.0, &axis(), 0.35);
        assert!((at_limit - 3.0 * 39.0).abs() < 1e-3, "{at_limit}");
        let capped = AxisConfig { cap: 50.0, ..axis() };
        assert!((map_axis(40.0, &capped, 0.35) - 50.0).abs() < 1e-4);
        assert!((map_axis(-400.0, &capped, 0.35) + 50.0).abs() < 1e-4);
    }

    #[test]
    fn a_disabled_axis_sends_nothing() {
        let off = AxisConfig { enabled: false, ..axis() };
        assert!(map_axis(25.0, &off, 0.35).abs() < f32::EPSILON);
        assert!(map_axis(f32::NAN, &axis(), 0.35).abs() < f32::EPSILON);
    }

    #[test]
    fn the_automatic_centre_is_the_median_of_a_steady_second() {
        let mut centre = Centre::default();
        for frame in 0..40_u64 {
            let wobble = if frame == 7 { 30.0 } else { 0.0 };
            centre.observe(frame * 33, [5.0 + wobble, -12.0, 0.0, 20.0, 0.0, -700.0], true, false, true);
        }
        assert!(centre.is_established());
        let centred = centre.centred([5.0, -12.0, 0.0, 20.0, 0.0, -700.0]);
        assert!(centred.iter().all(|value| value.abs() < 1e-4), "{centred:?}");
    }

    #[test]
    fn a_gap_restarts_the_automatic_centre() {
        let mut centre = Centre::default();
        for frame in 0..20_u64 {
            centre.observe(frame * 33, [1.0; 6], true, false, true);
        }
        // Lost for two seconds, then steady again: the second only counts from here.
        for frame in 0..20_u64 {
            centre.observe(2700 + frame * 33, [2.0; 6], true, false, true);
        }
        assert!(!centre.is_established(), "not yet a continuous second");
        for frame in 20..40_u64 {
            centre.observe(2700 + frame * 33, [2.0; 6], true, false, true);
        }
        assert!(centre.is_established());
        assert!(centre.centred([2.0; 6]).iter().all(|value| value.abs() < 1e-4));
    }

    #[test]
    fn recentre_takes_the_pose_instantly() {
        let mut centre = Centre::default();
        centre.recentre([10.0, 2.0, 0.0, 15.0, 0.0, -650.0]);
        assert!(centre.is_established());
        let centred = centre.centred([12.0, 2.0, 0.0, 15.0, 0.0, -650.0]);
        assert!((centred[0] - 2.0).abs() < 1e-5);
    }

    /// Simulates `seconds` of tracking at 30 fps with the head held at `raw`.
    fn hold(centre: &mut Centre, from_ms: u64, seconds: u64, raw: [f32; 6]) -> u64 {
        let frames = seconds * 30;
        for frame in 0..frames {
            centre.observe(from_ms + frame * 33, raw, true, true, true);
        }
        from_ms + frames * 33
    }

    #[test]
    fn the_drift_guard_absorbs_a_small_long_rest() {
        let mut centre = Centre::default();
        centre.recentre([0.0; 6]);
        let settled = [5.0, 0.0, 0.0, 30.0, 0.0, 0.0];
        let at = hold(&mut centre, 0, 29, settled);
        assert!((centre.centred(settled)[0] - 5.0).abs() < 1e-4, "nothing before thirty seconds");
        hold(&mut centre, at, 60, settled);
        let left = centre.centred(settled)[0];
        assert!(left < 2.5 && left > 0.5, "about a time constant later the gap has mostly closed: {left}");
    }

    #[test]
    fn the_drift_guard_leaves_a_deliberate_stare_alone() {
        let mut centre = Centre::default();
        centre.recentre([0.0; 6]);
        let stare = [20.0, 0.0, 0.0, 0.0, 0.0, 0.0];
        hold(&mut centre, 0, 120, stare);
        assert!((centre.centred(stare)[0] - 20.0).abs() < 1e-4);
    }

    #[test]
    fn the_drift_guard_is_off_when_switched_off() {
        let mut centre = Centre::default();
        centre.recentre([0.0; 6]);
        let settled = [5.0, 0.0, 0.0, 0.0, 0.0, 0.0];
        for frame in 0..3600_u64 {
            centre.observe(frame * 33, settled, true, true, false);
        }
        assert!((centre.centred(settled)[0] - 5.0).abs() < 1e-4);
    }

    #[test]
    fn only_the_first_three_axes_are_rotations() {
        assert!((0..6).filter(|index| is_rotation(*index)).eq(0..3));
    }

    #[test]
    fn the_middle_third_leans_nothing_and_the_edges_ten_degrees() {
        let third = 1.0 / 3.0;
        for across in [0.0, 0.2, -0.33, third] {
            assert!(lean_yaw(across, third, 10.0).abs() < 1e-5, "{across}");
        }
        assert!((lean_yaw(-1.0, third, 10.0) - 10.0).abs() < 1e-5, "the left edge pans the view left");
        assert!((lean_yaw(1.0, third, 10.0) + 10.0).abs() < 1e-5);
        assert!((lean_yaw(1.6, third, 10.0) + 10.0).abs() < 1e-5, "bounded past the edge");
        assert!((lean_yaw(-2.0 / 3.0, third, 10.0) - 5.0).abs() < 1e-5, "halfway out, half the lean");
        assert!(lean_yaw(f32::NAN, third, 10.0).abs() < f32::EPSILON);
    }

    #[test]
    fn the_head_takes_over_from_ten_to_twenty_degrees() {
        assert!((lean_weight(0.0) - 1.0).abs() < f32::EPSILON);
        assert!((lean_weight(-10.0) - 1.0).abs() < f32::EPSILON);
        assert!((lean_weight(15.0) - 0.5).abs() < 1e-5);
        assert!(lean_weight(-20.0).abs() < f32::EPSILON && lean_weight(45.0).abs() < f32::EPSILON);
    }

    #[test]
    fn a_glance_comes_in_softly_and_a_turn_unchanged() {
        let at = |yaw: f32| soften_glance([yaw, 1.0, 0.0, 0.0, 0.0, 0.0]);
        assert!((at(2.5)[0] - 1.25).abs() < 1e-5, "half strength at half the soft zone");
        assert!((at(-2.5)[0] + 1.25).abs() < 1e-5, "odd");
        assert!((at(5.0)[0] - 5.0).abs() < 1e-5 && (at(12.0)[0] - 12.0).abs() < 1e-5);
        assert!((at(2.5)[1] - 1.0).abs() < f32::EPSILON, "only yaw is softened");
    }

    /// Eyes switched on with a passing fit and a Natural lean.
    fn leaning() -> GazeConfig {
        GazeConfig {
            enabled: true,
            fit: Some(crate::config::GazeFitConfig {
                version: crate::config::GAZE_FIT_VERSION,
                miss_deg: 2.0,
                miss: 0.1,
                ..crate::config::GazeFitConfig::default()
            }),
            ..GazeConfig::default()
        }
    }

    #[test]
    fn the_lean_settles_toward_a_fixation_and_holds_through_a_blink() {
        let gaze = leaning();
        let mut lean = Lean::default();
        let mut now = 0;
        let mut run = |lean: &mut Lean, frames: u64, fixation: Option<[f32; 2]>, yaw: f32| {
            let mut out = 0.0;
            for _ in 0..frames {
                now += 33;
                out = lean.step(now, &resting(fixation), yaw, &gaze);
            }
            out
        };
        let first = run(&mut lean, 3, Some([-1.0, 0.0]), 0.0);
        assert!(first.abs() < 1e-5, "a tenth of a second in, still gliding through the dead zone: {first}");
        let gliding = run(&mut lean, 6, Some([-1.0, 0.0]), 0.0);
        assert!(gliding > 0.0 && gliding < 5.0, "a settle, not a jump: {gliding}");
        let settled = run(&mut lean, 150, Some([-1.0, 0.0]), 0.0);
        assert!((settled - 10.0).abs() < 0.1, "five seconds on the left edge: {settled}");
        let held = run(&mut lean, 30, None, 0.0);
        assert!((held - 10.0).abs() < 0.1, "a second of unseen eyes holds: {held}");
        let turned = run(&mut lean, 1, Some([-1.0, 0.0]), 25.0);
        assert!(turned.abs() < 1e-5, "the head is looking: {turned}");
    }

    #[test]
    fn without_a_passing_fit_the_lean_eases_away() {
        let mut gaze = leaning();
        let mut lean = Lean::default();
        let mut now = 0;
        let right = resting(Some([1.0, 0.0]));
        for _ in 0..150 {
            now += 33;
            lean.step(now, &right, 0.0, &gaze);
        }
        gaze.fit = Some(crate::config::GazeFitConfig { miss: 0.5, ..gaze.fit.expect("set above") });
        assert!(!gaze.leans(), "a miss wider than the dead zone does not lean");
        let wide_in_degrees = crate::config::GazeFitConfig { miss: 0.1, miss_deg: 3.0, ..gaze.fit.expect("set above") };
        assert!(!wide_in_degrees.passes(gaze.dead_zone), "nor one outside the plan's 2.5°");
        let next = lean.step(now + 33, &right, 0.0, &gaze);
        assert!(next < -8.0, "eases rather than jumps: {next}");
        let mut last = next;
        for frame in 2..200 {
            last = lean.step(now + frame * 33, &right, 0.0, &gaze);
        }
        assert!(last.abs() < 1e-3, "and is gone: {last}");
    }

    /// Eyes resting on `fixation`, both in, reading exactly it.
    fn resting(fixation: Option<[f32; 2]>) -> LeanEyes {
        LeanEyes { fixation, both_across: fixation.map(|[across, _]| across), moving: false }
    }

    /// Deterministic noise, uniform-ish in ±`amplitude`, for frame `n`.
    fn jitter(n: u64, amplitude: f32) -> f32 {
        let phase = f32::from(u16::try_from(n % 10_007).unwrap_or(0));
        amplitude * ((phase * 2.399).sin() * 0.6 + (phase * 0.913).cos() * 0.4)
    }

    /// The zones' answers to `frames` of eyes at `across` give or take
    /// `noise`, a frame every 33 ms from `*now`, with a saccade first —
    /// the jump to it — when `jump` is set; every zone in force, in order.
    fn look(zones: &mut Zones, now: &mut u64, frames: u64, across: f32, noise: f32, jump: bool) -> Vec<Zone> {
        let mut seen = Vec::new();
        for frame in 0..frames {
            *now += 33;
            let moving = jump && frame < 5;
            seen.push(zones.step(*now, Some(across + jitter(*now / 33, noise)), moving));
        }
        seen
    }

    /// How many times the zone changed over `seen`, from `start`.
    fn changes(start: Zone, seen: &[Zone]) -> usize {
        let mut last = start;
        seen.iter().filter(|zone| std::mem::replace(&mut last, **zone) != **zone).count()
    }

    #[test]
    fn eyes_resting_on_a_boundary_do_not_flick_the_zone() {
        let (mut zones, mut now) = (Zones::default(), 0);
        let hovering = look(&mut zones, &mut now, 600, ZONE_EDGE, 0.12, true);
        assert_eq!(changes(Zone::Middle, &hovering), 0, "twenty seconds on the boundary from the middle");
        let taken = look(&mut zones, &mut now, 40, 0.65, 0.05, true);
        assert_eq!(*taken.last().expect("frames"), Zone::Right, "a clear look right is taken");
        let hovering = look(&mut zones, &mut now, 600, ZONE_EDGE, 0.12, true);
        assert_eq!(changes(Zone::Right, &hovering), 0, "and the boundary from the right side holds it too");
        let back = look(&mut zones, &mut now, 40, 0.0, 0.05, true);
        assert_eq!(*back.last().expect("frames"), Zone::Middle);
    }

    #[test]
    fn a_zone_needs_a_fixation_held_past_the_margin() {
        let (mut zones, mut now) = (Zones::default(), 0);
        let glance = look(&mut zones, &mut now, 13, 0.8, 0.0, true);
        assert!(glance.iter().all(|zone| *zone == Zone::Middle), "a glance of 430 ms changes nothing");
        let held = look(&mut zones, &mut now, 30, 0.8, 0.0, true);
        let at = held.iter().position(|zone| *zone == Zone::Right).expect("taken");
        // Five frames of saccade, 300 ms of fixation, then 200 ms of hold.
        assert!((18..=22).contains(&at), "after the fixation and the hold: frame {at}");
        let (mut short, mut now) = (Zones::default(), 0);
        let shy = look(&mut short, &mut now, 60, ZONE_EDGE + ZONE_MARGIN - 0.02, 0.0, true);
        assert!(shy.iter().all(|zone| *zone == Zone::Middle), "a look just short of the margin stays");
        let one_eye: Vec<Zone> = (0..60)
            .map(|_| {
                now += 33;
                short.step(now, None, false)
            })
            .collect();
        assert!(one_eye.iter().all(|zone| *zone == Zone::Middle), "frames without both eyes say nothing");
    }

    #[test]
    fn the_right_zone_is_found_through_six_degrees_of_noise() {
        // Flynn's 34-inch screen at 70 cm: the ±0.6 dots sit ±19° out, so a
        // half-screen is about 30° and 6° about a fifth of it.
        let six_degrees = 6.0 / 30.0;
        let (mut zones, mut now) = (Zones::default(), 0);
        let sequence = [Zone::Left, Zone::Middle, Zone::Right, Zone::Left, Zone::Right, Zone::Middle, Zone::Left];
        let mut zone = Zone::Middle;
        for wanted in sequence {
            let seen = look(&mut zones, &mut now, 45, wanted.across() * 2.0 / 3.0, six_degrees, true);
            assert_eq!(*seen.last().expect("frames"), wanted, "a second and a half at the middle of {wanted:?}");
            assert!(changes(zone, &seen) <= 1, "one change per look at most: {seen:?}");
            zone = wanted;
        }
    }

    #[test]
    fn the_rough_lean_leans_all_or_nothing_of_its_amount() {
        let mut gaze = leaning();
        gaze.rough = true;
        gaze.lean = crate::config::GazeLean::Subtle;
        gaze.fit =
            Some(crate::config::GazeFitConfig { miss_deg: 7.0, miss: 0.6, miss_across: 0.3, ..gaze.fit.expect("set") });
        assert!(gaze.leans(), "a fit outside 2.5° whose miss across is inside a third of the half-screen");
        let mut lean = Lean::default();
        let mut now = 0;
        let mut run = |lean: &mut Lean, frames: u64, across: f32| {
            let mut out = 0.0;
            for frame in 0..frames {
                now += 33;
                let eyes = LeanEyes { both_across: Some(across), moving: frame < 5, ..resting(Some([across, 0.0])) };
                out = lean.step(now, &eyes, 0.0, &gaze);
            }
            out
        };
        assert!(run(&mut lean, 150, 0.25).abs() < 1e-5, "inside the middle third: nothing");
        let settled = run(&mut lean, 200, -0.55);
        assert!((settled - 5.0).abs() < 0.05, "the left third: the Subtle lean's whole 5°, not a share: {settled}");
        assert!((run(&mut lean, 200, -0.95) - 5.0).abs() < 0.05, "and no more further out");
        assert_eq!(lean.zone(), Zone::Left);
        gaze.fit = Some(crate::config::GazeFitConfig { miss_across: 0.45, ..gaze.fit.expect("set") });
        assert!(!gaze.leans(), "a miss across wider than a third of the half-screen does not lean");
    }
}
