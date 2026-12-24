// Rust guideline compliant 2026-02-16

//! Where the eyes look: each eye as a network found it, both fused into one
//! point on the screen, and that point's fixations.
//!
//! A webcam 60–90 cm away resolves an eye in a few dozen pixels, so the best
//! it can say is a degree or two — against well under one for the head's own
//! pose. That is enough for the two things the head cannot tell: whether the
//! eyes are on the screen at all, and roughly where on it they rest. Never a
//! replacement for the head: big looks are head looks. See the plan's
//! "Eyes: gaze as well as head" and "Eyes, second pass".
//!
//! # From a frame to a point on the screen
//!
//! 1. **Shapes** ([`EyeShape`]): a `MediaPipe` network finds each eye's iris
//!    (its centre and four edges), its lids and its own two corners, in
//!    camera pixels — `head::iris` on a crop of each eye cut from the
//!    full-resolution frame (the default), or `head::mesh`, the face mesh's
//!    points (`IrisSource`). The network is used for the iris and the lids
//!    only: the iris centre is the least-squares circle through its five
//!    points ([`EyeShape::iris_fit`]), which also gives its radius and, where
//!    the four edges make a sane one, its ellipse.
//! 2. **Readings** ([`EyeShape::reading`], [`EyeReading`]): the iris centre
//!    against the midpoint of the eye's canthi as `head::canthi` holds them
//!    still, over their distance — in eye widths, along the image's axes:
//!    across (the image's right, the driver's left) and down. The third pass
//!    (2026-10-11) moved here from the network's own contour corners, which
//!    jitter frame to frame and slide toward the iris at the edges of a look,
//!    cancelling it: on Flynn's dots an edge-to-edge look read a third of
//!    what the geometry says. Image axes, not the eye line's: the eyeball
//!    model (`head::gaze_fit`) turns a reading into a direction in the
//!    camera's frame, and in that frame a tilted head tilts the eye, not the
//!    look — read along the eye line, a head held at 5° of roll would turn
//!    every look by 5°. With each reading come the lids (the upper lid's
//!    height above the eye line and their gap, which follow a look up or
//!    down), the iris's size in eye widths and pixels, its ellipse (how far
//!    it is turned from the camera, up to a sign), and a plausibility score
//!    from its shape (the networks give no score of their own).
//! 3. **Confidence and blinks** ([`Gaze::observe`]): each eye's openness is
//!    its lids' gap against its own usual gap — a slow average over open
//!    frames, so 1 is as open as usual whoever the driver is. Its confidence
//!    is score × openness (full from [`OPEN_FULLY`]) × how central the iris
//!    sits (which costs at most [`OFF_CENTRE_COST`]: an iris far over is a
//!    look far over, the very look the eyes are there to catch, so it weighs
//!    less but is never thrown out for it). An eye under [`EYE_CONFIDENT`]
//!    drops out; openness under [`BLINK_OPENNESS`] in either eye is a blink,
//!    and a blink is no sample at all.
//! 4. **The screen** ([`Map`]): each eye in, through the eyeball model, to a
//!    point; the point is the confidence-weighted mean of the eyes that are
//!    in. Uncalibrated, the model's priors with each eye's rest (taken with
//!    the head's centre) as the straight-ahead look; calibrated, the
//!    driver's own fit.
//! 5. **Fixations** ([`Fixations`]): eyes jump (saccades) and then rest for
//!    150 ms or more. A constant-velocity Kalman filter runs on the point; a
//!    sample whose innovation passes three standard deviations starts a
//!    saccade, through which the fixation in force holds; the first 150 ms of
//!    steady samples after it become the new fixation. What leans the view
//!    and where the marker's dot sits follow fixations, never the jumps. The
//!    filter learns the measurement noise from the fixations themselves, so
//!    "three standard deviations" means this camera's.
//! 6. **On the screen or not**: the fused point inside the screen widened by
//!    a margin — wide while uncalibrated. No eye in, a blink, or the head
//!    turned past 20° (where the eye crops foreshorten and the head rules
//!    anyway) is *unknown*, which changes nothing downstream.
//!
//! Everything here is pure and tested on scripted readings; the tracker
//! thread owns one [`Gaze`].

use std::collections::VecDeque;

use super::canthi::Corners;
use super::gaze_fit::{self, Fit, Look};

/// A point on the screen, −1 to 1 each way: x to the right, y up.
pub type ScreenPoint = [f32; 2];

/// Corners closer than this, in camera pixels, are not an eye.
const MIN_EYE_PX: f32 = 2.0;

/// An eye's lids, apex to apex, over its width, when open as usual — the
/// openness reference before an eye has shown its own. `MediaPipe`'s contour
/// on an adult eye: a palpebral fissure of about 10 mm in one of 28–30.
const NOMINAL_OPEN: f32 = 0.33;

/// An eye under this confidence is out (the plan's 0.5).
pub const EYE_CONFIDENT: f32 = 0.5;

/// Openness under this, in either eye, is a blink: no sample (the plan's
/// 0.3).
pub const BLINK_OPENNESS: f32 = 0.3;

/// Openness counts fully from here. The upper lid follows a look down, and a
/// look at the bottom of the screen — or at a phone — must not cost an eye
/// its confidence; a squint below this does, down to the blink.
const OPEN_FULLY: f32 = 0.6;

/// Frames this open or more feed the eye's usual opening; a half-closed eye
/// or a blink does not drag it down.
const OPEN_REFERENCE_FLOOR: f32 = 0.6;

/// The usual opening follows open frames with this time constant, in
/// seconds: slower than any blink or squint, quick enough to learn a new
/// driver within a minute.
const OPEN_REFERENCE_SECS: f32 = 10.0;

/// An iris centre this far from the corners' midpoint, in eye widths, is as
/// far across as an iris goes: the eye's half-width less the iris's radius.
const ACROSS_REACH: f32 = 0.3;

/// The most an iris far from the middle of its eye costs in confidence: a
/// quarter, at its reach or beyond. The network is surest of a central iris
/// (an iris at a corner is foreshortened and half under the lids), so such
/// an eye weighs less beside the other — but alone it still counts.
const OFF_CENTRE_COST: f32 = 0.25;

/// …and this far down or up.
const DOWN_REACH: f32 = 0.2;

/// The iris's diameter over the eye's width is about 0.4 in adults (11.7 mm
/// in 28–30); inside this range a shape is plausible…
const IRIS_PLAUSIBLE: (f32, f32) = (0.28, 0.6);

/// …and outside it plausibility falls to nothing by this far beyond either
/// end.
const IRIS_PLAUSIBLE_FADE: f32 = 0.12;

/// An iris whose edges sit less than this from its centre, in pixels, is a
/// point, not an iris.
const MIN_IRIS_PX: f32 = 0.5;

/// An ellipse flatter than this, minor over major, is not an iris seen at
/// an angle — at 66° it would be half under the lids — but four points the
/// network misplaced.
const MIN_ELLIPSE_RATIO: f32 = 0.4;

/// The ellipse fit's pull on its cross term toward naught, against the
/// squared radius: four points at the iris's right, top, left and bottom
/// say little about a tilt between them, and this keeps that little from
/// being noise.
const ELLIPSE_CROSS_RIDGE: f32 = 0.1;

/// Two eyes whose points differ by more than this, in half-screens (about
/// 13° across a 27-inch screen at 70 cm), are one eye misread, not one look.
const DISAGREE: f32 = 0.6;

/// Uncalibrated, the eyes count as on the screen out to this far past its
/// edges, in half-screens: about 34° either side at 70 cm. Wide, because the
/// default map is a guess; a phone in the lap or a friend beside the rig is
/// still far outside it.
pub const UNCALIBRATED_MARGIN: f32 = 0.6;

/// Calibrated, the margin is this: the fit is the driver's own.
pub const CALIBRATED_MARGIN: f32 = 0.25;

/// Past this head turn, in degrees, the eyes are not judged: the crops
/// foreshorten and the head is what is looking. The lean hands over to the
/// head over the same range.
pub const HEAD_RULES_YAW_DEG: f32 = 20.0;

/// The same for looking up or down, in degrees.
const HEAD_RULES_PITCH_DEG: f32 = 20.0;

/// A fixation is this long at least, in milliseconds: the shortest rest
/// between two jumps of the eye.
const FIXATION_MS: u64 = 150;

/// An innovation this many standard deviations out is a saccade (the plan's
/// three).
const SACCADE_SIGMAS: f32 = 3.0;

/// A gap in the samples longer than this, in milliseconds, ends the run
/// being filtered: the next sample starts a new one (the fixation in force
/// still holds).
const FIXATION_GAP_MS: u64 = 250;

/// The measurement noise the filter starts with, as a standard deviation in
/// half-screens: about a degree, which is what the plan's target allows.
const NOISE_START: f32 = 0.04;

/// The learnt noise is held between these, in half-screens: under the floor
/// every flicker of the lids would read as a saccade; over the ceiling no
/// look across a third of the screen would.
const NOISE_RANGE: (f32, f32) = (0.01, 0.15);

/// The noise is learnt with this time constant, in seconds.
const NOISE_LEARN_SECS: f32 = 2.0;

/// How fast a fixation may wander, as the constant-velocity model's
/// acceleration noise in half-screens per second squared: enough to follow
/// a slow drift of the eyes (an apex sliding toward the car) in a few
/// frames, little enough that the filter averages the noise over four or
/// five.
const ACCELERATION_NOISE: f32 = 1.5;

/// A new run's velocity is unknown to about this, in half-screens a second.
const VELOCITY_START: f32 = 2.0;

/// How far the live reading moves the iris centre from the network's
/// fitted circle toward the crop's own dark blob (`head::iris::dark_centre`),
/// 0–1: naught, the network's centre alone, until a recording of the
/// driver's dots shows the blob reading them better (`head::eye_record`
/// scores it fused and alone).
pub const DARK_SHARE: f32 = 0.0;

/// How much of the eyes' recent readings is kept for taking their rest: the
/// head's automatic centre is one steady second.
const REST_WINDOW_MS: u64 = 1000;

/// The fewest readings a rest is taken from.
const REST_MIN_READINGS: usize = 5;

/// With the eyes switched on after the head's centre was taken, their rest
/// is taken unasked once both have been read this long, in milliseconds,
/// with the head within [`REST_HEAD_DEG`] of its centre: a driver facing
/// the screen squarely for two seconds is, near enough, looking at it — and
/// the settings window the switch is in sits in its middle.
const REST_SETTLE_MS: u64 = 2000;

/// How close to its centre the head must be, each way, for that, in degrees.
const REST_HEAD_DEG: f32 = 4.0;

/// One eye as a network found it, in camera pixels.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct EyeShape {
    /// The network's own corner toward the temple — compared against, never
    /// read against (see the module docs).
    pub outer: [f32; 2],
    /// …and toward the nose.
    pub inner: [f32; 2],
    /// The upper lid about its apex.
    pub upper: [f32; 2],
    /// The lower lid about its apex.
    pub lower: [f32; 2],
    /// The iris as the network gave it: its centre, then four edge points
    /// (right, top, left and bottom of it in the network's input).
    pub iris: [[f32; 2]; 5],
}

/// The iris, fitted to the network's five points.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct IrisFit {
    /// The centre: the network's own centre and the circle through the four
    /// edges, weighed together by least squares.
    pub centre: [f32; 2],
    /// The circle's radius, in pixels.
    pub radius: f32,
    /// How round the four edges sit about the centre, 0–1: one less the
    /// spread of their distances over their mean.
    pub round: f32,
    /// The four edges as an ellipse about the centre, where they make a sane
    /// one.
    pub ellipse: Option<Ellipse>,
}

/// An iris seen at an angle: a circle foreshortened along one axis.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ellipse {
    /// Minor over major axis: the cosine of the iris's tilt from the camera.
    pub ratio: f32,
    /// The minor axis's direction in the image's axes, a unit vector with x
    /// at least naught: the way the iris is tilted, up to its sign.
    pub minor: [f32; 2],
}

impl EyeShape {
    /// The iris fitted to its five points; `None` for points not finite or
    /// edges all but on the centre.
    ///
    /// Algebraic least squares: each edge says `x² + y² = 2cx·x + 2cy·y + k`
    /// (scaled by the radius, so it counts in pixels like the rest), and the
    /// network's own centre says `c` directly, as a sixth and seventh row.
    #[must_use]
    pub fn iris_fit(&self) -> Option<IrisFit> {
        let origin = self.iris[0];
        let edges: Vec<[f32; 2]> =
            self.iris[1..].iter().map(|point| [point[0] - origin[0], point[1] - origin[1]]).collect();
        if !edges.iter().flatten().chain(&origin).all(|value| value.is_finite()) {
            return None;
        }
        let guess = edges.iter().map(|edge| edge[0].hypot(edge[1])).sum::<f32>() / 4.0;
        if guess < MIN_IRIS_PX {
            return None;
        }
        let mut normal = [[0.0_f32; 3]; 3];
        let mut rhs = [0.0_f32; 3];
        let mut add = |row: [f32; 3], value: f32| {
            for (line, (target, along)) in normal.iter_mut().zip(rhs.iter_mut().zip(row)) {
                for (cell, other) in line.iter_mut().zip(row) {
                    *cell += along * other;
                }
                *target += along * value;
            }
        };
        let scale = 1.0 / (2.0 * guess);
        for [x, y] in &edges {
            add([2.0 * x * scale, 2.0 * y * scale, scale], (x * x + y * y) * scale);
        }
        add([1.0, 0.0, 0.0], 0.0);
        add([0.0, 1.0, 0.0], 0.0);
        let [cx, cy, k] = solve3(normal, rhs)?;
        let radius = (k + cx * cx + cy * cy).max(0.0).sqrt();
        if !radius.is_finite() || radius < MIN_IRIS_PX {
            return None;
        }
        let distances: Vec<f32> = edges.iter().map(|edge| (edge[0] - cx).hypot(edge[1] - cy)).collect();
        let mean = distances.iter().sum::<f32>() / 4.0;
        let (low, high) =
            distances.iter().fold((f32::MAX, f32::MIN), |(low, high), value| (low.min(*value), high.max(*value)));
        let round = if mean > 0.0 { (1.0 - (high - low) / mean).clamp(0.0, 1.0) } else { 0.0 };
        let relative: Vec<[f32; 2]> = edges.iter().map(|edge| [edge[0] - cx, edge[1] - cy]).collect();
        Some(IrisFit {
            centre: [origin[0] + cx, origin[1] + cy],
            radius,
            round,
            ellipse: fit_ellipse(&relative, radius),
        })
    }

    /// What the shape reads against `corners` (an eye's two canthi, in either
    /// order): the iris against their midpoint, the lids, the iris's size and
    /// ellipse, and how plausible it all is; `None` for corners under two
    /// pixels apart, an iris that cannot be fitted, or anything not finite.
    ///
    /// Openness and confidence are first guesses against an average eye;
    /// [`Gaze::observe`] measures them against this eye's own.
    #[must_use]
    pub fn reading(&self, corners: Corners) -> Option<EyeReading> {
        let fit = self.iris_fit()?;
        self.read(corners, fit.centre, &fit)
    }

    /// [`Self::reading`] with the iris centre moved `share` (0–1) of the way
    /// from the fitted circle's centre toward `dark`, the crop's own dark
    /// blob (`head::iris::dark_centre`); the fitted centre alone where there
    /// is no blob.
    #[must_use]
    pub fn reading_toward(&self, corners: Corners, dark: Option<[f32; 2]>, share: f32) -> Option<EyeReading> {
        let fit = self.iris_fit()?;
        let centre = dark.map_or(fit.centre, |dark| {
            [fit.centre[0] + (dark[0] - fit.centre[0]) * share, fit.centre[1] + (dark[1] - fit.centre[1]) * share]
        });
        self.read(corners, centre, &fit)
    }

    /// The second pass's reading, kept to compare against: the network's own
    /// iris centre against its own contour corners.
    #[must_use]
    pub fn contour_reading(&self) -> Option<EyeReading> {
        let fit = self.iris_fit()?;
        self.read([self.outer, self.inner], self.iris[0], &fit)
    }

    /// The reading of an iris centred at `centre` against `corners`.
    fn read(&self, corners: Corners, centre: [f32; 2], fit: &IrisFit) -> Option<EyeReading> {
        let [first, second] = corners;
        let line = [second[0] - first[0], second[1] - first[1]];
        let width = line[0].hypot(line[1]);
        if !width.is_finite() || width < MIN_EYE_PX {
            return None;
        }
        // Along the eye from the image's left corner to its right, so the
        // normal below points down the image for either eye.
        let along =
            if line[0] >= 0.0 { [line[0] / width, line[1] / width] } else { [-line[0] / width, -line[1] / width] };
        let normal = [-along[1], along[0]];
        let middle = [f32::midpoint(first[0], second[0]), f32::midpoint(first[1], second[1])];
        let below = |point: [f32; 2]| ((point[0] - middle[0]) * normal[0] + (point[1] - middle[1]) * normal[1]) / width;
        let iris = 2.0 * fit.radius / width;
        let ellipse = fit.ellipse.map_or([0.0, 0.0], |ellipse| {
            let tilt = (1.0 - ellipse.ratio * ellipse.ratio).max(0.0).sqrt();
            [tilt * ellipse.minor[0], tilt * ellipse.minor[1]]
        });
        let mut reading = EyeReading {
            across: (centre[0] - middle[0]) / width,
            down: (centre[1] - middle[1]) / width,
            open: below(self.lower) - below(self.upper),
            upper: -below(self.upper),
            iris,
            iris_px: fit.radius,
            ellipse,
            score: fit.round * iris_plausibility(iris),
            openness: 0.0,
            conf: 0.0,
            width_px: width,
        };
        reading.judge(NOMINAL_OPEN);
        [reading.across, reading.down, reading.open, reading.upper, reading.iris, reading.score]
            .iter()
            .all(|value| value.is_finite())
            .then_some(reading)
    }
}

/// The four iris edges `edges` (relative to the fitted centre) as an ellipse
/// `[x y]·M·[x y]ᵀ = 1`, by least squares with the cross term held lightly
/// to naught; `None` unless it comes out a sane ellipse — positive definite,
/// no flatter than [`MIN_ELLIPSE_RATIO`], its axes within half and twice the
/// circle's `radius`.
fn fit_ellipse(edges: &[[f32; 2]], radius: f32) -> Option<Ellipse> {
    let mut normal = [[0.0_f32; 3]; 3];
    let mut rhs = [0.0_f32; 3];
    // Scaled by the squared radius so the unknowns are of order one.
    let squared = radius * radius;
    for [x, y] in edges {
        let row = [x * x / squared, 2.0 * x * y / squared, y * y / squared];
        for (line, (target, along)) in normal.iter_mut().zip(rhs.iter_mut().zip(row)) {
            for (cell, other) in line.iter_mut().zip(row) {
                *cell += along * other;
            }
            *target += along;
        }
    }
    normal[1][1] += ELLIPSE_CROSS_RIDGE * ELLIPSE_CROSS_RIDGE;
    let [a, b, c] = solve3(normal, rhs)?;
    if a <= 0.0 || c <= 0.0 || a * c - b * b <= 0.0 {
        return None;
    }
    let mean = f32::midpoint(a, c);
    let spread = (((a - c) / 2.0).powi(2) + b * b).sqrt();
    let (small, large) = (mean - spread, mean + spread);
    if small <= 0.0 {
        return None;
    }
    // Eigenvalues of the scaled form: the semi-axes are `radius / √λ`.
    let ratio = (small / large).sqrt();
    let (major, minor_axis) = (1.0 / small.sqrt(), 1.0 / large.sqrt());
    if !ratio.is_finite() || ratio < MIN_ELLIPSE_RATIO || major > 2.0 || minor_axis < 0.5 {
        return None;
    }
    // The minor axis is the eigenvector of the larger eigenvalue.
    let vector = if (large - a).abs() >= (large - c).abs() { [b, large - a] } else { [large - c, b] };
    let length = vector[0].hypot(vector[1]);
    let minor = if length > 1e-9 {
        let unit = [vector[0] / length, vector[1] / length];
        if unit[0] < 0.0 || (unit[0] == 0.0 && unit[1] < 0.0) { [-unit[0], -unit[1]] } else { unit }
    } else {
        [1.0, 0.0]
    };
    Some(Ellipse { ratio, minor })
}

/// Solves the 3×3 system `matrix · x = rhs` by Cramer's rule; `None` if it is
/// singular.
fn solve3(matrix: [[f32; 3]; 3], rhs: [f32; 3]) -> Option<[f32; 3]> {
    let determinant = |m: [[f32; 3]; 3]| {
        m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1]) - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
            + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
    };
    let whole = determinant(matrix);
    let size: f32 = matrix.iter().flatten().map(|value| value.abs()).fold(0.0, f32::max);
    if !whole.is_finite() || whole.abs() <= 1e-9 * size * size * size {
        return None;
    }
    let mut solution = [0.0_f32; 3];
    for (column, slot) in solution.iter_mut().enumerate() {
        let mut replaced = matrix;
        for (line, value) in replaced.iter_mut().zip(rhs) {
            line[column] = value;
        }
        *slot = determinant(replaced) / whole;
    }
    solution.iter().all(|value| value.is_finite()).then_some(solution)
}

/// One eye's parts on a frame, in camera pixels, and its iris read in the
/// frames it is not read in live — what `--head-dump` measures each part's
/// jitter from, to say where the noise comes from.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct EyeTrace {
    /// The fitted iris centre: what is read.
    pub iris: [f32; 2],
    /// The network's own iris centre.
    pub network: [f32; 2],
    /// The held canthi's midpoint: what it is read against.
    pub held: [f32; 2],
    /// This frame's landmark canthi's midpoint.
    pub raw: [f32; 2],
    /// The eye network's own corners' midpoint.
    pub contour: [f32; 2],
    /// The fitted iris (across, down) against this frame's landmark canthi.
    pub raw_reading: [f32; 2],
    /// The network's own centre (across, down) against the held canthi.
    pub network_reading: [f32; 2],
    /// The network's centre against its own corners, in the same crop.
    pub contour_reading: [f32; 2],
    /// The second pass whole — the crop cut from this frame's landmarks,
    /// the network's centre against its own corners — when the tracker was
    /// asked to compare (`--head-dump`).
    pub second_pass: Option<[f32; 2]>,
    /// The fitted iris (across, down) against the canthi held with a One
    /// Euro filter on them as well (`head::canthi`), when the tracker was
    /// asked to compare.
    pub filtered: Option<[f32; 2]>,
}

impl EyeTrace {
    /// The trace of `shape` read against the `held` canthi, beside this
    /// frame's `raw` ones; `None` where the iris or either frame does not
    /// read.
    #[must_use]
    pub fn of(shape: &EyeShape, held: Corners, raw: Corners) -> Option<Self> {
        let fit = shape.iris_fit()?;
        let middle = |[a, b]: Corners| [f32::midpoint(a[0], b[0]), f32::midpoint(a[1], b[1])];
        let raw_reading = shape.reading(raw)?;
        let network_reading = shape.read(held, shape.iris[0], &fit)?;
        let contour_reading = shape.contour_reading()?;
        Some(Self {
            iris: fit.centre,
            network: shape.iris[0],
            held: middle(held),
            raw: middle(raw),
            contour: middle([shape.outer, shape.inner]),
            raw_reading: [raw_reading.across, raw_reading.down],
            network_reading: [network_reading.across, network_reading.down],
            contour_reading: [contour_reading.across, contour_reading.down],
            second_pass: None,
            filtered: None,
        })
    }
}

/// How plausible an iris of `diameter` eye widths is, 0–1.
fn iris_plausibility(diameter: f32) -> f32 {
    let (low, high) = IRIS_PLAUSIBLE;
    let outside = (low - diameter).max(diameter - high).max(0.0);
    (1.0 - outside / IRIS_PLAUSIBLE_FADE).clamp(0.0, 1.0)
}

/// One eye as the camera saw it on one frame.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct EyeReading {
    /// The iris centre's offset from the midpoint of the eye's corners along
    /// the image's x, in eye widths: positive toward the image's right, which
    /// is the driver's left (the camera is not a mirror).
    pub across: f32,
    /// Its offset along the image's y, in eye widths: positive down.
    pub down: f32,
    /// The lids' gap about their apexes, across the eye line, in eye widths.
    pub open: f32,
    /// The upper lid's height above the eye line, in eye widths: it rises
    /// and falls with a look up or down.
    pub upper: f32,
    /// The iris's diameter, in eye widths.
    pub iris: f32,
    /// The iris's radius, in camera pixels: how finely it is resolved, and —
    /// against its usual — how far it is foreshortened.
    pub iris_px: f32,
    /// How far the iris is turned from the camera and along which axis, from
    /// its ellipse: the sine of the turn times the minor axis (x at least
    /// naught; a turn either way looks the same). Naught for a round iris or
    /// an ellipse that did not fit.
    pub ellipse: [f32; 2],
    /// How plausible the iris's shape is, 0–1: round, and of an iris's size.
    pub score: f32,
    /// The lids' gap against this eye's usual gap: 1 as open as usual.
    pub openness: f32,
    /// Score × openness × centrality, 0–1.
    pub conf: f32,
    /// The eye, corner to corner, in camera pixels: what the iris is
    /// resolved against.
    pub width_px: f32,
}

impl EyeReading {
    /// Whether the eye is closed or closing: a blink, which is no sample.
    #[must_use]
    pub fn blink(&self) -> bool {
        self.openness < BLINK_OPENNESS
    }

    /// Whether the eye is in: confident and open.
    #[must_use]
    pub fn seen(&self) -> bool {
        self.conf >= EYE_CONFIDENT && !self.blink()
    }

    /// Sets openness against a usual gap of `usual` eye widths, and the
    /// confidence that follows from it.
    fn judge(&mut self, usual: f32) {
        self.openness = if usual > 0.0 { self.open / usual } else { 0.0 };
        let open = (self.openness / OPEN_FULLY).clamp(0.0, 1.0);
        let off_centre = (self.across / ACROSS_REACH).powi(2) + (self.down / DOWN_REACH).powi(2);
        let central = 1.0 - OFF_CENTRE_COST * off_centre.clamp(0.0, 1.0);
        self.conf = self.score * open * central;
    }
}

/// What maps the eyes and the head to a point on the screen.
#[derive(Debug, Clone, Copy, PartialEq)]
#[expect(
    clippy::large_enum_variant,
    reason = "one on the tracker thread's stack a frame; boxing the fit would allocate every frame for nothing"
)]
pub enum Map {
    /// The eyeball model's priors, with each eye's rest as its straight-ahead
    /// look.
    Default,
    /// The driver's own fit, from the setup assistant's dots.
    Fitted(Fit),
}

impl Map {
    /// How far past the screen's edges the eyes still count as on it.
    #[must_use]
    pub fn margin(&self) -> f32 {
        match self {
            Self::Default => UNCALIBRATED_MARGIN,
            Self::Fitted(_) => CALIBRATED_MARGIN,
        }
    }

    /// Where eye `eye` (0 the driver's right) looks, from its reading, the
    /// eyes' rest and the centred head pose; `None` for the default map with
    /// no rest yet.
    fn eye_point(
        &self,
        eye: usize,
        reading: &EyeReading,
        rest: Option<[[f32; 2]; 2]>,
        head: &[f32; 6],
    ) -> Option<ScreenPoint> {
        let look = Look::of(reading);
        match self {
            Self::Default => rest.map(|rest| Fit::uncalibrated(rest).eye_point(eye, &look, head)),
            Self::Fitted(fit) => Some(fit.eye_point(eye, &look, head)),
        }
    }
}

/// Where the head alone points on the screen, by the eyeball model's
/// assumed screen — what the gaze marker's cross shows.
#[must_use]
pub fn head_point(head: &[f32; 6]) -> ScreenPoint {
    gaze_fit::head_point(head)
}

/// Fixations: where the eyes rest, held through saccades — see the module
/// docs.
#[derive(Debug, Clone, Default)]
pub struct Fixations {
    /// The run of samples being filtered.
    track: Option<Track>,
    /// The learnt measurement noise, as a variance per axis.
    noise: Option<f32>,
    /// The fixation in force.
    current: Option<ScreenPoint>,
}

/// One run of steady samples under the Kalman filter.
#[derive(Debug, Clone, Copy)]
struct Track {
    axes: [Axis; 2],
    /// When this run's steady samples began, while it is not yet the
    /// fixation in force; `None` once it is.
    settling_since: Option<u64>,
    last_ms: u64,
}

/// One axis of the constant-velocity filter: position and velocity, and
/// their covariance.
#[derive(Debug, Clone, Copy)]
struct Axis {
    position: f32,
    velocity: f32,
    covariance: [[f32; 2]; 2],
}

impl Axis {
    fn start(position: f32, noise: f32) -> Self {
        Self { position, velocity: 0.0, covariance: [[noise, 0.0], [0.0, VELOCITY_START * VELOCITY_START]] }
    }

    /// Moves the state on by `dt` seconds under white acceleration noise.
    fn predict(&mut self, dt: f32) {
        self.position += self.velocity * dt;
        let [[pp, pv], [_, vv]] = self.covariance;
        let q = ACCELERATION_NOISE * ACCELERATION_NOISE;
        let pp = pp + 2.0 * dt * pv + dt * dt * vv + q * dt * dt * dt / 3.0;
        let pv = pv + dt * vv + q * dt * dt / 2.0;
        let vv = vv + q * dt;
        self.covariance = [[pp, pv], [pv, vv]];
    }

    /// Takes in a measurement whose innovation is `innovation`, with total
    /// innovation variance `spread`.
    fn update(&mut self, innovation: f32, spread: f32) {
        let [[pp, pv], [_, vv]] = self.covariance;
        let (to_position, to_velocity) = (pp / spread, pv / spread);
        self.position += to_position * innovation;
        self.velocity += to_velocity * innovation;
        let position = (1.0 - to_position) * pp;
        let cross = (1.0 - to_position) * pv;
        let velocity = vv - to_velocity * pv;
        self.covariance = [[position, cross], [cross, velocity]];
    }
}

impl Track {
    fn start(point: ScreenPoint, now_ms: u64, noise: f32) -> Self {
        Self { axes: point.map(|value| Axis::start(value, noise)), settling_since: Some(now_ms), last_ms: now_ms }
    }

    fn position(&self) -> ScreenPoint {
        self.axes.map(|axis| axis.position)
    }
}

impl Fixations {
    /// Feeds one fused point (or none: no eye in, or a blink) and returns
    /// the fixation in force.
    pub fn step(&mut self, now_ms: u64, point: Option<ScreenPoint>) -> Option<ScreenPoint> {
        let noise = self.noise.unwrap_or(NOISE_START * NOISE_START);
        let Some(point) = point else {
            if self.track.is_some_and(|track| now_ms.saturating_sub(track.last_ms) > FIXATION_GAP_MS) {
                self.track = None;
            }
            return self.current;
        };
        let Some(track) = self.track.as_mut().filter(|track| now_ms.saturating_sub(track.last_ms) <= FIXATION_GAP_MS)
        else {
            self.track = Some(Track::start(point, now_ms, noise));
            return self.current;
        };
        let dt = millis_to_secs(now_ms.saturating_sub(track.last_ms));
        for axis in &mut track.axes {
            axis.predict(dt);
        }
        let innovation = [point[0] - track.axes[0].position, point[1] - track.axes[1].position];
        let spread = track.axes.map(|axis| axis.covariance[0][0] + noise);
        let distance: f32 = innovation.iter().zip(spread).map(|(gap, spread)| gap * gap / spread).sum();
        if distance > SACCADE_SIGMAS * SACCADE_SIGMAS {
            // A saccade: the eyes are on their way somewhere. The fixation
            // in force holds; the new run settles from here.
            *track = Track::start(point, now_ms, noise);
            return self.current;
        }
        let fixating = track.settling_since.is_none();
        if fixating {
            // E[innovation²] = prediction variance + noise: what is left is
            // this camera's noise.
            let learnt: f32 =
                innovation.iter().zip(&track.axes).map(|(gap, axis)| gap * gap - axis.covariance[0][0]).sum::<f32>()
                    / 2.0;
            let pull = 1.0 - (-dt / NOISE_LEARN_SECS).exp();
            let (floor, ceiling) = (NOISE_RANGE.0 * NOISE_RANGE.0, NOISE_RANGE.1 * NOISE_RANGE.1);
            self.noise = Some((noise + (learnt - noise) * pull).clamp(floor, ceiling));
        }
        for ((axis, gap), spread) in track.axes.iter_mut().zip(innovation).zip(spread) {
            axis.update(gap, spread);
        }
        track.last_ms = now_ms;
        if track.settling_since.is_some_and(|since| now_ms.saturating_sub(since) >= FIXATION_MS) {
            track.settling_since = None;
        }
        if track.settling_since.is_none() {
            self.current = Some(track.position());
        }
        self.current
    }

    /// Whether the eyes are between fixations: a saccade under way, or a new
    /// run still settling.
    #[must_use]
    pub fn moving(&self) -> bool {
        self.track.is_some_and(|track| track.settling_since.is_some())
    }

    /// The measurement noise learnt so far, as a standard deviation in
    /// half-screens.
    #[must_use]
    pub fn noise(&self) -> f32 {
        self.noise.unwrap_or(NOISE_START * NOISE_START).sqrt()
    }
}

/// Milliseconds as seconds.
fn millis_to_secs(millis: u64) -> f32 {
    f32::from(u16::try_from(millis).unwrap_or(u16::MAX)) / 1000.0
}

/// What the eyes said on one frame.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct GazeFrame {
    /// Each eye's reading, the driver's right eye first; `None` where no
    /// crop could be cut or the network failed. A reading may still not be
    /// [`EyeReading::seen`].
    pub eyes: [Option<EyeReading>; 2],
    /// Where the eyes in look this frame: the confidence-weighted mean of
    /// their points; `None` with no eye in, on a blink, or before a rest.
    pub point: Option<ScreenPoint>,
    /// The fixation in force.
    pub fixation: Option<ScreenPoint>,
    /// Whether the eyes are on the screen; `None` is unknown — no point, or
    /// the head turned past [`HEAD_RULES_YAW_DEG`].
    pub on_screen: Option<bool>,
    /// Whether this frame is a blink.
    pub blink: bool,
    /// Whether the eyes are between fixations.
    pub moving: bool,
    /// Each eye's parts and its other readings, for `--head-dump`; filled in
    /// by the tracker, `None` where the eye was not read.
    pub traces: [Option<EyeTrace>; 2],
}

impl GazeFrame {
    /// Where the eyes look across this frame, if both are in and it is not
    /// a blink: what the rough lean averages (`mapping::Zones`).
    #[must_use]
    pub fn both_across(&self) -> Option<f32> {
        let both = self.eyes.iter().all(|eye| eye.is_some_and(|eye| eye.seen()));
        self.point.filter(|_| both && !self.blink).map(|[across, _]| across)
    }
}

/// The eyes between frames, on the tracker thread.
#[derive(Debug, Clone, Default)]
pub struct Gaze {
    /// Recent readings with both eyes in, for taking their rest.
    recent: VecDeque<(u64, [EyeReading; 2])>,
    /// Each eye's reading (across, down) while the driver looked straight
    /// ahead: taken with the head's centre.
    rest: Option<[[f32; 2]; 2]>,
    /// Each eye's usual lid gap, in eye widths, once it has shown one.
    usual_open: [Option<f32>; 2],
    /// When the last frame came, for the usual gap's time step.
    last_ms: Option<u64>,
    fixations: Fixations,
    /// Since when, with no rest, both eyes have been read with the head
    /// squarely at its centre.
    steady_since: Option<u64>,
}

impl Gaze {
    /// Starts afresh: no rest, no fixation, no usual opening.
    pub fn restart(&mut self) {
        *self = Self::default();
    }

    /// Takes the eyes' rest from the last second's readings — what the head's
    /// centre does at the same moment. Without enough of them the rest is
    /// left as it was.
    pub fn take_rest(&mut self) {
        if self.recent.len() < REST_MIN_READINGS {
            return;
        }
        let median_of = |eye: usize, axis: usize| {
            let mut values: Vec<f32> = self
                .recent
                .iter()
                .filter_map(|(_, eyes)| {
                    eyes.get(eye).map(|reading| if axis == 0 { reading.across } else { reading.down })
                })
                .collect();
            values.sort_by(f32::total_cmp);
            values.get(values.len() / 2).copied().unwrap_or(0.0)
        };
        self.rest = Some([[median_of(0, 0), median_of(0, 1)], [median_of(1, 0), median_of(1, 1)]]);
    }

    /// Takes the eyes' rest unasked when there is none — the eyes switched
    /// on after the head's centre was taken — once both eyes have been read
    /// for [`REST_SETTLE_MS`] with the head at its centre. A recentre takes
    /// it afresh either way. Call after [`Self::observe`], with the head's
    /// centre established.
    pub fn settle_rest(&mut self, now_ms: u64, head: &[f32; 6]) {
        if self.rest.is_some() {
            self.steady_since = None;
            return;
        }
        let read_now = self.recent.back().is_some_and(|(at, _)| *at == now_ms);
        let square = head[0].abs() < REST_HEAD_DEG && head[1].abs() < REST_HEAD_DEG;
        self.steady_since = (read_now && square).then_some(self.steady_since.unwrap_or(now_ms));
        if self.steady_since.is_some_and(|since| now_ms.saturating_sub(since) >= REST_SETTLE_MS) {
            self.take_rest();
        }
    }

    /// The measurement noise the fixations have learnt, in half-screens.
    #[must_use]
    pub fn noise(&self) -> f32 {
        self.fixations.noise()
    }

    /// One frame: the eyes as read (`eyes`), the centred head pose and the
    /// map in force.
    pub fn observe(&mut self, now_ms: u64, eyes: [Option<EyeReading>; 2], head: &[f32; 6], map: &Map) -> GazeFrame {
        let eyes = self.judge(now_ms, eyes);
        let blink = eyes.iter().flatten().any(EyeReading::blink);
        if let [Some(right), Some(left)] = eyes
            && right.seen()
            && left.seen()
        {
            self.recent.push_back((now_ms, [right, left]));
        }
        while self.recent.front().is_some_and(|(at, _)| now_ms.saturating_sub(*at) > REST_WINDOW_MS) {
            self.recent.pop_front();
        }
        let point = if blink { None } else { self.fuse(&eyes, head, map) };
        let fixation = self.fixations.step(now_ms, point);
        let head_rules = head[0].abs() > HEAD_RULES_YAW_DEG || head[1].abs() > HEAD_RULES_PITCH_DEG;
        let on_screen = point.filter(|_| !head_rules).map(|[x, y]| {
            let reach = 1.0 + map.margin();
            x.abs() <= reach && y.abs() <= reach
        });
        GazeFrame { eyes, point, fixation, on_screen, blink, moving: self.fixations.moving(), traces: [None, None] }
    }

    /// Measures each eye's openness against its own usual gap, learning
    /// that gap from open frames, and sets its confidence.
    fn judge(&mut self, now_ms: u64, mut eyes: [Option<EyeReading>; 2]) -> [Option<EyeReading>; 2] {
        let dt = self.last_ms.map_or(0, |last| now_ms.saturating_sub(last));
        self.last_ms = Some(now_ms);
        let pull = 1.0 - (-millis_to_secs(dt) / OPEN_REFERENCE_SECS).exp();
        for (reading, usual) in eyes.iter_mut().zip(&mut self.usual_open) {
            let Some(reading) = reading else {
                continue;
            };
            let reference = usual.unwrap_or(NOMINAL_OPEN);
            reading.judge(reference);
            // Only open, plausible frames teach the usual gap.
            if reading.score >= EYE_CONFIDENT && reading.openness >= OPEN_REFERENCE_FLOOR && reading.open.is_finite() {
                *usual = Some(match usual {
                    Some(known) => *known + (reading.open - *known) * pull,
                    None => reading.open.max(NOMINAL_OPEN * OPEN_REFERENCE_FLOOR),
                });
            }
        }
        eyes
    }

    /// The confidence-weighted mean of the points of the eyes that are in;
    /// `None` with none in, two that disagree, or the default map with no
    /// rest.
    fn fuse(&self, eyes: &[Option<EyeReading>; 2], head: &[f32; 6], map: &Map) -> Option<ScreenPoint> {
        let points: Vec<(ScreenPoint, f32)> = eyes
            .iter()
            .enumerate()
            .filter_map(|(index, eye)| {
                let eye = eye.filter(EyeReading::seen)?;
                Some((map.eye_point(index, &eye, self.rest, head)?, eye.conf))
            })
            .collect();
        if let [(first, _), (second, _)] = points.as_slice()
            && (first[0] - second[0]).hypot(first[1] - second[1]) > DISAGREE
        {
            return None;
        }
        let weight: f32 = points.iter().map(|(_, conf)| conf).sum();
        (weight > 0.0).then(|| {
            let sum = points
                .iter()
                .fold([0.0, 0.0], |sum, (point, conf)| [sum[0] + point[0] * conf, sum[1] + point[1] * conf]);
            [sum[0] / weight, sum[1] / weight]
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reading(across: f32, down: f32) -> EyeReading {
        let mut reading =
            EyeReading { across, down, open: 0.33, iris: 0.4, score: 0.95, width_px: 75.0, ..EyeReading::default() };
        reading.judge(NOMINAL_OPEN);
        reading
    }

    /// An iris of `radius` at `centre`, its edges at its right, top, left
    /// and bottom, squashed across by `ratio`.
    fn iris(centre: [f32; 2], radius: f32, ratio: f32) -> [[f32; 2]; 5] {
        let [x, y] = centre;
        [[x, y], [x + radius * ratio, y], [x, y - radius], [x - radius * ratio, y], [x, y + radius]]
    }

    /// The level corners of an eye 30 pixels wide at x 100–130.
    const CORNERS: Corners = [[100.0, 100.0], [130.0, 100.0]];

    /// That eye, its iris (radius 6) at `centre` and its lids `lids` pixels
    /// apart; the network's own corners a pixel inside the canthi.
    fn shape(centre: [f32; 2], lids: f32) -> EyeShape {
        EyeShape {
            outer: [101.0, 100.0],
            inner: [129.0, 100.0],
            upper: [115.0, 100.0 - lids / 2.0],
            lower: [115.0, 100.0 + lids / 2.0],
            iris: iris(centre, 6.0, 1.0),
        }
    }

    #[test]
    fn an_iris_between_the_corners_reads_zero_and_moves_with_the_eye() {
        let middle = shape([115.0, 100.0], 10.0).reading(CORNERS).expect("a level eye reads");
        assert!(middle.across.abs() < 1e-5 && middle.down.abs() < 1e-5, "{middle:?}");
        assert!((middle.open - 1.0 / 3.0).abs() < 1e-5, "ten pixels of thirty: {middle:?}");
        assert!((middle.upper - 1.0 / 6.0).abs() < 1e-5, "the upper lid five pixels above the line: {middle:?}");
        assert!((middle.iris - 0.4).abs() < 1e-5 && (middle.iris_px - 6.0).abs() < 1e-4 && middle.score > 0.99);
        assert!(middle.ellipse.iter().all(|value| value.abs() < 1e-6), "a round iris is turned nowhere: {middle:?}");
        let moved = shape([121.0, 103.0], 10.0).reading(CORNERS).expect("reads");
        assert!((moved.across - 0.2).abs() < 1e-5 && (moved.down - 0.1).abs() < 1e-5, "{moved:?}");
    }

    #[test]
    fn the_reading_is_against_the_corners_given_not_the_networks() {
        let shape = shape([121.0, 100.0], 10.0);
        let held = shape.reading(CORNERS).expect("reads");
        let contour = shape.contour_reading().expect("reads");
        assert!((held.across - 0.2).abs() < 1e-5, "{held:?}");
        assert!((contour.across - 6.0 / 28.0).abs() < 1e-5, "the network's corners are 28 pixels apart: {contour:?}");
        // Either order of corners reads the same.
        let swapped = shape.reading([CORNERS[1], CORNERS[0]]).expect("reads");
        assert!((swapped.across - held.across).abs() < 1e-6 && (swapped.open - held.open).abs() < 1e-6);
    }

    #[test]
    fn the_left_eye_reads_in_the_same_axes_as_the_right() {
        // The driver's left eye: its outer corner on the image's right.
        let mirrored = EyeShape { outer: [129.0, 100.0], inner: [101.0, 100.0], ..shape([121.0, 103.0], 10.0) };
        let reading = mirrored.reading([[130.0, 100.0], [100.0, 100.0]]).expect("reads");
        assert!((reading.across - 0.2).abs() < 1e-5 && (reading.down - 0.1).abs() < 1e-5, "{reading:?}");
        assert!(reading.open > 0.3, "the lids' gap is positive either way round: {reading:?}");
    }

    #[test]
    fn an_implausible_iris_scores_low_and_a_degenerate_eye_reads_nothing() {
        let tiny = EyeShape { iris: iris([115.0, 100.0], 1.0, 1.0), ..shape([115.0, 100.0], 10.0) };
        assert!(tiny.reading(CORNERS).expect("reads").score < 0.01, "an iris a fifteenth of the eye is not one");
        let mut lopsided = shape([115.0, 100.0], 10.0);
        lopsided.iris[1] = [124.0, 100.0];
        let lopsided = lopsided.reading(CORNERS).expect("reads");
        assert!(lopsided.score < 0.8, "one edge half as far out again: {lopsided:?}");
        assert!(shape([115.0, 100.0], 10.0).reading([[100.0, 100.0], [100.5, 100.0]]).is_none());
        let mut lost = shape([115.0, 100.0], 10.0);
        lost.iris[0] = [f32::NAN, 0.0];
        assert!(lost.reading(CORNERS).is_none());
        let point = EyeShape { iris: [[115.0, 100.0]; 5], ..shape([115.0, 100.0], 10.0) };
        assert!(point.iris_fit().is_none(), "edges on the centre are no iris");
    }

    #[test]
    fn the_iris_centre_weighs_the_edges_with_the_networks_centre() {
        // The network's centre a pixel right of the circle its edges make.
        let mut shape = shape([115.0, 100.0], 10.0);
        shape.iris[0] = [116.0, 100.0];
        let fit = shape.iris_fit().expect("fits");
        assert!(fit.centre[0] > 115.0 && fit.centre[0] < 116.0, "between the two: {fit:?}");
        assert!((fit.centre[1] - 100.0).abs() < 1e-4 && (fit.radius - 6.0).abs() < 0.5, "{fit:?}");
    }

    #[test]
    fn an_iris_turned_from_the_camera_reads_as_an_ellipse_along_the_turn() {
        // Squashed across to 0.8 of its height: turned about 37° left or
        // right, sin 37° ≈ 0.6.
        let turned = EyeShape { iris: iris([115.0, 100.0], 6.0, 0.8), ..shape([115.0, 100.0], 10.0) };
        let fit = turned.iris_fit().expect("fits");
        let ellipse = fit.ellipse.expect("a sane ellipse");
        assert!((ellipse.ratio - 0.8).abs() < 0.02 && ellipse.minor[0] > 0.99, "{ellipse:?}");
        let reading = turned.reading(CORNERS).expect("reads");
        assert!((reading.ellipse[0] - 0.6).abs() < 0.03 && reading.ellipse[1].abs() < 0.02, "{reading:?}");
        // Squashed down instead: the minor axis is vertical.
        let mut tipped = turned;
        tipped.iris = [[115.0, 100.0], [121.0, 100.0], [115.0, 95.2], [109.0, 100.0], [115.0, 104.8]];
        let minor = tipped.iris_fit().and_then(|fit| fit.ellipse).expect("a sane ellipse").minor;
        assert!(minor[1].abs() > 0.99, "{minor:?}");
        // A sliver is not an iris seen at an angle.
        let sliver = EyeShape { iris: iris([115.0, 100.0], 6.0, 0.2), ..shape([115.0, 100.0], 10.0) };
        assert!(sliver.iris_fit().expect("fits").ellipse.is_none());
    }

    #[test]
    fn the_trace_says_where_each_part_was() {
        let shape = shape([121.0, 100.0], 10.0);
        let raw = [[99.0, 101.0], [131.0, 101.0]];
        let trace = EyeTrace::of(&shape, CORNERS, raw).expect("traces");
        assert!((trace.iris[0] - 121.0).abs() < 1e-4 && (trace.held[0] - 115.0).abs() < 1e-5);
        assert!((trace.network[0] - 121.0).abs() < 1e-5 && (trace.network_reading[0] - 0.2).abs() < 1e-5);
        assert!((trace.raw[1] - 101.0).abs() < 1e-5 && (trace.contour[0] - 115.0).abs() < 1e-5);
        assert!(
            (trace.raw_reading[0] - 6.0 / 32.0).abs() < 1e-5 && (trace.contour_reading[0] - 6.0 / 28.0).abs() < 1e-5
        );
    }

    #[test]
    fn confidence_falls_with_a_squint_and_an_iris_at_the_corner() {
        let open = reading(0.0, 0.0);
        assert!(open.seen() && open.conf > 0.9, "{open:?}");
        let mut squint = EyeReading { open: 0.13, ..open };
        squint.judge(NOMINAL_OPEN);
        assert!(!squint.blink() && squint.conf < open.conf * 0.7, "a squint costs confidence: {squint:?}");
        let mut blink = EyeReading { open: 0.05, ..open };
        blink.judge(NOMINAL_OPEN);
        assert!(blink.blink() && !blink.seen());
        let mut glare = EyeReading { score: 0.4, ..open };
        glare.judge(NOMINAL_OPEN);
        assert!(!glare.blink() && !glare.seen(), "an iris that is not round is not trusted: {glare:?}");
        let cornered = reading(0.28, 0.0);
        assert!(cornered.conf < open.conf && cornered.seen(), "a look far over weighs less, and counts: {cornered:?}");
        let phone = reading(0.0, 0.3);
        assert!(phone.seen() && (phone.conf - 0.75 * open.conf).abs() < 1e-5, "{phone:?}");
        let mut lid_down = EyeReading { open: 0.25, ..reading(0.0, 0.08) };
        lid_down.judge(NOMINAL_OPEN);
        assert!(lid_down.seen(), "a look down lowers the lid without costing the eye: {lid_down:?}");
    }

    #[test]
    fn each_eye_learns_its_own_usual_opening() {
        let mut gaze = Gaze::default();
        // A driver whose eyes sit at 0.25 eye widths open: narrow against
        // the nominal 0.33, but their own normal.
        let narrow = EyeReading { open: 0.25, ..reading(0.0, 0.0) };
        let mut now = 0;
        let mut last = GazeFrame::default();
        for _ in 0..900 {
            now += 33;
            last = gaze.observe(now, [Some(narrow), Some(narrow)], &[0.0; 6], &Map::Default);
        }
        let right = last.eyes[0].expect("read");
        assert!((right.openness - 1.0).abs() < 0.05, "thirty seconds teach the usual gap: {right:?}");
        let shut = EyeReading { open: 0.05, ..narrow };
        let blink = gaze.observe(now + 33, [Some(shut), Some(narrow)], &[0.0; 6], &Map::Default);
        assert!(blink.blink && blink.point.is_none(), "one eye closing is a blink: no sample");
    }

    #[test]
    fn the_default_map_needs_a_rest_and_centres_on_it() {
        let mut gaze = Gaze::default();
        let rest = [Some(reading(0.02, 0.01)), Some(reading(-0.02, 0.01))];
        let mut now = 0;
        for _ in 0..30 {
            now += 33;
            let frame = gaze.observe(now, rest, &[0.0; 6], &Map::Default);
            assert_eq!(frame.point, None, "no rest yet");
        }
        gaze.take_rest();
        let frame = gaze.observe(now + 33, rest, &[0.0; 6], &Map::Default);
        let point = frame.point.expect("both eyes in");
        assert!(point[0].abs() < 1e-4 && point[1].abs() < 1e-4, "{point:?}");
        assert_eq!(frame.on_screen, Some(true));
        // The irises toward the image's right: the driver looks left.
        let left = [Some(reading(0.12, 0.01)), Some(reading(0.08, 0.01))];
        let frame = gaze.observe(now + 66, left, &[0.0; 6], &Map::Default);
        assert!(frame.point.expect("in")[0] < -0.5, "{frame:?}");
        // Both irises low: down at a phone.
        let phone = [Some(reading(0.02, 0.2)), Some(reading(-0.02, 0.2))];
        let frame = gaze.observe(now + 99, phone, &[0.0; 6], &Map::Default);
        assert_eq!(frame.on_screen, Some(false), "{frame:?}");
        // The head turned to a mirror: the head rules.
        let frame = gaze.observe(now + 132, phone, &[25.0, 0.0, 0.0, 0.0, 0.0, 0.0], &Map::Default);
        assert_eq!(frame.on_screen, None);
    }

    #[test]
    fn one_eye_out_leaves_the_other_and_weights_follow_confidence() {
        let mut gaze = Gaze::default();
        let rest = [Some(reading(0.0, 0.0)), Some(reading(0.0, 0.0))];
        let mut now = 0;
        for _ in 0..30 {
            now += 33;
            gaze.observe(now, rest, &[0.0; 6], &Map::Default);
        }
        gaze.take_rest();
        let lone = reading(0.1, 0.0);
        let glare = EyeReading { score: 0.2, ..reading(-0.2, 0.0) };
        let mut glare_judged = glare;
        glare_judged.judge(NOMINAL_OPEN);
        assert!(!glare_judged.seen());
        let alone = gaze
            .observe(now + 33, [Some(lone), Some(glare)], &[0.0; 6], &Map::Default)
            .point
            .expect("one eye is enough");
        let both = gaze.observe(now + 66, [Some(lone), Some(lone)], &[0.0; 6], &Map::Default).point.expect("in");
        assert!((alone[0] - both[0]).abs() < 0.02, "the glare eye is out, not averaged in: {alone:?} {both:?}");
        let split =
            gaze.observe(now + 99, [Some(reading(0.2, 0.0)), Some(reading(-0.15, 0.0))], &[0.0; 6], &Map::Default);
        assert_eq!((split.point, split.on_screen), (None, None), "two eyes that disagree are unknown");
    }

    #[test]
    fn eyes_switched_on_late_take_their_rest_after_two_square_seconds() {
        let mut gaze = Gaze::default();
        let eyes = [Some(reading(0.02, 0.0)), Some(reading(-0.02, 0.0))];
        let mut now = 0;
        let mut step = |gaze: &mut Gaze, frames: u64, head: [f32; 6]| {
            let mut last = GazeFrame::default();
            for _ in 0..frames {
                now += 33;
                last = gaze.observe(now, eyes, &head, &Map::Default);
                gaze.settle_rest(now, &head);
            }
            last
        };
        let turned = [8.0, 0.0, 0.0, 0.0, 0.0, 0.0];
        assert_eq!(step(&mut gaze, 120, turned).on_screen, None, "the head turned: no rest is guessed");
        assert_eq!(step(&mut gaze, 55, [0.0; 6]).on_screen, None, "under two seconds square");
        assert_eq!(step(&mut gaze, 10, [0.0; 6]).on_screen, Some(true), "then the rest is taken");
    }

    /// Steps `fixations` every 33 ms from `start` for `frames` frames with
    /// `point(frame)`; returns the time and the last fixation.
    fn run(
        fixations: &mut Fixations,
        start: u64,
        frames: u64,
        point: impl Fn(u64) -> Option<ScreenPoint>,
    ) -> (u64, Option<ScreenPoint>) {
        let mut now = start;
        let mut last = None;
        for frame in 0..frames {
            now += 33;
            last = fixations.step(now, point(frame));
        }
        (now, last)
    }

    /// Deterministic noise of about `sigma`, for frame `n`.
    fn wobble(n: u64, sigma: f32) -> f32 {
        let phase = f32::from(u16::try_from(n % 1000).unwrap_or(0));
        sigma * 1.4 * ((phase * 1.7).sin() + (phase * 0.61).cos()) / 2.0
    }

    #[test]
    fn a_fixation_needs_150_ms_of_steady_samples() {
        let mut fixations = Fixations::default();
        let (now, early) = run(&mut fixations, 0, 4, |_| Some([0.2, 0.1]));
        assert_eq!(early, None, "four frames span 99 ms after the first: not yet");
        let (_, settled) = run(&mut fixations, now, 2, |_| Some([0.2, 0.1]));
        let settled = settled.expect("past 150 ms");
        assert!((settled[0] - 0.2).abs() < 1e-4 && (settled[1] - 0.1).abs() < 1e-4);
    }

    #[test]
    fn a_saccade_holds_the_fixation_until_the_eyes_rest_again() {
        let mut fixations = Fixations::default();
        let (now, held) = run(&mut fixations, 0, 60, |n| Some([wobble(n, 0.02), wobble(n + 500, 0.02)]));
        let held = held.expect("two seconds of rest");
        assert!(held[0].abs() < 0.03 && held[1].abs() < 0.03, "{held:?}");
        assert!(fixations.noise() < 0.04, "the noise is learnt from the rest: {}", fixations.noise());
        // A jump to the right half of the screen: the old fixation holds…
        let (now, during) = run(&mut fixations, now, 3, |n| Some([0.7 + wobble(n, 0.02), 0.2]));
        assert_eq!(during, Some(held), "the dot does not move during the saccade or the first 100 ms after");
        assert!(fixations.moving());
        // …and once 150 ms of steady samples are in, the dot moves there.
        let (_, moved) = run(&mut fixations, now, 3, |n| Some([0.7 + wobble(n, 0.02), 0.2]));
        let moved = moved.expect("a fixation");
        assert!((moved[0] - 0.7).abs() < 0.03 && (moved[1] - 0.2).abs() < 0.03, "{moved:?}");
        assert!(!fixations.moving());
    }

    #[test]
    fn noise_inside_three_sigma_never_moves_the_fixation_off_the_spot() {
        let mut fixations = Fixations::default();
        let (_, last) = run(&mut fixations, 0, 600, |n| Some([0.3 + wobble(n, 0.03), -0.2 + wobble(n + 7, 0.03)]));
        let last = last.expect("a fixation");
        assert!((last[0] - 0.3).abs() < 0.03 && (last[1] + 0.2).abs() < 0.03, "{last:?}");
    }

    #[test]
    fn a_slow_drift_is_followed_within_the_fixation() {
        let mut fixations = Fixations::default();
        // A tenth of a half-screen a second, for three seconds.
        let (_, last) = run(&mut fixations, 0, 90, |n| Some([0.0033 * f32::from(u16::try_from(n).unwrap_or(0)), 0.0]));
        let last = last.expect("a fixation");
        assert!((last[0] - 0.29).abs() < 0.03, "the fixation keeps up with a slow drift: {last:?}");
    }

    #[test]
    fn a_blink_holds_the_fixation_and_a_long_gap_starts_afresh() {
        let mut fixations = Fixations::default();
        let (now, held) = run(&mut fixations, 0, 30, |_| Some([0.4, 0.0]));
        let (now, blinked) = run(&mut fixations, now, 5, |_| None);
        assert_eq!(blinked, held, "a blink is no sample: the fixation holds");
        let (now, _) = run(&mut fixations, now, 1, |_| Some([0.4, 0.0]));
        assert!(!fixations.moving(), "a blink shorter than the gap continues the run");
        let (now, _) = run(&mut fixations, now, 15, |_| None);
        let (_, after) = run(&mut fixations, now, 1, |_| Some([-0.5, 0.0]));
        assert_eq!(after, held, "after a long gap the old fixation holds while the new one settles");
        assert!(fixations.moving());
    }

    #[test]
    fn the_cross_points_where_the_head_turns() {
        let left = head_point(&[10.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
        assert!(left[0] < -0.3 && left[1].abs() < 1e-6, "{left:?}");
        let up = head_point(&[0.0, 5.0, 0.0, 0.0, 0.0, 0.0]);
        assert!(up[1] > 0.2 && up[0].abs() < 1e-6, "{up:?}");
    }
}
