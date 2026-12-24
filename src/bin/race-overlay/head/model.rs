// Rust guideline compliant 2026-02-16

//! The neural networks: finding the face, then its 66 landmarks, then the
//! eyes.
//!
//! The face networks are a port of `OpenSeeFace`'s `tracker.py` (BSD
//! 2-clause); the eye networks are Google's `MediaPipe` (Apache 2.0). Every
//! licence sits beside its models in `assets/models/`, with
//! `NOTICE-MediaPipe.txt` naming where each `MediaPipe` file came from. All
//! run through ONNX Runtime by way of the `ort` crate. pyke's prebuilt
//! runtime links statically, so the product stays one signed executable with
//! no `onnxruntime.dll` beside it:
//!
//! - **Detection** (`mnv3_detection_opt.onnx`) takes the whole frame squashed
//!   to 224×224 and returns a 56×56 grid of face-centre confidences and radii,
//!   plus the same grid max-pooled so a peak is a cell equal to its pool.
//!   Run only when no face is being tracked — [`decode_detections`].
//! - **Landmarks** (`lm_model3_opt.onnx` Accurate, `lm_model0_opt.onnx` Fast)
//!   take a 224×224 crop around the face and return 66 heatmaps of 28×28 with
//!   two 28×28 offset maps per point. Each point is its heatmap's peak cell
//!   refined by a logit-decoded sub-cell offset — [`decode_landmarks`], which
//!   keeps `OpenSeeFace`'s quirk that the channels it calls "x offsets" move
//!   the *row*.
//! - **Irises** (`iris_landmark.onnx`, [`IRIS_FILE`]): `MediaPipe` Iris as
//!   converted by PINTO's model zoo (entry 049, opset 11). Verified
//!   2026-10-11 by loading it and running drawn eyes through it: input
//!   `input_1`, `[1, 3, 64, 64]` float, RGB, channel-first, scaled to
//!   `[0, 1]` (a 0–255 input gives nonsense); output
//!   `output_eyes_contours_and_brows`, `[1, 213]` — 71 points of x, y, z in
//!   the crop's pixels (0–64; z a relative depth), points 0–8 the lower lid
//!   from the outer corner to the inner, 9–15 the upper lid between them,
//!   the rest the halo and the brow; and `output_iris`, `[1, 15]` — 5 points,
//!   the iris centre then its right, top, left and bottom edge, in the same
//!   pixels. Batch one only (its graph reshapes to a fixed `[1, 213]`), so
//!   each eye is a run. No score output. The crops, the mirroring and the
//!   decode are `head::iris`'s.
//! - **Face mesh** (`face_landmarker.onnx`, [`FACE_MESH_FILE`]): `MediaPipe`
//!   Face Landmarker's 478-point network as ported by `yakhyo`
//!   (`mediapipe-face-mesh-onnx`, opset 17). Input `input`,
//!   `[N, 3, 256, 256]`, RGB in `[0, 1]`; outputs `landmarks`
//!   `[N, 478, 3]` in the crop's pixels (points 468–477 the two irises,
//!   centre then four edges each) and `score` `[N, 1]`, a face-presence
//!   logit. The port does not export the landmarker's blendshape head (its
//!   README: "No blendshapes"), so `eyeLookIn/Out/Up/Down` are not on offer.
//!   The alternative iris source — `head::mesh`.
//!
//! The crop around a tracked face is the previous landmarks' box grown 10 %
//! each side horizontally and 12.5 % vertically, as `OpenSeeFace` does
//! ([`Crop::for_face`]); the face networks' input is RGB, bilinearly
//! resized, scaled to `[0, 1]` and normalised with the `ImageNet` mean and
//! deviation, laid out channel-first. The eye networks take plain `[0, 1]`.
//!
//! # Why ONNX Runtime
//!
//! The shipped `_opt` models were saved by ONNX Runtime's own optimiser,
//! which folds an activation into its convolution as the contrib op
//! `FusedConv` (domain `com.microsoft`); ONNX Runtime executes that op
//! natively, so the models load as shipped. It is also the runtime that meets
//! the plan's 12 ms landmark budget: on the development machine (2026-10-10,
//! one core, median of 200 runs) the Accurate model takes 9.8 ms where
//! `tract-onnx` took 38.7 ms. See the plan's Results.
//!
//! # One thread, no inter-op parallelism
//!
//! Every session runs with one intra-op thread and sequential execution, so
//! inference happens on the calling thread — the tracker thread — and ONNX
//! Runtime starts no thread pool of its own. That thread is the only worker
//! head tracking needs: 9.8 ms fits well inside the 33 ms between frames of a
//! 30 fps camera, so the 4.4 ms that four threads reach would buy latency no
//! one could see. The price would be a pool whose threads spin between runs
//! waiting for work, at normal priority rather than the tracker's below-normal
//! — a bad neighbour to iRacing, which stutters when its own threads miss a
//! slice. That is the stance `crate::perf` takes for every background thread,
//! and the reason the tracker's priority is the only one inference runs at.

use std::path::Path;

use anyhow::Context;
use ort::session::builder::GraphOptimizationLevel;
use ort::session::{Session, SessionOutputs};
use ort::value::TensorRef;

use super::capture::Frame;
use crate::config::HeadQuality;

/// The side of both networks' square input, in pixels.
pub const INPUT_SIZE: usize = 224;

/// The number of facial landmarks: iBUG-68 without the two inner mouth corners.
pub const LANDMARK_COUNT: usize = 66;

/// The face detector's file in `assets/models/`.
pub const DETECTOR_FILE: &str = "mnv3_detection_opt.onnx";

/// `MediaPipe` Iris's file in `assets/models/`: an eye's lids and iris from a
/// 64×64 crop of it — see `head::iris`.
pub const IRIS_FILE: &str = "iris_landmark.onnx";

/// `MediaPipe` Face Landmarker's file in `assets/models/`: 478 points of the
/// face, the irises among them, from a 256×256 crop — see `head::mesh`.
pub const FACE_MESH_FILE: &str = "face_landmarker.onnx";

/// [`INPUT_SIZE`] as a float, for coordinate arithmetic.
const INPUT_SIDE: f32 = 224.0;

/// The landmark heatmaps' side, in cells (`out_res_i` in `tracker.py`).
const HEATMAP_SIDE: usize = 28;

/// The span the heatmap cells are spread over (`out_res`): 27 gaps between
/// 28 cells.
const HEATMAP_SPAN: f32 = 27.0;

/// The crop span the heatmap maps onto (`res - 1` in `tracker.py`).
const DECODE_SPAN: f32 = 223.0;

/// The divisor applied to the offset logits (`logit_factor`).
const LOGIT_FACTOR: f32 = 16.0;

/// The detector's output grid side, in cells: a 224 input at stride 4.
const DETECT_SIDE: usize = 56;

/// Pixels of the 224×224 input per detector cell.
const DETECT_STRIDE: f32 = 4.0;

/// What the detector's radius channel is in units of, in input pixels.
const DETECT_RADIUS_UNIT: f32 = 112.0;

/// The detector's confidence threshold — `OpenSeeFace`'s default.
const DETECT_THRESHOLD: f32 = 0.6;

/// The most candidate faces taken from one detection.
///
/// One is tracked; a few more let the caller prefer the one overlapping the
/// face it last had over a passer-by or a poster.
const DETECT_MAX_FACES: usize = 4;

/// `ImageNet` channel means, red, green, blue: what every network here was
/// trained on.
pub const MEAN: [f32; 3] = [0.485, 0.456, 0.406];

/// `ImageNet` channel standard deviations.
pub const STD_DEV: [f32; 3] = [0.229, 0.224, 0.225];

/// Probabilities are clipped to this distance from 0 and 1 before the logit,
/// as `tracker.py` does, so a saturated offset stays finite.
const LOGIT_CLIP: f32 = 1e-7;

/// Threads ONNX Runtime may use inside one operator: just the caller's.
///
/// At one, ONNX Runtime creates no intra-op pool and runs every node on the
/// tracker thread, at its priority. Raising it starts a pool of normal-priority
/// threads that spin between runs — see the module docs before changing it.
const INTRA_OP_THREADS: usize = 1;

/// Threads for running independent nodes side by side: none beyond the caller.
///
/// Only consulted in parallel execution mode, which [`Network::load`] turns
/// off; set anyway so a later change to that mode cannot start a pool unseen.
const INTER_OP_THREADS: usize = 1;

/// The landmark model file for a quality preset.
pub fn landmark_file(quality: HeadQuality) -> &'static str {
    match quality {
        HeadQuality::Accurate => "lm_model3_opt.onnx",
        HeadQuality::Fast => "lm_model0_opt.onnx",
    }
}

/// One landmark: where it is in the frame, and how sure the model is.
#[derive(Debug, Clone, Copy, Default)]
pub struct Landmark {
    /// Frame pixels, right.
    pub x: f32,
    /// Frame pixels, down.
    pub y: f32,
    /// The heatmap's peak value, 0–1.
    pub conf: f32,
}

/// The 66 landmarks of one face, and their mean confidence.
#[derive(Debug, Clone, Copy)]
pub struct Landmarks {
    pub points: [Landmark; LANDMARK_COUNT],
    /// Mean confidence over all 66 points: the face's confidence.
    pub face_conf: f32,
}

impl Landmarks {
    /// Mean confidence over brows, eyes and nose bridge (points 17–47).
    pub fn upper_conf(&self) -> f32 {
        mean_conf(self.points.get(17..=47).unwrap_or_default())
    }

    /// Mean confidence over the mouth (48–65) and chin (5–11): what a hand or
    /// a bottle covers first.
    pub fn lower_conf(&self) -> f32 {
        let mouth = self.points.get(48..LANDMARK_COUNT).unwrap_or_default();
        let chin = self.points.get(5..=11).unwrap_or_default();
        mean_conf_of(mouth.iter().chain(chin))
    }

    /// The tight box around all 66 points, in frame pixels.
    pub fn bounds(&self) -> FaceBox {
        let (mut left, mut top, mut right, mut bottom) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for point in &self.points {
            left = left.min(point.x);
            top = top.min(point.y);
            right = right.max(point.x);
            bottom = bottom.max(point.y);
        }
        FaceBox { x: left, y: top, width: (right - left).max(0.0), height: (bottom - top).max(0.0) }
    }
}

/// A face's box in frame pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FaceBox {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl FaceBox {
    /// The box's area in square pixels.
    pub fn area(&self) -> f32 {
        self.width * self.height
    }

    /// Intersection over union with `other`: 0 apart, 1 identical.
    pub fn overlap(&self, other: &Self) -> f32 {
        let left = self.x.max(other.x);
        let top = self.y.max(other.y);
        let right = (self.x + self.width).min(other.x + other.width);
        let bottom = (self.y + self.height).min(other.y + other.height);
        let shared = (right - left).max(0.0) * (bottom - top).max(0.0);
        let union = self.area() + other.area() - shared;
        if union > 0.0 { shared / union } else { 0.0 }
    }
}

/// The region of the frame fed to the landmark model, in frame pixels;
/// `right` and `bottom` are exclusive.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Crop {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl Crop {
    /// `OpenSeeFace`'s crop around a face box, or `None` if it is under four
    /// pixels either way.
    ///
    /// The box grows by a truncated 10 % of its width each side and 12.5 % of
    /// its height top and bottom, and each corner is clamped into the frame
    /// the way `tracker.py`'s `clamp_to_im` does — including its quirk of
    /// adding one to the clamped row.
    pub fn for_face(face: &FaceBox, frame_width: usize, frame_height: usize) -> Option<Self> {
        let pad_x = (face.width * 0.1).trunc();
        let pad_y = (face.height * 0.125).trunc();
        let (left, top) = clamp_to_frame(face.x - pad_x, face.y - pad_y, frame_width, frame_height);
        let (right, bottom) =
            clamp_to_frame(face.x + face.width + pad_x, face.y + face.height + pad_y, frame_width, frame_height);
        let crop = Self { left, top, right, bottom };
        (crop.width() >= 4.0 && crop.height() >= 4.0).then_some(crop)
    }

    /// The whole frame, which is what the detector sees.
    pub fn whole(frame_width: usize, frame_height: usize) -> Self {
        Self { left: 0.0, top: 0.0, right: to_f32(frame_width), bottom: to_f32(frame_height) }
    }

    pub fn width(&self) -> f32 {
        self.right - self.left
    }

    pub fn height(&self) -> f32 {
        self.bottom - self.top
    }

    /// Frame pixels per network-input pixel, averaged over the two axes.
    pub fn scale(&self) -> f32 {
        f32::midpoint(self.width(), self.height()) / INPUT_SIDE
    }
}

/// `tracker.py`'s `clamp_to_im`: clamp into the frame, truncate, and add one
/// to the row.
pub(super) fn clamp_to_frame(x: f32, y: f32, frame_width: usize, frame_height: usize) -> (f32, f32) {
    let x = x.clamp(0.0, (to_f32(frame_width) - 1.0).max(0.0));
    let y = y.clamp(0.0, (to_f32(frame_height) - 1.0).max(0.0));
    (x.trunc(), (y + 1.0).trunc())
}

/// One loaded network: an ONNX Runtime session, kept for the tracker's life
/// so the runtime's arena reuses its buffers rather than allocating per run.
pub struct Network {
    session: Session,
}

/// The useful thing to print is that a network is loaded, not the session's
/// handles and metadata.
impl std::fmt::Debug for Network {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Network").finish_non_exhaustive()
    }
}

impl Network {
    /// Loads an `OpenSeeFace` model and optimises it for this machine's CPU.
    ///
    /// Every graph optimisation up to memory layout is on (level 3: constant
    /// folding, fusions, and the blocked layout the CPU's vector units prefer).
    /// The session runs on the calling thread alone; see the module docs.
    ///
    /// # Errors
    /// Returns an error if the file cannot be read or ONNX Runtime cannot
    /// build a session from it.
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let session = Session::builder()?
            .with_intra_threads(INTRA_OP_THREADS)?
            .with_inter_threads(INTER_OP_THREADS)?
            .with_parallel_execution(false)?
            .with_optimization_level(GraphOptimizationLevel::Level3)?
            .commit_from_file(path)
            .with_context(|| format!("loading {}", path.display()))?;
        Ok(Self { session })
    }

    /// Runs the network on one channel-first 3×224×224 input.
    ///
    /// The input is lent to the runtime, not copied. The outputs borrow the
    /// session, so read them (with [`output_values`]) before the next run.
    ///
    /// # Errors
    /// Returns an error if `input` is the wrong size or inference fails.
    pub fn run(&mut self, input: &[f32]) -> anyhow::Result<SessionOutputs<'_>> {
        self.run_shaped([1, 3, INPUT_SIZE, INPUT_SIZE], input)
    }

    /// Runs the network on an input of `shape` — an eye's 3×64×64 crop
    /// (`head::iris`) or the face mesh's 3×256×256 (`head::mesh`), where
    /// [`Self::run`] is the face networks'.
    ///
    /// # Errors
    /// Returns an error if `input` does not hold `shape`'s values or
    /// inference fails.
    pub fn run_shaped(&mut self, shape: [usize; 4], input: &[f32]) -> anyhow::Result<SessionOutputs<'_>> {
        // Every model here has exactly one input, so it is passed by
        // position rather than by name.
        let tensor = TensorRef::from_array_view((shape, input))?;
        Ok(self.session.run(ort::inputs![tensor])?)
    }
}

/// The `f32` contents of output `index`, in the model's declared order.
///
/// The landmark models have one output (`output`); the detector has two,
/// `output` then `maxpool`.
///
/// # Errors
/// Returns an error if the output is missing or not an `f32` tensor.
pub fn output_values<'a>(outputs: &'a SessionOutputs<'_>, index: usize) -> anyhow::Result<&'a [f32]> {
    let output = outputs
        .keys()
        .nth(index)
        .and_then(|name| outputs.get(name))
        .with_context(|| format!("the network has no output {index}"))?;
    let (_, values) = output.try_extract_tensor::<f32>()?;
    Ok(values)
}

/// The `f32` contents of the output called `name`.
///
/// # Errors
/// Returns an error if there is no such output or it is not an `f32` tensor.
pub fn output_named<'a>(outputs: &'a SessionOutputs<'_>, name: &str) -> anyhow::Result<&'a [f32]> {
    let output = outputs.get(name).with_context(|| format!("the network has no output {name}"))?;
    let (_, values) = output.try_extract_tensor::<f32>()?;
    Ok(values)
}

/// A crop at least this many times the input along both axes is averaged
/// down ([`preprocess_area`]) rather than sampled.
///
/// Bilinear sampling reads two of every `ratio` pixels, so past about two
/// and a half it is reading a sparse grid of the picture, sharp edges
/// aliased and the sensor's noise unaveraged. Only the eyes' 1080p frame
/// squeezed whole for the detector gets there (4.8 down, 8.6 across): the
/// detector at 640×480 (2.1 down) and every face crop keep the bilinear
/// resize `OpenSeeFace` was trained with.
const AREA_RESIZE_ABOVE: f32 = 2.5;

/// Fills `input` (3×224×224, channel-first) from `crop` of `frame`.
///
/// Bilinear sampling with pixel-centre alignment, as `OpenCV`'s `INTER_LINEAR`
/// resize does, then BGRA to RGB, `[0, 1]` scaling and `ImageNet` normalisation.
/// Rows or pixels outside the frame — which a valid crop never asks for —
/// read as black rather than panicking. A crop more than
/// [`AREA_RESIZE_ABOVE`] times the input both ways is area-averaged instead.
pub fn preprocess(frame: &Frame, crop: Crop, input: &mut [f32]) {
    if (crop.width() / INPUT_SIDE).min(crop.height() / INPUT_SIDE) >= AREA_RESIZE_ABOVE {
        preprocess_area(frame, crop, input);
        return;
    }
    let columns: [Tap; INPUT_SIZE] = std::array::from_fn(|index| Tap::new(index, crop.left, crop.width(), frame.width));
    let rows: [Tap; INPUT_SIZE] = std::array::from_fn(|index| Tap::new(index, crop.top, crop.height(), frame.height));
    let plane = INPUT_SIZE * INPUT_SIZE;
    let (red, rest) = input.split_at_mut(plane.min(input.len()));
    let (green, blue) = rest.split_at_mut(plane.min(rest.len()));
    let stride = frame.width * 4;
    let line = |row: usize| frame.bgra.get(row * stride..(row + 1) * stride).unwrap_or_default();
    for (row_index, row) in rows.iter().enumerate() {
        let (upper, lower) = (line(row.low), line(row.high));
        for (column_index, column) in columns.iter().enumerate() {
            let sample = |channel: usize| {
                let byte_at = |source: &[u8], at: usize| f32::from(source.get(at * 4 + channel).copied().unwrap_or(0));
                let top = lerp(byte_at(upper, column.low), byte_at(upper, column.high), column.weight);
                let bottom = lerp(byte_at(lower, column.low), byte_at(lower, column.high), column.weight);
                lerp(top, bottom, row.weight)
            };
            let index = row_index * INPUT_SIZE + column_index;
            // BGRA in memory: blue is byte 0, red byte 2.
            for (slot, (byte, channel)) in [red.get_mut(index), green.get_mut(index), blue.get_mut(index)]
                .into_iter()
                .zip([(2, 0), (1, 1), (0, 2)])
            {
                if let Some(value) = slot {
                    *value = (sample(byte) / 255.0 - MEAN[channel]) / STD_DEV[channel];
                }
            }
        }
    }
}

/// [`preprocess`] for a heavy downscale: each input pixel the mean of the
/// block of frame pixels it covers, as `OpenCV`'s `INTER_AREA` resize does
/// (to the whole pixel), in two passes — across each frame row into the
/// input's columns, then down into its rows.
fn preprocess_area(frame: &Frame, crop: Crop, input: &mut [f32]) {
    let span = |start: f32, length: f32, limit: usize, index: usize| {
        let from = to_index((start + length * to_f32(index) / INPUT_SIDE).max(0.0)).min(limit.saturating_sub(1));
        let to = to_index((start + length * to_f32(index + 1) / INPUT_SIDE).max(0.0)).min(limit);
        (from, to.max(from + 1))
    };
    let columns: Vec<(usize, usize)> =
        (0..INPUT_SIZE).map(|index| span(crop.left, crop.width(), frame.width, index)).collect();
    let rows: Vec<(usize, usize)> =
        (0..INPUT_SIZE).map(|index| span(crop.top, crop.height(), frame.height, index)).collect();
    let (first_row, end_row) = (rows.first().map_or(0, |row| row.0), rows.last().map_or(0, |row| row.1));
    // Each frame row of the crop, summed into the input's columns: RGB.
    let mut across = vec![[0.0_f32; 3]; (end_row - first_row) * INPUT_SIZE];
    let stride = frame.width * 4;
    for (line, sums) in (first_row..end_row).zip(across.chunks_exact_mut(INPUT_SIZE)) {
        let Some(pixels) = frame.bgra.get(line * stride..(line + 1) * stride) else {
            continue;
        };
        for (sum, &(from, to)) in sums.iter_mut().zip(&columns) {
            for pixel in pixels.get(from * 4..to * 4).unwrap_or_default().chunks_exact(4) {
                // BGRA in memory: red is byte 2, blue byte 0.
                sum[0] += f32::from(pixel[2]);
                sum[1] += f32::from(pixel[1]);
                sum[2] += f32::from(pixel[0]);
            }
        }
    }
    let plane = INPUT_SIZE * INPUT_SIZE;
    for (row_index, &(from, to)) in rows.iter().enumerate() {
        for (column_index, &(left, right)) in columns.iter().enumerate() {
            let mut sum = [0.0_f32; 3];
            for line in from..to {
                if let Some(cell) = across.get((line - first_row) * INPUT_SIZE + column_index) {
                    for (total, value) in sum.iter_mut().zip(cell) {
                        *total += value;
                    }
                }
            }
            let count = to_f32((to - from) * (right - left)).max(1.0);
            let index = row_index * INPUT_SIZE + column_index;
            for (channel, total) in sum.into_iter().enumerate() {
                if let Some(slot) = input.get_mut(channel * plane + index) {
                    *slot = (total / count / 255.0 - MEAN[channel]) / STD_DEV[channel];
                }
            }
        }
    }
}

/// One output pixel's two source pixels along an axis, and the blend.
#[derive(Debug, Clone, Copy)]
struct Tap {
    low: usize,
    high: usize,
    weight: f32,
}

impl Tap {
    /// The taps for output index `index` of a crop starting at `start` and
    /// `length` pixels long, in a frame `limit` pixels long.
    fn new(index: usize, start: f32, length: f32, limit: usize) -> Self {
        let last = (length - 1.0).max(0.0);
        let source = ((to_f32(index) + 0.5) * length / INPUT_SIDE - 0.5).clamp(0.0, last);
        let floor = source.floor();
        let ceiling = (floor + 1.0).min(last);
        let max_index = limit.saturating_sub(1);
        Self {
            low: to_index(start + floor).min(max_index),
            high: to_index(start + ceiling).min(max_index),
            weight: source - floor,
        }
    }
}

/// Decodes the landmark network's output for a face seen through `crop`.
///
/// For each point: the heatmap's peak cell (the first, on a tie, as numpy's
/// `argmax`), its value as the confidence, and the two offset channels at
/// that cell turned into sub-cell pixels with a scaled logit. `tracker.py`
/// names the first offset channel `x` and adds it to a coordinate it also
/// calls `x` — but that coordinate is built from the cell's *row* and the
/// crop's top and height, so it is the image row. This port says so. A point
/// that decodes to a non-finite value becomes zero, as `tracker.py` does.
pub fn decode_landmarks(output: &[f32], crop: Crop) -> Option<Landmarks> {
    let cells = HEATMAP_SIDE * HEATMAP_SIDE;
    let block = LANDMARK_COUNT * cells;
    let heatmaps = output.get(..block)?;
    let row_offsets = output.get(block..2 * block)?;
    let column_offsets = output.get(2 * block..3 * block)?;
    let scale_x = crop.width() / INPUT_SIDE;
    let scale_y = crop.height() / INPUT_SIDE;
    let mut points = [Landmark::default(); LANDMARK_COUNT];
    let channels =
        heatmaps.chunks_exact(cells).zip(row_offsets.chunks_exact(cells)).zip(column_offsets.chunks_exact(cells));
    for (point, ((heatmap, rows), columns)) in points.iter_mut().zip(channels) {
        let (peak, confidence) = argmax(heatmap);
        let row_offset = DECODE_SPAN * logit(rows.get(peak).copied().unwrap_or(0.5));
        let column_offset = DECODE_SPAN * logit(columns.get(peak).copied().unwrap_or(0.5));
        let row_cell = to_f32(peak / HEATMAP_SIDE);
        let column_cell = to_f32(peak % HEATMAP_SIDE);
        let y = crop.top + scale_y * (DECODE_SPAN * row_cell / HEATMAP_SPAN + row_offset);
        let x = crop.left + scale_x * (DECODE_SPAN * column_cell / HEATMAP_SPAN + column_offset);
        if x.is_finite() && y.is_finite() && confidence.is_finite() {
            *point = Landmark { x, y, conf: confidence };
        }
    }
    let face_conf = mean_conf(&points);
    Some(Landmarks { points, face_conf })
}

/// Decodes the detector's outputs into face boxes in frame pixels, most
/// confident first.
///
/// `scores` is the `[2, 56, 56]` output — confidence, then radius — and
/// `pooled` the max-pooled copy: a cell is a peak where it equals its pool
/// (it can never exceed it). Peaks under the threshold are dropped.
pub fn decode_detections(scores: &[f32], pooled: &[f32], frame_width: usize, frame_height: usize) -> Vec<FaceBox> {
    let cells = DETECT_SIDE * DETECT_SIDE;
    let (Some(confidence), Some(radius), Some(pooled)) =
        (scores.get(..cells), scores.get(cells..2 * cells), pooled.get(..cells))
    else {
        return Vec::new();
    };
    let mut peaks: Vec<(usize, f32)> = confidence
        .iter()
        .zip(pooled)
        .enumerate()
        .filter_map(|(index, (&score, &pool))| (score >= pool && score >= DETECT_THRESHOLD).then_some((index, score)))
        .collect();
    peaks.sort_by(|first, second| second.1.total_cmp(&first.1));
    peaks.truncate(DETECT_MAX_FACES);
    let scale_x = to_f32(frame_width) / INPUT_SIDE;
    let scale_y = to_f32(frame_height) / INPUT_SIDE;
    peaks
        .iter()
        .filter_map(|&(index, _)| {
            let reach = radius.get(index)? * DETECT_RADIUS_UNIT;
            let centre_x = to_f32(index % DETECT_SIDE) * DETECT_STRIDE;
            let centre_y = to_f32(index / DETECT_SIDE) * DETECT_STRIDE;
            Some(FaceBox {
                x: (centre_x - reach) * scale_x,
                y: (centre_y - reach) * scale_y,
                width: 2.0 * reach * scale_x,
                height: 2.0 * reach * scale_y,
            })
        })
        .collect()
}

/// The index and value of the largest element; the first on a tie.
pub(super) fn argmax(values: &[f32]) -> (usize, f32) {
    values
        .iter()
        .copied()
        .enumerate()
        .fold((0, f32::NEG_INFINITY), |best, (index, value)| if value > best.1 { (index, value) } else { best })
}

/// `tracker.py`'s `logit`: `ln(p / (1 − p)) / 16`, with `p` kept off 0 and 1.
fn logit(probability: f32) -> f32 {
    scaled_logit(probability, LOGIT_FACTOR)
}

/// `ln(p / (1 − p)) / factor`, with `p` kept off 0 and 1 as `tracker.py`
/// keeps it.
fn scaled_logit(probability: f32, factor: f32) -> f32 {
    let clipped = probability.clamp(LOGIT_CLIP, 1.0 - LOGIT_CLIP);
    (clipped / (1.0 - clipped)).ln() / factor
}

/// Mean confidence of a set of points; zero for none.
fn mean_conf(points: &[Landmark]) -> f32 {
    mean_conf_of(points.iter())
}

/// Mean confidence of the points an iterator yields; zero for none.
fn mean_conf_of<'a>(points: impl Iterator<Item = &'a Landmark>) -> f32 {
    let (sum, count) = points.fold((0.0, 0_u16), |(sum, count), point| (sum + point.conf, count.saturating_add(1)));
    if count == 0 { 0.0 } else { sum / f32::from(count) }
}

pub(super) fn lerp(from: f32, to: f32, weight: f32) -> f32 {
    from + (to - from) * weight
}

/// Fills `input` — 3 × `size` × `size`, RGB in `[0, 1]`, channel-first, as
/// the `MediaPipe` networks take it — with an affine view of `frame`.
///
/// Input point `(u, v)` is frame point `origin + along·u + down·v`, both on
/// the continuous scale where a pixel's centre sits at half past its index.
/// Each input pixel averages a `steps` × `steps` grid of bilinear samples: a
/// box filter, so a crop larger than the input averages the sensor's noise
/// rather than aliasing it. A sample off the frame reads its nearest edge.
///
/// The tracker's hottest loop after the networks — at 1080p both eye crops
/// take nine samples a pixel, the face mesh's four — so each sample is one
/// clamp, one bounds check per row pair and twelve byte reads.
pub(super) fn sample_affine(
    frame: &Frame,
    origin: [f32; 2],
    along: [f32; 2],
    down: [f32; 2],
    size: usize,
    steps: usize,
    input: &mut [f32],
) {
    let plane = size * size;
    if frame.width < 2 || frame.height < 2 || frame.bgra.len() < frame.width * frame.height * 4 {
        input.iter_mut().take(3 * plane).for_each(|value| *value = 0.0);
        return;
    }
    let steps = steps.max(1);
    let step = 1.0 / to_f32(steps);
    let share = step * step / 255.0;
    let offsets: Vec<f32> = (0..steps).map(|index| (to_f32(index) + 0.5) * step).collect();
    let stride = frame.width * 4;
    // Clamped just inside the last pixel pair, so the pixel to the right and
    // the row below always exist; at the very edge the weight on them is a
    // thousandth.
    let (last_x, last_y) = (to_f32(frame.width - 1) - 1e-3, to_f32(frame.height - 1) - 1e-3);
    // The sampler's pixel centres sit at whole coordinates.
    let start = [origin[0] - 0.5, origin[1] - 0.5];
    for row in 0..size {
        for column in 0..size {
            let mut sum = [0.0_f32; 3];
            for v in offsets.iter().map(|offset| to_f32(row) + offset) {
                let line = [start[0] + down[0] * v, start[1] + down[1] * v];
                for u in offsets.iter().map(|offset| to_f32(column) + offset) {
                    let x = (line[0] + along[0] * u).clamp(0.0, last_x);
                    let y = (line[1] + along[1] * u).clamp(0.0, last_y);
                    let (left, top) = (to_index(x), to_index(y));
                    let (across, downward) = (x - to_f32(left), y - to_f32(top));
                    let at = top * stride + left * 4;
                    let (Some(upper), Some(lower)) =
                        (pixel_pair(&frame.bgra, at), pixel_pair(&frame.bgra, at + stride))
                    else {
                        continue;
                    };
                    // BGRA in memory: red is byte 2, blue byte 0.
                    for (total, byte) in sum.iter_mut().zip([2, 1, 0]) {
                        let high = lerp(f32::from(upper[byte]), f32::from(upper[byte + 4]), across);
                        let low = lerp(f32::from(lower[byte]), f32::from(lower[byte + 4]), across);
                        *total += lerp(high, low, downward);
                    }
                }
            }
            let index = row * size + column;
            for (channel, total) in sum.into_iter().enumerate() {
                if let Some(slot) = input.get_mut(channel * plane + index) {
                    *slot = total * share;
                }
            }
        }
    }
}

/// The two BGRA pixels starting at byte `at`, if both are in `bytes`.
fn pixel_pair(bytes: &[u8], at: usize) -> Option<&[u8; 8]> {
    bytes.get(at..at + 8)?.try_into().ok()
}

/// A pixel count or index as a float.
#[expect(clippy::cast_precision_loss, reason = "frame dimensions are far inside f32's exact-integer range")]
pub(super) fn to_f32(value: usize) -> f32 {
    value as f32
}

/// A clamped, non-negative pixel coordinate as an index.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "callers pass finite coordinates already clamped inside the frame"
)]
pub(super) fn to_index(value: f32) -> usize {
    value as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_landmark_lands_on_its_peak_cell_plus_its_offset() {
        let cells = HEATMAP_SIDE * HEATMAP_SIDE;
        let mut output = vec![0.0_f32; 3 * LANDMARK_COUNT * cells];
        // Point 0 peaks at row 10, column 4, with no sub-cell offset
        // (a probability of 0.5 is a logit of zero).
        let peak = 10 * HEATMAP_SIDE + 4;
        output[peak] = 0.9;
        output[LANDMARK_COUNT * cells + peak] = 0.5;
        output[2 * LANDMARK_COUNT * cells + peak] = 0.5;
        let crop = Crop { left: 100.0, top: 50.0, right: 324.0, bottom: 274.0 };
        let landmarks = decode_landmarks(&output, crop).expect("a full output decodes");
        let point = landmarks.points[0];
        assert!((point.conf - 0.9).abs() < 1e-6);
        assert!((point.y - (50.0 + 223.0 * 10.0 / 27.0)).abs() < 1e-3, "the row channel moves y: {point:?}");
        assert!((point.x - (100.0 + 223.0 * 4.0 / 27.0)).abs() < 1e-3, "{point:?}");
    }

    #[test]
    fn the_row_offset_channel_moves_the_row() {
        let cells = HEATMAP_SIDE * HEATMAP_SIDE;
        let mut output = vec![0.0_f32; 3 * LANDMARK_COUNT * cells];
        output[0] = 1.0;
        output[LANDMARK_COUNT * cells] = 0.6;
        output[2 * LANDMARK_COUNT * cells] = 0.5;
        let crop = Crop { left: 0.0, top: 0.0, right: 224.0, bottom: 224.0 };
        let point = decode_landmarks(&output, crop).expect("decodes").points[0];
        assert!(point.y > 0.5 && point.x.abs() < 1e-4, "{point:?}");
    }

    #[test]
    fn a_short_output_is_not_decoded() {
        assert!(decode_landmarks(&[0.0; 10], Crop::whole(640, 480)).is_none());
    }

    #[test]
    fn detections_are_peaks_above_threshold_scaled_to_the_frame() {
        let cells = DETECT_SIDE * DETECT_SIDE;
        let mut scores = vec![0.0_f32; 2 * cells];
        let mut pooled = vec![1.0_f32; 2 * cells];
        let cell = 20 * DETECT_SIDE + 30;
        scores[cell] = 0.8;
        pooled[cell] = 0.8;
        scores[cells + cell] = 0.25;
        // A non-peak (below its pool) and a weak peak are both ignored.
        scores[5] = 0.9;
        scores[7] = 0.3;
        pooled[7] = 0.3;
        let faces = decode_detections(&scores, &pooled, 448, 448);
        assert_eq!(faces.len(), 1);
        let face = faces[0];
        let reach = 0.25 * 112.0;
        assert!((face.x - (30.0 * 4.0 - reach) * 2.0).abs() < 1e-3, "{face:?}");
        assert!((face.width - 2.0 * reach * 2.0).abs() < 1e-3);
    }

    #[test]
    fn the_crop_grows_and_clamps_as_tracker_py_does() {
        let crop = Crop::for_face(&FaceBox { x: 100.0, y: 80.0, width: 105.0, height: 120.0 }, 640, 480)
            .expect("a face well inside the frame crops");
        assert!((crop.left - 90.0).abs() < 1e-6, "10 % of 105, truncated, is 10: {crop:?}");
        assert!((crop.right - 215.0).abs() < 1e-6);
        assert!((crop.top - 66.0).abs() < 1e-6, "15 up, plus clamp_to_im's one: {crop:?}");
        assert!((crop.bottom - 216.0).abs() < 1e-6);
        let edge = Crop::for_face(&FaceBox { x: -20.0, y: 400.0, width: 100.0, height: 100.0 }, 640, 480)
            .expect("clamped, still large enough");
        assert!(edge.left.abs() < 1e-6 && (edge.bottom - 480.0).abs() < 1e-6, "{edge:?}");
        assert!(Crop::for_face(&FaceBox { x: 700.0, y: 10.0, width: 50.0, height: 50.0 }, 640, 480).is_none());
    }

    #[test]
    fn overlap_is_intersection_over_union() {
        let a = FaceBox { x: 0.0, y: 0.0, width: 10.0, height: 10.0 };
        let b = FaceBox { x: 5.0, y: 0.0, width: 10.0, height: 10.0 };
        assert!((a.overlap(&b) - 50.0 / 150.0).abs() < 1e-6);
        assert!(a.overlap(&FaceBox { x: 50.0, ..b }).abs() < f32::EPSILON);
    }

    #[test]
    fn preprocessing_normalises_a_flat_colour() {
        let frame = Frame::solid(64, 48, [0, 0, 255, 255]);
        let mut input = vec![0.0; 3 * INPUT_SIZE * INPUT_SIZE];
        preprocess(&frame, Crop::whole(64, 48), &mut input);
        let plane = INPUT_SIZE * INPUT_SIZE;
        let red = (1.0 - MEAN[0]) / STD_DEV[0];
        let blue = (0.0 - MEAN[2]) / STD_DEV[2];
        assert!(input[..plane].iter().all(|value| (value - red).abs() < 1e-4), "BGRA byte 2 is red");
        assert!(input[2 * plane..].iter().all(|value| (value - blue).abs() < 1e-4));
    }

    #[test]
    fn a_heavy_downscale_is_averaged_and_a_light_one_sampled() {
        // Columns alternating red and blue, one pixel each: averaged six to
        // an input pixel, every one is the same half-and-half blend; sampled
        // at a ratio of 2.2, each bilinear tap lands somewhere different
        // between a red column and a blue one.
        let mut frame = Frame::solid(1344, 1344, [0, 0, 0, 255]);
        for row in 0..1344 {
            for column in 0..1344 {
                let byte = if column % 2 == 0 { 2 } else { 0 };
                frame.bgra[(row * 1344 + column) * 4 + byte] = 255;
            }
        }
        let mut input = vec![0.0; 3 * INPUT_SIZE * INPUT_SIZE];
        preprocess(&frame, Crop::whole(1344, 1344), &mut input);
        let plane = INPUT_SIZE * INPUT_SIZE;
        let half_red = (127.5 / 255.0 - MEAN[0]) / STD_DEV[0];
        assert!(input[..plane].iter().all(|value| (value - half_red).abs() < 0.03), "every pixel half red");
        let mut sampled = vec![0.0; 3 * INPUT_SIZE * INPUT_SIZE];
        preprocess(&frame, Crop { left: 0.0, top: 0.0, right: 492.8, bottom: 492.8 }, &mut sampled);
        let spread = sampled[..plane]
            .iter()
            .fold((f32::MAX, f32::MIN), |(low, high), value| (low.min(*value), high.max(*value)));
        assert!(spread.1 - spread.0 > 0.5, "under 2.5 the resize is OpenSeeFace's bilinear: {spread:?}");
    }

    #[test]
    fn the_face_and_mouth_confidences_cover_their_point_groups() {
        let mut points = [Landmark { x: 0.0, y: 0.0, conf: 1.0 }; LANDMARK_COUNT];
        for point in &mut points[48..] {
            point.conf = 0.0;
        }
        let landmarks = Landmarks { points, face_conf: 0.0 };
        assert!((landmarks.upper_conf() - 1.0).abs() < 1e-6);
        // 18 mouth points at 0 and 7 chin points at 1.
        assert!((landmarks.lower_conf() - 7.0 / 25.0).abs() < 1e-6);
    }
}
