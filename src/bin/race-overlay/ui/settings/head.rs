// Rust guideline compliant 2026-02-16

//! The Head Tracking page: how things are, three things to do, and every
//! control under Advanced.
//!
//! Flynn, after driving with it (2026-10-10): "a bit more like Apple, simple
//! and easy for the user, any calibration, show visuals of where the user
//! should look." The page as first built was a control panel — a six-axis
//! table, sliders, a link block and a calibration section of bars — which
//! is right for tuning and wrong as the first thing a driver sees. So the
//! Content tab opens on a front page:
//!
//! - a **status card**: the state in large type (or the problem, with its
//!   fix), the camera's rate and whether iRacing is reading the link, the
//!   on/off switch, and the landmark dots beside it;
//! - three large buttons: **Recentre** (after a 3-2-1, so the driver can
//!   look from this window back to the horizon first), **Set up** (the
//!   assistant in [`setup`], which replaces the front page while it runs)
//!   and **Feel**;
//! - **Feel**, the one tuning most drivers will touch: three movement and
//!   three steadiness presets that write the existing gain, expo and
//!   smoothing fields, with a "Custom" tag when the saved values match none;
//! - **Show where I'm looking**, a switch on its own card beside them: the
//!   gaze marker on the overlay (`crate::ui::gaze_marker`), how the driver
//!   judges the eyes — not buried under Advanced;
//! - **Advanced**, collapsed, holding the control panel as it was, and an
//!   EYES section: the eyes on or off, the lean, the calibration's result.
//!
//! See `plans/head-tracking.md`, "Setup assistant". The Layout tab — the
//! chip's place and size — is unchanged. Like every page, this one never
//! acts: it edits the config and asks the app through [`Outcome`].

mod pictures;
mod setup;

use std::time::{Duration, Instant};

use egui::{Color32, RichText, Slider, Stroke, Ui};

use super::{
    CONTROL_BG, EDGE, HOVER_FILL, HeadPage, MUTED, Outcome, PanelTab, SELECTED_FILL, TEXT, WINDOW_BG, position,
    reset_page, scale, section_label,
};
use crate::config::{AxisConfig, GazeLean, HeadConfig, HeadQuality};
use crate::head::calibrate::{self, Capture, Request, Stage};
use crate::head::capture::CameraState;
use crate::head::optics;
use crate::head::state::{Attention, Band, Thresholds, UPPER_VISIBLE_ABOVE};
use crate::head::{HeadStatus, LinkHealth, ModelState};
use crate::ui::{ALERT, CAUTION, READOUT_FAMILY, SIGNAL};

/// The front page's Recentre and the assistant's Set centre count this long
/// before taking the centre: the driver pressed a button in this window and
/// needs a moment to look back at the horizon. Three seconds is a 3-2-1.
const COUNTDOWN: Duration = Duration::from_secs(3);

/// A count older than its own length by this much is dropped rather than
/// fired: the page was not drawn when it ran out (the window was closed, or
/// another tab was showing), and a recentre now would take wherever the
/// driver happens to be looking now.
const COUNTDOWN_STALE: Duration = Duration::from_secs(1);

/// How long the Recentre button says "Centre set" afterwards.
const RECENTRED_NOTE: Duration = Duration::from_secs(2);

/// While anything on the page moves — a count, a pulsing target — it
/// redraws at least this often: 30 fps is smooth for a 1 Hz pulse.
const ANIMATION_REDRAW: Duration = Duration::from_millis(33);

/// The status card's and Feel panel's corners: the settings window's own
/// content frame uses 12 and its controls 6; a card inside a page sits
/// between.
const CARD_ROUNDING: f32 = 10.0;

/// The status word, in points: the largest type on the page.
const STATUS_SIZE: f32 = 34.0;

/// Barlow Condensed's line, in ems: ascent 1.0 and descent 0.2, no gap.
const DISPLAY_LINE_EM: f32 = 1.2;

/// How far below the middle of a Barlow line the middle of a capital sits,
/// in ems: the capitals are 0.7 em tall and stand on the baseline, 1.0 em
/// down a 1.2 em line. A mark beside a word lines up with this, not with
/// the line, or it reads as floating high.
const DISPLAY_CAPS_DROP_EM: f32 = 0.05;

/// The landmark dots beside the status, in points: 4:3, like the camera.
const STATUS_DOTS: egui::Vec2 = egui::vec2(132.0, 99.0);

/// A front-page button's height: two lines of type and room around them.
const TILE_HEIGHT: f32 = 62.0;

/// A Feel choice's height.
const CHOICE_HEIGHT: f32 = 52.0;

/// Feel's label column: wide enough for STEADINESS and the Custom tag.
const FEEL_LABEL_WIDTH: f32 = 104.0;

/// The gap between buttons in a row, and between the rows.
const TILE_GAP: f32 = 10.0;

/// Feel's movement presets describe themselves by what this head turn
/// shows: a typical look at an apex.
const EXAMPLE_TURN: f32 = 25.0;

/// A saved value within this of a preset's is that preset's: presets write
/// exact tenths, so only a value really moved by hand reads as Custom.
const PRESET_TOLERANCE: f32 = 0.005;

/// The eyes' dead zone slider's range, as a share of the screen's middle:
/// from a lean that starts almost at once to one only the outer fifths
/// reach.
const DEAD_ZONE_RANGE: std::ops::RangeInclusive<f32> = 0.1..=0.6;

/// The page's own state, kept on the window between frames.
#[derive(Debug, Default)]
pub(super) struct HeadUi {
    /// The setup assistant, while it runs.
    assistant: Option<setup::Assistant>,
    /// Whether Feel's presets are open under the buttons.
    feel_open: bool,
    /// The front page's Recentre, counting down or just done.
    recentre: Option<Recentre>,
    /// Whether the Content tab was drawn last frame: the only time the
    /// landmark dots are wanted.
    content_shown: bool,
}

impl HeadUi {
    /// Whether the Content tab, with its landmark dots, was last on screen.
    pub(super) fn content_shown(&self) -> bool {
        self.content_shown
    }

    /// Whether the setup assistant was last on screen.
    pub(super) fn assistant_shown(&self) -> bool {
        self.content_shown && self.assistant.is_some()
    }

    /// Whether the setup assistant is at the eyes' steps, which read the
    /// eyes whatever the settings say and draw the gaze marker.
    pub(super) fn wants_eyes(&self) -> bool {
        self.assistant.as_ref().is_some_and(setup::Assistant::wants_eyes)
    }

    /// The page as a demo screenshot wants it: `feel` opens Feel, `setup-1`
    /// to `setup-8` start the assistant at that step. `None` for any other
    /// name.
    pub(super) fn demo(section: &str, now: Instant) -> Option<Self> {
        if section == "feel" {
            return Some(Self { feel_open: true, ..Self::default() });
        }
        let step = section.strip_prefix("setup-")?.parse::<usize>().ok()?;
        Some(Self { assistant: Some(setup::Assistant::demo(step, now)?), ..Self::default() })
    }
}

/// The front page's Recentre.
#[derive(Debug, Clone, Copy)]
enum Recentre {
    /// Counting down since then.
    Counting(Instant),
    /// Taken then.
    Done(Instant),
}

/// Whole seconds left of a count begun at `since`, rounded up: 3, 2, 1.
/// `None` once it has run out.
fn seconds_left(since: Instant, now: Instant) -> Option<u64> {
    let left = COUNTDOWN.checked_sub(now.saturating_duration_since(since)).filter(|left| !left.is_zero())?;
    Some(left.as_secs() + u64::from(left.subsec_nanos() > 0))
}

/// `text` in the display face — Barlow Condensed, the overlay's face for a
/// figure that stands alone — at `size`. Named directly, not through
/// `ui::readout`, which italicises for the Retro theme: this window keeps
/// straight type whatever the panels wear.
fn display_type(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text).family(egui::FontFamily::Name(READOUT_FAMILY.into())).size(size)
}

/// How a status reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tone {
    /// Working: green.
    Good,
    /// Nothing wrong, nothing to celebrate.
    Quiet,
    /// Worth a look: amber.
    Caution,
    /// Broken: red.
    Problem,
}

impl Tone {
    /// The colour of the words.
    fn colour(self) -> Color32 {
        match self {
            Self::Good => SIGNAL,
            Self::Quiet => TEXT,
            Self::Caution => CAUTION,
            Self::Problem => ALERT,
        }
    }

    /// The colour of the status card's square: quiet states are grey, as
    /// on the chip.
    fn mark(self) -> Color32 {
        if self == Self::Quiet { MUTED } else { self.colour() }
    }
}

/// The one thing the status card can fix from where it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fix {
    CameraPrivacy,
    RepairLink,
}

/// What the status card says.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Headline {
    /// The state, or the problem, in large type.
    word: String,
    tone: Tone,
    /// The small line under it.
    facts: String,
    fix: Option<Fix>,
}

impl Headline {
    fn new(word: &str, tone: Tone, facts: impl Into<String>) -> Self {
        Self { word: word.to_owned(), tone, facts: facts.into(), fix: None }
    }

    fn with_fix(self, fix: Fix) -> Self {
        Self { fix: Some(fix), ..self }
    }
}

/// What the status card says for `page`, most urgent problem first; `eyes`
/// says the eyes are wanted (on, or the marker), which adds what the camera
/// makes of them to the facts.
///
/// The camera before the tracker before the link: each needs the one before
/// it to be any use. A sim waiting for a restart is amber, not red —
/// nothing is broken, the sim just has to be started again.
fn headline(enabled: bool, eyes: bool, page: &HeadPage) -> Headline {
    const STARTING: &str = "Opening the camera and loading the tracker\u{2026}";
    if !enabled {
        return Headline::new("Off", Tone::Quiet, "Turn it on to look into corners with your webcam.");
    }
    let Some(status) = &page.status else {
        return Headline::new("Starting", Tone::Quiet, STARTING);
    };
    match &status.camera {
        CameraState::NoCamera => {
            return Headline::new("No camera", Tone::Problem, "Plug one in; the overlay keeps looking.");
        }
        CameraState::Denied => {
            return Headline::new(
                "Camera blocked",
                Tone::Problem,
                "Windows is blocking camera access for desktop apps.",
            )
            .with_fix(Fix::CameraPrivacy);
        }
        CameraState::Failed(message) => return Headline::new("Camera failed", Tone::Problem, message.as_str()),
        CameraState::Off | CameraState::Opening | CameraState::Open { .. } => {}
    }
    if let ModelState::Failed(message) = &status.models {
        return Headline::new("Tracker failed", Tone::Problem, message.as_str());
    }
    let link_failed = match &status.link {
        LinkHealth::Failed(message) => Some(message.clone()),
        LinkHealth::Closed | LinkHealth::ReadOnly | LinkHealth::Writing => None,
    };
    if !page.link.is_ready() || link_failed.is_some() {
        let why = page.link.error.clone().or(link_failed).unwrap_or_else(|| {
            if page.link.dll_present {
                "iRacing's head-tracking setting points somewhere else.".to_owned()
            } else {
                "NPClient64.dll is missing beside race-overlay.exe.".to_owned()
            }
        });
        return Headline::new("No link to iRacing", Tone::Problem, why).with_fix(Fix::RepairLink);
    }
    let facts = facts(status, eyes);
    if page.restart_sim {
        return Headline::new("Restart iRacing to connect", Tone::Caution, facts);
    }
    let starting = matches!(status.camera, CameraState::Off | CameraState::Opening)
        || matches!(status.models, ModelState::Idle | ModelState::Loading(_));
    if starting {
        return Headline::new("Starting", Tone::Quiet, STARTING);
    }
    if !status.centre_set {
        return Headline::new("Centring", Tone::Quiet, "Look straight ahead for a moment.");
    }
    let (word, tone) = match status.attention {
        Attention::Tracking => ("Tracking", Tone::Good),
        Attention::Hold => ("Hold", Tone::Quiet),
        Attention::Drink => ("Drink", Tone::Caution),
        Attention::Away => ("Away", Tone::Quiet),
    };
    Headline::new(word, tone, facts)
}

/// The status card's facts: the camera's rate, and whether the sim is
/// reading the link — and, with `eyes` wanted and a face in view, how wide
/// the eyes are to the camera and what that allows (`head::optics`).
fn facts(status: &HeadStatus, eyes: bool) -> String {
    let camera = if status.fps >= 1.0 { format!("Camera {:.0} fps", status.fps) } else { "Camera waiting".to_owned() };
    let sim = match status.polls_per_second.filter(|rate| *rate > 0.0) {
        Some(rate) => format!("iRacing connected \u{b7} {rate:.0} polls/s"),
        None => "iRacing not connected".to_owned(),
    };
    match status.eyes_seen().filter(|_| eyes) {
        Some((eye_px, light)) => format!("{camera} \u{b7} {sim} \u{b7} {}", optics::describe(eye_px, Some(light))),
        None => format!("{camera} \u{b7} {sim}"),
    }
}

/// How far the view moves for a turn of the head.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Movement {
    Subtle,
    Natural,
    Immersive,
}

impl Movement {
    const ALL: [Self; 3] = [Self::Subtle, Self::Natural, Self::Immersive];

    fn label(self) -> &'static str {
        match self {
            Self::Subtle => "Subtle",
            Self::Natural => "Natural",
            Self::Immersive => "Immersive",
        }
    }

    /// Yaw gain, pitch gain and expo, as the plan's Feel table sets them.
    /// Natural is the config's default.
    fn values(self) -> [f32; 3] {
        match self {
            Self::Subtle => [1.5, 1.2, 0.5],
            Self::Natural => [2.5, 1.8, 0.4],
            Self::Immersive => [3.5, 2.5, 0.3],
        }
    }

    /// The preset `config` is on, if any.
    fn of(config: &HeadConfig) -> Option<Self> {
        let saved = [config.axes.yaw.gain, config.axes.pitch.gain, config.expo];
        Self::ALL.into_iter().find(|preset| same_values(&preset.values(), &saved))
    }

    fn apply(self, config: &mut HeadConfig) {
        let [yaw, pitch, expo] = self.values();
        config.axes.yaw.gain = yaw;
        config.axes.pitch.gain = pitch;
        config.expo = expo;
    }

    /// How far the view turns, in degrees, for an [`EXAMPLE_TURN`] of the
    /// head with this preset on `config`'s own yaw deadzone, limit and cap.
    fn example(self, config: &HeadConfig) -> f32 {
        let [gain, _, expo] = self.values();
        let axis = AxisConfig { enabled: true, gain, ..config.axes.yaw };
        crate::head::mapping::map_axis(EXAMPLE_TURN, &axis, expo)
    }
}

/// How calm the view is when the head is still: the smoothing slider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Steadiness {
    Steady,
    Balanced,
    Quick,
}

impl Steadiness {
    const ALL: [Self; 3] = [Self::Steady, Self::Balanced, Self::Quick];

    fn label(self) -> &'static str {
        match self {
            Self::Steady => "Steady",
            Self::Balanced => "Balanced",
            Self::Quick => "Quick",
        }
    }

    fn detail(self) -> &'static str {
        match self {
            Self::Steady => "Calmest, a little lag",
            Self::Balanced => "Calm, barely any lag",
            Self::Quick => "Least lag, a little shake",
        }
    }

    /// The smoothing value, as the plan's Feel table sets it. Balanced is
    /// the config's default.
    fn smoothing(self) -> f32 {
        match self {
            Self::Steady => 75.0,
            Self::Balanced => 60.0,
            Self::Quick => 40.0,
        }
    }

    fn of(config: &HeadConfig) -> Option<Self> {
        Self::ALL.into_iter().find(|preset| same_values(&[preset.smoothing()], &[config.smoothing]))
    }
}

/// Whether every saved value is its preset's.
fn same_values(preset: &[f32], saved: &[f32]) -> bool {
    preset.len() == saved.len() && preset.iter().zip(saved).all(|(want, have)| (want - have).abs() <= PRESET_TOLERANCE)
}

/// The Head Tracking page.
///
/// Layout is the status chip's place and size. Content is the front page,
/// or the setup assistant while it runs, which has its own way out and no
/// Reset button under it.
pub(super) fn page(
    ui: &mut Ui,
    config: &mut HeadConfig,
    tab: PanelTab,
    state: &mut HeadUi,
    page: &HeadPage,
    now: Instant,
) -> Outcome {
    let mut outcome = Outcome::default();
    state.content_shown = tab == PanelTab::Content;
    if tab == PanelTab::Layout {
        section_label(ui, "STATUS CHIP");
        outcome.changed |= chip_switch(ui, config);
        outcome.changed |= scale(ui, &mut config.scale);
        outcome.changed |= position(ui, &mut config.position, &mut config.watch_position);
    }
    if tab == PanelTab::Content {
        if let Some(assistant) = &mut state.assistant {
            if !setup::draw(ui, assistant, config, page, now, &mut outcome) {
                state.assistant = None;
            }
            return outcome;
        }
        status_card(ui, config, page, &mut outcome);
        ui.add_space(12.0);
        buttons(ui, config, state, page, now, &mut outcome);
        if state.feel_open {
            ui.add_space(TILE_GAP);
            outcome.changed |= feel(ui, config);
        }
        ui.add_space(TILE_GAP);
        outcome.changed |= marker_card(ui, config);
        advanced(ui, config, page, &mut outcome);
    }
    if reset_page(ui) {
        // The switch, the camera, where the chip sits, the TrackIR link to
        // put back and the eyes' calibration — what the camera saw of this
        // driver's eyes — are not tuning; everything else returns to default.
        let gaze = crate::config::GazeConfig {
            fit: config.gaze.fit.take(),
            samples: std::mem::take(&mut config.gaze.samples),
            ..crate::config::GazeConfig::default()
        };
        *config = HeadConfig {
            enabled: config.enabled,
            camera_id: std::mem::take(&mut config.camera_id),
            gaze,
            position: config.position,
            watch_position: config.watch_position,
            previous_npclient_path: config.previous_npclient_path.take(),
            ..HeadConfig::default()
        };
        outcome.changed = true;
    }
    outcome
}

/// The chip's own switch, on the Layout tab and in Advanced.
fn chip_switch(ui: &mut Ui, config: &mut HeadConfig) -> bool {
    ui.checkbox(&mut config.show_status, "Show the status chip")
        .on_hover_text("HEAD and what the view is doing, or what is wrong. Only while head tracking is on.")
        .changed()
}

/// The status card: the state in large type, two facts, the switch, a fix
/// when there is one, and the landmark dots beside it all.
fn status_card(ui: &mut Ui, config: &mut HeadConfig, page: &HeadPage, outcome: &mut Outcome) {
    let headline = headline(config.enabled, config.gaze.wants_eyes(), page);
    egui::Frame::none().fill(WINDOW_BG).rounding(CARD_ROUNDING).inner_margin(16.0).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 16.0;
            let text_width = (ui.available_width() - STATUS_DOTS.x - 16.0).max(160.0);
            ui.vertical(|ui| {
                ui.set_width(text_width);
                ui.spacing_mut().item_spacing.y = 4.0;
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    // A slot as tall as the word's line, so both centre on
                    // the same middle; the square then drops to the middle
                    // of the capitals.
                    let slot = egui::vec2(12.0, STATUS_SIZE * DISPLAY_LINE_EM);
                    let (slot, _) = ui.allocate_exact_size(slot, egui::Sense::hover());
                    let middle = slot.center() + egui::vec2(0.0, STATUS_SIZE * DISPLAY_CAPS_DROP_EM);
                    let square = egui::Rect::from_center_size(middle, egui::vec2(12.0, 12.0));
                    ui.painter().rect_filled(square, 2.0, headline.tone.mark());
                    ui.label(display_type(headline.word.as_str(), STATUS_SIZE).color(headline.tone.colour()));
                });
                ui.add(egui::Label::new(RichText::new(headline.facts.as_str()).size(13.0).color(MUTED)).wrap());
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    outcome.changed |= on_off(ui, &mut config.enabled);
                    match headline.fix {
                        Some(Fix::CameraPrivacy) => {
                            outcome.camera_privacy |= ui.button("Open camera privacy settings").clicked();
                        }
                        Some(Fix::RepairLink) => {
                            outcome.repair_head_link |= ui
                                .button("Repair link")
                                .on_hover_text("Points iRacing's head-tracking setting back at this overlay.")
                                .clicked();
                        }
                        None => {}
                    }
                });
            });
            pictures::dots(ui, STATUS_DOTS, page.preview.as_deref(), config.enabled);
        });
    });
}

/// The master switch as two straight-edged segments, Off and On.
fn on_off(ui: &mut Ui, enabled: &mut bool) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        changed |= ui.selectable_value(enabled, false, "Off").changed();
        changed |= ui.selectable_value(enabled, true, "On").changed();
    })
    .response
    .on_hover_text(
        "Turn your head to look into corners, tracked by your webcam. iRacing reads it as TrackIR: no other \
         program is needed. For a screen: iRacing ignores TrackIR data in VR.",
    );
    changed
}

/// Recentre, Set up and Feel, as three large buttons in a row.
fn buttons(ui: &mut Ui, config: &HeadConfig, state: &mut HeadUi, page: &HeadPage, now: Instant, outcome: &mut Outcome) {
    if let Some(Recentre::Counting(since)) = state.recentre {
        let elapsed = now.saturating_duration_since(since);
        if elapsed >= COUNTDOWN + COUNTDOWN_STALE {
            state.recentre = None;
        } else if elapsed >= COUNTDOWN {
            outcome.recentre_head = true;
            state.recentre = Some(Recentre::Done(now));
        } else {
            ui.ctx().request_repaint_after(ANIMATION_REDRAW);
        }
    }
    let counting = matches!(state.recentre, Some(Recentre::Counting(_)));
    let (title, detail) = match state.recentre {
        Some(Recentre::Counting(since)) => {
            ("Look straight ahead".to_owned(), format!("Recentring in {}", seconds_left(since, now).unwrap_or(1)))
        }
        Some(Recentre::Done(at)) if now.saturating_duration_since(at) < RECENTRED_NOTE => {
            ("Centre set".to_owned(), "Straight ahead is where you looked".to_owned())
        }
        _ => ("Recentre".to_owned(), "Counts 3, then takes straight ahead".to_owned()),
    };
    let can_recentre = config.enabled && page.status.as_ref().is_some_and(|status| status.centre_set);
    let size = egui::vec2(((ui.available_width() - 2.0 * TILE_GAP) / 3.0).max(100.0), TILE_HEIGHT);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = TILE_GAP;
        let hint = if can_recentre {
            "Press, then look straight ahead: the centre is taken when the count ends. Bind a wheel button to \
             \u{201c}Recentre head tracking\u{201d} on the Controls page; iRacing's own recentre works too."
        } else {
            "Head tracking has to be on, with your face found, to recentre."
        };
        if tile(ui, size, &title, &detail, counting, can_recentre && !counting).on_hover_text(hint).clicked() {
            state.recentre = Some(Recentre::Counting(now));
        }
        let setup = tile(ui, size, "Set up", "Calibrate in a few short steps", false, true).on_hover_text(
            "A guided calibration: the camera, the centre, your looks, a drink and your eyes, one at a time.",
        );
        if setup.clicked() {
            state.assistant = Some(setup::Assistant::default());
            state.feel_open = false;
        }
        let feel = format!(
            "{} \u{b7} {}",
            Movement::of(config).map_or("Custom", Movement::label),
            Steadiness::of(config).map_or("Custom", Steadiness::label)
        );
        if tile(ui, size, "Feel", &feel, state.feel_open, true).clicked() {
            state.feel_open = !state.feel_open;
        }
    });
}

/// Feel's two rows of presets. Returns whether one was picked.
fn feel(ui: &mut Ui, config: &mut HeadConfig) -> bool {
    let mut changed = false;
    egui::Frame::none().fill(WINDOW_BG).rounding(CARD_ROUNDING).inner_margin(16.0).show(ui, |ui| {
        ui.set_width(ui.available_width());
        let movement = Movement::of(config);
        feel_row(ui, "MOVEMENT", movement.is_none(), |ui, size| {
            for preset in Movement::ALL {
                let detail = format!("{EXAMPLE_TURN:.0}\u{b0} turn \u{2192} {:.0}\u{b0} view", preset.example(config));
                if tile(ui, size, preset.label(), &detail, movement == Some(preset), true).clicked() {
                    preset.apply(config);
                    changed = true;
                }
            }
        });
        ui.add_space(TILE_GAP);
        let steadiness = Steadiness::of(config);
        feel_row(ui, "STEADINESS", steadiness.is_none(), |ui, size| {
            for preset in Steadiness::ALL {
                if tile(ui, size, preset.label(), preset.detail(), steadiness == Some(preset), true).clicked() {
                    config.smoothing = preset.smoothing();
                    changed = true;
                }
            }
        });
    });
    changed
}

/// Show where I'm looking: the gaze marker's switch, on its own card beside
/// Feel. Returns whether it changed.
fn marker_card(ui: &mut Ui, config: &mut HeadConfig) -> bool {
    let mut changed = false;
    egui::Frame::none().fill(WINDOW_BG).rounding(CARD_ROUNDING).inner_margin(egui::Margin::symmetric(16.0, 12.0)).show(
        ui,
        |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.set_width((ui.available_width() - 120.0).max(160.0));
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.label(RichText::new("Show where I\u{2019}m looking").size(15.0).color(TEXT));
                    let detail = if config.enabled {
                        "A marker on your screen where head tracking thinks your eyes rest, and a cross where your \
                         head points. It changes nothing the sim sees."
                    } else {
                        "A marker on your screen where your eyes rest. Turn head tracking on to use it."
                    };
                    ui.add(egui::Label::new(RichText::new(detail).size(12.0).color(MUTED)).wrap());
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    changed |= ui.selectable_value(&mut config.gaze.marker, true, "On").changed();
                    changed |= ui.selectable_value(&mut config.gaze.marker, false, "Off").changed();
                });
            });
        },
    );
    changed
}

/// The rough lean's switch, as the setup assistant and the Advanced
/// controls label it.
pub(super) const ROUGH_LABEL: &str = "Rough: left, middle, right only";

/// The eyes' lean: its strength, the middle of the screen that leans
/// nothing, and the rough lean's switch — on the setup assistant's Check
/// step and under Advanced. Returns whether any changed.
pub(super) fn lean_controls(ui: &mut Ui, config: &mut HeadConfig) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        ui.label(RichText::new("LEAN").size(11.0).strong().color(MUTED));
        ui.add_space(6.0);
        for lean in GazeLean::ALL {
            changed |= ui
                .selectable_value(&mut config.gaze.lean, lean, lean.label())
                .on_hover_text(match lean {
                    GazeLean::Off => "The eyes only decide looking away; the view never leans.",
                    GazeLean::Subtle => "Up to 5\u{b0} of view toward where you look at the screen\u{2019}s edges.",
                    GazeLean::Natural => "Up to 10\u{b0} of view toward where you look at the screen\u{2019}s edges.",
                })
                .changed();
        }
        ui.add_space(10.0);
        changed |= ui
            .toggle_value(&mut config.gaze.rough, "Rough")
            .on_hover_text(format!(
                "{ROUGH_LABEL}. For a camera that cannot place your eyes within 2.5\u{b0}: the view leans the whole \
                 of Subtle or Natural when your eyes rest in the left or right third of the screen, and not at all \
                 in the middle third. Needs a calibration whose miss across lands inside a third of the half-screen."
            ))
            .changed();
        ui.add_space(24.0);
        ui.label(RichText::new("STILL IN THE MIDDLE").size(11.0).strong().color(MUTED));
        ui.add_space(6.0);
        let mut percent = config.gaze.dead_zone * 100.0;
        let range = DEAD_ZONE_RANGE.start() * 100.0..=DEAD_ZONE_RANGE.end() * 100.0;
        let slider = Slider::new(&mut percent, range).step_by(1.0).fixed_decimals(0).suffix(" % of the screen");
        if ui
            .add_enabled(!config.gaze.rough, slider)
            .on_hover_text(
                "The middle of the screen where the eyes lean nothing. Wider is calmer; the calibration has to \
                 land inside it for the view to lean at all.",
            )
            .on_disabled_hover_text("The rough lean's middle is always the middle third of the screen.")
            .changed()
        {
            config.gaze.dead_zone = percent / 100.0;
            changed = true;
        }
    });
    changed
}

/// Advanced's EYES: the eyes on or off, the lean, and what calibration
/// found.
fn head_eyes(ui: &mut Ui, config: &mut HeadConfig, page: &HeadPage, outcome: &mut Outcome) {
    outcome.changed |= ui
        .checkbox(&mut config.gaze.enabled, "Use my eyes")
        .on_hover_text(
            "Eyes off the screen count as looking away, however still your head. Once calibrated (Set up, \
             Follow the dot), the view also leans toward where your eyes rest.",
        )
        .changed();
    outcome.changed |= lean_controls(ui, config);
    let calibrated = match &config.gaze.fit {
        Some(fit) if fit.miss_deg.is_finite() => {
            let rough = config.gaze.rough;
            let passes = if rough { fit.passes_rough() } else { fit.passes(config.gaze.dead_zone) };
            let verdict = if config.gaze.leans() {
                if rough { "the view leans roughly: left, middle, right only" } else { "the view leans" }
            } else if passes {
                "the view leans once the eyes are on"
            } else if rough {
                "too wide across for the rough lean, so the view does not lean"
            } else if fit.passes_rough() {
                "outside the 2.5\u{b0} the lean needs, but close enough for Rough: left, middle, right only"
            } else if fit.miss_deg > crate::head::gaze_fit::LEAN_MISS_DEG {
                "outside the 2.5\u{b0} the lean needs, so the view does not lean"
            } else {
                "wider than the dead zone, so the view does not lean"
            };
            format!("Calibrated: within about {:.1}\u{b0} of where you look \u{2014} {verdict}.", fit.miss_deg)
        }
        Some(_) => "Calibrated, but the fit could not be checked.".to_owned(),
        None => "Not calibrated: Set up, then Follow the dot. Until then the eyes only judge looking away, \
                 with a wide margin."
            .to_owned(),
    };
    ui.add(egui::Label::new(RichText::new(calibrated).small().color(MUTED)).wrap());
    if let Some(eyes) = page.status.as_ref().and_then(|status| status.gaze) {
        let reading = |eye: Option<crate::head::gaze::EyeReading>| {
            eye.filter(crate::head::gaze::EyeReading::seen)
                .map_or_else(|| "not seen".to_owned(), |eye| format!("{:.0} px wide", eye.width_px))
        };
        let [right, left] = eyes.eyes;
        let line = format!("Right eye {}, left eye {}.", reading(right), reading(left));
        ui.label(RichText::new(line).small().color(MUTED));
    }
    if let Some((eye_px, light)) = page.status.as_ref().and_then(HeadStatus::eyes_seen) {
        let mut words = optics::describe(eye_px, Some(light));
        if let Some(first) = words.get_mut(..1) {
            first.make_ascii_uppercase();
        }
        ui.add(egui::Label::new(RichText::new(format!("{words}.")).small().color(MUTED)).wrap());
    }
    ui.horizontal(|ui| {
        let saved = !config.gaze.samples.is_empty();
        if ui
            .add_enabled(saved, egui::Button::new("Fit again from the saved dots"))
            .on_hover_text("Refits the eyes from what the camera saw at each dot last time, without the looking.")
            .clicked()
        {
            outcome.calibrate = Some(Request::Refit);
        }
        outcome.changed |= ui.checkbox(&mut config.gaze.marker, "Show where I\u{2019}m looking").changed();
    });
}

/// One Feel row: its label (and "Custom" when no preset matches), then its
/// three choices, each `size`.
fn feel_row(ui: &mut Ui, label: &str, custom: bool, choices: impl FnOnce(&mut Ui, egui::Vec2)) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = TILE_GAP;
        ui.vertical(|ui| {
            ui.set_width(FEEL_LABEL_WIDTH);
            ui.label(RichText::new(label).size(11.0).strong().color(MUTED));
            if custom {
                tag(ui, "Custom");
            }
        });
        let width = ((ui.available_width() - 2.0 * TILE_GAP) / 3.0).max(80.0);
        choices(ui, egui::vec2(width, CHOICE_HEIGHT));
    });
}

/// A small straight-edged label block.
fn tag(ui: &mut Ui, text: &str) {
    let galley = ui.painter().layout_no_wrap(text.to_owned(), egui::FontId::proportional(11.0), MUTED);
    let (rect, _) = ui.allocate_exact_size(galley.size() + egui::vec2(10.0, 4.0), egui::Sense::hover());
    ui.painter().rect_filled(rect, 3.0, CONTROL_BG);
    ui.painter().galley(rect.min + egui::vec2(5.0, 2.0), galley, MUTED);
}

/// A large button: a title and a line under it, centred in a block.
/// `selected` is the settings window's selection fill with a light edge.
fn tile(ui: &mut Ui, size: egui::Vec2, title: &str, detail: &str, selected: bool, enabled: bool) -> egui::Response {
    let sense = if enabled { egui::Sense::click() } else { egui::Sense::hover() };
    let (rect, response) = ui.allocate_exact_size(size, sense);
    let hovered = enabled && response.hovered();
    let fill = if selected {
        SELECTED_FILL
    } else if hovered {
        HOVER_FILL
    } else {
        CONTROL_BG
    };
    let edge = if selected { Stroke::new(1.0, TEXT) } else { Stroke::new(1.0, EDGE) };
    let painter = ui.painter();
    painter.rect(rect, 8.0, fill, edge);
    let ink = if enabled || selected { TEXT } else { MUTED };
    let centre = rect.center();
    painter.text(
        centre - egui::vec2(0.0, 9.0),
        egui::Align2::CENTER_CENTER,
        title,
        egui::FontId::proportional(16.0),
        ink,
    );
    painter.text(
        centre + egui::vec2(0.0, 12.0),
        egui::Align2::CENTER_CENTER,
        detail,
        egui::FontId::proportional(12.0),
        MUTED,
    );
    if enabled { response.on_hover_cursor(egui::CursorIcon::PointingHand) } else { response }
}

/// Advanced: every control the page had before the front page, unchanged,
/// collapsed until asked for.
fn advanced(ui: &mut Ui, config: &mut HeadConfig, page: &HeadPage, outcome: &mut Outcome) {
    ui.add_space(16.0);
    egui::CollapsingHeader::new(RichText::new("Advanced").size(14.0).color(TEXT))
        .id_salt("head-advanced")
        .default_open(false)
        .icon(disclosure)
        .show(ui, |ui| {
            ui.add(
                egui::Label::new(
                    RichText::new("The numbers behind Feel and the setup assistant. Changes apply as you make them.")
                        .small()
                        .color(MUTED),
                )
                .wrap(),
            );
            head_state(ui, config, page);
            section_label(ui, "CAMERA");
            head_camera(ui, config, page, outcome);
            section_label(ui, "RESPONSE");
            outcome.changed |= head_response(ui, config);
            section_label(ui, "AXES");
            outcome.changed |= head_axes(ui, config);
            section_label(ui, "CALIBRATE");
            head_calibrate(ui, config, page, outcome);
            section_label(ui, "EYES");
            head_eyes(ui, config, page, outcome);
            section_label(ui, "LINK TO IRACING");
            head_link(ui, config, page, outcome);
            section_label(ui, "STATUS CHIP");
            outcome.changed |= chip_switch(ui, config);
        });
}

/// Advanced's disclosure mark: a plus that loses its upright as the section
/// opens — straight bars where egui's default is a turning triangle.
fn disclosure(ui: &mut Ui, openness: f32, response: &egui::Response) {
    let centre = response.rect.center();
    let colour = ui.style().interact(response).fg_stroke.color;
    let arm = 4.5;
    ui.painter().rect_filled(egui::Rect::from_center_size(centre, egui::vec2(arm * 2.0, 1.5)), 0.0, colour);
    let upright = arm * 2.0 * (1.0 - openness);
    if upright > 0.5 {
        ui.painter().rect_filled(egui::Rect::from_center_size(centre, egui::vec2(1.5, upright)), 0.0, colour);
    }
}

/// How far the head may turn before it counts as looking away, in degrees:
/// from a driver with very small head movements to a full look over the
/// shoulder. Calibration lands inside the same range, so the slider never
/// clamps a calibrated angle.
const LOOK_AWAY_RANGE: std::ops::RangeInclusive<f32> = calibrate::LOOK_AWAY_YAW_RANGE;
/// A calibration readout bar, in points: wide enough to read a degree,
/// short enough to sit beside its label and value in one row.
const GAUGE_SIZE: egui::Vec2 = egui::vec2(300.0, 14.0);
/// A face-confidence bar: it reads to a tenth, not a degree.
const CONFIDENCE_GAUGE_SIZE: egui::Vec2 = egui::vec2(150.0, 10.0);
/// A look bar reaches half as far again past its way out, so a look away
/// shows well past its marker rather than pinned at the bar's end.
const GAUGE_REACH: f32 = 1.5;
/// While the Calibrate section shows live bars or a countdown, the window
/// redraws at least this often: the readout's 15 fps.
const CALIBRATE_REDRAW: Duration = Duration::from_millis(66);
/// Bounds for the head-tracking axis table: rotations in degrees, then
/// translations in millimetres. Wide enough for any seat, narrow enough that
/// a slipped drag cannot make the view unusable.
const ROTATION_DEADZONE_MAX: f32 = 10.0;
const ROTATION_LIMIT_RANGE: std::ops::RangeInclusive<f32> = 1.0..=90.0;
const ROTATION_CAP_MAX: f32 = 180.0;
const TRANSLATION_DEADZONE_MAX: f32 = 50.0;
const TRANSLATION_LIMIT_RANGE: std::ops::RangeInclusive<f32> = 10.0..=500.0;
const TRANSLATION_CAP_MAX: f32 = 500.0;
const GAIN_MAX: f32 = 10.0;

/// One line on what the tracker is doing, and anything stopping it.
fn head_state(ui: &mut Ui, config: &HeadConfig, page: &HeadPage) {
    if !config.enabled {
        return;
    }
    let Some(status) = &page.status else {
        ui.small("Starting\u{2026}");
        return;
    };
    let line = if status.centre_set {
        let [yaw, pitch, ..] = status.centred;
        format!(
            "{} at {:.0} fps \u{2014} yaw {yaw:+.0}\u{b0}, pitch {pitch:+.0}\u{b0}",
            status.attention.word(),
            status.fps
        )
    } else {
        "Centring: look straight ahead for a moment".to_owned()
    };
    ui.label(RichText::new(line).color(SIGNAL));
    match &status.models {
        ModelState::Loading(quality) => {
            ui.small(format!("Loading the {} model\u{2026}", quality.label()));
        }
        ModelState::Failed(message) => {
            ui.colored_label(CAUTION, message.as_str());
        }
        ModelState::Idle | ModelState::Ready(_) => {}
    }
    if let Some(error) = &status.error {
        ui.colored_label(CAUTION, error.as_str());
    }
}

/// The camera picker and what the camera is doing.
fn head_camera(ui: &mut Ui, config: &mut HeadConfig, page: &HeadPage, outcome: &mut Outcome) {
    let cameras = match &page.status {
        Some(status) => status.cameras.as_slice(),
        None => &[],
    };
    let selected = if config.camera_id.is_empty() {
        "First available".to_owned()
    } else {
        cameras
            .iter()
            .find(|camera| camera.id == config.camera_id)
            .map_or_else(|| "The chosen camera (not connected)".to_owned(), |camera| camera.name.clone())
    };
    ui.horizontal(|ui| {
        ui.label("Camera");
        egui::ComboBox::from_id_salt("head-camera").selected_text(selected).width(280.0).show_ui(ui, |ui| {
            outcome.changed |= ui.selectable_value(&mut config.camera_id, String::new(), "First available").changed();
            for camera in cameras {
                outcome.changed |=
                    ui.selectable_value(&mut config.camera_id, camera.id.clone(), camera.name.as_str()).changed();
            }
        });
    });
    let Some(status) = &page.status else {
        return;
    };
    match &status.camera {
        CameraState::Off => {}
        CameraState::Opening => {
            ui.small("Opening the camera\u{2026}");
        }
        CameraState::Open { name, format, note } => {
            ui.small(format!("{name}: {format}"));
            if let Some(note) = note {
                ui.colored_label(CAUTION, note.as_str());
            }
        }
        CameraState::NoCamera => {
            ui.colored_label(CAUTION, "No camera found. Plug one in \u{2014} the overlay keeps looking.");
        }
        CameraState::Denied => {
            ui.colored_label(CAUTION, "Windows is blocking camera access for desktop apps");
            if ui.button("Open camera privacy settings").clicked() {
                outcome.camera_privacy = true;
            }
        }
        CameraState::Failed(message) => {
            ui.colored_label(CAUTION, message.as_str());
        }
    }
}

/// Quality, smoothing, expo, the look-away angle and the two switches.
fn head_response(ui: &mut Ui, config: &mut HeadConfig) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.label("Quality");
        for quality in HeadQuality::ALL {
            changed |= ui.selectable_value(&mut config.quality, quality, quality.label()).changed();
        }
    })
    .response
    .on_hover_text("Accurate is the best landmark model; Fast is lighter on the CPU.");
    if config.gaze.wants_eyes() && config.quality == HeadQuality::Fast {
        // `head`'s module docs: the eye crops are placed by the landmarks,
        // and Fast's jitter moves the eyes inside them.
        ui.label(
            RichText::new("While the eyes are read, head tracking runs Accurate: the eyes need its steadier corners.")
                .small()
                .color(MUTED),
        );
    }
    changed |= ui
        .add(Slider::new(&mut config.smoothing, 0.0..=100.0).step_by(1.0).text("Smoothing"))
        .on_hover_text("How still the view is when your head is: more smoothing, a calmer view and a little more lag.")
        .changed();
    changed |= ui
        .add(Slider::new(&mut config.expo, 0.0..=1.0).step_by(0.05).text("Expo"))
        .on_hover_text("Softens small movements near centre while still reaching the full turn.")
        .changed();
    let look_away = ui
        .add(
            Slider::new(&mut config.look_away_yaw, LOOK_AWAY_RANGE)
                .step_by(1.0)
                .suffix("\u{b0}")
                .text("Look-away angle"),
        )
        .on_hover_text("Turning further than this counts as looking away: the view eases to centre and holds.")
        .changed();
    if look_away {
        // A hand-set angle replaces a calibrated pair: the way back is
        // derived from the new angle again, so it cannot end up outside it.
        config.attention.return_yaw = None;
    }
    changed |= look_away;
    changed |= ui
        .checkbox(&mut config.drink_detection, "Drink detection")
        .on_hover_text("A hand or a bottle over your mouth freezes the view instead of moving it.")
        .changed();
    changed |= ui
        .checkbox(&mut config.auto_centre_drift, "Auto-centre drift")
        .on_hover_text("Settling into the seat differently is absorbed, slowly, after thirty still seconds.")
        .changed();
    changed
}

/// The six axes: on, deadzone, gain, input limit and output cap.
fn head_axes(ui: &mut Ui, config: &mut HeadConfig) -> bool {
    let mut changed = false;
    ui.small("Rotations in degrees, translations in millimetres. Gain multiplies past the deadzone; the cap is what the view never exceeds.");
    egui::Grid::new("head-axes").num_columns(6).spacing([10.0, 6.0]).striped(true).show(ui, |ui| {
        for heading in ["Axis", "On", "Deadzone", "Gain", "Limit", "Cap"] {
            ui.label(RichText::new(heading).small().color(MUTED));
        }
        ui.end_row();
        let names = ["Yaw", "Pitch", "Roll", "Lean (x)", "Rise (y)", "Forward (z)"];
        for (index, (name, axis)) in names.into_iter().zip(config.axes.as_array_mut()).enumerate() {
            let rotation = crate::head::mapping::is_rotation(index);
            let (unit, deadzone_max, limits, cap_max) = if rotation {
                ("\u{b0}", ROTATION_DEADZONE_MAX, ROTATION_LIMIT_RANGE, ROTATION_CAP_MAX)
            } else {
                (" mm", TRANSLATION_DEADZONE_MAX, TRANSLATION_LIMIT_RANGE, TRANSLATION_CAP_MAX)
            };
            ui.label(name);
            changed |= ui.checkbox(&mut axis.enabled, "").changed();
            changed |= ui
                .add(egui::DragValue::new(&mut axis.deadzone).range(0.0..=deadzone_max).speed(0.1).suffix(unit))
                .changed();
            changed |= ui.add(egui::DragValue::new(&mut axis.gain).range(0.0..=GAIN_MAX).speed(0.05)).changed();
            changed |= ui.add(egui::DragValue::new(&mut axis.limit).range(limits).speed(1.0).suffix(unit)).changed();
            changed |=
                ui.add(egui::DragValue::new(&mut axis.cap).range(0.0..=cap_max).speed(1.0).suffix(unit)).changed();
            ui.end_row();
        }
    });
    changed
}

/// The Calibrate section: the head against each threshold, live, and
/// captures that set the thresholds from what the driver shows it.
///
/// Optional — the defaults need no tuning — and only meaningful with a face
/// tracked, so the bars and captures appear only then. The page never
/// changes a threshold itself: it asks through [`Outcome::calibrate`], and
/// the app's `HeadControl` runs the capture and writes what it finds.
fn head_calibrate(ui: &mut Ui, config: &HeadConfig, page: &HeadPage, outcome: &mut Outcome) {
    ui.add(
        egui::Label::new(
            RichText::new(
                "Show the overlay the difference between looking into a corner and looking away. Optional: \
                 the defaults suit most seats.",
            )
            .small(),
        )
        .wrap(),
    );
    let limits = crate::head::rules(config).thresholds();
    ui.add(egui::Label::new(RichText::new(calibrate::summary(&limits)).small().color(MUTED)).wrap());
    let calibration = &page.calibration;
    match page.status.as_ref().filter(|status| config.enabled && status.centre_set) {
        Some(status) => {
            calibrate_readouts(ui, status, &limits, calibration);
            calibrate_captures(ui, config, calibration, outcome);
            ui.ctx().request_repaint_after(CALIBRATE_REDRAW);
        }
        None if config.enabled => {
            ui.small("Calibration needs your face tracked: sit as you race and look at the screen.");
        }
        None => {
            ui.small("Switch head tracking on to calibrate.");
        }
    }
    if let Some(message) = &calibration.message {
        let colour = if message.caution { CAUTION } else { TEXT };
        ui.add(egui::Label::new(RichText::new(message.text.as_str()).color(colour)).wrap());
    }
    if ui
        .button("Reset to defaults")
        .on_hover_text("Every look-away and drink threshold back to the plan's, and both captured looks forgotten.")
        .clicked()
    {
        outcome.calibrate = Some(Request::Reset);
    }
}

/// The live bars: turning, looking down and leaning against their
/// thresholds, then the two face confidences drink detection compares.
fn calibrate_readouts(ui: &mut Ui, status: &HeadStatus, limits: &Thresholds, calibration: &calibrate::View) {
    let live = |value: f32| status.tracked.then_some(value);
    let reading = |text: String| if status.tracked { text } else { "no face".to_owned() };
    let [yaw, pitch, _, x, _, _] = status.centred;
    let racing = calibration.racing;
    egui::Grid::new("head-calibrate").num_columns(3).spacing([10.0, 6.0]).show(ui, |ui| {
        ui.label("Turn");
        look_gauge(ui, limits.yaw, true, racing.map(|look| look.turn), live(yaw));
        ui.label(reading(sided(yaw, "\u{b0}")));
        ui.end_row();
        ui.label("Down");
        look_gauge(ui, limits.down, false, racing.map(|look| look.down), live(-pitch));
        let vertical = if pitch > 0.0 { "up" } else { "down" };
        ui.label(reading(format!("{:.0}\u{b0} {vertical}", pitch.abs())));
        ui.end_row();
        ui.label("Lean");
        look_gauge(ui, limits.lean, true, racing.map(|look| look.lean), live(x));
        ui.label(reading(sided(x, " mm")));
        ui.end_row();
        ui.label("Mouth");
        confidence_gauge(ui, live(status.lower_conf), limits.lower_covered_below, true);
        ui.label(reading(format!("{:.2}", status.lower_conf)));
        ui.end_row();
        ui.label("Eyes");
        confidence_gauge(ui, live(status.upper_conf), UPPER_VISIBLE_ABOVE, false);
        ui.label(reading(format!("{:.2}", status.upper_conf)));
        ui.end_row();
    });
    ui.small(
        "Green is racing and amber is looking away; in between, the state holds, so a head resting there never \
         flickers. White is your head now, a green tick your captured racing look. A mouth under its amber mark \
         with the eyes over theirs is a drink.",
    );
}

/// The capture buttons, the capture under way, and the looks captured.
fn calibrate_captures(ui: &mut Ui, config: &HeadConfig, calibration: &calibrate::View, outcome: &mut Outcome) {
    let idle = calibration.running.is_none();
    ui.horizontal_wrapped(|ui| {
        if ui
            .add_enabled(idle, egui::Button::new("This is as far as I look while racing"))
            .on_hover_text("Press, then turn your head as far as you do for an apex or a mirror and hold it.")
            .clicked()
        {
            outcome.calibrate = Some(Request::Start(Capture::Racing));
        }
        if ui
            .add_enabled(idle, egui::Button::new("This is me looking away"))
            .on_hover_text(
                "Press, then look where you look when you are not driving \u{2014} someone beside you, a phone, \
                 the wheel's buttons \u{2014} and hold it.",
            )
            .clicked()
        {
            outcome.calibrate = Some(Request::Start(Capture::Away));
        }
    });
    ui.small(
        "Each look waits two seconds for you to get there, then records one: hold it for three. Show both looks in \
         the same direction; only what the look away moved changes.",
    );
    for (label, look) in [("Racing look", calibration.racing), ("Look away", calibration.away)] {
        if let Some(look) = look {
            ui.small(format!("{label}: {look}"));
        }
    }
    let busy = if config.drink_detection { "A capture is under way." } else { "Drink detection is off." };
    if ui
        .add_enabled(idle && config.drink_detection, egui::Button::new("Take a sip"))
        .on_hover_text("Press, then drink as you would mid-race. Drink detection is set from how your mouth reads.")
        .on_disabled_hover_text(busy)
        .clicked()
    {
        outcome.calibrate = Some(Request::Start(Capture::Sip));
    }
    if let Some((capture, stage)) = calibration.running {
        ui.horizontal_wrapped(|ui| {
            let text = match stage {
                Stage::Settling { seconds } => format!("{}: get into it and hold\u{2026} {seconds}", capture.label()),
                Stage::Holding => format!("{}: hold it\u{2026} recording", capture.label()),
                Stage::Watching { seconds } => format!("Take a sip now\u{2026} {seconds}"),
            };
            ui.label(RichText::new(text).color(SIGNAL));
            if ui.button("Cancel").clicked() {
                outcome.calibrate = Some(Request::Cancel);
            }
        });
    }
}

/// A signed reading as an amount and a side; the pose's positive is left.
fn sided(value: f32, unit: &str) -> String {
    if value.abs() < 0.5 {
        return format!("0{unit}");
    }
    let side = if value > 0.0 { "left" } else { "right" };
    format!("{:.0}{unit} {side}", value.abs())
}

/// One kind of look on a straight-edged bar.
///
/// Inside the way back is the racing zone (green), past the way out the
/// away zone (amber), and between them the band where the state holds, with
/// a marker at each threshold. A two-sided bar is centred with positive
/// values (left, as the pose has them) on the left; a one-sided bar runs
/// from zero to the right. `racing` marks the captured racing look and
/// `value` the head now; anything past the bar's end sits at its end.
fn look_gauge(ui: &mut Ui, band: Band, two_sided: bool, racing: Option<f32>, value: Option<f32>) {
    let (rect, _) = ui.allocate_exact_size(GAUGE_SIZE, egui::Sense::hover());
    let painter = ui.painter_at(rect);
    let end_of_bar = band.away * GAUGE_REACH;
    let x_at = |amount: f32| {
        let share = (amount / end_of_bar).clamp(-1.0, 1.0);
        if two_sided {
            rect.center().x - share * rect.width() / 2.0
        } else {
            rect.left() + share.max(0.0) * rect.width()
        }
    };
    let zone = |from: f32, to: f32, colour: Color32| {
        let (start, end) = (x_at(from), x_at(to));
        painter.rect_filled(egui::Rect::from_x_y_ranges(start.min(end)..=start.max(end), rect.y_range()), 0.0, colour);
    };
    let mark = |at: f32, width: f32, colour: Color32| {
        let centre = egui::pos2(x_at(at), rect.center().y);
        painter.rect_filled(egui::Rect::from_center_size(centre, egui::vec2(width, rect.height())), 0.0, colour);
    };
    painter.rect_filled(rect, 0.0, CONTROL_BG);
    let sides: &[f32] = if two_sided { &[1.0, -1.0] } else { &[1.0] };
    for side in sides {
        zone(0.0, side * band.within, SIGNAL.gamma_multiply(0.35));
        zone(side * band.within, side * band.away, MUTED.gamma_multiply(0.2));
        zone(side * band.away, side * end_of_bar, CAUTION.gamma_multiply(0.25));
        mark(side * band.within, 1.0, TEXT.gamma_multiply(0.6));
        mark(side * band.away, 2.0, CAUTION);
        if let Some(racing) = racing {
            mark(side * racing, 2.0, SIGNAL);
        }
    }
    if let Some(value) = value {
        mark(value, 4.0, TEXT);
    }
}

/// A face confidence, 0 to 1, as a straight-edged bar with its threshold
/// marked. With `covered_below` the bar is the mouth, amber under its mark;
/// otherwise it is the eyes, green over theirs.
fn confidence_gauge(ui: &mut Ui, value: Option<f32>, threshold: f32, covered_below: bool) {
    let (rect, _) = ui.allocate_exact_size(CONFIDENCE_GAUGE_SIZE, egui::Sense::hover());
    let painter = ui.painter_at(rect);
    let x_at = |share: f32| rect.left() + share.clamp(0.0, 1.0) * rect.width();
    painter.rect_filled(rect, 0.0, CONTROL_BG);
    if let Some(value) = value {
        let colour = match (covered_below, value < threshold) {
            (true, true) => CAUTION,
            (false, true) => MUTED,
            (_, false) => SIGNAL,
        };
        painter.rect_filled(egui::Rect::from_x_y_ranges(rect.left()..=x_at(value), rect.y_range()), 0.0, colour);
    }
    let marker =
        egui::Rect::from_center_size(egui::pos2(x_at(threshold), rect.center().y), egui::vec2(2.0, rect.height()));
    painter.rect_filled(marker, 0.0, if covered_below { CAUTION } else { TEXT.gamma_multiply(0.6) });
}

/// The registry link, the DLL, and whether the sim is reading it.
fn head_link(ui: &mut Ui, config: &HeadConfig, page: &HeadPage, outcome: &mut Outcome) {
    let link = &page.link;
    ui.small(format!("Registry: {}", link.registry.as_deref().unwrap_or("not set")));
    ui.small(if link.dll_present {
        "NPClient64.dll is beside race-overlay.exe."
    } else {
        "NPClient64.dll is missing beside race-overlay.exe."
    });
    for message in [&link.error, &link.notice].into_iter().flatten() {
        ui.colored_label(CAUTION, message.as_str());
    }
    if let Some(previous) = &config.previous_npclient_path {
        ui.small(format!("Switching head tracking off puts back {previous}"));
    }
    let rate = page.status.as_ref().and_then(|status| status.polls_per_second).filter(|rate| *rate > 0.0);
    let polling = match rate {
        Some(rate) => format!("iRacing is polling: {rate:.0}/s"),
        None if page.restart_sim => "Restart iRacing to pick up head tracking".to_owned(),
        None if page.sim_running => "iRacing is not polling".to_owned(),
        None => "iRacing is not running".to_owned(),
    };
    ui.label(polling);
    if let Some(game) = page.status.as_ref().map(|status| status.dll.game_id).filter(|game| *game != 0) {
        ui.small(format!("Game id {game} (iRacing's is 14101)"));
    }
    if config.enabled
        && ui
            .button("Repair link")
            .on_hover_text("Points the TrackIR registry value back at this overlay, if something else changed it.")
            .clicked()
    {
        outcome.repair_head_link = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::head::link::LinkReport;

    fn linked() -> LinkReport {
        LinkReport { ours: true, dll_present: true, ..LinkReport::default() }
    }

    fn tracking() -> HeadStatus {
        HeadStatus {
            attention: Attention::Tracking,
            camera: CameraState::Open { name: "Cam".to_owned(), format: "640x480".to_owned(), note: None },
            models: ModelState::Ready(HeadQuality::Accurate),
            link: LinkHealth::Writing,
            fps: 30.4,
            centre_set: true,
            tracked: true,
            polls_per_second: Some(282.0),
            ..HeadStatus::default()
        }
    }

    fn page_of(status: HeadStatus) -> HeadPage {
        HeadPage { status: Some(status), link: linked(), ..HeadPage::default() }
    }

    #[test]
    fn a_working_tracker_says_tracking_and_both_facts() {
        let said = headline(true, false, &page_of(tracking()));
        assert_eq!((said.word.as_str(), said.tone, said.fix), ("Tracking", Tone::Good, None));
        assert_eq!(said.facts, "Camera 30 fps \u{b7} iRacing connected \u{b7} 282 polls/s");
        let quiet = headline(true, false, &page_of(HeadStatus { polls_per_second: Some(0.0), ..tracking() }));
        assert!(quiet.facts.ends_with("iRacing not connected"), "{}", quiet.facts);
        let drinking = headline(true, false, &page_of(HeadStatus { attention: Attention::Drink, ..tracking() }));
        assert_eq!((drinking.word.as_str(), drinking.tone), ("Drink", Tone::Caution));
    }

    #[test]
    fn with_the_eyes_wanted_the_facts_say_what_the_camera_makes_of_them() {
        let view = crate::head::optics::EyeView { eye_px: 19.0, frame_width: 640, iris_px: None, light: 168.0 };
        // Head tracking alone runs at 640 wide; the eyes would get 1920.
        let seeing = HeadStatus { eye_view: Some(view), eye_format_width: Some(1920), ..tracking() };
        let said = headline(true, true, &page_of(seeing.clone()));
        assert_eq!(said.word, "Tracking", "the eyes never change the state");
        assert!(
            said.facts.ends_with(
                "282 polls/s \u{b7} eyes 57 px wide \u{2014} rough eye tracking only: move the camera closer (about 50 \
                 cm) or use a narrower lens; too much light on your face"
            ),
            "{}",
            said.facts
        );
        let head_only = headline(true, false, &page_of(seeing));
        assert!(!head_only.facts.contains("eyes"), "head tracking alone is not told about eyes: {}", head_only.facts);
    }

    #[test]
    fn the_most_urgent_problem_is_the_headline_with_its_fix() {
        assert_eq!(headline(false, false, &page_of(tracking())).word, "Off");
        assert_eq!(headline(true, false, &HeadPage::default()).word, "Starting");
        let blocked = headline(true, false, &page_of(HeadStatus { camera: CameraState::Denied, ..tracking() }));
        assert_eq!((blocked.word.as_str(), blocked.fix), ("Camera blocked", Some(Fix::CameraPrivacy)));
        let missing = headline(true, false, &page_of(HeadStatus { camera: CameraState::NoCamera, ..tracking() }));
        assert_eq!((missing.word.as_str(), missing.tone), ("No camera", Tone::Problem));
        let unlinked = HeadPage { link: LinkReport::default(), ..page_of(tracking()) };
        let said = headline(true, false, &unlinked);
        assert_eq!((said.word.as_str(), said.fix), ("No link to iRacing", Some(Fix::RepairLink)));
        assert!(said.facts.contains("NPClient64.dll is missing"), "{}", said.facts);
        let restart = HeadPage { restart_sim: true, ..page_of(tracking()) };
        assert_eq!(headline(true, false, &restart).word, "Restart iRacing to connect");
        let centring = headline(true, false, &page_of(HeadStatus { centre_set: false, ..tracking() }));
        assert_eq!(centring.word, "Centring");
    }

    #[test]
    fn the_defaults_are_natural_and_balanced() {
        let config = HeadConfig::default();
        assert_eq!(Movement::of(&config), Some(Movement::Natural));
        assert_eq!(Steadiness::of(&config), Some(Steadiness::Balanced));
    }

    #[test]
    fn a_preset_writes_exactly_its_values_and_a_hand_edit_is_custom() {
        let mut config = HeadConfig::default();
        Movement::Immersive.apply(&mut config);
        assert_eq!(Movement::of(&config), Some(Movement::Immersive));
        assert!((config.axes.yaw.gain - 3.5).abs() < f32::EPSILON);
        assert!((config.axes.pitch.gain - 2.5).abs() < f32::EPSILON);
        assert!((config.expo - 0.3).abs() < f32::EPSILON);
        config.axes.pitch.gain = 2.6;
        assert_eq!(Movement::of(&config), None, "custom");
        config.smoothing = 75.0;
        assert_eq!(Steadiness::of(&config), Some(Steadiness::Steady));
        config.smoothing = 61.0;
        assert_eq!(Steadiness::of(&config), None);
    }

    #[test]
    fn movement_presets_describe_a_turn_in_rising_order() {
        let config = HeadConfig::default();
        let [subtle, natural, immersive] = Movement::ALL.map(|preset| preset.example(&config));
        assert!(subtle < natural && natural < immersive, "{subtle} {natural} {immersive}");
        assert!((natural - 51.0).abs() < 1.0, "a 25\u{b0} turn on Natural: {natural}");
    }

    #[test]
    fn a_count_reads_three_two_one_then_ends() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        assert_eq!(seconds_left(start, at(0)), Some(3));
        assert_eq!(seconds_left(start, at(1500)), Some(2));
        assert_eq!(seconds_left(start, at(2999)), Some(1));
        assert_eq!(seconds_left(start, at(3000)), None);
    }

    #[test]
    fn demo_names_open_feel_or_a_step() {
        let now = Instant::now();
        assert!(HeadUi::demo("feel", now).is_some_and(|state| state.feel_open && state.assistant.is_none()));
        assert!(HeadUi::demo("setup-4", now).is_some_and(|state| state.assistant.is_some()));
        assert!(HeadUi::demo("setup-0", now).is_none());
        assert!(HeadUi::demo("columns", now).is_none());
    }
}
