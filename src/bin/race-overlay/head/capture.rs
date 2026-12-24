// Rust guideline compliant 2026-02-16

//! The webcam, through `WinRT` `MediaCapture` and a `MediaFrameReader`.
//!
//! Windows Media Foundation does the camera work: it opens the device, picks
//! up MJPEG or NV12 from it and hands over BGRA8 frames, so no codec or
//! capture crate is needed. The capture thread here owns the camera and
//! nothing else — it opens it, watches it, and reopens it — while frames
//! arrive on `WinRT`'s own thread, which copies each into a [`FrameSlot`] and
//! signals the tracker.
//!
//! # Which camera, which format
//!
//! The configured device if it is present, else the first colour camera, and
//! the status says when it fell back. The format is chosen by
//! [`choose_mode`]: the highest frame rate with a height of 480–720, then
//! 1280×720 at 30, then anything at 30 or more, then whatever there is —
//! frame rate matters more than pixels, since a face 60–90 cm away is far
//! wider than the 224-pixel crop the landmark model uses.
//!
//! The eyes are the exception: an iris is about ten pixels across at
//! 640×480 and 25–30 at 1080p, and the eyes' error is set by those pixels.
//! So while the settings want the eyes (switched on, or the marker),
//! [`choose_mode_for_eyes`] takes the most pixels the camera offers at
//! 30 fps or more; the landmark crop is resized to 224 pixels either way, so
//! only the eye crops and the frame copy pay for it. Switching the eyes on
//! or off in the settings reopens the camera in the other format — the
//! settings only, not the setup assistant's dots, which read the eyes in
//! whatever format is open, so a head-only setup never changes the camera.
//! [`list_modes`] is `--head-cameras`: every camera and every format it
//! offers.
//!
//! # Sharing
//!
//! The camera is opened for exclusive control so the format can be set. If
//! another app — OBS, Discord — already owns it, it is reopened shared and
//! read-only, in whatever format that app chose.
//!
//! # The eyes' exposure
//!
//! With the eyes on and the face washed out (`head::optics`: the eye crops
//! over 160 of 255 for three seconds), the camera is asked for one stop
//! less exposure than its own automatic choice ([`lower_exposure`]), and
//! given that choice back when the eyes go off, when the face then reads
//! too dark, or when the camera is closed. Best-effort, like the exposure
//! priority: a camera without the control, or one that refuses, is left
//! alone and its note says so. Only with control of the camera. A run that
//! quits with the exposure lowered is put right by the next one to open
//! the camera ([`nudge_marker`]).
//!
//! # Latest wins
//!
//! The slot holds one frame. A frame arriving while the tracker is still on
//! the previous one replaces whatever is waiting: frames are dropped, never
//! queued, because a late frame is worth less than a fresh one.
//!
//! # Losing it
//!
//! Any capture error, a device-removed event, or five seconds without a
//! frame closes the camera; the thread tries again every two seconds. Windows
//! refusing camera access to desktop apps is reported as such, since only
//! the user can change it.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use windows::Foundation::TypedEventHandler;
use windows::Graphics::Imaging::{BitmapBufferAccessMode, BitmapPixelFormat, BitmapPlaneDescription, SoftwareBitmap};
use windows::Media::Capture::Frames::{
    MediaFrameArrivedEventArgs, MediaFrameFormat, MediaFrameReader, MediaFrameReaderAcquisitionMode,
    MediaFrameReaderStartStatus, MediaFrameSource, MediaFrameSourceGroup, MediaFrameSourceKind,
};
use windows::Media::Capture::{
    MediaCapture, MediaCaptureFailedEventHandler, MediaCaptureInitializationSettings, MediaCaptureMemoryPreference,
    MediaCaptureSharingMode, MediaStreamType, StreamingCaptureMode,
};
use windows::Media::MediaProperties::MediaEncodingSubtypes;
use windows::Win32::Foundation::E_ACCESSDENIED;
use windows::Win32::Media::DirectShow::{IAMCameraControl, IBaseFilter, ICreateDevEnum};
use windows::Win32::Media::KernelStreaming::{
    KSPROPERTY_CAMERACONTROL_AUTO_EXPOSURE_PRIORITY, KSPROPERTY_CAMERACONTROL_FLAGS_MANUAL,
};
use windows::Win32::System::Com::StructuredStorage::IPropertyBag;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IEnumMoniker, IMoniker};
use windows::Win32::System::Variant::{VARIANT, VT_BSTR, VariantClear};
use windows::Win32::System::WinRT::{IMemoryBufferByteAccess, RO_INIT_MULTITHREADED, RoInitialize};
use windows::core::{GUID, HSTRING, Interface, w};

use super::{Shared, optics};

/// How often the capture thread looks at the camera and the settings.
const WATCH_INTERVAL: Duration = Duration::from_millis(250);

/// How long after a failure before the camera is tried again.
const REACQUIRE_INTERVAL: Duration = Duration::from_secs(2);

/// How long without a single frame before an open camera counts as lost.
///
/// Long enough for a camera's first frame after opening, which can take a
/// second or two while it settles its exposure; short enough that a stalled
/// device is reopened before the driver wonders why the chip says HOLD.
const STALL_TIMEOUT: Duration = Duration::from_secs(5);

/// How often the list of cameras for the settings page is refreshed.
const LISTING_INTERVAL: Duration = Duration::from_secs(10);

/// How many of a camera's first frames are timestamped for `--head-dump`.
const FIRST_FRAMES: u64 = 10;

/// How often this thread checks whether the sim is running.
///
/// The check enumerates every process, which is why it lives on this mostly
/// idle background thread and not the overlay's render thread, and why it is
/// only every few seconds: the answer only changes when the sim starts or
/// stops.
const SIM_CHECK_INTERVAL: Duration = Duration::from_secs(5);

/// One camera frame: BGRA8, rows packed.
#[derive(Debug, Clone)]
pub struct Frame {
    pub width: usize,
    pub height: usize,
    /// `width * height * 4` bytes, top row first, blue-green-red-alpha.
    pub bgra: Vec<u8>,
    /// Frames delivered since the camera opened; the first is 1.
    pub sequence: u64,
    /// When the frame was copied out of the reader.
    pub captured_at: Instant,
    /// How long that copy took, in milliseconds.
    pub copy_ms: f32,
}

impl Default for Frame {
    fn default() -> Self {
        Self { width: 0, height: 0, bgra: Vec::new(), sequence: 0, captured_at: Instant::now(), copy_ms: 0.0 }
    }
}

#[cfg(test)]
impl Frame {
    /// A frame of one colour, for tests.
    pub fn solid(width: usize, height: usize, pixel: [u8; 4]) -> Self {
        Self { width, height, bgra: pixel.repeat(width * height), ..Self::default() }
    }
}

/// The latest-wins hand-off between the camera's thread and the tracker's.
#[derive(Debug, Default)]
pub struct FrameSlot {
    latest: Mutex<Latest>,
    arrived: Condvar,
    /// The camera's first frames' numbers and arrival times, stamped as they
    /// come — not as the tracker gets round to them, which skips frames.
    first: Mutex<Vec<(u64, Instant)>>,
}

/// What the slot holds: one frame, and whether the tracker has seen it.
#[derive(Debug, Default)]
struct Latest {
    frame: Frame,
    fresh: bool,
}

impl FrameSlot {
    /// Lets `fill` write the waiting frame in place, and wakes the tracker if
    /// it did. `fill` returns whether it wrote a whole frame.
    fn store(&self, fill: impl FnOnce(&mut Frame) -> bool) {
        let mut latest = self.latest.lock().unwrap_or_else(PoisonError::into_inner);
        if fill(&mut latest.frame) {
            latest.fresh = true;
            drop(latest);
            self.arrived.notify_one();
        }
    }

    /// Notes the arrival of one of a camera's first [`FIRST_FRAMES`] frames;
    /// frame 1 starts the list afresh.
    fn stamp(&self, sequence: u64, at: Instant) {
        if sequence > FIRST_FRAMES {
            return;
        }
        let mut first = self.first.lock().unwrap_or_else(PoisonError::into_inner);
        if sequence == 1 {
            first.clear();
        }
        first.push((sequence, at));
    }

    /// The first frames' numbers, in milliseconds after the first.
    fn first_frames(&self) -> Vec<super::FrameStamp> {
        let first = self.first.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(&(_, start)) = first.first() else {
            return Vec::new();
        };
        first
            .iter()
            .map(|&(sequence, at)| super::FrameStamp {
                sequence,
                after_ms: at.saturating_duration_since(start).as_secs_f32() * 1000.0,
            })
            .collect()
    }

    /// Waits up to `timeout` for a frame the tracker has not seen, and swaps
    /// it into `into` — the tracker's old buffer goes back to be refilled, so
    /// neither side allocates per frame. Returns whether a frame came.
    pub fn take(&self, into: &mut Frame, timeout: Duration) -> bool {
        let latest = self.latest.lock().unwrap_or_else(PoisonError::into_inner);
        let (mut latest, _) = self
            .arrived
            .wait_timeout_while(latest, timeout, |latest| !latest.fresh)
            .unwrap_or_else(PoisonError::into_inner);
        if !latest.fresh {
            return false;
        }
        latest.fresh = false;
        std::mem::swap(&mut latest.frame, into);
        true
    }
}

/// A camera the settings page can offer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CameraInfo {
    /// The source group's id: stable for a device, opaque to people.
    pub id: String,
    /// The name Windows shows for it.
    pub name: String,
}

/// What the capture thread is doing, for the chip and the settings page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum CameraState {
    /// Head tracking is off, so the camera is closed.
    #[default]
    Off,
    /// Opening a camera.
    Opening,
    /// Delivering frames.
    Open {
        name: String,
        /// The format in use, e.g. `640×480 @ 60 fps (MJPG)`.
        format: String,
        /// Anything the driver should know: a fallback camera, a shared format.
        note: Option<String>,
    },
    /// No colour camera is enumerated.
    NoCamera,
    /// Windows' privacy settings block camera access for desktop apps.
    Denied,
    /// Something else went wrong; the message is the system's.
    Failed(String),
}

impl CameraState {
    /// Whether the camera is unusable: what the chip calls NO CAMERA.
    pub fn is_missing(&self) -> bool {
        matches!(self, Self::NoCamera | Self::Denied | Self::Failed(_))
    }
}

/// A capture format, for [`choose_mode`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    pub fps: f64,
}

impl Mode {
    fn pixels(self) -> u64 {
        u64::from(self.width) * u64::from(self.height)
    }
}

/// Which of `modes` to capture in, by the plan's order of preference.
///
/// 1. the highest frame rate with a height of 480–720 (so 640×480 at 60 beats
///    1280×720 at 30), fewest pixels on a tie;
/// 2. 1280×720 at 30;
/// 3. the highest frame rate of 30 or more, fewest pixels on a tie;
/// 4. the first there is.
///
/// Rule 2 can only matter when nothing has a height of 480–720, which a
/// 1280×720 mode has — it is kept because it is the plan's order, and costs
/// nothing.
pub fn choose_mode(modes: &[Mode]) -> Option<usize> {
    let best_of = |accept: &dyn Fn(Mode) -> bool| {
        modes
            .iter()
            .enumerate()
            .filter(|(_, mode)| accept(**mode))
            .max_by(|(_, first), (_, second)| {
                first.fps.total_cmp(&second.fps).then_with(|| second.pixels().cmp(&first.pixels()))
            })
            .map(|(index, _)| index)
    };
    best_of(&|mode| (480..=720).contains(&mode.height))
        .or_else(|| {
            modes.iter().position(|mode| mode.width == 1280 && mode.height == 720 && (mode.fps - 30.0).abs() < 0.5)
        })
        .or_else(|| best_of(&|mode| mode.fps >= 29.5))
        .or_else(|| (!modes.is_empty()).then_some(0))
}

/// Which of `modes` to capture in while the eyes are read: the most pixels
/// at 30 fps or more, the higher frame rate on a tie; failing that,
/// [`choose_mode`]'s choice.
pub fn choose_mode_for_eyes(modes: &[Mode]) -> Option<usize> {
    modes
        .iter()
        .enumerate()
        .filter(|(_, mode)| mode.fps >= 29.5)
        .max_by(|(_, first), (_, second)| {
            first.pixels().cmp(&second.pixels()).then_with(|| first.fps.total_cmp(&second.fps))
        })
        .map(|(index, _)| index)
        .or_else(|| choose_mode(modes))
}

/// One format a camera offers, for `--head-cameras`.
#[derive(Debug, Clone, PartialEq)]
pub struct ModeInfo {
    pub mode: Mode,
    /// The encoding: `MJPG`, `YUY2`, `NV12`…
    pub subtype: String,
}

/// One camera's formats, or why they could not be read.
#[derive(Debug, Clone)]
pub struct CameraModes {
    pub camera: CameraInfo,
    pub modes: Result<Vec<ModeInfo>, String>,
    /// The format it is delivering now, as [`describe`] puts it.
    pub current: Option<String>,
    /// Its exposure control, as [`describe_exposure`] puts it: what the
    /// eyes' exposure nudge has to work with.
    pub exposure: Option<String>,
}

/// Every colour camera and every format it offers — `--head-cameras`.
///
/// Each camera is opened shared and read-only, so this never takes a camera
/// from an app using it (the overlay included) and never changes its
/// format; it only reads the list the driver publishes.
///
/// # Errors
/// The system's message if the cameras cannot be enumerated at all.
pub fn list_modes() -> Result<Vec<CameraModes>, String> {
    // SAFETY: initialises this thread's WinRT apartment, multithreaded; a
    // thread that already has one keeps it, and the error is then ignored.
    let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
    let sources = colour_sources().map_err(|error| error.message())?;
    Ok(sources
        .iter()
        .map(|source| {
            let read = || -> windows::core::Result<(Vec<ModeInfo>, String, String)> {
                let settings = MediaCaptureInitializationSettings::new()?;
                settings.SetSourceGroup(&source.group)?;
                settings.SetSharingMode(MediaCaptureSharingMode::SharedReadOnly)?;
                settings.SetMemoryPreference(MediaCaptureMemoryPreference::Cpu)?;
                settings.SetStreamingCaptureMode(StreamingCaptureMode::Video)?;
                let capture = MediaCapture::new()?;
                capture.InitializeWithSettingsAsync(&settings)?.join()?;
                let frame_source = capture.FrameSources()?.Lookup(&source.source_id)?;
                let modes = formats(&frame_source)?
                    .into_iter()
                    .map(|(mode, format)| ModeInfo { mode, subtype: format.Subtype().unwrap_or_default().to_string() })
                    .collect();
                let current = describe(&frame_source.CurrentFormat()?);
                let exposure = describe_exposure(&capture);
                let _ = capture.Close();
                Ok((modes, current, exposure))
            };
            let camera = source.info.clone();
            match read() {
                Ok((modes, current, exposure)) => {
                    CameraModes { camera, modes: Ok(modes), current: Some(current), exposure: Some(exposure) }
                }
                Err(error) => CameraModes { camera, modes: Err(error.message()), current: None, exposure: None },
            }
        })
        .collect())
}

/// The capture thread: keeps the configured camera open while head tracking
/// is on, and closed while it is off.
pub(super) fn run(shared: &Shared) {
    // Mostly asleep between quarter-second checks; the frames themselves
    // arrive on WinRT's threads. A good neighbour to the sim — see `perf`.
    crate::perf::mark_background_thread();
    // SAFETY: initialises this thread's WinRT apartment, multithreaded, which
    // every capture object below is created and released in. A failure here
    // surfaces as the first capture call failing, which is reported.
    let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
    let mut camera: Option<Camera> = None;
    let mut retry_at = Instant::now();
    let mut list_at = Instant::now();
    let mut sim_check_at = Instant::now();
    loop {
        let config = shared.config();
        if !config.enabled {
            // Dropping the camera releases the device for other apps, with
            // any exposure nudge given back.
            camera = None;
            shared.update(|status| {
                status.camera = CameraState::Off;
                status.eye_format_width = None;
            });
            std::thread::sleep(WATCH_INTERVAL);
            continue;
        }
        let now = Instant::now();
        if now >= sim_check_at {
            sim_check_at = now + SIM_CHECK_INTERVAL;
            let running = !shared.sim_process.is_empty() && crate::focus::is_process_running(&shared.sim_process);
            shared.update(|status| status.sim_running = Some(running));
        }
        if now >= list_at {
            list_at = now + LISTING_INTERVAL;
            if let Ok(sources) = colour_sources() {
                let cameras: Vec<CameraInfo> = sources.into_iter().map(|source| source.info).collect();
                // A fallback camera gives way once the chosen one is plugged
                // back in.
                let chosen_is_back = cameras.iter().any(|listed| listed.id == config.camera_id);
                if chosen_is_back && camera.as_ref().is_some_and(Camera::is_fallback) {
                    camera = None;
                    retry_at = now;
                }
                shared.update(|status| status.cameras = cameras);
            }
        }
        let for_eyes = config.gaze.wants_eyes();
        if let Some(open) = camera.as_mut() {
            if open.requested_id == config.camera_id && open.for_eyes == for_eyes && open.is_healthy(now) {
                let first_frames = shared.frames.first_frames();
                let light =
                    shared.status.lock().unwrap_or_else(PoisonError::into_inner).eye_view.map(|view| view.light);
                let renoted = open.nudge_exposure(light, now).then(|| open.state());
                shared.update(|status| {
                    status.first_frames = first_frames;
                    if let Some(state) = renoted {
                        status.camera = state;
                    }
                });
                std::thread::sleep(WATCH_INTERVAL);
                continue;
            }
            // Failed, stalled, no longer the camera asked for, or the eyes
            // switched and with them the format wanted: close it and try
            // again straight away.
            camera = None;
            retry_at = now;
        }
        if now < retry_at {
            std::thread::sleep(WATCH_INTERVAL);
            continue;
        }
        // The first attempt after switching on says so; a retry after a
        // failure keeps showing the failure until something better happens.
        shared.update(|status| {
            if status.camera == CameraState::Off {
                status.camera = CameraState::Opening;
            }
        });
        match Camera::open(&config.camera_id, &shared.frames, for_eyes) {
            Ok(opened) => {
                let (state, eye_width) = (opened.state(), opened.eye_width);
                shared.update(|status| {
                    status.camera = state;
                    status.eye_format_width = eye_width;
                });
                camera = Some(opened);
            }
            Err(state) => {
                shared.update(|status| {
                    status.camera = state;
                    status.eye_format_width = None;
                });
                retry_at = now + REACQUIRE_INTERVAL;
            }
        }
    }
}

/// An open camera with its frame reader running.
///
/// Dropping it stops the reader, unhooks the handlers, gives back an
/// exposure the eyes lowered and releases the device.
#[derive(Debug)]
struct Camera {
    capture: MediaCapture,
    reader: MediaFrameReader,
    arrived_token: i64,
    failed_token: i64,
    /// Set by the device-failed handler.
    failed: Arc<AtomicBool>,
    /// Frames delivered, from the arrival handler.
    delivered: Arc<AtomicU64>,
    /// The configured id this was opened for, which may not be its own when
    /// it is the fallback.
    requested_id: String,
    /// Whether it was opened in the eyes' format.
    for_eyes: bool,
    /// Whether this process controls it — not shared with another app,
    /// whose camera's settings are its own.
    exclusive: bool,
    /// The width of the format the eyes would take, with control of the
    /// format; `None` shared.
    eye_width: Option<u32>,
    /// This camera's own source-group id.
    id: String,
    name: String,
    format: String,
    note: Option<String>,
    /// The exposure nudge for the eyes (`optics::Nudge`), the exposure to
    /// give back while it is lowered, and what the camera note says of it.
    nudge: optics::Nudge,
    held: Option<ExposureHeld>,
    exposure_note: Option<String>,
    /// When it was opened: the nudge's clock.
    opened_at: Instant,
    /// The delivered count last seen, and when it last moved.
    progress: (u64, Instant),
}

/// The camera's exposure before the eyes lowered it.
#[derive(Debug, Clone, Copy, PartialEq)]
struct ExposureHeld {
    /// Whether it was the camera's own automatic exposure.
    automatic: bool,
    /// Its value then, in the control's units.
    value: f64,
}

/// Why a camera could not be opened in one sharing mode.
#[derive(Debug)]
enum OpenFailure {
    /// Windows refused access; retrying in the other mode will not help.
    Denied,
    /// Anything else, with the system's message.
    Other(String),
}

impl From<windows::core::Error> for OpenFailure {
    fn from(error: windows::core::Error) -> Self {
        if error.code() == E_ACCESSDENIED { Self::Denied } else { Self::Other(error.message()) }
    }
}

/// A colour source on one camera.
struct ColourSource {
    group: MediaFrameSourceGroup,
    source_id: HSTRING,
    info: CameraInfo,
}

impl Camera {
    /// Opens the camera `requested_id` names, or the first if it is absent or
    /// empty: exclusively with the preferred format, else shared read-only.
    ///
    /// Any refusal of exclusive control — including access denied, which is
    /// also what another app holding the camera can look like — falls back
    /// to shared mode; only a refusal there too is reported as Windows'
    /// privacy switch. `for_eyes` picks the eyes' format.
    fn open(requested_id: &str, slot: &Arc<FrameSlot>, for_eyes: bool) -> Result<Self, CameraState> {
        let sources = colour_sources().map_err(|error| CameraState::Failed(error.message()))?;
        let configured = sources.iter().position(|source| !requested_id.is_empty() && source.info.id == requested_id);
        let Some(source) = sources.get(configured.unwrap_or(0)) else {
            return Err(CameraState::NoCamera);
        };
        let fallback = (!requested_id.is_empty() && configured.is_none())
            .then(|| format!("Using {}; the selected camera was not found", source.info.name));
        let opened = Self::open_with(source, MediaCaptureSharingMode::ExclusiveControl, slot, for_eyes)
            .or_else(|_exclusive| Self::open_with(source, MediaCaptureSharingMode::SharedReadOnly, slot, for_eyes));
        match opened {
            Ok(mut camera) => {
                requested_id.clone_into(&mut camera.requested_id);
                camera.for_eyes = for_eyes;
                camera.note = match (fallback, camera.note.take()) {
                    (Some(fallback), Some(shared)) => Some(format!("{fallback}. {shared}")),
                    (fallback, shared) => fallback.or(shared),
                };
                Ok(camera)
            }
            Err(OpenFailure::Denied) => Err(CameraState::Denied),
            Err(OpenFailure::Other(message)) => Err(CameraState::Failed(message)),
        }
    }

    /// One attempt at opening `source` in `mode` and starting its reader.
    fn open_with(
        source: &ColourSource,
        mode: MediaCaptureSharingMode,
        slot: &Arc<FrameSlot>,
        for_eyes: bool,
    ) -> Result<Self, OpenFailure> {
        let exclusive = mode == MediaCaptureSharingMode::ExclusiveControl;
        // Before the camera is opened: once the frame server holds it for this
        // process, a second client is not let near its controls.
        let priority = if exclusive { uvc_priority_off(&source.info.id) } else { Err(String::new()) };
        let settings = MediaCaptureInitializationSettings::new()?;
        settings.SetSourceGroup(&source.group)?;
        settings.SetSharingMode(mode)?;
        settings.SetMemoryPreference(MediaCaptureMemoryPreference::Cpu)?;
        settings.SetStreamingCaptureMode(StreamingCaptureMode::Video)?;
        let capture = MediaCapture::new()?;
        capture.InitializeWithSettingsAsync(&settings)?.join()?;
        let frame_source = capture.FrameSources()?.Lookup(&source.source_id)?;
        let (note, eye_width) = if exclusive {
            if let Some(format) = preferred_format(&frame_source, for_eyes)? {
                frame_source.SetFormatAsync(&format)?.join()?;
            }
            let modes: Vec<Mode> = formats(&frame_source)?.into_iter().map(|(mode, _)| mode).collect();
            let eye_width = choose_mode_for_eyes(&modes).and_then(|index| modes.get(index)).map(|mode| mode.width);
            let mut note = exposure_note(priority, &capture);
            if let Some(leftover) = give_back_leftover_nudge(&capture, &source.info.id) {
                note = format!("{note}; {leftover}");
            }
            (note, eye_width)
        } else {
            ("Shared with another app, in its format".to_owned(), None)
        };
        let format = describe(&frame_source.CurrentFormat()?);
        let subtype = MediaEncodingSubtypes::Bgra8()?;
        let reader = capture.CreateFrameReaderWithSubtypeAsync(&frame_source, &subtype)?.join()?;
        reader.SetAcquisitionMode(MediaFrameReaderAcquisitionMode::Realtime)?;
        let failed = Arc::new(AtomicBool::new(false));
        let delivered = Arc::new(AtomicU64::new(0));
        let failed_token = capture.Failed(&MediaCaptureFailedEventHandler::new({
            let failed = Arc::clone(&failed);
            move |_, _| {
                failed.store(true, Ordering::Relaxed);
                Ok(())
            }
        }))?;
        let on_frame = TypedEventHandler::<MediaFrameReader, MediaFrameArrivedEventArgs>::new({
            let slot = Arc::clone(slot);
            let delivered = Arc::clone(&delivered);
            move |sender, _| {
                if let Some(reader) = sender.as_ref() {
                    // A frame that cannot be copied is simply skipped; the
                    // next one will do, and a dead camera is caught by the
                    // stall timeout.
                    let _ = copy_latest(reader, &slot, &delivered);
                }
                Ok(())
            }
        });
        let arrived_token = reader.FrameArrived(&on_frame)?;
        let status = reader.StartAsync()?.join()?;
        if status != MediaFrameReaderStartStatus::Success {
            return Err(OpenFailure::Other(format!("the camera would not start ({status:?})")));
        }
        Ok(Self {
            capture,
            reader,
            arrived_token,
            failed_token,
            failed,
            delivered,
            requested_id: String::new(),
            for_eyes: false,
            exclusive,
            eye_width,
            id: source.info.id.clone(),
            name: source.info.name.clone(),
            format,
            note: Some(note),
            nudge: optics::Nudge::default(),
            held: None,
            exposure_note: None,
            opened_at: Instant::now(),
            progress: (0, Instant::now()),
        })
    }

    /// The camera as the status shows it, its note followed by the exposure
    /// nudge's.
    fn state(&self) -> CameraState {
        let note = match (&self.note, &self.exposure_note) {
            (Some(note), Some(exposure)) => Some(format!("{note}; {exposure}")),
            (note, exposure) => note.clone().or_else(|| exposure.clone()),
        };
        CameraState::Open { name: self.name.clone(), format: self.format.clone(), note }
    }

    /// One look at the exposure nudge (`optics::Nudge`): the eyes are on if
    /// this camera was opened in their format, and `light` is the face's as
    /// the tracker last saw it. Best-effort, like the exposure priority at
    /// open: a camera that cannot is left as it is, and the note says why.
    /// Only with control of the camera — shared, its exposure is the other
    /// app's. Returns whether the note changed.
    fn nudge_exposure(&mut self, light: Option<f32>, now: Instant) -> bool {
        if !self.exclusive {
            return false;
        }
        let now_ms = u64::try_from(now.saturating_duration_since(self.opened_at).as_millis()).unwrap_or(u64::MAX);
        let words = match self.nudge.step(now_ms, self.for_eyes, light) {
            optics::Exposure::Hold => return false,
            optics::Exposure::Lower => match lower_exposure(&self.capture) {
                Ok(held) => {
                    self.held = Some(held);
                    remember_nudge(&self.id, true);
                    format!("exposure one stop down for the eyes: the face read {:.0}/255", light.unwrap_or(f32::NAN))
                }
                Err(reason) => {
                    self.nudge.declined();
                    format!("exposure left as it is for the eyes ({reason})")
                }
            },
            optics::Exposure::Restore => {
                let outcome = self.held.take().map(|held| give_back_exposure(&self.capture, held));
                remember_nudge(&self.id, false);
                match outcome {
                    Some(Err(reason)) => format!("the exposure could not be given back ({reason})"),
                    _ => "exposure back on automatic: the face read too dark".to_owned(),
                }
            }
        };
        self.exposure_note = Some(words);
        true
    }

    /// Whether this is a stand-in for a configured camera that was absent.
    fn is_fallback(&self) -> bool {
        !self.requested_id.is_empty() && self.id != self.requested_id
    }

    /// Whether the camera is still delivering: not failed, and a frame within
    /// [`STALL_TIMEOUT`].
    fn is_healthy(&mut self, now: Instant) -> bool {
        if self.failed.load(Ordering::Relaxed) {
            return false;
        }
        let delivered = self.delivered.load(Ordering::Relaxed);
        if delivered != self.progress.0 {
            self.progress = (delivered, now);
        }
        now.saturating_duration_since(self.progress.1) < STALL_TIMEOUT
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        // Best effort, in order: give back a lowered exposure, stop
        // delivering, stop the stream, unhook, and let the device go. Each
        // can fail on a camera that has already gone, which is exactly when
        // this runs; none of it is worth reporting.
        if let Some(held) = self.held.take()
            && give_back_exposure(&self.capture, held).is_ok()
        {
            remember_nudge(&self.id, false);
        }
        let _ = self.reader.RemoveFrameArrived(self.arrived_token);
        if let Ok(stopping) = self.reader.StopAsync() {
            let _ = stopping.join();
        }
        let _ = self.capture.RemoveFailed(self.failed_token);
        let _ = self.reader.Close();
        let _ = self.capture.Close();
    }
}

/// Every camera's colour source, in Windows' order.
///
/// A record stream is preferred over a preview stream where a camera offers
/// both; sources that are neither (depth, infrared) are not cameras here.
fn colour_sources() -> windows::core::Result<Vec<ColourSource>> {
    let groups = MediaFrameSourceGroup::FindAllAsync()?.join()?;
    let mut sources = Vec::new();
    for group_index in 0..groups.Size()? {
        let group = groups.GetAt(group_index)?;
        let infos = group.SourceInfos()?;
        let mut best: Option<(HSTRING, bool)> = None;
        for info_index in 0..infos.Size()? {
            let info = infos.GetAt(info_index)?;
            if info.SourceKind()? != MediaFrameSourceKind::Color {
                continue;
            }
            let stream = info.MediaStreamType()?;
            let record = stream == MediaStreamType::VideoRecord;
            if !record && stream != MediaStreamType::VideoPreview {
                continue;
            }
            if best.as_ref().is_none_or(|(_, best_is_record)| record && !best_is_record) {
                best = Some((info.Id()?, record));
            }
        }
        if let Some((source_id, _)) = best {
            let info = CameraInfo { id: group.Id()?.to_string(), name: group.DisplayName()?.to_string() };
            sources.push(ColourSource { group, source_id, info });
        }
    }
    Ok(sources)
}

/// The format [`choose_mode`] picks from `source`'s supported formats — or
/// [`choose_mode_for_eyes`], `for_eyes`.
fn preferred_format(source: &MediaFrameSource, for_eyes: bool) -> windows::core::Result<Option<MediaFrameFormat>> {
    let candidates = formats(source)?;
    let modes: Vec<Mode> = candidates.iter().map(|(mode, _)| *mode).collect();
    let chosen = if for_eyes { choose_mode_for_eyes(&modes) } else { choose_mode(&modes) };
    Ok(chosen.and_then(|index| candidates.get(index)).map(|(_, format)| format.clone()))
}

/// Every format `source` offers, with its size and rate.
fn formats(source: &MediaFrameSource) -> windows::core::Result<Vec<(Mode, MediaFrameFormat)>> {
    let formats = source.SupportedFormats()?;
    let mut candidates = Vec::new();
    for index in 0..formats.Size()? {
        let format = formats.GetAt(index)?;
        let video = format.VideoFormat()?;
        let rate = format.FrameRate()?;
        let fps = f64::from(rate.Numerator()?) / f64::from(rate.Denominator()?.max(1));
        candidates.push((Mode { width: video.Width()?, height: video.Height()?, fps }, format));
    }
    Ok(candidates)
}

/// The camera note about frame rate in low light, once the camera is open.
///
/// A UVC webcam with "auto exposure priority" on — the default on the Sonix
/// chipset in the UGREEN this was built against — may hold the shutter open
/// longer than a frame period when the scene is dark, and then delivers
/// 15 fps from a mode it advertises as 30 (measured 2026-10-10: frames 47–80
/// ms apart in evening room light). The tracker would rather have a darker
/// frame on time: the landmark model copes with poor light, and a late frame
/// is latency the driver feels. So the flag is switched off, by
/// [`uvc_priority_off`] before the camera opens; this is where its outcome
/// becomes the note, and where `WinRT`'s own exposure-priority control — the
/// newer, driver-extended form that ordinary webcams (this UGREEN included)
/// do not offer — is tried as the fallback. Auto exposure itself stays on:
/// the only alternative is a fixed manual shutter, which is wrong the moment
/// the light changes.
///
/// Best-effort throughout: a camera that lacks the control, or refuses the
/// change, is left as it is, and the note says why, so the settings page and
/// `--head-dump` can explain a slow camera. Only used with exclusive
/// control; in shared mode the camera's exposure belongs to the other app.
fn exposure_note(legacy: Result<(), String>, capture: &MediaCapture) -> String {
    let legacy = match legacy {
        Ok(()) => return "auto-exposure priority off, so the frame rate holds in low light".to_owned(),
        Err(reason) => reason,
    };
    let modern = match capture.VideoDeviceController().and_then(|controller| controller.ExposurePriorityVideoControl())
    {
        Ok(priority) if priority.Supported().unwrap_or(false) => match priority.SetEnabled(false) {
            Ok(()) if !priority.Enabled().unwrap_or(true) => {
                return "exposure priority off, so the frame rate holds in low light".to_owned();
            }
            Ok(()) => "the camera ignored the change",
            Err(_) => "the camera refused",
        },
        _ => "not offered",
    };
    format!("exposure priority stays on (UVC: {legacy}; WinRT: {modern}); the camera may slow in low light")
}

/// Lowers the camera's exposure one stop below where it is now — its own
/// automatic choice — through `VideoDeviceController.Exposure`, and returns
/// what to give back: the eyes' exposure nudge (`optics::Nudge`).
///
/// A washed-out face crowds the iris's contrast (Flynn's crops read
/// 165–172 of 255), and one stop less light is the cheapest cure. The
/// control's value is read first, with automatic exposure still on, so the
/// nudge is relative to what the camera chose for this room; then automatic
/// exposure goes off and the lower value goes in. One stop is
/// [`one_stop_shorter`].
///
/// # Errors
/// Why the camera did not, for the camera note.
fn lower_exposure(capture: &MediaCapture) -> Result<ExposureHeld, String> {
    let code = |error: &windows::core::Error| format!("0x{:08X}", error.code().0);
    let control = capture
        .VideoDeviceController()
        .and_then(|controller| controller.Exposure())
        .map_err(|error| format!("no exposure control, {}", code(&error)))?;
    let range = control.Capabilities().map_err(|error| format!("no exposure range, {}", code(&error)))?;
    if !range.Supported().unwrap_or(false) {
        return Err("the camera offers no exposure control".to_owned());
    }
    let mut auto_now = false;
    let automatic = control.TryGetAuto(&mut auto_now).unwrap_or(false) && auto_now;
    let mut value = f64::NAN;
    if !control.TryGetValue(&mut value).unwrap_or(false) || !value.is_finite() {
        return Err("the camera does not report its exposure".to_owned());
    }
    let (min, max, step) =
        (range.Min().unwrap_or(f64::NAN), range.Max().unwrap_or(f64::NAN), range.Step().unwrap_or(0.0));
    let lowered =
        one_stop_shorter(value, min, max, step).ok_or_else(|| "it is already at its shortest exposure".to_owned())?;
    if automatic {
        let _ = control.TrySetAuto(false);
    }
    if !control.TrySetValue(lowered).unwrap_or(false) {
        if automatic {
            let _ = control.TrySetAuto(true);
        }
        return Err("the camera refused the change".to_owned());
    }
    Ok(ExposureHeld { automatic, value })
}

/// The camera's exposure control in words, for `--head-cameras`: whether
/// it is on automatic, its value now and its range, and what one stop
/// shorter would be ([`one_stop_shorter`]) — or why there is none. Reads
/// only, so a camera opened shared can be asked.
fn describe_exposure(capture: &MediaCapture) -> String {
    let Ok(control) = capture.VideoDeviceController().and_then(|controller| controller.Exposure()) else {
        return "no exposure control".to_owned();
    };
    let Ok(range) = control.Capabilities() else {
        return "no exposure range".to_owned();
    };
    if !range.Supported().unwrap_or(false) {
        return "exposure control not offered".to_owned();
    }
    let mut automatic = false;
    let mode = match control.TryGetAuto(&mut automatic) {
        Ok(true) if automatic => "automatic",
        Ok(true) => "manual",
        _ => "automatic or not, unknown",
    };
    let mut value = f64::NAN;
    let now = if control.TryGetValue(&mut value).unwrap_or(false) { format!("{value}") } else { "unknown".to_owned() };
    let (min, max, step) =
        (range.Min().unwrap_or(f64::NAN), range.Max().unwrap_or(f64::NAN), range.Step().unwrap_or(f64::NAN));
    let shorter =
        one_stop_shorter(value, min, max, step).map_or_else(|| "none".to_owned(), |shorter| format!("{shorter}"));
    format!("{mode}, now {now}; range {min} to {max}, step {step}; one stop shorter {shorter}")
}

/// Gives the camera back the exposure `held` from before the nudge.
///
/// # Errors
/// Why it could not, for the camera note.
fn give_back_exposure(capture: &MediaCapture, held: ExposureHeld) -> Result<(), String> {
    let control = capture
        .VideoDeviceController()
        .and_then(|controller| controller.Exposure())
        .map_err(|error| format!("no exposure control, 0x{:08X}", error.code().0))?;
    let done = if held.automatic { control.TrySetAuto(true) } else { control.TrySetValue(held.value) };
    match done {
        Ok(true) => Ok(()),
        Ok(false) => Err("the camera refused".to_owned()),
        Err(error) => Err(format!("0x{:08X}", error.code().0)),
    }
}

/// One stop shorter than the exposure `value`, within the control's `min`
/// to `max` on its `step`; `None` if that is no shorter.
///
/// A UVC camera through Media Foundation reports its exposure as log₂ of
/// seconds — −6 is 1/64 s — so a range reaching below naught is in stops
/// and one stop is one less; a range of naught and up is a time, which one
/// stop halves.
fn one_stop_shorter(value: f64, min: f64, max: f64, step: f64) -> Option<f64> {
    if ![value, min, max].iter().all(|bound| bound.is_finite()) || min > max {
        return None;
    }
    let target = if min < 0.0 { value - 1.0 } else { value / 2.0 };
    let snapped = if step.is_finite() && step > 0.0 { min + ((target - min) / step).round() * step } else { target };
    let shorter = snapped.clamp(min, max);
    (shorter < value - 1e-9).then_some(shorter)
}

/// Where a nudge in force is remembered between runs: a camera per line,
/// in the temporary folder. The overlay can quit with the exposure lowered
/// — the capture thread is not stopped on the way out — and a camera keeps
/// a manual exposure until something sets it back; the next run that opens
/// it with control does.
fn nudge_marker() -> std::path::PathBuf {
    std::env::temp_dir().join("race-overlay-exposure-nudge.txt")
}

/// Notes that the camera `device` has (or no longer has) its exposure
/// lowered, in [`nudge_marker`]. Best-effort: a marker that cannot be
/// written leaves a quit-while-lowered camera as it was, nothing worse.
fn remember_nudge(device: &str, lowered: bool) {
    let key = device_key(device);
    let path = nudge_marker();
    let mut lines: Vec<String> = std::fs::read_to_string(&path)
        .unwrap_or_default()
        .lines()
        .filter(|line| !line.is_empty() && *line != key)
        .map(str::to_owned)
        .collect();
    if lowered {
        lines.push(key);
    }
    let _ = if lines.is_empty() { std::fs::remove_file(&path) } else { std::fs::write(&path, lines.join("\n") + "\n") };
}

/// Gives the camera `device` its automatic exposure back if an earlier run
/// left it lowered ([`nudge_marker`]), and says so for the note.
fn give_back_leftover_nudge(capture: &MediaCapture, device: &str) -> Option<String> {
    let key = device_key(device);
    let marked = std::fs::read_to_string(nudge_marker()).is_ok_and(|text| text.lines().any(|line| line == key));
    if !marked {
        return None;
    }
    remember_nudge(device, false);
    let given = give_back_exposure(capture, ExposureHeld { automatic: true, value: f64::NAN });
    Some(match given {
        Ok(()) => "exposure back on automatic after an earlier run left it lowered".to_owned(),
        Err(reason) => format!("an earlier run left the exposure lowered and it could not be given back ({reason})"),
    })
}

/// `CLSID_SystemDeviceEnum`: the `DirectShow` device enumerator.
///
/// The `windows` crate keeps this and the category below under its large
/// `Win32_Media_MediaFoundation` feature, a lot of module for two GUIDs; the
/// values are the ones in the Windows SDK header `uuids.h`.
const SYSTEM_DEVICE_ENUM: GUID =
    GUID::from_values(0x62be_5d10, 0x60eb, 0x11d0, [0xbd, 0x3b, 0x00, 0xa0, 0xc9, 0x11, 0xce, 0x86]);

/// `CLSID_VideoInputDeviceCategory`: the enumerator class for cameras.
const VIDEO_INPUT_DEVICE_CATEGORY: GUID =
    GUID::from_values(0x860b_b310, 0x5d01, 0x11d0, [0xbd, 0x3b, 0x00, 0xa0, 0xc9, 0x11, 0xce, 0x86]);

/// Switches UVC auto-exposure priority off through the camera's `DirectShow`
/// capture filter, or says at which step the camera declined.
///
/// Runs before the camera is opened. The `WinRT` controller does not
/// implement the `DirectShow` control interfaces (it answers
/// `E_NOINTERFACE`), so the filter has to come from device enumeration,
/// matched to the frame-source group by the device path both report — and
/// once the frame server holds the camera for this process, a second client
/// is not let near its controls. A UVC value of 0 means "the frame rate must
/// stay constant". The `HRESULT` of the failing step is kept in the reason,
/// because that is what a dump needs to show for a camera this was not built
/// against.
///
/// # Errors
/// The step that failed, for the camera note.
fn uvc_priority_off(device_id: &str) -> Result<(), String> {
    let code = |error: &windows::core::Error| format!("0x{:08X}", error.code().0);
    // SAFETY: a plain in-process COM activation on a thread that has
    // initialised COM (`run` calls `RoInitialize`); the result is owned.
    let devices: ICreateDevEnum = unsafe { CoCreateInstance(&SYSTEM_DEVICE_ENUM, None, CLSCTX_INPROC_SERVER) }
        .map_err(|error| format!("no device enumerator, {}", code(&error)))?;
    let mut monikers: Option<IEnumMoniker> = None;
    // SAFETY: the out-pointer addresses a live local for the duration of the call.
    unsafe { devices.CreateClassEnumerator(&VIDEO_INPUT_DEVICE_CATEGORY, &raw mut monikers, 0) }
        .map_err(|error| format!("no video device list, {}", code(&error)))?;
    let monikers = monikers.ok_or_else(|| "no video input devices".to_owned())?;
    let wanted = device_key(device_id);
    let mut seen = Vec::new();
    loop {
        let mut slot: [Option<IMoniker>; 1] = [None];
        let mut fetched = 0_u32;
        // SAFETY: `slot` and `fetched` are live locals the call writes into.
        let next = unsafe { monikers.Next(&mut slot, Some(&raw mut fetched)) };
        let Some(moniker) = slot[0].take().filter(|_| next.is_ok() && fetched == 1) else { break };
        let Some(path) = device_path(&moniker) else { continue };
        if device_key(&path) != wanted {
            seen.push(path);
            continue;
        }
        // SAFETY: binding a device moniker creates its capture filter; the
        // result is owned and released when dropped.
        let filter: IBaseFilter = unsafe { moniker.BindToObject(None, None) }
            .map_err(|error| format!("no capture filter, {}", code(&error)))?;
        let control: IAMCameraControl =
            filter.cast().map_err(|error| format!("no camera control, {}", code(&error)))?;
        let property = KSPROPERTY_CAMERACONTROL_AUTO_EXPOSURE_PRIORITY.0;
        // SAFETY: three integers by value; nothing is retained past the call.
        let set = unsafe { control.Set(property, 0, KSPROPERTY_CAMERACONTROL_FLAGS_MANUAL) };
        set.map_err(|error| format!("set refused, {}", code(&error)))?;
        let mut value = -1_i32;
        let mut flags = 0_i32;
        // SAFETY: the two out-pointers address live locals.
        let got = unsafe { control.Get(property, &raw mut value, &raw mut flags) };
        got.map_err(|error| format!("set accepted but unreadable, {}", code(&error)))?;
        return if value == 0 { Ok(()) } else { Err(format!("set accepted but reads back {value} (flags {flags})")) };
    }
    Err(format!("camera not found by DirectShow (looked for {wanted}; saw {})", seen.join(", ")))
}

/// The part of a device path that `DirectShow` and the frame-source group
/// agree on: lower-cased, without the trailing `\global` the latter appends,
/// and without the interface-class GUID that ends both, because each names a
/// different class for the same camera (`KSCATEGORY_VIDEO_CAMERA` against
/// `KSCATEGORY_VIDEO`; seen 2026-10-10 on the UGREEN).
fn device_key(path: &str) -> String {
    let lower = path.to_ascii_lowercase();
    let without_global = lower.strip_suffix("\\global").unwrap_or(&lower);
    without_global.rsplit_once("#{").map_or(without_global, |(path, _class)| path).to_owned()
}

/// A device moniker's `DevicePath` property, if it has one.
fn device_path(moniker: &IMoniker) -> Option<String> {
    // SAFETY: binding to storage yields the moniker's property bag; owned.
    let bag: IPropertyBag = unsafe { moniker.BindToStorage(None, None) }.ok()?;
    let mut variant = VARIANT::default();
    // SAFETY: `variant` is a live, zero-initialised local the call fills in.
    unsafe { bag.Read(w!("DevicePath"), &raw mut variant, None) }.ok()?;
    // SAFETY: the union is read through the discriminant it was written with.
    let path = unsafe {
        let inner = &variant.Anonymous.Anonymous;
        (inner.vt == VT_BSTR).then(|| inner.Anonymous.bstrVal.to_string())
    };
    // SAFETY: `variant` was filled by `Read` and is not used again.
    let _ = unsafe { VariantClear(&raw mut variant) };
    path
}

/// A format as the settings page shows it: `640×480 @ 60 fps (MJPG)`.
fn describe(format: &MediaFrameFormat) -> String {
    let size = format.VideoFormat().and_then(|video| Ok((video.Width()?, video.Height()?)));
    let rate = format.FrameRate().and_then(|rate| Ok((rate.Numerator()?, rate.Denominator()?)));
    let subtype = format.Subtype().unwrap_or_default().to_string();
    match (size, rate) {
        (Ok((width, height)), Ok((numerator, denominator))) => {
            let fps = f64::from(numerator) / f64::from(denominator.max(1));
            format!("{width}\u{d7}{height} @ {fps:.0} fps ({subtype})")
        }
        _ => subtype,
    }
}

/// Copies the reader's newest frame into the slot. Runs on `WinRT`'s thread.
fn copy_latest(reader: &MediaFrameReader, slot: &FrameSlot, delivered: &AtomicU64) -> windows::core::Result<()> {
    let started = Instant::now();
    let reference = reader.TryAcquireLatestFrame()?;
    let bitmap = reference.VideoMediaFrame()?.SoftwareBitmap()?;
    let bitmap = if bitmap.BitmapPixelFormat()? == BitmapPixelFormat::Bgra8 {
        bitmap
    } else {
        SoftwareBitmap::Convert(&bitmap, BitmapPixelFormat::Bgra8)?
    };
    let width = usize::try_from(bitmap.PixelWidth()?).unwrap_or(0);
    let height = usize::try_from(bitmap.PixelHeight()?).unwrap_or(0);
    let buffer = bitmap.LockBuffer(BitmapBufferAccessMode::Read)?;
    let plane = buffer.GetPlaneDescription(0)?;
    let memory = buffer.CreateReference()?;
    let access: IMemoryBufferByteAccess = memory.cast()?;
    let mut data: *mut u8 = std::ptr::null_mut();
    let mut capacity = 0_u32;
    // SAFETY: `GetBuffer` writes the locked buffer's address and size into
    // the two out-pointers, which are live locals.
    unsafe { access.GetBuffer(&raw mut data, &raw mut capacity)? };
    if !data.is_null() {
        // SAFETY: `data` addresses `capacity` readable bytes for as long as
        // `memory` and `buffer` are alive — through the end of this block —
        // and nothing writes the buffer while it is locked for reading.
        let bytes = unsafe { std::slice::from_raw_parts(data, capacity as usize) };
        let sequence = delivered.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        slot.store(|frame| {
            let copied = copy_rows(frame, bytes, plane, width, height);
            if copied {
                frame.sequence = sequence;
                frame.captured_at = Instant::now();
                frame.copy_ms = elapsed_ms(started);
            }
            copied
        });
        slot.stamp(sequence, Instant::now());
    }
    let _ = memory.Close();
    let _ = buffer.Close();
    let _ = reference.Close();
    Ok(())
}

/// Copies a `width`×`height` BGRA8 plane laid out as `plane` describes into
/// `frame`, packing the rows. `false`, leaving the frame's pixels partly
/// written, if the plane does not fit the buffer it came with.
pub(super) fn copy_rows(
    frame: &mut Frame,
    bytes: &[u8],
    plane: BitmapPlaneDescription,
    width: usize,
    height: usize,
) -> bool {
    let (Ok(start), Ok(stride)) = (usize::try_from(plane.StartIndex), usize::try_from(plane.Stride)) else {
        return false;
    };
    let row_bytes = width * 4;
    if row_bytes == 0 || height == 0 {
        return false;
    }
    frame.bgra.resize(row_bytes * height, 0);
    for (row, target) in frame.bgra.chunks_exact_mut(row_bytes).enumerate() {
        let from = start + row * stride;
        let Some(source) = bytes.get(from..from + row_bytes) else {
            return false;
        };
        target.copy_from_slice(source);
    }
    frame.width = width;
    frame.height = height;
    true
}

/// Milliseconds since `started`, for stage timings.
fn elapsed_ms(started: Instant) -> f32 {
    started.elapsed().as_secs_f32() * 1000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(width: u32, height: u32, fps: f64) -> Mode {
        Mode { width, height, fps }
    }

    #[test]
    fn one_stop_is_one_less_in_stops_and_half_a_time() {
        // Log₂ seconds, the UGREEN's kind of range: −6 (1/64 s) to −7.
        assert_eq!(one_stop_shorter(-6.0, -13.0, -1.0, 1.0), Some(-7.0));
        assert_eq!(one_stop_shorter(-5.4, -13.0, -1.0, 1.0), Some(-6.0), "onto the control's step");
        assert_eq!(one_stop_shorter(-13.0, -13.0, -1.0, 1.0), None, "already the shortest");
        // A time, in 100 µs units: 333 halves to 167 on a step of one.
        assert_eq!(one_stop_shorter(333.0, 1.0, 5000.0, 1.0), Some(167.0));
        assert_eq!(one_stop_shorter(1.0, 1.0, 5000.0, 1.0), None);
        assert_eq!(one_stop_shorter(f64::NAN, -13.0, -1.0, 1.0), None);
    }

    #[test]
    fn sixty_frames_at_vga_beat_thirty_at_720p() {
        let modes = [mode(1280, 720, 30.0), mode(640, 480, 60.0), mode(1920, 1080, 30.0)];
        assert_eq!(choose_mode(&modes), Some(1));
    }

    #[test]
    fn on_a_tie_the_smaller_frame_wins() {
        let modes = [mode(1280, 720, 30.0), mode(640, 480, 30.0)];
        assert_eq!(choose_mode(&modes), Some(1));
    }

    #[test]
    fn without_a_mid_height_mode_the_fastest_thirty_plus_is_taken() {
        let modes = [mode(320, 240, 30.0), mode(1920, 1080, 60.0), mode(1920, 1080, 15.0)];
        assert_eq!(choose_mode(&modes), Some(1));
    }

    #[test]
    fn the_eyes_take_the_most_pixels_at_thirty() {
        let modes = [mode(640, 480, 30.0), mode(1920, 1080, 30.0), mode(1920, 1080, 15.0), mode(1280, 720, 60.0)];
        assert_eq!(choose_mode_for_eyes(&modes), Some(1));
        let slow_big = [mode(640, 480, 30.0), mode(2592, 1944, 15.0)];
        assert_eq!(choose_mode_for_eyes(&slow_big), Some(0), "never below 30 fps for pixels");
        assert_eq!(choose_mode_for_eyes(&[mode(320, 240, 15.0)]), Some(0), "whatever there is");
        let tie = [mode(1920, 1080, 30.0), mode(1920, 1080, 60.0)];
        assert_eq!(choose_mode_for_eyes(&tie), Some(1), "the faster of two equal sizes");
    }

    #[test]
    fn whatever_exists_is_better_than_nothing() {
        assert_eq!(choose_mode(&[mode(320, 240, 15.0), mode(160, 120, 10.0)]), Some(0));
        assert_eq!(choose_mode(&[]), None);
    }

    #[test]
    fn a_strided_plane_is_packed() {
        let mut frame = Frame::default();
        // Two rows of one pixel each, with a 4-byte gap after each row and a
        // 2-byte header before the first.
        let bytes = [9, 9, 1, 2, 3, 4, 0, 0, 0, 0, 5, 6, 7, 8, 0, 0, 0, 0];
        let plane = BitmapPlaneDescription { StartIndex: 2, Width: 1, Height: 2, Stride: 8 };
        assert!(copy_rows(&mut frame, &bytes, plane, 1, 2));
        assert_eq!(frame.bgra, [1, 2, 3, 4, 5, 6, 7, 8]);
        assert!(!copy_rows(&mut frame, &bytes[..12], plane, 1, 2), "a short buffer is refused");
    }

    #[test]
    fn the_slot_hands_over_only_the_latest_frame() {
        let slot = FrameSlot::default();
        let mut taken = Frame::default();
        assert!(!slot.take(&mut taken, Duration::from_millis(1)), "nothing yet");
        slot.store(|frame| {
            frame.sequence = 1;
            true
        });
        slot.store(|frame| {
            frame.sequence = 2;
            true
        });
        assert!(slot.take(&mut taken, Duration::from_millis(1)));
        assert_eq!(taken.sequence, 2, "the first was overwritten, not queued");
        assert!(!slot.take(&mut taken, Duration::from_millis(1)), "and it is handed over once");
    }

    #[test]
    fn only_unusable_cameras_count_as_missing() {
        assert!(CameraState::NoCamera.is_missing());
        assert!(CameraState::Denied.is_missing());
        assert!(!CameraState::Opening.is_missing());
        assert!(!CameraState::Off.is_missing());
    }
}
