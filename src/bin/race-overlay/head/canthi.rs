// Rust guideline compliant 2026-02-16

//! The eye corners held still: the 66 landmarks' canthi, smoothed where they
//! sit on the head.
//!
//! The iris is read against the corners of its eye (`head::gaze`), so every
//! wobble of a corner is a wobble of the gaze. The second pass read it
//! against `MediaPipe` Iris's own contour corners, which jitter frame to frame
//! and slide toward the iris when it reaches them — measured on Flynn's
//! dots (2026-10-11), an edge-to-edge look spanned a third of what the
//! geometry predicts, and its noise at the edge dots was ten times the
//! centre's. A canthus is fixed on the skull: it does not move when the eye
//! does. So the frame the iris is read in is built from the canthi the 66
//! landmarks find (36 and 39, 42 and 45), held still:
//!
//! 1. **The head's frame** ([`HEAD_POINTS`]): each frame, a similarity
//!    (shift, turn, scale) fitted by weighted least squares from where the
//!    head's rigid points sat on the first frame to where they sit now — the
//!    ends of the jaw by the ears and the nose, the points the pose is
//!    solved from less the chin, which drops when the mouth opens. No eye
//!    point is among them, so nothing the eyes do moves the frame; and their
//!    centroid lies at about the canthi's depth in the face (the nose in
//!    front of them, the jaw's ends behind), so a turn of the head barely
//!    moves the canthi within it.
//! 2. **The canthi in it**: each canthus, carried back into that frame,
//!    follows an exponential average with a time constant of
//!    [`SETTLE_SECS`]. In the frame a canthus only moves with landmark noise
//!    (and a little with a turn of the head the similarity cannot express),
//!    so the average takes the noise out and lets the rest through. Whether
//!    the landmark model's canthi also drift toward the iris at the edge of a
//!    look, as the eye network's corners do, is not yet measured: the eye
//!    evaluator (`head::eye_record`) scores a four-second average beside
//!    this one, which such a drift would barely move.
//! 3. **Back in the picture**: the averaged canthi carried forward with this
//!    frame's similarity, and nothing more. The similarity follows the head
//!    every frame, and so must the corners: part of what moves the iris
//!    from one frame to the next is the head itself — small quick movements
//!    the iris and its canthi share, which a reading against corners that
//!    follow them cancels. Measured seated (2026-10-11, `--head-dump`): with
//!    a One Euro filter on the corners as well (1 Hz at rest,
//!    [`CanthusSmoother::filtered`]) the reading across was noisier frame to
//!    frame — 0.0073–0.0082 eye widths at rest against 0.0062–0.0064 — and
//!    twice as noisy while the head moved (0.0167 against 0.0075).
//!
//! The eye network's crops are placed from the same corners (`head::iris`),
//! which jitter with the similarity of thirteen points, not with each
//! frame's two landmarks. A face lost, or a gap of more than [`GAP_MS`]
//! between frames, starts afresh.

use super::filter::OneEuro;
use super::model::{LANDMARK_COUNT, Landmark};

/// The rigid points the head's frame is fitted to: the jaw's ends by the
/// ears (0, 1, 15, 16), the nose's bridge (27–30) and base (31–35).
pub const HEAD_POINTS: [usize; 13] = [0, 1, 15, 16, 27, 28, 29, 30, 31, 32, 33, 34, 35];

/// Each eye's canthi, the one on the image's left first: the driver's right
/// eye (36 its outer corner, 39 its inner), then the left (42 inner, 45
/// outer).
pub const CANTHI: [[usize; 2]; 2] = [[36, 39], [42, 45]];

/// The canthi's time constant in the head's frame, in seconds: fifteen
/// frames of landmark noise averaged at 30 fps, and still settled within a
/// second and a half of a new face — well inside a dot's settle.
pub const SETTLE_SECS: f32 = 0.5;

/// The One Euro filter's rest cutoff on the corners, in hertz, in the
/// filtered variant the eye evaluator compares against (see the module
/// docs): enough to average the head frame's own jitter over a few frames.
const REST_CUTOFF_HZ: f32 = 1.0;

/// How fast the cutoff rises with the corners' speed, in hertz per eye width
/// a second: a turn of 20°/s moves the eyes about two eye widths a second,
/// which opens the filter to some 4 Hz.
const SPEED_HZ_PER_WIDTH: f32 = 1.5;

/// A point of the head's frame counts from this landmark confidence.
const MIN_CONFIDENCE: f32 = 0.3;

/// The fewest confident head points a frame is fitted from: three of
/// thirteen may be lost to a hand or the frame's edge.
const MIN_HEAD_POINTS: usize = 10;

/// A gap longer than this between frames, in milliseconds, starts afresh:
/// the face was lost, or the eyes were not read.
pub const GAP_MS: u64 = 500;

/// One eye's two corners in camera pixels, the one on the image's left
/// first.
pub type Corners = [[f32; 2]; 2];

/// Both eyes' canthi on one frame, the driver's right eye first.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Canthi {
    /// Held still in the head's frame: what the eyes are read against.
    pub smoothed: [Corners; 2],
    /// As the landmarks put them on this frame.
    pub raw: [Corners; 2],
}

/// A similarity of the image: `p ↦ [[a, −b], [b, a]] · (p − from) + to`.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Similarity {
    from: [f32; 2],
    to: [f32; 2],
    a: f32,
    b: f32,
}

impl Similarity {
    fn apply(&self, point: [f32; 2]) -> [f32; 2] {
        let (x, y) = (point[0] - self.from[0], point[1] - self.from[1]);
        [self.a * x - self.b * y + self.to[0], self.b * x + self.a * y + self.to[1]]
    }

    /// The inverse, or `None` for a degenerate one.
    fn invert(&self, point: [f32; 2]) -> Option<[f32; 2]> {
        let scale = self.a * self.a + self.b * self.b;
        if !scale.is_finite() || scale < 1e-12 {
            return None;
        }
        let (x, y) = (point[0] - self.to[0], point[1] - self.to[1]);
        Some([(self.a * x + self.b * y) / scale + self.from[0], (-self.b * x + self.a * y) / scale + self.from[1]])
    }
}

/// A point on the reference frame, where it is now, and its weight.
type Pair = ([f32; 2], [f32; 2], f32);

/// The weighted least-squares similarity taking each pair's reference point
/// onto its current one; `None` if the reference points coincide.
fn fit_similarity(pairs: &[Pair]) -> Option<Similarity> {
    let total: f32 = pairs.iter().map(|(_, _, weight)| weight).sum();
    if total <= 0.0 {
        return None;
    }
    let mean = |pick: fn(&Pair) -> [f32; 2]| {
        let sum = pairs.iter().fold([0.0, 0.0], |sum, pair| {
            let point = pick(pair);
            [sum[0] + point[0] * pair.2, sum[1] + point[1] * pair.2]
        });
        [sum[0] / total, sum[1] / total]
    };
    let from = mean(|pair| pair.0);
    let to = mean(|pair| pair.1);
    let (mut dot, mut cross, mut spread) = (0.0_f32, 0.0_f32, 0.0_f32);
    for (reference, current, weight) in pairs {
        let (rx, ry) = (reference[0] - from[0], reference[1] - from[1]);
        let (cx, cy) = (current[0] - to[0], current[1] - to[1]);
        dot += weight * (rx * cx + ry * cy);
        cross += weight * (rx * cy - ry * cx);
        spread += weight * (rx * rx + ry * ry);
    }
    (spread.is_finite() && spread > 1e-6).then(|| Similarity { from, to, a: dot / spread, b: cross / spread })
}

/// The canthi between frames, on the tracker thread.
#[derive(Debug, Clone)]
pub struct CanthusSmoother {
    /// The canthi's time constant in the head's frame, in seconds.
    settle_secs: f32,
    /// Whether the corners in the picture pass through a One Euro filter;
    /// live they do not, and follow the head's frame frame by frame.
    filtered: bool,
    /// The head points on the frame the head's frame was taken from.
    reference: Option<[[f32; 2]; HEAD_POINTS.len()]>,
    /// The four canthi in the reference frame, averaged: the driver's right
    /// eye's two, then the left's, each pair image-left first.
    held: Option<[[f32; 2]; 4]>,
    /// The One Euro filters on the corners in the picture, x and y of each.
    filters: [OneEuro; 8],
    /// When the last frame came, on the tracker's clock.
    last_ms: Option<u64>,
}

impl Default for CanthusSmoother {
    fn default() -> Self {
        Self::with_settle(SETTLE_SECS)
    }
}

impl CanthusSmoother {
    /// A smoother whose canthi settle in the head's frame with a time
    /// constant of `settle_secs` — [`SETTLE_SECS`] live; the eye evaluator
    /// tries others on a recording.
    #[must_use]
    pub fn with_settle(settle_secs: f32) -> Self {
        Self {
            settle_secs,
            filtered: false,
            reference: None,
            held: None,
            filters: [OneEuro::default(); 8],
            last_ms: None,
        }
    }

    /// The same with a One Euro filter on the corners in the picture as
    /// well: steadier corners, which no longer follow the head's quick small
    /// movements — what the module docs measured against, kept for
    /// `--head-dump` and the eye evaluator to compare.
    #[must_use]
    pub fn filtered(settle_secs: f32) -> Self {
        Self { filtered: true, ..Self::with_settle(settle_secs) }
    }

    /// Starts afresh: a face lost, or the eyes no longer read.
    pub fn reset(&mut self) {
        *self = Self { reference: None, held: None, filters: [OneEuro::default(); 8], last_ms: None, ..*self };
    }

    /// One frame's landmarks at `now_ms`; `None` when the head's frame could
    /// not be fitted (too few confident head points) — the frame then
    /// changes nothing.
    pub fn observe(&mut self, now_ms: u64, points: &[Landmark; LANDMARK_COUNT]) -> Option<Canthi> {
        if self.last_ms.is_some_and(|last| now_ms.saturating_sub(last) > GAP_MS) {
            self.reset();
        }
        let raw = CANTHI.map(|[first, second]| [at(points, first), at(points, second)]);
        let canthi = [raw[0][0], raw[0][1], raw[1][0], raw[1][1]];
        let rigid = HEAD_POINTS.map(|index| at(points, index));
        let confident = HEAD_POINTS.iter().filter(|index| points[**index].conf >= MIN_CONFIDENCE).count();
        if confident < MIN_HEAD_POINTS || !rigid.iter().chain(&canthi).flatten().all(|value| value.is_finite()) {
            return None;
        }
        let reference = *self.reference.get_or_insert(rigid);
        let pairs: Vec<Pair> = HEAD_POINTS
            .iter()
            .zip(reference.iter().zip(&rigid))
            .filter(|(index, _)| points[**index].conf >= MIN_CONFIDENCE)
            .map(|(index, (reference, current))| (*reference, *current, points[*index].conf))
            .collect();
        let similarity = fit_similarity(&pairs)?;
        let in_frame = [
            similarity.invert(canthi[0])?,
            similarity.invert(canthi[1])?,
            similarity.invert(canthi[2])?,
            similarity.invert(canthi[3])?,
        ];
        let dt_secs = self.last_ms.map_or(0.0, |last| millis_to_secs(now_ms.saturating_sub(last)));
        self.last_ms = Some(now_ms);
        let pull = 1.0 - (-dt_secs / self.settle_secs.max(f32::EPSILON)).exp();
        let mut held = self.held.unwrap_or(in_frame);
        for (kept, seen) in held.iter_mut().zip(in_frame) {
            *kept = [kept[0] + (seen[0] - kept[0]) * pull, kept[1] + (seen[1] - kept[1]) * pull];
        }
        self.held = Some(held);
        // The cutoff's speed term in eye widths a second, whatever the
        // camera's resolution: the eyes' mean width this frame.
        let width = f32::midpoint(distance(raw[0][0], raw[0][1]), distance(raw[1][0], raw[1][1]));
        let speed = SPEED_HZ_PER_WIDTH / width.max(1.0);
        let mut corners = [[0.0_f32; 2]; 4];
        for ((corner, kept), filters) in corners.iter_mut().zip(held).zip(self.filters.chunks_exact_mut(2)) {
            let mapped = similarity.apply(kept);
            for ((value, mapped), filter) in corner.iter_mut().zip(mapped).zip(filters) {
                *value = if self.filtered { filter.step(mapped, dt_secs, REST_CUTOFF_HZ, speed) } else { mapped };
            }
        }
        Some(Canthi { smoothed: [[corners[0], corners[1]], [corners[2], corners[3]]], raw })
    }
}

/// Landmark `index` as a point; the origin for an index past the last.
fn at(points: &[Landmark; LANDMARK_COUNT], index: usize) -> [f32; 2] {
    points.get(index).map_or([0.0, 0.0], |point| [point.x, point.y])
}

/// The distance between two points.
fn distance(a: [f32; 2], b: [f32; 2]) -> f32 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

/// Milliseconds as seconds, for the short gaps between frames.
fn millis_to_secs(millis: u64) -> f32 {
    f32::from(u16::try_from(millis).unwrap_or(u16::MAX)) / 1000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A face of 66 landmarks: the head points and canthi of a face whose
    /// eyes are 50 pixels corner to corner, turned by `angle` radians about
    /// its nose and moved by `shift`, each point nudged by `noise(index)`.
    fn face(shift: [f32; 2], angle: f32, noise: impl Fn(usize) -> [f32; 2]) -> [Landmark; LANDMARK_COUNT] {
        let mut layout = [[0.0_f32; 2]; LANDMARK_COUNT];
        for (index, point) in [
            (0, [-160.0, -20.0]),
            (1, [-158.0, 25.0]),
            (15, [158.0, 25.0]),
            (16, [160.0, -20.0]),
            (27, [0.0, -40.0]),
            (28, [0.0, -20.0]),
            (29, [0.0, 0.0]),
            (30, [0.0, 20.0]),
            (31, [-25.0, 35.0]),
            (32, [-12.0, 40.0]),
            (33, [0.0, 42.0]),
            (34, [12.0, 40.0]),
            (35, [25.0, 35.0]),
            (36, [-95.0, -40.0]),
            (39, [-45.0, -40.0]),
            (42, [45.0, -40.0]),
            (45, [95.0, -40.0]),
        ] {
            layout[index] = point;
        }
        let (cos, sin) = (angle.cos(), angle.sin());
        std::array::from_fn(|index| {
            let [x, y] = layout[index];
            let [dx, dy] = noise(index);
            Landmark {
                x: 960.0 + shift[0] + cos * x - sin * y + dx,
                y: 540.0 + shift[1] + sin * x + cos * y + dy,
                conf: 0.9,
            }
        })
    }

    /// Deterministic noise of `sigma` pixels each way for landmark `index`
    /// on frame `frame`: a hash, so no two landmarks' noise is related.
    fn wobble(frame: u64, index: usize, sigma: f32) -> [f32; 2] {
        let mut hash = frame.wrapping_mul(0x9E37_79B9_7F4A_7C15)
            ^ u64::try_from(index).unwrap_or(0).wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
        hash ^= hash >> 29;
        hash = hash.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        hash ^= hash >> 32;
        // Two uniform numbers in −1..1, whose deviation is 1/√3.
        let unit = |bits: u64| f32::from(u16::try_from(bits & 0xFFFF).unwrap_or(0)) / 32_768.0 - 1.0;
        [sigma * 3.0_f32.sqrt() * unit(hash), sigma * 3.0_f32.sqrt() * unit(hash >> 16)]
    }

    /// The frame-to-frame spread of the right eye's corners' midpoint across.
    fn jitter(midpoints: &[f32]) -> f32 {
        let steps: Vec<f32> = midpoints.windows(2).map(|pair| (pair[1] - pair[0]).abs()).collect();
        steps.iter().sum::<f32>() / f32::from(u16::try_from(steps.len().max(1)).unwrap_or(u16::MAX))
    }

    #[test]
    fn a_still_face_holds_its_corners_steadier_than_the_landmarks() {
        let mut smoother = CanthusSmoother::default();
        let (mut raw, mut held) = (Vec::new(), Vec::new());
        for frame in 0..300 {
            let points = face([0.0, 0.0], 0.0, |index| wobble(frame, index, 0.6));
            let canthi = smoother.observe(frame * 33, &points).expect("a face");
            if frame >= 60 {
                raw.push(f32::midpoint(canthi.raw[0][0][0], canthi.raw[0][1][0]));
                held.push(f32::midpoint(canthi.smoothed[0][0][0], canthi.smoothed[0][1][0]));
            }
        }
        let (raw, held) = (jitter(&raw), jitter(&held));
        // The thirteen points' similarity carries a third of one landmark's
        // noise each way, and its turn and scale add a little at the eyes.
        assert!(held < 0.6 * raw, "held {held:.4} px a frame against the landmarks' {raw:.4}");
        // Filtered as well, steadier again — and the module docs say why that
        // is not what is read against.
        let mut filtered = CanthusSmoother::filtered(SETTLE_SECS);
        let mut still = Vec::new();
        for frame in 0..300 {
            let points = face([0.0, 0.0], 0.0, |index| wobble(frame, index, 0.6));
            let canthi = filtered.observe(frame * 33, &points).expect("a face");
            if frame >= 60 {
                still.push(f32::midpoint(canthi.smoothed[0][0][0], canthi.smoothed[0][1][0]));
            }
        }
        assert!(jitter(&still) < held, "{:.4} against {held:.4}", jitter(&still));
    }

    #[test]
    fn the_corners_follow_the_head_and_settle_where_the_canthi_are() {
        let mut smoother = CanthusSmoother::default();
        let mut now = 0;
        for _ in 0..30 {
            now += 33;
            smoother.observe(now, &face([0.0, 0.0], 0.0, |_| [0.0, 0.0]));
        }
        // A head moving 120 pixels a second and turning 6° a second for a
        // second: the corners go with it, frame by frame…
        let mut worst: f32 = 0.0;
        for frame in 1..=30_u16 {
            now += 33;
            let seconds = f32::from(frame) * 0.033;
            let points = face([120.0 * seconds, 30.0 * seconds], 0.105 * seconds, |_| [0.0, 0.0]);
            let canthi = smoother.observe(now, &points).expect("a face");
            for (eye, pair) in CANTHI.iter().enumerate() {
                for (corner, landmark) in pair.iter().enumerate() {
                    let truth = [points[*landmark].x, points[*landmark].y];
                    worst = worst.max(distance(canthi.smoothed[eye][corner], truth));
                }
            }
        }
        assert!(worst < 0.1, "{worst:.2} px behind a brisk head move");
        // …and sit on them within a pixel once it is still again.
        let points = face([120.0 * 0.99, 30.0 * 0.99], 0.105 * 0.99, |_| [0.0, 0.0]);
        let mut canthi = None;
        for _ in 0..30 {
            now += 33;
            canthi = smoother.observe(now, &points);
        }
        let canthi = canthi.expect("a face");
        let truth = [points[45].x, points[45].y];
        assert!(distance(canthi.smoothed[1][1], truth) < 0.5, "{:?} against {truth:?}", canthi.smoothed[1][1]);
    }

    #[test]
    fn a_canthus_that_moves_on_the_head_is_followed_at_its_time_constant() {
        let mut smoother = CanthusSmoother::default();
        let mut now = 0;
        for _ in 0..30 {
            now += 33;
            smoother.observe(now, &face([0.0, 0.0], 0.0, |_| [0.0, 0.0]));
        }
        // The left eye's outer corner found four pixels further out, for good.
        let moved = |index: usize| if index == 45 { [4.0, 0.0] } else { [0.0, 0.0] };
        let mut after = Vec::new();
        for _ in 0..60 {
            now += 33;
            let canthi = smoother.observe(now, &face([0.0, 0.0], 0.0, moved)).expect("a face");
            after.push(canthi.smoothed[1][1][0] - (960.0 + 95.0));
        }
        assert!(after[14] > 2.0 && after[14] < 3.4, "about two thirds there after a time constant: {:.2}", after[14]);
        assert!((after[59] - 4.0).abs() < 0.2, "there after two seconds: {:.2}", after[59]);
    }

    #[test]
    fn a_gap_or_too_few_head_points_starts_afresh() {
        let mut smoother = CanthusSmoother::default();
        smoother.observe(0, &face([0.0, 0.0], 0.0, |_| [0.0, 0.0])).expect("a face");
        // Half a second later and 40 pixels over: a new face, taken as found.
        let canthi = smoother.observe(GAP_MS + 1, &face([40.0, 0.0], 0.0, |_| [0.0, 0.0])).expect("a face");
        assert!((canthi.smoothed[0][0][0] - (960.0 + 40.0 - 95.0)).abs() < 1e-3, "{canthi:?}");
        let mut hidden = face([0.0, 0.0], 0.0, |_| [0.0, 0.0]);
        for index in [27, 28, 29, 30] {
            hidden[index].conf = 0.1;
        }
        assert!(smoother.observe(GAP_MS + 34, &hidden).is_none(), "four head points hidden: no frame");
    }

    #[test]
    fn the_similarity_round_trips_and_a_degenerate_one_is_refused() {
        let pairs: Vec<Pair> = [[0.0, 0.0], [10.0, 0.0], [0.0, 10.0]]
            .into_iter()
            .map(|point: [f32; 2]| (point, [2.0 * point[1] + 5.0, -2.0 * point[0] + 1.0], 1.0))
            .collect();
        let similarity = fit_similarity(&pairs).expect("three distinct points");
        for (reference, current, _) in &pairs {
            let mapped = similarity.apply(*reference);
            assert!(distance(mapped, *current) < 1e-3, "{mapped:?} against {current:?}");
            let back = similarity.invert(*current).expect("invertible");
            assert!(distance(back, *reference) < 1e-3);
        }
        assert!(fit_similarity(&[([1.0, 1.0], [2.0, 2.0], 1.0), ([1.0, 1.0], [3.0, 2.0], 1.0)]).is_none());
    }
}
