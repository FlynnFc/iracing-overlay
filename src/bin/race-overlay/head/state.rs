// Rust guideline compliant 2026-02-16

//! Attention: is the driver looking, and what does the view do if not.
//!
//! Head tracking that follows every movement is unusable in a car: the view
//! swings when the driver takes a drink, glances at a button box or leans out
//! of the seat. This module decides, frame by frame, which of four states the
//! driver is in, and each state says exactly what the sim sees:
//!
//! | State | Entered when | The view |
//! | --- | --- | --- |
//! | Tracking | the face is back and steady | follows the head (after a blend) |
//! | Hold | the face is lost for a frame | holds the last output |
//! | Drink | the mouth is covered, the eyes are not | freezes where it was before the hand rose |
//! | Away | looking away, at the frame's edge, or lost for 1.5 s | eases to centre |
//!
//! Every way out of a state blends or eases in output space — linear
//! interpolation from what the sim saw to where it should be — so no
//! transition ever makes the view jump. All timings are milliseconds, so the
//! camera's frame rate does not change the feel. The machine is pure: it is
//! handed a clock and the frame's signals, and returns the output; it has no
//! I/O and is tested on scripted sequences.
//!
//! What counts as looking away, and as a covered mouth, is a setting
//! ([`Rules`]): the plan's values by default, moved by the settings page's
//! calibration (`head::calibrate`) or by hand. [`Rules::thresholds`] holds
//! every value, however odd, to a range where the way back from Away sits
//! strictly inside the way out, so no setting can make the two chase each
//! other.
//!
//! With the eyes switched on (`head::gaze`), both eyes off the screen for
//! the same 150 ms is looking away too, however still the head — a phone in
//! the lap, a glance at a passenger — and coming back from Away also wants
//! the eyes on the screen. Eyes the tracker cannot judge (one hidden, the two
//! disagreeing, the head turned too far to read them) change nothing.

use std::collections::VecDeque;
use std::ops::RangeInclusive;

use head_link::LinkState;

/// How confident the face must be, frame after frame, to leave Hold or Drink.
const RECOVER_CONFIDENCE: f32 = 0.6;

/// How many consecutive confident frames end a Hold.
const HOLD_RECOVER_FRAMES: u32 = 2;

/// The blend from a Hold back to the live view, in milliseconds.
const HOLD_BLEND_MS: u64 = 250;

/// How long a Hold lasts before the driver is taken to be Away.
const HOLD_TIMEOUT_MS: u64 = 1500;

/// Every ease to centre except the long drink's, in milliseconds.
const EASE_TO_CENTRE_MS: u64 = 400;

/// How long the mouth must stay covered before it is a Drink.
pub const DRINK_ONSET_MS: u64 = 150;

/// How far before the onset the frozen view is taken from.
///
/// The hand rising toward the mouth disturbs the solve before it covers
/// anything, so the view is frozen where it was a quarter-second earlier.
const DRINK_LOOKBACK_MS: u64 = 250;

/// How quickly the view settles onto that earlier, undisturbed output.
///
/// The few degrees the rising hand moved the view are taken back over a
/// tenth of a second rather than in one frame, so the freeze never snaps.
const DRINK_SETTLE_MS: u64 = 100;

/// A Drink this long becomes a centred view, in milliseconds…
const DRINK_EASE_AFTER_MS: u64 = 4000;

/// …eased over this long.
const DRINK_EASE_MS: u64 = 1000;

/// How long the mouth must be clear (and the face confident) to end a Drink.
const DRINK_CLEAR_MS: u64 = 200;

/// The blend from a Drink back to the live view.
const DRINK_BLEND_MS: u64 = 300;

/// How long the face may be lost during a Drink before it is Away.
const DRINK_LOST_MS: u64 = 1500;

/// How long looking away (or sitting at the frame's edge) lasts before Away.
const AWAY_ONSET_MS: u64 = 150;

/// How confident the face must be to come back from Away.
const AWAY_RETURN_CONFIDENCE: f32 = 0.7;

/// How long the driver must be back, facing forward, to leave Away.
const AWAY_RETURN_MS: u64 = 330;

/// The blend from Away back to the live view.
const AWAY_BLEND_MS: u64 = 500;

/// Facing forward again, for leaving Away: yaw inside ±30°…
const AWAY_RETURN_MAX_YAW_DEG: f32 = 30.0;

/// …no more than 15° down (pitch above −15°)…
const AWAY_RETURN_MAX_DOWN_DEG: f32 = 15.0;

/// …and every translation inside 70 % of its configured limit.
const AWAY_RETURN_TRANSLATION_FRACTION: f32 = 0.7;

/// A derived way back from Away sits within this fraction of its look-away
/// threshold.
///
/// The plan's return thresholds (30°, 70 % of each limit) sit inside the
/// look-away ones at the defaults, but not for every slider position: a
/// look-away angle of 25°, or a lean limit above about 430 mm, would put the
/// way back past the way out, and a head held there would bounce between
/// Away and Tracking every half second. Two thirds keeps a margin at any
/// setting and leaves the defaults exactly as the plan has them (two thirds
/// of 45° is 30°). A way back the driver set — by calibration or by hand —
/// is held by [`MIN_HYSTERESIS_DEG`] and [`MIN_HYSTERESIS_MM`] instead.
const AWAY_RETURN_HYSTERESIS: f32 = 2.0 / 3.0;

/// The least a rotation's way back sits inside its way out, in degrees.
///
/// A still head's filtered pose wanders by about a degree frame to frame, so
/// a three-degree band is one that noise does not cross: a head held
/// anywhere stays in whichever state it is in. Calibration keeps its
/// thresholds at least this far apart, so it never meets this clamp.
pub const MIN_HYSTERESIS_DEG: f32 = 3.0;

/// The same for a lean, in millimetres: the filtered x wanders by a few
/// millimetres at rest.
pub const MIN_HYSTERESIS_MM: f32 = 20.0;

/// No rotation's way out is tighter than this, in degrees: any closer and a
/// glance at the mirror is looking away. At least twice
/// [`MIN_HYSTERESIS_DEG`], so the way back always has room.
const MIN_AWAY_DEG: f32 = 10.0;

/// No lean's way out is tighter than this, in millimetres — a lean past the
/// A-pillar is 100 mm and more. At least twice [`MIN_HYSTERESIS_MM`].
const MIN_AWAY_MM: f32 = 50.0;

/// No lean's way out is further than this, in millimetres: a metre is out of
/// the seat and out of the frame, which `at_edge` catches anyway.
const MAX_AWAY_MM: f32 = 1000.0;

const _: () = assert!(MIN_AWAY_DEG >= 2.0 * MIN_HYSTERESIS_DEG && MIN_AWAY_MM >= 2.0 * MIN_HYSTERESIS_MM);

/// The plan's look-away yaw, in degrees: the default for
/// [`Rules::look_away_yaw_deg`] and for the settings file's `look_away_yaw`.
pub const LOOK_AWAY_YAW_DEG: f32 = 45.0;

/// Looking down further than this, in degrees below straight ahead, is
/// looking away: at the wheel, a button box, a lap. The plan's default.
pub const LOOK_DOWN_DEG: f32 = 25.0;

/// Leaning sideways past this, in millimetres, is leaving the cockpit view,
/// not looking past an A-pillar. The plan's default.
pub const LEAN_OUT_MM: f32 = 300.0;

/// Sitting back further than this, in millimetres, is sitting back from the
/// wheel, not driving. The plan's default.
pub const LEAN_BACK_MM: f32 = 350.0;

/// The mouth counts as covered with the lower face's confidence below this…
///
/// The plan's default; calibration moves it within [`LOWER_COVERED_RANGE`].
pub const LOWER_COVERED_BELOW: f32 = 0.35;

/// …while the eyes and brows stay above this.
pub const UPPER_VISIBLE_ABOVE: f32 = 0.55;

/// Where the covered threshold may sit, whoever set it.
///
/// A tracked face reads 0.82–0.93 overall in evening room light
/// (`--head-dump`, 2026-10-10). Above 0.6 a dim but uncovered mouth would
/// count as a drink and freeze the view for as long as it stayed dim; below
/// 0.2 the mouth must all but vanish before the view freezes, by which time
/// the rising hand has moved it.
pub const LOWER_COVERED_RANGE: RangeInclusive<f32> = 0.2..=0.6;

/// The x, y and z input limits the plan's axis table starts with, in
/// millimetres — the defaults for [`Rules::translation_limits_mm`].
pub const TRANSLATION_LIMITS_MM: [f32; 3] = [250.0, 150.0, 250.0];

/// Turning: the way out is held between 10° and a full half-turn.
const YAW_BOUNDS: Bounds =
    Bounds { floor: MIN_AWAY_DEG, ceiling: 180.0, gap: MIN_HYSTERESIS_DEG, fallback: LOOK_AWAY_YAW_DEG };

/// Looking down: between 10° and straight down.
const DOWN_BOUNDS: Bounds =
    Bounds { floor: MIN_AWAY_DEG, ceiling: 90.0, gap: MIN_HYSTERESIS_DEG, fallback: LOOK_DOWN_DEG };

/// Leaning sideways.
const LEAN_BOUNDS: Bounds =
    Bounds { floor: MIN_AWAY_MM, ceiling: MAX_AWAY_MM, gap: MIN_HYSTERESIS_MM, fallback: LEAN_OUT_MM };

/// Sitting back.
const SIT_BACK_BOUNDS: Bounds =
    Bounds { floor: MIN_AWAY_MM, ceiling: MAX_AWAY_MM, gap: MIN_HYSTERESIS_MM, fallback: LEAN_BACK_MM };

/// How much output history is kept for the drink freeze to look back into.
const HISTORY_MS: u64 = 500;

/// The blend a recentre gets, so even a deliberate recentre glides.
const RECENTRE_BLEND_MS: u64 = 250;

/// The centred view.
const CENTRE: [f32; 6] = [0.0; 6];

/// What the driver is doing, as the status chip names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Attention {
    /// The view follows the head.
    Tracking,
    /// The face was lost for a moment; the view holds.
    Hold,
    /// Something covers the mouth; the view is frozen.
    Drink,
    /// Not looking at the screen; the view eases to centre.
    #[default]
    Away,
}

impl Attention {
    /// The chip's word for the state.
    pub fn word(self) -> &'static str {
        match self {
            Self::Tracking => "TRACKING",
            Self::Hold => "HOLD",
            Self::Drink => "DRINK",
            Self::Away => "AWAY",
        }
    }

    /// The state as the link carries it to the DLL.
    pub fn link_state(self) -> LinkState {
        match self {
            Self::Tracking => LinkState::Tracking,
            Self::Hold => LinkState::Hold,
            Self::Drink => LinkState::Drink,
            Self::Away => LinkState::Away,
        }
    }
}

/// What one frame says about the face. Absent when the face is lost.
#[derive(Debug, Clone, Copy)]
pub struct Signals {
    /// Mean landmark confidence over all 66 points.
    pub face_conf: f32,
    /// Mean confidence over brows, eyes and nose bridge (points 17–47).
    pub upper_conf: f32,
    /// Mean confidence over mouth (48–65) and chin (5–11).
    pub lower_conf: f32,
    /// The face is within 4 % of the frame's edge, or too small to trust.
    pub at_edge: bool,
    /// The face is comfortably inside the frame — a wider margin than
    /// `at_edge`, so a face hovering at the edge does not flicker in and out.
    pub clear_of_edge: bool,
    /// The centred, filtered pose, `[yaw, pitch, roll, x, y, z]`.
    pub pose: [f32; 6],
    /// What the sim would see if the view followed the head (and the eyes'
    /// lean) this frame.
    pub output: [f32; 6],
    /// Whether both eyes are on the screen. `None` — the eyes switched off,
    /// or not judged this frame — changes nothing. (Where on the screen they
    /// rest is the mapping's, not the machine's: it reaches the view through
    /// `output`, as the eyes' lean — see `head::mapping::Lean`.)
    pub gaze_on_screen: Option<bool>,
}

impl Signals {
    /// The mouth is covered while the eyes are not: a drink, a hand.
    fn mouth_covered(&self, limits: &Thresholds) -> bool {
        self.lower_conf < limits.lower_covered_below && self.upper_conf > UPPER_VISIBLE_ABOVE
    }

    /// Turned, bowed or leaned too far to be looking at the screen — or,
    /// with the eyes switched on, both eyes off it.
    fn looking_away(&self, limits: &Thresholds) -> bool {
        let [yaw, pitch, _, x, _, z] = self.pose;
        yaw.abs() > limits.yaw.away
            || -pitch > limits.down.away
            || x.abs() > limits.lean.away
            || -z > limits.sit_back.away
            || self.gaze_on_screen == Some(false)
    }

    /// Facing the screen squarely enough to come back from Away: inside
    /// every way back, each of which sits inside its way out — and the eyes
    /// on the screen, when they can be judged.
    fn facing_forward(&self, limits: &Thresholds) -> bool {
        let [yaw, pitch, _, x, y, z] = self.pose;
        yaw.abs() < limits.yaw.within
            && -pitch < limits.down.within
            && x.abs() < limits.lean.within
            && y.abs() < limits.rise_within_mm
            && z.abs() < limits.sit_back.within
            && self.gaze_on_screen != Some(false)
    }
}

/// The settings the machine reads.
///
/// Built from the settings every step, so a slider or a calibration applies
/// on the next frame. Thresholds are magnitudes: degrees turned, degrees
/// down, millimetres leaned. The machine never reads these fields directly
/// but through [`Rules::thresholds`], which makes them safe.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rules {
    /// Whether a covered mouth is a Drink; off, it is simply a lost face.
    pub drink_detection: bool,
    /// Yaw past this is looking away, in degrees.
    pub look_away_yaw_deg: f32,
    /// Yaw back inside this ends an Away; `None` derives it (30° at 45°).
    pub return_yaw_deg: Option<f32>,
    /// Looking down further than this, in degrees, is looking away.
    pub look_down_deg: f32,
    /// Looking down less than this ends an Away; `None` derives it (15°).
    pub return_down_deg: Option<f32>,
    /// Leaning sideways further than this, in millimetres, is looking away.
    pub lean_out_mm: f32,
    /// A lean back inside this ends an Away; `None` derives it (175 mm).
    pub return_lean_mm: Option<f32>,
    /// Sitting back further than this, in millimetres, is away.
    pub lean_back_mm: f32,
    /// The lower face's confidence below this, eyes visible, is a covered
    /// mouth.
    pub lower_covered_below: f32,
    /// The x, y and z input limits, in millimetres.
    pub translation_limits_mm: [f32; 3],
}

impl Default for Rules {
    /// The plan's rules, exactly as they were before any of them was a
    /// setting.
    fn default() -> Self {
        Self {
            drink_detection: true,
            look_away_yaw_deg: LOOK_AWAY_YAW_DEG,
            return_yaw_deg: None,
            look_down_deg: LOOK_DOWN_DEG,
            return_down_deg: None,
            lean_out_mm: LEAN_OUT_MM,
            return_lean_mm: None,
            lean_back_mm: LEAN_BACK_MM,
            lower_covered_below: LOWER_COVERED_BELOW,
            translation_limits_mm: TRANSLATION_LIMITS_MM,
        }
    }
}

impl Rules {
    /// The thresholds the machine applies: these rules, made safe.
    ///
    /// Every way out is clamped to a sane range (a value that is not a
    /// number falls back to the plan's). Every way back is the setting if
    /// there is one, else the plan's rule — the plan's value, tightened to
    /// two thirds of the way out — and then held at least
    /// [`MIN_HYSTERESIS_DEG`] (or [`MIN_HYSTERESIS_MM`]) inside the way out
    /// and at least that far from straight ahead, so it is always strictly
    /// inside and always reachable. At the defaults nothing is clamped and
    /// the result is exactly the plan's table.
    #[must_use]
    pub fn thresholds(&self) -> Thresholds {
        let [x_limit, y_limit, z_limit] =
            self.translation_limits_mm.map(|limit| limit.abs() * AWAY_RETURN_TRANSLATION_FRACTION);
        let two_thirds = |away: f32| away * AWAY_RETURN_HYSTERESIS;
        let rise_within = if y_limit.is_finite() {
            y_limit.max(MIN_HYSTERESIS_MM)
        } else {
            TRANSLATION_LIMITS_MM[1] * AWAY_RETURN_TRANSLATION_FRACTION
        };
        let lower_covered_below = if self.lower_covered_below.is_finite() {
            self.lower_covered_below.clamp(*LOWER_COVERED_RANGE.start(), *LOWER_COVERED_RANGE.end())
        } else {
            LOWER_COVERED_BELOW
        };
        Thresholds {
            yaw: YAW_BOUNDS.band(self.look_away_yaw_deg, self.return_yaw_deg, |away| {
                AWAY_RETURN_MAX_YAW_DEG.min(two_thirds(away))
            }),
            down: DOWN_BOUNDS
                .band(self.look_down_deg, self.return_down_deg, |away| AWAY_RETURN_MAX_DOWN_DEG.min(two_thirds(away))),
            lean: LEAN_BOUNDS.band(self.lean_out_mm, self.return_lean_mm, |away| x_limit.min(two_thirds(away))),
            sit_back: SIT_BACK_BOUNDS.band(self.lean_back_mm, None, |away| z_limit.min(two_thirds(away))),
            rise_within_mm: rise_within,
            lower_covered_below,
        }
    }
}

/// One kind of look's two thresholds, as magnitudes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Band {
    /// Past this is looking away.
    pub away: f32,
    /// Back inside this (with everything else) ends an Away.
    pub within: f32,
}

/// The thresholds the machine applies — see [`Rules::thresholds`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Thresholds {
    /// Turning, in degrees either way.
    pub yaw: Band,
    /// Looking down, in degrees below straight ahead.
    pub down: Band,
    /// Leaning sideways, in millimetres either way.
    pub lean: Band,
    /// Sitting back, in millimetres; the way back is either way.
    pub sit_back: Band,
    /// Rising or sinking inside this, in millimetres, to end an Away. There
    /// is no way out on this axis: standing up shows as the frame's edge.
    pub rise_within_mm: f32,
    /// The lower face's confidence below this, eyes visible, is a covered
    /// mouth.
    pub lower_covered_below: f32,
}

/// The range one kind of look's thresholds are held to, and its fallback.
#[derive(Debug, Clone, Copy)]
struct Bounds {
    /// The tightest the way out may be: at least twice `gap`.
    floor: f32,
    /// The loosest the way out may be.
    ceiling: f32,
    /// The least the way back sits inside the way out, and from zero.
    gap: f32,
    /// The way out when the setting is not a number.
    fallback: f32,
}

impl Bounds {
    /// The way out from `away`, and the way back from `within` or, absent,
    /// `derive(way out)`, both made safe — see [`Rules::thresholds`].
    fn band(self, away: f32, within: Option<f32>, derive: impl FnOnce(f32) -> f32) -> Band {
        let away = if away.is_finite() { away.abs().clamp(self.floor, self.ceiling) } else { self.fallback };
        let within = within.filter(|value| value.is_finite()).unwrap_or_else(|| derive(away));
        let within = if within.is_finite() { within.abs() } else { away * AWAY_RETURN_HYSTERESIS };
        // `floor >= 2 * gap` (asserted above) keeps this range non-empty.
        Band { away, within: within.clamp(self.gap, away - self.gap) }
    }
}

/// A straight-line move in output space from `from` to some target.
#[derive(Debug, Clone, Copy)]
struct Ramp {
    from: [f32; 6],
    start_ms: u64,
    duration_ms: u64,
}

impl Ramp {
    /// Where the ramp toward `target` is at `now_ms`.
    fn toward(&self, target: [f32; 6], now_ms: u64) -> [f32; 6] {
        let progress = if self.duration_ms == 0 {
            1.0
        } else {
            (millis(now_ms.saturating_sub(self.start_ms)) / millis(self.duration_ms)).clamp(0.0, 1.0)
        };
        let mut position = self.from;
        for (value, target) in position.iter_mut().zip(target) {
            *value += (target - *value) * progress;
        }
        position
    }

    /// Whether the ramp has arrived.
    fn done(&self, now_ms: u64) -> bool {
        now_ms.saturating_sub(self.start_ms) >= self.duration_ms
    }
}

/// Tracking's memory: an entry blend, and how long each way out has held.
#[derive(Debug, Clone, Copy)]
struct TrackingPhase {
    blend: Option<Ramp>,
    covered_since: Option<u64>,
    away_since: Option<u64>,
}

/// Hold's memory.
#[derive(Debug, Clone, Copy)]
struct HoldPhase {
    since: u64,
    held: [f32; 6],
    good_frames: u32,
}

/// Drink's memory.
#[derive(Debug, Clone, Copy)]
struct DrinkPhase {
    since: u64,
    frozen: [f32; 6],
    settle: Ramp,
    clear_since: Option<u64>,
    lost_since: Option<u64>,
}

/// Away's memory.
#[derive(Debug, Clone, Copy)]
struct AwayPhase {
    ease: Ramp,
    good_since: Option<u64>,
}

/// One of the four states, with what it needs to remember.
#[derive(Debug, Clone, Copy)]
enum Phase {
    Tracking(TrackingPhase),
    Hold(HoldPhase),
    Drink(DrinkPhase),
    Away(AwayPhase),
}

/// The attention state machine.
///
/// Starts Away and centred: switching head tracking on never moves the view
/// until the driver is found facing forward.
#[derive(Debug, Clone)]
pub struct Machine {
    phase: Phase,
    /// What the sim was last sent.
    last_output: [f32; 6],
    /// Recent outputs with their times, newest last, for the drink freeze.
    history: VecDeque<(u64, [f32; 6])>,
}

impl Default for Machine {
    fn default() -> Self {
        Self {
            phase: Phase::Away(AwayPhase {
                ease: Ramp { from: CENTRE, start_ms: 0, duration_ms: 0 },
                good_since: None,
            }),
            last_output: CENTRE,
            history: VecDeque::new(),
        }
    }
}

impl Machine {
    /// The current state.
    pub fn attention(&self) -> Attention {
        match self.phase {
            Phase::Tracking(_) => Attention::Tracking,
            Phase::Hold(_) => Attention::Hold,
            Phase::Drink(_) => Attention::Drink,
            Phase::Away(_) => Attention::Away,
        }
    }

    /// What the sim was last sent.
    pub fn output(&self) -> [f32; 6] {
        self.last_output
    }

    /// Advances to `now_ms` with this frame's signals and returns the output.
    ///
    /// `signals` is `None` when the face is lost: no detection, too little
    /// confidence, or a rejected pose solve. With drink detection off, a
    /// covered mouth counts as lost too.
    pub fn step(&mut self, now_ms: u64, signals: Option<&Signals>, rules: &Rules) -> [f32; 6] {
        let limits = rules.thresholds();
        let signals = signals.filter(|frame| rules.drink_detection || !frame.mouth_covered(&limits));
        let output = match self.phase {
            Phase::Tracking(phase) => self.step_tracking(now_ms, signals, &limits, phase),
            Phase::Hold(phase) => self.step_hold(now_ms, signals, phase),
            Phase::Drink(phase) => self.step_drink(now_ms, signals, &limits, phase),
            Phase::Away(phase) => self.step_away(now_ms, signals, &limits, phase),
        };
        self.record(now_ms, output);
        output
    }

    /// Goes Away from wherever the view is, easing to centre — what losing the
    /// camera does, since there is nothing left to track.
    pub fn force_away(&mut self, now_ms: u64) {
        if !matches!(self.phase, Phase::Away(_)) {
            let ease = Ramp { from: self.last_output, start_ms: now_ms, duration_ms: EASE_TO_CENTRE_MS };
            self.phase = Phase::Away(AwayPhase { ease, good_since: None });
        }
    }

    /// Glides the view to the live output after a recentre moved it.
    pub fn smooth_recentre(&mut self, now_ms: u64) {
        if let Phase::Tracking(phase) = self.phase {
            let blend = Ramp { from: self.last_output, start_ms: now_ms, duration_ms: RECENTRE_BLEND_MS };
            self.phase = Phase::Tracking(TrackingPhase { blend: Some(blend), ..phase });
        }
    }

    fn step_tracking(
        &mut self,
        now_ms: u64,
        signals: Option<&Signals>,
        limits: &Thresholds,
        phase: TrackingPhase,
    ) -> [f32; 6] {
        let Some(frame) = signals else {
            let held = self.last_output;
            self.phase = Phase::Hold(HoldPhase { since: now_ms, held, good_frames: 0 });
            return held;
        };
        let covered_since = since_while(frame.mouth_covered(limits), phase.covered_since, now_ms);
        let away_since = since_while(frame.looking_away(limits) || frame.at_edge, phase.away_since, now_ms);
        if let Some(onset) = covered_since.filter(|onset| now_ms.saturating_sub(*onset) >= DRINK_ONSET_MS) {
            let frozen = self.output_at(onset.saturating_sub(DRINK_LOOKBACK_MS));
            let settle = Ramp { from: self.last_output, start_ms: now_ms, duration_ms: DRINK_SETTLE_MS };
            self.phase =
                Phase::Drink(DrinkPhase { since: now_ms, frozen, settle, clear_since: None, lost_since: None });
            return settle.from;
        }
        if away_since.is_some_and(|since| now_ms.saturating_sub(since) >= AWAY_ONSET_MS) {
            let ease = Ramp { from: self.last_output, start_ms: now_ms, duration_ms: EASE_TO_CENTRE_MS };
            self.phase = Phase::Away(AwayPhase { ease, good_since: None });
            return ease.from;
        }
        let blend = phase.blend.filter(|ramp| !ramp.done(now_ms));
        let output = blend.map_or(frame.output, |ramp| ramp.toward(frame.output, now_ms));
        self.phase = Phase::Tracking(TrackingPhase { blend, covered_since, away_since });
        output
    }

    fn step_hold(&mut self, now_ms: u64, signals: Option<&Signals>, phase: HoldPhase) -> [f32; 6] {
        let confident = signals.is_some_and(|frame| frame.face_conf >= RECOVER_CONFIDENCE);
        let good_frames = if confident { phase.good_frames.saturating_add(1) } else { 0 };
        if good_frames >= HOLD_RECOVER_FRAMES {
            let blend = Ramp { from: phase.held, start_ms: now_ms, duration_ms: HOLD_BLEND_MS };
            self.phase = Phase::Tracking(TrackingPhase { blend: Some(blend), covered_since: None, away_since: None });
            return phase.held;
        }
        if now_ms.saturating_sub(phase.since) >= HOLD_TIMEOUT_MS {
            let ease = Ramp { from: phase.held, start_ms: now_ms, duration_ms: EASE_TO_CENTRE_MS };
            self.phase = Phase::Away(AwayPhase { ease, good_since: None });
            return phase.held;
        }
        self.phase = Phase::Hold(HoldPhase { good_frames, ..phase });
        phase.held
    }

    fn step_drink(
        &mut self,
        now_ms: u64,
        signals: Option<&Signals>,
        limits: &Thresholds,
        phase: DrinkPhase,
    ) -> [f32; 6] {
        let lost_since = since_while(signals.is_none(), phase.lost_since, now_ms);
        let clear = signals.is_some_and(|frame| !frame.mouth_covered(limits) && frame.face_conf >= RECOVER_CONFIDENCE);
        let clear_since = since_while(clear, phase.clear_since, now_ms);
        let current = drink_output(&phase, now_ms);
        if clear_since.is_some_and(|since| now_ms.saturating_sub(since) >= DRINK_CLEAR_MS) {
            let blend = Ramp { from: current, start_ms: now_ms, duration_ms: DRINK_BLEND_MS };
            self.phase = Phase::Tracking(TrackingPhase { blend: Some(blend), covered_since: None, away_since: None });
            return current;
        }
        if lost_since.is_some_and(|since| now_ms.saturating_sub(since) >= DRINK_LOST_MS) {
            let ease = Ramp { from: current, start_ms: now_ms, duration_ms: EASE_TO_CENTRE_MS };
            self.phase = Phase::Away(AwayPhase { ease, good_since: None });
            return current;
        }
        self.phase = Phase::Drink(DrinkPhase { clear_since, lost_since, ..phase });
        current
    }

    fn step_away(&mut self, now_ms: u64, signals: Option<&Signals>, limits: &Thresholds, phase: AwayPhase) -> [f32; 6] {
        let returning = signals.is_some_and(|frame| {
            frame.face_conf >= AWAY_RETURN_CONFIDENCE
                && frame.clear_of_edge
                && !frame.looking_away(limits)
                && frame.facing_forward(limits)
        });
        let good_since = since_while(returning, phase.good_since, now_ms);
        let current = phase.ease.toward(CENTRE, now_ms);
        if good_since.is_some_and(|since| now_ms.saturating_sub(since) >= AWAY_RETURN_MS) {
            let blend = Ramp { from: current, start_ms: now_ms, duration_ms: AWAY_BLEND_MS };
            self.phase = Phase::Tracking(TrackingPhase { blend: Some(blend), covered_since: None, away_since: None });
            return current;
        }
        self.phase = Phase::Away(AwayPhase { good_since, ..phase });
        current
    }

    /// Remembers what the sim was sent, keeping [`HISTORY_MS`] of it.
    fn record(&mut self, now_ms: u64, output: [f32; 6]) {
        self.last_output = output;
        self.history.push_back((now_ms, output));
        while self.history.front().is_some_and(|(at, _)| now_ms.saturating_sub(*at) > HISTORY_MS) {
            self.history.pop_front();
        }
    }

    /// What the sim was sent at `at_ms`: the newest output no later than it,
    /// or the oldest kept if the history does not reach back that far.
    fn output_at(&self, at_ms: u64) -> [f32; 6] {
        self.history
            .iter()
            .rev()
            .find(|(when, _)| *when <= at_ms)
            .or_else(|| self.history.front())
            .map_or(self.last_output, |(_, output)| *output)
    }
}

/// The Drink's output: frozen (after settling), then eased to centre once
/// the drink has gone on for [`DRINK_EASE_AFTER_MS`].
fn drink_output(phase: &DrinkPhase, now_ms: u64) -> [f32; 6] {
    let ease_from = phase.since.saturating_add(DRINK_EASE_AFTER_MS);
    if now_ms < ease_from {
        return phase.settle.toward(phase.frozen, now_ms);
    }
    Ramp { from: phase.frozen, start_ms: ease_from, duration_ms: DRINK_EASE_MS }.toward(CENTRE, now_ms)
}

/// Since when `condition` has held: kept while it holds, reset when it ends.
fn since_while(condition: bool, since: Option<u64>, now_ms: u64) -> Option<u64> {
    condition.then_some(since.unwrap_or(now_ms))
}

/// Milliseconds as `f32`, for ramp progress.
#[expect(clippy::cast_precision_loss, reason = "ramp lengths and elapsed times are seconds, exact in f32")]
fn millis(value: u64) -> f32 {
    value as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A frame every 33 ms: a 30 fps camera.
    const FRAME_MS: u64 = 33;

    fn rules(drink_detection: bool) -> Rules {
        Rules { drink_detection, ..Rules::default() }
    }

    /// A confident, forward-facing face whose live output is `yaw` on the
    /// yaw axis.
    fn face(yaw: f32) -> Signals {
        Signals {
            face_conf: 0.9,
            upper_conf: 0.9,
            lower_conf: 0.9,
            at_edge: false,
            clear_of_edge: true,
            pose: [yaw / 3.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            output: [yaw, 0.0, 0.0, 0.0, 0.0, 0.0],
            gaze_on_screen: None,
        }
    }

    /// The same face with the eyes judged: on the screen or off it.
    fn eyes(yaw: f32, on_screen: bool) -> Signals {
        Signals { gaze_on_screen: Some(on_screen), ..face(yaw) }
    }

    /// The same face with the eyes not judged this frame.
    fn eyes_unknown(yaw: f32) -> Signals {
        Signals { gaze_on_screen: None, ..face(yaw) }
    }

    /// The same face with the mouth covered.
    fn drinking(yaw: f32) -> Signals {
        Signals { lower_conf: 0.1, ..face(yaw) }
    }

    /// Looking down at the wheel's buttons.
    fn looking_down(yaw: f32) -> Signals {
        Signals { pose: [yaw / 3.0, -40.0, 0.0, 0.0, 0.0, 0.0], ..face(yaw) }
    }

    /// A machine driven frame by frame, with everything it did recorded.
    struct Script {
        machine: Machine,
        rules: Rules,
        now_ms: u64,
        trace: Vec<(u64, Attention, [f32; 6])>,
    }

    impl Script {
        /// Starts tracking a face whose output is `yaw`, settled.
        fn tracking(yaw: f32, drink_detection: bool) -> Self {
            let mut script = Self::with(rules(drink_detection));
            script.run(1500, |_| Some(face(yaw)));
            assert_eq!(script.state(), Attention::Tracking);
            assert!((script.yaw() - yaw).abs() < 1e-4, "settled on the live output");
            script
        }

        /// A fresh machine under `rules`, not yet stepped.
        fn with(rules: Rules) -> Self {
            Self { machine: Machine::default(), rules, now_ms: 0, trace: Vec::new() }
        }

        /// Runs `duration_ms` of frames, each given its time since the start.
        fn run(&mut self, duration_ms: u64, signals: impl Fn(u64) -> Option<Signals>) {
            let start = self.now_ms;
            while self.now_ms < start + duration_ms {
                self.now_ms += FRAME_MS;
                let frame = signals(self.now_ms - start);
                let output = self.machine.step(self.now_ms, frame.as_ref(), &self.rules);
                self.trace.push((self.now_ms, self.machine.attention(), output));
            }
        }

        fn state(&self) -> Attention {
            self.machine.attention()
        }

        fn yaw(&self) -> f32 {
            self.machine.output()[0]
        }

        /// The largest frame-to-frame change in any output axis since `from`.
        fn max_step_since(&self, from: usize) -> f32 {
            self.trace[from..]
                .windows(2)
                .map(|pair| pair[0].2.iter().zip(pair[1].2).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max))
                .fold(0.0, f32::max)
        }

        /// Whether `state` appeared at any point since `from`.
        fn visited(&self, from: usize, state: Attention) -> bool {
            self.trace[from..].iter().any(|(_, seen, _)| *seen == state)
        }

        /// How many times the state changed between Tracking and Away since
        /// `from`, either way.
        fn away_switches_since(&self, from: usize) -> usize {
            self.trace[from..]
                .windows(2)
                .filter(|pair| {
                    let (before, after) = (pair[0].1, pair[1].1);
                    before != after
                        && matches!(before, Attention::Tracking | Attention::Away)
                        && matches!(after, Attention::Tracking | Attention::Away)
                })
                .count()
        }
    }

    /// A confident face with one pose axis at `value`, everything else
    /// centred.
    fn posed(axis: usize, value: f32) -> Signals {
        let mut pose = [0.0; 6];
        pose[axis] = value;
        Signals { pose, ..face(0.0) }
    }

    #[test]
    fn a_three_second_drink_freezes_before_the_hand_and_blends_back() {
        let mut script = Script::tracking(30.0, true);
        let mark = script.trace.len();
        // The hand rises for 200 ms, nudging the solve; then covers the mouth
        // for three seconds while the solve is pulled further off.
        script.run(200, |elapsed| Some(face(30.0 + millis(elapsed) / 33.0)));
        script.run(3000, |elapsed| Some(drinking((37.0 + millis(elapsed) / 33.0).min(50.0))));
        assert!(script.visited(mark, Attention::Drink));
        assert_eq!(script.state(), Attention::Drink);
        assert!((script.yaw() - 30.0).abs() < 0.01, "frozen at the pre-hand output, not {}", script.yaw());
        // Mouth clear again, looking slightly elsewhere.
        script.run(1000, |_| Some(face(35.0)));
        assert_eq!(script.state(), Attention::Tracking);
        assert!((script.yaw() - 35.0).abs() < 1e-3);
        assert!(script.max_step_since(mark) < 5.0, "no jump: {}", script.max_step_since(mark));
    }

    #[test]
    fn a_glance_at_the_button_box_eases_to_centre_and_comes_back() {
        let mut script = Script::tracking(30.0, true);
        let mark = script.trace.len();
        script.run(1000, |_| Some(looking_down(30.0)));
        assert_eq!(script.state(), Attention::Away);
        assert!(script.yaw().abs() < 1e-4, "eased all the way to centre");
        script.run(1500, |_| Some(face(30.0)));
        assert_eq!(script.state(), Attention::Tracking);
        assert!((script.yaw() - 30.0).abs() < 1e-3);
        // A 30° change over a 400 ms ease is under 2.5° a frame.
        assert!(script.max_step_since(mark) < 3.0, "{}", script.max_step_since(mark));
    }

    #[test]
    fn a_glance_shorter_than_the_onset_is_followed() {
        let mut script = Script::tracking(30.0, true);
        let mark = script.trace.len();
        script.run(99, |_| Some(looking_down(30.0)));
        script.run(500, |_| Some(face(30.0)));
        assert!(!script.visited(mark, Attention::Away));
    }

    #[test]
    fn a_two_frame_glitch_holds_and_resumes() {
        let mut script = Script::tracking(20.0, true);
        let mark = script.trace.len();
        script.run(2 * FRAME_MS, |_| None);
        assert_eq!(script.state(), Attention::Hold);
        assert!((script.yaw() - 20.0).abs() < 1e-4, "the last output, unchanged");
        script.run(1000, |_| Some(face(22.0)));
        assert_eq!(script.state(), Attention::Tracking);
        assert!((script.yaw() - 22.0).abs() < 1e-3);
        assert!(!script.visited(mark, Attention::Away));
        assert!(script.max_step_since(mark) < 0.5, "{}", script.max_step_since(mark));
    }

    #[test]
    fn a_ten_second_absence_eases_to_centre_and_returns() {
        let mut script = Script::tracking(25.0, true);
        let mark = script.trace.len();
        script.run(1000, |_| None);
        assert_eq!(script.state(), Attention::Hold);
        assert!((script.yaw() - 25.0).abs() < 1e-4);
        script.run(9000, |_| None);
        assert_eq!(script.state(), Attention::Away);
        assert!(script.yaw().abs() < 1e-4);
        script.run(1500, |_| Some(face(25.0)));
        assert_eq!(script.state(), Attention::Tracking);
        assert!((script.yaw() - 25.0).abs() < 1e-3);
        assert!(script.max_step_since(mark) < 3.0, "{}", script.max_step_since(mark));
    }

    #[test]
    fn a_long_drink_eases_to_centre() {
        let mut script = Script::tracking(30.0, true);
        let mark = script.trace.len();
        script.run(4000, |_| Some(drinking(30.0)));
        assert_eq!(script.state(), Attention::Drink);
        assert!((script.yaw() - 30.0).abs() < 1e-3, "still frozen inside four seconds of drink");
        script.run(1500, |_| Some(drinking(30.0)));
        assert_eq!(script.state(), Attention::Drink, "a drink, however long, is still a drink");
        assert!(script.yaw().abs() < 1e-4, "eased to centre after four seconds");
        assert!(script.max_step_since(mark) < 1.5, "a 1 s ease: {}", script.max_step_since(mark));
    }

    #[test]
    fn with_drink_detection_off_a_covered_mouth_is_a_lost_face() {
        let mut script = Script::tracking(30.0, false);
        let mark = script.trace.len();
        script.run(3000, |_| Some(drinking(30.0)));
        assert!(!script.visited(mark, Attention::Drink));
        assert!(script.visited(mark, Attention::Hold));
        assert_eq!(script.state(), Attention::Away);
        assert!(script.yaw().abs() < 1e-4);
    }

    #[test]
    fn leaning_out_of_the_frame_is_away_and_stays_away() {
        let mut script = Script::tracking(10.0, true);
        // The machine is born Away and the constructor tracks out of it, so
        // look only for the Away this run causes.
        let mark = script.trace.len();
        script.run(1500, |_| Some(Signals { at_edge: true, clear_of_edge: false, ..face(10.0) }));
        assert_eq!(script.state(), Attention::Away);
        let entered =
            mark + script.trace[mark..].iter().position(|(_, state, _)| *state == Attention::Away).expect("went away");
        assert!(!script.visited(entered, Attention::Tracking), "no bouncing back while at the edge");
    }

    #[test]
    fn a_head_held_past_a_low_look_away_angle_stays_away() {
        let mut script = Script::tracking(30.0, true);
        script.rules.look_away_yaw_deg = 25.0;
        let mark = script.trace.len();
        // A 27° head turn: past the 25° setting, and nowhere near the way
        // back, which two thirds of it puts at under 17°.
        script.run(3000, |_| Some(face(81.0)));
        assert_eq!(script.state(), Attention::Away);
        let entered =
            mark + script.trace[mark..].iter().position(|(_, state, _)| *state == Attention::Away).expect("went away");
        assert!(!script.visited(entered, Attention::Tracking), "no bouncing at the threshold");
    }

    #[test]
    fn losing_the_camera_eases_to_centre() {
        let mut script = Script::tracking(30.0, true);
        let mark = script.trace.len();
        script.machine.force_away(script.now_ms);
        script.run(1000, |_| None);
        assert_eq!(script.state(), Attention::Away);
        assert!(script.yaw().abs() < 1e-4);
        assert!(script.max_step_since(mark) < 3.0);
    }

    #[test]
    fn a_recentre_glides_rather_than_jumps() {
        let mut script = Script::tracking(30.0, true);
        let mark = script.trace.len();
        script.machine.smooth_recentre(script.now_ms);
        // Recentred on the current pose: the live output is now zero.
        script.run(500, |_| Some(face(0.0)));
        assert!(script.yaw().abs() < 1e-3);
        assert!(script.max_step_since(mark) < 5.0, "{}", script.max_step_since(mark));
    }

    #[test]
    fn a_fresh_machine_stays_centred_until_the_driver_faces_forward() {
        let mut machine = Machine::default();
        let rules = rules(true);
        assert_eq!(machine.attention(), Attention::Away);
        for frame in 1..=5 {
            let output = machine.step(frame * FRAME_MS, Some(&looking_down(30.0)), &rules);
            assert!(output.iter().all(|value| value.abs() < f32::EPSILON));
        }
        assert_eq!(machine.attention(), Attention::Away);
    }

    #[test]
    fn the_default_rules_are_the_plans_table() {
        let limits = Rules::default().thresholds();
        let band = |away: f32, within: f32| Band { away, within };
        assert_eq!(limits.yaw, band(45.0, 30.0), "away past 45°, back inside 30°");
        assert_eq!(limits.down, band(25.0, 15.0), "away below −25°, back above −15°");
        assert_eq!(limits.lean, band(300.0, 175.0), "away past 300 mm, back inside 70 % of the 250 mm limit");
        assert_eq!(limits.sit_back, band(350.0, 175.0));
        assert!((limits.rise_within_mm - 105.0).abs() < 1e-4, "70 % of the 150 mm limit");
        assert!((limits.lower_covered_below - 0.35).abs() < f32::EPSILON);
    }

    #[test]
    fn a_set_way_back_is_used_as_given_while_it_stays_inside() {
        let set = |return_yaw_deg: f32| {
            Rules { look_away_yaw_deg: 38.0, return_yaw_deg: Some(return_yaw_deg), ..Rules::default() }.thresholds().yaw
        };
        let band = |within: f32| Band { away: 38.0, within };
        assert_eq!(set(31.0), band(31.0), "a calibrated pair is taken as it is");
        assert_eq!(set(40.0), band(35.0), "past the way out: pulled three degrees inside it");
        assert_eq!(set(-5.0), band(5.0), "a sign slip is read as the magnitude it names");
        assert_eq!(set(0.0), band(MIN_HYSTERESIS_DEG), "never unreachable from straight ahead");
    }

    #[test]
    fn no_setting_makes_away_and_tracking_chase_each_other() {
        let plan = Rules::default();
        let pathological = [
            plan,
            Rules { look_away_yaw_deg: 0.0, return_yaw_deg: Some(90.0), ..plan },
            Rules { look_away_yaw_deg: 25.0, return_yaw_deg: Some(25.0), look_down_deg: 5.0, ..plan },
            Rules { look_down_deg: 12.0, return_down_deg: Some(-12.0), lean_out_mm: 60.0, ..plan },
            Rules { lean_out_mm: -40.0, return_lean_mm: Some(1e9), lean_back_mm: 0.0, ..plan },
            Rules {
                look_away_yaw_deg: f32::NAN,
                return_yaw_deg: Some(f32::INFINITY),
                look_down_deg: f32::NEG_INFINITY,
                return_lean_mm: Some(f32::NAN),
                lower_covered_below: f32::NAN,
                translation_limits_mm: [0.0, f32::NAN, -10.0],
                ..plan
            },
            Rules { look_away_yaw_deg: 1e9, return_yaw_deg: Some(1e9), translation_limits_mm: [1e6; 3], ..plan },
        ];
        // Turning either way, looking down, leaning either way, sitting
        // back: each held still at every distance from centre, give or take
        // two fifths of the least hysteresis — more than a still head moves.
        let sweeps = [
            (0, 1.0, 1.5, MIN_HYSTERESIS_DEG),
            (0, -1.0, 1.5, MIN_HYSTERESIS_DEG),
            (1, -1.0, 1.0, MIN_HYSTERESIS_DEG),
            (3, 1.0, 12.0, MIN_HYSTERESIS_MM),
            (3, -1.0, 12.0, MIN_HYSTERESIS_MM),
            (5, -1.0, 12.0, MIN_HYSTERESIS_MM),
        ];
        for rules in pathological {
            let limits = rules.thresholds();
            for band in [limits.yaw, limits.down, limits.lean, limits.sit_back] {
                assert!(band.away.is_finite() && band.within.is_finite(), "{rules:?} gave {band:?}");
                assert!(band.within > 0.0 && band.within < band.away, "{rules:?} gave {band:?}");
            }
            assert!(LOWER_COVERED_RANGE.contains(&limits.lower_covered_below));
            for (axis, sign, step, gap) in sweeps {
                for distance in 0..=90_u8 {
                    let held = sign * step * f32::from(distance);
                    let mut script = Script::with(rules);
                    script.run(1000, |_| Some(face(0.0)));
                    assert_eq!(script.state(), Attention::Tracking, "a centred face always comes back: {rules:?}");
                    let mark = script.trace.len();
                    script.run(3000, |elapsed| {
                        let wobble = if (elapsed / FRAME_MS).is_multiple_of(2) { 0.4 } else { -0.4 };
                        Some(posed(axis, held + wobble * gap))
                    });
                    assert!(
                        script.away_switches_since(mark) <= 1,
                        "axis {axis} held at {held} bounced under {rules:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_calibrated_look_down_angle_is_where_away_starts() {
        let mut script = Script::tracking(30.0, true);
        let mark = script.trace.len();
        // 18° down: inside the plan's 25°, so followed…
        script.run(1000, |_| Some(posed(1, -18.0)));
        assert!(!script.visited(mark, Attention::Away));
        // …and past a calibrated 15°, so away.
        script.rules.look_down_deg = 15.0;
        script.run(1000, |_| Some(posed(1, -18.0)));
        assert_eq!(script.state(), Attention::Away);
    }

    #[test]
    fn a_calibrated_covered_threshold_decides_what_a_drink_is() {
        // A bottle that dims the lower face only to 0.45.
        let sipping = |_: u64| Some(Signals { lower_conf: 0.45, ..face(30.0) });
        let mut script = Script::tracking(30.0, true);
        let mark = script.trace.len();
        script.run(1000, sipping);
        assert!(!script.visited(mark, Attention::Drink), "not covered at the plan's 0.35");
        script.rules.lower_covered_below = 0.5;
        script.run(1000, sipping);
        assert_eq!(script.state(), Attention::Drink, "covered at a calibrated 0.5");
        assert!((script.yaw() - 30.0).abs() < 1e-3, "frozen where it was");
    }

    #[test]
    fn eyes_off_the_screen_with_the_head_still_are_away() {
        let mut script = Script::tracking(10.0, true);
        let mark = script.trace.len();
        // A phone in the lap: the head barely moves, the eyes drop.
        script.run(99, |_| Some(eyes(10.0, false)));
        assert_eq!(script.state(), Attention::Tracking, "not before 150 ms");
        script.run(1000, |_| Some(eyes(10.0, false)));
        assert_eq!(script.state(), Attention::Away);
        assert!(script.yaw().abs() < 1e-4, "eased to centre");
        assert!(script.max_step_since(mark) < 3.0, "{}", script.max_step_since(mark));
    }

    #[test]
    fn a_glance_off_the_screen_shorter_than_the_onset_is_followed() {
        let mut script = Script::tracking(10.0, true);
        let mark = script.trace.len();
        script.run(99, |_| Some(eyes(10.0, false)));
        script.run(500, |_| Some(eyes(10.0, true)));
        assert!(!script.visited(mark, Attention::Away));
    }

    #[test]
    fn coming_back_from_away_wants_the_eyes_on_the_screen() {
        let mut script = Script::tracking(10.0, true);
        script.run(1000, |_| Some(eyes(10.0, false)));
        assert_eq!(script.state(), Attention::Away);
        // Head forward again but the eyes still on the phone: still away.
        let mark = script.trace.len();
        script.run(2000, |_| Some(eyes(10.0, false)));
        assert!(!script.visited(mark, Attention::Tracking));
        script.run(1500, |_| Some(eyes(10.0, true)));
        assert_eq!(script.state(), Attention::Tracking);
        assert!((script.yaw() - 10.0).abs() < 1e-3);
    }

    #[test]
    fn eyes_that_cannot_be_judged_change_nothing() {
        // A hidden eye while tracking: no look away, however long.
        let mut script = Script::tracking(10.0, true);
        let mark = script.trace.len();
        script.run(3000, |_| Some(eyes_unknown(10.0)));
        assert!(!script.visited(mark, Attention::Away));
        // And from Away, unknown eyes do not hold the return back.
        script.run(1000, |_| Some(looking_down(10.0)));
        assert_eq!(script.state(), Attention::Away);
        script.run(1500, |_| Some(eyes_unknown(10.0)));
        assert_eq!(script.state(), Attention::Tracking);
    }

    #[test]
    fn eyes_flickering_between_judged_and_not_never_reach_the_onset() {
        // Off the screen every other frame, unknown between: the onset
        // restarts each time, as a look shorter than 150 ms would.
        let mut script = Script::tracking(10.0, true);
        let mark = script.trace.len();
        script.run(3000, |elapsed| {
            Some(if (elapsed / FRAME_MS).is_multiple_of(2) { eyes(10.0, false) } else { eyes_unknown(10.0) })
        });
        assert!(!script.visited(mark, Attention::Away));
    }

    #[test]
    fn every_state_has_a_word_and_a_link_state() {
        for (attention, word, link) in [
            (Attention::Tracking, "TRACKING", LinkState::Tracking),
            (Attention::Hold, "HOLD", LinkState::Hold),
            (Attention::Drink, "DRINK", LinkState::Drink),
            (Attention::Away, "AWAY", LinkState::Away),
        ] {
            assert_eq!(attention.word(), word);
            assert_eq!(attention.link_state(), link);
        }
    }
}
