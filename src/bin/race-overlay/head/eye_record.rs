// Rust guideline compliant 2026-02-16

//! Recording the eyes while the driver follows the dots, and the offline
//! evaluator that scores each way of reading them on the recording.
//!
//! # Recording
//!
//! **On by default for this tuning period** (the third pass, 2026-10-11):
//! every *Follow the dot* capture is recorded unless the driver switches it
//! off on the Check step, which says so plainly — "Saving your eye crops for
//! tuning — delete %APPDATA%\race\eye-recordings when done". The shipping
//! default returns to off once the reading is settled
//! (`head::control::RECORD_EYES_BY_DEFAULT`). `--head-record-eyes=<dir>`
//! records into a folder of the driver's choosing. Only while a capture is
//! running: a [`Recorder`] makes a new session folder inside the chosen one
//! (`<dir>\<date>-<time>\`) and writes, per frame:
//!
//! - the two 64×64 eye crops exactly as `MediaPipe` Iris saw them, as PNG
//!   (`crops\000123-right.png`, `-left.png`) — never a full frame, never
//!   the face;
//! - a line of `index.csv`: the dot (which, where, how long it had been
//!   shown), the centred head pose, each crop's placement, the canthi held
//!   still as the live reading used them (`head::canthi`), both networks'
//!   eye shapes in camera pixels — all five iris points, the lids and the
//!   network's own corners; the face mesh's too while it runs — and the 66
//!   landmarks with their confidences, from which the held canthi can be
//!   worked out again with any smoothing.
//!
//! Nothing is written anywhere else, nothing leaves the machine, and the
//! folder is the driver's to delete. The writing happens on a thread of its
//! own, so a slow disk never delays the tracker.
//!
//! # Evaluating
//!
//! `--head-eval-eyes=<dir>` ([`evaluate`]) takes a session folder (or the
//! newest session inside the folder given), runs `MediaPipe` Iris afresh on
//! every saved crop — so a change to the decode or the reading is measured
//! without asking the driver to look at dots again — and scores every way
//! of reading the eyes in [`VARIANTS`]: the second pass's frame (the
//! network's centre against its own corners), this frame's landmark canthi,
//! the held canthi (the live frame) in the image's axes and along the eye
//! line, held more slowly, held and filtered, and the held canthi with the
//! lids, the iris's ellipse and both as cues to the fit; the live reading
//! with the iris centre fused with (and replaced by) the crop's own dark
//! blob (`iris::dark_centre`), under the live threshold and a looser one;
//! and the face mesh in its own frame and in the held one. For each it fits
//! the eyeball model on the held second of every dot and prints the
//! leave-one-dot-out miss in degrees, every dot's miss, the miss across
//! alone in half-screens (the rough lean's measure), the frame-to-frame
//! noise, what the readings themselves did — how far they moved from the
//! left dots to the right, in eye widths and in iris pixels, and from the
//! top to the bottom, and how much they wandered within a dot: the numbers
//! that showed the second pass's frame failing — and which lean the fit
//! qualifies for. First it says what the camera gave the eyes
//! (`head::optics`): their width, the iris's radius, what one pixel is
//! worth in degrees, and how the crops were lit. The verdict names the
//! variant with the smallest miss, against the plan's 2.5°, the one with
//! the smallest miss across, and the lean — precise, rough or none — the
//! recording qualifies for as read live.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread::JoinHandle;

use anyhow::Context;

use super::canthi::{CANTHI, CanthusSmoother, Corners, SETTLE_SECS};
use super::gaze::{DARK_SHARE, EyeReading, EyeShape, Gaze, GazeFrame, Map, ScreenPoint};
use super::gaze_fit::{self, DOT_HOLD, DOT_SETTLE, DOTS, Features, Fit, HeadHold, LIVE_FEATURES, Look, Row};
use super::iris::{self, EyeCrop, IRIS_SIZE};
use super::model::{self, LANDMARK_COUNT, Landmark, Network};
use crate::config::{GAZE_FIT_VERSION, GazeTarget, IrisSource};

/// The index's name in a session folder.
const INDEX_FILE: &str = "index.csv";

/// The crops' folder in a session folder.
const CROPS_DIR: &str = "crops";

/// The two eyes' names in file names and columns, the driver's right first.
const EYE_NAMES: [&str; 2] = ["right", "left"];

/// The columns of one eye shape, after its prefix.
const SHAPE_COLUMNS: [&str; 18] = [
    "outer_x", "outer_y", "inner_x", "inner_y", "upper_x", "upper_y", "lower_x", "lower_y", "iris0_x", "iris0_y",
    "iris1_x", "iris1_y", "iris2_x", "iris2_y", "iris3_x", "iris3_y", "iris4_x", "iris4_y",
];

/// The columns of one eye's held canthi, after its prefix: the corner on
/// the image's left, then the right.
const CANTHUS_COLUMNS: [&str; 4] = ["first_x", "first_y", "second_x", "second_y"];

/// The median absolute deviation of a normal distribution, in standard
/// deviations.
const MAD_TO_SIGMA: f64 = 1.4826;

/// Two misses closer than this, in degrees, are level: the leave-one-out
/// check itself moves by about this much between recordings of one driver.
const LEVEL_DEG: f32 = 0.05;

/// The slower hold the evaluator tries beside the live one, in seconds:
/// long against a dot's 2.2 s, so a canthus the landmarks slid toward the
/// iris during a look would barely follow it.
const SLOW_SETTLE_SECS: f32 = 4.0;

/// The dead zone a recording is judged against for the precise lean: the
/// default, the middle third.
const DEAD_ZONE: f32 = 1.0 / 3.0;

/// The fused variants' share of the dark blob in the iris centre: half,
/// the network's centre and the blob's weighed equally, neither known to be
/// the better before a recording says.
const DARK_FUSED: f32 = 0.5;

/// A looser dark-blob threshold than the live [`iris::DARK_THRESHOLD`],
/// as a share of the crop's mean: on Flynn's washed-out crops (2026-10-11)
/// the darkest 30 pixels averaged 0.61 of the mean, so under 0.6 the blob
/// was found on fewer than a third of them.
const LOOSE_DARK: f32 = 0.8;

/// One frame of a dot, as the tracker hands it to the recorder.
#[derive(Debug, Clone)]
pub struct RecordFrame {
    /// The dot capture's serial: a dot redone is a new capture.
    pub capture: u32,
    /// Which of `gaze_fit::DOTS`.
    pub dot: usize,
    /// Where the dot was on the screen.
    pub at: ScreenPoint,
    /// How long the dot had been shown, in milliseconds.
    pub since_dot_ms: u64,
    /// The tracker's clock, in milliseconds.
    pub ms: u64,
    /// The centred head pose, `[yaw, pitch, roll, x, y, z]`.
    pub pose: [f32; 6],
    /// The camera frame's width and height.
    pub frame_size: [usize; 2],
    /// Each eye's crop and its 64×64 RGB picture, the driver's right first.
    pub crops: [Option<(EyeCrop, Vec<u8>)>; 2],
    /// What `MediaPipe` Iris found in them, live.
    pub iris: [Option<EyeShape>; 2],
    /// What the face mesh found, and its face-presence probability; `None`
    /// when it did not run.
    pub mesh: Option<([Option<EyeShape>; 2], f32)>,
    /// Each eye's canthi as the live reading held them.
    pub canthi: [Corners; 2],
    /// The 66 landmarks, in camera pixels, with their confidences.
    pub landmarks: Vec<[f32; 3]>,
}

/// The writer of one recording session.
#[derive(Debug)]
pub struct Recorder {
    sender: Option<mpsc::Sender<RecordFrame>>,
    worker: Option<JoinHandle<()>>,
    session: PathBuf,
}

impl Recorder {
    /// Starts a session in a new folder inside `dir`, named for the time.
    ///
    /// # Errors
    /// Returns an error if the folders or the index cannot be created.
    pub fn start(dir: &Path) -> anyhow::Result<Self> {
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S").to_string();
        let mut session = dir.join(&stamp);
        let mut suffix = 1;
        while session.exists() {
            suffix += 1;
            session = dir.join(format!("{stamp}-{suffix}"));
        }
        std::fs::create_dir_all(session.join(CROPS_DIR))
            .with_context(|| format!("creating {}", session.join(CROPS_DIR).display()))?;
        let index_path = session.join(INDEX_FILE);
        let mut index = std::io::BufWriter::new(
            std::fs::File::create(&index_path).with_context(|| format!("creating {}", index_path.display()))?,
        );
        index.write_all(header().as_bytes())?;
        index.flush()?;
        let (sender, receiver) = mpsc::channel::<RecordFrame>();
        let folder = session.clone();
        let worker = std::thread::Builder::new()
            .name("head-eye-record".to_owned())
            .spawn(move || write_frames(&folder, index, &receiver))
            .context("starting the eye recording's writer")?;
        Ok(Self { sender: Some(sender), worker: Some(worker), session })
    }

    /// The session's folder.
    #[must_use]
    pub fn session(&self) -> &Path {
        &self.session
    }

    /// Queues `frame` for writing; a writer that has stopped drops it.
    pub fn record(&self, frame: RecordFrame) {
        if let Some(sender) = &self.sender {
            let _ = sender.send(frame);
        }
    }
}

impl Drop for Recorder {
    /// Lets the writer finish what is queued, so a session ends whole.
    fn drop(&mut self) {
        self.sender = None;
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// The writer thread: each frame's crops and its index line, until the
/// recorder is dropped.
fn write_frames(folder: &Path, mut index: std::io::BufWriter<std::fs::File>, frames: &mpsc::Receiver<RecordFrame>) {
    let mut number: u64 = 0;
    while let Ok(frame) = frames.recv() {
        number += 1;
        let mut names = [String::new(), String::new()];
        for ((name, crop), eye) in names.iter_mut().zip(&frame.crops).zip(EYE_NAMES) {
            let Some((_, rgb)) = crop else {
                continue;
            };
            let file = format!("{CROPS_DIR}/{number:06}-{eye}.png");
            if write_png(&folder.join(&file), rgb).is_ok() {
                *name = file;
            }
        }
        let line = line(number, &frame, &names);
        if index.write_all(line.as_bytes()).and_then(|()| index.flush()).is_err() {
            return;
        }
    }
}

/// Writes a 64×64 RGB picture as a PNG.
fn write_png(path: &Path, rgb: &[u8]) -> anyhow::Result<()> {
    let file = std::fs::File::create(path)?;
    let side = u32::try_from(IRIS_SIZE)?;
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), side, side);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header()?.write_image_data(rgb)?;
    Ok(())
}

/// Reads a 64×64 RGB PNG back.
fn read_png(path: &Path) -> anyhow::Result<Vec<u8>> {
    let decoder = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(path)?));
    let mut reader = decoder.read_info()?;
    let mut buffer = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buffer)?;
    anyhow::ensure!(
        info.color_type == png::ColorType::Rgb && info.width == 64 && info.height == 64,
        "{} is not a 64×64 RGB eye crop",
        path.display()
    );
    buffer.truncate(info.buffer_size());
    Ok(buffer)
}

/// The index's first line.
fn header() -> String {
    let mut columns: Vec<String> = [
        "frame",
        "capture",
        "dot",
        "dot_x",
        "dot_y",
        "since_dot_ms",
        "ms",
        "yaw",
        "pitch",
        "roll",
        "x_mm",
        "y_mm",
        "z_mm",
        "frame_w",
        "frame_h",
    ]
    .iter()
    .map(|name| (*name).to_owned())
    .collect();
    for prefix in ["r", "l"] {
        for name in ["crop", "cx", "cy", "side", "angle", "mirrored"] {
            columns.push(format!("{prefix}_{name}"));
        }
    }
    for prefix in ["cr", "cl"] {
        columns.extend(CANTHUS_COLUMNS.iter().map(|name| format!("{prefix}_{name}")));
    }
    for prefix in ["ir", "il"] {
        columns.extend(SHAPE_COLUMNS.iter().map(|name| format!("{prefix}_{name}")));
    }
    columns.push("mesh_score".to_owned());
    for prefix in ["mr", "ml"] {
        columns.extend(SHAPE_COLUMNS.iter().map(|name| format!("{prefix}_{name}")));
    }
    for point in 0..LANDMARK_COUNT {
        columns.push(format!("p{point}_x"));
        columns.push(format!("p{point}_y"));
        columns.push(format!("p{point}_c"));
    }
    columns.join(",") + "\n"
}

/// One frame's index line; `crops` are the saved crops' file names (empty
/// where none was saved).
fn line(number: u64, frame: &RecordFrame, crops: &[String; 2]) -> String {
    let mut out = String::new();
    let [yaw, pitch, roll, x, y, z] = frame.pose;
    let _ = write!(
        out,
        "{number},{},{},{:.4},{:.4},{},{},{yaw:.3},{pitch:.3},{roll:.3},{x:.2},{y:.2},{z:.2},{},{}",
        frame.capture,
        frame.dot,
        frame.at[0],
        frame.at[1],
        frame.since_dot_ms,
        frame.ms,
        frame.frame_size[0],
        frame.frame_size[1]
    );
    for (crop, name) in frame.crops.iter().zip(crops) {
        match crop {
            Some((crop, _)) if !name.is_empty() => {
                let _ = write!(
                    out,
                    ",{name},{:.3},{:.3},{:.3},{:.6},{}",
                    crop.centre[0],
                    crop.centre[1],
                    crop.side,
                    crop.angle,
                    u8::from(crop.mirrored)
                );
            }
            _ => out.push_str(",,,,,,"),
        }
    }
    for [first, second] in frame.canthi {
        let _ = write!(out, ",{:.3},{:.3},{:.3},{:.3}", first[0], first[1], second[0], second[1]);
    }
    for shape in frame.iris {
        shape_cells(&mut out, shape.as_ref());
    }
    if let Some((shapes, score)) = &frame.mesh {
        let _ = write!(out, ",{score:.4}");
        for shape in shapes {
            shape_cells(&mut out, shape.as_ref());
        }
    } else {
        out.push(',');
        shape_cells(&mut out, None);
        shape_cells(&mut out, None);
    }
    for index in 0..LANDMARK_COUNT {
        match frame.landmarks.get(index) {
            Some([x, y, conf]) => {
                let _ = write!(out, ",{x:.2},{y:.2},{conf:.3}");
            }
            None => out.push_str(",,,"),
        }
    }
    out.push('\n');
    out
}

/// One eye shape's cells, empty where there is none.
fn shape_cells(out: &mut String, shape: Option<&EyeShape>) {
    let Some(shape) = shape else {
        out.push_str(&",".repeat(SHAPE_COLUMNS.len()));
        return;
    };
    for value in shape_values(shape) {
        let _ = write!(out, ",{value:.3}");
    }
}

/// A shape's numbers in [`SHAPE_COLUMNS`]' order.
fn shape_values(shape: &EyeShape) -> [f32; 18] {
    let mut values = [0.0; 18];
    for (slot, value) in values.iter_mut().zip(
        [shape.outer, shape.inner, shape.upper, shape.lower].iter().chain(&shape.iris).flat_map(|point| point.iter()),
    ) {
        *slot = *value;
    }
    values
}

/// A recorded index line, read back by column name.
struct IndexLine<'a> {
    columns: &'a BTreeMap<String, usize>,
    cells: Vec<&'a str>,
}

impl IndexLine<'_> {
    fn text(&self, name: &str) -> Option<&str> {
        self.columns.get(name).and_then(|index| self.cells.get(*index)).copied().filter(|cell| !cell.is_empty())
    }

    fn number(&self, name: &str) -> Option<f32> {
        self.text(name)?.parse().ok()
    }

    fn point(&self, prefix: &str, x: &str, y: &str) -> Option<[f32; 2]> {
        Some([self.number(&format!("{prefix}_{x}"))?, self.number(&format!("{prefix}_{y}"))?])
    }

    fn shape(&self, prefix: &str) -> Option<EyeShape> {
        let iris = |index: usize| self.point(prefix, &format!("iris{index}_x"), &format!("iris{index}_y"));
        Some(EyeShape {
            outer: self.point(prefix, "outer_x", "outer_y")?,
            inner: self.point(prefix, "inner_x", "inner_y")?,
            upper: self.point(prefix, "upper_x", "upper_y")?,
            lower: self.point(prefix, "lower_x", "lower_y")?,
            iris: [iris(0)?, iris(1)?, iris(2)?, iris(3)?, iris(4)?],
        })
    }

    fn canthi(&self, prefix: &str) -> Option<Corners> {
        Some([self.point(prefix, "first_x", "first_y")?, self.point(prefix, "second_x", "second_y")?])
    }

    fn landmarks(&self) -> Option<[Landmark; LANDMARK_COUNT]> {
        let mut points = [Landmark { x: 0.0, y: 0.0, conf: 0.0 }; LANDMARK_COUNT];
        for (index, point) in points.iter_mut().enumerate() {
            *point = Landmark {
                x: self.number(&format!("p{index}_x"))?,
                y: self.number(&format!("p{index}_y"))?,
                conf: self.number(&format!("p{index}_c"))?,
            };
        }
        Some(points)
    }

    fn crop(&self, prefix: &str) -> Option<(EyeCrop, &str)> {
        let crop = EyeCrop {
            centre: [self.number(&format!("{prefix}_cx"))?, self.number(&format!("{prefix}_cy"))?],
            side: self.number(&format!("{prefix}_side"))?,
            angle: self.number(&format!("{prefix}_angle"))?,
            mirrored: self.text(&format!("{prefix}_mirrored"))? == "1",
        };
        Some((crop, self.text(&format!("{prefix}_crop"))?))
    }
}

/// One frame as the evaluator uses it.
#[derive(Debug, Clone)]
struct Recorded {
    capture: u32,
    dot: usize,
    at: ScreenPoint,
    since_dot_ms: u64,
    ms: u64,
    pose: [f32; 6],
    /// Each source's eye shapes: `MediaPipe` Iris re-run on the crops, the
    /// face mesh as recorded.
    iris: [Option<EyeShape>; 2],
    mesh: [Option<EyeShape>; 2],
    /// Each eye's crop as the camera saw it: its own dark blob's centre
    /// (`iris::dark_centre`, about the re-run's iris), its mean light
    /// (0–255) and the eye's width corner to corner, in camera pixels.
    crops: [Option<CropSeen>; 2],
    /// `MediaPipe` Iris as it ran live, to check the re-run against.
    iris_live: [Option<EyeShape>; 2],
    /// The canthi as the live reading held them.
    canthi_live: Option<[Corners; 2]>,
    /// The 66 landmarks, for working the held canthi out again.
    landmarks: Option<[Landmark; LANDMARK_COUNT]>,
}

/// What a saved crop says beside the network: see [`Recorded::crops`].
#[derive(Debug, Clone, Copy, PartialEq)]
struct CropSeen {
    /// The dark blob's centre under the live threshold
    /// ([`iris::DARK_THRESHOLD`]), then under [`LOOSE_DARK`].
    dark: [Option<[f32; 2]>; 2],
    light: f32,
    eye_px: f32,
}

/// How a variant uses the crop's own dark blob.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Dark {
    /// Whether the blob is the one under [`LOOSE_DARK`] rather than the
    /// live threshold.
    loose: bool,
    /// How far the iris centre moves toward it, 0–1
    /// (`gaze::EyeShape::reading_toward`).
    share: f32,
}

/// The network's iris centre alone.
const NO_DARK: Dark = Dark { loose: false, share: 0.0 };

/// What a reading is taken against.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Against {
    /// The eye network's own corners, with its own iris centre: the second
    /// pass.
    Contour,
    /// This frame's landmark canthi.
    Raw,
    /// The canthi held with this time constant, in seconds, in the image's
    /// axes: the live reading at [`SETTLE_SECS`].
    Held(f32),
    /// The same, along the eye line and across it.
    EyeLine(f32),
    /// The same with a One Euro filter on the corners as well.
    Filtered(f32),
}

/// One way of reading the eyes, scored by the evaluator.
#[derive(Debug, Clone, Copy)]
struct Variant {
    name: &'static str,
    source: IrisSource,
    against: Against,
    features: Features,
    dark: Dark,
}

impl Variant {
    /// Whether this is how the tracker reads the eyes by default.
    fn is_live(&self) -> bool {
        self.source == IrisSource::Iris
            && self.against == Against::Held(SETTLE_SECS)
            && self.features == LIVE_FEATURES
            && !self.dark.loose
            && (self.dark.share - DARK_SHARE).abs() < f32::EPSILON
    }
}

/// The ways of reading the eyes the evaluator scores — see the module docs.
const VARIANTS: [Variant; 15] = [
    Variant {
        name: "second pass: the network's centre against its own corners",
        source: IrisSource::Iris,
        against: Against::Contour,
        features: Features::NONE,
        dark: NO_DARK,
    },
    Variant {
        name: "this frame's landmark canthi",
        source: IrisSource::Iris,
        against: Against::Raw,
        features: Features::NONE,
        dark: NO_DARK,
    },
    Variant {
        name: "held canthi",
        source: IrisSource::Iris,
        against: Against::Held(SETTLE_SECS),
        features: Features::NONE,
        dark: NO_DARK,
    },
    Variant {
        name: "held canthi, along the eye line",
        source: IrisSource::Iris,
        against: Against::EyeLine(SETTLE_SECS),
        features: Features::NONE,
        dark: NO_DARK,
    },
    Variant {
        name: "canthi held over 4 s",
        source: IrisSource::Iris,
        against: Against::Held(SLOW_SETTLE_SECS),
        features: Features::NONE,
        dark: NO_DARK,
    },
    Variant {
        name: "held canthi, One Euro on them too",
        source: IrisSource::Iris,
        against: Against::Filtered(SETTLE_SECS),
        features: Features::NONE,
        dark: NO_DARK,
    },
    Variant {
        name: "held canthi + lids",
        source: IrisSource::Iris,
        against: Against::Held(SETTLE_SECS),
        features: Features { lids: true, ellipse: false },
        dark: NO_DARK,
    },
    Variant {
        name: "held canthi + iris ellipse",
        source: IrisSource::Iris,
        against: Against::Held(SETTLE_SECS),
        features: Features { lids: false, ellipse: true },
        dark: NO_DARK,
    },
    Variant {
        name: "held canthi + lids + ellipse",
        source: IrisSource::Iris,
        against: Against::Held(SETTLE_SECS),
        features: LIVE_FEATURES,
        dark: NO_DARK,
    },
    Variant {
        name: "held canthi + lids + ellipse, the iris fused with its dark blob (under 0.6 of the crop's mean)",
        source: IrisSource::Iris,
        against: Against::Held(SETTLE_SECS),
        features: LIVE_FEATURES,
        dark: Dark { loose: false, share: DARK_FUSED },
    },
    Variant {
        name: "held canthi + lids + ellipse, the iris's dark blob alone (under 0.6)",
        source: IrisSource::Iris,
        against: Against::Held(SETTLE_SECS),
        features: LIVE_FEATURES,
        dark: Dark { loose: false, share: 1.0 },
    },
    Variant {
        name: "held canthi + lids + ellipse, the iris fused with its dark blob under 0.8",
        source: IrisSource::Iris,
        against: Against::Held(SETTLE_SECS),
        features: LIVE_FEATURES,
        dark: Dark { loose: true, share: DARK_FUSED },
    },
    Variant {
        name: "held canthi + lids + ellipse, the iris's dark blob under 0.8 alone",
        source: IrisSource::Iris,
        against: Against::Held(SETTLE_SECS),
        features: LIVE_FEATURES,
        dark: Dark { loose: true, share: 1.0 },
    },
    Variant {
        name: "face mesh against its own corners",
        source: IrisSource::Mesh,
        against: Against::Contour,
        features: Features::NONE,
        dark: NO_DARK,
    },
    Variant {
        name: "face mesh against the held canthi",
        source: IrisSource::Mesh,
        against: Against::Held(SETTLE_SECS),
        features: Features::NONE,
        dark: NO_DARK,
    },
];

/// The session folder to evaluate: `dir` itself if it holds an index, else
/// the newest session inside it.
fn session_in(dir: &Path) -> Option<PathBuf> {
    if dir.join(INDEX_FILE).is_file() {
        return Some(dir.to_owned());
    }
    let mut sessions: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.join(INDEX_FILE).is_file())
        .collect();
    sessions.sort();
    sessions.pop()
}

/// `--head-eval-eyes=<dir>`: every way of reading the eyes fitted on a
/// recording, and which reads the dots best.
pub fn evaluate(dir: &Path) {
    let Some(session) = session_in(dir) else {
        println!("error: no recording in {} (an index.csv, or a session folder holding one)", dir.display());
        return;
    };
    println!("eye recording {}", session.display());
    let frames = match load(&session) {
        Ok(frames) => frames,
        Err(error) => {
            println!("error: {error:#}");
            return;
        }
    };
    let held = frames.iter().filter(|frame| in_hold(frame.since_dot_ms)).count();
    let captures: std::collections::BTreeSet<u32> = frames.iter().map(|frame| frame.capture).collect();
    println!("  {} frames, {held} of them in a dot's held second, {} dot captures", frames.len(), captures.len());
    report_rerun(&frames);
    report_canthi(&frames);
    let eye_px = report_optics(&frames);
    let mut results: Vec<(Variant, Score)> = Vec::new();
    for variant in VARIANTS {
        let shapes = |frame: &Recorded| if variant.source == IrisSource::Iris { frame.iris } else { frame.mesh };
        if frames.iter().all(|frame| shapes(frame).iter().all(Option::is_none)) {
            println!("{}: no eyes recorded", variant.name);
            continue;
        }
        let score = score(&variant, &frames);
        print_score(&variant, &score, eye_px);
        results.push((variant, score));
    }
    verdict(&results);
}

/// What the camera gave the eyes on the recording — how wide they were,
/// how big the iris, what one pixel of it is worth in degrees, how the
/// crops were lit and how often the dark blob was found — and what that
/// means (`head::optics`). Returns the eyes' median width in pixels.
fn report_optics(frames: &[Recorded]) -> Option<f64> {
    let seen: Vec<CropSeen> = frames.iter().flat_map(|frame| frame.crops).flatten().collect();
    let median = |mut values: Vec<f64>| {
        values.sort_by(f64::total_cmp);
        values.get(values.len() / 2).copied()
    };
    let eye_px = median(seen.iter().map(|crop| f64::from(crop.eye_px)).collect())?;
    let iris_px = median(
        frames
            .iter()
            .flat_map(|frame| frame.iris)
            .flatten()
            .filter_map(|shape| shape.iris_fit())
            .map(|fit| f64::from(fit.radius))
            .collect(),
    );
    let light = median(seen.iter().map(|crop| f64::from(crop.light)).collect()).unwrap_or(f64::NAN);
    let found = |loose: bool| seen.iter().filter(|crop| crop.dark[usize::from(loose)].is_some()).count();
    #[expect(clippy::cast_possible_truncation, reason = "an eye's width in pixels")]
    let narrow = eye_px as f32;
    println!(
        "  the camera: eyes {eye_px:.0} px corner to corner, iris radius {} px; one pixel of iris \u{2248} {:.1}\u{b0} of eye \
         turn, so a fixation read with both eyes is good to {:.1}\u{b0} at best \u{2014} {}",
        iris_px.map_or_else(|| "-".to_owned(), |radius| format!("{radius:.1}")),
        super::optics::degrees_per_pixel(narrow),
        super::optics::fixation_error_deg(narrow),
        super::optics::EyeSize::of(narrow).advice()
    );
    #[expect(clippy::cast_possible_truncation, reason = "a brightness on the 0–255 scale")]
    let washed = super::optics::washed_out(light as f32);
    println!(
        "  crops' light median {light:.0}/255{}; the iris's dark blob found on {} of {} crops under {} of their mean, \
         {} under {LOOSE_DARK}",
        if washed { " \u{2014} too much light on the face" } else { "" },
        found(false),
        seen.len(),
        iris::DARK_THRESHOLD,
        found(true)
    );
    Some(eye_px)
}

/// What one variant made of a recording.
#[derive(Debug, Clone, Default)]
struct Score {
    /// Dots with enough held frames, of those recorded.
    dots: usize,
    /// Held frames with an eye in, of all held frames, and blinks.
    eyes_in: usize,
    held: usize,
    blinks: usize,
    /// The fit's check, if the dots could be fitted.
    check: Option<gaze_fit::Check>,
    /// The fitted eyeball's radius and depth, in eye widths.
    eyeball: [f32; 2],
    /// The fused point's frame-to-frame noise while holding a dot, degrees.
    noise_deg: Option<f64>,
    /// What the readings did — see [`Spans`].
    spans: Spans,
}

/// The readings' own movement over the dots with the head still, in eye
/// widths: what a look moves them, and how much they wander without one.
#[derive(Debug, Clone, Copy, Default)]
struct Spans {
    /// Each eye's mean reading across at the left dots less that at the
    /// right dots (positive as it should be: a look to the driver's left
    /// moves the iris toward the image's right).
    across: [Option<f64>; 2],
    /// Both eyes' mean reading down at the bottom dots less that at the top.
    down: Option<f64>,
    /// The standard deviation across within the centre dot, and within the
    /// side dots on average.
    centre_sd: Option<f64>,
    side_sd: Option<f64>,
}

/// Reads every frame of `frames` (in order) the variant's way, fits the
/// held seconds and scores them.
fn score(variant: &Variant, frames: &[Recorded]) -> Score {
    let readings = readings(variant, frames);
    // The readings through a fresh `Gaze`, frame by frame in order, so
    // openness, confidence and blinks are judged exactly as live.
    let mut gaze = Gaze::default();
    let judged: Vec<(&Recorded, GazeFrame)> = frames
        .iter()
        .zip(readings)
        .map(|(frame, readings)| (frame, gaze.observe(frame.ms, readings, &frame.pose, &Map::Default)))
        .collect();
    // The last capture of each dot, its held second's rows.
    let mut last_capture: BTreeMap<usize, u32> = BTreeMap::new();
    for (frame, _) in &judged {
        let entry = last_capture.entry(frame.dot).or_insert(frame.capture);
        *entry = (*entry).max(frame.capture);
    }
    let held: Vec<&(&Recorded, GazeFrame)> = judged
        .iter()
        .filter(|(frame, _)| in_hold(frame.since_dot_ms) && last_capture.get(&frame.dot) == Some(&frame.capture))
        .collect();
    let mut targets: Vec<GazeTarget> = Vec::new();
    for (dot, capture) in &last_capture {
        let rows: Vec<Vec<f32>> = held
            .iter()
            .filter(|(frame, _)| frame.dot == *dot && frame.capture == *capture)
            .filter_map(|(frame, gaze)| Row::of(&frame.pose, gaze))
            .map(Row::to_values)
            .collect();
        let at = held.iter().find(|(frame, _)| frame.dot == *dot).map_or([0.0; 2], |(frame, _)| frame.at);
        targets.push(GazeTarget { version: GAZE_FIT_VERSION, at, rows });
    }
    let fitted = gaze_fit::fit_checked(&targets, variant.features);
    Score {
        dots: targets.iter().filter(|target| target.rows.len() >= gaze_fit::MIN_ROWS).count(),
        eyes_in: held
            .iter()
            .filter(|(_, gaze)| !gaze.blink && gaze.eyes.iter().flatten().any(EyeReading::seen))
            .count(),
        held: held.len(),
        blinks: held.iter().filter(|(_, gaze)| gaze.blink).count(),
        eyeball: fitted.as_ref().map_or([0.0; 2], |(fit, _)| [fit.radius, fit.depth]),
        noise_deg: fitted.as_ref().and_then(|(fit, _)| noise(&Fit::from_config(fit), &held)),
        check: fitted.map(|(_, check)| check),
        spans: spans(&held),
    }
}

/// Each frame's two readings the variant's way, in order — the held canthi
/// worked out again from the landmarks, as live.
fn readings(variant: &Variant, frames: &[Recorded]) -> Vec<[Option<EyeReading>; 2]> {
    let mut smoother = match variant.against {
        Against::Held(settle) | Against::EyeLine(settle) => Some(CanthusSmoother::with_settle(settle)),
        Against::Filtered(settle) => Some(CanthusSmoother::filtered(settle)),
        Against::Contour | Against::Raw => None,
    };
    frames
        .iter()
        .map(|frame| {
            let shapes = if variant.source == IrisSource::Iris { frame.iris } else { frame.mesh };
            let held = smoother
                .as_mut()
                .zip(frame.landmarks.as_ref())
                .and_then(|(smoother, points)| smoother.observe(frame.ms, points))
                .map(|canthi| canthi.smoothed);
            let raw = frame.landmarks.as_ref().map(|points| {
                CANTHI.map(|[first, second]| [[points[first].x, points[first].y], [points[second].x, points[second].y]])
            });
            [0, 1].map(|eye| {
                let shape = shapes[eye]?;
                let dark = frame.crops[eye].and_then(|crop| crop.dark[usize::from(variant.dark.loose)]);
                let weight = variant.dark.share;
                match variant.against {
                    Against::Contour => shape.contour_reading(),
                    Against::Raw => shape.reading_toward(raw?[eye], dark, weight),
                    Against::Held(_) | Against::Filtered(_) => shape.reading_toward(held?[eye], dark, weight),
                    Against::EyeLine(_) => {
                        let corners = held?[eye];
                        shape.reading_toward(corners, dark, weight).map(|reading| along_eye_line(reading, corners))
                    }
                }
            })
        })
        .collect()
}

/// `reading` turned from the image's axes to the eye line's: across along
/// the line from the image's left corner to its right, down across it.
fn along_eye_line(mut reading: EyeReading, [first, second]: Corners) -> EyeReading {
    let mut line = [second[0] - first[0], second[1] - first[1]];
    if line[0] < 0.0 {
        line = [-line[0], -line[1]];
    }
    let length = line[0].hypot(line[1]);
    if length > 0.0 {
        let (cos, sin) = (line[0] / length, line[1] / length);
        let (across, down) = (reading.across, reading.down);
        reading.across = across * cos + down * sin;
        reading.down = -across * sin + down * cos;
    }
    reading
}

/// The readings' spans and wander over the held frames — see [`Spans`].
fn spans(held: &[&(&Recorded, GazeFrame)]) -> Spans {
    // Each dot's seen readings per eye, the dots with the head still only.
    let mut by_dot: BTreeMap<usize, [Vec<[f64; 2]>; 2]> = BTreeMap::new();
    for (frame, gaze) in held {
        if gaze.blink || DOTS.get(frame.dot).is_none_or(|dot| dot.head != HeadHold::Still) {
            continue;
        }
        let entry = by_dot.entry(frame.dot).or_default();
        for (eye, reading) in gaze.eyes.iter().enumerate() {
            if let Some(reading) = reading.filter(EyeReading::seen) {
                entry[eye].push([f64::from(reading.across), f64::from(reading.down)]);
            }
        }
    }
    let mean = |values: &[f64]| (!values.is_empty()).then(|| values.iter().sum::<f64>() / count(values.len()));
    let sd = |values: &[f64]| {
        let middle = mean(values)?;
        (values.len() > 1)
            .then(|| (values.iter().map(|value| (value - middle).powi(2)).sum::<f64>() / count(values.len())).sqrt())
    };
    let side = |dot: usize, wanted: fn(ScreenPoint) -> bool| DOTS.get(dot).is_some_and(|found| wanted(found.at));
    let average_over = |wanted: fn(ScreenPoint) -> bool, eye: usize, axis: usize| {
        let means: Vec<f64> = by_dot
            .iter()
            .filter(|(dot, _)| side(**dot, wanted))
            .filter_map(|(_, eyes)| mean(&eyes[eye].iter().map(|value| value[axis]).collect::<Vec<f64>>()))
            .collect();
        mean(&means)
    };
    let left = |at: ScreenPoint| at[0] < 0.0;
    let right = |at: ScreenPoint| at[0] > 0.0;
    let top = |at: ScreenPoint| at[1] > 0.0;
    let bottom = |at: ScreenPoint| at[1] < 0.0;
    let across = [0, 1].map(|eye| Some(average_over(left, eye, 0)? - average_over(right, eye, 0)?));
    let down_of = |eye: usize| Some(average_over(bottom, eye, 1)? - average_over(top, eye, 1)?);
    let down = match (down_of(0), down_of(1)) {
        (Some(right), Some(left)) => Some(f64::midpoint(right, left)),
        (one, other) => one.or(other),
    };
    let sds = |wanted: fn(ScreenPoint) -> bool| {
        let values: Vec<f64> = by_dot
            .iter()
            .filter(|(dot, _)| side(**dot, wanted))
            .flat_map(|(_, eyes)| {
                eyes.iter().filter_map(|values| sd(&values.iter().map(|value| value[0]).collect::<Vec<f64>>()))
            })
            .collect();
        mean(&values)
    };
    Spans { across, down, centre_sd: sds(|at| at[0] == 0.0 && at[1] == 0.0), side_sd: sds(|at| at[0] != 0.0) }
}

/// A count as a float, for means.
fn count(values: usize) -> f64 {
    f64::from(u32::try_from(values).unwrap_or(u32::MAX))
}

/// One variant's lines; `eye_px` is the eyes' median width, which turns
/// the readings' spans into pixels.
fn print_score(variant: &Variant, score: &Score, eye_px: Option<f64>) {
    let live = if variant.is_live() { "  <- live" } else { "" };
    println!("{}{live}", variant.name);
    println!(
        "  {} dots; an eye in on {} of {} held frames, {} blinks",
        score.dots, score.eyes_in, score.held, score.blinks
    );
    let width = |value: Option<f64>| value.map_or_else(|| "-".to_owned(), |value| format!("{value:+.3}"));
    let spread = |value: Option<f64>| value.map_or_else(|| "-".to_owned(), |value| format!("{value:.3}"));
    println!(
        "  readings, head still: left dots to right {} right eye, {} left eye; bottom to top {}; wander within a dot \
         {} at the centre, {} at the sides (eye widths)",
        width(score.spans.across[0]),
        width(score.spans.across[1]),
        width(score.spans.down),
        spread(score.spans.centre_sd),
        spread(score.spans.side_sd)
    );
    let spans: Vec<f64> = score.spans.across.iter().flatten().copied().collect();
    if let Some(eye_px) = eye_px.filter(|_| !spans.is_empty()) {
        // The far dots sit 2 × 0.6 half-screens apart.
        let pixels = eye_px * spans.iter().sum::<f64>() / count(spans.len());
        let apart = 2.0 * f64::from(DOTS[2].at[0]);
        let per_pixel = if pixels > 0.0 { format!("{:.2}", apart / pixels) } else { "-".to_owned() };
        println!(
            "  that is {pixels:.1} px of iris between the far left and right dots, {apart:.1} half-screens apart: one \
             pixel \u{2248} {per_pixel} half-screens"
        );
    }
    let Some(check) = &score.check else {
        println!("  too few dots with eight frames of eyes in to fit (need {})", gaze_fit::MIN_TARGETS);
        return;
    };
    println!(
        "  leave-one-dot-out miss {:.2}\u{b0} typical, worst {:.2}\u{b0} at dot {}; {:.0} % of the screen's width{}",
        check.typical_deg,
        check.worst.1,
        check.worst.0 + 1,
        check.typical * 50.0,
        score.noise_deg.map_or_else(String::new, |noise| format!("; noise {noise:.2}\u{b0} frame to frame"))
    );
    let misses: Vec<String> = check.misses_deg.iter().map(|miss| format!("{miss:.1}")).collect();
    println!("  per dot (\u{b0}): {}", misses.join(" "));
    let across: Vec<String> = check.misses_across.iter().map(|miss| format!("{miss:.2}")).collect();
    println!(
        "  across alone {:.2} half-screens typical (the rough lean needs {:.2}); per dot {}",
        check.typical_across,
        gaze_fit::ROUGH_MISS,
        across.join(" ")
    );
    println!(
        "  the fit sees the screen {:.0}\u{b0} \u{d7} {:.0}\u{b0}; eyeball {:.2}, its centre {:.2} eye widths behind the corners",
        check.screen_deg[0], check.screen_deg[1], score.eyeball[0], score.eyeball[1]
    );
    println!("  qualifies for {}", check.lean_kind(DEAD_ZONE).label());
}

/// The variant with the smallest miss, against the plan's target and the
/// live reading.
fn verdict(results: &[(Variant, Score)]) {
    let fitted: Vec<(&Variant, f32)> = results
        .iter()
        .filter_map(|(variant, score)| score.check.as_ref().map(|check| (variant, check.typical_deg)))
        .collect();
    let Some((best, miss)) = fitted.iter().min_by(|a, b| a.1.total_cmp(&b.1)) else {
        println!("verdict: nothing could be fitted: too few dots with eyes in");
        return;
    };
    let target = if *miss <= gaze_fit::LEAN_MISS_DEG { "within" } else { "outside" };
    println!(
        "verdict: {} reads your dots best, {miss:.2}\u{b0} \u{2014} {target} the plan's {:.1}\u{b0} for the lean",
        best.name,
        gaze_fit::LEAN_MISS_DEG
    );
    if !best.is_live()
        && let Some((live, live_miss)) = fitted.iter().find(|(variant, _)| variant.is_live())
    {
        let against = if *live_miss - *miss < LEVEL_DEG { "level with it" } else { "behind it" };
        println!("         the live reading ({}) misses by {live_miss:.2}\u{b0}: {against}", live.name);
    }
    let checks = || results.iter().filter_map(|(variant, score)| Some((variant, score.check.as_ref()?)));
    if let Some((variant, check)) = checks().min_by(|a, b| a.1.typical_across.total_cmp(&b.1.typical_across)) {
        println!(
            "         across alone, {} reads them best: {:.2} half-screens against the rough lean's {:.2}",
            variant.name,
            check.typical_across,
            gaze_fit::ROUGH_MISS
        );
    }
    if let Some((_, check)) = checks().find(|(variant, _)| variant.is_live()) {
        println!(
            "         this recording qualifies for {}, read live ({:.2}\u{b0} against {:.1}\u{b0}; across {:.2} half-screens \
             against {:.2})",
            check.lean_kind(DEAD_ZONE).label(),
            check.typical_deg,
            gaze_fit::LEAN_MISS_DEG,
            check.typical_across,
            gaze_fit::ROUGH_MISS
        );
    }
}

/// Whether a frame `since_dot_ms` into its dot is in the dot's held second.
fn in_hold(since_dot_ms: u64) -> bool {
    let from = u64::try_from(DOT_SETTLE.as_millis()).unwrap_or(u64::MAX);
    let to = from + u64::try_from(DOT_HOLD.as_millis()).unwrap_or(0);
    (from..=to).contains(&since_dot_ms)
}

/// Reads a session: its index, and `MediaPipe` Iris run afresh on its crops.
fn load(session: &Path) -> anyhow::Result<Vec<Recorded>> {
    let text = std::fs::read_to_string(session.join(INDEX_FILE)).context("reading index.csv")?;
    let mut lines = text.lines();
    let columns: BTreeMap<String, usize> = lines
        .next()
        .context("index.csv is empty")?
        .split(',')
        .enumerate()
        .map(|(index, name)| (name.to_owned(), index))
        .collect();
    anyhow::ensure!(
        columns.contains_key("ir_iris4_x"),
        "this recording is from before the third pass (2026-10-11) and lacks the iris's edges; record the dots again"
    );
    let folder = crate::ui::find_asset_dir("models").context("assets\\models was not found beside race-overlay.exe")?;
    let mut network = Network::load(&folder.join(model::IRIS_FILE))?;
    let mut frames = Vec::new();
    for text in lines.filter(|line| !line.trim().is_empty()) {
        let line = IndexLine { columns: &columns, cells: text.split(',').collect() };
        let Some(frame) = recorded(&line, Some((session, &mut network))) else {
            continue;
        };
        frames.push(frame);
    }
    Ok(frames)
}

/// One index line as a frame — with `MediaPipe` Iris re-run on its crops
/// when a `network` is given — or `None` for a line without its dot or
/// pose.
fn recorded(line: &IndexLine<'_>, network: Option<(&Path, &mut Network)>) -> Option<Recorded> {
    let whole = |name: &str| line.text(name)?.parse::<u64>().ok();
    let pose = ["yaw", "pitch", "roll", "x_mm", "y_mm", "z_mm"].map(|name| line.number(name));
    let pose = [pose[0]?, pose[1]?, pose[2]?, pose[3]?, pose[4]?, pose[5]?];
    let mut iris = [None, None];
    let mut crops = [None, None];
    if let Some((session, network)) = network {
        for ((shape, seen), prefix) in iris.iter_mut().zip(crops.iter_mut()).zip(["r", "l"]) {
            let Some((crop, file)) = line.crop(prefix) else {
                continue;
            };
            let Some(input) = read_png(&session.join(file)).ok().and_then(|rgb| iris::input_from_rgb(&rgb)) else {
                continue;
            };
            *shape = network.run_shaped(iris::IRIS_SHAPE, &input).ok().and_then(|outputs| {
                let contour = model::output_named(&outputs, iris::CONTOUR_OUTPUT).ok()?;
                let found = model::output_named(&outputs, iris::IRIS_OUTPUT).ok()?;
                crop.decode(contour, found)
            });
            let fit = shape.and_then(|shape| shape.iris_fit());
            *seen = Some(CropSeen {
                dark: [iris::DARK_THRESHOLD, LOOSE_DARK].map(|threshold| {
                    fit.and_then(|fit| iris::dark_centre(&input, &crop, fit.centre, fit.radius, threshold))
                }),
                light: iris::mean_light(&input),
                eye_px: crop.side / iris::CROP_SCALE,
            });
        }
    }
    Some(Recorded {
        capture: u32::try_from(whole("capture")?).ok()?,
        dot: usize::try_from(whole("dot")?).ok()?,
        at: [line.number("dot_x")?, line.number("dot_y")?],
        since_dot_ms: whole("since_dot_ms")?,
        ms: whole("ms")?,
        pose,
        iris,
        mesh: [line.shape("mr"), line.shape("ml")],
        crops,
        iris_live: [line.shape("ir"), line.shape("il")],
        canthi_live: line.canthi("cr").zip(line.canthi("cl")).map(|(right, left)| [right, left]),
        landmarks: line.landmarks(),
    })
}

/// How closely the re-run on the saved crops matches what ran live: the
/// PNG's rounding is the only difference, so this should be a fraction of a
/// pixel.
fn report_rerun(frames: &[Recorded]) {
    let mut gaps: Vec<f64> = frames
        .iter()
        .flat_map(|frame| frame.iris.iter().zip(&frame.iris_live))
        .filter_map(|(again, live)| {
            let (again, live) = (again.as_ref()?, live.as_ref()?);
            Some(f64::from((again.iris[0][0] - live.iris[0][0]).hypot(again.iris[0][1] - live.iris[0][1])))
        })
        .collect();
    if !gaps.is_empty() {
        gaps.sort_by(f64::total_cmp);
        println!(
            "  MediaPipe Iris re-run on the saved crops: its iris centre within {:.2} px of the live run (median), \
             {:.2} px (worst)",
            gaps[gaps.len() / 2],
            gaps.last().copied().unwrap_or(f64::NAN)
        );
    }
}

/// How closely the canthi held again from the recorded landmarks match the
/// live ones: the same arithmetic on the same landmarks, so a fraction of a
/// pixel unless frames are missing from the recording.
fn report_canthi(frames: &[Recorded]) {
    let mut smoother = CanthusSmoother::default();
    let mut gaps: Vec<f64> = Vec::new();
    for frame in frames {
        let again = frame.landmarks.as_ref().and_then(|points| smoother.observe(frame.ms, points));
        if let (Some(again), Some(live)) = (again, frame.canthi_live) {
            for (again, live) in again.smoothed.iter().flatten().zip(live.iter().flatten()) {
                gaps.push(f64::from((again[0] - live[0]).hypot(again[1] - live[1])));
            }
        }
    }
    if !gaps.is_empty() {
        gaps.sort_by(f64::total_cmp);
        println!(
            "  canthi held again from the recorded landmarks: within {:.2} px of the live ones (median), {:.2} px (worst \
             \u{2014} the first frames after a gap in the recording)",
            gaps[gaps.len() / 2],
            gaps.last().copied().unwrap_or(f64::NAN)
        );
    }
}

/// The fused point's frame-to-frame noise over the held seconds, in degrees
/// by the fit's own geometry.
fn noise(fit: &Fit, held: &[&(&Recorded, GazeFrame)]) -> Option<f64> {
    let points: Vec<(u64, u32, ScreenPoint)> = held
        .iter()
        .filter_map(|(frame, gaze)| {
            let (mut sum, mut weight) = ([0.0_f32; 2], 0.0_f32);
            for (eye, reading) in gaze.eyes.iter().enumerate() {
                let Some(reading) = reading.filter(|reading| reading.seen() && !gaze.blink) else {
                    continue;
                };
                let point = fit.eye_point(eye, &Look::of(&reading), &frame.pose);
                sum = [sum[0] + point[0] * reading.conf, sum[1] + point[1] * reading.conf];
                weight += reading.conf;
            }
            (weight > 0.0).then(|| (frame.ms, frame.capture, [sum[0] / weight, sum[1] / weight]))
        })
        .collect();
    let mut steps: Vec<f64> = points
        .windows(2)
        .filter(|pair| pair[0].1 == pair[1].1 && pair[1].0.saturating_sub(pair[0].0) <= 70)
        .map(|pair| f64::from(fit.degrees_between(pair[0].2, pair[1].2)))
        .collect();
    if steps.len() < 10 {
        return None;
    }
    steps.sort_by(f64::total_cmp);
    // A difference of two frames carries the noise twice.
    Some(MAD_TO_SIGMA * steps[steps.len() / 2] / std::f64::consts::SQRT_2)
}

#[cfg(test)]
mod tests {
    use super::super::gaze_fit::rig;
    use super::*;

    fn shape(x: f32) -> EyeShape {
        EyeShape {
            outer: [x, 200.0],
            inner: [x + 70.0, 201.0],
            upper: [x + 35.0, 190.0],
            lower: [x + 35.0, 212.0],
            iris: [[x + 36.0, 201.0], [x + 50.0, 201.0], [x + 36.0, 187.0], [x + 22.0, 201.0], [x + 36.0, 215.0]],
        }
    }

    fn frame() -> RecordFrame {
        let crop = EyeCrop::around([900.0, 500.0], [970.0, 501.0], false).expect("crops");
        RecordFrame {
            capture: 3,
            dot: 4,
            at: [0.6, 0.6],
            since_dot_ms: 1500,
            ms: 123_456,
            pose: [1.5, -2.0, 0.3, 4.0, -1.0, 2.0],
            frame_size: [1920, 1080],
            crops: [Some((crop, vec![7; 3 * IRIS_SIZE * IRIS_SIZE])), None],
            iris: [Some(shape(900.0)), None],
            mesh: Some(([Some(shape(901.0)), Some(shape(1001.0))], 0.99)),
            canthi: [[[899.5, 200.0], [970.5, 201.0]], [[1000.0, 200.0], [1071.0, 199.0]]],
            landmarks: (0..LANDMARK_COUNT).map(|index| [1.0, 2.0, if index == 36 { 0.25 } else { 0.9 }]).collect(),
        }
    }

    #[test]
    fn an_index_line_has_a_cell_for_every_column_and_reads_back() {
        let header = header();
        let names: Vec<&str> = header.trim_end().split(',').collect();
        let text = line(17, &frame(), &["crops/000017-right.png".to_owned(), String::new()]);
        let cells: Vec<&str> = text.trim_end().split(',').collect();
        assert_eq!(names.len(), cells.len(), "{text}");
        let columns: BTreeMap<String, usize> =
            names.iter().enumerate().map(|(index, name)| ((*name).to_owned(), index)).collect();
        let read = IndexLine { columns: &columns, cells };
        assert_eq!(read.number("dot"), Some(4.0));
        let (crop, file) = read.crop("r").expect("the right crop");
        assert_eq!(file, "crops/000017-right.png");
        assert!((crop.side - 2.3 * 70.0_f32.hypot(1.0)).abs() < 1e-2 && !crop.mirrored);
        assert!(read.crop("l").is_none(), "no left crop");
        let mesh = read.shape("mr").expect("the mesh's right eye");
        assert!((mesh.iris[0][0] - 937.0).abs() < 1e-3 && (mesh.iris[4][1] - 215.0).abs() < 1e-3, "{mesh:?}");
        assert_eq!(read.shape("ir"), Some(shape(900.0)), "every point back");
        assert!(read.shape("il").is_none());
        assert_eq!(read.canthi("cl"), Some([[1000.0, 200.0], [1071.0, 199.0]]));
        let points = read.landmarks().expect("all 66");
        assert!((points[36].conf - 0.25).abs() < 1e-6 && (points[0].y - 2.0).abs() < 1e-6);
        let frame = recorded(&read, None).expect("a frame");
        assert_eq!(frame.iris_live[0], Some(shape(900.0)));
        assert!(frame.canthi_live.is_some() && frame.landmarks.is_some());
    }

    #[test]
    fn a_session_is_written_inside_the_folder_given_and_nowhere_else() {
        let dir = std::env::temp_dir().join(format!("race-eye-record-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let session = {
            let recorder = Recorder::start(&dir).expect("starts");
            recorder.record(frame());
            recorder.record(frame());
            recorder.session().to_owned()
        };
        assert!(session.starts_with(&dir));
        assert_eq!(session_in(&dir), Some(session.clone()), "the evaluator finds the newest session");
        let index = std::fs::read_to_string(session.join(INDEX_FILE)).expect("an index");
        assert_eq!(index.lines().count(), 3, "a header and two frames");
        let crop = read_png(&session.join("crops/000002-right.png")).expect("a crop");
        assert_eq!(crop.len(), 3 * 64 * 64);
        assert!(!session.join("crops/000002-left.png").exists(), "no picture for an eye that had none");
        let files = std::fs::read_dir(session.join(CROPS_DIR)).expect("crops").count();
        assert_eq!(files, 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_the_held_second_counts() {
        assert!(!in_hold(1199) && in_hold(1200) && in_hold(2200) && !in_hold(2201));
    }

    /// Deterministic noise of about `sigma` for sample `n`.
    fn wobble(n: usize, sigma: f32) -> f32 {
        let phase = f32::from(u16::try_from(n % 9973).unwrap_or(0));
        sigma * ((phase * 1.37).sin() + (phase * 0.73).cos()) / 1.4
    }

    /// A still face's landmarks: rigid head points, each eye's canthi 50
    /// pixels apart, every point wobbled by `noise` on frame `n`.
    fn landmarks(n: usize, noise: f32) -> [Landmark; LANDMARK_COUNT] {
        let mut points = [Landmark { x: 960.0, y: 560.0, conf: 0.9 }; LANDMARK_COUNT];
        let layout = [
            (0, [800.0, 470.0]),
            (1, [802.0, 515.0]),
            (15, [1118.0, 515.0]),
            (16, [1120.0, 470.0]),
            (27, [960.0, 470.0]),
            (28, [960.0, 490.0]),
            (29, [960.0, 510.0]),
            (30, [960.0, 530.0]),
            (31, [935.0, 545.0]),
            (32, [948.0, 550.0]),
            (33, [960.0, 552.0]),
            (34, [972.0, 550.0]),
            (35, [985.0, 545.0]),
            (36, [855.0, 470.0]),
            (39, [905.0, 470.0]),
            (42, [1015.0, 470.0]),
            (45, [1065.0, 470.0]),
        ];
        for (index, [x, y]) in layout {
            points[index] =
                Landmark { x: x + wobble(n * 97 + index, noise), y: y + wobble(n * 89 + index * 3, noise), conf: 0.9 };
        }
        points
    }

    /// *Follow the dot* on the rig's driver, as recorded: eyes 50 pixels
    /// wide, each iris where the rig puts it with a little noise, the
    /// landmarks a little noisy — and the eye network's own corners sliding
    /// two fifths of the way toward the iris and jittering, as the second
    /// pass's did.
    fn followed() -> Vec<Recorded> {
        let mut frames = Vec::new();
        let mut ms = 0;
        for (capture, (index, dot)) in DOTS.iter().enumerate().enumerate() {
            let yaw: f32 = match dot.head {
                HeadHold::Still => 0.0,
                HeadHold::Toward => -10.0 * dot.at[0].signum(),
                HeadHold::Aside => 10.0,
            };
            let looked = rig::read(dot.at.map(f64::from), f64::from(yaw), 0.0, [0.0, 0.0], [0.0, 0.0]);
            for step in 0..70_usize {
                ms += 33;
                let n = frames.len();
                let points = landmarks(n, 0.5);
                let shapes = [0, 1].map(|eye| {
                    // The canthi's midpoint in `landmarks`' layout.
                    let middle = [880.0 + 160.0 * model::to_f32(eye), 470.0];
                    let centre = [
                        middle[0] + looked[eye][0] * 50.0 + wobble(n * 7 + eye, 0.3),
                        middle[1] + looked[eye][1] * 50.0 + wobble(n * 11 + eye, 0.3),
                    ];
                    let slide = (centre[0] - middle[0]) * 0.4 + wobble(n * 13 + eye, 1.5);
                    let (outer, inner) = if eye == 0 { (-25.0, 25.0) } else { (25.0, -25.0) };
                    Some(EyeShape {
                        outer: [middle[0] + outer + slide, middle[1]],
                        inner: [middle[0] + inner + slide, middle[1]],
                        upper: [centre[0], middle[1] - 8.0],
                        lower: [centre[0], middle[1] + 8.0],
                        iris: [
                            centre,
                            [centre[0] + 10.0, centre[1]],
                            [centre[0], centre[1] - 10.0],
                            [centre[0] - 10.0, centre[1]],
                            [centre[0], centre[1] + 10.0],
                        ],
                    })
                });
                frames.push(Recorded {
                    capture: u32::try_from(capture + 1).expect("ten captures"),
                    dot: index,
                    at: dot.at,
                    since_dot_ms: u64::try_from(step).expect("small") * 33,
                    ms,
                    pose: [yaw, 0.0, 0.0, 0.0, 0.0, 0.0],
                    iris: shapes,
                    mesh: [None, None],
                    crops: [None, None],
                    iris_live: shapes,
                    canthi_live: None,
                    landmarks: Some(points),
                });
            }
        }
        frames
    }

    #[test]
    fn the_held_canthi_read_the_dots_where_the_networks_sliding_corners_do_not() {
        let frames = followed();
        let variant = |name: &str| VARIANTS.iter().find(|variant| variant.name.starts_with(name)).copied().expect(name);
        let second = score(&variant("second pass"), &frames);
        let held = score(&variant("held canthi + lids + ellipse"), &frames);
        let (second_miss, held_miss) = (
            second.check.as_ref().expect("the second pass fits").typical_deg,
            held.check.as_ref().expect("the held canthi fit").typical_deg,
        );
        assert!(held_miss < 1.0, "the held canthi read the rig's dots: {held_miss:.2}\u{b0}");
        assert!(second_miss > 2.0 * held_miss, "{second_miss:.2}\u{b0} against {held_miss:.2}\u{b0}");
        // The spans say why: the sliding corners take two fifths of a look.
        let (second_span, held_span) = (second.spans.across[0].expect("a span"), held.spans.across[0].expect("a span"));
        assert!(second_span < 0.75 * held_span && held_span > 0.1, "{second_span:.3} against {held_span:.3}");
        assert!(
            held.spans.side_sd.expect("a wander") < second.spans.side_sd.expect("a wander"),
            "and their jitter is the reading's"
        );
        assert!(VARIANTS.iter().filter(|variant| variant.is_live()).count() == 1);
    }

    #[test]
    fn a_reading_turned_to_the_eye_line_is_the_same_on_a_level_eye() {
        let reading = EyeReading { across: 0.1, down: 0.05, ..EyeReading::default() };
        let level = along_eye_line(reading, [[0.0, 0.0], [50.0, 0.0]]);
        assert!((level.across - 0.1).abs() < 1e-6 && (level.down - 0.05).abs() < 1e-6);
        // An eye line tilted down to the right by 90°… is along y.
        let tilted = along_eye_line(reading, [[0.0, 0.0], [0.0, 50.0]]);
        assert!((tilted.across - 0.05).abs() < 1e-6 && (tilted.down + 0.1).abs() < 1e-6, "{tilted:?}");
    }

    /// A 64×64 drawn eye as the network would get it — skin, a lid line,
    /// sclera, an iris and pupil at `iris` (input pixels) — as RGB bytes.
    fn drawn_eye(iris: [f32; 2]) -> Vec<u8> {
        let mut rgb = Vec::with_capacity(3 * IRIS_SIZE * IRIS_SIZE);
        let side = model::to_f32(IRIS_SIZE);
        let half_width = side / iris::CROP_SCALE / 2.0;
        for row in 0..IRIS_SIZE {
            for column in 0..IRIS_SIZE {
                let (x, y) = (model::to_f32(column) + 0.5, model::to_f32(row) + 0.5);
                let eye = ((x - 32.0) / half_width).powi(2) + ((y - 32.0) / (half_width * 0.38)).powi(2);
                let lid = ((x - 32.0) / (half_width + 1.2)).powi(2) + ((y - 32.0) / (half_width * 0.38 + 1.2)).powi(2);
                let distance = (x - iris[0]).hypot(y - iris[1]);
                let colour: [u8; 3] = if eye <= 1.0 && distance < 2.6 {
                    [13, 13, 13]
                } else if eye <= 1.0 && distance < 5.6 {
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
        rgb
    }

    /// The whole loop on a synthetic driver: *Follow the dot* recorded
    /// through the real [`Recorder`] — drawn eye crops whose irises sit where
    /// the ray-traced rig (`gaze_fit::rig`) says — then read back,
    /// `MediaPipe` Iris re-run on the saved crops, and every variant scored.
    /// A test of the plumbing, not of accuracy: drawn eyes are not eyes.
    /// Needs `assets/models`; run with `--ignored`.
    #[test]
    #[ignore = "runs MediaPipe Iris from assets/models"]
    fn a_recorded_follow_the_dot_is_evaluated_every_way() {
        let dir = std::env::temp_dir().join(format!("race-eye-eval-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let recorder = Recorder::start(&dir).expect("starts");
        let session = recorder.session().to_owned();
        let mut ms = 0;
        for (capture, (index, dot)) in DOTS.iter().enumerate().enumerate() {
            let yaw: f32 = match dot.head {
                HeadHold::Still => 0.0,
                HeadHold::Toward => -10.0 * dot.at[0].signum(),
                HeadHold::Aside => 10.0,
            };
            for frame in 0..36_u32 {
                ms += 33;
                let since_dot_ms = 1100 + u64::from(frame) * 33;
                let looked = rig::read(dot.at.map(f64::from), f64::from(yaw), 0.0, [0.0, 0.0], [0.0, 0.0]);
                // The canthi of `landmarks`' layout.
                let canthi = [[[855.0, 470.0], [905.0, 470.0]], [[1015.0, 470.0], [1065.0, 470.0]]];
                let crops = [0, 1].map(|eye| {
                    let mirrored = eye == 1;
                    let crop = EyeCrop::around(canthi[eye][0], canthi[eye][1], mirrored).expect("crops");
                    // In the input's pixels an eye width is 64 / 2.3; a
                    // mirrored crop shows across the other way round.
                    let scale = model::to_f32(IRIS_SIZE) / iris::CROP_SCALE;
                    let across = if mirrored { -looked[eye][0] } else { looked[eye][0] };
                    Some((crop, drawn_eye([32.0 + across * scale, 32.0 + looked[eye][1] * scale])))
                });
                let points: Vec<[f32; 3]> =
                    landmarks(0, 0.0).iter().map(|point| [point.x, point.y, point.conf]).collect();
                recorder.record(RecordFrame {
                    capture: u32::try_from(capture + 1).expect("ten captures"),
                    dot: index,
                    at: dot.at,
                    since_dot_ms,
                    ms,
                    pose: [yaw, 0.0, 0.0, 0.0, 0.0, 0.0],
                    frame_size: [1920, 1080],
                    crops,
                    iris: [None, None],
                    mesh: None,
                    canthi,
                    landmarks: points,
                });
            }
        }
        drop(recorder);
        let frames = load(&session).expect("the session reads back");
        assert_eq!(frames.len(), DOTS.len() * 36);
        assert!(frames.iter().all(|frame| frame.iris.iter().all(Option::is_some)), "the network re-ran on every crop");
        for variant in VARIANTS.iter().filter(|variant| variant.source == IrisSource::Iris) {
            let score = score(variant, &frames);
            assert!(score.held > 0, "{}: {score:?}", variant.name);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
