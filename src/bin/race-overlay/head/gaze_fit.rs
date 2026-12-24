// Rust guideline compliant 2026-02-16

//! Calibrating the eyes: an eyeball model of each eye, fitted on dots the
//! driver followed, and checked in degrees.
//!
//! The setup assistant shows ten dots — centre, both sides and the four
//! corners with the head still, then both sides with the head turned toward
//! them and the centre with it turned aside — and records, for a second at
//! each after a settle, the camera's raw observations ([`Row`]): each eye's
//! iris against its corners, its lids and its iris's ellipse, how sure the
//! network was, and the head's pose. Not a gaze guess: the measurements
//! themselves, kept in the settings (`[[head.gaze.samples]]`), so the fit
//! can be redone later without redoing the looking.
//!
//! The outer dots sit at 0.6 of the screen's half-width and half-height
//! ([`DOTS`]), not near its edges: on Flynn's 34-inch screen at 70 cm the
//! second pass's 0.85 asked for a turn of the eye of some 26–28°, where the
//! iris is foreshortened and half under the canthus and the network's
//! reading of it fell apart (its noise at those dots was ten times the
//! centre's). At 0.6 it is about 19°; the model carries the fit to the
//! edges.
//!
//! # The model
//!
//! An eye is a ball. Its iris centre sits on a sphere of radius `radius`
//! (eye widths) about a centre of rotation `depth` behind the midpoint of its
//! corners, in the head's frame; the gaze is the ray from the centre of
//! rotation through the iris. Seen by the camera, an iris reading `r` (across
//! and down, eye widths) is therefore
//!
//! ```text
//! r · cos(yaw) = bias + radius · g − depth · f
//! ```
//!
//! with `g` and `f` the image-plane components of the gaze and of the head's
//! forward direction, `cos(yaw)` undoing the eye's foreshortening and `bias`
//! each eye's own offset (where its corners sit on the ball, and the few
//! degrees between the eye's optical and visual axes). Two cues besides the
//! iris's position come in, each with its own ridge toward nothing
//! ([`Features`]), so a cue that carries nothing is fitted to nothing:
//!
//! - **The lids** follow a look up or down — the upper lid rides on the
//!   iris — so the reading down gains `lids · (upper lid, gap)`, each
//!   against its value at the centre dot (`lid_ref`). Vertical is the weak
//!   axis on a webcam (Flynn's second-pass dots spanned 0.015 eye widths top
//!   to bottom, against 0.19 the geometry says), and the lids are much of
//!   what it has.
//! - **The iris's ellipse** is a second look at the same turn: an iris turned
//!   by α from the camera shows as an ellipse whose minor axis lies along
//!   the turn, `cos α` of its major, so `sin α` along that axis is `g` again
//!   — up to a sign, which the position supplies. The model moves `g` by
//!   `ellipse` (0–1) of the way toward it.
//!
//! Solved for `g`, the
//! ray leaves the eye — whose position follows the head's pose: the pose
//! solve reports a point between the ears, and the eyes are
//! [`EYE_FORWARD_MM`] in front of it and [`EYE_LATERAL_MM`] either side — and
//! meets the screen, a plane through the camera whose half-width and
//! half-height are `screen` (as tangents seen from the eyes), centred
//! `centre` half-screens from where the camera's axis lands, at
//! `1 / inverse_distance` millimetres. A light second-order correction on
//! the screen (`residual`) takes up what the geometry misses.
//!
//! That is twenty-two numbers, per driver, against ten dots. Most are
//! anatomy and rig with honest priors — a ball's radius is about 0.37 eye
//! widths in everyone, a screen is in front of the face — so the fit is a
//! maximum a posteriori one: least squares on every frame (each dot weighted
//! as one look, since its frames share one fixation; down trusted less than
//! across, [`DATA_SIGMA`]), plus a ridge pulling each number toward its prior
//! by the prior's own spread. Levenberg–Marquardt, with numerical
//! derivatives: twenty-two columns over a few hundred rows is a
//! millisecond.
//!
//! Two things it cannot tell apart, and does not need to: a bigger eyeball
//! looks like a smaller screen, and an eye's bias like the screen's centre.
//! The priors settle both, and only the radius's sets anything visible — the
//! degrees the check reports are as true as an eyeball's radius is constant
//! across people (about ten per cent).
//!
//! # The check
//!
//! A fit is **checked before it is used** ([`check`]): each dot is
//! predicted from a fit on the other nine (leave-one-dot-out), and the
//! typical miss — the root mean square over the dots — is reported in
//! degrees and in words. The lean is switched on only if that miss is within
//! [`LEAN_MISS_DEG`] (the plan's target) and inside the lean's dead zone,
//! so a fit that cannot tell an apex from a mirror never leans the view.
//! A fit that misses that but whose miss *across* is within a third of the
//! half-screen ([`ROUGH_MISS`]) can still drive the rough lean — left,
//! middle or right only (`mapping::Zones`) — which a camera too far from
//! the eyes for the precise one can reach ([`LeanKind`]).
//!
//! # Keeping it true through a stint
//!
//! [`Rezero`]: on a straight — no steering, speed up, no lateral g — a
//! driver looks at the road ahead, which is the middle of the screen across.
//! While the sim says the car is on one, the fitted centre is shifted, very
//! slowly (τ = 20 s), so the fixation sits there. Only across: on a straight
//! the eyes sit on the road below the horizon, so it says nothing about up
//! and down. Only the centre: the fitted shape is never touched, so a stint
//! cannot bend the calibration.

use std::time::{Duration, Instant};

use super::calibrate::Sample;
use super::gaze::{EyeReading, GazeFrame, ScreenPoint};
use crate::config::{GAZE_FIT_VERSION, GazeFitConfig, GazeTarget};

/// The lean needs the check's typical miss within this many degrees — the
/// plan's target for this camera.
pub const LEAN_MISS_DEG: f32 = 2.5;

/// The rough lean needs the check's typical miss *across* within this many
/// half-screens: a third of the half-screen, the distance from the middle
/// of a zone to its edge (the zones are the screen's thirds, see
/// `mapping::Zones`), so a typical look at the middle of a zone lands in
/// it. Across only: the zones are left and right, and the vertical — a
/// webcam's weak axis — has no say in them. About 10° on Flynn's 34-inch
/// screen at 70 cm, whose ±0.6 dots sit ±19° out.
///
/// Measured in half-screens, not degrees, because that is what the zones
/// are drawn in: the check's degrees go through the fit's own idea of the
/// screen, which a reading that barely moves shrinks (Flynn's 57-pixel
/// eyes, 2026-10-11: a fit that saw the screen 20° wide reported 7.0° for a
/// miss of 31 % of its width).
pub const ROUGH_MISS: f32 = 1.0 / 3.0;

/// The iris centre's turning radius, in eye widths: about 10.5 mm from the
/// eye's centre of rotation, with the corners about 28.5 mm apart. The
/// fit's prior, and what `head::optics` turns pixels into degrees with.
pub const EYEBALL_RADIUS: f64 = 0.37;

/// Which lean a calibration allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeanKind {
    /// The lean that follows the eyes across the screen: the typical miss
    /// within [`LEAN_MISS_DEG`] and inside the dead zone.
    Precise,
    /// Three zones only — left, middle, right: the typical miss across
    /// within [`ROUGH_MISS`].
    Rough,
    /// Neither: the eyes only judge looking away.
    None,
}

impl LeanKind {
    /// What the eye evaluator and the console call it.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Precise => "the precise lean",
            Self::Rough => "the rough lean (left, middle, right only)",
            Self::None => "no lean",
        }
    }
}

/// The screen assumed before a fit: half-width and half-height as tangents
/// from the eyes — a 27-inch 16:9 screen (60 × 34 cm) at 67 cm.
const ASSUMED_SCREEN: [f64; 2] = [0.45, 0.25];

/// How far in front of the pose's reported point (between the ears) the
/// eyes' centres of rotation sit, in millimetres: the `OpenSeeFace` face
/// model's eyeball centres against its pivot, 0.44 model units of 142 mm.
pub const EYE_FORWARD_MM: f64 = 62.4;

/// Each eye's centre of rotation either side of the nose, in millimetres:
/// half an adult's 64 mm between the pupils.
pub const EYE_LATERAL_MM: f64 = 32.0;

/// How the head is held for a dot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeadHold {
    /// Still, facing the screen as when driving.
    Still,
    /// Turned a little — about 10° — toward the dot.
    Toward,
    /// Turned a little to one side, the eyes kept on the dot.
    Aside,
}

/// One calibration dot: where it sits on the screen and how the head is
/// held for it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Dot {
    pub at: ScreenPoint,
    pub head: HeadHold,
}

/// How far out the side dots sit, in half-screens: a turn of the eye of
/// about 19° on a 34-inch screen at 70 cm — see the module docs for why not
/// nearer the edge.
const DOT_EDGE: f32 = 0.6;

/// …and the top and bottom ones.
const DOT_TOP: f32 = 0.6;

/// The ten dots, in the order they are shown: centre, the two edges and the
/// four corners with the head still — the windscreen the eyes own — then
/// the two edges with the head turned toward them and the centre with it
/// turned aside, so the fit learns how much of a look is head.
pub const DOTS: [Dot; 10] = [
    Dot { at: [0.0, 0.0], head: HeadHold::Still },
    Dot { at: [-DOT_EDGE, 0.0], head: HeadHold::Still },
    Dot { at: [DOT_EDGE, 0.0], head: HeadHold::Still },
    Dot { at: [-DOT_EDGE, DOT_TOP], head: HeadHold::Still },
    Dot { at: [DOT_EDGE, DOT_TOP], head: HeadHold::Still },
    Dot { at: [DOT_EDGE, -DOT_TOP], head: HeadHold::Still },
    Dot { at: [-DOT_EDGE, -DOT_TOP], head: HeadHold::Still },
    Dot { at: [-DOT_EDGE, 0.0], head: HeadHold::Toward },
    Dot { at: [DOT_EDGE, 0.0], head: HeadHold::Toward },
    Dot { at: [0.0, 0.0], head: HeadHold::Aside },
];

/// Time to get the eyes (and, for the last three, the head) onto a dot
/// before it is recorded: an eye lands in a quarter-second; the rest is for
/// finding the dot and holding still.
pub const DOT_SETTLE: Duration = Duration::from_millis(1200);

/// How long a dot is recorded: about thirty frames.
pub const DOT_HOLD: Duration = Duration::from_secs(1);

/// After the hold ends, the capture waits this long for the tracker's last
/// frames of it before deciding.
const DOT_GRACE: Duration = Duration::from_millis(150);

/// How many numbers a stored row holds — see [`Row`].
pub const ROW_LEN: usize = 19;

/// How many of a row's numbers are one eye's.
const EYE_LEN: usize = 7;

/// A dot needs this many rows (tracked frames with an eye in) to count.
pub const MIN_ROWS: usize = 8;

/// The fit needs this many dots: the screen's two axes and its corners, and
/// one to spare when a dot is left out to check it.
pub const MIN_TARGETS: usize = 7;

/// At most this many rows are kept per dot in the settings: every other
/// frame of a second at 30 fps, which keeps the file small.
pub const KEPT_ROWS: usize = 15;

/// How far a frame's estimate may sit from its dot, as a standard deviation
/// in half-screens across and down, before it costs the fit as much as a
/// prior's spread: across a degree, about what a driver's fixation on a dot
/// and the camera's noise add up to; down more, because a webcam reads the
/// eyes' vertical far worse than their horizontal, and a fit that chased it
/// would bend the shared numbers (the eyeball, the distance) to its noise.
const DATA_SIGMA: [f64; 2] = [0.05, 0.08];

/// The furthest from straight ahead a gaze is taken, as a sine (72°), so the
/// ray always meets the screen.
const MAX_SINE: f64 = 0.95;

/// The smallest eyeball radius and screen tangent the model divides by,
/// against a step of the fit wandering through zero.
const MIN_DIVISOR: f64 = 0.05;

/// How many numbers the model has.
const PARAMS: usize = 22;

/// Where the cues' numbers start in the model's vector: the lids' two
/// weights, then the ellipse's share.
const LIDS_AT: usize = 19;
const ELLIPSE_AT: usize = 21;

/// How far the lids' weights may stray from naught before the ridge pushes
/// back as hard as the data: a lid that moves as far as the iris does, or
/// twice as far against an iris that barely moves down, is in reach.
const LIDS_SPREAD: f64 = 1.0;

/// …and the ellipse's share.
const ELLIPSE_SPREAD: f64 = 0.3;

/// A cue left out is held at naught by a spread this small.
const PINNED_SPREAD: f64 = 1e-6;

/// How sharply the ellipse's sign follows the position's: the ellipse's
/// turn counts with its full sign once the two point within about 70° of
/// each other, and fades through naught where they are at right angles.
const ELLIPSE_SIGN_GAIN: f64 = 3.0;

/// Which of a reading's cues beyond the iris's position the fit uses — see
/// the module docs. The eye evaluator (`head::eye_record`) fits each set
/// on the driver's own recording to say which earn their place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Features {
    /// The lids, for down.
    pub lids: bool,
    /// The iris's ellipse.
    pub ellipse: bool,
}

impl Features {
    /// The iris's position alone.
    pub const NONE: Self = Self { lids: false, ellipse: false };
}

/// The cues the live fit uses: both, each held to naught by its ridge until
/// the dots say otherwise. Off goes one the evaluator finds adds nothing.
pub const LIVE_FEATURES: Features = Features { lids: true, ellipse: true };

/// What each number is assumed to be before the dots: the anatomy and the
/// rig. The two biases are set from the centre dot at fit time.
const PRIOR: [f64; PARAMS] = [
    0.0,
    0.0,
    0.0,
    0.0,
    EYEBALL_RADIUS,
    // The centre of rotation sits about 6 mm behind the corners' midpoint
    // (the `OpenFace` and `OpenSeeFace` face models put it 7–9 mm behind).
    0.25,
    ASSUMED_SCREEN[0],
    ASSUMED_SCREEN[1],
    0.0,
    0.0,
    // 65 cm from the screen.
    1.0 / 650.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    // The cues: nothing until the dots say otherwise.
    0.0,
    0.0,
    0.0,
];

/// How far each number may stray from [`PRIOR`] before the ridge pushes
/// back as hard as the data: the eyeball's radius tightly (people's differ
/// by about a tenth), the screen and the biases loosely (the dots measure
/// them), the residual tightly (it is a correction, not a model), the cues
/// by their own spreads.
const SPREAD: [f64; PARAMS] = [
    0.15,
    0.15,
    0.15,
    0.15,
    0.04,
    0.15,
    0.3,
    0.2,
    2.0,
    2.0,
    0.5 / 650.0,
    0.03,
    0.03,
    0.03,
    0.03,
    0.03,
    0.03,
    0.03,
    0.03,
    LIDS_SPREAD,
    LIDS_SPREAD,
    ELLIPSE_SPREAD,
];

/// The most Levenberg–Marquardt iterations a fit takes; it converges in a
/// dozen on real rows.
const MAX_ITERATIONS: usize = 100;

/// The re-zero's time constant, in seconds: slow enough that no single
/// straight moves the centre visibly.
const REZERO_TIME_CONSTANT_SECS: f32 = 20.0;

/// The car must have been on a straight this long, in milliseconds, before
/// the re-zero starts: the eyes leave the last corner's apex first.
const REZERO_SETTLE_MS: u64 = 1000;

/// The furthest the re-zero shifts the centre, in half-screens: a fifth of
/// the screen's width. More than that is a fit gone wrong, not a drift.
const REZERO_LIMIT: f32 = 0.4;

/// What the fit reads of one eye on one frame — see `gaze::EyeReading` for
/// each number.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Look {
    /// The iris against the eye's corners, across and down, in eye widths.
    pub looked: [f32; 2],
    /// The iris's turn from the camera along its ellipse's minor axis.
    pub ellipse: [f32; 2],
    /// The upper lid's height above the eye line and the lids' gap, in eye
    /// widths.
    pub lids: [f32; 2],
}

impl Look {
    /// What `reading` says.
    #[must_use]
    pub fn of(reading: &EyeReading) -> Self {
        Self { looked: [reading.across, reading.down], ellipse: reading.ellipse, lids: [reading.upper, reading.open] }
    }

    /// The iris's position alone, every other cue at naught.
    #[cfg(test)]
    #[must_use]
    pub fn plain(looked: [f32; 2]) -> Self {
        Self { looked, ..Self::default() }
    }

    fn wide(&self) -> Look64 {
        Look64 {
            looked: self.looked.map(f64::from),
            ellipse: self.ellipse.map(f64::from),
            lids: self.lids.map(f64::from),
        }
    }
}

/// [`Look`] in the fit's precision.
#[derive(Debug, Clone, Copy)]
struct Look64 {
    looked: [f64; 2],
    ellipse: [f64; 2],
    lids: [f64; 2],
}

/// One eye in a row: what it read and how sure the network was.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RowEye {
    pub look: Look,
    pub conf: f32,
}

/// One kept frame of a dot: what each eye read and how the head was held.
///
/// Stored as [`ROW_LEN`] numbers: for the driver's right eye then the left,
/// across, down, confidence, the ellipse's two numbers, the upper lid and
/// the lids' gap (an eye that was out is seven zeros); then the centred
/// head's yaw, pitch and roll in degrees and its x and y in millimetres (x
/// to the driver's left, y up).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Row {
    pub eyes: [Option<RowEye>; 2],
    pub head: [f32; 5],
}

impl Row {
    /// The row for a tracked frame: `None` on a blink or with no eye in.
    #[must_use]
    pub fn of(pose: &[f32; 6], gaze: &GazeFrame) -> Option<Self> {
        if gaze.blink {
            return None;
        }
        let eyes = gaze
            .eyes
            .map(|eye| eye.filter(EyeReading::seen).map(|eye| RowEye { look: Look::of(&eye), conf: eye.conf }));
        eyes.iter().any(Option::is_some).then_some(Self { eyes, head: [pose[0], pose[1], pose[2], pose[3], pose[4]] })
    }

    /// The row as stored.
    #[must_use]
    pub fn to_values(self) -> Vec<f32> {
        let mut values = Vec::with_capacity(ROW_LEN);
        for eye in self.eyes {
            match eye {
                Some(RowEye { look, conf }) => values.extend([
                    look.looked[0],
                    look.looked[1],
                    conf,
                    look.ellipse[0],
                    look.ellipse[1],
                    look.lids[0],
                    look.lids[1],
                ]),
                None => values.extend([0.0; EYE_LEN]),
            }
        }
        values.extend(self.head);
        values
    }

    /// A stored row; `None` unless it has [`ROW_LEN`] finite numbers and an
    /// eye in.
    #[must_use]
    pub fn from_values(values: &[f32]) -> Option<Self> {
        if values.len() != ROW_LEN || !values.iter().all(|value| value.is_finite()) {
            return None;
        }
        let eye = |at: usize| {
            let conf = values[at + 2];
            (conf > 0.0).then_some(RowEye {
                look: Look {
                    looked: [values[at], values[at + 1]],
                    ellipse: [values[at + 3], values[at + 4]],
                    lids: [values[at + 5], values[at + 6]],
                },
                conf,
            })
        };
        let eyes = [eye(0), eye(EYE_LEN)];
        let at = 2 * EYE_LEN;
        let head = [values[at], values[at + 1], values[at + 2], values[at + 3], values[at + 4]];
        eyes.iter().any(Option::is_some).then_some(Self { eyes, head })
    }
}

/// What a head pose says about the eyes, worked out once per frame.
#[derive(Debug, Clone, Copy)]
struct Geometry {
    /// The eyes' foreshortening across.
    cos_yaw: f64,
    /// The head's forward direction in the image's axes (x the image's
    /// right, y down).
    forward: [f64; 2],
    /// Each eye's position against where both sat at the centre pose, in
    /// millimetres across (the driver's left) and down — the driver's right
    /// eye first.
    shift: [[f64; 2]; 2],
}

impl Geometry {
    /// For the centred head `[yaw, pitch, roll, x, y]`.
    fn of(head: [f32; 5]) -> Self {
        let (yaw, pitch) = (f64::from(head[0]).to_radians(), f64::from(head[1]).to_radians());
        let (sin_yaw, cos_yaw, sin_pitch, cos_pitch) = (yaw.sin(), yaw.cos(), pitch.sin(), pitch.cos());
        // Pitch about the ears, then yaw about the vertical, in the camera's
        // axes: x the driver's left, y down, z away from the camera.
        let turn = |[x, y, z]: [f64; 3]| {
            let (y, z) = (y * cos_pitch + z * sin_pitch, -y * sin_pitch + z * cos_pitch);
            [x * cos_yaw - z * sin_yaw, y]
        };
        let pivot = [f64::from(head[3]), -f64::from(head[4])];
        let shift = [-1.0, 1.0].map(|side: f64| {
            let [x, y] = turn([side * EYE_LATERAL_MM, 0.0, -EYE_FORWARD_MM]);
            [pivot[0] + x, pivot[1] + y]
        });
        Self { cos_yaw, forward: [sin_yaw * cos_pitch, -sin_pitch], shift }
    }
}

/// The model's twenty-two numbers — see the module docs — and the lids'
/// references, which are measured, not fitted.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Params {
    pub bias: [[f64; 2]; 2],
    pub radius: f64,
    pub depth: f64,
    pub screen: [f64; 2],
    pub centre: [f64; 2],
    pub inverse_distance: f64,
    pub residual: [[f64; 4]; 2],
    /// How much the upper lid and the lids' gap add to the reading down.
    pub lids: [f64; 2],
    /// How far the gaze moves toward the ellipse's view of it, 0–1.
    pub ellipse: f64,
    /// Each eye's upper lid and lids' gap at the centre dot.
    pub lid_ref: [[f64; 2]; 2],
}

impl Params {
    /// The priors, with `bias` for the two eyes.
    fn assumed(bias: [[f64; 2]; 2]) -> Self {
        let mut vector = PRIOR;
        vector[..4].copy_from_slice(&[bias[0][0], bias[0][1], bias[1][0], bias[1][1]]);
        Self::from_vector(&vector, [[0.0; 2]; 2])
    }

    fn to_vector(self) -> [f64; PARAMS] {
        let [[qx0, qx1, qx2, qx3], [qy0, qy1, qy2, qy3]] = self.residual;
        [
            self.bias[0][0],
            self.bias[0][1],
            self.bias[1][0],
            self.bias[1][1],
            self.radius,
            self.depth,
            self.screen[0],
            self.screen[1],
            self.centre[0],
            self.centre[1],
            self.inverse_distance,
            qx0,
            qx1,
            qx2,
            qx3,
            qy0,
            qy1,
            qy2,
            qy3,
            self.lids[0],
            self.lids[1],
            self.ellipse,
        ]
    }

    fn from_vector(vector: &[f64; PARAMS], lid_ref: [[f64; 2]; 2]) -> Self {
        let at = |index: usize| vector[index];
        Self {
            bias: [[at(0), at(1)], [at(2), at(3)]],
            radius: at(4),
            depth: at(5),
            screen: [at(6), at(7)],
            centre: [at(8), at(9)],
            inverse_distance: at(10),
            residual: [[at(11), at(12), at(13), at(14)], [at(15), at(16), at(17), at(18)]],
            lids: [at(LIDS_AT), at(LIDS_AT + 1)],
            ellipse: at(ELLIPSE_AT),
            lid_ref,
        }
    }

    fn from_config(config: &GazeFitConfig) -> Self {
        let wide = |pair: [f32; 2]| pair.map(f64::from);
        Self {
            bias: config.bias.map(wide),
            radius: f64::from(config.radius),
            depth: f64::from(config.depth),
            screen: wide(config.screen),
            centre: wide(config.centre),
            inverse_distance: f64::from(config.inverse_distance),
            residual: config.residual.map(|row| row.map(f64::from)),
            lids: wide(config.lids),
            ellipse: f64::from(config.ellipse),
            lid_ref: config.lid_ref.map(wide),
        }
    }

    fn to_config(self, check: &Check) -> GazeFitConfig {
        let narrow_pair = |pair: [f64; 2]| pair.map(narrow);
        GazeFitConfig {
            version: GAZE_FIT_VERSION,
            bias: self.bias.map(narrow_pair),
            radius: narrow(self.radius),
            depth: narrow(self.depth),
            screen: narrow_pair(self.screen),
            centre: narrow_pair(self.centre),
            inverse_distance: narrow(self.inverse_distance),
            residual: self.residual.map(|row| row.map(narrow)),
            lids: narrow_pair(self.lids),
            ellipse: narrow(self.ellipse),
            lid_ref: self.lid_ref.map(narrow_pair),
            miss_deg: check.typical_deg,
            miss: check.typical,
            miss_across: check.typical_across,
        }
    }

    /// Where eye `eye` looks on the screen, in half-screens.
    fn eye_point(&self, eye: usize, look: &Look64, geometry: &Geometry) -> [f64; 2] {
        let eye = eye.min(1);
        let bias = self.bias[eye];
        let radius = self.radius.max(MIN_DIVISOR);
        let mut looked = look.looked;
        // The lids follow a look up or down: they add to the reading down,
        // each against its value at the centre dot.
        looked[1] +=
            self.lids[0] * (look.lids[0] - self.lid_ref[eye][0]) + self.lids[1] * (look.lids[1] - self.lid_ref[eye][1]);
        let mut gaze = [0.0; 2];
        for (axis, value) in gaze.iter_mut().enumerate() {
            *value = (looked[axis] * geometry.cos_yaw - bias[axis] + self.depth * geometry.forward[axis]) / radius;
        }
        // The ellipse's view of the same turn, signed by the position's.
        let tilt = look.ellipse;
        let lengths = tilt[0].hypot(tilt[1]) * gaze[0].hypot(gaze[1]);
        if self.ellipse != 0.0 && lengths > 1e-12 {
            let agree = ((tilt[0] * gaze[0] + tilt[1] * gaze[1]) / lengths * ELLIPSE_SIGN_GAIN).clamp(-1.0, 1.0);
            for (value, tilt) in gaze.iter_mut().zip(tilt) {
                *value += self.ellipse * (agree * tilt - *value);
            }
        }
        let sine = gaze[0].hypot(gaze[1]);
        if sine > MAX_SINE {
            gaze = gaze.map(|value| value * MAX_SINE / sine);
        }
        let ahead = (1.0 - gaze[0] * gaze[0] - gaze[1] * gaze[1]).sqrt();
        // The ray's slopes toward the driver's left and up.
        let (left, up) = (gaze[0] / ahead, -gaze[1] / ahead);
        let shift = geometry.shift[eye.min(1)];
        let x = self.centre[0] - (left + self.inverse_distance * shift[0]) / self.screen[0].max(MIN_DIVISOR);
        let y = self.centre[1] + (up - self.inverse_distance * shift[1]) / self.screen[1].max(MIN_DIVISOR);
        let [qx, qy] = self.residual;
        [
            x + qx[0] * y + qx[1] * x * x + qx[2] * x * y + qx[3] * y * y,
            y + qy[0] * x + qy[1] * x * x + qy[2] * x * y + qy[3] * y * y,
        ]
    }

    /// The angle between two screen points as seen from the eyes, in
    /// degrees.
    fn degrees_between(&self, a: [f64; 2], b: [f64; 2]) -> f64 {
        let ray = |point: [f64; 2]| {
            [
                -(point[0] - self.centre[0]) * self.screen[0].max(MIN_DIVISOR),
                (point[1] - self.centre[1]) * self.screen[1].max(MIN_DIVISOR),
                1.0,
            ]
        };
        let (a, b) = (ray(a), ray(b));
        let dot = a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let cross = [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
        let sine = (cross[0] * cross[0] + cross[1] * cross[1] + cross[2] * cross[2]).sqrt();
        sine.atan2(dot).to_degrees()
    }
}

/// A fitted eyeball model in use: the parameters and the straight-road
/// re-zero's shift.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fit {
    pub params: Params,
    /// The re-zero's shift of the centre across, in half-screens.
    pub shift: f32,
}

impl Fit {
    /// The fit stored in the settings, unshifted.
    #[must_use]
    pub fn from_config(config: &GazeFitConfig) -> Self {
        Self { params: Params::from_config(config), shift: 0.0 }
    }

    /// The model's priors, with each eye's rest `rest` (its reading while the
    /// driver looked straight ahead at the screen's middle) as the look that
    /// lands on the screen's middle: what the eyes use before a fit.
    #[must_use]
    pub fn uncalibrated(rest: [[f32; 2]; 2]) -> Self {
        let mut params = Params::assumed([[0.0; 2]; 2]);
        let geometry = Geometry::of([0.0; 5]);
        for (eye, (bias, rest)) in params.bias.iter_mut().zip(rest).enumerate() {
            // The turn that takes each eye from straight ahead to the middle
            // of the screen: the ray's slopes (left, up) are its offset from
            // the nose over the distance, and the gaze's image components
            // follow from them exactly.
            let [across, down] = geometry.shift[eye];
            let slope = [-params.inverse_distance * across, params.inverse_distance * down];
            let length = (1.0 + slope[0] * slope[0] + slope[1] * slope[1]).sqrt();
            let gaze = [slope[0] / length, -slope[1] / length];
            *bias = [f64::from(rest[0]) - params.radius * gaze[0], f64::from(rest[1]) - params.radius * gaze[1]];
        }
        Self { params, shift: 0.0 }
    }

    /// Where eye `eye` (0 the driver's right) looks, from what it read and
    /// the centred head pose.
    #[must_use]
    pub fn eye_point(&self, eye: usize, look: &Look, head: &[f32; 6]) -> ScreenPoint {
        let geometry = Geometry::of([head[0], head[1], head[2], head[3], head[4]]);
        let [x, y] = self.params.eye_point(eye, &look.wide(), &geometry);
        [narrow(x) + self.shift, narrow(y)]
    }

    /// The angle between two screen points as the fit sees them from the
    /// eyes, in degrees.
    #[must_use]
    pub fn degrees_between(&self, a: ScreenPoint, b: ScreenPoint) -> f32 {
        narrow(self.params.degrees_between(a.map(f64::from), b.map(f64::from)))
    }
}

/// Where the head alone points on the screen, by the assumed screen — what
/// the gaze marker's cross shows.
#[must_use]
pub fn head_point(head: &[f32; 6]) -> ScreenPoint {
    let (yaw, pitch) = (f64::from(head[0]).to_radians(), f64::from(head[1]).to_radians());
    let [half_width, half_height] = ASSUMED_SCREEN;
    // Yaw is positive to the driver's left, the screen's x to the right.
    [narrow(-yaw.tan() / half_width), narrow(pitch.tan() / yaw.cos() / half_height)]
}

/// A dot ready for the fit: where it was and its rows with their geometry.
#[derive(Debug, Clone)]
struct FitDot {
    at: [f64; 2],
    rows: Vec<(Row, Geometry)>,
}

/// The usable dots of `targets` — this version, enough rows — with their
/// index in `targets`.
fn usable(targets: &[GazeTarget]) -> Vec<(usize, FitDot)> {
    targets
        .iter()
        .enumerate()
        .filter(|(_, target)| target.version == GAZE_FIT_VERSION)
        .filter_map(|(index, target)| {
            let rows: Vec<(Row, Geometry)> = target
                .rows
                .iter()
                .filter_map(|values| Row::from_values(values))
                .map(|row| (row, Geometry::of(row.head)))
                .collect();
            (rows.len() >= MIN_ROWS).then(|| (index, FitDot { at: target.at.map(f64::from), rows }))
        })
        .collect()
}

/// Each eye's median reading at the dot nearest the screen's middle with the
/// head nearest still — the biases' prior — and its upper lid and lids' gap
/// there: the lids' references.
fn centre_reference(dots: &[&FitDot]) -> ([[f64; 2]; 2], [[f64; 2]; 2]) {
    let still_yaw = |dot: &FitDot| {
        let mut yaws: Vec<f64> = dot.rows.iter().map(|(row, _)| f64::from(row.head[0]).abs()).collect();
        median(&mut yaws)
    };
    let centre = dots
        .iter()
        .min_by(|a, b| {
            let cost = |dot: &FitDot| dot.at[0].hypot(dot.at[1]) + still_yaw(dot) / 10.0;
            cost(a).total_cmp(&cost(b))
        })
        .copied();
    let median_of = |eye: usize, pick: &dyn Fn(&Look) -> f32| {
        let mut values: Vec<f64> = centre
            .iter()
            .flat_map(|dot| &dot.rows)
            .filter_map(|(row, _)| row.eyes[eye].map(|seen| f64::from(pick(&seen.look))))
            .collect();
        median(&mut values)
    };
    let bias = [0, 1].map(|eye| [median_of(eye, &|look| look.looked[0]), median_of(eye, &|look| look.looked[1])]);
    let lid_ref = [0, 1].map(|eye| [median_of(eye, &|look| look.lids[0]), median_of(eye, &|look| look.lids[1])]);
    (bias, lid_ref)
}

/// What a fit is held to: each number's prior and spread, and the lids'
/// references.
struct Ridge {
    prior: [f64; PARAMS],
    spread: [f64; PARAMS],
    lid_ref: [[f64; 2]; 2],
}

/// The fit's weighted residuals for `vector` over `dots`, then the ridge's,
/// into `out`.
fn residuals(vector: &[f64; PARAMS], ridge: &Ridge, dots: &[&FitDot], out: &mut Vec<f64>) {
    out.clear();
    let params = Params::from_vector(vector, ridge.lid_ref);
    for dot in dots {
        // Every dot is one look, however many frames it kept.
        let per_dot = 1.0 / f64::from(u32::try_from(dot.rows.len().max(1)).unwrap_or(u32::MAX)).sqrt();
        for (row, geometry) in &dot.rows {
            for (eye, seen) in row.eyes.iter().enumerate() {
                let Some(seen) = seen else {
                    continue;
                };
                let weight = per_dot * f64::from(seen.conf).sqrt();
                let [x, y] = params.eye_point(eye, &seen.look.wide(), geometry);
                out.push(weight * (x - dot.at[0]) / DATA_SIGMA[0]);
                out.push(weight * (y - dot.at[1]) / DATA_SIGMA[1]);
            }
        }
    }
    out.extend(
        vector.iter().zip(&ridge.prior).zip(&ridge.spread).map(|((value, mean), spread)| (value - mean) / spread),
    );
}

/// Fits the model on `dots` with the cues `features` by Levenberg–Marquardt
/// from `start` (the priors when `None`); `None` if the rows pin nothing
/// down.
fn solve(dots: &[&FitDot], start: Option<&Params>, features: Features) -> Option<Params> {
    let mut prior = PRIOR;
    let (bias, lid_ref) = centre_reference(dots);
    prior[..4].copy_from_slice(&[bias[0][0], bias[0][1], bias[1][0], bias[1][1]]);
    let mut spread = SPREAD;
    if !features.lids {
        spread[LIDS_AT..LIDS_AT + 2].fill(PINNED_SPREAD);
    }
    if !features.ellipse {
        spread[ELLIPSE_AT] = PINNED_SPREAD;
    }
    let ridge = Ridge { prior, spread, lid_ref };
    let mut vector = start.map_or(prior, |start| start.to_vector());
    // A cue left out starts, and stays, at naught.
    for (index, pinned) in spread.iter().enumerate() {
        if *pinned <= PINNED_SPREAD {
            vector[index] = prior[index];
        }
    }
    let mut base = Vec::new();
    let mut probe = Vec::new();
    residuals(&vector, &ridge, dots, &mut base);
    let mut cost: f64 = base.iter().map(|value| value * value).sum();
    let mut damping = 1e-3;
    for _ in 0..MAX_ITERATIONS {
        residuals(&vector, &ridge, dots, &mut base);
        let mut jacobian = vec![[0.0_f64; PARAMS]; base.len()];
        for column in 0..PARAMS {
            let step = 1e-6 * vector[column].abs().max(1e-3);
            let mut moved = vector;
            moved[column] += step;
            residuals(&moved, &ridge, dots, &mut probe);
            for (row, (after, before)) in jacobian.iter_mut().zip(probe.iter().zip(&base)) {
                row[column] = (after - before) / step;
            }
        }
        let mut normal = [[0.0_f64; PARAMS]; PARAMS];
        let mut gradient = [0.0_f64; PARAMS];
        for (row, residual) in jacobian.iter().zip(&base) {
            for i in 0..PARAMS {
                gradient[i] += row[i] * residual;
                for j in 0..PARAMS {
                    normal[i][j] += row[i] * row[j];
                }
            }
        }
        let mut improved = false;
        while damping < 1e12 {
            let mut damped = normal;
            for (index, line) in damped.iter_mut().enumerate() {
                line[index] += damping * normal[index][index].max(1e-9);
            }
            let step = solve_linear(damped, gradient.map(|value| -value))?;
            let mut trial = vector;
            for (value, change) in trial.iter_mut().zip(step) {
                *value += change;
            }
            residuals(&trial, &ridge, dots, &mut probe);
            let trial_cost: f64 = probe.iter().map(|value| value * value).sum();
            if trial_cost.is_finite() && trial_cost < cost {
                let largest = step.iter().fold(0.0_f64, |largest, change| largest.max(change.abs()));
                vector = trial;
                damping = (damping * 0.3).max(1e-12);
                improved = largest > 1e-10 && (cost - trial_cost) > 1e-12 * cost.max(1.0);
                cost = trial_cost;
                break;
            }
            damping *= 10.0;
        }
        if !improved {
            break;
        }
    }
    vector.iter().all(|value| value.is_finite()).then(|| Params::from_vector(&vector, lid_ref))
}

/// Solves `matrix · x = rhs` by Gaussian elimination with partial pivoting;
/// `None` if the matrix is singular.
fn solve_linear(mut matrix: [[f64; PARAMS]; PARAMS], mut rhs: [f64; PARAMS]) -> Option<[f64; PARAMS]> {
    for column in 0..PARAMS {
        let pivot = (column..PARAMS).max_by(|a, b| matrix[*a][column].abs().total_cmp(&matrix[*b][column].abs()))?;
        if matrix[pivot][column].abs() < 1e-300 {
            return None;
        }
        matrix.swap(column, pivot);
        rhs.swap(column, pivot);
        for row in column + 1..PARAMS {
            let factor = matrix[row][column] / matrix[column][column];
            let pivot_row = matrix[column];
            for (target, pivot) in matrix[row].iter_mut().zip(pivot_row).skip(column) {
                *target -= factor * pivot;
            }
            rhs[row] -= factor * rhs[column];
        }
    }
    let mut solution = [0.0; PARAMS];
    for row in (0..PARAMS).rev() {
        let known: f64 = (row + 1..PARAMS).map(|k| matrix[row][k] * solution[k]).sum();
        solution[row] = (rhs[row] - known) / matrix[row][row];
    }
    solution.iter().all(|value| value.is_finite()).then_some(solution)
}

/// Where a dot's rows put the eyes, both eyes in each row weighted by their
/// confidence, as the median over the rows.
fn predict(params: &Params, dot: &FitDot) -> [f64; 2] {
    let mut xs = Vec::with_capacity(dot.rows.len());
    let mut ys = Vec::with_capacity(dot.rows.len());
    for (row, geometry) in &dot.rows {
        let (mut sum, mut weight) = ([0.0; 2], 0.0);
        for (eye, seen) in row.eyes.iter().enumerate() {
            if let Some(seen) = seen {
                let point = params.eye_point(eye, &seen.look.wide(), geometry);
                let conf = f64::from(seen.conf);
                sum = [sum[0] + point[0] * conf, sum[1] + point[1] * conf];
                weight += conf;
            }
        }
        if weight > 0.0 {
            xs.push(sum[0] / weight);
            ys.push(sum[1] / weight);
        }
    }
    [median(&mut xs), median(&mut ys)]
}

/// Fits the model with the cues `features` on every usable dot, and checks
/// it leaving each dot out in turn; `None` with fewer than [`MIN_TARGETS`]
/// usable dots.
#[must_use]
pub fn fit_checked(targets: &[GazeTarget], features: Features) -> Option<(GazeFitConfig, Check)> {
    let (params, check) = fit_and_check(targets, features)?;
    Some((params.to_config(&check), check))
}

/// How well a fit predicts dots it has not seen.
#[derive(Debug, Clone, PartialEq)]
pub struct Check {
    /// Each usable dot's miss when left out, in degrees, in the targets'
    /// order.
    pub misses_deg: Vec<f32>,
    /// The same misses in half-screens.
    pub misses: Vec<f32>,
    /// The root mean square of the misses in degrees: the typical miss.
    pub typical_deg: f32,
    /// The typical miss in half-screens.
    pub typical: f32,
    /// Each usable dot's miss across alone, in half-screens: what the rough
    /// lean's zones are told apart by.
    pub misses_across: Vec<f32>,
    /// Their root mean square: the typical miss across.
    pub typical_across: f32,
    /// The largest miss in degrees, and which dot it was (its index in
    /// `targets`).
    pub worst: (usize, f32),
    /// The screen as the fit sees it from the eyes, in degrees across and
    /// down: a sanity check a driver can hold up against the real one.
    pub screen_deg: [f32; 2],
}

impl Check {
    /// Which lean this check allows with the dead zone `dead_zone`: the
    /// precise one if it can, else the rough one if it can.
    #[must_use]
    pub fn lean_kind(&self, dead_zone: f32) -> LeanKind {
        if self.typical_deg <= LEAN_MISS_DEG && self.typical < dead_zone {
            LeanKind::Precise
        } else if self.typical_across <= ROUGH_MISS {
            LeanKind::Rough
        } else {
            LeanKind::None
        }
    }
}

/// The fit on every usable dot, and its leave-one-dot-out check: each dot
/// left out in turn, the rest fitted, and how far the left-out dot's median
/// prediction lands from it.
fn fit_and_check(targets: &[GazeTarget], features: Features) -> Option<(Params, Check)> {
    let dots = usable(targets);
    if dots.len() < MIN_TARGETS {
        return None;
    }
    let all: Vec<&FitDot> = dots.iter().map(|(_, dot)| dot).collect();
    let full = solve(&all, None, features)?;
    let mut misses_deg = Vec::with_capacity(dots.len());
    let mut misses = Vec::with_capacity(dots.len());
    let mut misses_across = Vec::with_capacity(dots.len());
    let mut worst = (0, 0.0_f32);
    for (left_out, (index, dot)) in dots.iter().enumerate() {
        let rest: Vec<&FitDot> =
            dots.iter().enumerate().filter(|(other, _)| *other != left_out).map(|(_, (_, dot))| dot).collect();
        let params = solve(&rest, Some(&full), features)?;
        let predicted = predict(&params, dot);
        let miss_deg = narrow(full.degrees_between(predicted, dot.at));
        misses.push(narrow((predicted[0] - dot.at[0]).hypot(predicted[1] - dot.at[1])));
        misses_across.push(narrow((predicted[0] - dot.at[0]).abs()));
        if miss_deg > worst.1 {
            worst = (*index, miss_deg);
        }
        misses_deg.push(miss_deg);
    }
    let rms = |values: &[f32]| {
        let count = f32::from(u16::try_from(values.len()).unwrap_or(u16::MAX)).max(1.0);
        (values.iter().map(|value| value * value).sum::<f32>() / count).sqrt()
    };
    let screen_deg = full.screen.map(|tangent| narrow(2.0 * tangent.max(MIN_DIVISOR).atan().to_degrees()));
    let check = Check {
        typical_deg: rms(&misses_deg),
        typical: rms(&misses),
        typical_across: rms(&misses_across),
        misses_deg,
        misses,
        misses_across,
        worst,
        screen_deg,
    };
    Some((full, check))
}

/// The check in the driver's words: how far from where they look the
/// estimate lands, in degrees and as a share of the screen's width.
#[must_use]
pub fn describe(check: &Check) -> String {
    // A miss in half-screens is half that in screen widths.
    let percent = (check.typical * 50.0).round();
    format!(
        "On this camera your gaze lands within about {:.1}\u{b0} of where you look \u{2014} {percent:.0} % of the \
         screen\u{2019}s width.",
        check.typical_deg
    )
}

/// The rows a dot's capture recorded: every tracked frame of `samples` with
/// an eye in and no blink, at most [`KEPT_ROWS`] of them spread evenly.
#[must_use]
pub fn rows(samples: &[Sample]) -> Vec<Vec<f32>> {
    let all: Vec<Vec<f32>> =
        samples.iter().filter_map(|sample| Row::of(&sample.face?.pose, &sample.gaze?)).map(Row::to_values).collect();
    if all.len() <= KEPT_ROWS {
        return all;
    }
    (0..KEPT_ROWS).filter_map(|index| all.get(index * all.len() / KEPT_ROWS).cloned()).collect()
}

/// The median of `values`, reordering them; zero for none.
fn median(values: &mut [f64]) -> f64 {
    values.sort_by(f64::total_cmp);
    values.get(values.len() / 2).copied().unwrap_or(0.0)
}

#[expect(clippy::cast_possible_truncation, reason = "fit values are of order one; f32 holds them exactly enough")]
fn narrow(value: f64) -> f32 {
    value as f32
}

/// Where a dot's capture is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DotStage {
    /// The eyes are finding the dot.
    Settling,
    /// Recording.
    Holding,
}

/// How a dot's capture ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DotEnding {
    /// Recorded: enough frames with an eye in.
    Recorded,
    /// Too few frames with an eye in; nothing kept.
    Missed,
    /// Cancelled, or replaced by another.
    Stopped,
}

/// The dot capture that ended last.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DotFinished {
    /// Its place in the order captures were started, from 1.
    pub serial: u32,
    /// Which of [`DOTS`].
    pub index: usize,
    pub ending: DotEnding,
}

/// What the settings page shows of the dots.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DotsView {
    /// The dot being captured and its stage.
    pub running: Option<(usize, DotStage)>,
    /// Which of [`DOTS`] have been recorded.
    pub taken: [bool; DOTS.len()],
    /// How many captures have been started — see `calibrate::View::started`.
    pub started: u32,
    pub finished: Option<DotFinished>,
    /// The last miss, in words.
    pub message: Option<String>,
}

/// A dot capture under way: which dot, since when, and its serial.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Running {
    pub index: usize,
    pub since: Instant,
    pub serial: u32,
}

/// The dots between frames: the capture under way and every dot recorded
/// this session.
#[derive(Debug, Default)]
pub struct Dots {
    recorded: [Option<GazeTarget>; DOTS.len()],
    running: Option<Running>,
    started: u32,
    finished: Option<DotFinished>,
    message: Option<String>,
}

impl Dots {
    /// Starts capturing dot `index` at `now`, replacing any capture under
    /// way. An index past the last dot is ignored.
    pub fn start(&mut self, index: usize, now: Instant) {
        if index >= DOTS.len() {
            return;
        }
        self.cancel();
        self.started = self.started.wrapping_add(1);
        self.running = Some(Running { index, since: now, serial: self.started });
        self.message = None;
    }

    /// Stops the capture under way; nothing recorded changes.
    pub fn cancel(&mut self) {
        if let Some(running) = self.running.take() {
            self.finished =
                Some(DotFinished { serial: running.serial, index: running.index, ending: DotEnding::Stopped });
        }
    }

    /// Stops any capture and forgets every dot recorded: a fresh start.
    pub fn forget(&mut self) {
        self.cancel();
        self.recorded = Default::default();
        self.message = None;
    }

    /// The capture under way, if one is — what the eye recording labels its
    /// frames with.
    #[must_use]
    pub fn running(&self) -> Option<Running> {
        self.running
    }

    /// The earliest sample the capture under way needs, if one is.
    #[must_use]
    pub fn wanted_since(&self) -> Option<Instant> {
        self.running.map(|running| running.since + DOT_SETTLE)
    }

    /// Moves the capture under way on to `now` with the tracker's samples.
    /// Returns whether a dot was recorded — the fit is then due again.
    pub fn advance(&mut self, now: Instant, samples: &[Sample]) -> bool {
        let Some(Running { index, since, serial }) = self.running else {
            return false;
        };
        let (from, to) = (since + DOT_SETTLE, since + DOT_SETTLE + DOT_HOLD);
        if now < to + DOT_GRACE {
            return false;
        }
        self.running = None;
        let held: Vec<Sample> = samples.iter().filter(|sample| sample.at >= from && sample.at <= to).copied().collect();
        let kept = rows(&held);
        let seen = held.iter().filter(|sample| eyes_in(sample)).count();
        let (Some(dot), true) = (DOTS.get(index), kept.len() >= MIN_ROWS) else {
            self.message = Some(format!(
                "Your eyes were read in {seen} of {} frames at that dot \u{2014} look straight at it, eyes open, and \
                 try again.",
                held.len()
            ));
            self.finished = Some(DotFinished { serial, index, ending: DotEnding::Missed });
            return false;
        };
        if let Some(slot) = self.recorded.get_mut(index) {
            *slot = Some(GazeTarget { version: GAZE_FIT_VERSION, at: dot.at, rows: kept });
        }
        self.finished = Some(DotFinished { serial, index, ending: DotEnding::Recorded });
        true
    }

    /// Every dot recorded, in the dots' order.
    #[must_use]
    pub fn targets(&self) -> Vec<GazeTarget> {
        self.recorded.iter().flatten().cloned().collect()
    }

    /// What the settings page shows, as of `now`.
    #[must_use]
    pub fn view(&self, now: Instant) -> DotsView {
        let running = self.running.map(|running| {
            let stage = if now < running.since + DOT_SETTLE { DotStage::Settling } else { DotStage::Holding };
            (running.index, stage)
        });
        DotsView {
            running,
            taken: std::array::from_fn(|index| self.recorded.get(index).is_some_and(Option::is_some)),
            started: self.started,
            finished: self.finished,
            message: self.message.clone(),
        }
    }
}

/// Whether a sample tracked the face with an eye in and no blink.
fn eyes_in(sample: &Sample) -> bool {
    sample.face.is_some()
        && sample.gaze.is_some_and(|gaze| !gaze.blink && gaze.eyes.iter().any(|eye| eye.is_some_and(|eye| eye.seen())))
}

/// The straight-road re-zero: keeps the fitted centre true through a stint.
#[derive(Debug, Clone, Copy, Default)]
pub struct Rezero {
    /// The shift in force, in half-screens across.
    shift: f32,
    /// Since when the car has been on a straight.
    straight_since: Option<u64>,
    /// When the last step ran.
    last_ms: Option<u64>,
}

impl Rezero {
    /// One tracker step: `straight` is the sim's word, `fixation` where the
    /// eyes rest with the shift in force. Returns the shift to apply.
    pub fn step(&mut self, now_ms: u64, straight: bool, fixation: Option<ScreenPoint>) -> f32 {
        let dt_ms = self.last_ms.map_or(0, |last| now_ms.saturating_sub(last));
        self.last_ms = Some(now_ms);
        self.straight_since = straight.then_some(self.straight_since.unwrap_or(now_ms));
        let settled = self.straight_since.is_some_and(|since| now_ms.saturating_sub(since) >= REZERO_SETTLE_MS);
        if let Some([x, _]) = fixation.filter(|_| settled) {
            let seconds = f32::from(u16::try_from(dt_ms).unwrap_or(u16::MAX)) / 1000.0;
            let pull = 1.0 - (-seconds / REZERO_TIME_CONSTANT_SECS).exp();
            self.shift = (self.shift - x * pull).clamp(-REZERO_LIMIT, REZERO_LIMIT);
        }
        self.shift
    }

    /// The shift in force.
    #[must_use]
    pub fn shift(&self) -> f32 {
        self.shift
    }

    /// Forgets the shift: a new fit, or head tracking switched on afresh.
    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
pub(crate) mod rig {
    //! A synthetic driver, eyeballs and all, ray-traced through a pinhole
    //! camera on top of a screen — the ground truth the fit is tested
    //! against. Deliberately not the fit's own model: real perspective,
    //! real 3D corners at different depths, eyes converging on each dot with
    //! a few degrees between their optical and visual axes, and a centre of
    //! rotation behind the corners at a depth and radius the priors do not
    //! assume.

    /// Camera: focal length in pixels and principal point (1080p, ~69°).
    const FOCAL: f64 = 1400.0;
    const PRINCIPAL: [f64; 2] = [960.0, 540.0];
    /// The screen: half-width, half-height and its centre's drop below the
    /// camera, millimetres.
    pub const HALF_WIDTH: f64 = 300.0;
    pub const HALF_HEIGHT: f64 = 170.0;
    const DROP: f64 = 195.0;
    /// The head's pivot at rest: x (the driver's left), y down, z away, mm.
    const PIVOT: [f64; 3] = [0.0, 80.0, 720.0];
    /// The iris centre's distance from the centre of rotation, mm: a ball a
    /// little smaller than the prior's (0.35 eye widths, not 0.37).
    const IRIS_RADIUS: f64 = 10.0;
    /// The angle between the optical and visual axes, degrees across
    /// (outward) and down.
    const KAPPA: [f64; 2] = [4.0, 1.5];

    fn turn(yaw: f64, pitch: f64, [x, y, z]: [f64; 3]) -> [f64; 3] {
        let (sy, cy, sp, cp) = (yaw.sin(), yaw.cos(), pitch.sin(), pitch.cos());
        let (y, z) = (y * cp + z * sp, -y * sp + z * cp);
        [x * cy - z * sy, y, x * sy + z * cy]
    }

    fn add(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
        [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
    }

    fn project(point: [f64; 3]) -> [f64; 2] {
        [PRINCIPAL[0] + FOCAL * point[0] / point[2], PRINCIPAL[1] + FOCAL * point[1] / point[2]]
    }

    /// A screen point (half-screens) in the camera's space.
    pub fn on_screen(at: [f64; 2]) -> [f64; 3] {
        [-at[0] * HALF_WIDTH, DROP - at[1] * HALF_HEIGHT, 0.0]
    }

    /// The cyclopean eye's position for a head pose.
    pub fn eyes_at(yaw_deg: f64, pitch_deg: f64, shift: [f64; 2]) -> [f64; 3] {
        let pivot = [PIVOT[0] + shift[0], PIVOT[1] - shift[1], PIVOT[2]];
        add(pivot, turn(yaw_deg.to_radians(), pitch_deg.to_radians(), [0.0, 0.0, -super::EYE_FORWARD_MM]))
    }

    /// The angle at the eyes between two screen points, degrees.
    pub fn degrees_apart(a: [f64; 2], b: [f64; 2], eyes: [f64; 3]) -> f64 {
        let (a, b) = (on_screen(a), on_screen(b));
        let (u, v) =
            ([a[0] - eyes[0], a[1] - eyes[1], a[2] - eyes[2]], [b[0] - eyes[0], b[1] - eyes[1], b[2] - eyes[2]]);
        let dot = u[0] * v[0] + u[1] * v[1] + u[2] * v[2];
        let norm = |w: [f64; 3]| (w[0] * w[0] + w[1] * w[1] + w[2] * w[2]).sqrt();
        (dot / norm(u) / norm(v)).clamp(-1.0, 1.0).acos().to_degrees()
    }

    /// What the camera reads of both eyes (across, down, eye widths; the
    /// driver's right eye first) as the driver looks at `at` with the head
    /// at `yaw_deg`/`pitch_deg` and shifted `shift` (mm, left and up), the
    /// eyes off the dot by `error` degrees.
    pub fn read(at: [f64; 2], yaw_deg: f64, pitch_deg: f64, shift: [f64; 2], error: [f64; 2]) -> [[f32; 2]; 2] {
        read_with_tilt(at, yaw_deg, pitch_deg, shift, error).map(|(looked, _, _)| looked)
    }

    /// [`read`], with each eye's iris turn from the camera as its ellipse
    /// shows it (`gaze::EyeReading::ellipse`) and how far it looks up, in
    /// radians.
    pub fn read_with_tilt(
        at: [f64; 2],
        yaw_deg: f64,
        pitch_deg: f64,
        shift: [f64; 2],
        error: [f64; 2],
    ) -> [([f32; 2], [f32; 2], f64); 2] {
        let (yaw, pitch) = (yaw_deg.to_radians(), pitch_deg.to_radians());
        let pivot = [PIVOT[0] + shift[0], PIVOT[1] - shift[1], PIVOT[2]];
        let target = on_screen(at);
        [-1.0_f64, 1.0].map(|side| {
            let centre = [side * super::EYE_LATERAL_MM, 0.0, -super::EYE_FORWARD_MM];
            let outer = add(centre, [side * 15.0, 2.0, -4.0]);
            let inner = add(centre, [-side * 13.0, 1.0, -9.0]);
            let [centre, outer, inner] = [centre, outer, inner].map(|point| add(pivot, turn(yaw, pitch, point)));
            let to = [target[0] - centre[0], target[1] - centre[1], target[2] - centre[2]];
            let length = (to[0] * to[0] + to[1] * to[1] + to[2] * to[2]).sqrt();
            let across = (to[0] / length).atan2(-to[2] / length) + (side * KAPPA[0] + error[0]).to_radians();
            let up = (-to[1] / length).asin() - (KAPPA[1] + error[1]).to_radians();
            let gaze = [across.sin() * up.cos(), -up.sin(), -across.cos() * up.cos()];
            let iris = add(centre, gaze.map(|component| component * IRIS_RADIUS));
            let (outer, inner, iris) = (project(outer), project(inner), project(iris));
            let width = (outer[0] - inner[0]).hypot(outer[1] - inner[1]);
            let middle = [f64::midpoint(outer[0], inner[0]), f64::midpoint(outer[1], inner[1])];
            // The iris's turn from the line to the camera, along the image.
            let length = (centre[0] * centre[0] + centre[1] * centre[1] + centre[2] * centre[2]).sqrt();
            let sight = centre.map(|value| -value / length);
            let along = gaze[0] * sight[0] + gaze[1] * sight[1] + gaze[2] * sight[2];
            let mut tilt = [gaze[0] - along * sight[0], gaze[1] - along * sight[1]];
            if tilt[0] < 0.0 {
                tilt = [-tilt[0], -tilt[1]];
            }
            (
                [super::narrow((iris[0] - middle[0]) / width), super::narrow((iris[1] - middle[1]) / width)],
                tilt.map(super::narrow),
                up,
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The live fit on `targets`.
    fn fit(targets: &[GazeTarget]) -> Option<GazeFitConfig> {
        fit_checked(targets, LIVE_FEATURES).map(|(fit, _)| fit)
    }

    /// The live fit's check on `targets`.
    fn check(targets: &[GazeTarget]) -> Option<Check> {
        fit_checked(targets, LIVE_FEATURES).map(|(_, check)| check)
    }

    /// The dots as the rig's driver follows them: each dot's head hold as a
    /// yaw (toward the left edge is a turn to the driver's left), `frames`
    /// rows each, readings wobbled by `noise` eye widths and the pose by
    /// `pose_noise` degrees, the eyes off each dot by up to `fixation`
    /// degrees.
    fn followed(frames: usize, noise: f32, pose_noise: f32, fixation: f64) -> Vec<GazeTarget> {
        DOTS.iter()
            .enumerate()
            .map(|(dot_index, dot)| {
                let yaw = match dot.head {
                    HeadHold::Still => 0.0,
                    HeadHold::Toward => -10.0 * f64::from(dot.at[0].signum()),
                    HeadHold::Aside => 10.0,
                };
                let at = dot.at.map(f64::from);
                let wobble = |n: usize, scale: f32| {
                    let phase = f32::from(u16::try_from(n % 9973).unwrap_or(0));
                    scale * ((phase * 1.37).sin() + (phase * 0.73).cos()) / 1.4
                };
                let error = [
                    fixation * f64::from(wobble(dot_index * 31 + 3, 1.0)),
                    fixation * f64::from(wobble(dot_index * 17 + 5, 1.0)),
                ];
                let rows = (0..frames)
                    .map(|frame| {
                        let seed = dot_index * 1000 + frame * 7;
                        let looked = rig::read(at, yaw, 0.0, [0.0, 0.0], error);
                        let eye = |eye: usize, offset: usize| RowEye {
                            look: Look::plain([
                                looked[eye][0] + wobble(seed + offset, noise),
                                looked[eye][1] + wobble(seed + offset + 3, noise),
                            ]),
                            conf: 0.9,
                        };
                        let row = Row {
                            eyes: [Some(eye(0, 11)), Some(eye(1, 29))],
                            head: [
                                super::narrow(yaw) + wobble(seed + 41, pose_noise),
                                wobble(seed + 43, pose_noise),
                                0.0,
                                0.0,
                                0.0,
                            ],
                        };
                        row.to_values()
                    })
                    .collect();
                GazeTarget { version: GAZE_FIT_VERSION, at: dot.at, rows }
            })
            .collect()
    }

    /// The fitted model's error against the rig's truth over a grid of the
    /// screen with the head at several yaws: mean and largest, in degrees.
    fn grid_error(fit: &Fit) -> (f64, f64) {
        let mut errors = Vec::new();
        for yaw in [-10.0, -5.0, 0.0, 5.0, 10.0] {
            for column in 0..7 {
                for row in 0..5 {
                    let at = [-0.9 + 0.3 * f64::from(column), -0.9 + 0.45 * f64::from(row)];
                    let looked = rig::read(at, yaw, 0.0, [0.0, 0.0], [0.0, 0.0]);
                    let head = [super::narrow(yaw), 0.0, 0.0, 0.0, 0.0, 0.0];
                    let points = [
                        fit.eye_point(0, &Look::plain(looked[0]), &head),
                        fit.eye_point(1, &Look::plain(looked[1]), &head),
                    ];
                    let fused =
                        [f64::from(points[0][0] + points[1][0]) / 2.0, f64::from(points[0][1] + points[1][1]) / 2.0];
                    errors.push(rig::degrees_apart(fused, at, rig::eyes_at(yaw, 0.0, [0.0, 0.0])));
                }
            }
        }
        let count = f64::from(u32::try_from(errors.len()).unwrap_or(1));
        (errors.iter().sum::<f64>() / count, errors.iter().fold(0.0, |largest: f64, error| largest.max(*error)))
    }

    #[test]
    fn the_fit_recovers_a_synthetic_driver_to_half_a_degree() {
        let fitted = fit(&followed(15, 0.0, 0.0, 0.0)).expect("ten clean dots fit");
        let (mean, largest) = grid_error(&Fit::from_config(&fitted));
        // The largest error is at the screen's edges, which the model carries
        // the fit to past the dots at 0.6.
        assert!(mean < 0.2 && largest < 0.6, "mean {mean:.3}°, largest {largest:.3}° over the screen, head ±10°");
        assert!(fitted.miss_deg < 0.5, "the check agrees: {}°", fitted.miss_deg);
        assert!(fitted.passes(1.0 / 3.0));
    }

    #[test]
    fn noise_shows_in_the_check_and_a_fixation_error_is_not_fitted_away() {
        let clean = check(&followed(15, 0.0, 0.0, 0.0)).expect("checks");
        let noisy = check(&followed(15, 0.004, 0.3, 0.0)).expect("checks");
        let human = check(&followed(15, 0.004, 0.3, 0.5)).expect("checks");
        assert_eq!(noisy.misses_deg.len(), 10);
        assert!(
            clean.typical_deg < noisy.typical_deg && noisy.typical_deg < human.typical_deg,
            "{clean:?} {noisy:?} {human:?}"
        );
        // The plan's target, met with a driver who looks half a degree off
        // each dot and a camera this noisy.
        assert!(human.typical_deg < LEAN_MISS_DEG, "{human:?}");
        let fitted = fit(&followed(15, 0.004, 0.3, 0.5)).expect("fits");
        let (mean, _) = grid_error(&Fit::from_config(&fitted));
        assert!(mean < 1.0, "the fit itself stays close to the truth: {mean:.2}°");
    }

    #[test]
    fn the_screen_is_seen_about_its_true_size() {
        let check = check(&followed(15, 0.0, 0.0, 0.0)).expect("checks");
        // 60 × 34 cm at about 66 cm: 49° × 29°, as the rig has it, within
        // the tenth an eyeball's radius varies by.
        let truth =
            [2.0 * (rig::HALF_WIDTH / 658.0).atan().to_degrees(), 2.0 * (rig::HALF_HEIGHT / 658.0).atan().to_degrees()];
        for (seen, truth) in check.screen_deg.iter().zip(truth) {
            assert!((f64::from(*seen) / truth - 1.0).abs() < 0.15, "{:?} against {truth:?}", check.screen_deg);
        }
    }

    #[test]
    fn too_few_dots_or_old_ones_do_not_fit() {
        let mut few = followed(15, 0.0, 0.0, 0.0);
        few.truncate(MIN_TARGETS - 1);
        assert!(fit(&few).is_none());
        let mut thin = followed(15, 0.0, 0.0, 0.0);
        for target in thin.iter_mut().skip(3) {
            target.rows.truncate(MIN_ROWS - 1);
        }
        assert!(fit(&thin).is_none(), "dots with too few frames do not count");
        let mut old = followed(15, 0.0, 0.0, 0.0);
        for target in &mut old {
            target.version = 0;
        }
        assert!(fit(&old).is_none(), "a first-pass dot is never read as this version's");
    }

    #[test]
    fn a_row_round_trips_and_an_eye_out_is_kept_out() {
        let look = Look { looked: [0.05, -0.02], ellipse: [0.3, -0.1], lids: [0.17, 0.31] };
        let row = Row { eyes: [Some(RowEye { look, conf: 0.8 }), None], head: [3.0, -1.0, 0.5, 4.0, -2.0] };
        let values = row.to_values();
        assert_eq!(values.len(), ROW_LEN);
        assert_eq!(Row::from_values(&values), Some(row));
        assert_eq!(Row::from_values(&values[..7]), None, "a first-pass row is not read");
        assert_eq!(Row::from_values(&values[..11]), None, "nor a second-pass one");
        assert_eq!(Row::from_values(&[0.0; ROW_LEN]), None, "no eye in");
    }

    #[test]
    fn one_eye_alone_still_fits() {
        let mut one_eyed = followed(15, 0.0, 0.0, 0.0);
        for target in &mut one_eyed {
            for values in &mut target.rows {
                values[EYE_LEN..2 * EYE_LEN].fill(0.0);
            }
        }
        let fitted = fit(&one_eyed).expect("the right eye alone fits");
        assert!(fitted.miss_deg < 1.0, "{}", fitted.miss_deg);
    }

    #[test]
    fn uncalibrated_both_eyes_rest_on_the_middle() {
        let rest = rig::read([0.0, 0.0], 0.0, 0.0, [0.0, 0.0], [0.0, 0.0]);
        let fit = Fit::uncalibrated(rest);
        for (eye, looked) in rest.into_iter().enumerate() {
            let point = fit.eye_point(eye, &Look::plain(looked), &[0.0; 6]);
            assert!(point[0].abs() < 1e-5 && point[1].abs() < 1e-5, "eye {eye}: {point:?}");
        }
        let left = rig::read([-0.8, 0.0], 0.0, 0.0, [0.0, 0.0], [0.0, 0.0]);
        let point = fit.eye_point(0, &Look::plain(left[0]), &[0.0; 6]);
        assert!(point[0] < -0.4 && point[0] > -1.4, "roughly where it should be before any fit: {point:?}");
    }

    #[test]
    fn the_check_reads_in_degrees_and_as_a_share_of_the_screen() {
        let check = Check {
            misses_deg: vec![2.0; 10],
            misses: vec![0.09; 10],
            typical_deg: 1.84,
            typical: 0.09,
            misses_across: vec![0.06; 10],
            typical_across: 0.06,
            worst: (3, 2.6),
            screen_deg: [48.0, 28.0],
        };
        assert_eq!(
            describe(&check),
            "On this camera your gaze lands within about 1.8\u{b0} of where you look \u{2014} 5 % of the screen\u{2019}s \
             width."
        );
    }

    /// Tracker samples from `from` for `duration`, every 33 ms, each with
    /// both eyes reading `across` unless `seen` says otherwise.
    fn eye_samples(from: Instant, duration: Duration, across: f32, seen: bool) -> Vec<Sample> {
        use super::super::calibrate::Reading;
        let eye = EyeReading {
            across,
            open: 0.33,
            upper: 0.16,
            iris: 0.4,
            iris_px: 15.0,
            score: 0.95,
            openness: 1.0,
            conf: if seen { 0.9 } else { 0.1 },
            width_px: 75.0,
            ..EyeReading::default()
        };
        let frames = u32::try_from(duration.as_millis() / 33).unwrap_or(0);
        (0..frames)
            .map(|frame| Sample {
                at: from + Duration::from_millis(33) * frame,
                face: Some(Reading { pose: [0.0; 6], upper_conf: 0.9, lower_conf: 0.9 }),
                gaze: Some(GazeFrame { eyes: [Some(eye), Some(eye)], ..GazeFrame::default() }),
            })
            .collect()
    }

    #[test]
    fn a_dot_is_recorded_after_its_settle_from_the_held_second_only() {
        let start = Instant::now();
        let mut dots = Dots::default();
        dots.start(1, start);
        assert_eq!(dots.view(start).running, Some((1, DotStage::Settling)));
        assert_eq!(dots.wanted_since(), Some(start + DOT_SETTLE));
        assert_eq!(dots.running().map(|running| (running.index, running.serial)), Some((1, 1)));
        // The settle reads elsewhere; the held second reads 0.1.
        let mut samples = eye_samples(start, DOT_SETTLE, -0.3, true);
        samples.extend(eye_samples(start + DOT_SETTLE, DOT_HOLD, 0.1, true));
        let during = start + DOT_SETTLE + Duration::from_millis(500);
        assert_eq!(dots.view(during).running, Some((1, DotStage::Holding)));
        assert!(!dots.advance(during, &samples), "not before the hold and its grace are over");
        let after = start + DOT_SETTLE + DOT_HOLD + DOT_GRACE;
        assert!(dots.advance(after, &samples));
        let targets = dots.targets();
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].version, GAZE_FIT_VERSION);
        assert!(targets[0].at.iter().zip(DOTS[1].at).all(|(a, b)| (a - b).abs() < f32::EPSILON));
        assert!(targets[0].rows.iter().all(|row| (row[0] - 0.1).abs() < 1e-6 && row.len() == ROW_LEN));
        let view = dots.view(after);
        assert!(view.taken[1] && !view.taken[0]);
        assert_eq!(view.finished.map(|finished| finished.ending), Some(DotEnding::Recorded));
    }

    #[test]
    fn a_dot_with_the_eyes_unseen_is_missed_and_says_so() {
        let start = Instant::now();
        let mut dots = Dots::default();
        dots.start(0, start);
        let samples = eye_samples(start, DOT_SETTLE + DOT_HOLD, 0.0, false);
        assert!(!dots.advance(start + DOT_SETTLE + DOT_HOLD + DOT_GRACE, &samples));
        let view = dots.view(start);
        assert_eq!(view.finished.map(|finished| finished.ending), Some(DotEnding::Missed));
        assert!(view.message.is_some_and(|message| message.starts_with("Your eyes were read in 0 of")));
        assert!(dots.targets().is_empty());
    }

    #[test]
    fn redoing_a_dot_replaces_it_and_forgetting_clears_all() {
        let start = Instant::now();
        let mut dots = Dots::default();
        for (index, across) in [(0, 0.0), (0, 0.05)] {
            dots.start(index, start);
            let samples = eye_samples(start, DOT_SETTLE + DOT_HOLD, across, true);
            dots.advance(start + DOT_SETTLE + DOT_HOLD + DOT_GRACE, &samples);
        }
        let targets = dots.targets();
        assert_eq!(targets.len(), 1, "the same dot, redone");
        assert!((targets[0].rows[0][0] - 0.05).abs() < 1e-6);
        dots.start(3, start);
        dots.forget();
        assert!(dots.targets().is_empty() && dots.view(start).running.is_none());
        dots.start(DOTS.len(), start);
        assert!(dots.view(start).running.is_none(), "no such dot");
    }

    #[test]
    fn the_dots_span_the_screen_and_learn_the_head() {
        assert_eq!(DOTS.len(), 10);
        assert!(DOTS.iter().all(|dot| dot.at[0].abs() <= DOT_EDGE && dot.at[1].abs() <= DOT_TOP));
        assert!(
            (DOT_EDGE - 0.6).abs() < f32::EPSILON && (DOT_TOP - 0.6).abs() < f32::EPSILON,
            "inside the turn at which the iris hides under the canthus"
        );
        assert_eq!(DOTS.iter().filter(|dot| dot.head != HeadHold::Still).count(), 3);
        // Every corner, with the head still.
        for corner in [[-1.0, 1.0], [1.0, 1.0], [1.0, -1.0], [-1.0, -1.0]] {
            let wanted = [corner[0] * DOT_EDGE, corner[1] * DOT_TOP];
            let here = |dot: &Dot| dot.at.iter().zip(wanted).all(|(a, b)| (a - b).abs() < f32::EPSILON);
            assert!(DOTS.iter().any(|dot| here(dot) && dot.head == HeadHold::Still), "{wanted:?}");
        }
    }

    #[test]
    fn the_rezero_pulls_the_centre_on_straights_only_and_slowly() {
        let mut rezero = Rezero::default();
        let off_left = Some([-0.2, -0.3]);
        let mut now = 0;
        for _ in 0..300 {
            now += 33;
            rezero.step(now, false, off_left);
        }
        assert!(rezero.shift().abs() < f32::EPSILON, "nothing in corners");
        for _ in 0..20 {
            now += 33;
            rezero.step(now, true, off_left);
        }
        assert!(rezero.shift().abs() < f32::EPSILON, "not in the straight's first second");
        // Twenty seconds more of a straight, the eyes held 0.2 left of the
        // middle as the shift grows: about 63 % of the gap closes.
        for _ in 0..600 {
            now += 33;
            let shifted = Some([-0.2 + rezero.shift(), -0.3]);
            rezero.step(now, true, shifted);
        }
        assert!(rezero.shift() > 0.1 && rezero.shift() < 0.15, "{}", rezero.shift());
        for _ in 0..30_000 {
            now += 33;
            rezero.step(now, true, Some([-2.0, 0.0]));
        }
        assert!((rezero.shift() - REZERO_LIMIT).abs() < 1e-5, "held to its limit");
    }

    /// The dots as followed by a driver whose irises barely show a look up
    /// or down — their reading down a fifth of the truth, with `noise` — but
    /// whose upper lid rides on the look, and whose irises show their turn
    /// as an ellipse with `tilt_noise`.
    fn followed_with_cues(noise: f32, tilt_noise: f32) -> Vec<GazeTarget> {
        let wobble = |n: usize, scale: f32| {
            let phase = f32::from(u16::try_from(n % 9973).unwrap_or(0));
            scale * ((phase * 1.37).sin() + (phase * 0.73).cos()) / 1.4
        };
        DOTS.iter()
            .enumerate()
            .map(|(dot_index, dot)| {
                let yaw = match dot.head {
                    HeadHold::Still => 0.0,
                    HeadHold::Toward => -10.0 * f64::from(dot.at[0].signum()),
                    HeadHold::Aside => 10.0,
                };
                let truth = rig::read_with_tilt(dot.at.map(f64::from), yaw, 0.0, [0.0, 0.0], [0.0, 0.0]);
                let centre = rig::read([0.0, 0.0], 0.0, 0.0, [0.0, 0.0], [0.0, 0.0]);
                let rows = (0..15)
                    .map(|frame| {
                        let seed = dot_index * 1000 + frame * 7;
                        let eye = |eye: usize| {
                            let (looked, tilt, up) = truth[eye];
                            let weak_down = centre[eye][1] + (looked[1] - centre[eye][1]) / 5.0;
                            RowEye {
                                look: Look {
                                    looked: [
                                        looked[0] + wobble(seed + 11 * eye, noise),
                                        weak_down + wobble(seed + 13 * eye + 3, noise),
                                    ],
                                    ellipse: [
                                        tilt[0] + wobble(seed + 17 * eye + 5, tilt_noise),
                                        tilt[1] + wobble(seed + 19 * eye + 7, tilt_noise),
                                    ],
                                    // The upper lid rides 0.4 eye widths per
                                    // radian of a look up.
                                    lids: [0.16 + super::narrow(0.4 * up) + wobble(seed + 23 * eye, noise), 0.3],
                                },
                                conf: 0.9,
                            }
                        };
                        Row { eyes: [Some(eye(0)), Some(eye(1))], head: [super::narrow(yaw), 0.0, 0.0, 0.0, 0.0] }
                            .to_values()
                    })
                    .collect();
                GazeTarget { version: GAZE_FIT_VERSION, at: dot.at, rows }
            })
            .collect()
    }

    #[test]
    fn the_lids_carry_a_look_up_or_down_the_iris_barely_shows() {
        let targets = followed_with_cues(0.004, 0.0);
        let (_, without) = fit_checked(&targets, Features::NONE).expect("fits");
        let (fitted, with) = fit_checked(&targets, Features { lids: true, ellipse: false }).expect("fits");
        assert!(with.typical_deg < without.typical_deg * 0.8, "{} against {}", with.typical_deg, without.typical_deg);
        // A higher upper lid is a look up, so less of a reading down.
        assert!(fitted.lids[0] < -0.1, "the upper lid is used: {:?}", fitted.lids);
        assert!(fitted.ellipse.abs() < 1e-4, "a cue left out stays at naught: {}", fitted.ellipse);
    }

    #[test]
    fn a_cue_that_carries_nothing_is_fitted_to_nearly_nothing() {
        // Plain readings: the lids constant, no ellipse. Asking for both cues
        // changes the check by a hair.
        let targets = followed(15, 0.004, 0.3, 0.0);
        let (_, plain) = fit_checked(&targets, Features::NONE).expect("fits");
        let (fitted, cued) = fit_checked(&targets, LIVE_FEATURES).expect("fits");
        assert!(
            (cued.typical_deg - plain.typical_deg).abs() < 0.05,
            "{} against {}",
            cued.typical_deg,
            plain.typical_deg
        );
        assert!(fitted.lids.iter().all(|weight| weight.abs() < 1e-3) && fitted.ellipse.abs() < 1e-3, "{fitted:?}");
    }

    #[test]
    fn the_ellipse_is_used_when_it_is_clean_and_left_when_it_is_noise() {
        let clean = followed_with_cues(0.012, 0.0);
        let (_, without) = fit_checked(&clean, Features { lids: true, ellipse: false }).expect("fits");
        let (fitted, with) = fit_checked(&clean, LIVE_FEATURES).expect("fits");
        assert!(fitted.ellipse > 0.05, "a clean ellipse earns a share: {}", fitted.ellipse);
        assert!(with.typical_deg <= without.typical_deg + 0.02, "{} against {}", with.typical_deg, without.typical_deg);
        let noisy = followed_with_cues(0.012, 0.3);
        let (fitted, _) = fit_checked(&noisy, LIVE_FEATURES).expect("fits");
        assert!(fitted.ellipse < 0.1, "a noisy one does not: {}", fitted.ellipse);
    }
}
