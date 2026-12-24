// Rust guideline compliant 2026-02-16

//! Webcam head tracking for iRacing — see `plans/head-tracking.md`.
//!
//! Look into a corner with a small turn of the head, lean to see past the
//! A-pillar, and have the view stay put when the driver does something that
//! is not looking: takes a drink, glances at a button box, leaves the seat.
//!
//! # The pipeline
//!
//! ```text
//! webcam ─► capture thread (WinRT frame reader, BGRA8, latest-wins slot)
//!              │
//!              ▼
//!           tracker thread (below-normal priority, not EcoQoS)
//!             detect (when lost) ─► crop ─► 66 landmarks ─► pose solve
//!             ─► One Euro filter ─► centre ─► mapping ─► attention state
//!             ─► shared memory (seqlock) ──► NPClient64.dll inside iRacing
//! ```
//!
//! [`capture`] owns the camera; [`model`] runs the networks; `pose` turns
//! landmarks into a head pose; `filter` smooths it; [`mapping`] centres and
//! shapes it; [`state`] decides what the view should do; [`link`] carries it
//! to the sim and keeps the registry pointing at the DLL. [`calibrate`] turns
//! what the driver shows the settings page into [`state`]'s thresholds.
//! [`gaze`] reads the eyes, when asked — [`iris`] (`MediaPipe` Iris on crops
//! cut from the full-resolution frame) or [`mesh`] (the face mesh's irises)
//! finds them, [`canthi`] holds still the eye corners they are read
//! against, [`gaze_fit`] calibrates them, [`eye_record`] records them for
//! tuning and [`optics`] says what the camera's pixels and light leave them.
//! [`HeadHandle`] is the app's grip on all of it.
//!
//! # Landmarks follow the eyes
//!
//! While the eyes are read the tracker runs the Accurate landmark model,
//! whatever the Quality setting says. The 66 landmarks' canthi are what the
//! eyes are read against and where their crops are cut, held still by
//! [`canthi`]; Fast's corners jitter by a pixel or two more, and what the
//! smoothing does not take out leaks into the reading. Accurate's 9.8 ms
//! (against Fast's 3.9) still fits inside a 30 fps frame with the eye
//! networks.
//!
//! # Why below-normal priority, not `EcoQoS`
//!
//! Every other worker thread in the overlay marks itself `EcoQoS` (see
//! `crate::perf`), which pushes it onto efficiency cores and behind every
//! foreground thread. For a loop whose whole job is latency that means tens
//! of milliseconds of added — and, worse, *variable* — delay between the head
//! moving and the view following. `THREAD_PRIORITY_BELOW_NORMAL` still yields
//! every contended slice to the sim's normal-priority threads; it just does not
//! volunteer for the slow cores when the fast ones are idle. This is a
//! deliberate exception to `perf`.
//!
//! # Lifetime
//!
//! The threads start the first time head tracking is switched on and live for
//! the rest of the process. Switching off eases the view to centre, writes
//! "off" to the link, releases the camera and idles; switching on again
//! resumes from a fresh centre. Nothing is written to disk and no frame leaves
//! the process: frames live in memory for one step, and the settings preview
//! exists only while its page is showing. The one exception is the driver's
//! own: with the eye recording switched on, the two 64×64 eye crops of each
//! *Follow the dot* frame are saved to the folder they chose
//! ([`eye_record`]).

pub mod calibrate;
pub mod canthi;
pub mod capture;
mod control;
pub mod diag;
pub mod eye_record;
mod filter;
pub mod gaze;
pub mod gaze_fit;
pub mod iris;
pub mod link;
pub mod mapping;
pub mod mesh;
pub mod model;
pub mod optics;
mod pose;
pub mod state;

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::Context;
use head_link::{DllReadout, HeadLink, HostBlock, LinkState, Pose};
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{PCWSTR, w};

pub use self::control::HeadControl;

use self::calibrate::{Reading, Sample};
use self::canthi::{Canthi, CanthusSmoother};
use self::capture::{CameraInfo, CameraState, Frame, FrameSlot};
use self::eye_record::{RecordFrame, Recorder};
use self::filter::PoseFilter;
use self::gaze::{EyeShape, EyeTrace, Gaze, GazeFrame, Map, ScreenPoint};
use self::gaze_fit::{Fit, Rezero};
use self::iris::EyeCrop;
use self::mapping::{Centre, Lean, LeanEyes};
use self::mesh::{FaceRoi, MeshEyes};
use self::model::{Crop, FaceBox, Landmarks, Network};
use self::pose::{Camera, PoseSolver};
use self::state::{Attention, Machine, Rules, Signals};
use crate::config::{HeadConfig, HeadQuality, IrisSource};

/// How long the tracker waits for a frame before stepping anyway.
///
/// The heartbeat is re-stamped at least this often, so a stalled camera
/// never reads as a dead overlay to the DLL — the attention state, not
/// staleness, decides what the sim sees.
const FRAME_WAIT: Duration = Duration::from_millis(250);

/// While Away, the detector runs at most this often (10 Hz): about 3 % of a
/// core instead of a full one, for a driver who may be out of the seat.
const AWAY_DETECT_INTERVAL_MS: u64 = 100;

/// Mean landmark confidence needed to start tracking a newly found face…
const TRACK_START_CONFIDENCE: f32 = 0.6;

/// …and to keep tracking one: the gap is hysteresis, so a face hovering at
/// the threshold does not flicker between tracked and lost.
const TRACK_KEEP_CONFIDENCE: f32 = 0.5;

/// Confidence at which a pose is steady enough to set the automatic centre.
const STEADY_CONFIDENCE: f32 = 0.7;

/// A face box within this fraction of the frame's edge is at the edge…
const EDGE_MARGIN: f32 = 0.04;

/// …and one narrower than this fraction of the frame is too far away to trust.
///
/// At 90 cm, with the focal length the solve assumes (the frame's width), a
/// 15 cm-wide face is about 640 × 150 / 900 ≈ 107 px of a 640-pixel frame,
/// 0.17 of it. 0.08 is that face twice as far away — out of the seat, not
/// sitting back in it. (The plan's 0.12 sat too close to a normal seat.)
const MIN_FACE_FRACTION: f32 = 0.08;

/// Returning from Away needs the face this far inside every edge…
const CLEAR_MARGIN: f32 = 0.06;

/// …and at least this wide: a margin over the two above, so a face hovering
/// at either does not flicker between Away and Tracking.
const CLEAR_FACE_FRACTION: f32 = 0.10;

/// After losing a face, a detection overlapping where it was is preferred for
/// this long over the largest face — the driver, not a passer-by.
const REACQUIRE_OVERLAP_MS: u64 = 1000;

/// Switching off eases the view to centre over this long.
const SWITCH_OFF_EASE: Duration = Duration::from_millis(400);

/// The step while easing off: about one sim frame.
const SWITCH_OFF_STEP: Duration = Duration::from_millis(16);

/// How often an idle (switched off) tracker looks at the settings.
const IDLE_WAIT: Duration = Duration::from_millis(250);

/// The settings preview updates at most this often: 15 fps.
const PREVIEW_INTERVAL: Duration = Duration::from_millis(66);

/// The preview's width, roughly: frames are decimated by a whole step.
const PREVIEW_WIDTH: usize = 320;

/// Weight of each new sample in the displayed rates and timings.
const READOUT_SMOOTHING: f32 = 0.1;

/// How much of the tracker's recent readings is kept for calibration: the
/// longest capture (a sip's second at rest and ten seconds of watching)
/// with a second to spare. About 360 small samples at 30 fps.
const SAMPLE_HISTORY: Duration = Duration::from_secs(12);

/// What the tracker is doing, for the chip, the settings page and the dump.
#[derive(Debug, Clone, Default)]
pub struct HeadStatus {
    pub attention: Attention,
    pub camera: CameraState,
    /// Every camera found, for the settings page's picker.
    pub cameras: Vec<CameraInfo>,
    pub models: ModelState,
    pub link: LinkHealth,
    /// Frames processed per second.
    pub fps: f32,
    pub timings: Timings,
    /// The last frame's face confidence; zero when lost.
    pub face_conf: f32,
    /// The last frame's brows-eyes-nose confidence; zero when lost.
    pub upper_conf: f32,
    /// The last frame's mouth-and-chin confidence; zero when lost.
    pub lower_conf: f32,
    /// Whether the last step tracked a face against a centre — whether
    /// `centred` and the confidences are live rather than zeros.
    pub tracked: bool,
    /// The centred, filtered pose, `[yaw, pitch, roll, x, y, z]`.
    pub centred: [f32; 6],
    /// What the sim was last sent.
    pub output: [f32; 6],
    /// Whether a centre has been set yet.
    pub centre_set: bool,
    /// What the eyes said on the last frame, while they are read.
    pub gaze: Option<GazeFrame>,
    /// The yaw the eyes' lean added to the view, in degrees.
    pub lean: f32,
    /// The straight-road re-zero's shift of the fitted centre, in
    /// half-screens.
    pub rezero: f32,
    /// The measurement noise the eyes' fixation filter has learnt, in
    /// half-screens.
    pub gaze_noise: f32,
    /// What the camera has seen of the eyes over the last second — their
    /// width, the iris's radius, the light on them — while a face is
    /// tracked, the eyes read or not (`optics`).
    pub eye_view: Option<optics::EyeView>,
    /// The width of the format the camera would run in for the eyes, while
    /// it is open with control of its format; `None` shared, where the eyes
    /// get whatever format the other app chose.
    pub eye_format_width: Option<u32>,
    /// The eye recording's session folder, once a dot has been recorded
    /// into it.
    pub recording: Option<PathBuf>,
    /// The DLL's half of the shared memory.
    pub dll: DllReadout,
    /// The sim's polls per second, once a second has been measured.
    pub polls_per_second: Option<f32>,
    /// Timestamps of the camera's first frames, for `--head-dump`.
    pub first_frames: Vec<FrameStamp>,
    /// The last inference error, if a network failed on a frame.
    pub error: Option<String>,
    /// Whether the sim is running; `None` until the first check.
    pub sim_running: Option<bool>,
}

impl HeadStatus {
    /// The eyes' width corner to corner as the eyes' own camera format
    /// sees them — what eye tracking gets, whatever format head tracking
    /// alone runs in — with the light on them; `None` without a face.
    #[must_use]
    pub fn eyes_seen(&self) -> Option<(f32, f32)> {
        let view = self.eye_view?;
        Some((view.eye_px_at(self.eye_format_width), view.light))
    }
}

/// The few status facts the chip and the gaze marker draw from, cheap to
/// take every frame.
#[derive(Debug, Clone, Copy, Default)]
pub struct Summary {
    pub attention: Attention,
    pub camera_missing: bool,
    pub link_failed: bool,
    pub polls_per_second: Option<f32>,
    /// Whether the last step tracked a face against a centre.
    pub tracked: bool,
    /// The centred head pose, `[yaw, pitch, roll, x, y, z]`.
    pub centred: [f32; 6],
    /// What the eyes said on the last frame, while they are read.
    pub gaze: Option<GazeFrame>,
}

/// Where the networks are.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ModelState {
    /// Not needed yet.
    #[default]
    Idle,
    Loading(HeadQuality),
    Ready(HeadQuality),
    Failed(String),
}

/// Whether the tracker writes the shared memory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum LinkHealth {
    /// Not yet opened.
    #[default]
    Closed,
    /// Read-only — `--head-dump`, which must not fight a running overlay.
    ReadOnly,
    /// Writing every step.
    Writing,
    /// The mapping could not be created; the message is the system's.
    Failed(String),
}

/// Per-stage costs, smoothed, every one in milliseconds.
#[derive(Debug, Clone, Copy, Default)]
pub struct Timings {
    /// Copying the frame out of the camera's buffer.
    pub copy: f32,
    /// Cropping, resizing and normalising for the landmark model.
    pub crop: f32,
    /// The landmark model.
    pub landmarks: f32,
    /// The pose solve.
    pub pose: f32,
    /// Filter, attention state, mapping and the shared-memory write.
    pub tail: f32,
    /// The face detector, when it runs.
    pub detect: f32,
    /// Both eye crops, `MediaPipe` Iris on each and the decode, while the
    /// eyes are read through it.
    pub eyes: f32,
    /// The face mesh's crop, run and decode, while it is the iris source or
    /// the eyes are recorded.
    pub mesh: f32,
}

/// One of the camera's first frames: its number and when it came.
#[derive(Debug, Clone, Copy)]
pub struct FrameStamp {
    pub sequence: u64,
    /// Milliseconds after the first frame.
    pub after_ms: f32,
}

/// What was found in a frame, at preview scale, for the settings page.
///
/// Never the picture: the page draws these on black, so no camera pixel
/// leaves the tracker thread (Flynn, 2026-10-10: "blacked out and just show
/// the dots").
#[derive(Debug, Clone)]
pub struct Preview {
    pub width: usize,
    pub height: usize,
    /// The landmarks in preview pixels, with their confidence.
    pub points: Vec<[f32; 3]>,
    /// The face box in preview pixels: x, y, width, height.
    pub face: Option<[f32; 4]>,
}

/// How a tracker is run.
#[derive(Debug, Clone)]
pub struct Options {
    /// Whether it writes the shared memory. Off for `--head-dump`.
    pub write_link: bool,
    /// The sim's executable name, checked every few seconds for the
    /// settings page's "is iRacing running".
    pub sim_process: String,
    /// Whether the eyes are read whatever the settings say: `--head-dump`
    /// measures them.
    pub eyes: bool,
    /// Whether each eye is also read the second pass's whole way — its crop
    /// cut from this frame's landmarks, the network's centre against its
    /// own corners — for `--head-dump` to set beside the live reading. Two
    /// more runs of the eye network a frame.
    pub compare: bool,
}

/// What the eye recording should do on the tracker's next frames — see
/// [`eye_record`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RecordState {
    /// The folder sessions are made in; `None` is not recording.
    pub dir: Option<PathBuf>,
    /// The dot capture under way, whose frames are recorded.
    pub dot: Option<RecordDot>,
}

/// A dot capture as the recording labels its frames.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RecordDot {
    /// The capture's serial: a dot redone is a new capture.
    pub capture: u32,
    /// Which of `gaze_fit::DOTS`.
    pub index: usize,
    /// Where it is on the screen.
    pub at: ScreenPoint,
    /// When it appeared.
    pub since: Instant,
}

/// What the app and the two threads share.
#[derive(Debug)]
struct Shared {
    config: Mutex<HeadConfig>,
    status: Mutex<HeadStatus>,
    recentre: AtomicBool,
    frames: Arc<FrameSlot>,
    preview_wanted: AtomicBool,
    preview: Mutex<Option<Arc<Preview>>>,
    /// The last [`SAMPLE_HISTORY`] of readings, oldest first, for
    /// calibration captures.
    samples: Mutex<VecDeque<Sample>>,
    /// Whether something besides the settings wants the eyes read: the
    /// setup assistant's dots, or `--head-dump`.
    eyes_wanted: AtomicBool,
    /// Whether the sim says the car is on a straight, for the eyes'
    /// re-zero — see `gaze_fit::Rezero`.
    straight: AtomicBool,
    /// The eye recording, as the app last set it.
    recording: Mutex<RecordState>,
    write_link: bool,
    sim_process: String,
    /// See [`Options::compare`].
    compare: bool,
}

impl Shared {
    fn config(&self) -> HeadConfig {
        self.config.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn update(&self, change: impl FnOnce(&mut HeadStatus)) {
        change(&mut self.status.lock().unwrap_or_else(PoisonError::into_inner));
    }

    fn status(&self) -> HeadStatus {
        self.status.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn camera_missing(&self) -> bool {
        self.status.lock().unwrap_or_else(PoisonError::into_inner).camera.is_missing()
    }

    /// Keeps `sample`, forgetting any older than [`SAMPLE_HISTORY`].
    fn record(&self, sample: &Sample) {
        let mut samples = self.samples.lock().unwrap_or_else(PoisonError::into_inner);
        while samples.front().is_some_and(|oldest| sample.at.saturating_duration_since(oldest.at) > SAMPLE_HISTORY) {
            samples.pop_front();
        }
        samples.push_back(*sample);
    }
}

/// The app's handle on head tracking: settings in, status out.
///
/// Dropping it does not stop the threads — they live for the process and
/// idle while head tracking is off — so the app keeps one for its lifetime.
#[derive(Debug)]
pub struct HeadHandle {
    shared: Arc<Shared>,
}

impl HeadHandle {
    /// Starts the capture and tracker threads with `config`.
    pub fn spawn(config: &HeadConfig, options: Options) -> Self {
        let shared = Arc::new(Shared {
            config: Mutex::new(config.clone()),
            status: Mutex::new(HeadStatus::default()),
            recentre: AtomicBool::new(false),
            frames: Arc::new(FrameSlot::default()),
            preview_wanted: AtomicBool::new(false),
            preview: Mutex::new(None),
            samples: Mutex::new(VecDeque::new()),
            eyes_wanted: AtomicBool::new(options.eyes),
            straight: AtomicBool::new(false),
            recording: Mutex::new(RecordState::default()),
            write_link: options.write_link,
            sim_process: options.sim_process,
            compare: options.compare,
        });
        let capture_shared = Arc::clone(&shared);
        if let Err(error) =
            std::thread::Builder::new().name("head-capture".to_owned()).spawn(move || capture::run(&capture_shared))
        {
            println!("note: head tracking could not start its camera thread: {error}");
        }
        let tracker_shared = Arc::clone(&shared);
        if let Err(error) =
            std::thread::Builder::new().name("head-tracker".to_owned()).spawn(move || track(&tracker_shared))
        {
            println!("note: head tracking could not start its tracker thread: {error}");
        }
        Self { shared }
    }

    /// A copy of everything the tracker reports.
    pub fn status(&self) -> HeadStatus {
        self.shared.status()
    }

    /// What the status chip needs, without copying the rest.
    pub fn summary(&self) -> Summary {
        let status = self.shared.status.lock().unwrap_or_else(PoisonError::into_inner);
        Summary {
            attention: status.attention,
            camera_missing: status.camera.is_missing(),
            link_failed: matches!(status.link, LinkHealth::Failed(_)),
            polls_per_second: status.polls_per_second,
            tracked: status.tracked,
            centred: status.centred,
            gaze: status.gaze,
        }
    }

    /// Asks for the eyes to be read whatever the settings say — the setup
    /// assistant's dots — or stops asking.
    pub fn want_eyes(&self, wanted: bool) {
        self.shared.eyes_wanted.store(wanted, Ordering::Relaxed);
    }

    /// Tells the tracker whether the car is on a straight, for the eyes'
    /// re-zero.
    pub fn set_straight(&self, straight: bool) {
        self.shared.straight.store(straight, Ordering::Relaxed);
    }

    /// Tells the tracker what to record of the eyes.
    pub fn set_recording(&self, state: &RecordState) {
        let mut recording = self.shared.recording.lock().unwrap_or_else(PoisonError::into_inner);
        if *recording != *state {
            state.clone_into(&mut recording);
        }
    }

    /// Hands the tracker new settings; it picks them up on its next step.
    pub fn set_config(&self, config: &HeadConfig) {
        config.clone_into(&mut self.shared.config.lock().unwrap_or_else(PoisonError::into_inner));
    }

    /// Takes the current head pose as straight ahead.
    pub fn recentre(&self) {
        self.shared.recentre.store(true, Ordering::Relaxed);
    }

    /// Asks for (or stops asking for) the settings preview.
    pub fn want_preview(&self, wanted: bool) {
        self.shared.preview_wanted.store(wanted, Ordering::Relaxed);
        if !wanted {
            *self.shared.preview.lock().unwrap_or_else(PoisonError::into_inner) = None;
        }
    }

    /// The latest preview, if one is wanted and has been made.
    pub fn preview(&self) -> Option<Arc<Preview>> {
        self.shared.preview.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// The tracker's readings since `since`, oldest first — what a
    /// calibration capture measures. Kept for [`SAMPLE_HISTORY`].
    pub fn samples_since(&self, since: Instant) -> Vec<Sample> {
        let samples = self.shared.samples.lock().unwrap_or_else(PoisonError::into_inner);
        samples.iter().filter(|sample| sample.at >= since).copied().collect()
    }
}

/// The attention state machine's rules from the settings.
///
/// The tracker builds these every step, so a calibration or a slider applies
/// on the next frame; the settings page builds them to show the thresholds
/// in force. A settings file from before calibration gives exactly
/// [`Rules::default`], the plan's rules.
pub fn rules(config: &HeadConfig) -> Rules {
    let attention = &config.attention;
    Rules {
        drink_detection: config.drink_detection,
        look_away_yaw_deg: config.look_away_yaw,
        return_yaw_deg: attention.return_yaw,
        look_down_deg: attention.look_down,
        return_down_deg: attention.return_down,
        lean_out_mm: attention.lean_out_mm,
        return_lean_mm: attention.return_lean_mm,
        lean_back_mm: attention.lean_back_mm,
        lower_covered_below: attention.lower_covered_below,
        translation_limits_mm: [config.axes.x.limit, config.axes.y.limit, config.axes.z.limit],
    }
}

/// Opens Windows' camera privacy settings, where desktop apps' camera access
/// is switched on.
pub fn open_camera_privacy() {
    // SAFETY: both strings are static and NUL-terminated, there is no owner
    // window, and `ShellExecuteW` reads its arguments only during the call.
    let _ = unsafe {
        ShellExecuteW(None, w!("open"), w!("ms-settings:privacy-webcam"), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL)
    };
}

/// The tracker thread.
fn track(shared: &Shared) {
    lower_priority();
    let mut tracker = Tracker::new(shared);
    let mut frame = Frame::default();
    loop {
        let config = shared.config();
        if config.enabled {
            tracker.ensure_models(&config, shared);
            let arrived = shared.frames.take(&mut frame, FRAME_WAIT);
            tracker.step(arrived.then_some(&frame), &config, shared);
        } else {
            tracker.idle(shared);
        }
    }
}

/// Below-normal priority — not `EcoQoS`; see the module docs for why.
fn lower_priority() {
    // SAFETY: `GetCurrentThread` returns a pseudo-handle for this thread with
    // nothing to release, and a failure leaves the priority as it was.
    let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
}

/// An eye network's lifecycle: loaded the first time it is wanted, and
/// after a failure not retried until head tracking is switched on again.
#[derive(Debug)]
enum EyeNetwork {
    Unloaded,
    Loaded(Network),
    Failed,
}

impl EyeNetwork {
    /// Loads `file` from `assets\models` if it has not been tried yet,
    /// keeping a failure's message in `error`.
    fn ensure(&mut self, file: &str, error: &mut Option<String>) {
        if !matches!(self, Self::Unloaded) {
            return;
        }
        let loaded = crate::ui::find_asset_dir("models")
            .context("assets\\models was not found beside race-overlay.exe")
            .and_then(|folder| Network::load(&folder.join(file)));
        *self = match loaded {
            Ok(network) => Self::Loaded(network),
            Err(failure) => {
                *error = Some(format!("{failure:#}"));
                Self::Failed
            }
        };
    }

    /// Clears a failure, so the next want tries again.
    fn retry(&mut self) {
        if matches!(self, Self::Failed) {
            *self = Self::Unloaded;
        }
    }
}

/// Everything the tracker thread keeps from step to step.
struct Tracker {
    /// The shared memory, if open: written when `write` is set, read always.
    shared_memory: Option<&'static HeadLink>,
    write: bool,
    /// The tracker's clock zero.
    epoch: Instant,
    detector: Option<Network>,
    landmarker: Option<(HeadQuality, Network)>,
    /// A quality whose model failed to load, so it is not retried every step.
    failed_quality: Option<HeadQuality>,
    /// `MediaPipe` Iris, once the eyes are read through it or recorded.
    iris_network: EyeNetwork,
    /// The face mesh, once it is the iris source or the eyes are recorded.
    mesh_network: EyeNetwork,
    /// The face networks' 3×224×224 input, reused.
    input: Vec<f32>,
    /// `MediaPipe` Iris's two 3×64×64 eye crops, reused.
    iris_inputs: [Vec<f32>; 2],
    /// The same, cut the second pass's way for `--head-dump`'s comparison.
    compare_inputs: [Vec<f32>; 2],
    /// The face mesh's 3×256×256 input, reused.
    mesh_input: Vec<f32>,
    /// The face mesh's region for the next frame, from this one's mesh.
    mesh_roi: Option<FaceRoi>,
    /// The eye recording's session, once a dot has been recorded, and the
    /// folder it was made in.
    recorder: Option<(PathBuf, Recorder)>,
    /// A folder the recording could not be started in, so it is not
    /// retried every frame.
    record_failed: Option<PathBuf>,
    /// The eye corners held still, while the eyes are read.
    canthi: CanthusSmoother,
    /// The same with a One Euro filter on the corners as well, for
    /// `--head-dump`'s comparison.
    canthi_filtered: CanthusSmoother,
    /// The eyes between frames.
    gaze: Gaze,
    /// What the eyes said on the last frame, while they are read.
    gaze_frame: Option<GazeFrame>,
    /// What the camera sees of the eyes — width, iris, light — averaged.
    eye_seen: optics::Seen,
    /// The view's lean toward the eyes.
    lean: Lean,
    /// The lean last added, in degrees of yaw.
    lean_deg: f32,
    /// The fitted centre's straight-road re-zero.
    rezero: Rezero,
    /// The face being tracked: the last landmarks' box, next frame's crop.
    face: Option<FaceBox>,
    /// The last face seen and when, for preferring it on reacquisition.
    last_face: Option<(FaceBox, u64)>,
    /// The last frame's landmarks, for the preview.
    last_landmarks: Option<Landmarks>,
    last_detect_ms: Option<u64>,
    solver: PoseSolver,
    filter: PoseFilter,
    centre: Centre,
    machine: Machine,
    /// The last filtered raw pose: what a recentre takes as straight ahead.
    raw: Option<[f32; 6]>,
    /// Whether the last step ran switched on.
    enabled: bool,
    /// The switch-off ease: when it began and from where.
    easing_off: Option<(Instant, [f32; 6])>,
    off_written: bool,
    /// The DLL's recentre counter as last seen.
    sim_recentres: Option<u32>,
    polls: PollMeter,
    timings: Timings,
    fps: f32,
    /// The last processed frame's number and capture time.
    last_frame: Option<(u64, Instant)>,
    preview_at: Option<Instant>,
    error: Option<String>,
}

impl Tracker {
    fn new(shared: &Shared) -> Self {
        let shared_memory = if shared.write_link {
            match link::open_host() {
                Ok(opened) => {
                    shared.update(|status| status.link = LinkHealth::Writing);
                    Some(opened)
                }
                Err(error) => {
                    let message = format!("{error:#}");
                    shared.update(|status| status.link = LinkHealth::Failed(message));
                    None
                }
            }
        } else {
            shared.update(|status| status.link = LinkHealth::ReadOnly);
            link::open_existing().ok().flatten()
        };
        Self {
            shared_memory,
            write: shared.write_link,
            epoch: Instant::now(),
            detector: None,
            landmarker: None,
            failed_quality: None,
            iris_network: EyeNetwork::Unloaded,
            mesh_network: EyeNetwork::Unloaded,
            input: vec![0.0; 3 * model::INPUT_SIZE * model::INPUT_SIZE],
            iris_inputs: [vec![0.0; iris::IRIS_INPUT_LEN], vec![0.0; iris::IRIS_INPUT_LEN]],
            compare_inputs: [vec![0.0; iris::IRIS_INPUT_LEN], vec![0.0; iris::IRIS_INPUT_LEN]],
            mesh_input: vec![0.0; mesh::MESH_INPUT_LEN],
            mesh_roi: None,
            recorder: None,
            record_failed: None,
            canthi: CanthusSmoother::default(),
            canthi_filtered: CanthusSmoother::filtered(canthi::SETTLE_SECS),
            gaze: Gaze::default(),
            gaze_frame: None,
            eye_seen: optics::Seen::default(),
            lean: Lean::default(),
            lean_deg: 0.0,
            rezero: Rezero::default(),
            face: None,
            last_face: None,
            last_landmarks: None,
            last_detect_ms: None,
            solver: PoseSolver::default(),
            filter: PoseFilter::default(),
            centre: Centre::default(),
            machine: Machine::default(),
            raw: None,
            enabled: false,
            easing_off: None,
            off_written: false,
            sim_recentres: None,
            polls: PollMeter::default(),
            timings: Timings::default(),
            fps: 0.0,
            last_frame: None,
            preview_at: None,
            error: None,
        }
    }

    /// Milliseconds on the tracker's clock.
    fn millis(&self, now: Instant) -> u64 {
        u64::try_from(now.saturating_duration_since(self.epoch).as_millis()).unwrap_or(u64::MAX)
    }

    /// Loads the detector and the landmark model in force if they are not
    /// loaded yet, swapping the landmark model when the quality changes, and
    /// the eye networks the eyes want.
    ///
    /// With the eyes read, the landmark model is Accurate whatever the
    /// Quality setting says — see the module docs.
    fn ensure_models(&mut self, config: &HeadConfig, shared: &Shared) {
        let eyes = wants_eyes(config, shared);
        if eyes {
            let recording = recording_a_dot(shared);
            if config.gaze.iris_source == IrisSource::Iris || recording {
                self.iris_network.ensure(model::IRIS_FILE, &mut self.error);
            }
            if config.gaze.iris_source == IrisSource::Mesh || recording {
                self.mesh_network.ensure(model::FACE_MESH_FILE, &mut self.error);
            }
        }
        let quality = if eyes { HeadQuality::Accurate } else { config.quality };
        let loaded = self.landmarker.as_ref().map(|(loaded, _)| *loaded);
        if (loaded == Some(quality) && self.detector.is_some()) || self.failed_quality == Some(quality) {
            return;
        }
        shared.update(|status| status.models = ModelState::Loading(quality));
        match load_models(quality, &mut self.detector) {
            Ok(landmarker) => {
                self.landmarker = Some((quality, landmarker));
                self.failed_quality = None;
                shared.update(|status| status.models = ModelState::Ready(quality));
            }
            Err(error) => {
                self.failed_quality = Some(quality);
                let message = format!("{error:#}");
                shared.update(|status| status.models = ModelState::Failed(message));
            }
        }
    }

    /// One tracking step: a frame if one came, the state machine either way,
    /// and the link and status written.
    fn step(&mut self, frame: Option<&Frame>, config: &HeadConfig, shared: &Shared) {
        let now = Instant::now();
        let now_ms = self.millis(now);
        if !self.enabled {
            self.switch_on();
        }
        self.handle_recentre(shared, now_ms);
        let straight = shared.straight.load(Ordering::Relaxed);
        let eyes = wants_eyes(config, shared).then(|| EyesWanted {
            straight,
            record: shared.recording.lock().unwrap_or_else(PoisonError::into_inner).clone(),
            now,
            compare: shared.compare,
        });
        let observed = frame.and_then(|frame| self.observe(frame, config, eyes.as_ref(), now_ms));
        self.keep_recorder(eyes.as_ref().and_then(|eyes| eyes.record.dir.as_ref()), shared);
        if let Some(frame) = frame {
            self.note_frame(frame);
        }
        if shared.camera_missing() {
            self.machine.force_away(now_ms);
        }
        let tail = Instant::now();
        let output = self.machine.step(now_ms, observed.as_ref(), &rules(config));
        let attention = self.machine.attention();
        self.write(attention.link_state(), output);
        self.timings.tail = smooth(self.timings.tail, millis_since(tail));
        let dll = self.shared_memory.map_or_else(DllReadout::default, HeadLink::dll_readout);
        let polls = self.shared_memory.and_then(|_| self.polls.sample(dll.poll_count, now));
        let (fps, timings, centre_set) = (self.fps, self.timings, self.centre.is_established());
        let (gaze_frame, lean, rezero, gaze_noise) =
            (self.gaze_frame, self.lean_deg, self.rezero.shift(), self.gaze.noise());
        let eye_view = self.eye_seen.view(now_ms);
        let error = self.error.clone();
        if frame.is_some() {
            let face = observed.map(|signals| Reading {
                pose: signals.pose,
                upper_conf: signals.upper_conf,
                lower_conf: signals.lower_conf,
            });
            shared.record(&Sample { at: now, face, gaze: gaze_frame });
        }
        shared.update(|status| {
            status.attention = attention;
            status.fps = fps;
            status.timings = timings;
            status.face_conf = observed.map_or(0.0, |signals| signals.face_conf);
            status.upper_conf = observed.map_or(0.0, |signals| signals.upper_conf);
            status.lower_conf = observed.map_or(0.0, |signals| signals.lower_conf);
            status.tracked = observed.is_some();
            status.centred = observed.map_or([0.0; 6], |signals| signals.pose);
            status.output = output;
            status.centre_set = centre_set;
            status.gaze = gaze_frame;
            status.lean = lean;
            status.rezero = rezero;
            status.gaze_noise = gaze_noise;
            status.eye_view = eye_view;
            status.dll = dll;
            status.polls_per_second = polls;
            status.error = error;
        });
        if let Some(frame) = frame {
            self.publish_preview(frame, shared, now);
        }
    }

    /// Starts afresh: a new centre, Away, nothing tracked.
    fn switch_on(&mut self) {
        self.enabled = true;
        self.centre.restart();
        self.machine = Machine::default();
        self.face = None;
        self.last_landmarks = None;
        self.solver.reset();
        self.filter = PoseFilter::default();
        self.raw = None;
        self.easing_off = None;
        self.off_written = false;
        self.canthi.reset();
        self.canthi_filtered.reset();
        self.gaze.restart();
        self.gaze_frame = None;
        self.eye_seen.reset();
        self.lean = Lean::default();
        self.lean_deg = 0.0;
        self.rezero.clear();
        self.mesh_roi = None;
        // Switching off and on is the way to retry a model that failed.
        self.failed_quality = None;
        self.iris_network.retry();
        self.mesh_network.retry();
        self.record_failed = None;
    }

    /// A switched-off step: ease to centre, then say "off" once, then wait.
    fn idle(&mut self, shared: &Shared) {
        let now = Instant::now();
        if self.enabled {
            self.enabled = false;
            self.easing_off = Some((now, self.machine.output()));
            self.off_written = false;
            self.face = None;
            self.last_landmarks = None;
            self.gaze_frame = None;
            // A recording session ends with head tracking.
            self.recorder = None;
            shared.update(|status| status.recording = None);
        }
        if let Some((started, from)) = self.easing_off {
            let progress =
                (now.saturating_duration_since(started).as_secs_f32() / SWITCH_OFF_EASE.as_secs_f32()).min(1.0);
            let mut output = from;
            for value in &mut output {
                *value *= 1.0 - progress;
            }
            self.write(LinkState::Away, output);
            if progress >= 1.0 {
                self.easing_off = None;
            }
            std::thread::sleep(SWITCH_OFF_STEP);
            return;
        }
        if !self.off_written {
            self.write(LinkState::Off, [0.0; 6]);
            self.off_written = true;
            shared.update(|status| {
                status.attention = Attention::Away;
                status.fps = 0.0;
                status.output = [0.0; 6];
                status.tracked = false;
                status.gaze = None;
                status.lean = 0.0;
                status.eye_view = None;
            });
        }
        std::thread::sleep(IDLE_WAIT);
    }

    /// Writes the host block, if this tracker is the link's writer.
    fn write(&self, state: LinkState, output: [f32; 6]) {
        if !self.write {
            return;
        }
        if let Some(shared_memory) = self.shared_memory {
            shared_memory.publish(&HostBlock {
                state,
                heartbeat_ms: link::tick_ms(),
                pose: Pose::from_array(head_link::apply_signs(output)),
            });
        }
    }

    /// Recentres on a request from the app (bind or button) or the sim.
    fn handle_recentre(&mut self, shared: &Shared, now_ms: u64) {
        let asked = shared.recentre.swap(false, Ordering::Relaxed);
        let from_sim = self.sim_asked_to_recentre();
        if (asked || from_sim)
            && let Some(raw) = self.raw
        {
            self.centre.recentre(raw);
            // The eyes rest where they looked as the head's centre was
            // taken: the same second, the same straight-ahead look.
            self.gaze.take_rest();
            self.machine.smooth_recentre(now_ms);
        }
    }

    /// Whether the DLL's recentre counter moved since the last look.
    fn sim_asked_to_recentre(&mut self) -> bool {
        let Some(shared_memory) = self.shared_memory else {
            return false;
        };
        let count = shared_memory.dll_readout().recentre_requests;
        self.sim_recentres.replace(count).is_some_and(|previous| previous != count)
    }

    /// Runs the networks and the solve on one frame — the eyes too, when
    /// they are wanted — and returns what it says; `None` when the face is
    /// lost for this frame (or there is no centre yet).
    fn observe(
        &mut self,
        frame: &Frame,
        config: &HeadConfig,
        eyes: Option<&EyesWanted>,
        now_ms: u64,
    ) -> Option<Signals> {
        self.last_landmarks = None;
        self.gaze_frame = None;
        let acquiring = self.face.is_none();
        let face = match self.face {
            Some(face) => face,
            None => self.find_face(frame, now_ms)?,
        };
        let Some(crop) = Crop::for_face(&face, frame.width, frame.height) else {
            self.lose_face();
            return None;
        };
        let started = Instant::now();
        model::preprocess(frame, crop, &mut self.input);
        self.timings.crop = smooth(self.timings.crop, millis_since(started));
        let started = Instant::now();
        let landmarks = self.run_landmarks(crop);
        self.timings.landmarks = smooth(self.timings.landmarks, millis_since(started));
        let needed = if acquiring { TRACK_START_CONFIDENCE } else { TRACK_KEEP_CONFIDENCE };
        let Some(landmarks) = landmarks.filter(|landmarks| landmarks.face_conf >= needed) else {
            self.lose_face();
            return None;
        };
        let bounds = landmarks.bounds();
        self.face = Some(bounds);
        self.last_face = Some((bounds, now_ms));
        self.last_landmarks = Some(landmarks);
        self.see_eyes(frame, &landmarks.points, now_ms);
        let started = Instant::now();
        let camera = Camera::for_frame(frame.width, frame.height);
        let solved = self.solver.solve(&landmarks.points, camera, f64::from(crop.scale()));
        self.timings.pose = smooth(self.timings.pose, millis_since(started));
        let filtered = self.filter.filter(now_ms, solved?.to_raw(), filter::min_cutoff_for(config.smoothing));
        self.raw = Some(filtered);
        let tracking = self.machine.attention() == Attention::Tracking;
        let steady = landmarks.face_conf >= STEADY_CONFIDENCE;
        let had_centre = self.centre.is_established();
        self.centre.observe(now_ms, filtered, steady, tracking, config.auto_centre_drift);
        let centred = self.centre.centred(filtered);
        let canthi = if eyes.is_some() {
            self.canthi.observe(now_ms, &landmarks.points)
        } else {
            self.canthi.reset();
            None
        };
        let filtered = if eyes.is_some_and(|eyes| eyes.compare) {
            self.canthi_filtered.observe(now_ms, &landmarks.points)
        } else {
            self.canthi_filtered.reset();
            None
        };
        let gaze = eyes.zip(canthi).and_then(|(eyes, canthi)| {
            let gaze = self.read_eyes(frame, &landmarks, &canthi, &centred, config, eyes, now_ms);
            self.trace_filtered(filtered.as_ref());
            gaze
        });
        if !self.centre.is_established() {
            return None;
        }
        if !had_centre {
            // The automatic centre was just taken from the last steady
            // second: the eyes' rest is taken from the same second.
            self.gaze.take_rest();
        } else if gaze.is_some() {
            self.gaze.settle_rest(now_ms, &centred);
        }
        let leans = config.gaze.leans();
        let eyes_now = gaze.map_or_else(LeanEyes::default, |gaze| LeanEyes {
            fixation: gaze.fixation,
            both_across: gaze.both_across(),
            moving: gaze.moving,
        });
        self.lean_deg = self.lean.step(now_ms, &eyes_now, centred[0], &config.gaze);
        // With the eyes leaning the view, the first degrees of head turn
        // come in softly, so the small head drift that goes with a glance
        // does not double the eyes' lean.
        let shaped = if leans { mapping::soften_glance(centred) } else { centred };
        let mut output = mapping::map_pose(shaped, config);
        if config.axes.yaw.enabled {
            let cap = config.axes.yaw.cap.abs();
            output[0] = (output[0] + self.lean_deg).clamp(-cap, cap);
        }
        // The marker alone only draws: the eyes act on attention only when
        // they are switched on.
        let acting = gaze.filter(|_| config.gaze.enabled);
        Some(Signals {
            face_conf: landmarks.face_conf,
            upper_conf: landmarks.upper_conf(),
            lower_conf: landmarks.lower_conf(),
            at_edge: near_edge(&bounds, frame, EDGE_MARGIN, MIN_FACE_FRACTION),
            clear_of_edge: !near_edge(&bounds, frame, CLEAR_MARGIN, CLEAR_FACE_FRACTION),
            pose: centred,
            output,
            gaze_on_screen: acting.and_then(|gaze| gaze.on_screen),
        })
    }

    /// Reads both eyes from `frame` — cut and read against the held
    /// `canthi` — through the iris source in force, maps them with the
    /// head's `centred` pose, keeps the result for the status, and records
    /// the frame if a recorded dot is showing. `None` when the source's
    /// network is not loaded.
    #[expect(clippy::too_many_arguments, reason = "one frame's every input to the eyes, gathered where they are made")]
    fn read_eyes(
        &mut self,
        frame: &Frame,
        landmarks: &Landmarks,
        canthi: &Canthi,
        centred: &[f32; 6],
        config: &HeadConfig,
        eyes: &EyesWanted,
        now_ms: u64,
    ) -> Option<GazeFrame> {
        let source = config.gaze.iris_source;
        let recording = eyes.record.dir.as_ref().and(eyes.record.dot).filter(|dot| {
            eyes.now.saturating_duration_since(dot.since) <= gaze_fit::DOT_SETTLE + gaze_fit::DOT_HOLD + RECORD_GRACE
        });
        let (crops, iris_shapes) = if source == IrisSource::Iris || recording.is_some() {
            let started = Instant::now();
            let crops = iris::cut(frame, &canthi.smoothed, &mut self.iris_inputs);
            let shapes = self.run_iris(&crops);
            self.timings.eyes = smooth(self.timings.eyes, millis_since(started));
            (crops, shapes)
        } else {
            ([None, None], [None, None])
        };
        let mesh = if source == IrisSource::Mesh || recording.is_some() {
            let started = Instant::now();
            let mesh = self.run_mesh(frame, landmarks);
            self.timings.mesh = smooth(self.timings.mesh, millis_since(started));
            mesh
        } else {
            None
        };
        if let Some(dot) = recording {
            let shapes = Shapes { crops, iris: iris_shapes, mesh: mesh.as_ref() };
            self.record(dot, eyes, frame, landmarks, canthi, centred, &shapes, now_ms);
        }
        let loaded = match source {
            IrisSource::Iris => matches!(self.iris_network, EyeNetwork::Loaded(_)),
            IrisSource::Mesh => matches!(self.mesh_network, EyeNetwork::Loaded(_)),
        };
        if !loaded {
            return None;
        }
        let shapes = match source {
            IrisSource::Iris => iris_shapes,
            IrisSource::Mesh => mesh.map_or([None, None], |mesh| mesh.eyes),
        };
        let readings = [0, 1].map(|eye| {
            let shape = shapes[eye]?;
            // The crop's own dark blob, while the live reading takes it in
            // (`gaze::DARK_SHARE`; the eye evaluator decides).
            let dark = (gaze::DARK_SHARE > 0.0 && source == IrisSource::Iris)
                .then(|| crops[eye].zip(shape.iris_fit()))
                .flatten()
                .and_then(|(crop, fit)| {
                    iris::dark_centre(&self.iris_inputs[eye], &crop, fit.centre, fit.radius, iris::DARK_THRESHOLD)
                });
            shape.reading_toward(canthi.smoothed[eye], dark, gaze::DARK_SHARE)
        });
        let map = config
            .gaze
            .fit
            .as_ref()
            .map_or(Map::Default, |fit| Map::Fitted(Fit { shift: self.rezero.shift(), ..Fit::from_config(fit) }));
        let mut observed = self.gaze.observe(now_ms, readings, centred, &map);
        let radii: Vec<f32> = observed.eyes.iter().flatten().filter(|eye| eye.seen()).map(|eye| eye.iris_px).collect();
        if !radii.is_empty() {
            let count = f32::from(u8::try_from(radii.len()).unwrap_or(u8::MAX));
            self.eye_seen.observe_iris(now_ms, radii.iter().sum::<f32>() / count);
        }
        if matches!(map, Map::Fitted(_)) {
            self.rezero.step(now_ms, eyes.straight, observed.fixation);
        }
        let second_pass = if eyes.compare { self.read_second_pass(frame, canthi) } else { [None, None] };
        observed.traces = [0, 1].map(|eye| {
            let trace = shapes[eye].and_then(|shape| EyeTrace::of(&shape, canthi.smoothed[eye], canthi.raw[eye]))?;
            Some(EyeTrace { second_pass: second_pass[eye], ..trace })
        });
        self.gaze_frame = Some(observed);
        Some(observed)
    }

    /// Notes what the camera sees of the eyes on a tracked frame — their
    /// width between this frame's landmark canthi and the light on the
    /// squares their crops would be cut from — whether or not the eyes are
    /// read: the setup assistant's camera step and the front page say what
    /// it allows (`optics`), and the capture thread nudges the exposure by
    /// it.
    fn see_eyes(&mut self, frame: &Frame, points: &[model::Landmark; model::LANDMARK_COUNT], now_ms: u64) {
        let (mut width, mut light, mut eyes) = (0.0_f32, 0.0_f32, 0.0_f32);
        for (index, [first, second]) in canthi::CANTHI.iter().enumerate() {
            let corner = |at: usize| points.get(at).map(|point| [point.x, point.y]);
            let Some(crop) = corner(*first).zip(corner(*second)).and_then(|(a, b)| EyeCrop::around(a, b, index == 1))
            else {
                continue;
            };
            width += crop.side / iris::CROP_SCALE;
            light += iris::frame_light(frame, &crop);
            eyes += 1.0;
        }
        if eyes > 0.0 {
            self.eye_seen.observe(now_ms, width / eyes, light / eyes, frame.width);
        }
    }

    /// Adds to the last frame's traces the iris read against the canthi
    /// held and filtered as well, for `--head-dump`.
    fn trace_filtered(&mut self, filtered: Option<&Canthi>) {
        let (Some(filtered), Some(frame)) = (filtered, self.gaze_frame.as_mut()) else {
            return;
        };
        for (trace, [first, second]) in frame.traces.iter_mut().flatten().zip(filtered.smoothed) {
            // The trace keeps the fitted iris centre in pixels: read it again
            // against these corners, in the image's axes as live.
            let width = (second[0] - first[0]).hypot(second[1] - first[1]);
            let middle = [f32::midpoint(first[0], second[0]), f32::midpoint(first[1], second[1])];
            trace.filtered =
                (width > 0.0).then(|| [(trace.iris[0] - middle[0]) / width, (trace.iris[1] - middle[1]) / width]);
        }
    }

    /// Each eye read the second pass's whole way, for `--head-dump`: the
    /// crop cut from this frame's landmark canthi, the network's centre
    /// against its own corners. Its (across, down).
    fn read_second_pass(&mut self, frame: &Frame, canthi: &Canthi) -> [Option<[f32; 2]>; 2] {
        let crops = iris::cut(frame, &canthi.raw, &mut self.compare_inputs);
        std::mem::swap(&mut self.iris_inputs, &mut self.compare_inputs);
        let shapes = self.run_iris(&crops);
        std::mem::swap(&mut self.iris_inputs, &mut self.compare_inputs);
        shapes.map(|shape| {
            let reading = shape?.contour_reading()?;
            Some([reading.across, reading.down])
        })
    }

    /// `MediaPipe` Iris on both eyes' inputs, decoded through their crops.
    fn run_iris(&mut self, crops: &[Option<EyeCrop>; 2]) -> [Option<EyeShape>; 2] {
        let EyeNetwork::Loaded(network) = &mut self.iris_network else {
            return [None, None];
        };
        let mut shapes = [None, None];
        let mut failure = None;
        for ((shape, crop), input) in shapes.iter_mut().zip(crops).zip(&self.iris_inputs) {
            let Some(crop) = crop else {
                continue;
            };
            let decoded = network.run_shaped(iris::IRIS_SHAPE, input).and_then(|outputs| {
                let contour = model::output_named(&outputs, iris::CONTOUR_OUTPUT)?;
                let found = model::output_named(&outputs, iris::IRIS_OUTPUT)?;
                Ok(crop.decode(contour, found))
            });
            match decoded {
                Ok(found) => *shape = found,
                Err(error) => failure = Some(format!("{error:#}")),
            }
        }
        if failure.is_some() {
            self.error = failure;
        }
        shapes
    }

    /// The face mesh on the region its last frame left (or the landmarks'
    /// when it left none), decoded, the next frame's region kept.
    fn run_mesh(&mut self, frame: &Frame, landmarks: &Landmarks) -> Option<MeshEyes> {
        let EyeNetwork::Loaded(network) = &mut self.mesh_network else {
            return None;
        };
        let roi = self.mesh_roi.or_else(|| FaceRoi::from_landmarks(&landmarks.points))?;
        roi.sample_into(frame, &mut self.mesh_input);
        let decoded = network.run_shaped(mesh::MESH_SHAPE, &self.mesh_input).and_then(|outputs| {
            let points = model::output_named(&outputs, mesh::LANDMARKS_OUTPUT)?;
            let score =
                model::output_named(&outputs, mesh::SCORE_OUTPUT)?.first().copied().unwrap_or(f32::NEG_INFINITY);
            Ok(mesh::decode(points, score, &roi))
        });
        match decoded {
            Ok(found) => {
                self.mesh_roi = found.as_ref().and_then(|found| found.next);
                found
            }
            Err(error) => {
                self.error = Some(format!("{error:#}"));
                self.mesh_roi = None;
                None
            }
        }
    }

    /// Hands one frame of a recorded dot to the recording, starting its
    /// session on the first.
    #[expect(clippy::too_many_arguments, reason = "one frame's every measurement, gathered where they are made")]
    fn record(
        &mut self,
        dot: RecordDot,
        eyes: &EyesWanted,
        frame: &Frame,
        landmarks: &Landmarks,
        canthi: &Canthi,
        centred: &[f32; 6],
        shapes: &Shapes<'_>,
        now_ms: u64,
    ) {
        let Some(dir) = eyes.record.dir.as_ref() else {
            return;
        };
        if self.recorder.as_ref().is_none_or(|(folder, _)| folder != dir) && self.record_failed.as_ref() != Some(dir) {
            self.recorder = None;
            match Recorder::start(dir) {
                Ok(recorder) => self.recorder = Some((dir.clone(), recorder)),
                Err(error) => {
                    self.error = Some(format!("the eye recording could not start: {error:#}"));
                    self.record_failed = Some(dir.clone());
                }
            }
        }
        let Some((_, recorder)) = &self.recorder else {
            return;
        };
        let since = eyes.now.saturating_duration_since(dot.since);
        let crops = [0, 1].map(|eye| shapes.crops[eye].map(|crop| (crop, iris::rgb_of(&self.iris_inputs[eye]))));
        recorder.record(RecordFrame {
            capture: dot.capture,
            dot: dot.index,
            at: dot.at,
            since_dot_ms: u64::try_from(since.as_millis()).unwrap_or(u64::MAX),
            ms: now_ms,
            pose: *centred,
            frame_size: [frame.width, frame.height],
            crops,
            iris: shapes.iris,
            mesh: shapes.mesh.map(|mesh| (mesh.eyes, mesh.score)),
            canthi: canthi.smoothed,
            landmarks: landmarks.points.iter().map(|point| [point.x, point.y, point.conf]).collect(),
        });
    }

    /// Ends the recording's session once the app stops asking for it, and
    /// reports the session's folder.
    fn keep_recorder(&mut self, dir: Option<&PathBuf>, shared: &Shared) {
        if self.recorder.as_ref().is_some_and(|(folder, _)| Some(folder) != dir) {
            self.recorder = None;
        }
        if dir.is_none() {
            self.record_failed = None;
        }
        let session = self.recorder.as_ref().map(|(_, recorder)| recorder.session().to_owned());
        shared.update(|status| {
            if status.recording != session {
                status.recording = session;
            }
        });
    }

    /// Runs the landmark model on the prepared input and decodes it.
    fn run_landmarks(&mut self, crop: Crop) -> Option<Landmarks> {
        let (_, network) = self.landmarker.as_mut()?;
        let decoded = network.run(&self.input).and_then(|outputs| {
            let values = model::output_values(&outputs, 0)?;
            model::decode_landmarks(values, crop).context("the landmark model's output is the wrong size")
        });
        self.remember_error(decoded)
    }

    /// Runs the detector on the whole frame and picks a face; the detector
    /// runs at most every [`AWAY_DETECT_INTERVAL_MS`] while Away.
    fn find_face(&mut self, frame: &Frame, now_ms: u64) -> Option<FaceBox> {
        let away = self.machine.attention() == Attention::Away;
        if away && self.last_detect_ms.is_some_and(|last| now_ms.saturating_sub(last) < AWAY_DETECT_INTERVAL_MS) {
            return None;
        }
        self.last_detect_ms = Some(now_ms);
        let started = Instant::now();
        model::preprocess(frame, Crop::whole(frame.width, frame.height), &mut self.input);
        let detector = self.detector.as_mut()?;
        let detected = detector.run(&self.input).and_then(|outputs| {
            let scores = model::output_values(&outputs, 0)?;
            let pooled = model::output_values(&outputs, 1)?;
            Ok(model::decode_detections(scores, pooled, frame.width, frame.height))
        });
        self.timings.detect = smooth(self.timings.detect, millis_since(started));
        let faces = self.remember_error(detected)?;
        self.choose_face(&faces, now_ms)
    }

    /// Keeps the last inference error for the status, passing the value on.
    fn remember_error<T>(&mut self, result: anyhow::Result<T>) -> Option<T> {
        match result {
            Ok(value) => Some(value),
            Err(error) => {
                self.error = Some(format!("{error:#}"));
                None
            }
        }
    }

    /// The face to track among `faces`: the one overlapping the face just
    /// lost, if it was lost recently, else the largest.
    fn choose_face(&self, faces: &[FaceBox], now_ms: u64) -> Option<FaceBox> {
        let recent = self.last_face.filter(|(_, at)| now_ms.saturating_sub(*at) <= REACQUIRE_OVERLAP_MS);
        if let Some((previous, _)) = recent {
            let overlapping = faces
                .iter()
                .copied()
                .filter(|face| face.overlap(&previous) > 0.0)
                .max_by(|first, second| first.overlap(&previous).total_cmp(&second.overlap(&previous)));
            if overlapping.is_some() {
                return overlapping;
            }
        }
        faces.iter().copied().max_by(|first, second| first.area().total_cmp(&second.area()))
    }

    /// Forgets the tracked face, so the next frame runs the detector.
    fn lose_face(&mut self) {
        self.face = None;
        self.mesh_roi = None;
        self.canthi.reset();
        self.solver.reset();
    }

    /// Frame rate and copy time.
    fn note_frame(&mut self, frame: &Frame) {
        if let Some((sequence, at)) = self.last_frame
            && frame.sequence > sequence
        {
            let interval = frame.captured_at.saturating_duration_since(at).as_secs_f32();
            if interval > 0.0 {
                self.fps = smooth(self.fps, 1.0 / interval);
            }
        }
        self.last_frame = Some((frame.sequence, frame.captured_at));
        self.timings.copy = smooth(self.timings.copy, frame.copy_ms);
    }

    /// Makes a preview for the settings page, if one is wanted and due.
    fn publish_preview(&mut self, frame: &Frame, shared: &Shared, now: Instant) {
        if !shared.preview_wanted.load(Ordering::Relaxed) {
            return;
        }
        if self.preview_at.is_some_and(|at| now.saturating_duration_since(at) < PREVIEW_INTERVAL) {
            return;
        }
        self.preview_at = Some(now);
        let preview = Arc::new(build_preview(frame, self.last_landmarks.as_ref(), self.face));
        *shared.preview.lock().unwrap_or_else(PoisonError::into_inner) = Some(preview);
    }
}

/// Whether the eyes are to be read: the settings ask (the eyes switched on,
/// or the marker), or something else does — the setup assistant's dots,
/// `--head-dump`.
fn wants_eyes(config: &HeadConfig, shared: &Shared) -> bool {
    config.gaze.wants_eyes() || shared.eyes_wanted.load(Ordering::Relaxed)
}

/// Whether a dot capture is being recorded: the recording switched on (as it
/// is by default while the eyes are tuned) and a dot showing. Only then are
/// both eye networks wanted for it — not while driving with the switch on.
fn recording_a_dot(shared: &Shared) -> bool {
    let recording = shared.recording.lock().unwrap_or_else(PoisonError::into_inner);
    recording.dir.is_some() && recording.dot.is_some()
}

/// What the eye networks found on one frame, for the recording.
struct Shapes<'a> {
    /// Each eye's crop, where one was cut.
    crops: [Option<EyeCrop>; 2],
    /// `MediaPipe` Iris's shapes.
    iris: [Option<EyeShape>; 2],
    /// The face mesh's, when it ran.
    mesh: Option<&'a MeshEyes>,
}

/// What a step with the eyes wanted carries to them.
#[derive(Debug, Clone)]
struct EyesWanted {
    /// The sim's word that the car is on a straight.
    straight: bool,
    /// The eye recording as the app last set it.
    record: RecordState,
    /// The step's time, which the dots are timed against.
    now: Instant,
    /// See [`Options::compare`].
    compare: bool,
}

/// A dot's frames are recorded this long past its hold, as the capture
/// itself waits for them.
const RECORD_GRACE: Duration = Duration::from_millis(150);

/// Loads the detector into `detector` unless it is already there, then the
/// landmark model for `quality`. A loaded detector is kept even when the
/// landmark model then fails.
fn load_models(quality: HeadQuality, detector: &mut Option<Network>) -> anyhow::Result<Network> {
    let folder = crate::ui::find_asset_dir("models").context("assets\\models was not found beside race-overlay.exe")?;
    if detector.is_none() {
        *detector = Some(Network::load(&folder.join(model::DETECTOR_FILE))?);
    }
    Network::load(&folder.join(model::landmark_file(quality)))
}

/// Whether a face is within `margin` (a fraction of the frame) of an edge,
/// or narrower than `min_width` of the frame: leaning out of the seat or
/// walking away, at one strictness or the other.
fn near_edge(face: &FaceBox, frame: &Frame, margin: f32, min_width: f32) -> bool {
    let width = pixels(frame.width);
    let height = pixels(frame.height);
    face.x < margin * width
        || face.y < margin * height
        || face.x + face.width > (1.0 - margin) * width
        || face.y + face.height > (1.0 - margin) * height
        || face.width < min_width * width
}

/// The landmarks and box of `frame`, scaled to preview size.
fn build_preview(frame: &Frame, landmarks: Option<&Landmarks>, face: Option<FaceBox>) -> Preview {
    let step = (frame.width / PREVIEW_WIDTH).max(1);
    let width = frame.width / step;
    let height = frame.height / step;
    let scale = 1.0 / pixels(step);
    let points = landmarks.map_or_else(Vec::new, |landmarks| {
        landmarks.points.iter().map(|point| [point.x * scale, point.y * scale, point.conf]).collect()
    });
    let face = face.map(|face| [face.x * scale, face.y * scale, face.width * scale, face.height * scale]);
    Preview { width, height, points, face }
}

/// Polls per second from the DLL's counter, measured over a second or more.
#[derive(Debug, Default)]
struct PollMeter {
    last: Option<(u32, Instant)>,
    rate: Option<f32>,
}

impl PollMeter {
    fn sample(&mut self, count: u32, now: Instant) -> Option<f32> {
        match self.last {
            Some((previous, at)) => {
                let seconds = now.saturating_duration_since(at).as_secs_f32();
                if seconds >= 1.0 {
                    let polls = u16::try_from(count.wrapping_sub(previous)).unwrap_or(u16::MAX);
                    self.rate = Some(f32::from(polls) / seconds);
                    self.last = Some((count, now));
                }
            }
            None => self.last = Some((count, now)),
        }
        self.rate
    }
}

/// An exponentially smoothed readout; the first sample is taken as is.
fn smooth(previous: f32, sample: f32) -> f32 {
    if previous <= 0.0 || !previous.is_finite() { sample } else { previous + (sample - previous) * READOUT_SMOOTHING }
}

/// Milliseconds since `started`.
fn millis_since(started: Instant) -> f32 {
    started.elapsed().as_secs_f32() * 1000.0
}

/// A pixel count as a float; frames are far below 65 535 pixels a side.
fn pixels(count: usize) -> f32 {
    f32::from(u16::try_from(count).unwrap_or(u16::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn face(x: f32, y: f32, size: f32) -> FaceBox {
        FaceBox { x, y, width: size, height: size }
    }

    #[test]
    fn a_face_at_the_frame_edge_or_far_away_is_not_trusted() {
        let frame = Frame::solid(640, 480, [0; 4]);
        let at_edge = |face: FaceBox| near_edge(&face, &frame, EDGE_MARGIN, MIN_FACE_FRACTION);
        let clear = |face: FaceBox| !near_edge(&face, &frame, CLEAR_MARGIN, CLEAR_FACE_FRACTION);
        assert!(!at_edge(face(250.0, 150.0, 150.0)) && clear(face(250.0, 150.0, 150.0)));
        assert!(at_edge(face(5.0, 150.0, 150.0)), "within 4 % of the left edge");
        assert!(at_edge(face(250.0, 400.0, 150.0)), "off the bottom");
        assert!(at_edge(face(300.0, 200.0, 45.0)), "narrower than 8 % of the frame");
        assert!(!at_edge(face(32.0, 150.0, 150.0)) && !clear(face(32.0, 150.0, 150.0)), "between the two margins");
    }

    #[test]
    fn the_preview_carries_the_box_at_preview_scale_and_no_pixels() {
        let frame = Frame::solid(640, 480, [10, 20, 30, 255]);
        let preview = build_preview(&frame, None, Some(face(100.0, 50.0, 200.0)));
        assert_eq!((preview.width, preview.height), (320, 240));
        assert!(preview.points.is_empty(), "no landmarks were given");
        let [x, _, width, _] = preview.face.expect("the box is carried over");
        assert!((x - 50.0).abs() < 1e-4 && (width - 100.0).abs() < 1e-4);
    }

    #[test]
    fn polls_are_counted_over_a_second() {
        let mut meter = PollMeter::default();
        let start = Instant::now();
        assert_eq!(meter.sample(100, start), None);
        assert_eq!(meter.sample(130, start + Duration::from_millis(500)), None, "not a second yet");
        let rate = meter.sample(160, start + Duration::from_secs(1)).expect("a second has passed");
        assert!((rate - 60.0).abs() < 1e-3);
        let wrapped = meter.sample(1, start + Duration::from_secs(2)).expect("the counter wraps");
        assert!(wrapped > 0.0 && wrapped < 100_000.0);
    }

    #[test]
    fn a_settings_file_from_before_calibration_runs_the_plans_rules() {
        assert_eq!(rules(&HeadConfig::default()), Rules::default());
        let old: crate::config::OverlayConfig =
            toml::from_str("[head]\nenabled = true\ndrink_detection = false\n").expect("a pre-calibration file loads");
        assert_eq!(rules(&old.head), Rules { drink_detection: false, ..Rules::default() });
        assert_eq!(rules(&old.head).thresholds(), Rules::default().thresholds());
    }

    #[test]
    fn readings_are_kept_for_a_capture_and_no_longer() {
        let shared = Shared {
            config: Mutex::new(HeadConfig::default()),
            status: Mutex::new(HeadStatus::default()),
            recentre: AtomicBool::new(false),
            frames: Arc::new(FrameSlot::default()),
            preview_wanted: AtomicBool::new(false),
            preview: Mutex::new(None),
            samples: Mutex::new(VecDeque::new()),
            eyes_wanted: AtomicBool::new(false),
            straight: AtomicBool::new(false),
            recording: Mutex::new(RecordState::default()),
            write_link: false,
            sim_process: String::new(),
            compare: false,
        };
        let start = Instant::now();
        for second in 0..20 {
            shared.record(&Sample { at: start + Duration::from_secs(second), face: None, gaze: None });
        }
        let handle = HeadHandle { shared: Arc::new(shared) };
        let kept = handle.samples_since(start);
        assert_eq!(kept.len(), 13, "twelve seconds back from the newest, inclusive");
        assert_eq!(kept.first().map(|sample| sample.at), Some(start + Duration::from_secs(7)));
        assert_eq!(handle.samples_since(start + Duration::from_secs(18)).len(), 2);
    }

    #[test]
    fn readouts_settle_rather_than_jump() {
        assert!((smooth(0.0, 12.0) - 12.0).abs() < f32::EPSILON, "the first sample is taken as is");
        let next = smooth(12.0, 22.0);
        assert!(next > 12.0 && next < 22.0);
    }
}
