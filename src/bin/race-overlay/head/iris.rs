// Rust guideline compliant 2026-02-16

//! The eyes at the camera's own resolution: a square crop of each eye cut
//! from the full frame, and `MediaPipe` Iris on it.
//!
//! The first pass read a 32×32 crop with a network that answered an 8×8
//! heatmap: a ten-pixel iris became three cells. This one follows
//! `MediaPipe`'s own eye pipeline (`iris_landmark_landmarks_to_roi` and
//! `iris_landmark_cpu`), with the 66 landmarks standing in for the face
//! mesh that places the crop there:
//!
//! 1. **The crop** ([`EyeCrop`]): a square centred on the midpoint of the
//!    eye's two canthi (36 and 39, 42 and 45) as `head::canthi` holds them
//!    still — not this frame's landmarks, so the crop does not jitter with
//!    them — [`CROP_SCALE`] times their distance across, turned so the
//!    corners lie level. At 1080p an eye is 45–75 pixels corner to corner,
//!    so the crop is 100–170 and the network's 64 see it at close to native
//!    — the iris some ten pixels of the input where the first pass had three
//!    cells.
//! 2. **Resampling** ([`EyeCrop::sample_into`]): each of the 64×64 input
//!    pixels averages a k×k grid of bilinear samples, k the crop's pixels
//!    per input pixel rounded up — a box filter, so the downscale averages
//!    the sensor's noise instead of aliasing it. RGB, `[0, 1]`,
//!    channel-first, as `model` describes.
//! 3. **Mirroring**: `MediaPipe`'s network is trained on the eye on the
//!    image's left (the driver's right eye); the driver's left eye is
//!    flipped on the way in and its points flipped back on the way out, so
//!    point 0 is always the outer corner.
//! 4. **The decode** ([`EyeCrop::decode`]): the iris's centre and four
//!    edges, the lids (each the mean of the three contour points about its
//!    apex: 3–5 the lower, 11–13 the upper) and the contour's own corners
//!    (0 and 8), mapped from the crop's pixels back to the camera's. The
//!    reading — the iris against the held canthi — is `head::gaze`'s; the
//!    contour's corners are kept only to compare against (the second pass
//!    read the iris against them, and they jitter and slide toward the iris
//!    at the edges of a look).
//! 5. **The dark blob** ([`dark_centre`]): the network's iris centre is a
//!    regression on a soft crop, and on Flynn's 57-pixel eyes (2026-10-11)
//!    it moved 0.05 eye widths — under three pixels — between dots ±19°
//!    apart, where a centroid of the crop's own dark pixels moved about
//!    seven. So the crop is asked too: the darkness-weighted centroid of the
//!    pixels well under the crop's mean, near where the network put the
//!    iris, which `head::gaze` may fuse with the network's centre.
//! 6. **The light** ([`frame_light`], [`mean_light`]): the crop's mean
//!    brightness, which `head::optics` warns on and nudges the camera's
//!    exposure by — a washed-out face halves the iris's contrast.

use super::canthi::Corners;
use super::capture::Frame;
use super::gaze::EyeShape;
use super::model;

/// The side of the network's square input, in pixels.
pub const IRIS_SIZE: usize = 64;

/// The network's input for one eye: batch one, channel-first.
pub const IRIS_SHAPE: [usize; 4] = [1, 3, IRIS_SIZE, IRIS_SIZE];

/// How many values [`IRIS_SHAPE`] holds.
pub const IRIS_INPUT_LEN: usize = 3 * IRIS_SIZE * IRIS_SIZE;

/// The contour output's name.
pub const CONTOUR_OUTPUT: &str = "output_eyes_contours_and_brows";

/// The iris output's name.
pub const IRIS_OUTPUT: &str = "output_iris";

/// [`IRIS_SIZE`] as a float.
const IRIS_SIDE: f32 = 64.0;

/// The crop's side over the corners' distance: `MediaPipe`'s own eye ROI
/// (`scale_x: 2.3`, `square_long`). The network was trained on eyes framed
/// this way; a tighter crop would give the iris more pixels and the network
/// an eye it has never seen.
///
/// Wide enough for an iris at the canthus, so not widened (2026-10-11): the
/// crop reaches 1.15 eye widths either side of the corners' midpoint, and an
/// iris whose centre sits right on a canthus (0.5) reaches 0.72 with its
/// radius — 0.43 eye widths, some twenty pixels of a 45-pixel eye, to spare,
/// more than the held corners lag in a brisk turn of the head. A wider crop
/// would cost the iris pixels and frame the eye as the network never saw it.
pub const CROP_SCALE: f32 = 2.3;

/// The contour's outer and inner corners.
const OUTER: usize = 0;
const INNER: usize = 8;

/// The contour points about each lid's apex (4 the lower's, 12 the
/// upper's), averaged: three points' noise is less than one's.
const LOWER_LID: [usize; 3] = [3, 4, 5];
const UPPER_LID: [usize; 3] = [11, 12, 13];

/// Values per point in both outputs: x, y and a relative depth.
const POINT_VALUES: usize = 3;

/// The most samples a side each input pixel averages: four is a 256-pixel
/// eye crop, an eye closer than any seat puts it.
const MAX_SUPERSAMPLE: usize = 4;

/// The dark blob's threshold: a pixel of the crop darker than this share
/// of the crop's mean brightness counts toward the iris, weighted by how
/// much darker. Skin, sclera and a washed-out crop's highlights sit at or
/// above the mean; the iris and the pupil well under it.
pub const DARK_THRESHOLD: f32 = 0.6;

/// How far about the network's iris centre the dark blob is looked for, in
/// the network's iris radii: all of the iris while the network is off by
/// up to half a radius, and little of the lids and lashes beyond it.
pub const DARK_REACH: f32 = 1.5;

/// The least darkness the blob must add up to, in input pixels fully
/// black against the threshold: under it there is no blob worth the name
/// (a closed eye, a crop in shadow), and the network's centre stands.
const MIN_DARKNESS: f32 = 2.0;

/// The side, in samples, of the coarse grid [`frame_light`] reads a crop
/// with: 256 samples an eye average the light finely enough.
const LIGHT_GRID: usize = 16;

/// Where one eye's crop came from, in the camera's pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EyeCrop {
    /// The crop's centre.
    pub centre: [f32; 2],
    /// Its side.
    pub side: f32,
    /// The eye line's angle in the image, radians: the crop is turned by it
    /// so the corners lie level.
    pub angle: f32,
    /// Whether the network sees it mirrored: the driver's left eye.
    pub mirrored: bool,
}

impl EyeCrop {
    /// The crop for an eye whose corners are `first` (the image's left) and
    /// `second`, or `None` if they are under two pixels apart.
    #[must_use]
    pub fn around(first: [f32; 2], second: [f32; 2], mirrored: bool) -> Option<Self> {
        let (dx, dy) = (second[0] - first[0], second[1] - first[1]);
        let length = dx.hypot(dy);
        if !length.is_finite() || length < 2.0 {
            return None;
        }
        Some(Self {
            centre: [f32::midpoint(first[0], second[0]), f32::midpoint(first[1], second[1])],
            side: CROP_SCALE * length,
            angle: dy.atan2(dx),
            mirrored,
        })
    }

    /// A point of the network's input — `x` and `y` from 0 to 64 across it,
    /// before any mirroring — in the camera's pixels, on the same
    /// continuous scale (a pixel's centre at half past its index).
    #[must_use]
    pub fn to_frame(self, x: f32, y: f32) -> [f32; 2] {
        let x = if self.mirrored { IRIS_SIDE - x } else { x };
        let scale = self.side / IRIS_SIDE;
        let (dx, dy) = ((x - IRIS_SIDE / 2.0) * scale, (y - IRIS_SIDE / 2.0) * scale);
        let (cos, sin) = (self.angle.cos(), self.angle.sin());
        [self.centre[0] + cos * dx - sin * dy, self.centre[1] + sin * dx + cos * dy]
    }

    /// A point in the camera's pixels as a point of the network's input, on
    /// the same scale as [`Self::to_frame`] takes: its inverse.
    #[must_use]
    pub fn to_input(self, point: [f32; 2]) -> [f32; 2] {
        let scale = self.side / IRIS_SIDE;
        let (dx, dy) = (point[0] - self.centre[0], point[1] - self.centre[1]);
        let (cos, sin) = (self.angle.cos(), self.angle.sin());
        let x = (cos * dx + sin * dy) / scale + IRIS_SIDE / 2.0;
        let y = (cos * dy - sin * dx) / scale + IRIS_SIDE / 2.0;
        [if self.mirrored { IRIS_SIDE - x } else { x }, y]
    }

    /// Fills one eye's input ([`IRIS_INPUT_LEN`] values) from `frame` — see
    /// the module docs for the box filter.
    pub fn sample_into(&self, frame: &Frame, input: &mut [f32]) {
        let steps = model::to_index((self.side / IRIS_SIDE).ceil()).clamp(1, MAX_SUPERSAMPLE);
        let origin = self.to_frame(0.0, 0.0);
        let right = self.to_frame(1.0, 0.0);
        let below = self.to_frame(0.0, 1.0);
        let along = [right[0] - origin[0], right[1] - origin[1]];
        let down = [below[0] - origin[0], below[1] - origin[1]];
        model::sample_affine(frame, origin, along, down, IRIS_SIZE, steps, input);
    }

    /// The eye the network found: its contour output `contour` (71 points)
    /// and iris output `iris` (5), mapped back to the camera's pixels;
    /// `None` for an output too short or a point not finite.
    #[must_use]
    pub fn decode(&self, contour: &[f32], iris: &[f32]) -> Option<EyeShape> {
        let point = |values: &[f32], index: usize| -> Option<[f32; 2]> {
            let x = *values.get(index * POINT_VALUES)?;
            let y = *values.get(index * POINT_VALUES + 1)?;
            let mapped = self.to_frame(x, y);
            mapped.iter().all(|value| value.is_finite()).then_some(mapped)
        };
        let lid = |indices: [usize; 3]| -> Option<[f32; 2]> {
            let mut sum = [0.0_f32; 2];
            for index in indices {
                let [x, y] = point(contour, index)?;
                sum = [sum[0] + x, sum[1] + y];
            }
            Some([sum[0] / 3.0, sum[1] / 3.0])
        };
        Some(EyeShape {
            outer: point(contour, OUTER)?,
            inner: point(contour, INNER)?,
            upper: lid(UPPER_LID)?,
            lower: lid(LOWER_LID)?,
            iris: [point(iris, 0)?, point(iris, 1)?, point(iris, 2)?, point(iris, 3)?, point(iris, 4)?],
        })
    }
}

/// Cuts both eyes from `frame` around their `corners` (each eye's canthi,
/// image-left first — the held ones of `head::canthi`) into `inputs` (the
/// driver's right eye first), returning each eye's crop. An eye whose
/// corners are too close has no crop, and its input is left as it was.
pub fn cut(frame: &Frame, corners: &[Corners; 2], inputs: &mut [Vec<f32>; 2]) -> [Option<EyeCrop>; 2] {
    let mut crops = [None, None];
    for (index, ((crop, input), [first, second])) in crops.iter_mut().zip(inputs.iter_mut()).zip(corners).enumerate() {
        *crop = EyeCrop::around(*first, *second, index == 1);
        if let Some(crop) = crop {
            crop.sample_into(frame, input);
        }
    }
    crops
}

/// The iris's centre as the crop's own dark blob shows it, in the camera's
/// pixels: the darkness-weighted centroid of the input pixels darker than
/// `threshold` of the crop's mean ([`DARK_THRESHOLD`] live), within
/// [`DARK_REACH`] of the network's `radius` (camera pixels) about its
/// `centre` (camera pixels); `None` for an input of the wrong size, a
/// centre or radius not finite, or too little darkness there.
///
/// A centroid places a disc to a fraction of a pixel where a network's
/// regression on a soft 64×64 crop does not; see the module docs.
#[must_use]
pub fn dark_centre(input: &[f32], crop: &EyeCrop, centre: [f32; 2], radius: f32, threshold: f32) -> Option<[f32; 2]> {
    let plane = IRIS_SIZE * IRIS_SIZE;
    if input.len() != IRIS_INPUT_LEN {
        return None;
    }
    let light = |index: usize| (input[index] + input[plane + index] + input[2 * plane + index]) / 3.0;
    let mean = (0..plane).map(light).sum::<f32>() / model::to_f32(plane);
    let threshold = threshold * mean;
    let [x, y] = crop.to_input(centre);
    let reach = DARK_REACH * radius * IRIS_SIDE / crop.side;
    if ![x, y, reach, threshold].iter().all(|value| value.is_finite()) || reach <= 0.0 {
        return None;
    }
    let span = |middle: f32| {
        let low = model::to_index((middle - reach).floor().clamp(0.0, IRIS_SIDE));
        let high = model::to_index((middle + reach).ceil().clamp(0.0, IRIS_SIDE));
        low..high
    };
    let (mut weight, mut sum_x, mut sum_y) = (0.0_f32, 0.0_f32, 0.0_f32);
    for row in span(y) {
        let pixel_y = model::to_f32(row) + 0.5;
        for column in span(x) {
            let pixel_x = model::to_f32(column) + 0.5;
            if (pixel_x - x).hypot(pixel_y - y) > reach {
                continue;
            }
            let darkness = (threshold - light(row * IRIS_SIZE + column)).max(0.0);
            weight += darkness;
            sum_x += darkness * pixel_x;
            sum_y += darkness * pixel_y;
        }
    }
    (threshold > 0.0 && weight >= MIN_DARKNESS * threshold).then(|| crop.to_frame(sum_x / weight, sum_y / weight))
}

/// The mean brightness of a crop's values (an eye's input, or any run of
/// `[0, 1]` RGB), on the 0–255 scale a camera's bytes are on.
#[must_use]
pub fn mean_light(values: &[f32]) -> f32 {
    if values.is_empty() {
        return 0.0;
    }
    255.0 * values.iter().sum::<f32>() / model::to_f32(values.len())
}

/// The mean brightness of `crop`'s square of `frame`, 0–255: what
/// [`mean_light`] says of the eye's input, read from a coarse grid so it
/// costs nothing on frames the eyes are not read on.
#[must_use]
pub fn frame_light(frame: &Frame, crop: &EyeCrop) -> f32 {
    let cell = IRIS_SIDE / model::to_f32(LIGHT_GRID);
    let origin = crop.to_frame(0.0, 0.0);
    let right = crop.to_frame(cell, 0.0);
    let below = crop.to_frame(0.0, cell);
    let along = [right[0] - origin[0], right[1] - origin[1]];
    let down = [below[0] - origin[0], below[1] - origin[1]];
    let mut samples = [0.0_f32; 3 * LIGHT_GRID * LIGHT_GRID];
    model::sample_affine(frame, origin, along, down, LIGHT_GRID, 1, &mut samples);
    mean_light(&samples)
}

/// One eye's input as 8-bit RGB, row by row: what the eye recording saves.
/// The input is the crop's own average, so saving it and reading it back
/// (`input_from_rgb`) changes no value by more than half a step of 255.
#[must_use]
pub fn rgb_of(input: &[f32]) -> Vec<u8> {
    let plane = IRIS_SIZE * IRIS_SIZE;
    let mut rgb = Vec::with_capacity(3 * plane);
    for index in 0..plane {
        for channel in 0..3 {
            let value = input.get(channel * plane + index).copied().unwrap_or(0.0);
            rgb.push(to_byte(value));
        }
    }
    rgb
}

/// An eye's input from saved 8-bit RGB (`rgb_of`'s layout); `None` unless
/// it holds exactly one 64×64 picture.
#[must_use]
pub fn input_from_rgb(rgb: &[u8]) -> Option<Vec<f32>> {
    let plane = IRIS_SIZE * IRIS_SIZE;
    if rgb.len() != 3 * plane {
        return None;
    }
    let mut input = vec![0.0; IRIS_INPUT_LEN];
    for (index, pixel) in rgb.chunks_exact(3).enumerate() {
        for (channel, value) in pixel.iter().enumerate() {
            input[channel * plane + index] = f32::from(*value) / 255.0;
        }
    }
    Some(input)
}

/// A `[0, 1]` value as a byte, rounded.
#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "clamped to 0–255 first")]
fn to_byte(value: f32) -> u8 {
    (value * 255.0).round().clamp(0.0, 255.0) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_crop_is_mediapipes_square_round_the_corners() {
        let crop = EyeCrop::around([100.0, 100.0], [130.0, 100.0], false).expect("crops");
        let near = |a: [f32; 2], b: [f32; 2]| (a[0] - b[0]).abs() < 1e-4 && (a[1] - b[1]).abs() < 1e-4;
        assert!(near(crop.centre, [115.0, 100.0]), "{crop:?}");
        assert!((crop.side - 69.0).abs() < 1e-4, "2.3 × 30: {crop:?}");
        assert!(near(crop.to_frame(32.0, 32.0), [115.0, 100.0]), "the input's middle is the eye's");
        let [x, y] = crop.to_frame(0.0, 0.0);
        assert!((x - 80.5).abs() < 1e-4 && (y - 65.5).abs() < 1e-4, "the top-left corner: {x}, {y}");
        assert!(EyeCrop::around([5.0, 5.0], [5.5, 5.0], false).is_none(), "corners too close");
        assert!(EyeCrop::around([f32::NAN, 5.0], [50.0, 5.0], false).is_none());
    }

    #[test]
    fn a_tilted_eye_is_levelled_and_a_mirrored_one_flipped_back() {
        let tilted = EyeCrop::around([100.0, 100.0], [126.0, 115.0], false).expect("crops");
        // Along the input's x is along the eye line.
        let (a, b) = (tilted.to_frame(16.0, 32.0), tilted.to_frame(48.0, 32.0));
        assert!(((b[1] - a[1]) / (b[0] - a[0]) - 15.0 / 26.0).abs() < 1e-4, "{a:?} {b:?}");
        let plain = EyeCrop::around([100.0, 100.0], [130.0, 100.0], false).expect("crops");
        let mirrored = EyeCrop { mirrored: true, ..plain };
        assert!(
            mirrored.to_frame(8.0, 32.0)[0] > plain.to_frame(8.0, 32.0)[0],
            "the input's left is the frame's right"
        );
        let (middle, plain_middle) = (mirrored.to_frame(32.0, 32.0), plain.to_frame(32.0, 32.0));
        assert!((middle[0] - plain_middle[0]).abs() < 1e-4 && (middle[1] - plain_middle[1]).abs() < 1e-4);
    }

    #[test]
    fn the_input_is_rgb_channel_first_and_box_filtered() {
        // Dark on the left half of the frame, red on the right.
        let mut frame = Frame::solid(640, 480, [0, 0, 0, 255]);
        for row in 0..480 {
            for column in 320..640 {
                frame.bgra[(row * 640 + column) * 4 + 2] = 255;
            }
        }
        // An eye 64 pixels wide whose middle sits on the boundary: the crop
        // spans 147 pixels, so each input pixel averages a 3×3 grid.
        let crop = EyeCrop::around([288.0, 240.0], [352.0, 240.0], false).expect("crops");
        let mut input = vec![0.0; IRIS_INPUT_LEN];
        crop.sample_into(&frame, &mut input);
        let plane = IRIS_SIZE * IRIS_SIZE;
        assert!(input[..IRIS_SIZE].iter().take(8).all(|value| value.abs() < 1e-6), "the left is dark");
        assert!(input[IRIS_SIZE - 8..IRIS_SIZE].iter().all(|value| (value - 1.0).abs() < 1e-6), "the right is red");
        assert!(input[plane..2 * plane].iter().all(|value| value.abs() < 1e-6), "no green anywhere");
        // Saving and loading changes nothing beyond a rounding step.
        let back = input_from_rgb(&rgb_of(&input)).expect("a 64×64 picture");
        assert!(back.iter().zip(&input).all(|(a, b)| (a - b).abs() <= 0.5 / 255.0 + 1e-6));
        assert!(input_from_rgb(&[0; 10]).is_none());
    }

    #[test]
    fn the_decode_maps_the_networks_points_back_to_the_frame() {
        let crop = EyeCrop::around([100.0, 100.0], [164.0, 100.0], true).expect("crops");
        let mut contour = vec![0.0_f32; 71 * 3];
        let set = |values: &mut Vec<f32>, index: usize, x: f32, y: f32| {
            values[index * 3] = x;
            values[index * 3 + 1] = y;
        };
        set(&mut contour, OUTER, 12.0, 32.0);
        set(&mut contour, INNER, 52.0, 32.0);
        for (index, x) in UPPER_LID.iter().zip([30.0, 32.0, 34.0]) {
            set(&mut contour, *index, x, 26.0);
        }
        for (index, x) in LOWER_LID.iter().zip([30.0, 32.0, 34.0]) {
            set(&mut contour, *index, x, 38.0);
        }
        let mut iris = vec![0.0_f32; 15];
        for (index, (x, y)) in
            [(34.0, 32.0), (40.0, 32.0), (34.0, 26.0), (28.0, 32.0), (34.0, 38.0)].into_iter().enumerate()
        {
            set(&mut iris, index, x, y);
        }
        let shape = crop.decode(&contour, &iris).expect("decodes");
        // Mirrored: the network's left (its outer corner) is the frame's
        // right, where the driver's left eye's outer corner is.
        assert!(shape.outer[0] > shape.inner[0], "{shape:?}");
        let scale = crop.side / 64.0;
        let fitted = shape.iris_fit().expect("a round iris");
        assert!((fitted.radius - 6.0 * scale).abs() < 1e-2 && (fitted.round - 1.0).abs() < 1e-4, "{fitted:?}");
        assert!((fitted.centre[0] - (132.0 - 2.0 * scale)).abs() < 1e-2, "two input pixels toward the nose: {shape:?}");
        let reading = shape.contour_reading().expect("reads");
        assert!(reading.across < 0.0 && reading.down.abs() < 1e-4, "{reading:?}");
        assert!((reading.open - 12.0 / 40.0).abs() < 1e-4);
        assert!(crop.decode(&contour[..10], &iris).is_none(), "a short output");
    }

    #[test]
    fn both_eyes_are_cut_from_their_corners() {
        let frame = Frame::solid(640, 480, [128, 128, 128, 255]);
        let corners = [[[250.0, 200.0], [280.0, 200.0]], [[330.0, 200.0], [360.0, 200.0]]];
        let mut inputs = [vec![0.0; IRIS_INPUT_LEN], vec![0.0; IRIS_INPUT_LEN]];
        let [right, left] = cut(&frame, &corners, &mut inputs);
        let (right, left) = (right.expect("the right eye"), left.expect("the left eye"));
        assert!(!right.mirrored && left.mirrored);
        assert!((right.centre[0] - 265.0).abs() < 1e-4 && (left.centre[0] - 345.0).abs() < 1e-4);
        assert!(inputs.iter().all(|input| input.iter().all(|value| (value - 128.0 / 255.0).abs() < 1e-5)));
    }

    /// A 64×64 picture of a drawn eye — skin, sclera, an iris at `iris_x`,
    /// a dark lid line — as the network's input.
    fn drawn_eye(iris_x: f32) -> Vec<f32> {
        let mut rgb = Vec::with_capacity(3 * IRIS_SIZE * IRIS_SIZE);
        for row in 0..IRIS_SIZE {
            for column in 0..IRIS_SIZE {
                let (x, y) = (model::to_f32(column) + 0.5, model::to_f32(row) + 0.5);
                let eye = ((x - 32.0) / 13.0).powi(2) + ((y - 32.0) / 5.0).powi(2);
                let lid = ((x - 32.0) / 14.2).powi(2) + ((y - 32.0) / 6.2).powi(2);
                let iris = (x - iris_x).hypot(y - 32.0);
                let colour: [u8; 3] = if eye <= 1.0 && iris < 2.7 {
                    [13, 13, 13]
                } else if eye <= 1.0 && iris < 6.0 {
                    [89, 64, 46]
                } else if eye <= 1.0 {
                    [237, 235, 230]
                } else if lid <= 1.0 {
                    [64, 46, 38]
                } else {
                    [204, 158, 133]
                };
                rgb.extend(colour);
            }
        }
        input_from_rgb(&rgb).expect("64×64")
    }

    /// The real network on drawn eyes, as the probe that verified its
    /// layout did (2026-10-11): the iris centre follows a drawn iris across
    /// the eye, the corners land on the drawing's, and a mirrored crop reads
    /// the same eye the same way. Needs `assets/models`; run with
    /// `--ignored`.
    ///
    /// Measured then: a drawn iris at 26, 32 and 38 pixels read 27.96, 32.27
    /// and 37.19 — the network pulls a crude drawing toward the middle by a
    /// fifth, which the fit's eyeball radius takes up.
    #[test]
    #[ignore = "loads MediaPipe Iris from assets/models"]
    fn the_network_follows_a_drawn_iris() {
        let folder = crate::ui::find_asset_dir("models").expect("assets/models");
        let mut network = model::Network::load(&folder.join(model::IRIS_FILE)).expect("MediaPipe Iris loads");
        let crop = EyeCrop { centre: [32.0, 32.0], side: 64.0, angle: 0.0, mirrored: false };
        let mut across = Vec::new();
        for iris_x in [26.0, 32.0, 38.0] {
            let input = drawn_eye(iris_x);
            let outputs = network.run_shaped(IRIS_SHAPE, &input).expect("runs");
            let contour = model::output_named(&outputs, CONTOUR_OUTPUT).expect("contour");
            let iris = model::output_named(&outputs, IRIS_OUTPUT).expect("iris");
            assert_eq!((contour.len(), iris.len()), (213, 15));
            let shape = crop.decode(contour, iris).expect("decodes");
            assert!((shape.iris[0][0] - iris_x).abs() < 2.5, "drawn at {iris_x}: {shape:?}");
            assert!(shape.outer[0] < 24.0 && shape.inner[0] > 40.0, "the corners at the drawing's ends: {shape:?}");
            let reading = shape.contour_reading().expect("reads");
            assert!(reading.score > 0.5 && reading.open > 0.2, "{reading:?}");
            across.push(reading.across);
        }
        assert!(across[0] < across[1] && across[1] < across[2], "{across:?}");
    }
}
