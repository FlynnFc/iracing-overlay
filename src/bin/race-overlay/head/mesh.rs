// Rust guideline compliant 2026-02-16

//! The other iris source: `MediaPipe` Face Landmarker's 478 points, the last
//! ten of which are the two irises.
//!
//! It sees the whole face in one 256×256 crop, so at 1080p an eye of 75
//! pixels reaches the network at about 30 — against `MediaPipe` Iris's 64
//! crop of the eye alone (`head::iris`). It is kept because the plan has
//! the two compete on the driver's own eyes: `--head-eval-eyes` runs both
//! over a recording of *Follow the dot* and says which reads the dots with
//! the smaller miss, and `[head.gaze] iris_source = "mesh"` puts this one
//! live. Its irises are read against the same held canthi as the iris
//! network's (`head::canthi`); its own eye corners are kept to compare
//! against, as the iris network's are.
//!
//! # The crop
//!
//! `MediaPipe`'s tracking region ([`FaceRoi::from_mesh`]): the last frame's
//! mesh, levelled along the line through the two outer eye corners (points
//! 33 and 263), its box squared on the long side and grown by
//! [`ROI_SCALE`]. With no mesh yet, or after a frame it did not find a face
//! in, the 66 landmarks place it instead ([`FaceRoi::from_landmarks`]):
//! they run from the brows to the chin where the mesh runs from the
//! forehead, so their box is raised by [`FIRST_ROI_RAISE`] of its height and
//! grown [`FIRST_ROI_SCALE`] times it — the same region within the tenth of
//! scale and shift the network tolerates.
//!
//! # The decode
//!
//! Every point mapped from the crop's pixels to the camera's; each eye's
//! outer and inner corners (33 and 133, 263 and 362), lid apexes (159 and
//! 145, 386 and 374) and iris (468–472, 473–477: centre, then four edges).
//! Which iris belongs to which eye is settled by distance — each to the eye
//! whose corners it sits between — not by index, so a port that numbers
//! them the other way round cannot swap the eyes. The score output is a
//! logit; under [`MESH_PRESENT`] as a probability, the frame has no eyes.

use super::capture::Frame;
use super::gaze::EyeShape;
use super::model::{self, LANDMARK_COUNT, Landmark};

/// The side of the network's square input, in pixels.
pub const MESH_SIZE: usize = 256;

/// The network's input: batch one, channel-first.
pub const MESH_SHAPE: [usize; 4] = [1, 3, MESH_SIZE, MESH_SIZE];

/// How many values [`MESH_SHAPE`] holds.
pub const MESH_INPUT_LEN: usize = 3 * MESH_SIZE * MESH_SIZE;

/// The landmark output's name.
pub const LANDMARKS_OUTPUT: &str = "landmarks";

/// The face-presence output's name.
pub const SCORE_OUTPUT: &str = "score";

/// [`MESH_SIZE`] as a float.
const MESH_SIDE: f32 = 256.0;

/// The points the network returns.
const MESH_POINTS: usize = 478;

/// Values per point: x, y and a relative depth.
const POINT_VALUES: usize = 3;

/// `MediaPipe`'s tracking region: the mesh's box, squared on its long side,
/// grown by half (`face_landmark_landmarks_to_roi`, `scale_x: 1.5`).
pub const ROI_SCALE: f32 = 1.5;

/// From the 66 landmarks, the region is this many times their box's height.
///
/// Brow to chin is about two thirds of the mesh's forehead-to-chin, and
/// `MediaPipe` grows the mesh's box by 1.5: 1.5 × 1.4 ≈ 2.1.
pub const FIRST_ROI_SCALE: f32 = 2.1;

/// …and centred this share of their box's height above its middle: the
/// mesh's middle sits higher, its box reaching up the forehead.
pub const FIRST_ROI_RAISE: f32 = 0.2;

/// Under this face-presence probability the mesh found no face.
pub const MESH_PRESENT: f32 = 0.5;

/// The most samples a side each input pixel averages. A face crop at 1080p
/// is about 600 pixels, so two a side already averages most of the
/// downscale's aliasing at a quarter of four's cost.
const MAX_SUPERSAMPLE: usize = 2;

/// The two outer eye corners, the image's left first: what levels the
/// region.
const LEVEL_POINTS: [usize; 2] = [33, 263];

/// One eye's points in the mesh.
#[derive(Debug, Clone, Copy)]
struct MeshEye {
    outer: usize,
    inner: usize,
    upper: usize,
    lower: usize,
}

/// The driver's right eye (on the image's left), then the left.
const MESH_EYES: [MeshEye; 2] = [
    MeshEye { outer: 33, inner: 133, upper: 159, lower: 145 },
    MeshEye { outer: 263, inner: 362, upper: 386, lower: 374 },
];

/// Each iris's first point (its centre); its four edges follow.
const IRISES: [usize; 2] = [468, 473];

/// The square region of the frame the network sees.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FaceRoi {
    pub centre: [f32; 2],
    pub side: f32,
    /// The eye line's angle in the image, radians: the region is turned by
    /// it so the face is level.
    pub angle: f32,
}

impl FaceRoi {
    /// The region from the 66 landmarks — see the module docs; `None` for a
    /// degenerate face.
    #[must_use]
    pub fn from_landmarks(points: &[Landmark; LANDMARK_COUNT]) -> Option<Self> {
        let (first, second) = (points.get(36)?, points.get(45)?);
        let angle = (second.y - first.y).atan2(second.x - first.x);
        let [left, right, top, bottom] = levelled_bounds(points.iter().map(|point| [point.x, point.y]), angle)?;
        let (width, height) = (right - left, bottom - top);
        let side = FIRST_ROI_SCALE * height.max(width);
        let middle = [f32::midpoint(left, right), f32::midpoint(top, bottom) - FIRST_ROI_RAISE * height];
        Self::checked(unlevel(middle, angle), side, angle)
    }

    /// The region from the last frame's mesh, `points` in the camera's
    /// pixels: `MediaPipe`'s own tracking region.
    #[must_use]
    pub fn from_mesh(points: &[[f32; 2]]) -> Option<Self> {
        let (first, second) = (points.get(LEVEL_POINTS[0])?, points.get(LEVEL_POINTS[1])?);
        let angle = (second[1] - first[1]).atan2(second[0] - first[0]);
        let [left, right, top, bottom] = levelled_bounds(points.iter().copied(), angle)?;
        let side = ROI_SCALE * (right - left).max(bottom - top);
        let middle = [f32::midpoint(left, right), f32::midpoint(top, bottom)];
        Self::checked(unlevel(middle, angle), side, angle)
    }

    fn checked(centre: [f32; 2], side: f32, angle: f32) -> Option<Self> {
        (side.is_finite() && side >= 8.0 && centre.iter().all(|value| value.is_finite()) && angle.is_finite())
            .then_some(Self { centre, side, angle })
    }

    /// A point of the network's input (0–256 each way) in the camera's
    /// pixels.
    #[must_use]
    pub fn to_frame(self, x: f32, y: f32) -> [f32; 2] {
        let scale = self.side / MESH_SIDE;
        let (dx, dy) = ((x - MESH_SIDE / 2.0) * scale, (y - MESH_SIDE / 2.0) * scale);
        let (cos, sin) = (self.angle.cos(), self.angle.sin());
        [self.centre[0] + cos * dx - sin * dy, self.centre[1] + sin * dx + cos * dy]
    }

    /// Fills the network's input ([`MESH_INPUT_LEN`] values) from `frame`.
    pub fn sample_into(&self, frame: &Frame, input: &mut [f32]) {
        let steps = model::to_index((self.side / MESH_SIDE).ceil()).clamp(1, MAX_SUPERSAMPLE);
        let origin = self.to_frame(0.0, 0.0);
        let right = self.to_frame(1.0, 0.0);
        let below = self.to_frame(0.0, 1.0);
        let along = [right[0] - origin[0], right[1] - origin[1]];
        let down = [below[0] - origin[0], below[1] - origin[1]];
        model::sample_affine(frame, origin, along, down, MESH_SIZE, steps, input);
    }
}

/// The box of `points` in the frame turned by `-angle` (so a face at
/// `angle` is level): left, right, top, bottom; `None` for no points.
fn levelled_bounds(points: impl Iterator<Item = [f32; 2]>, angle: f32) -> Option<[f32; 4]> {
    let (cos, sin) = (angle.cos(), angle.sin());
    let mut bounds: Option<[f32; 4]> = None;
    for [x, y] in points {
        let (u, v) = (x * cos + y * sin, -x * sin + y * cos);
        bounds = Some(match bounds {
            Some([left, right, top, bottom]) => [left.min(u), right.max(u), top.min(v), bottom.max(v)],
            None => [u, u, v, v],
        });
    }
    bounds
}

/// A point of the levelled frame back in the camera's.
fn unlevel([u, v]: [f32; 2], angle: f32) -> [f32; 2] {
    let (cos, sin) = (angle.cos(), angle.sin());
    [u * cos - v * sin, u * sin + v * cos]
}

/// What the mesh said on one frame.
#[derive(Debug, Clone, PartialEq)]
pub struct MeshEyes {
    /// Each eye, the driver's right first; both `None` when the mesh found
    /// no face.
    pub eyes: [Option<EyeShape>; 2],
    /// The face-presence probability.
    pub score: f32,
    /// The region for the next frame, from this mesh; `None` when it found
    /// no face, so the 66 landmarks place the next.
    pub next: Option<FaceRoi>,
}

/// Decodes the network's `landmarks` (478 × 3) and `score` (a logit) for a
/// face seen through `roi`; `None` for an output too short.
#[must_use]
pub fn decode(landmarks: &[f32], score: f32, roi: &FaceRoi) -> Option<MeshEyes> {
    let values = landmarks.get(..MESH_POINTS * POINT_VALUES)?;
    let points: Vec<[f32; 2]> =
        values.chunks_exact(POINT_VALUES).map(|point| roi.to_frame(point[0], point[1])).collect();
    let score = 1.0 / (1.0 + (-score).exp());
    if score.is_nan() || score < MESH_PRESENT {
        return Some(MeshEyes { eyes: [None, None], score, next: None });
    }
    let at = |index: usize| points.get(index).copied().filter(|point| point.iter().all(|value| value.is_finite()));
    let middle = |eye: &MeshEye| -> Option<[f32; 2]> {
        let (outer, inner) = (at(eye.outer)?, at(eye.inner)?);
        Some([f32::midpoint(outer[0], inner[0]), f32::midpoint(outer[1], inner[1])])
    };
    let distance = |a: Option<[f32; 2]>, b: Option<[f32; 2]>| match (a, b) {
        (Some(a), Some(b)) => (a[0] - b[0]).hypot(a[1] - b[1]),
        _ => f32::INFINITY,
    };
    let middles = MESH_EYES.map(|eye| middle(&eye));
    let centres = IRISES.map(at);
    let swapped = distance(centres[0], middles[1]) + distance(centres[1], middles[0])
        < distance(centres[0], middles[0]) + distance(centres[1], middles[1]);
    let eyes = [0, 1].map(|eye| {
        let iris = IRISES[if swapped { 1 - eye } else { eye }];
        let points = MESH_EYES[eye];
        Some(EyeShape {
            outer: at(points.outer)?,
            inner: at(points.inner)?,
            upper: at(points.upper)?,
            lower: at(points.lower)?,
            iris: [at(iris)?, at(iris + 1)?, at(iris + 2)?, at(iris + 3)?, at(iris + 4)?],
        })
    });
    Some(MeshEyes { eyes, score, next: FaceRoi::from_mesh(&points) })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A level face's 66 landmarks: brows at y 200, chin at 300, jaw from
    /// x 250 to 350, outer eye corners at y 220.
    fn face() -> [Landmark; LANDMARK_COUNT] {
        let mut points = [Landmark { x: 300.0, y: 250.0, conf: 0.9 }; LANDMARK_COUNT];
        points[0] = Landmark { x: 250.0, y: 220.0, conf: 0.9 };
        points[16] = Landmark { x: 350.0, y: 220.0, conf: 0.9 };
        points[8] = Landmark { x: 300.0, y: 300.0, conf: 0.9 };
        points[19] = Landmark { x: 270.0, y: 200.0, conf: 0.9 };
        points[36] = Landmark { x: 265.0, y: 220.0, conf: 0.9 };
        points[45] = Landmark { x: 335.0, y: 220.0, conf: 0.9 };
        points
    }

    #[test]
    fn the_first_region_rises_to_the_forehead_and_grows_past_the_face() {
        let roi = FaceRoi::from_landmarks(&face()).expect("a face");
        assert!(roi.angle.abs() < 1e-6);
        assert!((roi.side - 210.0).abs() < 1e-3, "2.1 × the hundred pixels brow to chin: {roi:?}");
        assert!((roi.centre[0] - 300.0).abs() < 1e-3 && (roi.centre[1] - 230.0).abs() < 1e-3, "{roi:?}");
        let middle = roi.to_frame(128.0, 128.0);
        assert!((middle[0] - roi.centre[0]).abs() < 1e-4 && (middle[1] - roi.centre[1]).abs() < 1e-4);
    }

    #[test]
    fn a_tilted_face_gets_a_tilted_region() {
        let mut tilted = face();
        let turn = |point: &mut Landmark| {
            let (cos, sin) = (0.2_f32.cos(), 0.2_f32.sin());
            let (dx, dy) = (point.x - 300.0, point.y - 250.0);
            (point.x, point.y) = (300.0 + cos * dx - sin * dy, 250.0 + sin * dx + cos * dy);
        };
        tilted.iter_mut().for_each(turn);
        let roi = FaceRoi::from_landmarks(&tilted).expect("a face");
        assert!((roi.angle - 0.2).abs() < 1e-5 && (roi.side - 210.0).abs() < 1e-2, "{roi:?}");
    }

    /// A mesh output whose eyes are level at y 100: the right eye's corners
    /// at x 60 and 90, the left's at 110 and 140, each iris in its middle
    /// with radius 6 — in input pixels of a region 256 wide at the origin.
    fn mesh_output(swap_irises: bool) -> Vec<f32> {
        let mut values = vec![128.0_f32; MESH_POINTS * POINT_VALUES];
        let mut set = |index: usize, x: f32, y: f32| {
            values[index * POINT_VALUES] = x;
            values[index * POINT_VALUES + 1] = y;
        };
        for (eye, (outer, inner)) in MESH_EYES.iter().zip([(60.0, 90.0), (140.0, 110.0)]) {
            set(eye.outer, outer, 100.0);
            set(eye.inner, inner, 100.0);
            let middle = f32::midpoint(outer, inner);
            set(eye.upper, middle, 95.0);
            set(eye.lower, middle, 105.0);
        }
        set(LEVEL_POINTS[0], 60.0, 100.0);
        set(LEVEL_POINTS[1], 140.0, 100.0);
        for (iris, middle) in IRISES.iter().zip(if swap_irises { [125.0, 75.0] } else { [75.0, 125.0] }) {
            set(*iris, middle, 100.0);
            for (offset, (dx, dy)) in [(6.0, 0.0), (0.0, -6.0), (-6.0, 0.0), (0.0, 6.0)].into_iter().enumerate() {
                set(iris + 1 + offset, middle + dx, 100.0 + dy);
            }
        }
        values
    }

    #[test]
    fn the_decode_finds_both_eyes_whichever_way_the_irises_are_numbered() {
        let roi = FaceRoi { centre: [128.0, 128.0], side: 256.0, angle: 0.0 };
        for swapped in [false, true] {
            let mesh = decode(&mesh_output(swapped), 30.0, &roi).expect("decodes");
            let [right, left] = mesh.eyes.map(|eye| eye.expect("both eyes"));
            assert!((right.iris[0][0] - 75.0).abs() < 1e-4 && (left.iris[0][0] - 125.0).abs() < 1e-4, "{swapped}");
            let fit = right.iris_fit().expect("a round iris");
            assert!((fit.radius - 6.0).abs() < 1e-3 && (fit.round - 1.0).abs() < 1e-5, "{fit:?}");
            assert!(right.outer[0] < right.inner[0] && left.outer[0] > left.inner[0]);
            assert!(mesh.score > 0.99 && mesh.next.is_some());
        }
    }

    #[test]
    fn no_face_no_eyes_and_the_landmarks_place_the_next_region() {
        let roi = FaceRoi { centre: [128.0, 128.0], side: 256.0, angle: 0.0 };
        let mesh = decode(&mesh_output(false), -11.0, &roi).expect("decodes");
        assert_eq!((mesh.eyes, mesh.next), ([None, None], None));
        assert!(mesh.score < 0.01);
        assert!(decode(&[0.0; 30], 30.0, &roi).is_none(), "a short output");
    }

    #[test]
    fn the_tracking_region_is_mediapipes() {
        let points = vec![[100.0, 50.0], [200.0, 50.0], [150.0, 250.0]];
        let mut mesh = vec![[150.0, 150.0]; MESH_POINTS];
        mesh[..3].copy_from_slice(&points);
        mesh[LEVEL_POINTS[0]] = [120.0, 100.0];
        mesh[LEVEL_POINTS[1]] = [180.0, 100.0];
        let roi = FaceRoi::from_mesh(&mesh).expect("a region");
        assert!((roi.side - 300.0).abs() < 1e-3, "1.5 × the 200-pixel height: {roi:?}");
        assert!((roi.centre[0] - 150.0).abs() < 1e-3 && (roi.centre[1] - 150.0).abs() < 1e-3);
    }
}
