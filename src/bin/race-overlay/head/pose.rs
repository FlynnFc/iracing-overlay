// Rust guideline compliant 2026-02-16

//! From 2D landmarks to a full head pose: the `OpenSeeFace` face model and a
//! damped Gauss–Newton perspective-n-point solve.
//!
//! The landmark model finds the face's points in the image; this module finds
//! the rotation and translation of a rigid 3D face that would project onto
//! them. The 3D face is `OpenSeeFace`'s `face_3d` (70 points: the 66 landmarks
//! plus pupils and eyeball centres), ported verbatim, and the points fitted
//! are its `contour_pts` — the jaw ends, chin and nose, the parts of a face
//! that do not move when it talks.
//!
//! # Coordinates
//!
//! The camera is `OpenSeeFace`'s assumption: focal length equal to the frame
//! width, principal point at the frame's centre, no distortion. Camera space
//! is x right, y down, z away from the camera. `OpenSeeFace`'s model is
//! left-handed (+x is the subject's right, +y up, +z out of the face) and it
//! compensates by solving on transposed image coordinates; this port negates
//! the model instead, which makes it right-handed and lined up with camera
//! space when the face looks straight into the lens — so the identity
//! rotation means "facing the camera".
//!
//! # The solve
//!
//! Six parameters, a rotation increment and a translation, refined by
//! Gauss–Newton with Levenberg–Marquardt damping. Each point is weighted by
//! its landmark confidence and by a Huber weight on its residual, so one bad
//! landmark cannot drag the pose. Each frame warm-starts from the last
//! accepted pose; a fresh acquisition starts facing the camera at the depth
//! the face's width implies. A solve is rejected — the frame counts as lost —
//! when too few points are confident or the fit's RMS reprojection error is
//! too large.

use super::model::Landmark;

/// A 3-vector.
type Vec3 = [f64; 3];

/// A 3×3 matrix, row-major.
type Mat3 = [[f64; 3]; 3];

/// `OpenSeeFace`'s 3D face, `face_3d` in `tracker.py`, in its own units.
///
/// Rows 0–65 are the landmarks in iBUG-68 order without the two inner mouth
/// corners; 66–69 are the pupils and eyeball centres. Ported verbatim (the
/// digit grouping is only for readability); see the module docs for its
/// handedness.
const FACE_3D: [[f64; 3]; 70] = [
    [0.455_176_969_267_2, 0.300_895_790_030_204, -0.764_429_433_974_752],
    [0.448_998_827_123_556, 0.166_995_837_790_733, -0.765_143_004_071_253],
    [0.437_431_554_952_677, 0.022_655_479_179_981, -0.739_267_175_112_735],
    [0.415_033_422_928_434, -0.088_941_454_648_772, -0.747_947_437_846_473],
    [0.389_123_587_370_091, -0.232_380_029_794_684, -0.704_788_385_327_458],
    [0.334_630_113_904_382, -0.361_265_387_599_081, -0.615_587_579_236_862],
    [0.263_725_112_132_858, -0.460_009_725_616_771, -0.491_479_221_041_573],
    [0.162_416_213_227_21, -0.558_037_146_073_869, -0.339_445_180_872_282],
    [0.0, -0.621_079_019_321_682, -0.287_294_770_748_887],
    [-0.162_416_213_227_21, -0.558_037_146_073_869, -0.339_445_180_872_282],
    [-0.263_725_112_132_858, -0.460_009_725_616_771, -0.491_479_221_041_573],
    [-0.334_630_113_904_382, -0.361_265_387_599_081, -0.615_587_579_236_862],
    [-0.389_123_587_370_091, -0.232_380_029_794_684, -0.704_788_385_327_458],
    [-0.415_033_422_928_434, -0.088_941_454_648_772, -0.747_947_437_846_473],
    [-0.437_431_554_952_677, 0.022_655_479_179_981, -0.739_267_175_112_735],
    [-0.448_998_827_123_556, 0.166_995_837_790_733, -0.765_143_004_071_253],
    [-0.455_176_969_267_2, 0.300_895_790_030_204, -0.764_429_433_974_752],
    [0.385_529_968_662_985, 0.402_800_553_948_697, -0.310_031_082_540_741],
    [0.322_196_658_344_302, 0.464_439_136_821_772, -0.250_558_059_367_669],
    [0.254_097_604_412_82, 0.464_203_814_168_82, -0.208_177_722_146_526],
    [0.186_875_436_782_135, 0.447_060_719_618_79, -0.145_299_823_706_503],
    [0.120_880_983_543_622, 0.423_566_314_072_968, -0.110_757_158_774_771],
    [-0.120_880_983_543_622, 0.423_566_314_072_968, -0.110_757_158_774_771],
    [-0.186_875_436_782_135, 0.447_060_719_618_79, -0.145_299_823_706_503],
    [-0.254_097_604_412_82, 0.464_203_814_168_82, -0.208_177_722_146_526],
    [-0.322_196_658_344_302, 0.464_439_136_821_772, -0.250_558_059_367_669],
    [-0.385_529_968_662_985, 0.402_800_553_948_697, -0.310_031_082_540_741],
    [0.0, 0.293_332_603_215_811, -0.137_582_088_779_393],
    [0.0, 0.194_828_701_837_823, -0.069_158_109_325_951],
    [0.0, 0.103_844_017_393_155, -0.009_151_819_844_964],
    [0.0, 0.0, 0.0],
    [0.080_626_352_317_973, -0.041_276_068_128_093, -0.134_161_035_564_826],
    [0.046_439_347_377_934, -0.057_675_223_874_769, -0.102_990_627_164_664],
    [0.0, -0.068_753_126_205_604, -0.090_545_348_482_397],
    [-0.046_439_347_377_934, -0.057_675_223_874_769, -0.102_990_627_164_664],
    [-0.080_626_352_317_973, -0.041_276_068_128_093, -0.134_161_035_564_826],
    [0.315_905_195_966_084, 0.298_337_502_555_443, -0.285_107_407_636_464],
    [0.275_252_345_439_353, 0.312_721_904_921_771, -0.244_558_251_170_671],
    [0.176_394_511_553_111, 0.311_907_184_376_107, -0.219_205_360_345_231],
    [0.131_229_723_798_772, 0.284_447_361_805_627, -0.234_239_149_487_417],
    [0.184_124_948_330_084, 0.260_179_585_304_867, -0.226_590_776_513_707],
    [0.279_433_549_294_448, 0.267_363_071_770_222, -0.248_441_437_111_633],
    [-0.131_229_723_798_772, 0.284_447_361_805_627, -0.234_239_149_487_417],
    [-0.176_394_511_553_111, 0.311_907_184_376_107, -0.219_205_360_345_231],
    [-0.275_252_345_439_353, 0.312_721_904_921_771, -0.244_558_251_170_671],
    [-0.315_905_195_966_084, 0.298_337_502_555_443, -0.285_107_407_636_464],
    [-0.279_433_549_294_448, 0.267_363_071_770_222, -0.248_441_437_111_633],
    [-0.184_124_948_330_084, 0.260_179_585_304_867, -0.226_590_776_513_707],
    [0.121_155_252_430_729, -0.208_988_660_580_347, -0.160_606_287_940_521],
    [0.041_356_305_910_044, -0.194_484_199_722_098, -0.096_159_882_202_821],
    [0.0, -0.205_180_167_345_702, -0.083_299_217_789_729],
    [-0.041_356_305_910_044, -0.194_484_199_722_098, -0.096_159_882_202_821],
    [-0.121_155_252_430_729, -0.208_988_660_580_347, -0.160_606_287_940_521],
    [-0.132_325_402_795_928, -0.290_857_984_604_968, -0.187_067_868_218_105],
    [-0.064_137_791_831_655, -0.325_377_847_425_684, -0.158_924_039_726_607],
    [0.0, -0.343_742_581_679_188, -0.113_925_986_025_684],
    [0.064_137_791_831_655, -0.325_377_847_425_684, -0.158_924_039_726_607],
    [0.132_325_402_795_928, -0.290_857_984_604_968, -0.187_067_868_218_105],
    [0.181_481_567_104_525, -0.243_239_316_141_725, -0.231_284_988_892_766],
    [0.083_999_507_750_469, -0.239_717_753_728_704, -0.155_256_465_640_701],
    [0.0, -0.256_058_040_176_369, -0.095_061_949_889_9],
    [-0.083_999_507_750_469, -0.239_717_753_728_704, -0.155_256_465_640_701],
    [-0.181_481_567_104_525, -0.243_239_316_141_725, -0.231_284_988_892_766],
    [-0.074_036_069_749_345, -0.250_689_938_345_682, -0.177_346_470_406_188],
    [0.0, -0.264_945_854_681_568, -0.112_349_967_428_413],
    [0.074_036_069_749_345, -0.250_689_938_345_682, -0.177_346_470_406_188],
    [0.257_990_002_632_141, 0.276_080_012_321_472, -0.219_998_998_939_991],
    [-0.257_990_002_632_141, 0.276_080_012_321_472, -0.219_998_998_939_991],
    [0.257_990_002_632_141, 0.276_080_012_321_472, -0.324_570_998_549_461],
    [-0.257_990_002_632_141, 0.276_080_012_321_472, -0.324_570_998_549_461],
];

/// `OpenSeeFace`'s `contour_pts`: the model points the pose is fitted to.
///
/// Jaw ends (0, 1, 15, 16), chin (8), nose bridge (27–30) and nose base
/// (31–35): rigid, unlike brows and mouth. The plan counted 21 points, the
/// size of a placeholder array in `tracker.py`; the list `tracker.py` actually
/// fits is these 14.
const CONTOUR_POINTS: [usize; 14] = [0, 1, 8, 15, 16, 27, 28, 29, 30, 31, 32, 33, 34, 35];

/// A contour point takes part in the fit only with at least this confidence.
const MIN_POINT_CONFIDENCE: f32 = 0.3;

/// The fewest confident contour points a solve accepts.
///
/// The plan's "15 of 21" scaled to the 14 points actually fitted: the same
/// five-sevenths, so the rule rejects the same proportion of half-hidden faces.
const MIN_CONFIDENT_POINTS: usize = 10;

/// The largest RMS reprojection error a solve may have, in pixels of the
/// 224-pixel landmark crop.
///
/// Measured at crop scale so the bar is the same for a face near the camera
/// as for one far from it. Beyond six pixels the landmarks no longer describe
/// a rigid face — a hand across it, a half-turned head — and the pose would
/// be a guess.
const MAX_RMS_CROP_PX: f64 = 6.0;

/// The Huber threshold, in crop pixels: residuals beyond it count linearly.
///
/// Two crop pixels is about the landmark model's own error on a clear face,
/// so ordinary points get full weight and a wild one cannot dominate.
const HUBER_CROP_PX: f64 = 2.0;

/// Iterations from the previous frame's pose, which is usually within a
/// degree of the answer.
const WARM_ITERATIONS: usize = 10;

/// Iterations from a cold start facing the camera.
const COLD_ITERATIONS: usize = 30;

/// Millimetres per unit of the face model.
///
/// The model's outer eye corners (points 36 and 45) are 0.632 units apart, an
/// adult's about 90 mm. Only the translation readouts depend on it — the lean
/// limits and look-away distances are in millimetres — and an error of ten per
/// cent here is ten per cent there, never a wrong direction.
const MM_PER_MODEL_UNIT: f64 = 142.0;

/// The model's width across the jaw ends (points 0 and 16), for the cold
/// start's depth estimate.
const MODEL_FACE_WIDTH: f64 = FACE_3D[0][0] - FACE_3D[16][0];

/// The point whose position is reported as the head's: midway between the
/// jaw ends, by the ears, in the negated (camera-aligned) model.
///
/// The model's origin is the nose tip, which swings sideways with every turn
/// of the head; reporting it would make a pure look into a corner read as a
/// lean as well. The point between the ears is close to what the head turns
/// about.
const PIVOT: Vec3 = [0.0, -FACE_3D[0][1], -FACE_3D[0][2]];

/// Points closer to the camera than this, in model units, end a step.
const MIN_DEPTH: f64 = 0.05;

/// The identity rotation: facing the camera.
const IDENTITY: Mat3 = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

/// The pinhole camera `OpenSeeFace` assumes.
#[derive(Debug, Clone, Copy)]
pub struct Camera {
    /// Focal length in pixels: the frame width.
    focal_px: f64,
    /// The principal point: the frame's centre.
    centre: [f64; 2],
}

impl Camera {
    /// The camera for a `width` × `height` frame.
    pub fn for_frame(width: usize, height: usize) -> Self {
        let width = pixels(width);
        Self { focal_px: width, centre: [width / 2.0, pixels(height) / 2.0] }
    }
}

/// An accepted head pose.
#[derive(Debug, Clone, Copy)]
pub struct HeadPose {
    /// Model to camera rotation.
    rotation: Mat3,
    /// The model origin (nose tip) in camera space, model units.
    translation: Vec3,
}

impl HeadPose {
    /// The pose as `[yaw, pitch, roll, x, y, z]` in the overlay's convention.
    ///
    /// Degrees and millimetres: yaw positive turned to the driver's left,
    /// pitch up, roll left ear down; x left, y up, z toward the camera — the
    /// camera sits on the screen, so toward it is toward the screen. The
    /// rotation is decomposed yaw-then-pitch-then-roll about camera axes.
    pub fn to_raw(self) -> [f32; 6] {
        let rotation = &self.rotation;
        let yaw = -(rotation[0][2].atan2(rotation[2][2]));
        let pitch = rotation[1][2].clamp(-1.0, 1.0).asin();
        let roll = rotation[1][0].atan2(rotation[1][1]);
        let pivot = add(mat_vec(rotation, PIVOT), self.translation);
        [
            narrow(yaw.to_degrees()),
            narrow(pitch.to_degrees()),
            narrow(roll.to_degrees()),
            narrow(pivot[0] * MM_PER_MODEL_UNIT),
            narrow(-pivot[1] * MM_PER_MODEL_UNIT),
            narrow(-pivot[2] * MM_PER_MODEL_UNIT),
        ]
    }
}

/// The pose solver, carrying the last accepted pose as its warm start.
#[derive(Debug, Default)]
pub struct PoseSolver {
    warm: Option<(Mat3, Vec3)>,
}

/// One model point and the landmark it should land on.
#[derive(Debug, Clone, Copy)]
struct Correspondence {
    model: Vec3,
    image: [f64; 2],
    weight: f64,
}

/// One evaluation of the fit: its cost and the normal equations around it.
#[derive(Debug, Clone, Copy)]
struct Evaluation {
    /// The confidence-weighted Huber cost the solver minimises.
    cost: f64,
    /// The RMS reprojection error, in frame pixels, weighted as the fit
    /// weights each point (confidence × Huber), so one wild landmark among
    /// thirteen good ones does not condemn a frame the rest explain.
    rms_px: f64,
    /// `Jᵀ W J`.
    normal: [[f64; 6]; 6],
    /// `Jᵀ W r`.
    gradient: [f64; 6],
}

impl PoseSolver {
    /// Forgets the warm start, so the next solve starts facing the camera.
    pub fn reset(&mut self) {
        self.warm = None;
    }

    /// Fits the face model to `landmarks` seen by `camera`.
    ///
    /// `crop_scale` is frame pixels per landmark-crop pixel, which converts
    /// the error thresholds from crop scale to the frame. `None` when the
    /// solve is rejected; the warm start is then dropped too.
    pub fn solve(&mut self, landmarks: &[Landmark], camera: Camera, crop_scale: f64) -> Option<HeadPose> {
        let points: Vec<Correspondence> = CONTOUR_POINTS
            .iter()
            .filter_map(|&index| {
                let mark = landmarks.get(index)?;
                let model = FACE_3D.get(index)?;
                (mark.conf >= MIN_POINT_CONFIDENCE).then(|| Correspondence {
                    model: [-model[0], -model[1], -model[2]],
                    image: [f64::from(mark.x), f64::from(mark.y)],
                    weight: f64::from(mark.conf),
                })
            })
            .collect();
        let fitted = self.fit(&points, landmarks, camera, crop_scale.max(1e-3));
        self.warm = fitted.map(|pose| (pose.rotation, pose.translation));
        fitted
    }

    /// The damped Gauss–Newton loop and the acceptance tests.
    fn fit(
        &self,
        points: &[Correspondence],
        landmarks: &[Landmark],
        camera: Camera,
        crop_scale: f64,
    ) -> Option<HeadPose> {
        if points.len() < MIN_CONFIDENT_POINTS {
            return None;
        }
        let huber_px = HUBER_CROP_PX * crop_scale;
        let (mut rotation, mut translation, iterations) = match self.warm {
            Some((rotation, translation)) => (rotation, translation, WARM_ITERATIONS),
            None => (IDENTITY, cold_translation(points, landmarks, camera)?, COLD_ITERATIONS),
        };
        let mut current = evaluate(points, &rotation, translation, camera, huber_px)?;
        let mut damping = 1e-3;
        for _ in 0..iterations {
            let mut normal = current.normal;
            for (index, row) in normal.iter_mut().enumerate() {
                if let Some(diagonal) = row.get_mut(index) {
                    *diagonal += damping * diagonal.abs().max(1e-9);
                }
            }
            let Some(step) = solve6(normal, current.gradient.map(|value| -value)) else { break };
            let candidate_rotation = orthonormalize(&mat_mul(&rodrigues([step[0], step[1], step[2]]), &rotation));
            let candidate_translation = add(translation, [step[3], step[4], step[5]]);
            match evaluate(points, &candidate_rotation, candidate_translation, camera, huber_px) {
                Some(next) if next.cost < current.cost => {
                    let converged = norm6(&step) < 1e-10 || current.cost - next.cost < 1e-12;
                    rotation = candidate_rotation;
                    translation = candidate_translation;
                    current = next;
                    damping = (damping * 0.3).max(1e-9);
                    if converged {
                        break;
                    }
                }
                _ => {
                    damping *= 10.0;
                    if damping > 1e6 {
                        break;
                    }
                }
            }
        }
        let rms_crop_px = current.rms_px / crop_scale;
        if rms_crop_px.is_nan() || rms_crop_px > MAX_RMS_CROP_PX || translation[2] <= MIN_DEPTH {
            return None;
        }
        Some(HeadPose { rotation, translation })
    }
}

/// The cold start's translation: facing the camera, at the depth the face's
/// width implies, centred on the landmarks.
fn cold_translation(points: &[Correspondence], landmarks: &[Landmark], camera: Camera) -> Option<Vec3> {
    let (left, right) = (landmarks.first()?, landmarks.get(16)?);
    let width_px = f64::from(left.x - right.x).hypot(f64::from(left.y - right.y)).max(1.0);
    let depth = camera.focal_px * MODEL_FACE_WIDTH / width_px;
    let count = f64::from(u32::try_from(points.len()).ok()?);
    let mean_u = points.iter().map(|point| point.image[0]).sum::<f64>() / count;
    let mean_v = points.iter().map(|point| point.image[1]).sum::<f64>() / count;
    Some([
        (mean_u - camera.centre[0]) * depth / camera.focal_px,
        (mean_v - camera.centre[1]) * depth / camera.focal_px,
        depth,
    ])
}

/// The cost, error and normal equations of the fit at one pose.
///
/// The rotation is perturbed on the left — `exp([ω]×)·R` — so the derivative
/// of a rotated point `q` with respect to `ω` is `−[q]×`. `None` when a point
/// falls behind the camera, which ends a step rather than the solve.
fn evaluate(
    points: &[Correspondence],
    rotation: &Mat3,
    translation: Vec3,
    camera: Camera,
    huber_px: f64,
) -> Option<Evaluation> {
    let mut evaluation = Evaluation { cost: 0.0, rms_px: 0.0, normal: [[0.0; 6]; 6], gradient: [0.0; 6] };
    let (mut weighted_squared, mut weight_sum) = (0.0, 0.0);
    for point in points {
        let rotated = mat_vec(rotation, point.model);
        let [x, y, depth] = add(rotated, translation);
        if depth <= MIN_DEPTH {
            return None;
        }
        let inverse = 1.0 / depth;
        let focal = camera.focal_px * inverse;
        let residual = [focal * x + camera.centre[0] - point.image[0], focal * y + camera.centre[1] - point.image[1]];
        let distance = residual[0].hypot(residual[1]);
        evaluation.cost += point.weight * huber(distance, huber_px);
        let robust = if distance <= huber_px { 1.0 } else { huber_px / distance };
        let weight = point.weight * robust;
        weighted_squared += weight * distance * distance;
        weight_sum += weight;
        let skew = [[0.0, rotated[2], -rotated[1]], [-rotated[2], 0.0, rotated[0]], [rotated[1], -rotated[0], 0.0]];
        let along_u = jacobian_row([focal, 0.0, -focal * x * inverse], &skew);
        let along_v = jacobian_row([0.0, focal, -focal * y * inverse], &skew);
        accumulate(&mut evaluation, &along_u, residual[0], weight);
        accumulate(&mut evaluation, &along_v, residual[1], weight);
    }
    evaluation.rms_px = (weighted_squared / weight_sum.max(f64::EPSILON)).sqrt();
    Some(evaluation)
}

/// One image coordinate's derivative with respect to the six parameters,
/// from its derivative with respect to the camera-space point.
fn jacobian_row(by_point: Vec3, skew: &Mat3) -> [f64; 6] {
    let column = |index: usize| by_point.iter().zip(skew).map(|(scale, row)| scale * row[index]).sum::<f64>();
    [column(0), column(1), column(2), by_point[0], by_point[1], by_point[2]]
}

/// Adds one residual's weighted contribution to the normal equations.
fn accumulate(evaluation: &mut Evaluation, jacobian: &[f64; 6], residual: f64, weight: f64) {
    for ((normal_row, gradient), along) in
        evaluation.normal.iter_mut().zip(evaluation.gradient.iter_mut()).zip(jacobian)
    {
        let scaled = weight * along;
        for (cell, other) in normal_row.iter_mut().zip(jacobian) {
            *cell += scaled * other;
        }
        *gradient += scaled * residual;
    }
}

/// The Huber cost of a residual of length `distance`.
fn huber(distance: f64, threshold: f64) -> f64 {
    if distance <= threshold { 0.5 * distance * distance } else { threshold * (distance - 0.5 * threshold) }
}

/// Solves the 6×6 system `matrix · x = rhs` by elimination with partial
/// pivoting; `None` if it is singular.
fn solve6(mut matrix: [[f64; 6]; 6], mut rhs: [f64; 6]) -> Option<[f64; 6]> {
    for column in 0..6 {
        let pivot = (column..6)
            .max_by(|&first, &second| matrix[first][column].abs().total_cmp(&matrix[second][column].abs()))?;
        if matrix[pivot][column].abs() < 1e-15 {
            return None;
        }
        matrix.swap(column, pivot);
        rhs.swap(column, pivot);
        let pivot_row = matrix[column];
        let pivot_rhs = rhs[column];
        for row in column + 1..6 {
            let factor = matrix[row][column] / pivot_row[column];
            for (value, above) in matrix[row].iter_mut().zip(pivot_row).skip(column) {
                *value -= factor * above;
            }
            rhs[row] -= factor * pivot_rhs;
        }
    }
    let mut solution = [0.0; 6];
    for row in (0..6).rev() {
        let known: f64 =
            matrix[row].iter().zip(solution).skip(row + 1).map(|(coefficient, value)| coefficient * value).sum();
        solution[row] = (rhs[row] - known) / matrix[row][row];
    }
    Some(solution)
}

/// The rotation by angle `|ω|` about `ω` (Rodrigues' formula).
fn rodrigues(omega: Vec3) -> Mat3 {
    let angle = norm(omega);
    let skew_of = |axis: Vec3| [[0.0, -axis[2], axis[1]], [axis[2], 0.0, -axis[0]], [-axis[1], axis[0], 0.0]];
    if angle < 1e-12 {
        // First order: I + [ω]×, exact enough for a step this small.
        let skew = skew_of(omega);
        return [[1.0, skew[0][1], skew[0][2]], [skew[1][0], 1.0, skew[1][2]], [skew[2][0], skew[2][1], 1.0]];
    }
    let axis = [omega[0] / angle, omega[1] / angle, omega[2] / angle];
    let skew = skew_of(axis);
    let squared = mat_mul(&skew, &skew);
    let (sin, cos) = angle.sin_cos();
    let mut rotation = IDENTITY;
    for ((out_row, skew_row), squared_row) in rotation.iter_mut().zip(skew).zip(squared) {
        for ((out, linear), quadratic) in out_row.iter_mut().zip(skew_row).zip(squared_row) {
            *out += sin * linear + (1.0 - cos) * quadratic;
        }
    }
    rotation
}

/// Re-squares a rotation that rounding has nudged off orthonormal.
fn orthonormalize(rotation: &Mat3) -> Mat3 {
    let first = normalize(rotation[0]);
    let along = dot(rotation[1], first);
    let second = normalize([
        rotation[1][0] - along * first[0],
        rotation[1][1] - along * first[1],
        rotation[1][2] - along * first[2],
    ]);
    [first, second, cross(first, second)]
}

fn mat_mul(left: &Mat3, right: &Mat3) -> Mat3 {
    let mut product = [[0.0; 3]; 3];
    for (out_row, left_row) in product.iter_mut().zip(left) {
        for (column, out) in out_row.iter_mut().enumerate() {
            *out = left_row.iter().zip(right).map(|(value, right_row)| value * right_row[column]).sum();
        }
    }
    product
}

fn mat_vec(matrix: &Mat3, vector: Vec3) -> Vec3 {
    [dot(matrix[0], vector), dot(matrix[1], vector), dot(matrix[2], vector)]
}

fn dot(left: Vec3, right: Vec3) -> f64 {
    left[0] * right[0] + left[1] * right[1] + left[2] * right[2]
}

fn cross(left: Vec3, right: Vec3) -> Vec3 {
    [
        left[1] * right[2] - left[2] * right[1],
        left[2] * right[0] - left[0] * right[2],
        left[0] * right[1] - left[1] * right[0],
    ]
}

fn add(left: Vec3, right: Vec3) -> Vec3 {
    [left[0] + right[0], left[1] + right[1], left[2] + right[2]]
}

fn norm(vector: Vec3) -> f64 {
    dot(vector, vector).sqrt()
}

fn norm6(vector: &[f64; 6]) -> f64 {
    vector.iter().map(|value| value * value).sum::<f64>().sqrt()
}

fn normalize(vector: Vec3) -> Vec3 {
    let length = norm(vector).max(1e-300);
    [vector[0] / length, vector[1] / length, vector[2] / length]
}

/// A pixel count as a float.
fn pixels(count: usize) -> f64 {
    f64::from(u32::try_from(count).unwrap_or(u32::MAX))
}

/// Narrows a solved value for the rest of the pipeline.
#[expect(clippy::cast_possible_truncation, reason = "angles and millimetres are far inside f32's range")]
fn narrow(value: f64) -> f32 {
    value as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rotation_about_x(angle: f64) -> Mat3 {
        let (sin, cos) = angle.sin_cos();
        [[1.0, 0.0, 0.0], [0.0, cos, -sin], [0.0, sin, cos]]
    }

    fn rotation_about_y(angle: f64) -> Mat3 {
        let (sin, cos) = angle.sin_cos();
        [[cos, 0.0, sin], [0.0, 1.0, 0.0], [-sin, 0.0, cos]]
    }

    fn rotation_about_z(angle: f64) -> Mat3 {
        let (sin, cos) = angle.sin_cos();
        [[cos, -sin, 0.0], [sin, cos, 0.0], [0.0, 0.0, 1.0]]
    }

    /// A head rotation in the overlay's convention, built yaw, pitch, roll.
    fn head_rotation(yaw_left: f64, pitch_up: f64, roll: f64) -> Mat3 {
        let yaw_pitch = mat_mul(&rotation_about_y(-yaw_left.to_radians()), &rotation_about_x(-pitch_up.to_radians()));
        mat_mul(&yaw_pitch, &rotation_about_z(roll.to_radians()))
    }

    /// Projects model point `index` at a pose, as a perfect landmark would.
    fn project(index: usize, rotation: &Mat3, translation: Vec3, camera: Camera) -> [f64; 2] {
        let model = FACE_3D[index];
        let [x, y, depth] = add(mat_vec(rotation, [-model[0], -model[1], -model[2]]), translation);
        [camera.focal_px * x / depth + camera.centre[0], camera.focal_px * y / depth + camera.centre[1]]
    }

    #[expect(clippy::cast_possible_truncation, reason = "test pixel coordinates are small")]
    fn landmarks_at(rotation: &Mat3, translation: Vec3, camera: Camera, noise: f64) -> Vec<Landmark> {
        (0..66)
            .map(|index| {
                let [x, y] = project(index, rotation, translation, camera);
                // Alternate the sign so the noise does not cancel into a shift.
                let jitter = if index % 2 == 0 { noise } else { -noise };
                Landmark { x: (x + jitter) as f32, y: (y - jitter) as f32, conf: 0.9 }
            })
            .collect()
    }

    #[test]
    fn a_known_pose_is_recovered_from_a_cold_start() {
        let camera = Camera::for_frame(640, 480);
        let rotation = head_rotation(20.0, -10.0, 5.0);
        let translation = [0.4, -0.3, 5.0];
        let marks = landmarks_at(&rotation, translation, camera, 0.0);
        let solved = PoseSolver::default().solve(&marks, camera, 1.0).expect("a clean face solves");
        let raw = solved.to_raw();
        let expected = HeadPose { rotation, translation }.to_raw();
        for (got, want) in raw.iter().zip(expected) {
            assert!((got - want).abs() < 0.5, "{raw:?} vs {expected:?}");
        }
        assert!((raw[0] - 20.0).abs() < 0.5 && (raw[1] + 10.0).abs() < 0.5 && (raw[2] - 5.0).abs() < 0.5);
    }

    #[test]
    fn the_decomposition_reads_back_how_the_rotation_was_built() {
        let raw = HeadPose { rotation: head_rotation(-35.0, 12.0, -8.0), translation: [0.0, 0.0, 5.0] }.to_raw();
        assert!((raw[0] + 35.0).abs() < 1e-3 && (raw[1] - 12.0).abs() < 1e-3 && (raw[2] + 8.0).abs() < 1e-3, "{raw:?}");
    }

    #[test]
    fn turning_to_the_drivers_left_swings_the_nose_to_image_right() {
        // A non-mirrored camera faces the driver, so the driver's left is the
        // image's right: the nose, in front of the jaw, swings that way.
        let camera = Camera::for_frame(640, 480);
        let rotation = head_rotation(30.0, 0.0, 0.0);
        let nose = project(30, &rotation, [0.0, 0.0, 5.0], camera);
        let jaw_left = project(0, &rotation, [0.0, 0.0, 5.0], camera);
        let jaw_right = project(16, &rotation, [0.0, 0.0, 5.0], camera);
        assert!(nose[0] > f64::midpoint(jaw_left[0], jaw_right[0]));
    }

    #[test]
    fn looking_up_lifts_the_nose_against_the_jaw() {
        // The rotation is about the nose tip, so the nose base itself barely
        // moves; what changes is where it sits against the jaw ends behind it.
        let camera = Camera::for_frame(640, 480);
        let nose_below_jaw = |rotation: &Mat3| {
            let row = |index| project(index, rotation, [0.0, 0.0, 5.0], camera)[1];
            row(33) - f64::midpoint(row(0), row(16))
        };
        assert!(nose_below_jaw(&head_rotation(0.0, 20.0, 0.0)) < nose_below_jaw(&IDENTITY), "image y grows downward");
    }

    #[test]
    fn leaning_left_reads_as_positive_x() {
        let raw = HeadPose { rotation: IDENTITY, translation: [0.5, 0.0, 5.0] }.to_raw();
        assert!(raw[3] > 0.0, "camera +x is the driver's left: {raw:?}");
    }

    #[test]
    fn a_warm_start_tracks_a_small_move() {
        let camera = Camera::for_frame(640, 480);
        let mut solver = PoseSolver::default();
        let first = landmarks_at(&head_rotation(5.0, 0.0, 0.0), [0.0, 0.0, 5.0], camera, 0.0);
        solver.solve(&first, camera, 1.0).expect("first frame");
        let second = landmarks_at(&head_rotation(7.0, 1.0, 0.0), [0.05, 0.0, 5.0], camera, 0.0);
        let raw = solver.solve(&second, camera, 1.0).expect("second frame").to_raw();
        assert!((raw[0] - 7.0).abs() < 0.2 && (raw[1] - 1.0).abs() < 0.2, "{raw:?}");
    }

    #[test]
    fn too_few_confident_points_is_a_rejection() {
        let camera = Camera::for_frame(640, 480);
        let mut marks = landmarks_at(&IDENTITY, [0.0, 0.0, 5.0], camera, 0.0);
        for index in [27, 28, 29, 30, 31] {
            marks[index].conf = 0.1;
        }
        assert!(PoseSolver::default().solve(&marks, camera, 1.0).is_none());
    }

    #[test]
    fn a_face_that_no_rigid_pose_explains_is_a_rejection() {
        let camera = Camera::for_frame(640, 480);
        let marks = landmarks_at(&IDENTITY, [0.0, 0.0, 5.0], camera, 25.0);
        assert!(PoseSolver::default().solve(&marks, camera, 1.0).is_none());
    }
}
