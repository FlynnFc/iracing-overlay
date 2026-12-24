// Rust guideline compliant 2026-02-16

//! Head tracking's console diagnostics.
//!
//! None opens a window; each prints to the console the overlay was started
//! from, like the `--dump-*` modes.
//!
//! - `--head-link-status`: the registry value, the DLL, the shared memory and
//!   what the sim has done with it — game id, polls in the last second, last
//!   poll, recentre requests.
//! - `--head-sweep=<axis>`: with no camera, sweeps one axis back and forth
//!   through the link for thirty seconds. How the link is proven in the sim,
//!   and how each axis's direction is checked.
//! - `--head-dump[=<seconds>]`: the whole pipeline, headless and read-only on
//!   the link, printing frame rate, per-stage times, state and pose twice a
//!   second — and the eyes: each eye's reading (across, down), its openness
//!   against its usual, its confidence and its iris's radius in pixels,
//!   where the eyes in look together, the fixation, a blink or a saccade
//!   under way, and whether the eyes are on the screen. At the end it
//!   measures the eyes over the run: the camera's format and how many
//!   pixels each eye and iris had; how often an eye was in; the
//!   frame-to-frame noise of the reading in each frame side by side — the
//!   held canthi (live), this frame's landmark canthi, the eye network's own
//!   corners (the second pass) — and of each part in pixels, so the noise's
//!   source is plain; the third pass's gate (rest noise across within
//!   [`REST_NOISE_GATE`] eye widths with the held canthi, the first pass's
//!   figure); and the span covered against the plan's gate for the lean.
//!   Every line also says what the camera sees of the eyes (`head::optics`):
//!   their width in pixels, the iris's radius and the light on the eye
//!   crops, with what that allows; the run ends with their medians and the
//!   light at its start and end, and a change of exposure for the eyes
//!   shows as a new camera line between — the before and after. The camera
//!   is let go before the dump exits, so an exposure it lowered is given
//!   back.
//!   `--head-dump-csv=<path>` also writes every frame to a file, so "it was
//!   off to the left at the apex" can be read later. What to send when
//!   something feels wrong.
//! - `--head-cameras`: every camera and every format it offers, opened
//!   shared and read-only, with the formats the tracker would pick.
//! - `--head-bench`: each network run 200 times on a fixed input, for the
//!   plan's 12 ms landmark budget; `MediaPipe` Iris on both eyes' crops cut
//!   from a 1080p frame, and the face mesh on its crop, each with its
//!   resampling and decode; and the frame copy at 640×480 and 1920×1080 —
//!   what the eyes' camera mode adds on this process's side.
//! - `--head-eval-eyes=<dir>`: the eye recording's evaluator — see
//!   `head::eye_record`.

use std::fmt::Write as _;
use std::path::Path;
use std::time::{Duration, Instant};

use head_link::{HostBlock, LinkState, Pose};

use super::calibrate::Sample;
use super::capture::{self, CameraState};
use super::gaze::{EyeReading, EyeTrace, GazeFrame};
use super::iris::{self, IRIS_INPUT_LEN};
use super::mesh::{self, FaceRoi};
use super::model::{self, Network};
use super::{HeadHandle, LinkHealth, ModelState, Options, link};
use crate::config::{HeadConfig, HeadQuality, OverlayConfig};

/// How long `--head-sweep` runs.
const SWEEP_LENGTH: Duration = Duration::from_secs(30);

/// One full back-and-forth of the sweep, in seconds: slow enough to watch the
/// view follow, five sweeps in the run.
const SWEEP_PERIOD_SECS: f32 = 6.0;

/// How often the sweep writes: about once per sim frame.
const SWEEP_STEP: Duration = Duration::from_millis(16);

/// `--head-dump`'s length when no seconds are given.
pub const DUMP_DEFAULT_SECS: u64 = 30;

/// How often `--head-dump` prints a line.
const DUMP_INTERVAL: Duration = Duration::from_millis(500);

/// How many timed runs `--head-bench` makes of each network.
const BENCH_RUNS: usize = 200;

/// Untimed runs first, so the first timed one is not paying for warm-up.
const BENCH_WARMUP_RUNS: usize = 10;

/// The landmark model's per-frame budget on one core, in milliseconds — the
/// plan's Phase 0 gate.
const LANDMARK_BUDGET_MS: f32 = 12.0;

/// The plan's gate for the eyes' lean: the span from one side of the screen
/// to the other must be at least this many times the frame-to-frame noise.
const GAZE_GATE: f32 = 5.0;

/// The third pass's first gate: with the eyes at rest, the reading across
/// against the held canthi must be at least this steady frame to frame, in
/// eye widths — the first pass's 0.0104 against its landmark corners
/// (2026-10-10), before anything else is judged.
const REST_NOISE_GATE: f32 = 0.010;

/// What a look from one edge of the screen to the other moves the iris, in
/// eye widths, by the eyeball model's priors — `2 · 0.37 · sin 24°` across a
/// 27-inch screen at 67 cm…
const EXPECTED_SPAN_ACROSS: f32 = 0.30;

/// …and `2 · 0.37 · sin 14°` from its top to its bottom.
const EXPECTED_SPAN_DOWN: f32 = 0.18;

/// Two frames further apart than this, in milliseconds, are not neighbours
/// for the noise: a frame was dropped or an eye was lost between them.
const NEIGHBOUR_MS: u128 = 70;

/// How long the dump waits at its end for the camera to close: the capture
/// thread looks at the settings four times a second.
const RELEASE_WAIT: Duration = Duration::from_secs(2);

/// The median absolute deviation of a normal distribution, in standard
/// deviations: what turns a robust spread into a σ.
const MAD_TO_SIGMA: f32 = 1.4826;

/// `--head-link-status`.
pub fn link_status() {
    let report = link::inspect();
    println!("registry   {}", report.registry.as_deref().unwrap_or("(not set)"));
    println!("this exe   {}", if report.ours { "the registry points here" } else { "the registry points elsewhere" });
    match link::dll_beside_exe() {
        Some(dll) => println!("dll        {}", dll.display()),
        None => println!("dll        missing — {} is not beside race-overlay.exe", link::DLL_NAME),
    }
    if let Some(error) = &report.error {
        println!("error      {error}");
    }
    let shared_memory = match link::open_existing() {
        Ok(Some(shared_memory)) => shared_memory,
        Ok(None) => {
            println!(
                "mapping    absent: neither the overlay's head tracking nor iRacing has opened it, so no process has loaded the DLL"
            );
            return;
        }
        Err(error) => {
            println!("mapping    {error:#}");
            return;
        }
    };
    let host = if shared_memory.is_initialised() { "initialised by the overlay" } else { "not initialised yet" };
    println!("mapping    present, {host}");
    let first = shared_memory.dll_readout();
    std::thread::sleep(Duration::from_secs(1));
    let second = shared_memory.dll_readout();
    let now = link::tick_ms();
    println!(
        "game id    {}",
        if second.game_id == 0 { "none registered".to_owned() } else { second.game_id.to_string() }
    );
    println!(
        "attached   {}",
        if second.attached == 0 {
            "never: no process has loaded the DLL".to_owned()
        } else {
            format!("{} process load(s); iRacing has the DLL", second.attached)
        }
    );
    println!("polls      {} in the last second", second.poll_count.wrapping_sub(first.poll_count));
    if second.last_poll_ms == 0 {
        println!("last poll  never");
    } else {
        println!("last poll  {} ms ago", now.saturating_sub(second.last_poll_ms));
    }
    println!("recentres  {}", second.recentre_requests);
    match shared_memory.read() {
        Some(block) => {
            println!("host       {:?}, heartbeat {} ms ago", block.state, now.saturating_sub(block.heartbeat_ms))
        }
        None => println!("host       mid-write; try again"),
    }
}

/// `--head-sweep=<axis>`.
pub fn sweep(axis: &str) {
    let Some((index, amplitude, unit)) = sweep_axis(axis) else {
        println!("error: --head-sweep wants one of yaw, pitch, roll, x, y, z");
        return;
    };
    let shared_memory = match link::open_host() {
        Ok(shared_memory) => shared_memory,
        Err(error) => {
            println!("error: {error:#}");
            return;
        }
    };
    if let Some(block) = shared_memory.read()
        && block.state != LinkState::Off
        && link::tick_ms().abs_diff(block.heartbeat_ms) < 1000
    {
        println!("error: something is already writing the link — the overlay's head tracking?");
        println!("       switch head tracking off, or close the overlay, and try again");
        return;
    }
    if !link::inspect().is_ready() {
        println!("note: the registry does not point at this folder's {} yet.", link::DLL_NAME);
        println!("      Switch head tracking on once in the overlay's settings, then restart iRacing.");
    }
    println!(
        "sweeping {axis} through ±{amplitude} {unit} for {} s; get in the car and watch the view",
        SWEEP_LENGTH.as_secs()
    );
    let started = Instant::now();
    let mut next_print = started;
    while started.elapsed() < SWEEP_LENGTH {
        let value = triangle(started.elapsed().as_secs_f32(), SWEEP_PERIOD_SECS) * amplitude;
        let mut components = [0.0; 6];
        if let Some(slot) = components.get_mut(index) {
            *slot = value;
        }
        shared_memory.publish(&HostBlock {
            state: LinkState::Tracking,
            heartbeat_ms: link::tick_ms(),
            pose: Pose::from_array(head_link::apply_signs(components)),
        });
        if Instant::now() >= next_print {
            println!("  {axis} {value:+7.1} {unit}   polls so far {}", shared_memory.dll_readout().poll_count);
            next_print += Duration::from_secs(1);
        }
        std::thread::sleep(SWEEP_STEP);
    }
    shared_memory.publish(&HostBlock { state: LinkState::Off, heartbeat_ms: link::tick_ms(), pose: Pose::default() });
    println!("done; the view is the sim's own again");
}

/// The axis index, sweep amplitude and unit for an axis name.
fn sweep_axis(axis: &str) -> Option<(usize, f32, &'static str)> {
    let index =
        ["yaw", "pitch", "roll", "x", "y", "z"].iter().position(|name| name.eq_ignore_ascii_case(axis.trim()))?;
    Some(if super::mapping::is_rotation(index) { (index, 20.0, "deg") } else { (index, 100.0, "mm") })
}

/// A triangle wave of `period` seconds: 0, up to 1, down through 0 to −1, and
/// back to 0.
fn triangle(seconds: f32, period: f32) -> f32 {
    let phase = (seconds / period).fract();
    if phase < 0.25 {
        phase * 4.0
    } else if phase < 0.75 {
        2.0 - phase * 4.0
    } else {
        phase * 4.0 - 4.0
    }
}

/// `--head-cameras`.
pub fn cameras() {
    let listed = match capture::list_modes() {
        Ok(listed) => listed,
        Err(message) => {
            println!("error: the cameras could not be listed: {message}");
            return;
        }
    };
    if listed.is_empty() {
        println!("no colour camera found");
        return;
    }
    for camera in listed {
        println!("{}", camera.camera.name);
        println!("  id       {}", camera.camera.id);
        if let Some(current) = &camera.current {
            println!("  now      {current}");
        }
        if let Some(exposure) = &camera.exposure {
            println!("  exposure {exposure}");
        }
        let modes = match camera.modes {
            Ok(modes) => modes,
            Err(message) => {
                println!("  formats  could not be read: {message}");
                continue;
            }
        };
        let plain: Vec<capture::Mode> = modes.iter().map(|info| info.mode).collect();
        let head = capture::choose_mode(&plain);
        let eyes = capture::choose_mode_for_eyes(&plain);
        println!("  {} formats (head picks {}, eyes pick {}):", modes.len(), pick(head, &modes), pick(eyes, &modes));
        let mut order: Vec<usize> = (0..modes.len()).collect();
        order.sort_by(|a, b| {
            let (a, b) = (&modes[*a].mode, &modes[*b].mode);
            (u64::from(b.width) * u64::from(b.height))
                .cmp(&(u64::from(a.width) * u64::from(a.height)))
                .then_with(|| b.fps.total_cmp(&a.fps))
        });
        for index in order {
            let info = &modes[index];
            let marks = match (Some(index) == head, Some(index) == eyes) {
                (true, true) => "  <- head, eyes",
                (true, false) => "  <- head",
                (false, true) => "  <- eyes",
                (false, false) => "",
            };
            println!(
                "    {:>4}\u{d7}{:<4} @ {:>5.1} fps  {}{marks}",
                info.mode.width, info.mode.height, info.mode.fps, info.subtype
            );
        }
    }
}

/// A picked mode as `1920×1080 @ 30`, or `none`.
fn pick(index: Option<usize>, modes: &[capture::ModeInfo]) -> String {
    index.and_then(|index| modes.get(index)).map_or_else(
        || "none".to_owned(),
        |info| format!("{}\u{d7}{} @ {:.0} {}", info.mode.width, info.mode.height, info.mode.fps, info.subtype),
    )
}

/// `--head-dump[=<seconds>]`, and with `csv` every frame written there.
///
/// Uses the saved head-tracking settings with tracking forced on, reads the
/// eyes whatever the settings say, and never writes the link, so it can run
/// beside an overlay that is tracking — which then holds the camera, so
/// this opens it shared and gets whatever format the overlay chose.
pub fn dump(seconds: u64, csv: Option<&Path>) {
    let (mut config, sim_process) = match OverlayConfig::load() {
        Ok(settings) => (settings.head, settings.iracing_process_name),
        Err(error) => {
            println!("note: {error:#}; using the default head-tracking settings");
            (HeadConfig::default(), OverlayConfig::default().iracing_process_name)
        }
    };
    config.enabled = true;
    println!(
        "head-tracking dump for {seconds} s ({} landmarks while the eyes are read, eyes through {}, link read-only); it stops by itself — this is a windowed exe, so the prompt returns at once and Ctrl+C does not reach it",
        HeadQuality::Accurate.label(),
        config.gaze.iris_source.label()
    );
    let handle = HeadHandle::spawn(&config, Options { write_link: false, sim_process, eyes: true, compare: true });
    let started = Instant::now();
    let mut camera: Option<CameraState> = None;
    let mut models = None;
    let mut first_frames_shown = false;
    let mut frames: Vec<Sample> = Vec::new();
    let mut views = Vec::new();
    while started.elapsed() < Duration::from_secs(seconds) {
        std::thread::sleep(DUMP_INTERVAL);
        let since = frames.last().map_or(started, |last| last.at + Duration::from_nanos(1));
        frames.extend(handle.samples_since(since));
        let status = handle.status();
        if camera.as_ref() != Some(&status.camera) {
            println!("camera     {}", describe_camera(&status.camera));
            camera = Some(status.camera.clone());
        }
        if models.as_ref() != Some(&status.models) {
            println!("models     {}", describe_models(&status.models));
            models = Some(status.models.clone());
        }
        if !first_frames_shown && status.first_frames.len() >= 10 {
            let stamps: Vec<String> =
                status.first_frames.iter().map(|stamp| format!("#{} +{:.0}", stamp.sequence, stamp.after_ms)).collect();
            println!("first frames (ms after the first): {}", stamps.join(", "));
            first_frames_shown = true;
        }
        if let LinkHealth::Failed(message) = &status.link {
            println!("link       {message}");
        }
        if let Some(error) = &status.error {
            println!("error      {error}");
        }
        let [yaw, pitch, roll, x, y, z] = status.centred;
        let [sent_yaw, sent_pitch, _, sent_x, ..] = status.output;
        let timings = status.timings;
        println!(
            "{:5.1}s {:5.1} fps {:<8} conf {:.2} {}  yaw {yaw:+6.1} pitch {pitch:+6.1} roll {roll:+6.1}  x {x:+5.0} y {y:+5.0} z {z:+5.0}  \
             -> sent yaw {sent_yaw:+6.1} pitch {sent_pitch:+6.1} x {sent_x:+5.0}  \
             | copy {:.1} crop {:.1} landmarks {:.1} pose {:.2} tail {:.2} detect {:.1} ms  | sim polls {}",
            started.elapsed().as_secs_f32(),
            status.fps,
            status.attention.word(),
            status.face_conf,
            if status.centre_set { "centred" } else { "centring" },
            timings.copy,
            timings.crop,
            timings.landmarks,
            timings.pose,
            timings.tail,
            timings.detect,
            status.polls_per_second.map_or_else(|| "-".to_owned(), |rate| format!("{rate:.0}/s")),
        );
        println!(
            "       eyes {}  (iris {:.1} ms, mesh {:.1} ms; noise {:.3}; lean {:+.1}\u{b0}, re-zero {:+.2})",
            gaze_columns(status.gaze.as_ref()),
            timings.eyes,
            timings.mesh,
            status.gaze_noise,
            status.lean,
            status.rezero
        );
        println!("       optics {}", optics_column(&status));
        if let Some(view) = status.eye_view {
            views.push((view, status.eye_format_width));
        }
    }
    let since = frames.last().map_or(started, |last| last.at + Duration::from_nanos(1));
    frames.extend(handle.samples_since(since));
    gaze_report(&frames, camera.as_ref());
    optics_report(&views);
    if let Some(path) = csv {
        match std::fs::write(path, frames_csv(&frames, started)) {
            Ok(()) => println!("frames     {} written to {}", frames.len(), path.display()),
            Err(error) => println!("frames     could not be written to {}: {error}", path.display()),
        }
    }
    release_camera(&handle, &config);
}

/// Switches the dump's tracking off and waits, a second or two at most,
/// for the camera to be let go: a camera whose exposure the eyes lowered
/// gets it back as it closes, rather than keeping it past this process.
fn release_camera(handle: &HeadHandle, config: &HeadConfig) {
    handle.set_config(&HeadConfig { enabled: false, ..config.clone() });
    let waited = Instant::now();
    while handle.status().camera != CameraState::Off && waited.elapsed() < RELEASE_WAIT {
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// What the camera sees of the eyes on a dump line: their width (and at
/// the eyes' own format, if the camera runs in another), the iris's radius
/// and the light on them — what `head::optics` makes of it.
fn optics_column(status: &super::HeadStatus) -> String {
    let Some(view) = status.eye_view else {
        return "no face".to_owned();
    };
    let iris = view.iris_px.map_or_else(|| "-".to_owned(), |radius| format!("{radius:.1}"));
    let (seen, light) = status.eyes_seen().unwrap_or((view.eye_px, view.light));
    let at_format =
        if (seen - view.eye_px).abs() > 0.5 { format!(" ({seen:.0} px at the eyes' format)") } else { String::new() };
    format!(
        "eye {:.1} px{at_format}, iris radius {iris} px, light {:.0}/255 \u{2014} {}",
        view.eye_px,
        light,
        super::optics::describe(seen, Some(light))
    )
}

/// What the camera saw of the eyes on one dump line, and the width of the
/// eyes' own format.
type ViewSample = (super::optics::EyeView, Option<u32>);

/// The run's optics, from the twice-a-second samples of what the camera saw
/// (`views`): the medians and what they allow, and the light on the first
/// and the last line — an exposure lowered for the eyes shows between the
/// two, with the camera line that says so above.
fn optics_report(views: &[ViewSample]) {
    let (Some(first), Some(last)) = (views.first(), views.last()) else {
        println!("optics: no face was seen");
        return;
    };
    let median = |pick: &dyn Fn(&ViewSample) -> Option<f32>| {
        let values: Vec<f32> = views.iter().filter_map(pick).collect();
        (!values.is_empty()).then(|| quantile(&values, 0.5))
    };
    let eye = median(&|(view, width)| Some(view.eye_px_at(*width))).unwrap_or(f32::NAN);
    let iris = median(&|(view, _)| view.iris_px);
    let light = median(&|(view, _)| Some(view.light)).unwrap_or(f32::NAN);
    let (first, last) = (first.0.light, last.0.light);
    println!(
        "optics: eyes {eye:.1} px wide at the eyes' format, iris radius {} px, light median {light:.0}/255 (first {first:.0}, \
         last {last:.0}); one pixel of iris \u{2248} {:.1}\u{b0}, a fixation good to {:.1}\u{b0} at best \u{2014} {}",
        iris.map_or_else(|| "-".to_owned(), |radius| format!("{radius:.1}")),
        super::optics::degrees_per_pixel(eye),
        super::optics::fixation_error_deg(eye),
        super::optics::describe(eye, Some(light))
    );
}

/// One eye as the dump line shows it: across, down, openness against its
/// usual, confidence, the iris's radius in pixels — `?` after an eye that
/// is out; a dash where the eye was not read.
fn eye_column(reading: Option<&EyeReading>) -> String {
    reading.map_or_else(
        || "               -               ".to_owned(),
        |eye| {
            format!(
                "a{:+.3} d{:+.3} o{:.2} c{:.2} r{:4.1}{}",
                eye.across,
                eye.down,
                eye.openness,
                eye.conf,
                eye.iris_px,
                if eye.seen() { " " } else { "?" }
            )
        },
    )
}

/// A screen point, or a dash.
fn point_column(point: Option<[f32; 2]>) -> String {
    point.map_or_else(|| "      -      ".to_owned(), |[x, y]| format!("{x:+.2},{y:+.2}"))
}

/// The dump line's eye columns: right eye, left eye, both together, the
/// fixation, and on the screen or not.
fn gaze_columns(gaze: Option<&GazeFrame>) -> String {
    let Some(gaze) = gaze else {
        return "not read (no face, or the eye network is not loaded)".to_owned();
    };
    let [right, left] = &gaze.eyes;
    let on = match gaze.on_screen {
        Some(true) => "on screen",
        Some(false) => "OFF SCREEN",
        None => "unknown",
    };
    let moment = if gaze.blink {
        "blink"
    } else if gaze.moving {
        "saccade"
    } else {
        "fixed"
    };
    format!(
        "R {}  L {}  -> pt {}  fix {}  {moment:<7} {on}",
        eye_column(right.as_ref()),
        eye_column(left.as_ref()),
        point_column(gaze.point),
        point_column(gaze.fixation),
    )
}

/// The run's eyes, measured: the camera, what was seen, the noise in each
/// frame and of each part, the span, the gates.
fn gaze_report(frames: &[Sample], camera: Option<&CameraState>) {
    let total = frames.len();
    let tracked = frames.iter().filter(|frame| frame.face.is_some()).count();
    let any = frames
        .iter()
        .filter(|frame| frame.face.is_some())
        .filter(|frame| frame.gaze.is_some_and(|gaze| gaze.point.is_some()))
        .count();
    let blinks = frames.iter().filter(|frame| frame.gaze.is_some_and(|gaze| gaze.blink)).count();
    let both: Vec<BothSeen> = frames
        .iter()
        .filter(|frame| frame.face.is_some())
        .filter_map(|frame| {
            let gaze = frame.gaze?;
            match (gaze.eyes, gaze.traces) {
                ([Some(right), Some(left)], [Some(right_trace), Some(left_trace)]) if right.seen() && left.seen() => {
                    Some((frame.at, [right, left], [right_trace, left_trace], gaze.point))
                }
                _ => None,
            }
        })
        .collect();
    println!("eyes over the run:");
    println!("  camera {}", camera.map_or_else(|| "never opened".to_owned(), describe_camera));
    println!(
        "  frames {total}, face tracked {tracked}, an eye in {any} ({:.0} % of tracked), both {} ({:.0} %), blinks {blinks}",
        percent(any, tracked),
        both.len(),
        percent(both.len(), tracked)
    );
    let read: Vec<EyeReading> = frames
        .iter()
        .filter(|frame| frame.face.is_some())
        .filter_map(|frame| frame.gaze)
        .flat_map(|gaze| gaze.eyes)
        .flatten()
        .collect();
    if read.is_empty() {
        println!("  no eye was read: was a face tracked, and did the eye network load?");
        return;
    }
    let column = |pick: fn(&EyeReading) -> f32| read.iter().map(pick).collect::<Vec<f32>>();
    let (confs, opens, scores) = (column(|eye| eye.conf), column(|eye| eye.open), column(|eye| eye.score));
    println!(
        "  confidence p10 {:.2} median {:.2} (shape score median {:.2}); lids open median {:.2} eye widths",
        quantile(&confs, 0.1),
        quantile(&confs, 0.5),
        quantile(&scores, 0.5),
        quantile(&opens, 0.5),
    );
    for (eye, name) in ["right", "left"].iter().enumerate() {
        let one: Vec<EyeReading> = frames
            .iter()
            .filter(|frame| frame.face.is_some())
            .filter_map(|frame| frame.gaze.and_then(|gaze| gaze.eyes[eye]))
            .collect();
        if one.is_empty() {
            continue;
        }
        let pick = |value: fn(&EyeReading) -> f32| one.iter().map(value).collect::<Vec<f32>>();
        let ratios = pick(|eye| (1.0 - eye.ellipse[0].hypot(eye.ellipse[1]).powi(2)).max(0.0).sqrt());
        println!(
            "  {name} eye {:.1} px corner to corner (held canthi); iris radius {:.1} px, {:.2} of the eye; its ellipse \
             minor/major {:.2} (p10 {:.2})",
            quantile(&pick(|eye| eye.width_px), 0.5),
            quantile(&pick(|eye| eye.iris_px), 0.5),
            quantile(&pick(|eye| eye.iris), 0.5),
            quantile(&ratios, 0.5),
            quantile(&ratios, 0.1),
        );
    }
    if both.len() < 10 {
        println!("  too few frames with both eyes seen to measure noise or span");
        return;
    }
    noise_and_span(&both);
}

/// One frame with both eyes seen: when, the two readings, the two traces,
/// and where the default map put them on the screen.
type BothSeen = (Instant, [EyeReading; 2], [EyeTrace; 2], Option<[f32; 2]>);

/// A frame's both eyes as one number — see [`noise_and_span`].
type Pick<'a> = &'a dyn Fn(&[EyeReading; 2], &[EyeTrace; 2]) -> f32;

/// Neighbouring frames with both eyes seen, for frame-to-frame noise.
struct Steps<'a> {
    pairs: Vec<(&'a BothSeen, &'a BothSeen)>,
}

impl<'a> Steps<'a> {
    /// The neighbours among `both`: frames no further apart than
    /// [`NEIGHBOUR_MS`].
    fn of(both: &'a [BothSeen]) -> Self {
        let pairs = both
            .windows(2)
            .filter(|pair| pair[1].0.saturating_duration_since(pair[0].0).as_millis() <= NEIGHBOUR_MS)
            .map(|pair| (&pair[0], &pair[1]))
            .collect();
        Self { pairs }
    }

    /// The frame-to-frame noise of `value`, as a standard deviation: a robust
    /// spread of its steps.
    fn noise(&self, value: Pick<'_>) -> f32 {
        let steps: Vec<f32> = self.pairs.iter().map(|(a, b)| (value(&b.1, &b.2) - value(&a.1, &a.2)).abs()).collect();
        // A difference of two frames carries the noise twice.
        MAD_TO_SIGMA * quantile(&steps, 0.5) / std::f32::consts::SQRT_2
    }
}

/// The reading's noise in each frame side by side, and each part's jitter
/// in pixels: where the noise comes from.
fn compare_frames(both: &[BothSeen], steps: &Steps<'_>) {
    println!("  noise frame to frame, eye widths: across / down with both eyes averaged (right, left alone across)");
    let frame_line = |name: &str, reading: fn(&EyeReading, &EyeTrace) -> [f32; 2]| {
        let both_axis = |axis: usize| {
            move |eyes: &[EyeReading; 2], traces: &[EyeTrace; 2]| {
                f32::midpoint(reading(&eyes[0], &traces[0])[axis], reading(&eyes[1], &traces[1])[axis])
            }
        };
        let one =
            |eye: usize| move |eyes: &[EyeReading; 2], traces: &[EyeTrace; 2]| reading(&eyes[eye], &traces[eye])[0];
        println!(
            "    {name:<38} {:.4} / {:.4}   ({:.4}, {:.4})",
            steps.noise(&both_axis(0)),
            steps.noise(&both_axis(1)),
            steps.noise(&one(0)),
            steps.noise(&one(1))
        );
    };
    frame_line("held canthi (live)", |eye, _| [eye.across, eye.down]);
    frame_line("network's centre, held canthi", |_, trace| trace.network_reading);
    frame_line("this frame's landmark canthi", |_, trace| trace.raw_reading);
    frame_line("network's own corners, held crop", |_, trace| trace.contour_reading);
    let compared: Vec<&BothSeen> =
        both.iter().filter(|(_, _, traces, _)| traces.iter().all(|trace| trace.second_pass.is_some())).collect();
    if compared.len() * 2 >= both.len() {
        frame_line("second pass whole (crop off landmarks)", |_, trace| trace.second_pass.unwrap_or([f32::NAN; 2]));
        frame_line("held canthi, One Euro on them too", |_, trace| trace.filtered.unwrap_or([f32::NAN; 2]));
    }
    let part = |pick: fn(&EyeTrace) -> [f32; 2]| {
        let axis =
            |eye: usize, axis: usize| move |_: &[EyeReading; 2], traces: &[EyeTrace; 2]| pick(&traces[eye])[axis];
        format!(
            "{:.2}/{:.2}",
            f32::hypot(steps.noise(&axis(0, 0)), steps.noise(&axis(0, 1))),
            f32::hypot(steps.noise(&axis(1, 0)), steps.noise(&axis(1, 1)))
        )
    };
    println!(
        "  jitter frame to frame, px (right/left eye): iris centre {} (the network's own {}); held canthi {}; landmark \
         canthi {}; network's corners {}",
        part(|trace| trace.iris),
        part(|trace| trace.network),
        part(|trace| trace.held),
        part(|trace| trace.raw),
        part(|trace| trace.contour)
    );
}

/// The eyes' noise in each frame and of each part, the span, and the gates,
/// over frames with both seen.
fn noise_and_span(both: &[BothSeen]) {
    let steps = Steps::of(both);
    let span = |value: Pick<'_>| {
        let values: Vec<f32> = both.iter().map(|(_, eyes, traces, _)| value(eyes, traces)).collect();
        quantile(&values, 0.98) - quantile(&values, 0.02)
    };
    let across = |eyes: &[EyeReading; 2], _: &[EyeTrace; 2]| f32::midpoint(eyes[0].across, eyes[1].across);
    let down = |eyes: &[EyeReading; 2], _: &[EyeTrace; 2]| f32::midpoint(eyes[0].down, eyes[1].down);
    let (noise_across, noise_down) = (steps.noise(&across), steps.noise(&down));
    let (span_across, span_down) = (span(&across), span(&down));
    compare_frames(both, &steps);
    let rest = if noise_across <= REST_NOISE_GATE { "passed" } else { "FAILED" };
    println!(
        "  third-pass gate: rest noise across {noise_across:.4} against {REST_NOISE_GATE:.3} eye widths with the held \
         canthi \u{2014} {rest}"
    );
    println!(
        "  span covered this run (2nd to 98th percentile): across {span_across:.3}, down {span_down:.3} eye widths"
    );
    println!(
        "  a look edge to edge should span about {EXPECTED_SPAN_ACROSS:.2} across and {EXPECTED_SPAN_DOWN:.2} down \
         (27-inch screen at 70 cm)"
    );
    let points: Vec<[f32; 2]> = both.iter().filter_map(|(_, _, _, point)| *point).collect();
    if points.len() >= 10 {
        let xs: Vec<f32> = points.iter().map(|point| point[0]).collect();
        let ys: Vec<f32> = points.iter().map(|point| point[1]).collect();
        println!(
            "  on the screen (default map): x from {:+.2} to {:+.2}, y from {:+.2} to {:+.2} (2nd to 98th percentile)",
            quantile(&xs, 0.02),
            quantile(&xs, 0.98),
            quantile(&ys, 0.02),
            quantile(&ys, 0.98)
        );
    }
    let ratio = |span: f32, noise: f32| if noise > 0.0 { span / noise } else { f32::INFINITY };
    let (expected_across, expected_down) =
        (ratio(EXPECTED_SPAN_ACROSS, noise_across), ratio(EXPECTED_SPAN_DOWN, noise_down));
    let (seen_across, seen_down) = (ratio(span_across, noise_across), ratio(span_down, noise_down));
    println!(
        "  span over noise: expected edge to edge {expected_across:.1}\u{d7} across, {expected_down:.1}\u{d7} down; \
         seen this run {seen_across:.1}\u{d7} across, {seen_down:.1}\u{d7} down"
    );
    let verdict = if seen_across >= GAZE_GATE {
        "gate passed on what was seen: the eyes covered at least five times their noise across"
    } else if expected_across >= GAZE_GATE {
        "gate open: the noise allows it, if a look edge to edge spans what the geometry says — \
         to be measured with the driver looking at the four corners"
    } else {
        "gate failed: even a full edge-to-edge look would not span five times the noise; no lean"
    };
    println!("verdict: {verdict}");
}

/// Each eye's columns in the frames file, after its `r_` or `l_`.
const CSV_EYE_COLUMNS: [&str; 34] = [
    "across",
    "down",
    "open",
    "upper",
    "openness",
    "iris",
    "iris_px",
    "ellipse_x",
    "ellipse_y",
    "score",
    "conf",
    "width_px",
    "raw_across",
    "raw_down",
    "network_across",
    "network_down",
    "contour_across",
    "contour_down",
    "second_across",
    "second_down",
    "filtered_across",
    "filtered_down",
    "iris_x",
    "iris_y",
    "network_x",
    "network_y",
    "held_x",
    "held_y",
    "raw_x",
    "raw_y",
    "contour_x",
    "contour_y",
    "trace",
    "seen",
];

/// Every frame as comma-separated values, one line each, times from `start`.
fn frames_csv(frames: &[Sample], start: Instant) -> String {
    let mut out = String::from("ms,tracked,yaw,pitch,x_mm");
    for prefix in ["r", "l"] {
        for name in CSV_EYE_COLUMNS {
            let _ = write!(out, ",{prefix}_{name}");
        }
    }
    out.push_str(",point_x,point_y,fixation_x,fixation_y,on_screen,blink,moving\n");
    let blank = |out: &mut String, count: usize| {
        for _ in 0..count {
            out.push(',');
        }
    };
    for frame in frames {
        let _ = write!(out, "{}", frame.at.saturating_duration_since(start).as_millis());
        if let Some(face) = frame.face {
            let _ = write!(out, ",1,{:.2},{:.2},{:.1}", face.pose[0], face.pose[1], face.pose[3]);
        } else {
            out.push_str(",0");
            blank(&mut out, 3);
        }
        let gaze = frame.gaze.unwrap_or_default();
        for (eye, trace) in gaze.eyes.iter().zip(gaze.traces) {
            let (Some(eye), Some(trace)) = (eye, trace) else {
                blank(&mut out, CSV_EYE_COLUMNS.len());
                continue;
            };
            let _ = write!(
                out,
                ",{:.4},{:.4},{:.3},{:.3},{:.3},{:.3},{:.2},{:.3},{:.3},{:.3},{:.3},{:.1}",
                eye.across,
                eye.down,
                eye.open,
                eye.upper,
                eye.openness,
                eye.iris,
                eye.iris_px,
                eye.ellipse[0],
                eye.ellipse[1],
                eye.score,
                eye.conf,
                eye.width_px
            );
            let second = trace.second_pass.unwrap_or([f32::NAN; 2]);
            let filtered = trace.filtered.unwrap_or([f32::NAN; 2]);
            for value in
                [trace.raw_reading, trace.network_reading, trace.contour_reading, second, filtered].iter().flatten()
            {
                if value.is_finite() {
                    let _ = write!(out, ",{value:.4}");
                } else {
                    out.push(',');
                }
            }
            for value in [trace.iris, trace.network, trace.held, trace.raw, trace.contour].iter().flatten() {
                let _ = write!(out, ",{value:.2}");
            }
            let _ = write!(out, ",1,{}", u8::from(eye.seen()));
        }
        for point in [gaze.point, gaze.fixation] {
            if let Some([x, y]) = point {
                let _ = write!(out, ",{x:.3},{y:.3}");
            } else {
                blank(&mut out, 2);
            }
        }
        if let Some(on) = gaze.on_screen {
            let _ = write!(out, ",{}", u8::from(on));
        } else {
            out.push(',');
        }
        let _ = write!(out, ",{},{}", u8::from(gaze.blink), u8::from(gaze.moving));
        out.push('\n');
    }
    out
}

/// `part` of `whole` as a percentage; zero of nothing.
fn percent(part: usize, whole: usize) -> f32 {
    let as_f32 = |count: usize| f32::from(u16::try_from(count).unwrap_or(u16::MAX));
    if whole == 0 { 0.0 } else { 100.0 * as_f32(part) / as_f32(whole) }
}

/// The value `fraction` of the way through `values` once sorted; NaN for
/// none.
fn quantile(values: &[f32], fraction: f32) -> f32 {
    let mut sorted = values.to_vec();
    sorted.sort_by(f32::total_cmp);
    let last = sorted.len().saturating_sub(1);
    let position = (fraction.clamp(0.0, 1.0) * f32::from(u16::try_from(last).unwrap_or(u16::MAX))).round();
    sorted.get(model::to_index(position).min(last)).copied().unwrap_or(f32::NAN)
}

/// The `--head-dump` length from its argument: 30 s bare, else 1–3600.
///
/// # Errors
/// Returns the message to print if the value is not a whole number in range.
pub fn dump_seconds(value: Option<&str>) -> Result<u64, String> {
    let Some(value) = value else {
        return Ok(DUMP_DEFAULT_SECS);
    };
    let seconds = value
        .trim()
        .parse::<u64>()
        .map_err(|_error| "--head-dump wants whole seconds, e.g. --head-dump=60".to_owned())?;
    if (1..=3600).contains(&seconds) { Ok(seconds) } else { Err("--head-dump runs for 1 to 3600 seconds".to_owned()) }
}

/// `--head-bench`: Phase 0's measurement, repeatable on any machine.
pub fn bench() {
    let Some(folder) = crate::ui::find_asset_dir("models") else {
        println!("error: assets\\models was not found beside race-overlay.exe");
        return;
    };
    println!(
        "{BENCH_RUNS} timed runs per network under ONNX Runtime on one thread, a fixed 224x224 input, after {BENCH_WARMUP_RUNS} warm-up runs"
    );
    let input = bench_input();
    let mut landmark_medians = Vec::new();
    for (label, file, quality) in [
        ("face detector", model::DETECTOR_FILE, None),
        ("landmarks, Accurate", model::landmark_file(HeadQuality::Accurate), Some(HeadQuality::Accurate)),
        ("landmarks, Fast", model::landmark_file(HeadQuality::Fast), Some(HeadQuality::Fast)),
    ] {
        let loading = Instant::now();
        let mut network = match Network::load(&folder.join(file)) {
            Ok(network) => network,
            Err(error) => {
                println!("{label} ({file}): could not load: {error:#}");
                continue;
            }
        };
        println!("{label} ({file}): loaded and optimised in {:.0} ms", loading.elapsed().as_secs_f32() * 1000.0);
        let Some(times) = time_runs(&mut network, &input) else {
            continue;
        };
        let at = |fraction: usize| times.get(times.len() * fraction / 100).copied().unwrap_or(f32::NAN);
        let mean = times.iter().sum::<f32>() / f32::from(u16::try_from(times.len()).unwrap_or(u16::MAX));
        println!(
            "  min {:.2}  median {:.2}  mean {mean:.2}  p95 {:.2}  max {:.2} ms",
            at(0),
            at(50),
            at(95),
            times.last().copied().unwrap_or(f32::NAN)
        );
        if let Some(quality) = quality {
            landmark_medians.push((quality, at(50)));
        }
    }
    bench_eyes(&folder);
    bench_copies();
    let median_of = |wanted: HeadQuality| {
        landmark_medians.iter().find(|(quality, _)| *quality == wanted).map(|(_, median)| *median)
    };
    match (median_of(HeadQuality::Accurate), median_of(HeadQuality::Fast)) {
        (Some(accurate), _) if accurate <= LANDMARK_BUDGET_MS => {
            println!(
                "verdict: Accurate ({accurate:.1} ms) is within the {LANDMARK_BUDGET_MS} ms budget with ONNX Runtime: keep it the default"
            );
        }
        (_, Some(fast)) if fast <= LANDMARK_BUDGET_MS => {
            println!(
                "verdict: Accurate misses the {LANDMARK_BUDGET_MS} ms budget with ONNX Runtime; Fast ({fast:.1} ms) meets it: make Fast the default"
            );
        }
        _ => println!(
            "verdict: neither landmark model meets the {LANDMARK_BUDGET_MS} ms budget with ONNX Runtime on one thread: the tracker will fall behind the camera on this machine"
        ),
    }
}

/// A 1080p frame and 66 landmarks of a face filling a third of its height,
/// eyes 75 pixels corner to corner: what the eye networks are timed on.
fn bench_face() -> (capture::Frame, [model::Landmark; model::LANDMARK_COUNT]) {
    let (width, height) = (1920, 1080);
    let bgra: Vec<u8> = (0..width * height * 4).map(|index| u8::try_from((index / 4) % 251).unwrap_or(0)).collect();
    let frame = capture::Frame { width, height, bgra, ..capture::Frame::default() };
    let mut points = [model::Landmark { x: 960.0, y: 560.0, conf: 0.9 }; model::LANDMARK_COUNT];
    // The jaw from ear to ear and the chin, the brows, then the corners.
    for (index, x, y) in
        [(0, 790.0, 470.0), (16, 1130.0, 470.0), (8, 960.0, 720.0), (19, 870.0, 400.0), (24, 1050.0, 400.0)]
    {
        points[index] = model::Landmark { x, y, conf: 0.9 };
    }
    for (index, x) in [(36, 840.0), (39, 915.0), (42, 1005.0), (45, 1080.0)] {
        points[index] = model::Landmark { x, y: 470.0, conf: 0.9 };
    }
    (frame, points)
}

/// `MediaPipe` Iris and the face mesh, each with its crops and decode, timed
/// as the tracker runs them.
fn bench_eyes(folder: &Path) {
    let (frame, points) = bench_face();
    let corners = super::canthi::CANTHI
        .map(|[first, second]| [[points[first].x, points[first].y], [points[second].x, points[second].y]]);
    match Network::load(&folder.join(model::IRIS_FILE)) {
        Ok(mut network) => {
            let mut inputs = [vec![0.0; IRIS_INPUT_LEN], vec![0.0; IRIS_INPUT_LEN]];
            let (mut frames, mut runs) = (Vec::with_capacity(BENCH_RUNS), Vec::with_capacity(2 * BENCH_RUNS));
            for run in 0..BENCH_WARMUP_RUNS + BENCH_RUNS {
                let started = Instant::now();
                let crops = iris::cut(&frame, &corners, &mut inputs);
                for (crop, input) in crops.iter().zip(&inputs) {
                    let Some(crop) = crop else {
                        continue;
                    };
                    let one = Instant::now();
                    let decoded = network.run_shaped(iris::IRIS_SHAPE, input).and_then(|outputs| {
                        let contour = model::output_named(&outputs, iris::CONTOUR_OUTPUT)?;
                        let found = model::output_named(&outputs, iris::IRIS_OUTPUT)?;
                        Ok(crop.decode(contour, found))
                    });
                    if let Err(error) = decoded {
                        println!("MediaPipe Iris: inference failed: {error:#}");
                        return;
                    }
                    if run >= BENCH_WARMUP_RUNS {
                        runs.push(one.elapsed().as_secs_f32() * 1000.0);
                    }
                }
                if run >= BENCH_WARMUP_RUNS {
                    frames.push(started.elapsed().as_secs_f32() * 1000.0);
                }
            }
            println!(
                "MediaPipe Iris ({}): one eye's run and decode median {:.2}  p95 {:.2} ms; both eyes with their crops \
                 from 1080p median {:.2}  p95 {:.2} ms a frame",
                model::IRIS_FILE,
                quantile(&runs, 0.5),
                quantile(&runs, 0.95),
                quantile(&frames, 0.5),
                quantile(&frames, 0.95)
            );
        }
        Err(error) => println!("MediaPipe Iris ({}): could not load: {error:#}", model::IRIS_FILE),
    }
    match Network::load(&folder.join(model::FACE_MESH_FILE)) {
        Ok(mut network) => {
            let Some(roi) = FaceRoi::from_landmarks(&points) else {
                return;
            };
            let mut input = vec![0.0; mesh::MESH_INPUT_LEN];
            let mut times = Vec::with_capacity(BENCH_RUNS);
            for run in 0..BENCH_WARMUP_RUNS + BENCH_RUNS {
                let started = Instant::now();
                roi.sample_into(&frame, &mut input);
                let decoded = network.run_shaped(mesh::MESH_SHAPE, &input).and_then(|outputs| {
                    let landmarks = model::output_named(&outputs, mesh::LANDMARKS_OUTPUT)?;
                    let score = model::output_named(&outputs, mesh::SCORE_OUTPUT)?.first().copied().unwrap_or(0.0);
                    Ok(mesh::decode(landmarks, score, &roi))
                });
                if let Err(error) = decoded {
                    println!("face mesh: inference failed: {error:#}");
                    return;
                }
                if run >= BENCH_WARMUP_RUNS {
                    times.push(started.elapsed().as_secs_f32() * 1000.0);
                }
            }
            println!(
                "face mesh ({}), its {:.0}-pixel crop, run and decode: median {:.2}  p95 {:.2} ms a frame",
                model::FACE_MESH_FILE,
                roi.side,
                quantile(&times, 0.5),
                quantile(&times, 0.95)
            );
        }
        Err(error) => println!("face mesh ({}): could not load: {error:#}", model::FACE_MESH_FILE),
    }
}

/// The capture thread's frame copy at the head's mode and the eyes', from a
/// strided buffer like the camera's: the part of a bigger mode this process
/// pays for itself (the decode to BGRA is the system's, before it).
fn bench_copies() {
    for (width, height) in [(640_usize, 480_usize), (1920, 1080)] {
        let stride = width * 4 + 64;
        let bytes = vec![7_u8; stride * height];
        let plane = windows::Graphics::Imaging::BitmapPlaneDescription {
            StartIndex: 0,
            Width: i32::try_from(width).unwrap_or(0),
            Height: i32::try_from(height).unwrap_or(0),
            Stride: i32::try_from(stride).unwrap_or(0),
        };
        let mut frame = capture::Frame::default();
        let mut times = Vec::with_capacity(BENCH_RUNS);
        for run in 0..BENCH_WARMUP_RUNS + BENCH_RUNS {
            let started = Instant::now();
            let copied = capture::copy_rows(&mut frame, &bytes, plane, width, height);
            if run >= BENCH_WARMUP_RUNS && copied {
                times.push(started.elapsed().as_secs_f32() * 1000.0);
            }
        }
        println!(
            "frame copy {width}\u{d7}{height}: median {:.2}  p95 {:.2} ms",
            quantile(&times, 0.5),
            quantile(&times, 0.95)
        );
    }
}

/// Times [`BENCH_RUNS`] runs, sorted ascending; `None` (printed) on an error.
fn time_runs(network: &mut Network, input: &[f32]) -> Option<Vec<f32>> {
    for _ in 0..BENCH_WARMUP_RUNS {
        if let Err(error) = network.run(input) {
            println!("  inference failed: {error:#}");
            return None;
        }
    }
    let mut times = Vec::with_capacity(BENCH_RUNS);
    for _ in 0..BENCH_RUNS {
        let started = Instant::now();
        if let Err(error) = network.run(input) {
            println!("  inference failed: {error:#}");
            return None;
        }
        times.push(started.elapsed().as_secs_f32() * 1000.0);
    }
    times.sort_by(f32::total_cmp);
    Some(times)
}

/// A fixed, face-sized input: a smooth pattern in the normalised range, so
/// no layer sees an unrealistic all-zero tensor.
fn bench_input() -> Vec<f32> {
    let side = model::INPUT_SIZE;
    (0..3 * side * side)
        .map(|index| {
            let wave = u16::try_from(index % 251).unwrap_or(0);
            f32::from(wave) / 125.0 - 1.0
        })
        .collect()
}

fn describe_camera(camera: &CameraState) -> String {
    match camera {
        CameraState::Off => "off".to_owned(),
        CameraState::Opening => "opening…".to_owned(),
        CameraState::Open { name, format, note } => match note {
            Some(note) => format!("{name}, {format} — {note}"),
            None => format!("{name}, {format}"),
        },
        CameraState::NoCamera => "no camera found; plug one in (the overlay keeps looking every 2 s)".to_owned(),
        CameraState::Denied => {
            "Windows is blocking camera access for desktop apps (Settings > Privacy > Camera)".to_owned()
        }
        CameraState::Failed(message) => format!("failed: {message}"),
    }
}

fn describe_models(models: &ModelState) -> String {
    match models {
        ModelState::Idle => "not loaded".to_owned(),
        ModelState::Loading(quality) => format!("loading {}…", quality.label()),
        ModelState::Ready(quality) => format!("{} ready", quality.label()),
        ModelState::Failed(message) => format!("failed: {message}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sweep_is_a_triangle() {
        for (seconds, expected) in [(0.0, 0.0), (1.5, 1.0), (3.0, 0.0), (4.5, -1.0), (6.0, 0.0), (0.75, 0.5)] {
            assert!((triangle(seconds, 6.0) - expected).abs() < 1e-5, "{seconds}");
        }
    }

    #[test]
    fn sweep_axes_have_the_planned_amplitudes() {
        assert_eq!(sweep_axis("Yaw").map(|(index, _, unit)| (index, unit)), Some((0, "deg")));
        assert_eq!(sweep_axis("x").map(|(index, _, unit)| (index, unit)), Some((3, "mm")));
        assert!(sweep_axis("pitch").is_some_and(|(_, amplitude, _)| (amplitude - 20.0).abs() < f32::EPSILON));
        assert!(sweep_axis("z").is_some_and(|(_, amplitude, _)| (amplitude - 100.0).abs() < f32::EPSILON));
        assert_eq!(sweep_axis("sideways"), None);
    }

    #[test]
    fn quantiles_pick_from_the_sorted_values() {
        let values = [5.0, 1.0, 3.0, 2.0, 4.0];
        assert!((quantile(&values, 0.5) - 3.0).abs() < f32::EPSILON);
        assert!((quantile(&values, 0.0) - 1.0).abs() < f32::EPSILON);
        assert!((quantile(&values, 1.0) - 5.0).abs() < f32::EPSILON);
        assert!(quantile(&[], 0.5).is_nan());
        assert!((percent(1, 4) - 25.0).abs() < f32::EPSILON && percent(3, 0).abs() < f32::EPSILON);
    }

    #[test]
    fn the_frames_file_has_a_column_for_every_heading() {
        let start = Instant::now();
        let eye = EyeReading {
            across: 0.01,
            down: -0.02,
            open: 0.3,
            upper: 0.15,
            iris: 0.4,
            iris_px: 15.0,
            ellipse: [0.2, 0.05],
            score: 0.9,
            openness: 0.95,
            conf: 0.7,
            width_px: 75.0,
        };
        let gaze = GazeFrame {
            eyes: [Some(eye), Some(eye)],
            point: Some([0.1, -0.2]),
            fixation: None,
            on_screen: Some(true),
            blink: false,
            moving: true,
            traces: [Some(EyeTrace::default()), None],
        };
        let frames = [
            Sample { at: start, face: None, gaze: None },
            Sample {
                at: start + Duration::from_millis(33),
                face: Some(super::super::calibrate::Reading { pose: [1.0; 6], upper_conf: 0.9, lower_conf: 0.9 }),
                gaze: Some(gaze),
            },
        ];
        let csv = frames_csv(&frames, start);
        let columns: Vec<usize> = csv.lines().map(|line| line.split(',').count()).collect();
        let width = 5 + 2 * CSV_EYE_COLUMNS.len() + 7;
        assert_eq!(columns, vec![width, width, width], "{csv}");
        assert!(csv.lines().nth(2).is_some_and(|line| line.starts_with("33,1,") && line.ends_with(",1,0,1")));
    }

    #[test]
    fn the_dump_length_is_validated() {
        assert_eq!(dump_seconds(None), Ok(DUMP_DEFAULT_SECS));
        assert_eq!(dump_seconds(Some("90")), Ok(90));
        let zero = dump_seconds(Some("0")).expect_err("zero seconds is refused");
        assert!(zero.contains("1 to 3600"), "{zero}");
        let word = dump_seconds(Some("soon")).expect_err("a word is refused");
        assert!(word.contains("whole seconds"), "{word}");
    }
}
