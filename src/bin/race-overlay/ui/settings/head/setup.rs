// Rust guideline compliant 2026-02-16

//! The setup assistant: calibration one screen at a time, with a picture of
//! where to look on each.
//!
//! Eight steps — camera, centre, racing looks, looking away, a drink, the
//! eyes' dots, a check of them, done — each with a step counter, a title in
//! large type, one sentence, a picture and one primary button, with Back
//! and Cancel small beside it. Every step confirms itself before its button
//! enables: the camera has to have seen the driver for a second, the centre
//! to have been taken with the face in view, each look to have been
//! captured. The driver is never asked to guess whether it worked.
//!
//! The eyes come last and can be skipped. **Follow the dot** puts ten dots
//! on the real screen, one after another, drawn by the overlay where the
//! eyes have to go — the picture in this window is only the map of them,
//! the dots at 0.6 of the way to the screen's edges as on the screen — and
//! records what the camera sees at each (`head::gaze_fit`); the gaze marker
//! runs throughout, so the fit is seen tightening. **Check** says in degrees
//! and words how close the fit lands, colours each dot by how well it was
//! predicted with it left out, redoes any dot clicked, and offers the lean's
//! strength and dead zone. The eyes are switched on with the lean that
//! follows them only if the fit lands within the plan's 2.5° and inside the
//! dead zone; a fit that misses that but lands within a third of the
//! half-screen across is offered the rough lean instead — "rough: left,
//! middle, right only" (`head::mapping::Zones`); otherwise the step says
//! what to change, with how wide the eyes are to the camera. The camera
//! step says that too, as soon as the face is seen: the eyes' width in
//! pixels at the eyes' camera format, what it allows and whether the face
//! is washed out (`head::optics`) — the one thing only moving the camera
//! can change. The check step also carries the eye recording's switch, **on by
//! default while the eyes' reading is tuned** (the shipping default is off,
//! `head::control::RECORD_EYES_BY_DEFAULT`) and labelled plainly while on —
//! "Saving your eye crops for tuning — delete %APPDATA%\race\eye-recordings
//! when done": the dots' frames go to the eye evaluator
//! (`head::eye_record`).
//!
//! The assistant owns no maths. Its looks are the calibrator's captures
//! (`head::calibrate`): the racing look is three of them — left, right and
//! down at the wheel — and the look away two, beside the screen and below
//! it, combined with [`Request::Widen`]; the sip is the calibrator's sip. So
//! every number it writes goes through the same maths into the same fields
//! as the Advanced controls, and the two cannot disagree. A result is saved
//! as its capture ends (the app persists whatever `HeadControl::update`
//! changes), so a cancelled assistant keeps every step already confirmed.
//! It never moves the view: captures only read the tracker, and only Set
//! centre recentres.
//!
//! Enter is the primary button and Escape is Cancel. The overlay never holds
//! keyboard focus, so the app replays those two keys while the assistant is
//! up and the pointer is over the overlay (`input::typed::StepKeys`). Both
//! are consumed while the assistant is drawn, so Escape leaves the assistant
//! rather than closing the settings window.

use std::time::{Duration, Instant};

use egui::{Color32, RichText, Ui};

use super::super::{CONTROL_BG, HeadPage, MUTED, Outcome, TEXT, WINDOW_BG};
use super::pictures::{self, Mark, Sip, Spot, Target};
use super::{
    ANIMATION_REDRAW, COUNTDOWN, COUNTDOWN_STALE, ROUGH_LABEL, Tone, display_type, lean_controls, seconds_left,
};
use crate::config::HeadConfig;
use crate::head::calibrate::{self, Capture, Ending, Request, Stage};
use crate::head::capture::CameraState;
use crate::head::gaze_fit::{self, Check, DOTS, DotEnding, DotStage, DotsView, HeadHold, LEAN_MISS_DEG, LeanKind};
use crate::head::optics;
use crate::head::state::Attention;
use crate::head::{HeadStatus, ModelState, Preview};
use crate::ui::{CAUTION, SIGNAL};

/// The face must have been tracked this long, unbroken, before the camera
/// step's Continue enables: thirty frames, past any single lucky detection.
const TRACKED_FOR: Duration = Duration::from_secs(1);

/// A capture asked for but neither running nor ended after this is given
/// up on. The app ignores requests in demo and screenshot runs, and the
/// page must not wait forever on one that was dropped.
const ASK_TIMEOUT: Duration = Duration::from_secs(1);

/// A face narrower than this share of the camera's frame gets "Move
/// closer": above the 0.08 the tracker treats as out of the seat, below the
/// ~0.17 of a driver 90 cm from the camera.
const CLOSER_BELOW: f32 = 0.12;

/// Landmarks averaging under this confidence get "More light on your face".
/// It is the confidence the tracker needs before it takes its automatic
/// centre, so a face found below it is seen but not yet usable.
const DIM_BELOW: f32 = 0.7;

/// The picture's height, in points; its width is the page's. With the
/// header, title, sentence, live line and buttons it fits the settings
/// window's content area on a 1080p screen without scrolling.
const PICTURE_HEIGHT: f32 = 190.0;

/// The done step's picture is shorter, by what its four summary lines take
/// over the one live line, so Finish stays in view without scrolling.
const DONE_PICTURE_HEIGHT: f32 = 118.0;

/// The check step's picture is shorter by its row of lean controls and the
/// recording switch.
const CHECK_PICTURE_HEIGHT: f32 = 118.0;

/// The recording switch's label while it is on: what is happening and how
/// to undo it, in one line.
const RECORDING_LABEL: &str =
    "Saving your eye crops for tuning \u{2014} delete %APPDATA%\\race\\eye-recordings when done";

/// A summary line on the done step: one line of 14-point type.
const SUMMARY_LINE_HEIGHT: f32 = 22.0;

/// The live line under the picture: tall enough for a countdown numeral, so
/// the buttons do not jump when one appears.
const LINE_HEIGHT: f32 = 46.0;

/// A step's title, in points: the largest type in the assistant.
const TITLE_SIZE: f32 = 30.0;

/// A countdown numeral, in points: readable from the corner of the eye
/// while looking at the horizon.
const COUNT_SIZE: f32 = 40.0;

/// The primary button: large enough to find without looking twice.
const PRIMARY_SIZE: egui::Vec2 = egui::vec2(150.0, 38.0);

/// `SIGNAL` a step lighter, for the primary button under the pointer.
const PRIMARY_HOVER: Color32 = Color32::from_rgb(0x5C, 0xE0, 0xB0);

/// The step counter's segments, in points.
const PROGRESS_SEGMENT: egui::Vec2 = egui::vec2(22.0, 4.0);
const PROGRESS_GAP: f32 = 4.0;

/// Eyes narrower than this in the camera's picture, in pixels, mean the
/// camera is not in its full-resolution eye format: an eye is about 25
/// pixels corner to corner at 640×480 and 75 at 1080p. The assistant does
/// not switch the camera's format itself (`head::capture`); the settings do,
/// so the line says which switch to use.
const SMALL_EYE_PX: f32 = 40.0;

/// What the live line says when a capture cannot start because the face is
/// not in view.
const NO_FACE: &str = "We cannot see your face. Sit as you drive and look at the screen.";

/// The eight steps, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Step {
    #[default]
    Camera,
    Centre,
    Racing,
    Away,
    Drink,
    /// Follow the dot: the eyes' calibration.
    Eyes,
    /// How well the eyes' fit lands, with the lean's controls.
    Check,
    Done,
}

impl Step {
    const ALL: [Self; 8] =
        [Self::Camera, Self::Centre, Self::Racing, Self::Away, Self::Drink, Self::Eyes, Self::Check, Self::Done];

    /// Its place, from 1.
    fn number(self) -> usize {
        Self::ALL.iter().position(|step| *step == self).map_or(1, |index| index + 1)
    }

    fn title(self) -> &'static str {
        match self {
            Self::Camera => "Camera",
            Self::Centre => "Centre",
            Self::Racing => "Racing looks",
            Self::Away => "Looking away",
            Self::Drink => "Drink",
            Self::Eyes => "Follow the dot",
            Self::Check => "Check",
            Self::Done => "Done",
        }
    }

    fn next(self) -> Self {
        Self::ALL.get(self.number()).copied().unwrap_or(Self::Done)
    }

    fn previous(self) -> Self {
        self.number().checked_sub(2).and_then(|index| Self::ALL.get(index)).copied().unwrap_or(Self::Camera)
    }

    /// The looks this step captures, in order.
    fn looks(self) -> &'static [Look] {
        match self {
            Self::Racing => &RACING_LOOKS,
            Self::Away => &AWAY_LOOKS,
            Self::Camera | Self::Centre | Self::Drink | Self::Eyes | Self::Check | Self::Done => &[],
        }
    }

    /// How many captures complete the step: its looks, the one sip, or the
    /// ten dots.
    fn captures(self) -> usize {
        match self {
            Self::Drink => 1,
            Self::Eyes => DOTS.len(),
            _ => self.looks().len(),
        }
    }
}

/// One look the assistant asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Look {
    /// Into a left-hand corner, as far as while racing.
    Left,
    /// Into a right-hand corner.
    Right,
    /// Down at the wheel, as when checking it.
    Wheel,
    /// At something beside the screen: a friend, a phone, a button box.
    Beside,
    /// Below the screen: a lap, a phone, the floor.
    Below,
}

/// The racing look, shown three ways.
const RACING_LOOKS: [Look; 3] = [Look::Left, Look::Right, Look::Wheel];

/// The look away, shown two ways.
const AWAY_LOOKS: [Look; 2] = [Look::Beside, Look::Below];

impl Look {
    fn spot(self) -> Spot {
        match self {
            Self::Left => Spot::LeftEdge,
            Self::Right => Spot::RightEdge,
            Self::Wheel => Spot::BottomEdge,
            Self::Beside => Spot::Beside,
            Self::Below => Spot::Below,
        }
    }

    /// What the live line says before the look is captured.
    fn prompt(self) -> &'static str {
        match self {
            Self::Left => "Press Start, then look into a left-hand corner and hold it.",
            Self::Right => "Press Start, then look into a right-hand corner and hold it.",
            Self::Wheel => "Press Start, then look down at your wheel and hold it.",
            Self::Beside => "Press Start, then look beside your screen and hold it.",
            Self::Below => "Press Start, then look below your screen and hold it.",
        }
    }
}

/// What a button does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Act {
    TurnOn,
    TurnOnDrinks,
    Privacy,
    SetCentre,
    Capture,
    Continue,
    Skip,
    Back,
    Cancel,
    Finish,
    /// Redo calibration dot `n` from the check step.
    Redo(usize),
    /// Switch the eyes on, with the precise lean, and move on.
    UseEyes,
    /// Switch the eyes on with the rough lean — left, middle, right only —
    /// and move on.
    UseRough,
    /// Leave the eyes off and move on.
    HeadOnly,
}

/// A capture asked for and not yet ended.
#[derive(Debug, Clone, Copy)]
struct Asked {
    /// The serial the calibrator will give it — see `calibrate::View::started`
    /// and `gaze_fit::DotsView::started`, which count separately.
    serial: u32,
    at: Instant,
    /// Whether it is a dot, counted by the dots, not the looks.
    dot: bool,
}

/// The assistant between frames, kept on the settings window so that
/// leaving the page or closing the window does not lose its place.
#[derive(Debug, Default)]
pub(super) struct Assistant {
    step: Step,
    /// Since when the face has been tracked without a break.
    tracked_since: Option<Instant>,
    /// When Set centre was pressed, while its count runs.
    counting_from: Option<Instant>,
    /// Whether the centre was taken in this run.
    centre_set: bool,
    /// The count ran out with no face in view, so no centre was taken.
    centre_missed: bool,
    /// Captures this step has completed.
    taken: usize,
    asked: Option<Asked>,
    /// What the last capture said when it set nothing.
    missed: Option<String>,
    /// The thresholds the looks away set, in the calibrator's words.
    away_result: Option<String>,
    /// The sip's result, in the calibrator's words.
    sip_result: Option<String>,
    /// The dot the check step is redoing.
    redo: Option<usize>,
    /// The dots' capture count as of the last frame, for the serial of the
    /// next one asked for.
    dots_started: u32,
}

/// One frame's screen: everything the step says and offers.
#[derive(Debug, Clone, PartialEq)]
struct Screen {
    sentence: &'static str,
    line: Line,
    primary: Button,
    /// A small text button beside Back: Skip, Set again, a fix.
    extra: Option<(&'static str, Act)>,
}

/// The live line under the picture.
#[derive(Debug, Clone, PartialEq)]
struct Line {
    lead: Lead,
    text: String,
    tone: Tone,
}

impl Line {
    fn plain(text: impl Into<String>, tone: Tone) -> Self {
        Self { lead: Lead::None, text: text.into(), tone }
    }

    fn led(lead: Lead, text: impl Into<String>, tone: Tone) -> Self {
        Self { lead, text: text.into(), tone }
    }
}

/// What stands before the live line's words.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lead {
    None,
    /// A countdown numeral.
    Count(u64),
    /// Done.
    Tick,
    /// Recording now.
    Recording,
}

/// The primary button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Button {
    label: &'static str,
    enabled: bool,
    act: Act,
}

impl Button {
    fn new(label: &'static str, enabled: bool, act: Act) -> Self {
        Self { label, enabled, act }
    }
}

impl Assistant {
    /// The assistant at step `number` (1–8) for a demo screenshot, with the
    /// face seen and a step's first look taken, so its picture shows a
    /// captured target beside a waiting one. `None` for any other number.
    pub(super) fn demo(number: usize, now: Instant) -> Option<Self> {
        let step = *Step::ALL.get(number.checked_sub(1)?)?;
        Some(Self {
            step,
            tracked_since: Some(now.checked_sub(TRACKED_FOR * 2).unwrap_or(now)),
            centre_set: step.number() > Step::Centre.number(),
            taken: usize::from(!step.looks().is_empty()),
            ..Self::default()
        })
    }

    /// Moves the assistant on with what the tracker and the calibrator say
    /// at `now`: the face's run, the centre's count, a capture's end.
    fn tick(&mut self, view: &calibrate::View, status: Option<&HeadStatus>, now: Instant, outcome: &mut Outcome) {
        let seen = status.is_some_and(|status| status.tracked);
        let tracking = seen && status.is_some_and(|status| status.attention == Attention::Tracking);
        if tracking {
            self.tracked_since.get_or_insert(now);
        } else {
            self.tracked_since = None;
        }
        if let Some(since) = self.counting_from {
            let elapsed = now.saturating_duration_since(since);
            if elapsed >= COUNTDOWN + COUNTDOWN_STALE {
                // The page was not drawn when the count ran out; taking the
                // centre now would take wherever the driver looks now.
                self.counting_from = None;
            } else if elapsed >= COUNTDOWN {
                self.counting_from = None;
                outcome.recentre_head |= seen;
                self.centre_set = seen;
                self.centre_missed = !seen;
            }
        }
        if let Some(asked) = self.asked.filter(|asked| !asked.dot) {
            match view.finished.filter(|finished| finished.serial == asked.serial) {
                Some(finished) => {
                    self.asked = None;
                    self.conclude(finished.ending, view.message.as_ref().map(|message| message.text.clone()));
                }
                None if view.running.is_none() && now.saturating_duration_since(asked.at) >= ASK_TIMEOUT => {
                    self.asked = None;
                }
                None => {}
            }
        }
    }

    /// Moves the dots on: a recorded dot is counted and the next one asked
    /// for straight away, so the dots run as one sequence; a miss waits for
    /// Try again.
    fn tick_dots(&mut self, dots: &DotsView, now: Instant, outcome: &mut Outcome) {
        self.dots_started = dots.started;
        let Some(asked) = self.asked.filter(|asked| asked.dot) else {
            return;
        };
        match dots.finished.filter(|finished| finished.serial == asked.serial) {
            Some(finished) => {
                self.asked = None;
                self.redo = None;
                match finished.ending {
                    DotEnding::Recorded => {
                        self.missed = None;
                        if self.step == Step::Eyes {
                            self.taken += 1;
                            if self.taken < DOTS.len() {
                                self.ask_dot(self.taken, false, now, outcome);
                            }
                        }
                    }
                    DotEnding::Missed => {
                        self.missed = Some(dots.message.clone().unwrap_or_else(|| "Missed. Try again.".to_owned()));
                    }
                    DotEnding::Stopped => {}
                }
            }
            None if dots.running.is_none() && now.saturating_duration_since(asked.at) >= ASK_TIMEOUT => {
                self.asked = None;
                self.redo = None;
            }
            None => {}
        }
    }

    /// Asks for dot `index`; `afresh` forgets the dots recorded before.
    fn ask_dot(&mut self, index: usize, afresh: bool, now: Instant, outcome: &mut Outcome) {
        outcome.calibrate = Some(Request::Dot { index, afresh });
        self.asked = Some(Asked { serial: self.dots_started.wrapping_add(1), at: now, dot: true });
        self.dots_started = self.dots_started.wrapping_add(1);
        self.missed = None;
    }

    /// Whether the eyes should be read whatever the settings say: the dots
    /// and the check need them, and draw the gaze marker.
    pub(super) fn wants_eyes(&self) -> bool {
        matches!(self.step, Step::Eyes | Step::Check)
    }

    /// Takes in how the step's capture ended.
    fn conclude(&mut self, ending: Ending, message: Option<String>) {
        match ending {
            // A look away the camera lost is already treated as away: the
            // driver has shown it, even though nothing needed setting.
            Ending::Recorded | Ending::Set | Ending::Unseen => {
                self.taken += 1;
                self.missed = None;
                if ending == Ending::Set {
                    match self.step {
                        Step::Away => self.away_result = message,
                        Step::Drink => self.sip_result = message,
                        Step::Camera | Step::Centre | Step::Racing | Step::Eyes | Step::Check | Step::Done => {}
                    }
                }
            }
            Ending::Missed | Ending::Stopped => {
                self.missed = Some(message.unwrap_or_else(|| "Nothing changed. Try again.".to_owned()));
            }
        }
    }

    /// Does what a button asked. Returns whether the assistant stays open.
    fn act(
        &mut self,
        act: Act,
        config: &mut HeadConfig,
        view: &calibrate::View,
        now: Instant,
        outcome: &mut Outcome,
    ) -> bool {
        match act {
            Act::TurnOn => {
                config.enabled = true;
                outcome.changed = true;
            }
            Act::TurnOnDrinks => {
                config.drink_detection = true;
                outcome.changed = true;
            }
            Act::Privacy => outcome.camera_privacy = true,
            Act::SetCentre => {
                self.counting_from = Some(now);
                self.centre_set = false;
                self.centre_missed = false;
            }
            Act::Capture if self.step == Step::Eyes => self.ask_dot(self.taken, self.taken == 0, now, outcome),
            Act::Capture => self.ask(view, now, outcome),
            Act::Redo(index) => {
                self.redo = Some(index);
                self.ask_dot(index, false, now, outcome);
            }
            Act::UseEyes | Act::UseRough | Act::HeadOnly => {
                config.gaze.enabled = act != Act::HeadOnly;
                if act != Act::HeadOnly {
                    config.gaze.rough = act == Act::UseRough;
                }
                outcome.changed = true;
                self.go_to(self.step.next(), outcome);
            }
            // Skipping the eyes skips their check too.
            Act::Skip if self.step == Step::Eyes => self.go_to(Step::Done, outcome),
            Act::Continue | Act::Skip => self.go_to(self.step.next(), outcome),
            Act::Back => self.go_to(self.step.previous(), outcome),
            Act::Cancel | Act::Finish => {
                self.stop_asked(outcome);
                return false;
            }
        }
        true
    }

    /// Stops the capture asked for, if one is still under way.
    fn stop_asked(&mut self, outcome: &mut Outcome) {
        if let Some(asked) = self.asked.take() {
            outcome.calibrate = Some(if asked.dot { Request::CancelDot } else { Request::Cancel });
        }
        self.redo = None;
    }

    /// Asks for this step's next capture. The first look of a step starts
    /// its look afresh; the rest widen it.
    fn ask(&mut self, view: &calibrate::View, now: Instant, outcome: &mut Outcome) {
        let request = match self.step {
            Step::Racing | Step::Away => {
                let capture = if self.step == Step::Racing { Capture::Racing } else { Capture::Away };
                if self.taken == 0 { Request::Start(capture) } else { Request::Widen(capture) }
            }
            Step::Drink => Request::Start(Capture::Sip),
            Step::Camera | Step::Centre | Step::Eyes | Step::Check | Step::Done => return,
        };
        outcome.calibrate = Some(request);
        self.asked = Some(Asked { serial: view.started.wrapping_add(1), at: now, dot: false });
        self.missed = None;
    }

    /// Moves to `step`, stopping any capture under way. The racing looks
    /// start from nothing, so a look away from before cannot pair with them.
    fn go_to(&mut self, step: Step, outcome: &mut Outcome) {
        self.stop_asked(outcome);
        if step == Step::Racing {
            outcome.calibrate = Some(Request::Forget);
        }
        self.counting_from = None;
        self.centre_missed = false;
        self.taken = 0;
        self.missed = None;
        match step {
            Step::Away => self.away_result = None,
            Step::Drink => self.sip_result = None,
            Step::Camera | Step::Centre | Step::Racing | Step::Eyes | Step::Check | Step::Done => {}
        }
        self.step = step;
    }

    /// What this step says and offers at `now`.
    fn screen(&self, config: &HeadConfig, page: &HeadPage, now: Instant) -> Screen {
        let status = page.status.as_ref();
        let seen = config.enabled && status.is_some_and(|status| status.tracked);
        let ready = seen && status.is_some_and(|status| status.centre_set);
        match self.step {
            Step::Camera => self.camera_screen(config, page, now),
            Step::Centre => self.centre_screen(config, seen, now),
            Step::Racing | Step::Away => self.look_screen(config, ready, &page.calibration),
            Step::Drink => self.drink_screen(config, ready, &page.calibration),
            Step::Eyes => self.eyes_screen(config, ready, page),
            Step::Check => self.check_screen(config, page),
            Step::Done => Screen {
                sentence: "Head tracking is set up.",
                line: Line::plain("", Tone::Quiet),
                primary: Button::new("Finish", true, Act::Finish),
                extra: None,
            },
        }
    }

    fn camera_screen(&self, config: &HeadConfig, page: &HeadPage, now: Instant) -> Screen {
        let sentence = "Put the camera on top of your screen, roughly centred, and sit how you drive.";
        if !config.enabled {
            return Screen {
                sentence,
                line: Line::plain("Head tracking is off, so the camera is closed.", Tone::Quiet),
                primary: Button::new("Turn on head tracking", true, Act::TurnOn),
                extra: None,
            };
        }
        let status = page.status.as_ref();
        let (text, tone) = camera_line(status, page.preview.as_deref());
        let lead = if tone == Tone::Good { Lead::Tick } else { Lead::None };
        let seen = self.tracked_since.is_some_and(|since| now.saturating_duration_since(since) >= TRACKED_FOR);
        let blocked = status.is_some_and(|status| status.camera == CameraState::Denied);
        Screen {
            sentence,
            line: Line::led(lead, text, tone),
            primary: Button::new("Continue", seen, Act::Continue),
            extra: blocked.then_some(("Open camera privacy settings", Act::Privacy)),
        }
    }

    fn centre_screen(&self, config: &HeadConfig, seen: bool, now: Instant) -> Screen {
        let sentence = "Look straight ahead at where the horizon is when you drive.";
        if let Some(since) = self.counting_from {
            let left = seconds_left(since, now).unwrap_or(1);
            return Screen {
                sentence,
                line: Line::led(Lead::Count(left), "Look at the horizon and hold still.", Tone::Quiet),
                primary: Button::new("Set centre", false, Act::SetCentre),
                extra: None,
            };
        }
        if self.centre_set {
            return Screen {
                sentence,
                line: Line::led(Lead::Tick, "Centre set", Tone::Good),
                primary: Button::new("Continue", true, Act::Continue),
                extra: Some(("Set again", Act::SetCentre)),
            };
        }
        let line = if self.centre_missed {
            Line::plain("The count ended without your face in view, so the centre did not change.", Tone::Caution)
        } else if seen {
            Line::plain("Press Set centre, then look at the horizon before the count ends.", Tone::Quiet)
        } else {
            Line::plain(not_ready(config), Tone::Caution)
        };
        Screen { sentence, line, primary: Button::new("Set centre", seen, Act::SetCentre), extra: None }
    }

    fn look_screen(&self, config: &HeadConfig, ready: bool, view: &calibrate::View) -> Screen {
        let looks = self.step.looks();
        let done = self.taken >= looks.len();
        let sentence = match (self.step, self.taken) {
            (Step::Racing, 0 | 1) => {
                "Look as far into a corner as you ever do while racing \u{2014} first to the left, then to the right."
            }
            (Step::Racing, _) => "Now look down at your wheel, as you do to check it.",
            (_, 0) => "Now look at something beside your screen \u{2014} a friend, your phone, a button box.",
            _ => "And once below your screen, the way you look down at a phone.",
        };
        let line = if self.asked.is_some() {
            running_line(view)
        } else if let Some(missed) = &self.missed {
            Line::plain(missed.as_str(), Tone::Caution)
        } else if done {
            self.looks_done_line(view)
        } else if !ready {
            Line::plain(not_ready(config), Tone::Caution)
        } else {
            Line::plain(looks.get(self.taken).map_or("", |look| look.prompt()), Tone::Quiet)
        };
        let primary = if self.asked.is_some() {
            Button::new("Start", false, Act::Capture)
        } else if done {
            Button::new("Continue", true, Act::Continue)
        } else if self.missed.is_some() {
            Button::new("Try again", ready, Act::Capture)
        } else {
            Button::new("Start", ready, Act::Capture)
        };
        // A look away that will not split from the racing look is no reason
        // to be stuck: the defaults still apply.
        let stuck = self.step == Step::Away && self.missed.is_some() && self.asked.is_none();
        Screen { sentence, line, primary, extra: stuck.then_some(("Skip", Act::Skip)) }
    }

    /// The live line once a step's looks are all in.
    fn looks_done_line(&self, view: &calibrate::View) -> Line {
        if self.step == Step::Racing {
            let text = view.racing.map_or_else(
                || "Racing looks captured".to_owned(),
                |racing| {
                    format!(
                        "Racing looks captured: up to {:.0}\u{b0} turned and {:.0}\u{b0} down",
                        racing.turn, racing.down
                    )
                },
            );
            return Line::led(Lead::Tick, text, Tone::Good);
        }
        match &self.away_result {
            Some(result) => Line::led(Lead::Tick, result.as_str(), Tone::Good),
            None => Line::led(
                Lead::Tick,
                "The camera loses your face when you look away like that, so it already counts as away.",
                Tone::Good,
            ),
        }
    }

    fn drink_screen(&self, config: &HeadConfig, ready: bool, view: &calibrate::View) -> Screen {
        if !config.drink_detection {
            return Screen {
                sentence: "Drink detection is off.",
                line: Line::plain(
                    "Turn it on and a sip freezes the view, instead of counting as a lost face.",
                    Tone::Quiet,
                ),
                primary: Button::new("Turn on drink detection", true, Act::TurnOnDrinks),
                extra: Some(("Skip", Act::Skip)),
            };
        }
        let done = self.taken >= Step::Drink.captures();
        let line = if self.asked.is_some() {
            running_line(view)
        } else if let Some(missed) = &self.missed {
            Line::plain(missed.as_str(), Tone::Caution)
        } else if done {
            Line::led(Lead::Tick, got_it(self.sip_result.as_deref()), Tone::Good)
        } else if !ready {
            Line::plain(not_ready(config), Tone::Caution)
        } else {
            Line::plain("Press Take a sip, then drink as you would mid-race.", Tone::Quiet)
        };
        let primary = if self.asked.is_some() {
            Button::new("Take a sip", false, Act::Capture)
        } else if done {
            Button::new("Continue", true, Act::Continue)
        } else if self.missed.is_some() {
            Button::new("Try again", ready, Act::Capture)
        } else {
            Button::new("Take a sip", ready, Act::Capture)
        };
        let extra = (self.asked.is_none() && !done).then_some(("Skip", Act::Skip));
        Screen { sentence: "Take a sip from your bottle.", line, primary, extra }
    }

    fn eyes_screen(&self, config: &HeadConfig, ready: bool, page: &HeadPage) -> Screen {
        let done = self.taken >= DOTS.len();
        let line = if self.asked.is_some() {
            dot_line(self.taken, &page.dots)
        } else if let Some(missed) = &self.missed {
            Line::plain(missed.as_str(), Tone::Caution)
        } else if done {
            check_line(page.eyes_check.as_ref(), config, page.status.as_ref().and_then(HeadStatus::eyes_seen))
        } else if !ready {
            Line::plain(not_ready(config), Tone::Caution)
        } else if let Some(width) = eye_width(page).filter(|width| *width < SMALL_EYE_PX) {
            Line::plain(
                format!(
                    "Your eyes are only {width:.0} pixels wide to the camera. Switch on Show where I\u{2019}m looking on \
                     the Head Tracking page first: the camera then runs at full resolution for the eyes."
                ),
                Tone::Caution,
            )
        } else if self.taken > 0 {
            Line::plain(format!("Press Start to carry on from dot {}.", self.taken + 1), Tone::Quiet)
        } else {
            Line::plain("Sit as you drive. The dots appear on your screen, not in this window.", Tone::Quiet)
        };
        let primary = if self.asked.is_some() {
            Button::new("Start", false, Act::Capture)
        } else if done {
            Button::new("Continue", true, Act::Continue)
        } else if self.missed.is_some() {
            Button::new("Try again", ready, Act::Capture)
        } else {
            Button::new("Start", ready, Act::Capture)
        };
        Screen {
            sentence: "Look at each dot on your screen with your eyes, head still unless a dot asks, until the next one \
                       comes. Ten dots, about half a minute.",
            line,
            primary,
            extra: (self.asked.is_none() && !done).then_some(("Skip", Act::Skip)),
        }
    }

    fn check_screen(&self, config: &HeadConfig, page: &HeadPage) -> Screen {
        let line = if self.asked.is_some() {
            dot_line(self.redo.unwrap_or(0), &page.dots)
        } else if let Some(missed) = &self.missed {
            Line::plain(missed.as_str(), Tone::Caution)
        } else {
            check_line(page.eyes_check.as_ref(), config, page.status.as_ref().and_then(HeadStatus::eyes_seen))
        };
        let idle = self.asked.is_none();
        let head_only = idle.then_some(("Head only", Act::HeadOnly));
        let (primary, extra) = match lean_kind(page.eyes_check.as_ref(), config) {
            LeanKind::Precise => (Button::new("Use my eyes", idle, Act::UseEyes), head_only),
            LeanKind::Rough => (Button::new("Use the rough lean", idle, Act::UseRough), head_only),
            LeanKind::None => (Button::new("Continue", idle, Act::HeadOnly), None),
        };
        Screen {
            sentence: "Look around the screen: the dot should sit where you look. Click a dot below to redo it.",
            line,
            primary,
            extra,
        }
    }

    /// The done step's four lines: the centre, the looks, the drink, the
    /// eyes.
    fn summary(&self, config: &HeadConfig, view: &calibrate::View) -> [String; 4] {
        let limits = crate::head::rules(config).thresholds();
        let centre = if self.centre_set { "Centre set." } else { "Centre unchanged." };
        let away = format!("away is beyond {:.0}\u{b0} of turn or {:.0}\u{b0} down", limits.yaw.away, limits.down.away);
        let looks = match view.racing {
            Some(racing) => {
                format!("Racing reaches {:.0}\u{b0} of turn and {:.0}\u{b0} down; {away}.", racing.turn, racing.down)
            }
            None => format!("Looking {away}."),
        };
        // The threshold itself is a landmark confidence, which means nothing
        // to a driver; Advanced has the number.
        let drink = match (config.drink_detection, &self.sip_result) {
            (true, Some(_)) => "Drink detection on, tuned to your sip.",
            (true, None) => "Drink detection on.",
            (false, _) => "Drink detection off.",
        };
        let eyes = if config.gaze.leans() && config.gaze.rough {
            format!(
                "Eyes on: the view leans {} toward the left or right third of the screen when your eyes rest there.",
                config.gaze.lean.label()
            )
        } else if config.gaze.leans() {
            format!("Eyes on: the view leans {} toward where you look.", config.gaze.lean.label())
        } else if config.gaze.enabled {
            "Eyes on, for looking away.".to_owned()
        } else {
            "Eyes off: head only.".to_owned()
        };
        [centre.to_owned(), looks, drink.to_owned(), eyes]
    }

    /// This step's picture; the check step's dots are buttons, and a click
    /// on one asks for it again.
    fn picture(&self, ui: &mut Ui, config: &HeadConfig, page: &HeadPage) -> Option<Act> {
        let racing = Mark::Taken(SIGNAL);
        let away = Mark::Taken(CAUTION);
        match self.step {
            Step::Camera => pictures::camera(ui, PICTURE_HEIGHT, page.preview.as_deref(), config.enabled),
            Step::Centre => {
                let mark = if self.centre_set { racing } else { Mark::Waiting };
                pictures::screen(ui, PICTURE_HEIGHT, &[Target { spot: Spot::Centre, mark }]);
            }
            Step::Racing | Step::Away => {
                let context = if self.step == Step::Away { RACING_LOOKS.as_slice() } else { &[] };
                let taken = if self.step == Step::Away { away } else { racing };
                let mut targets: Vec<Target> =
                    context.iter().map(|look| Target { spot: look.spot(), mark: Mark::Context }).collect();
                for (index, look) in self.step.looks().iter().enumerate() {
                    let mark = match index.cmp(&self.taken) {
                        std::cmp::Ordering::Less => taken,
                        std::cmp::Ordering::Equal => Mark::Waiting,
                        std::cmp::Ordering::Greater => Mark::Next,
                    };
                    targets.push(Target { spot: look.spot(), mark });
                }
                pictures::screen(ui, PICTURE_HEIGHT, &targets);
            }
            Step::Drink => {
                let sip = if self.asked.is_some() {
                    Sip::Watching
                } else if self.taken > 0 {
                    Sip::Got
                } else if self.missed.is_some() {
                    Sip::Missed
                } else {
                    Sip::Idle
                };
                pictures::drink(ui, PICTURE_HEIGHT, sip);
            }
            Step::Eyes => {
                let current = page.dots.running.map_or(self.taken, |(index, _)| index);
                let targets: Vec<Target> = (0..DOTS.len())
                    .map(|index| {
                        let mark = match index.cmp(&current) {
                            _ if index < self.taken => racing,
                            std::cmp::Ordering::Equal => Mark::Waiting,
                            _ => Mark::Next,
                        };
                        Target { spot: Spot::Dot(index), mark }
                    })
                    .collect();
                pictures::screen(ui, PICTURE_HEIGHT, &targets);
            }
            Step::Check => {
                let marks = check_marks(&page.dots, page.eyes_check.as_ref(), self.redo);
                let targets: Vec<Target> = marks
                    .iter()
                    .enumerate()
                    .map(|(index, mark)| Target { spot: Spot::Dot(index), mark: *mark })
                    .collect();
                let clicked = pictures::clickable_screen(ui, CHECK_PICTURE_HEIGHT, &targets);
                return clicked.filter(|_| self.asked.is_none()).map(Act::Redo);
            }
            Step::Done => {
                let mut targets = vec![Target { spot: Spot::Centre, mark: racing }];
                targets.extend(RACING_LOOKS.iter().map(|look| Target { spot: look.spot(), mark: racing }));
                targets.extend(AWAY_LOOKS.iter().map(|look| Target { spot: look.spot(), mark: away }));
                pictures::screen(ui, DONE_PICTURE_HEIGHT, &targets);
            }
        }
        None
    }
}

/// The eye recording's switch: on by default while the eyes' reading is
/// tuned, labelled plainly while on, and a session's choice, never saved —
/// see `head::eye_record`.
fn record_switch(ui: &mut Ui, page: &HeadPage, outcome: &mut Outcome) {
    let mut on = page.recording.is_some();
    let label = if on { RECORDING_LABEL } else { "Save my eye crops for tuning" };
    ui.horizontal(|ui| {
        if ui.checkbox(&mut on, label).changed() {
            outcome.calibrate = Some(Request::RecordEyes(on));
        }
    });
    let detail = match &page.recording {
        Some(folder) => format!(
            "While you follow the dots, two small pictures of your eyes per frame and the numbers behind them go to \
             {} \u{2014} never your face or your screen, never anywhere else. Untick to stop; Go Back to follow the \
             dots again.",
            folder.display()
        ),
        None => "Off. On, it keeps two small pictures of your eyes per frame while you follow the dots, so the eye \
                 reading can be tuned on your own eyes."
            .to_owned(),
    };
    ui.add(egui::Label::new(RichText::new(detail).size(12.0).color(MUTED)).wrap());
}

/// Which lean the eyes' fit allows: the precise one within the plan's
/// target and inside the dead zone, else the rough one with its miss across
/// inside a third of the half-screen, else none — and none without a fit
/// to lean by.
fn lean_kind(check: Option<&Check>, config: &HeadConfig) -> LeanKind {
    match check {
        Some(check) if config.gaze.fit.is_some() => check.lean_kind(config.gaze.dead_zone),
        _ => LeanKind::None,
    }
}

/// The widest eye the tracker last read, corner to corner in camera pixels.
fn eye_width(page: &HeadPage) -> Option<f32> {
    let gaze = page.status.as_ref()?.gaze?;
    gaze.eyes.iter().flatten().map(|eye| eye.width_px).reduce(f32::max)
}

/// The live line while a dot is captured: which dot, and how to hold the
/// head for it.
fn dot_line(fallback: usize, dots: &DotsView) -> Line {
    let index = dots.running.map_or(fallback, |(index, _)| index);
    let how = match DOTS.get(index).map(|dot| dot.head) {
        Some(HeadHold::Toward) => "turn your head a little toward it, then look at it",
        Some(HeadHold::Aside) => "turn your head a little to one side, eyes on the dot",
        Some(HeadHold::Still) | None => "look at it, head still",
    };
    let text = format!("Dot {} of {}: {how}.", index + 1, DOTS.len());
    match dots.running.map(|(_, stage)| stage) {
        Some(DotStage::Holding) => Line::led(Lead::Recording, text, Tone::Good),
        Some(DotStage::Settling) | None => Line::plain(text, Tone::Quiet),
    }
}

/// The fit's check in words, and what to do if it is not good enough —
/// with what the camera makes of the eyes (`eyes`: their width at the
/// eyes' format and the light on them), since that is usually why.
fn check_line(check: Option<&Check>, config: &HeadConfig, eyes: Option<(f32, f32)>) -> Line {
    let Some(found) = check else {
        return Line::plain(
            "Too few dots were recorded to fit your eyes. Go back and follow them again.",
            Tone::Caution,
        );
    };
    let camera = eyes.map_or_else(String::new, |(eye_px, light)| {
        format!(" The camera sees {}.", optics::describe(eye_px, Some(light)))
    });
    match lean_kind(check, config) {
        LeanKind::Precise => Line::led(Lead::Tick, gaze_fit::describe(found), Tone::Good),
        LeanKind::Rough => Line::plain(
            format!(
                "{} Too rough for the lean that follows your eyes, which needs {LEAN_MISS_DEG:.1}\u{b0}, but enough \
                 for the rough lean ({}): the view leans when your eyes rest in the left or right third of the \
                 screen.{camera}",
                gaze_fit::describe(found),
                ROUGH_LABEL.to_lowercase()
            ),
            Tone::Caution,
        ),
        LeanKind::None => Line::plain(
            format!(
                "{} The lean needs {LEAN_MISS_DEG:.1}\u{b0} or better, inside its dead zone, so the view will not lean: \
                 sit closer, light your face, or redo the amber dots.{camera}",
                gaze_fit::describe(found)
            ),
            Tone::Caution,
        ),
    }
}

/// Each dot's mark on the check step: green if the fit predicts it within
/// the plan's target with it left out, amber if not, waiting while it is
/// being redone, faint if it was never recorded.
fn check_marks(dots: &DotsView, check: Option<&Check>, redo: Option<usize>) -> Vec<Mark> {
    let mut misses = check.map(|check| check.misses_deg.iter()).into_iter().flatten();
    (0..DOTS.len())
        .map(|index| {
            if !dots.taken.get(index).copied().unwrap_or(false) {
                return if redo == Some(index) { Mark::Waiting } else { Mark::Next };
            }
            let miss = misses.next().copied();
            if redo == Some(index) {
                Mark::Waiting
            } else if miss.is_some_and(|miss| miss <= LEAN_MISS_DEG) {
                Mark::Taken(SIGNAL)
            } else {
                Mark::Taken(CAUTION)
            }
        })
        .collect()
}

/// Draws the assistant in place of the page and acts on its buttons.
/// Returns whether it is still running; `false` once it is finished or
/// cancelled.
pub(super) fn draw(
    ui: &mut Ui,
    assistant: &mut Assistant,
    config: &mut HeadConfig,
    page: &HeadPage,
    now: Instant,
    outcome: &mut Outcome,
) -> bool {
    assistant.tick(&page.calibration, page.status.as_ref(), now, outcome);
    assistant.tick_dots(&page.dots, now, outcome);
    let (enter, escape) = ui.input_mut(|input| {
        (
            input.consume_key(egui::Modifiers::NONE, egui::Key::Enter),
            input.consume_key(egui::Modifiers::NONE, egui::Key::Escape),
        )
    });
    let screen = assistant.screen(config, page, now);
    header(ui, assistant.step);
    ui.label(display_type(assistant.step.title(), TITLE_SIZE).color(TEXT));
    ui.add(egui::Label::new(RichText::new(screen.sentence).size(15.0).color(TEXT)).wrap());
    ui.add_space(6.0);
    let clicked = assistant.picture(ui, config, page);
    ui.add_space(6.0);
    if assistant.step == Step::Done {
        ui.spacing_mut().item_spacing.y = 2.0;
        for line in assistant.summary(config, &page.calibration) {
            live_line(ui, &Line::led(Lead::Tick, line, Tone::Quiet), SUMMARY_LINE_HEIGHT);
        }
    } else {
        live_line(ui, &screen.line, LINE_HEIGHT);
    }
    if assistant.step == Step::Check {
        outcome.changed |= lean_controls(ui, config);
        record_switch(ui, page, outcome);
    }
    ui.add_space(6.0);
    let mut act = buttons(ui, assistant.step, &screen).or(clicked);
    if act.is_none() && enter && screen.primary.enabled {
        act = Some(screen.primary.act);
    }
    if escape {
        act = Some(Act::Cancel);
    }
    // Targets pulse and counts run on every step but the last.
    ui.ctx().request_repaint_after(ANIMATION_REDRAW);
    act.is_none_or(|act| assistant.act(act, config, &page.calibration, now, outcome))
}

/// The step counter: "STEP 2 OF 8", and a segment a step filling as it goes.
fn header(ui: &mut Ui, step: Step) {
    ui.horizontal(|ui| {
        let counter = format!("STEP {} OF {}", step.number(), Step::ALL.len());
        ui.label(RichText::new(counter).size(11.0).strong().color(MUTED));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let mut width = 0.0;
            for _ in Step::ALL {
                width += PROGRESS_SEGMENT.x + PROGRESS_GAP;
            }
            let (rect, _) =
                ui.allocate_exact_size(egui::vec2(width - PROGRESS_GAP, PROGRESS_SEGMENT.y), egui::Sense::hover());
            let mut left = rect.left();
            for each in Step::ALL {
                let colour = match each.number().cmp(&step.number()) {
                    std::cmp::Ordering::Less => SIGNAL,
                    std::cmp::Ordering::Equal => TEXT,
                    std::cmp::Ordering::Greater => CONTROL_BG,
                };
                let segment = egui::Rect::from_min_size(egui::pos2(left, rect.top()), PROGRESS_SEGMENT);
                ui.painter().rect_filled(segment, 1.0, colour);
                left += PROGRESS_SEGMENT.x + PROGRESS_GAP;
            }
        });
    });
}

/// The live line: a countdown, a tick or the recording mark, then words.
fn live_line(ui: &mut Ui, line: &Line, height: f32) {
    ui.horizontal(|ui| {
        ui.set_min_height(height);
        match line.lead {
            Lead::Count(seconds) => {
                ui.label(display_type(seconds.to_string(), COUNT_SIZE).color(SIGNAL));
            }
            Lead::Tick => {
                ui.label(RichText::new("\u{2713}").size(18.0).color(SIGNAL));
            }
            Lead::Recording => {
                let (mark, _) = ui.allocate_exact_size(egui::vec2(12.0, 12.0), egui::Sense::hover());
                ui.painter().rect_filled(mark, 2.0, SIGNAL);
            }
            Lead::None => {}
        }
        ui.add(egui::Label::new(RichText::new(line.text.as_str()).size(14.0).color(line.tone.colour())).wrap());
    });
}

/// Cancel at the left; Back, any extra and the primary button at the right.
fn buttons(ui: &mut Ui, step: Step, screen: &Screen) -> Option<Act> {
    let mut act = None;
    ui.horizontal(|ui| {
        // The row is the primary button's height from the start, so Cancel,
        // placed first, centres on the same line as Back and the button.
        ui.set_min_height(PRIMARY_SIZE.y);
        if step != Step::Done && text_button(ui, "Cancel").clicked() {
            act = Some(Act::Cancel);
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            // Text buttons have no frame to separate them: give them air.
            ui.spacing_mut().item_spacing.x = 18.0;
            if primary_button(ui, screen.primary).clicked() {
                act = Some(screen.primary.act);
            }
            if let Some((label, extra)) = screen.extra
                && text_button(ui, label).clicked()
            {
                act = Some(extra);
            }
            if step != Step::Camera && text_button(ui, "Back").clicked() {
                act = Some(Act::Back);
            }
        });
    });
    act
}

/// The one filled button on the screen: `SIGNAL` with dark type, grey
/// until the step has confirmed itself.
fn primary_button(ui: &mut Ui, button: Button) -> egui::Response {
    let ink = if button.enabled { WINDOW_BG } else { MUTED };
    let galley = ui.painter().layout_no_wrap(button.label.to_owned(), egui::FontId::proportional(15.0), ink);
    let size = egui::vec2((galley.size().x + 40.0).max(PRIMARY_SIZE.x), PRIMARY_SIZE.y);
    let sense = if button.enabled { egui::Sense::click() } else { egui::Sense::hover() };
    let (rect, response) = ui.allocate_exact_size(size, sense);
    let fill = match (button.enabled, response.hovered()) {
        (false, _) => CONTROL_BG,
        (true, true) => PRIMARY_HOVER,
        (true, false) => SIGNAL,
    };
    ui.painter().rect_filled(rect, 6.0, fill);
    ui.painter().galley(rect.center() - galley.size() / 2.0, galley, ink);
    if button.enabled { response.on_hover_cursor(egui::CursorIcon::PointingHand) } else { response }
}

/// A small, frameless text button: Back, Cancel, Skip.
fn text_button(ui: &mut Ui, label: &str) -> egui::Response {
    ui.add(egui::Button::new(RichText::new(label).size(13.0).color(MUTED)).frame(false))
}

/// The live line during a capture: the settle's countdown, the hold, the
/// sip's window.
fn running_line(view: &calibrate::View) -> Line {
    match view.running.map(|(_, stage)| stage) {
        Some(Stage::Settling { seconds }) => {
            Line::led(Lead::Count(seconds), "Get into the look and hold it.", Tone::Quiet)
        }
        Some(Stage::Holding) => Line::led(Lead::Recording, "Hold it \u{2014} recording.", Tone::Good),
        Some(Stage::Watching { seconds }) => Line::led(Lead::Count(seconds), "Take a sip now.", Tone::Quiet),
        None => Line::plain("Starting\u{2026}", Tone::Quiet),
    }
}

/// Why a capture cannot start.
fn not_ready(config: &HeadConfig) -> &'static str {
    if config.enabled { NO_FACE } else { "Head tracking is off. Go back to Camera to turn it on." }
}

/// What the camera step's live line says, and in what tone.
///
/// The order is what to fix first: the camera itself, then the tracker,
/// then where the face is and how well it is lit.
fn camera_line(status: Option<&HeadStatus>, preview: Option<&Preview>) -> (String, Tone) {
    let Some(status) = status else {
        return ("Starting\u{2026}".to_owned(), Tone::Quiet);
    };
    match &status.camera {
        CameraState::NoCamera => {
            return ("No camera found. Plug one in; the overlay keeps looking.".to_owned(), Tone::Problem);
        }
        CameraState::Denied => return ("Windows is blocking the camera for desktop apps.".to_owned(), Tone::Problem),
        CameraState::Failed(message) => return (message.clone(), Tone::Problem),
        CameraState::Off | CameraState::Opening => return ("Opening the camera\u{2026}".to_owned(), Tone::Quiet),
        CameraState::Open { .. } => {}
    }
    match &status.models {
        ModelState::Failed(message) => return (message.clone(), Tone::Problem),
        ModelState::Idle | ModelState::Loading(_) => return ("Loading the tracker\u{2026}".to_owned(), Tone::Quiet),
        ModelState::Ready(_) => {}
    }
    if status.tracked {
        // What the camera makes of the eyes, for the dots at the end: the
        // one thing here only moving the camera can change (`head::optics`).
        return match status.eyes_seen() {
            Some((eye_px, light)) => {
                let tone = if optics::washed_out(light) { Tone::Caution } else { Tone::Good };
                let mut words = optics::describe(eye_px, Some(light));
                if let Some(first) = words.get_mut(..1) {
                    first.make_ascii_uppercase();
                }
                (format!("We can see you. {words}."), tone)
            }
            None => ("We can see you".to_owned(), Tone::Good),
        };
    }
    let found = preview.and_then(|preview| preview.face.map(|face| (preview, face)));
    let Some((preview, [_, _, face_width, _])) = found else {
        return ("We cannot see a face yet".to_owned(), Tone::Caution);
    };
    if face_width < CLOSER_BELOW * f32::from(u16::try_from(preview.width).unwrap_or(u16::MAX)) {
        return ("Move closer".to_owned(), Tone::Caution);
    }
    if mean_confidence(preview).is_some_and(|confidence| confidence < DIM_BELOW) {
        return ("More light on your face".to_owned(), Tone::Caution);
    }
    ("Found you \u{2014} hold still a moment".to_owned(), Tone::Quiet)
}

/// The preview's mean landmark confidence; `None` without landmarks.
fn mean_confidence(preview: &Preview) -> Option<f32> {
    let mut sum = 0.0;
    let mut count = 0.0;
    for [_, _, confidence] in &preview.points {
        sum += confidence;
        count += 1.0;
    }
    (count > 0.0).then(|| sum / count)
}

/// "Got it" and the first sentence of the calibrator's sip result.
fn got_it(result: Option<&str>) -> String {
    let Some(first) = result.and_then(|result| result.split(". ").next()).filter(|first| !first.is_empty()) else {
        return "Got it".to_owned();
    };
    let mut letters = first.chars();
    let lowered: String =
        letters.next().map(|letter| letter.to_lowercase().chain(letters).collect()).unwrap_or_default();
    format!("Got it \u{2014} {lowered}.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::head::calibrate::{Finished, View};

    fn tracked() -> HeadStatus {
        HeadStatus {
            tracked: true,
            centre_set: true,
            attention: Attention::Tracking,
            camera: CameraState::Open { name: "Cam".to_owned(), format: "640x480".to_owned(), note: None },
            models: ModelState::Ready(crate::config::HeadQuality::Accurate),
            ..HeadStatus::default()
        }
    }

    fn page_with(status: HeadStatus, calibration: View) -> HeadPage {
        HeadPage { status: Some(status), calibration, ..HeadPage::default() }
    }

    fn enabled() -> HeadConfig {
        HeadConfig { enabled: true, ..HeadConfig::default() }
    }

    fn at(step: Step) -> Assistant {
        Assistant { step, centre_set: true, ..Assistant::default() }
    }

    fn ended(serial: u32, ending: Ending) -> View {
        View {
            started: serial,
            finished: Some(Finished { serial, capture: Capture::Racing, ending }),
            ..View::default()
        }
    }

    #[test]
    fn continue_waits_for_a_second_of_tracking() {
        let start = Instant::now();
        let mut assistant = Assistant::default();
        let config = enabled();
        let page = page_with(tracked(), View::default());
        let mut outcome = Outcome::default();
        assistant.tick(&page.calibration, page.status.as_ref(), start, &mut outcome);
        assert!(!assistant.screen(&config, &page, start).primary.enabled, "seen this instant");
        let later = start + TRACKED_FOR;
        assistant.tick(&page.calibration, page.status.as_ref(), later, &mut outcome);
        let screen = assistant.screen(&config, &page, later);
        assert!(screen.primary.enabled && screen.primary.act == Act::Continue);
        assert_eq!(screen.line.text, "We can see you");
        let lost = page_with(HeadStatus { tracked: false, ..tracked() }, View::default());
        assistant.tick(&lost.calibration, lost.status.as_ref(), later, &mut outcome);
        assert!(!assistant.screen(&config, &lost, later).primary.enabled, "a break starts the second over");
    }

    #[test]
    fn with_head_tracking_off_the_camera_step_turns_it_on() {
        let mut assistant = Assistant::default();
        let mut config = HeadConfig::default();
        let page = HeadPage::default();
        let screen = assistant.screen(&config, &page, Instant::now());
        assert_eq!(screen.primary, Button::new("Turn on head tracking", true, Act::TurnOn));
        let mut outcome = Outcome::default();
        assert!(assistant.act(Act::TurnOn, &mut config, &page.calibration, Instant::now(), &mut outcome));
        assert!(config.enabled && outcome.changed, "switched on and saved");
    }

    #[test]
    fn set_centre_counts_down_then_recentres_with_the_face_in_view() {
        let start = Instant::now();
        let mut assistant = Assistant { step: Step::Centre, ..Assistant::default() };
        let mut config = enabled();
        let page = page_with(tracked(), View::default());
        let mut outcome = Outcome::default();
        assistant.act(Act::SetCentre, &mut config, &page.calibration, start, &mut outcome);
        let counting = assistant.screen(&config, &page, start + Duration::from_millis(500));
        assert_eq!(counting.line.lead, Lead::Count(3));
        assert!(!counting.primary.enabled);
        assistant.tick(&page.calibration, page.status.as_ref(), start + Duration::from_millis(2500), &mut outcome);
        assert!(!outcome.recentre_head, "not before the count ends");
        assistant.tick(&page.calibration, page.status.as_ref(), start + COUNTDOWN, &mut outcome);
        assert!(outcome.recentre_head, "the centre is taken when the count ends");
        let done = assistant.screen(&config, &page, start + COUNTDOWN);
        assert_eq!((done.line.lead, done.primary.act), (Lead::Tick, Act::Continue));
    }

    #[test]
    fn a_count_that_ran_out_unseen_is_dropped() {
        let start = Instant::now();
        let mut assistant = Assistant { step: Step::Centre, counting_from: Some(start), ..Assistant::default() };
        let page = page_with(tracked(), View::default());
        let mut outcome = Outcome::default();
        assistant.tick(&page.calibration, page.status.as_ref(), start + COUNTDOWN + COUNTDOWN_STALE, &mut outcome);
        assert!(!outcome.recentre_head && !assistant.centre_set, "the window was closed through the count");
    }

    #[test]
    fn the_racing_looks_start_afresh_then_widen() {
        let start = Instant::now();
        let mut assistant = at(Step::Centre);
        let mut config = enabled();
        let mut outcome = Outcome::default();
        let view = View { started: 4, ..View::default() };
        assistant.act(Act::Continue, &mut config, &view, start, &mut outcome);
        assert_eq!(outcome.calibrate, Some(Request::Forget), "an old look away cannot pair with the new looks");
        let mut outcome = Outcome::default();
        assistant.act(Act::Capture, &mut config, &view, start, &mut outcome);
        assert_eq!(outcome.calibrate, Some(Request::Start(Capture::Racing)));
        assistant.tick(&ended(5, Ending::Recorded), None, start + Duration::from_secs(4), &mut outcome);
        assert_eq!(assistant.taken, 1);
        let mut outcome = Outcome::default();
        assistant.act(Act::Capture, &mut config, &ended(5, Ending::Recorded), start, &mut outcome);
        assert_eq!(outcome.calibrate, Some(Request::Widen(Capture::Racing)));
    }

    #[test]
    fn only_its_own_capture_moves_a_step_on() {
        let start = Instant::now();
        let mut assistant = at(Step::Racing);
        let mut config = enabled();
        let mut outcome = Outcome::default();
        assistant.act(Act::Capture, &mut config, &View { started: 2, ..View::default() }, start, &mut outcome);
        assistant.tick(&ended(2, Ending::Set), None, start, &mut outcome);
        assert_eq!(assistant.taken, 0, "the capture before ours ended");
        let mut missed = ended(3, Ending::Missed);
        missed.message =
            Some(calibrate::Message { text: "Your face was tracked in 3 of 31 frames".to_owned(), caution: true });
        assistant.tick(&missed, None, start, &mut outcome);
        assert_eq!(assistant.taken, 0);
        let page = page_with(tracked(), missed);
        let screen = assistant.screen(&config, &page, start);
        assert_eq!((screen.primary.label, screen.line.tone), ("Try again", Tone::Caution));
        assert!(screen.line.text.starts_with("Your face was tracked"));
    }

    #[test]
    fn a_dropped_request_is_not_waited_on() {
        let start = Instant::now();
        let mut assistant = at(Step::Racing);
        let mut config = enabled();
        let mut outcome = Outcome::default();
        assistant.act(Act::Capture, &mut config, &View::default(), start, &mut outcome);
        assistant.tick(&View::default(), None, start + ASK_TIMEOUT, &mut outcome);
        assert!(assistant.asked.is_none(), "a demo run never starts it");
    }

    #[test]
    fn leaving_mid_capture_cancels_it() {
        let start = Instant::now();
        let mut assistant = at(Step::Drink);
        let mut config = enabled();
        let mut outcome = Outcome::default();
        assistant.act(Act::Capture, &mut config, &View::default(), start, &mut outcome);
        assert_eq!(outcome.calibrate, Some(Request::Start(Capture::Sip)));
        let mut outcome = Outcome::default();
        assert!(!assistant.act(Act::Cancel, &mut config, &View::default(), start, &mut outcome));
        assert_eq!(outcome.calibrate, Some(Request::Cancel));
    }

    #[test]
    fn a_look_away_the_camera_lost_still_counts() {
        let mut assistant = at(Step::Away);
        assistant.conclude(Ending::Unseen, Some("The camera lost your face".to_owned()));
        assert_eq!((assistant.taken, assistant.missed.as_deref()), (1, None));
    }

    #[test]
    fn steps_run_in_order_and_stop_at_the_ends() {
        assert_eq!(Step::Camera.previous(), Step::Camera);
        assert_eq!(Step::Centre.next(), Step::Racing);
        assert_eq!(Step::Drink.next(), Step::Eyes);
        assert_eq!(Step::Check.next(), Step::Done);
        assert_eq!(Step::Done.next(), Step::Done);
        assert_eq!(Step::Done.number(), 8);
        assert_eq!(Step::Drink.captures(), 1);
        assert_eq!(Step::Eyes.captures(), 10);
        assert!(Assistant::demo(9, Instant::now()).is_none());
        assert_eq!(Assistant::demo(3, Instant::now()).map(|assistant| assistant.taken), Some(1));
        assert_eq!(Assistant::demo(6, Instant::now()).map(|assistant| assistant.step), Some(Step::Eyes));
    }

    /// A dots view in which capture `serial` ended as `ending`, at dot `index`.
    fn dot_ended(serial: u32, index: usize, ending: DotEnding) -> DotsView {
        DotsView {
            started: serial,
            finished: Some(gaze_fit::DotFinished { serial, index, ending }),
            ..DotsView::default()
        }
    }

    #[test]
    fn the_dots_start_afresh_and_run_on_by_themselves() {
        let start = Instant::now();
        let mut assistant = at(Step::Eyes);
        let mut config = enabled();
        let mut outcome = Outcome::default();
        assistant.tick_dots(&DotsView { started: 7, ..DotsView::default() }, start, &mut outcome);
        assistant.act(Act::Capture, &mut config, &View::default(), start, &mut outcome);
        assert_eq!(outcome.calibrate, Some(Request::Dot { index: 0, afresh: true }), "an old run cannot mix in");
        // Dot 0 recorded: dot 1 is asked for in the same frame, not afresh.
        let mut outcome = Outcome::default();
        assistant.tick_dots(&dot_ended(8, 0, DotEnding::Recorded), start, &mut outcome);
        assert_eq!(assistant.taken, 1);
        assert_eq!(outcome.calibrate, Some(Request::Dot { index: 1, afresh: false }));
        // A miss waits for Try again, at the same dot.
        let mut outcome = Outcome::default();
        assistant.tick_dots(
            &DotsView {
                message: Some("Your eyes were read in 2 of 30 frames".to_owned()),
                ..dot_ended(9, 1, DotEnding::Missed)
            },
            start,
            &mut outcome,
        );
        assert_eq!((assistant.taken, outcome.calibrate), (1, None));
        let page = page_with(tracked(), View::default());
        let screen = assistant.screen(&config, &page, start);
        assert_eq!((screen.primary.label, screen.line.tone), ("Try again", Tone::Caution));
        let mut outcome = Outcome::default();
        assistant.act(Act::Capture, &mut config, &View::default(), start, &mut outcome);
        assert_eq!(outcome.calibrate, Some(Request::Dot { index: 1, afresh: false }));
    }

    #[test]
    fn the_last_dot_shows_the_check_and_skipping_skips_the_check_too() {
        let start = Instant::now();
        let mut assistant = Assistant { taken: 9, ..at(Step::Eyes) };
        let mut config = enabled();
        let mut outcome = Outcome::default();
        assistant.tick_dots(&DotsView { started: 3, ..DotsView::default() }, start, &mut outcome);
        assistant.act(Act::Capture, &mut config, &View::default(), start, &mut outcome);
        assistant.tick_dots(&dot_ended(4, 9, DotEnding::Recorded), start, &mut outcome);
        assert_eq!(assistant.taken, 10);
        let check = checked(0.1, 2.0);
        config.gaze.fit = Some(fitted(0.1, 2.0));
        let page = HeadPage { eyes_check: Some(check), ..page_with(tracked(), View::default()) };
        let screen = assistant.screen(&config, &page, start);
        assert_eq!((screen.primary.act, screen.line.lead), (Act::Continue, Lead::Tick));
        assert!(
            screen.line.text.contains("within about 2.0\u{b0}") && screen.line.text.contains("5 %"),
            "{}",
            screen.line.text
        );
        let mut skipping = at(Step::Eyes);
        skipping.act(Act::Skip, &mut config, &View::default(), start, &mut Outcome::default());
        assert_eq!(skipping.step, Step::Done);
    }

    #[test]
    fn the_check_switches_the_eyes_on_only_for_a_fit_inside_the_dead_zone() {
        let start = Instant::now();
        let mut config = enabled();
        config.gaze.fit = Some(fitted(0.1, 2.0));
        let good = checked(0.1, 2.0);
        let page = HeadPage { eyes_check: Some(good), ..page_with(tracked(), View::default()) };
        let mut assistant = at(Step::Check);
        let screen = assistant.screen(&config, &page, start);
        assert_eq!(screen.primary.act, Act::UseEyes);
        let mut outcome = Outcome::default();
        assistant.act(Act::UseEyes, &mut config, &page.calibration, start, &mut outcome);
        assert!(config.gaze.enabled && outcome.changed && assistant.step == Step::Done);
        let wide = checked(0.5, 9.0);
        let page = HeadPage { eyes_check: Some(wide), ..page_with(tracked(), View::default()) };
        let mut assistant = at(Step::Check);
        let screen = assistant.screen(&config, &page, start);
        assert_eq!((screen.primary.label, screen.line.tone), ("Continue", Tone::Caution));
        assistant.act(screen.primary.act, &mut config, &page.calibration, start, &mut Outcome::default());
        assert!(!config.gaze.enabled, "a fit wider than the dead zone leaves the eyes off");
        // Wide of the plan's 2.5° and of a third of the half-screen across:
        // nothing to offer.
        let page = HeadPage { eyes_check: Some(checked(0.4, 3.2)), ..page_with(tracked(), View::default()) };
        let screen = at(Step::Check).screen(&config, &page, start);
        assert_eq!(screen.primary.label, "Continue");
        assert!(screen.line.text.contains("2.5\u{b0} or better"), "{}", screen.line.text);
    }

    #[test]
    fn a_fit_too_rough_for_the_lean_but_inside_a_third_across_is_offered_the_rough_lean() {
        let start = Instant::now();
        let mut config = enabled();
        config.gaze.fit = Some(fitted(0.12, 6.5));
        let eyes = crate::head::optics::EyeView { eye_px: 57.0, frame_width: 1920, iris_px: Some(10.0), light: 168.0 };
        let status = HeadStatus { eye_view: Some(eyes), ..tracked() };
        let page = HeadPage { eyes_check: Some(checked(0.12, 6.5)), ..page_with(status, View::default()) };
        let mut assistant = at(Step::Check);
        let screen = assistant.screen(&config, &page, start);
        assert_eq!((screen.primary.label, screen.primary.act), ("Use the rough lean", Act::UseRough));
        assert_eq!(screen.extra, Some(("Head only", Act::HeadOnly)));
        let line = &screen.line.text;
        assert!(line.contains("rough: left, middle, right only") && line.contains("needs 2.5\u{b0}"), "{line}");
        assert!(
            line.contains("The camera sees eyes 57 px wide") && line.contains("too much light on your face"),
            "{line}"
        );
        let mut outcome = Outcome::default();
        assistant.act(Act::UseRough, &mut config, &page.calibration, start, &mut outcome);
        assert!(config.gaze.enabled && config.gaze.rough && outcome.changed && assistant.step == Step::Done);
        // Use my eyes after it puts the precise lean back.
        let mut assistant = at(Step::Check);
        assistant.act(Act::UseEyes, &mut config, &page.calibration, start, &mut Outcome::default());
        assert!(config.gaze.enabled && !config.gaze.rough);
    }

    /// A check whose every dot missed by `miss` half-screens, `degrees`, all
    /// of it across.
    fn checked(miss: f32, degrees: f32) -> Check {
        Check {
            misses_deg: vec![degrees; 10],
            misses: vec![miss; 10],
            typical_deg: degrees,
            typical: miss,
            misses_across: vec![miss; 10],
            typical_across: miss,
            worst: (0, degrees),
            screen_deg: [48.0, 28.0],
        }
    }

    /// A stored fit whose check came out at `miss` half-screens, `degrees`.
    fn fitted(miss: f32, degrees: f32) -> crate::config::GazeFitConfig {
        crate::config::GazeFitConfig {
            version: crate::config::GAZE_FIT_VERSION,
            miss_deg: degrees,
            miss,
            miss_across: miss,
            ..crate::config::GazeFitConfig::default()
        }
    }

    #[test]
    fn the_recording_switch_asks_and_says_where() {
        let ctx = egui::Context::default();
        crate::app::install_fonts(&ctx);
        let mut outcome = Outcome::default();
        let page = HeadPage { recording: Some(std::path::PathBuf::from(r"C:\eyes")), ..HeadPage::default() };
        drop(ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| record_switch(ui, &page, &mut outcome));
        }));
        assert_eq!(outcome.calibrate, None, "drawing it asks nothing");
        assert!(
            RECORDING_LABEL.starts_with("Saving your eye crops for tuning")
                && RECORDING_LABEL.ends_with(r"delete %APPDATA%\race\eye-recordings when done"),
            "{RECORDING_LABEL}"
        );
    }

    #[test]
    fn a_dot_clicked_on_the_check_is_redone_and_coloured_by_its_miss() {
        let start = Instant::now();
        let mut assistant = at(Step::Check);
        let mut config = enabled();
        let mut outcome = Outcome::default();
        assistant.tick_dots(&DotsView { started: 12, ..DotsView::default() }, start, &mut outcome);
        assistant.act(Act::Redo(4), &mut config, &View::default(), start, &mut outcome);
        assert_eq!(outcome.calibrate, Some(Request::Dot { index: 4, afresh: false }));
        assert_eq!(assistant.redo, Some(4));
        let dots =
            DotsView { taken: [true, true, true, true, true, true, true, true, true, false], ..DotsView::default() };
        let check = Check {
            misses_deg: vec![1.0, 4.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0],
            misses: vec![0.05, 0.2, 0.05, 0.05, 0.05, 0.05, 0.05, 0.05, 0.05],
            typical_deg: 1.6,
            typical: 0.08,
            misses_across: vec![0.05, 0.2, 0.05, 0.05, 0.05, 0.05, 0.05, 0.05, 0.05],
            typical_across: 0.08,
            worst: (1, 4.0),
            screen_deg: [48.0, 28.0],
        };
        let marks = check_marks(&dots, Some(&check), Some(4));
        assert_eq!(marks[0], Mark::Taken(SIGNAL));
        assert_eq!(marks[1], Mark::Taken(CAUTION), "missed by more than the plan's 2.5°");
        assert_eq!(marks[4], Mark::Waiting, "being redone");
        assert_eq!(marks[9], Mark::Next, "never recorded");
        // The redo ends: the check step stays, ready for another.
        assistant.tick_dots(&dot_ended(13, 4, DotEnding::Recorded), start, &mut outcome);
        assert!(assistant.redo.is_none() && assistant.asked.is_none() && assistant.step == Step::Check);
    }

    #[test]
    fn a_sip_result_reads_as_got_it() {
        let result = "Detected after 165 ms, covered for 2.1 s. A drink is now a lower face under 0.49.";
        assert_eq!(got_it(Some(result)), "Got it \u{2014} detected after 165 ms, covered for 2.1 s.");
        assert_eq!(got_it(None), "Got it");
    }

    #[test]
    fn the_camera_line_names_what_to_fix_first() {
        let preview = |face: Option<[f32; 4]>, confidence: f32| Preview {
            width: 320,
            height: 240,
            points: vec![[100.0, 100.0, confidence]; 66],
            face,
        };
        let searching = HeadStatus { tracked: false, ..tracked() };
        assert_eq!(camera_line(Some(&searching), Some(&preview(None, 0.9))).0, "We cannot see a face yet");
        assert_eq!(
            camera_line(Some(&searching), Some(&preview(Some([150.0, 100.0, 30.0, 30.0]), 0.9))).0,
            "Move closer"
        );
        let dim = preview(Some([120.0, 80.0, 80.0, 90.0]), 0.6);
        assert_eq!(camera_line(Some(&searching), Some(&dim)).0, "More light on your face");
        let blocked = HeadStatus { camera: CameraState::Denied, ..tracked() };
        assert_eq!(camera_line(Some(&blocked), None).1, Tone::Problem);
        assert_eq!(camera_line(Some(&tracked()), None), ("We can see you".to_owned(), Tone::Good));
    }

    #[test]
    fn the_camera_step_says_how_wide_the_eyes_are_and_what_that_allows() {
        let seen = |eye_px: f32, light: f32, format: Option<u32>| {
            let view = crate::head::optics::EyeView { eye_px, frame_width: 640, iris_px: None, light };
            camera_line(Some(&HeadStatus { eye_view: Some(view), eye_format_width: format, ..tracked() }), None)
        };
        let (text, tone) = seen(19.0, 168.0, Some(1920));
        assert_eq!(
            text,
            "We can see you. Eyes 57 px wide \u{2014} rough eye tracking only: move the camera closer (about 50 cm) or \
             use a narrower lens; too much light on your face."
        );
        assert_eq!(tone, Tone::Caution, "a washed-out face is worth a look");
        let (far, tone) = seen(30.0, 120.0, None);
        assert_eq!(far, "We can see you. Eyes 30 px wide \u{2014} too far for eye tracking; head tracking is fine.");
        assert_eq!(tone, Tone::Good, "head tracking itself is fine");
        assert!(seen(100.0, 130.0, None).0.ends_with("good for eye tracking."));
    }

    #[test]
    fn small_eyes_say_which_switch_gives_the_camera_its_full_resolution() {
        let start = Instant::now();
        let config = enabled();
        let assistant = at(Step::Eyes);
        let eye = |width_px: f32| crate::head::gaze::EyeReading { width_px, conf: 0.9, ..Default::default() };
        let with_eyes = |width_px: f32| {
            let gaze =
                crate::head::gaze::GazeFrame { eyes: [Some(eye(width_px)), Some(eye(width_px))], ..Default::default() };
            page_with(HeadStatus { gaze: Some(gaze), ..tracked() }, View::default())
        };
        let low = assistant.screen(&config, &with_eyes(24.0), start);
        assert_eq!(low.line.tone, Tone::Caution);
        assert!(low.line.text.contains("24 pixels") && low.primary.enabled, "{}", low.line.text);
        let full = assistant.screen(&config, &with_eyes(74.0), start);
        assert_eq!(full.line.tone, Tone::Quiet, "{}", full.line.text);
    }
}
