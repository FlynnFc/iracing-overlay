// Rust guideline compliant 2026-02-16

//! Calibrating attention: thresholds from what the driver does, not numbers.
//!
//! The plan's thresholds — away past 45° of turn, 25° down or 300 mm of
//! lean, a drink below 0.35 lower-face confidence — suit most seats and need
//! no tuning. Some drivers turn further for an apex than others, have a
//! button box the camera sees as "down", or drink from a bottle the camera
//! barely notices. Calibration lets the driver *show* the difference instead
//! of guessing a number:
//!
//! - **Racing look** — "this is as far as I look while racing": the head
//!   held at the furthest apex or mirror look.
//! - **Look away** — "this is me looking away": at someone beside the rig, a
//!   phone, a button box, down at the wheel.
//! - **Sip** — a drink, taken the way it is taken mid-race.
//!
//! A look capture gives the driver [`LOOK_SETTLE`] to get into the look
//! (they may not see the screen once they have), then takes the median of
//! each axis over [`LOOK_HOLD`]. From a racing look and a look away, every
//! axis the look away moved past the racing look by its minimum gap gets a
//! way out at the midpoint and a way back a quarter of the gap past the
//! racing look ([`pair`]); the other axes are left as they were. A sip sets
//! the covered threshold midway between the lower face at rest and the
//! bottom of the dip ([`sip`]). The settings page's setup assistant builds
//! each look from several captures — left, right and down at the wheel; to
//! the side and below the screen — with [`Request::Widen`], which keeps the
//! furthest of each axis, so the maths is the same however a look was shown.
//!
//! Calibration is optional and moves only thresholds: the state machine
//! still debounces every transition and blends every change of view, so a
//! threshold applied mid-look eases the view rather than jumping it.
//! Everything here is pure — samples in, settings out — and tested on
//! synthetic samples; `HeadControl` feeds it the tracker's recent samples
//! and the app saves what it changes.

use std::fmt::{self, Display, Formatter};
use std::ops::RangeInclusive;
use std::time::{Duration, Instant};

use super::state::{self, Band, Thresholds, UPPER_VISIBLE_ABOVE};
use crate::config::{AttentionConfig, HeadConfig};

/// Time to get into a look after pressing its button, before recording.
///
/// Long enough to turn and settle; short enough that holding the look for
/// the whole capture — three seconds with [`LOOK_HOLD`] — is no effort.
pub const LOOK_SETTLE: Duration = Duration::from_secs(2);

/// How long a look is recorded. Its median is the capture: about 16–30
/// frames, enough that a glitch or two cannot move it.
pub const LOOK_HOLD: Duration = Duration::from_secs(1);

/// How long the lower face is read at rest, before **Take a sip** was
/// pressed: the driver was looking at the button, mouth clear.
pub const SIP_REST: Duration = Duration::from_secs(1);

/// The longest a sip capture watches for a sip.
pub const SIP_WINDOW: Duration = Duration::from_secs(10);

/// A sip capture ends early once the mouth has been clear this long after a
/// drink was seen.
pub const SIP_CLEAR: Duration = Duration::from_millis(500);

/// Where a calibrated look-away yaw may land, in degrees — the settings
/// slider's range too, so the slider never clamps a calibrated value.
///
/// 15° is a driver with very small head movements; 90° is a look over the
/// shoulder, past which the camera has long lost the face.
pub const LOOK_AWAY_YAW_RANGE: RangeInclusive<f32> = 15.0..=90.0;

/// After the hold ends, the capture waits this long for the tracker's last
/// frames of it to arrive before deciding.
const FINISH_GRACE: Duration = Duration::from_millis(150);

/// A capture needs at least this many tracked frames…
const MIN_TRACKED_FRAMES: usize = 5;

/// …and the face tracked in at least one frame in this many.
const TRACKED_ONE_IN: usize = 3;

/// The way back sits this share of the gap past the racing look: inside the
/// racing range coming back is immediate; three quarters of the gap still
/// separate it from the way out.
const RETURN_SHARE: f32 = 0.25;

/// The lower face must fall this far below its resting confidence for a
/// sip to have shown anything: above the frame-to-frame wander of a still,
/// uncovered mouth (a few hundredths).
const MIN_DIP: f32 = 0.12;

/// How a kind of look is calibrated.
#[derive(Debug, Clone, Copy)]
struct AxisSpec {
    /// The least gap between the two looks that can be told apart.
    min_gap: f32,
    /// Where the way out may be set.
    min: f32,
    max: f32,
    /// The least the way back sits inside the way out: the machine's own
    /// floor, so the machine takes a calibrated pair exactly as it is.
    hysteresis: f32,
}

/// Turning: 8° is the least two looks can differ by and still be told
/// apart through the filter's lag and a degree of jitter either side.
const TURN: AxisSpec = AxisSpec {
    min_gap: 8.0,
    min: *LOOK_AWAY_YAW_RANGE.start(),
    max: *LOOK_AWAY_YAW_RANGE.end(),
    hysteresis: state::MIN_HYSTERESIS_DEG,
};

/// Looking down: the same gap; from 10° (the dash, nearly) to 60° (a lap).
const DOWN: AxisSpec = AxisSpec { min_gap: 8.0, min: 10.0, max: 60.0, hysteresis: state::MIN_HYSTERESIS_DEG };

/// Leaning: 40 mm is twice the machine's lean hysteresis; from 60 mm (more
/// than breathing sways) to 500 mm (the axis table's largest limit).
const LEAN: AxisSpec = AxisSpec { min_gap: 40.0, min: 60.0, max: 500.0, hysteresis: state::MIN_HYSTERESIS_MM };

/// One tracker step's reading, kept for calibration.
#[derive(Debug, Clone, Copy)]
pub struct Sample {
    /// When the tracker stepped.
    pub at: Instant,
    /// The face, if one was tracked (and centred) on this frame.
    pub face: Option<Reading>,
    /// What the eyes said, while they are read — the eyes' own calibration
    /// (`head::gaze_fit`) and `--head-dump` read it.
    pub gaze: Option<super::gaze::GazeFrame>,
}

/// What one tracked frame said about the face.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Reading {
    /// The centred, filtered pose, `[yaw, pitch, roll, x, y, z]`.
    pub pose: [f32; 6],
    /// Mean confidence over brows, eyes and nose bridge.
    pub upper_conf: f32,
    /// Mean confidence over mouth and chin.
    pub lower_conf: f32,
}

/// A held look, as magnitudes: how far it turned, looked down and leaned.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Extent {
    /// Degrees turned, either way.
    pub turn: f32,
    /// Degrees below straight ahead; looking up counts as zero.
    pub down: f32,
    /// Millimetres leaned, either way.
    pub lean: f32,
}

impl Extent {
    /// Each axis the further of the two looks: how far both reach together.
    ///
    /// The setup assistant shows the racing look as three captures — left,
    /// right and down at the wheel — and the look away as two. Each capture
    /// moves mostly one axis, so the furthest of each axis is the one look
    /// the driver was describing; [`pair`] then splits it exactly as it would
    /// a single capture.
    #[must_use]
    pub fn furthest(self, other: Self) -> Self {
        Self { turn: self.turn.max(other.turn), down: self.down.max(other.down), lean: self.lean.max(other.lean) }
    }
}

impl Display for Extent {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{:.0}\u{b0} turned, {:.0}\u{b0} down, {:.0} mm of lean", self.turn, self.down, self.lean)
    }
}

/// The face was tracked through too little of a capture to trust it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lost {
    /// Frames with a tracked face.
    pub tracked: usize,
    /// Frames in the capture.
    pub frames: usize,
}

impl Display for Lost {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Your face was tracked in {} of {} frames \u{2014} the camera has to see you through the capture. Nothing changed.",
            self.tracked, self.frames
        )
    }
}

/// The median look over `samples`.
///
/// # Errors
///
/// [`Lost`] when the face was tracked in fewer than five frames, or fewer
/// than one in three.
pub fn extent(samples: &[Sample]) -> Result<Extent, Lost> {
    let readings: Vec<Reading> = samples.iter().filter_map(|sample| sample.face).collect();
    if !enough(readings.len(), samples.len()) {
        return Err(Lost { tracked: readings.len(), frames: samples.len() });
    }
    let median_of = |value: fn(&Reading) -> f32| median(readings.iter().map(value).collect());
    Ok(Extent {
        turn: median_of(|reading| reading.pose[0].abs()),
        down: median_of(|reading| (-reading.pose[1]).max(0.0)),
        lean: median_of(|reading| reading.pose[3].abs()),
    })
}

/// A kind of look the thresholds distinguish.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Axis {
    /// Turning left or right.
    Turn,
    /// Looking down.
    Down,
    /// Leaning left or right.
    Lean,
}

impl Axis {
    /// All three, in the order results are given.
    const ALL: [Self; 3] = [Self::Turn, Self::Down, Self::Lean];

    fn spec(self) -> AxisSpec {
        match self {
            Self::Turn => TURN,
            Self::Down => DOWN,
            Self::Lean => LEAN,
        }
    }

    /// How a result names it.
    fn label(self) -> &'static str {
        match self {
            Self::Turn => "Turning",
            Self::Down => "Looking down",
            Self::Lean => "Leaning",
        }
    }

    /// This axis's magnitude in `look`.
    fn of(self, look: &Extent) -> f32 {
        match self {
            Self::Turn => look.turn,
            Self::Down => look.down,
            Self::Lean => look.lean,
        }
    }

    /// A value on this axis, with its unit.
    fn amount(self, value: f32) -> String {
        match self {
            Self::Turn | Self::Down => format!("{value:.0}\u{b0}"),
            Self::Lean => format!("{value:.0} mm"),
        }
    }
}

/// What a racing look and a look away set, axis by axis; `None` leaves an
/// axis as it was.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pair {
    pub turn: Option<Band>,
    pub down: Option<Band>,
    pub lean: Option<Band>,
}

impl Pair {
    fn band(&self, axis: Axis) -> Option<Band> {
        match axis {
            Axis::Turn => self.turn,
            Axis::Down => self.down,
            Axis::Lean => self.lean,
        }
    }

    /// Writes the pair's thresholds into `config`, leaving `None` axes be.
    pub fn apply(&self, config: &mut HeadConfig) {
        if let Some(band) = self.turn {
            config.look_away_yaw = band.away;
            config.attention.return_yaw = Some(band.within);
        }
        if let Some(band) = self.down {
            config.attention.look_down = band.away;
            config.attention.return_down = Some(band.within);
        }
        if let Some(band) = self.lean {
            config.attention.lean_out_mm = band.away;
            config.attention.return_lean_mm = Some(band.within);
        }
    }
}

impl Display for Pair {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let mut first = true;
        for axis in Axis::ALL {
            if let Some(band) = self.band(axis) {
                let gap = if first { "" } else { " " };
                write!(
                    f,
                    "{gap}{}: away beyond {}; back under {}.",
                    axis.label(),
                    axis.amount(band.away),
                    axis.amount(band.within)
                )?;
                first = false;
            }
        }
        Ok(())
    }
}

/// The two looks could not be told apart on any axis. Names the axis that
/// came nearest, with the two looks on it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NoSplit {
    pub axis: Axis,
    pub racing: f32,
    pub away: f32,
}

impl Display for NoSplit {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let spec = self.axis.spec();
        let gap = self.away - self.racing;
        let (racing, away) = (self.axis.amount(self.racing), self.axis.amount(self.away));
        if gap <= 0.0 {
            write!(
                f,
                "The look away was no further out than the racing look ({}: {away} against {racing}). Nothing changed.",
                self.axis.label()
            )
        } else if gap < spec.min_gap {
            write!(
                f,
                "Those two looks are only {} apart ({}) \u{2014} at least {} is needed to tell them apart. Nothing changed.",
                self.axis.amount(gap),
                self.axis.label().to_lowercase(),
                self.axis.amount(spec.min_gap)
            )
        } else {
            write!(
                f,
                "{}: {racing} and {away} cannot be split inside the {}\u{2013}{} the overlay allows. Nothing changed.",
                self.axis.label(),
                self.axis.amount(spec.min),
                self.axis.amount(spec.max)
            )
        }
    }
}

/// The thresholds a racing look and a look away set.
///
/// Per axis, with `gap` the look away's distance past the racing look: the
/// way out is the midpoint, the way back is the racing look plus a quarter
/// of the gap — held at least the machine's hysteresis inside the way out —
/// and both are rounded to a whole degree or millimetre. An axis whose gap
/// is under its minimum (8°, 8°, 40 mm), or whose midpoint falls outside its
/// range, is left alone.
///
/// # Errors
///
/// [`NoSplit`] when no axis could be set: the looks are too close, the look
/// away was not further out, or the midpoint is out of range.
pub fn pair(racing: &Extent, away: &Extent) -> Result<Pair, NoSplit> {
    let set = |axis: Axis| split(axis.of(racing), axis.of(away), axis.spec());
    let found = Pair { turn: set(Axis::Turn), down: set(Axis::Down), lean: set(Axis::Lean) };
    if Axis::ALL.into_iter().any(|axis| found.band(axis).is_some()) {
        return Ok(found);
    }
    let nearest = Axis::ALL
        .into_iter()
        .max_by(|first, second| {
            // How far each axis moved, either way, against its minimum gap:
            // the one the driver was showing.
            let reach = |axis: Axis| (axis.of(away) - axis.of(racing)).abs() / axis.spec().min_gap;
            reach(*first).total_cmp(&reach(*second))
        })
        .unwrap_or(Axis::Turn);
    Err(NoSplit { axis: nearest, racing: nearest.of(racing), away: nearest.of(away) })
}

/// One axis's thresholds from its racing and away magnitudes — see [`pair`].
fn split(racing: f32, away: f32, spec: AxisSpec) -> Option<Band> {
    let gap = away - racing;
    if gap.is_nan() || gap < spec.min_gap {
        return None;
    }
    let out = f32::midpoint(racing, away).round().clamp(spec.min, spec.max);
    if out <= racing || out >= away {
        return None;
    }
    // Every axis's `min` is at least twice its `hysteresis`, so this range is
    // never empty.
    let within = (racing + gap * RETURN_SHARE).round().clamp(spec.hysteresis, out - spec.hysteresis);
    Some(Band { away: out, within })
}

/// What a sip showed, and the covered threshold it sets.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sip {
    /// The lower face's confidence at rest, before the sip.
    pub resting: f32,
    /// The lowest it fell while the eyes were still seen.
    pub dip: f32,
    /// The covered threshold the sip sets.
    pub threshold: f32,
    /// From the mouth first reading as covered to a drink being declared:
    /// the state machine's onset, plus up to a frame.
    pub detected_after: Duration,
    /// How long the mouth read as covered.
    pub covered_for: Duration,
    /// When the mouth read as clear again; `None` while it is still covered.
    pub cleared_at: Option<Instant>,
}

impl Display for Sip {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Detected after {} ms, covered for {:.1} s. A drink is now a lower face under {:.2} (it rests at {:.2}; your sip took it to {:.2}).",
            self.detected_after.as_millis(),
            self.covered_for.as_secs_f32(),
            self.threshold,
            self.resting,
            self.dip
        )
    }
}

/// Why a sip set nothing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SipMiss {
    /// The face was not tracked, eyes in view, in the second before the
    /// button was pressed, so there is no resting level to compare with.
    NotAtRest,
    /// The lower face never fell far enough below rest with the eyes seen.
    /// `hidden` says the camera lost the whole face for much of the sip.
    NoDip { hidden: bool },
    /// It fell, but never stayed covered as long as a drink's onset.
    TooShort { covered_for: Duration },
}

impl Display for SipMiss {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAtRest => f.write_str(
                "Sit as you race, facing the screen, then press Take a sip again: the camera needs a second of your face at rest first.",
            ),
            Self::NoDip { hidden: true } => f.write_str(
                "Nothing detected \u{2014} the camera lost your whole face. The view holds for that anyway; a sip that keeps your eyes in view is what drink detection catches.",
            ),
            Self::NoDip { hidden: false } => {
                f.write_str("Nothing detected \u{2014} try again with the bottle closer to your mouth.")
            }
            Self::TooShort { covered_for } => write!(
                f,
                "Your mouth read as covered for only {} ms \u{2014} a drink needs {} ms. Try again, holding the bottle there a moment longer.",
                covered_for.as_millis(),
                state::DRINK_ONSET_MS
            ),
        }
    }
}

/// The covered threshold from a sip: `rest` is the second before the
/// button, `window` everything since.
///
/// Resting is the median lower-face confidence at rest; the dip is the
/// lowest it fell with the eyes still seen (what the state machine needs to
/// call it a drink rather than a lost face). The threshold is midway between
/// them, rounded to a hundredth and held to [`state::LOWER_COVERED_RANGE`].
/// The sip is then replayed against that threshold exactly as the state
/// machine would see it: the mouth covered, eyes seen, for the drink onset
/// without a lost frame in between.
///
/// # Errors
///
/// [`SipMiss`] when there was no rest to compare with, no dip, or a dip too
/// short to be a drink.
pub fn sip(rest: &[Sample], window: &[Sample]) -> Result<Sip, SipMiss> {
    let eyes_seen = |sample: &Sample| sample.face.filter(|reading| reading.upper_conf > UPPER_VISIBLE_ABOVE);
    let resting: Vec<f32> = rest.iter().filter_map(eyes_seen).map(|reading| reading.lower_conf).collect();
    if !enough(resting.len(), rest.len()) {
        return Err(SipMiss::NotAtRest);
    }
    let resting = median(resting);
    let lowest = window.iter().filter_map(eyes_seen).map(|reading| reading.lower_conf).min_by(f32::total_cmp);
    let Some(dip) = lowest.filter(|lowest| resting - lowest >= MIN_DIP) else {
        let lost = window.iter().filter(|sample| sample.face.is_none()).count();
        return Err(SipMiss::NoDip { hidden: lost > 0 && lost * TRACKED_ONE_IN >= window.len() });
    };
    let (low, high) = (*state::LOWER_COVERED_RANGE.start(), *state::LOWER_COVERED_RANGE.end());
    let threshold = ((f32::midpoint(resting, dip) * 100.0).round() / 100.0).clamp(low, high);
    let onset = Duration::from_millis(state::DRINK_ONSET_MS);
    let covered = |reading: &Reading| reading.lower_conf < threshold && reading.upper_conf > UPPER_VISIBLE_ABOVE;
    let mut run: Option<Instant> = None;
    let mut longest = Duration::ZERO;
    let mut drink: Option<(Instant, Instant)> = None;
    let mut last = None;
    for sample in window {
        last = Some(sample.at);
        match (sample.face, drink) {
            // During a drink a lost frame changes nothing: a drink outlasts
            // one. (Before a drink it restarts the onset, below.)
            (None, Some(_)) => {}
            (Some(reading), _) if covered(&reading) => {
                let from = *run.get_or_insert(sample.at);
                let lasted = sample.at.saturating_duration_since(from);
                longest = longest.max(lasted);
                if drink.is_none() && lasted >= onset {
                    drink = Some((from, sample.at));
                }
            }
            (Some(_), Some((from, declared))) => {
                return Ok(Sip {
                    resting,
                    dip,
                    threshold,
                    detected_after: declared.saturating_duration_since(from),
                    covered_for: sample.at.saturating_duration_since(from),
                    cleared_at: Some(sample.at),
                });
            }
            // Clear, or lost before a drink — the machine's Hold, which
            // starts the onset over.
            (_, None) => run = None,
        }
    }
    match (drink, last) {
        (Some((from, declared)), Some(last)) => Ok(Sip {
            resting,
            dip,
            threshold,
            detected_after: declared.saturating_duration_since(from),
            covered_for: last.saturating_duration_since(from),
            cleared_at: None,
        }),
        _ if longest > Duration::ZERO => Err(SipMiss::TooShort { covered_for: longest }),
        _ => Err(SipMiss::NoDip { hidden: false }),
    }
}

/// The thresholds in words, for the settings page and a reset.
#[must_use]
pub fn summary(limits: &Thresholds) -> String {
    format!(
        "Away beyond {:.0}\u{b0} of turn, {:.0}\u{b0} down or {:.0} mm of lean; back under {:.0}\u{b0}, {:.0}\u{b0} and {:.0} mm. A drink is a lower face under {:.2}.",
        limits.yaw.away,
        limits.down.away,
        limits.lean.away,
        limits.yaw.within,
        limits.down.within,
        limits.lean.within,
        limits.lower_covered_below
    )
}

/// A capture the settings page can ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Capture {
    /// The furthest look while racing.
    Racing,
    /// A look away.
    Away,
    /// A sip.
    Sip,
}

impl Capture {
    /// How the page and the results name it.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Racing => "Racing look",
            Self::Away => "Look away",
            Self::Sip => "Sip",
        }
    }
}

/// What the settings page asks of calibration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Request {
    /// Start a capture, replacing any under way.
    Start(Capture),
    /// Start a look capture whose look widens the one of its kind already
    /// captured, axis by axis ([`Extent::furthest`]), instead of replacing it.
    ///
    /// The setup assistant builds one racing look from three captures and
    /// one look away from two this way. A sip starts as for [`Self::Start`].
    Widen(Capture),
    /// Stop the capture under way, if any, and forget both captured looks;
    /// every threshold stays as it is.
    ///
    /// The setup assistant sends it before its racing looks, so a look away
    /// captured earlier in the session cannot pair with the first of them.
    Forget,
    /// Stop the capture under way; nothing changes.
    Cancel,
    /// Forget both looks and put every attention threshold back to the
    /// plan's.
    Reset,
    /// Capture the eyes at calibration dot `index` of `head::gaze_fit::DOTS`,
    /// replacing any dot capture under way — the setup assistant's "Follow
    /// the dot", and its Check step's redo of one dot. `afresh` first
    /// forgets every dot recorded this session, so a new run of dots never
    /// mixes with an old one; the saved fit stays until a new one replaces
    /// it.
    Dot { index: usize, afresh: bool },
    /// Stop the dot capture under way; nothing recorded changes.
    CancelDot,
    /// Fit the eyes again from the dots saved in the settings — after the
    /// maths improves, say — without redoing the looking.
    Refit,
    /// Switch the eye recording on or off — the Check step's *Save my eye
    /// crops for tuning*; see `head::eye_record`. For this session only.
    RecordEyes(bool),
}

/// Where a running capture is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// Getting into the look: recording starts in this many seconds.
    Settling { seconds: u64 },
    /// Recording the look.
    Holding,
    /// Watching for a sip, for up to this many more seconds.
    Watching { seconds: u64 },
}

/// The last thing calibration said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub text: String,
    /// Whether it reports a capture that set nothing.
    pub caution: bool,
}

impl Message {
    fn note(text: impl Into<String>) -> Self {
        Self { text: text.into(), caution: false }
    }

    fn caution(text: impl Into<String>) -> Self {
        Self { text: text.into(), caution: true }
    }
}

/// How a capture ended: what the setup assistant moves on from, or retries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ending {
    /// A look was recorded; the other kind is still to come, so nothing
    /// was set yet.
    Recorded,
    /// Thresholds were set from it.
    Set,
    /// The camera lost the face through a look away. Such a look already
    /// reads as away (the view holds, then centres), so nothing needed
    /// setting: the driver can move on.
    Unseen,
    /// Nothing was set: the face was lost, the looks were too close, or no
    /// sip showed. The message says which.
    Missed,
    /// Cancelled, replaced, or stopped because head tracking was switched
    /// off.
    Stopped,
}

/// The capture that ended last.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Finished {
    /// Its place in the order captures were started, from 1 — see
    /// [`View::started`].
    pub serial: u32,
    pub capture: Capture,
    pub ending: Ending,
}

/// What the settings page shows of calibration.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct View {
    /// The capture under way and its stage.
    pub running: Option<(Capture, Stage)>,
    /// The last racing look captured.
    pub racing: Option<Extent>,
    /// The last look away captured.
    pub away: Option<Extent>,
    pub message: Option<Message>,
    /// How many captures have been started this session: the next one asked
    /// for will carry this plus one as its serial.
    ///
    /// The page asks through the app, a frame removed from the answer, and a
    /// capture can end on the very update that starts it (a sip with no face
    /// at rest). Counting lets the page know *its* capture ended, and how,
    /// without guessing from the message.
    pub started: u32,
    /// The capture that ended last, and how.
    pub finished: Option<Finished>,
}

/// A capture under way.
#[derive(Debug, Clone, Copy)]
struct Running {
    capture: Capture,
    /// When its button was pressed.
    since: Instant,
    /// Whether its look widens the one already captured — [`Request::Widen`].
    widen: bool,
    serial: u32,
}

/// Calibration between frames: the capture under way, both looks, the
/// last word. Looks live for the session only; what they set is saved.
#[derive(Debug, Default)]
pub struct Calibration {
    running: Option<Running>,
    racing: Option<Extent>,
    away: Option<Extent>,
    message: Option<Message>,
    /// Captures started this session — see [`View::started`].
    started: u32,
    finished: Option<Finished>,
}

impl Calibration {
    /// Starts `capture` at `now`, replacing any capture under way.
    pub fn start(&mut self, capture: Capture, now: Instant) {
        self.begin(capture, now, false);
    }

    /// Starts `capture` at `now` as one part of a larger look — see
    /// [`Request::Widen`].
    pub fn widen(&mut self, capture: Capture, now: Instant) {
        self.begin(capture, now, true);
    }

    /// Stops the capture under way, if any, and forgets both looks; the
    /// thresholds in force stay.
    pub fn forget(&mut self) {
        self.cancel();
        self.racing = None;
        self.away = None;
    }

    /// Stops the capture under way, if any; nothing changes.
    pub fn cancel(&mut self) {
        if let Some(running) = self.running.take() {
            self.end(running, Ending::Stopped, Message::note("Capture cancelled. Nothing changed."));
        }
    }

    /// Forgets both looks and puts every attention threshold in `config`
    /// back to the plan's.
    pub fn reset(&mut self, config: &mut HeadConfig) {
        self.forget();
        config.look_away_yaw = state::LOOK_AWAY_YAW_DEG;
        config.attention = AttentionConfig::default();
        let limits = super::rules(config).thresholds();
        self.message = Some(Message::note(format!("Back to the defaults. {}", summary(&limits))));
    }

    /// The earliest sample the capture under way needs, if one is.
    #[must_use]
    pub fn wanted_since(&self) -> Option<Instant> {
        self.running.map(|running| match running.capture {
            Capture::Sip => running.since.checked_sub(SIP_REST).unwrap_or(running.since),
            Capture::Racing | Capture::Away => running.since + LOOK_SETTLE,
        })
    }

    /// Moves the capture under way on to `now` with the tracker's samples
    /// (at least those since [`Self::wanted_since`]); when it ends, applies
    /// what it found to `config`. Returns whether `config` changed.
    pub fn advance(&mut self, now: Instant, samples: &[Sample], config: &mut HeadConfig) -> bool {
        let Some(running) = self.running else {
            return false;
        };
        if !config.enabled {
            self.running = None;
            let message = Message::caution("Head tracking was switched off, so the capture stopped.");
            self.end(running, Ending::Stopped, message);
            return false;
        }
        match running.capture {
            Capture::Racing | Capture::Away => self.advance_look(running, now, samples, config),
            Capture::Sip => self.advance_sip(running, now, samples, config),
        }
    }

    /// What the settings page shows, as of `now`.
    #[must_use]
    pub fn view(&self, now: Instant) -> View {
        let running = self.running.map(|running| {
            let elapsed = now.saturating_duration_since(running.since);
            let stage = match running.capture {
                Capture::Sip => Stage::Watching { seconds: seconds_left(SIP_WINDOW, elapsed) },
                Capture::Racing | Capture::Away if elapsed < LOOK_SETTLE => {
                    Stage::Settling { seconds: seconds_left(LOOK_SETTLE, elapsed) }
                }
                Capture::Racing | Capture::Away => Stage::Holding,
            };
            (running.capture, stage)
        });
        View {
            running,
            racing: self.racing,
            away: self.away,
            message: self.message.clone(),
            started: self.started,
            finished: self.finished,
        }
    }

    /// Starts a capture, ending any under way as stopped so whoever asked
    /// for that one hears that it ended.
    fn begin(&mut self, capture: Capture, now: Instant, widen: bool) {
        if let Some(replaced) = self.running.take() {
            self.finished =
                Some(Finished { serial: replaced.serial, capture: replaced.capture, ending: Ending::Stopped });
        }
        self.started = self.started.wrapping_add(1);
        self.running = Some(Running { capture, since: now, widen, serial: self.started });
        self.message = None;
    }

    /// Records how `running` ended, with the page's words for it. The
    /// caller has already taken it out of `self.running`.
    fn end(&mut self, running: Running, ending: Ending, message: Message) {
        self.finished = Some(Finished { serial: running.serial, capture: running.capture, ending });
        self.message = Some(message);
    }

    fn advance_look(&mut self, running: Running, now: Instant, samples: &[Sample], config: &mut HeadConfig) -> bool {
        let capture = running.capture;
        let from = running.since + LOOK_SETTLE;
        let to = from + LOOK_HOLD;
        if now < to + FINISH_GRACE {
            return false;
        }
        self.running = None;
        let held: Vec<Sample> = samples.iter().filter(|sample| sample.at >= from && sample.at <= to).copied().collect();
        let look = match extent(&held) {
            Ok(look) => look,
            Err(_) if capture == Capture::Away => {
                let message = Message::caution(
                    "The camera lost your face at that look, so the overlay already treats it as away: the view \
                     holds, then centres after 1.5 s. Nothing changed.",
                );
                self.end(running, Ending::Unseen, message);
                return false;
            }
            Err(lost) => {
                self.end(running, Ending::Missed, Message::caution(lost.to_string()));
                return false;
            }
        };
        let kept = if capture == Capture::Racing { &mut self.racing } else { &mut self.away };
        let look = match *kept {
            Some(before) if running.widen => before.furthest(look),
            _ => look,
        };
        *kept = Some(look);
        let (Some(racing), Some(away)) = (self.racing, self.away) else {
            let next = if capture == Capture::Racing {
                "Now show it a look away, in the same direction."
            } else {
                "Now show it your furthest racing look, in the same direction."
            };
            let message = Message::note(format!("{} recorded: {look}. {next}", capture.label()));
            self.end(running, Ending::Recorded, message);
            return false;
        };
        match pair(&racing, &away) {
            Ok(found) => {
                found.apply(config);
                self.end(running, Ending::Set, Message::note(found.to_string()));
                true
            }
            Err(miss) => {
                self.end(running, Ending::Missed, Message::caution(miss.to_string()));
                false
            }
        }
    }

    fn advance_sip(&mut self, running: Running, now: Instant, samples: &[Sample], config: &mut HeadConfig) -> bool {
        let started = running.since;
        let rest_from = started.checked_sub(SIP_REST).unwrap_or(started);
        let rest: Vec<Sample> =
            samples.iter().filter(|sample| sample.at >= rest_from && sample.at < started).copied().collect();
        let window: Vec<Sample> = samples.iter().filter(|sample| sample.at >= started).copied().collect();
        let found = sip(&rest, &window);
        let out_of_time = now.saturating_duration_since(started) >= SIP_WINDOW;
        let done = match &found {
            Err(SipMiss::NotAtRest) => true,
            Ok(drink) => {
                out_of_time || drink.cleared_at.is_some_and(|at| now.saturating_duration_since(at) >= SIP_CLEAR)
            }
            Err(_) => out_of_time,
        };
        if !done {
            return false;
        }
        self.running = None;
        match found {
            Ok(drink) => {
                config.attention.lower_covered_below = drink.threshold;
                self.end(running, Ending::Set, Message::note(drink.to_string()));
                true
            }
            Err(miss) => {
                self.end(running, Ending::Missed, Message::caution(miss.to_string()));
                false
            }
        }
    }
}

/// Whether `tracked` of `frames` is enough to trust a capture.
fn enough(tracked: usize, frames: usize) -> bool {
    tracked >= MIN_TRACKED_FRAMES && tracked * TRACKED_ONE_IN >= frames
}

/// The median of `values`; zero for none.
fn median(mut values: Vec<f32>) -> f32 {
    values.sort_unstable_by(f32::total_cmp);
    let middle = values.len() / 2;
    let below = middle.checked_sub(1).and_then(|index| values.get(index));
    match (below, values.get(middle)) {
        (Some(lower), Some(upper)) if values.len().is_multiple_of(2) => f32::midpoint(*lower, *upper),
        (_, Some(value)) => *value,
        _ => 0.0,
    }
}

/// Whole seconds left of `total` after `elapsed`, rounded up: a countdown.
fn seconds_left(total: Duration, elapsed: Duration) -> u64 {
    let left = total.saturating_sub(elapsed);
    left.as_secs() + u64::from(left.subsec_nanos() > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A frame every 33 ms: a 30 fps camera.
    const FRAME_MS: u64 = 33;

    /// A tracked reading with `pose` and the given confidences.
    fn reading(pose: [f32; 6], upper_conf: f32, lower_conf: f32) -> Reading {
        Reading { pose, upper_conf, lower_conf }
    }

    /// A clear, forward face at rest.
    fn resting() -> Reading {
        reading([0.0; 6], 0.9, 0.86)
    }

    /// Frames from `from_ms` for `duration_ms` after `start`, each made by
    /// `face` from its time since `from_ms`.
    fn frames(start: Instant, from_ms: u64, duration_ms: u64, face: impl Fn(u64) -> Option<Reading>) -> Vec<Sample> {
        (0..duration_ms.div_ceil(FRAME_MS))
            .map(|frame| {
                let offset = frame * FRAME_MS;
                Sample { at: start + Duration::from_millis(from_ms + offset), face: face(offset), gaze: None }
            })
            .collect()
    }

    /// A look held still: turned `turn`° left, `pitch`° up, leaned `x` mm.
    fn look(turn: f32, pitch: f32, x: f32) -> Reading {
        reading([turn, pitch, 0.0, x, 0.0, 0.0], 0.9, 0.86)
    }

    fn extent_of(turn: f32, down: f32, lean: f32) -> Extent {
        Extent { turn, down, lean }
    }

    #[test]
    fn a_held_look_is_its_median_whatever_the_glitches() {
        let start = Instant::now();
        let held = frames(start, 0, 1000, |offset| match offset / FRAME_MS {
            3 => Some(look(70.0, 20.0, 400.0)),
            7 => None,
            frame if frame.is_multiple_of(2) => Some(look(-23.0, -3.0, -12.0)),
            _ => Some(look(-25.0, -3.0, -12.0)),
        });
        let found = extent(&held).expect("tracked throughout but one frame");
        assert!((found.turn - 24.0).abs() <= 1.0, "a turn either way is a magnitude: {found:?}");
        assert!((found.down - 3.0).abs() < 1e-4, "{found:?}");
        assert!((found.lean - 12.0).abs() < 1e-4, "{found:?}");
        let looking_up = frames(start, 0, 1000, |_| Some(look(0.0, 10.0, 0.0)));
        assert!(extent(&looking_up).expect("tracked").down.abs() < f32::EPSILON, "looking up is not looking down");
    }

    #[test]
    fn a_capture_without_the_face_changes_nothing() {
        let start = Instant::now();
        let held = frames(start, 0, 1000, |offset| (offset / FRAME_MS).is_multiple_of(4).then(resting));
        let lost = extent(&held).expect_err("tracked in a quarter of the frames");
        assert_eq!(lost, Lost { tracked: 8, frames: 31 });
        assert!(lost.to_string().contains("Nothing changed"));
        assert!(extent(&[]).is_err(), "no frames at all");
    }

    #[test]
    fn two_looks_set_a_way_out_between_them_and_a_way_back_near_the_racing_look() {
        let found = pair(&extent_of(24.0, 3.0, 10.0), &extent_of(52.0, 4.0, 20.0)).expect("28° apart");
        assert_eq!(found.turn, Some(Band { away: 38.0, within: 31.0 }));
        assert_eq!((found.down, found.lean), (None, None), "the look away moved neither");
        assert_eq!(found.to_string(), "Turning: away beyond 38\u{b0}; back under 31\u{b0}.");
    }

    #[test]
    fn a_look_down_sets_only_looking_down() {
        let found = pair(&extent_of(25.0, 2.0, 10.0), &extent_of(3.0, 40.0, 15.0)).expect("38° further down");
        assert_eq!(found.turn, None, "the look away turned less than the racing look");
        assert_eq!(found.down, Some(Band { away: 21.0, within: 12.0 }));
        assert_eq!(found.lean, None);
        let mut config = HeadConfig::default();
        found.apply(&mut config);
        assert!((config.look_away_yaw - 45.0).abs() < f32::EPSILON, "turning untouched");
        assert_eq!(config.attention.return_yaw, None);
        assert!((config.attention.look_down - 21.0).abs() < f32::EPSILON);
        assert_eq!(config.attention.return_down, Some(12.0));
    }

    #[test]
    fn looks_too_close_together_change_nothing() {
        let miss = pair(&extent_of(30.0, 2.0, 10.0), &extent_of(35.0, 2.0, 12.0)).expect_err("5° apart");
        assert_eq!(miss.axis, Axis::Turn, "the nearest to a split");
        let message = miss.to_string();
        assert!(message.contains("only 5\u{b0} apart") && message.contains("8\u{b0}"), "{message}");
        let backwards = pair(&extent_of(40.0, 2.0, 10.0), &extent_of(20.0, 2.0, 10.0)).expect_err("not further out");
        assert!(backwards.to_string().contains("no further out"), "{backwards}");
        let tiny = pair(&extent_of(1.0, 0.0, 0.0), &extent_of(10.0, 0.0, 0.0)).expect_err("under the 15° floor");
        assert!(tiny.to_string().contains("cannot be split"), "{tiny}");
    }

    #[test]
    fn the_machine_applies_a_calibrated_pair_exactly() {
        let cases = [
            (extent_of(24.0, 3.0, 10.0), extent_of(52.0, 40.0, 250.0)),
            (extent_of(10.0, 0.0, 0.0), extent_of(18.0, 8.0, 40.0)),
            (extent_of(60.0, 20.0, 200.0), extent_of(140.0, 89.0, 900.0)),
        ];
        for (racing, away) in cases {
            let found = pair(&racing, &away).expect("far enough apart");
            let mut config = HeadConfig::default();
            found.apply(&mut config);
            let limits = super::super::rules(&config).thresholds();
            for (set, applied) in [(found.turn, limits.yaw), (found.down, limits.down), (found.lean, limits.lean)] {
                if let Some(set) = set {
                    assert_eq!(set, applied, "the machine took {set:?} as {applied:?}");
                    assert!(set.within + 1.0 <= set.away, "a calibrated way back is strictly inside: {set:?}");
                }
            }
        }
    }

    /// A sip: at rest for 500 ms, the bottle rising over 200 ms, the mouth
    /// covered for `covered_ms`, then clear.
    fn sipping(covered_ms: u64) -> impl Fn(u64) -> Option<Reading> {
        move |offset| {
            let lower = match offset {
                0..500 => 0.86,
                500..700 => 0.86 - 0.0037 * f32::from(u16::try_from(offset - 500).unwrap_or(u16::MAX)),
                covered if covered < 700 + covered_ms => 0.12,
                _ => 0.85,
            };
            Some(reading([0.0; 6], 0.9, lower))
        }
    }

    #[test]
    fn a_sip_sets_the_threshold_midway_into_the_dip() {
        let base = Instant::now();
        let start = base + SIP_REST;
        let rest = frames(base, 0, 1000, |_| Some(resting()));
        let window = frames(start, 0, 4000, sipping(2000));
        let found = sip(&rest, &window).expect("a two-second sip");
        assert!((found.resting - 0.86).abs() < 1e-4);
        assert!((found.dip - 0.12).abs() < 1e-4);
        assert!((found.threshold - 0.49).abs() < 1e-4, "midway: {}", found.threshold);
        let onset = Duration::from_millis(state::DRINK_ONSET_MS);
        assert!(found.detected_after >= onset && found.detected_after < onset + Duration::from_millis(FRAME_MS));
        assert!(found.covered_for > Duration::from_secs(2), "{:?}", found.covered_for);
        assert!(found.cleared_at.is_some());
        assert!(found.to_string().starts_with("Detected after 1"), "{found}");
    }

    #[test]
    fn a_sip_that_shows_nothing_says_what_to_do() {
        let base = Instant::now();
        let start = base + SIP_REST;
        let rest = frames(base, 0, 1000, |_| Some(resting()));
        let still = frames(start, 0, 4000, |_| Some(reading([0.0; 6], 0.9, 0.8)));
        let miss = sip(&rest, &still).expect_err("no dip");
        assert_eq!(miss, SipMiss::NoDip { hidden: false });
        assert!(miss.to_string().contains("bottle closer to your mouth"));
        let hidden = frames(start, 0, 4000, |offset| (offset < 1000).then(resting));
        assert_eq!(sip(&rest, &hidden), Err(SipMiss::NoDip { hidden: true }));
        let brief = frames(start, 0, 4000, sipping(66));
        assert!(matches!(sip(&rest, &brief), Err(SipMiss::TooShort { .. })), "{:?}", sip(&rest, &brief));
        let away = frames(base, 0, 1000, |_| None);
        assert_eq!(sip(&away, &still), Err(SipMiss::NotAtRest));
    }

    #[test]
    fn a_dim_threshold_is_held_to_its_range() {
        let base = Instant::now();
        let start = base + SIP_REST;
        let rest = frames(base, 0, 1000, |_| Some(reading([0.0; 6], 0.9, 0.98)));
        let window =
            frames(start, 0, 2000, |offset| Some(reading([0.0; 6], 0.9, if offset < 1500 { 0.5 } else { 0.98 })));
        let found = sip(&rest, &window).expect("a sip to 0.5 from 0.98");
        assert!((found.threshold - 0.6).abs() < 1e-4, "0.74 midway, held to 0.6: {}", found.threshold);
    }

    #[test]
    fn a_look_capture_settles_records_and_applies() {
        let start = Instant::now();
        let mut config = HeadConfig { enabled: true, ..HeadConfig::default() };
        let mut calibration = Calibration::default();
        calibration.start(Capture::Racing, start);
        let racing = frames(start, 0, 3200, |_| Some(look(24.0, 0.0, 0.0)));
        let at = |ms: u64| start + Duration::from_millis(ms);
        assert!(!calibration.advance(at(1000), &racing, &mut config));
        assert_eq!(calibration.view(at(1000)).running, Some((Capture::Racing, Stage::Settling { seconds: 1 })));
        assert_eq!(calibration.view(at(2500)).running, Some((Capture::Racing, Stage::Holding)));
        assert!(!calibration.advance(at(3200), &racing, &mut config), "one look sets nothing yet");
        let view = calibration.view(at(3200));
        assert_eq!(view.running, None);
        assert_eq!(view.racing, Some(extent_of(24.0, 0.0, 0.0)));
        assert!(view.message.is_some_and(|message| message.text.starts_with("Racing look recorded")));
        calibration.start(Capture::Away, at(5000));
        let away = frames(at(5000), 0, 3200, |_| Some(look(-52.0, 0.0, 0.0)));
        assert!(!calibration.advance(at(7000), &away, &mut config), "still holding");
        assert!(calibration.advance(at(8200), &away, &mut config), "both looks: the thresholds change");
        assert!((config.look_away_yaw - 38.0).abs() < f32::EPSILON);
        assert_eq!(config.attention.return_yaw, Some(31.0));
        calibration.reset(&mut config);
        assert!((config.look_away_yaw - state::LOOK_AWAY_YAW_DEG).abs() < f32::EPSILON);
        assert_eq!(config.attention, AttentionConfig::default());
        assert_eq!(calibration.view(at(8200)).racing, None, "reset forgets the looks");
    }

    #[test]
    fn a_sip_capture_applies_once_the_mouth_is_clear() {
        let base = Instant::now();
        let pressed = base + SIP_REST;
        let mut config = HeadConfig { enabled: true, ..HeadConfig::default() };
        let mut calibration = Calibration::default();
        calibration.start(Capture::Sip, pressed);
        assert_eq!(calibration.wanted_since(), Some(base));
        let mut samples = frames(base, 0, 1000, |_| Some(resting()));
        samples.extend(frames(pressed, 0, 4000, sipping(2000)));
        let at = |ms: u64| pressed + Duration::from_millis(ms);
        assert!(!calibration.advance(at(1500), &samples[..60], &mut config), "mid-sip");
        assert!(calibration.advance(at(4000), &samples, &mut config), "clear for half a second: done");
        assert!((config.attention.lower_covered_below - 0.49).abs() < 1e-4);
        let message = calibration.view(at(4000)).message.expect("a result");
        assert!(!message.caution && message.text.starts_with("Detected after"), "{message:?}");
    }

    #[test]
    fn switching_off_stops_a_capture() {
        let start = Instant::now();
        let mut config = HeadConfig::default();
        let mut calibration = Calibration::default();
        calibration.start(Capture::Away, start);
        assert!(!calibration.advance(start + Duration::from_secs(4), &[], &mut config));
        let view = calibration.view(start + Duration::from_secs(4));
        assert_eq!(view.running, None);
        assert!(view.message.is_some_and(|message| message.caution));
    }

    #[test]
    fn widened_looks_keep_the_furthest_of_each_axis() {
        let start = Instant::now();
        let mut config = HeadConfig { enabled: true, ..HeadConfig::default() };
        let mut calibration = Calibration::default();
        let at = |ms: u64| start + Duration::from_millis(ms);
        // Into the left corner, then down at the wheel: one racing look
        // that reaches both.
        calibration.start(Capture::Racing, at(0));
        let left = frames(at(0), 0, 3200, |_| Some(look(24.0, -2.0, 10.0)));
        assert!(!calibration.advance(at(3200), &left, &mut config));
        calibration.widen(Capture::Racing, at(4000));
        let wheel = frames(at(4000), 0, 3200, |_| Some(look(3.0, -12.0, 5.0)));
        assert!(!calibration.advance(at(7200), &wheel, &mut config), "no look away yet: nothing is set");
        assert_eq!(calibration.view(at(7200)).racing, Some(extent_of(24.0, 12.0, 10.0)));
        assert_eq!(calibration.view(at(7200)).finished.map(|finished| finished.ending), Some(Ending::Recorded));
        // A look away to the side and one below build the other look; each
        // capture re-splits the pair, and only what moved changes.
        calibration.start(Capture::Away, at(8000));
        let side = frames(at(8000), 0, 3200, |_| Some(look(-52.0, 0.0, 0.0)));
        assert!(calibration.advance(at(11_200), &side, &mut config), "turning is set");
        assert!((config.look_away_yaw - 38.0).abs() < f32::EPSILON);
        calibration.widen(Capture::Away, at(12_000));
        let below = frames(at(12_000), 0, 3200, |_| Some(look(2.0, -40.0, 0.0)));
        assert!(calibration.advance(at(15_200), &below, &mut config), "looking down is set too");
        assert!((config.look_away_yaw - 38.0).abs() < f32::EPSILON, "turning kept from the side look");
        assert!((config.attention.look_down - 26.0).abs() < f32::EPSILON, "midway between 12 and 40");
        assert_eq!(calibration.view(at(15_200)).finished.map(|finished| finished.ending), Some(Ending::Set));
        calibration.forget();
        let view = calibration.view(at(15_200));
        assert_eq!((view.racing, view.away), (None, None), "forgotten");
        assert!((config.look_away_yaw - 38.0).abs() < f32::EPSILON, "forgetting keeps what was set");
    }

    #[test]
    fn every_capture_says_how_it_ended_under_its_own_serial() {
        let start = Instant::now();
        let mut config = HeadConfig { enabled: true, ..HeadConfig::default() };
        let mut calibration = Calibration::default();
        let at = |ms: u64| start + Duration::from_millis(ms);
        calibration.start(Capture::Racing, at(0));
        assert_eq!(calibration.view(at(0)).started, 1);
        calibration.start(Capture::Away, at(100));
        let replaced = calibration.view(at(100)).finished.expect("the first was replaced");
        assert_eq!((replaced.serial, replaced.ending), (1, Ending::Stopped));
        let lost = frames(at(100), 0, 3200, |_| None);
        assert!(!calibration.advance(at(3400), &lost, &mut config));
        let unseen = calibration.view(at(3400)).finished.expect("ended");
        assert_eq!((unseen.serial, unseen.capture, unseen.ending), (2, Capture::Away, Ending::Unseen));
        // A sip with no face at rest ends on the update that starts it.
        calibration.start(Capture::Sip, at(5000));
        assert!(!calibration.advance(at(5000), &lost, &mut config));
        let missed = calibration.view(at(5000)).finished.expect("ended at once");
        assert_eq!((missed.serial, missed.ending), (3, Ending::Missed));
        calibration.start(Capture::Racing, at(6000));
        calibration.forget();
        let view = calibration.view(at(6000));
        assert_eq!(view.running, None);
        assert_eq!(view.finished.map(|finished| (finished.serial, finished.ending)), Some((4, Ending::Stopped)));
    }

    #[test]
    fn countdowns_round_up() {
        assert_eq!(seconds_left(LOOK_SETTLE, Duration::from_millis(1)), 2);
        assert_eq!(seconds_left(LOOK_SETTLE, Duration::from_millis(1000)), 1);
        assert_eq!(seconds_left(LOOK_SETTLE, Duration::from_secs(3)), 0);
        assert!((median(vec![3.0, 1.0, 2.0, 10.0]) - 2.5).abs() < f32::EPSILON);
        assert!((median(vec![3.0]) - 3.0).abs() < f32::EPSILON);
        assert!(median(Vec::new()).abs() < f32::EPSILON);
    }
}
