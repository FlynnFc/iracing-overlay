// Rust guideline compliant 2026-02-16

//! The app's side of head tracking: following the settings.
//!
//! The overlay owns one [`HeadControl`] and calls [`HeadControl::update`] once
//! a frame with the live settings. It does nothing until head tracking is
//! first switched on; then it installs the link (registry) and starts the
//! threads, and from there on hands each settings change to the tracker,
//! puts the displaced `TrackIR` link back when tracking is switched off, and
//! reinstalls it when it is switched on again. Demo, screenshot and licence
//! preview runs never call it, so they never open a camera or touch the
//! registry.
//!
//! It also runs the settings page's calibration captures: the page asks for
//! one ([`HeadControl::calibrate`]), and each [`HeadControl::update`] moves
//! it on with the tracker's recent readings until it ends and writes its
//! thresholds into the settings — see `head::calibrate`. The eyes' dots work
//! the same way: each recorded dot refits the eyes' map (`head::gaze_fit`),
//! and a fit is written to the settings once there are enough dots for one,
//! so a calibration abandoned half-way keeps the last complete one.
//!
//! And it holds the eye recording's switch (`head::eye_record`): on by
//! default while the eyes' reading is being tuned ([`RECORD_EYES_BY_DEFAULT`];
//! the shipping default is off), off once the driver turns it off on the
//! Check step, into a folder of their choosing with
//! `--head-record-eyes=<dir>`; for this session only, never saved. While it
//! is on, each dot capture's frames go to the tracker's recorder labelled
//! with the dot.

use std::path::PathBuf;
use std::time::Instant;

use super::calibrate::{Calibration, Request};
use super::gaze_fit::{self, Check, Dots};
use super::{HeadHandle, Options, RecordDot, RecordState, Summary, link};
use crate::config::{GazeTarget, HeadConfig};
use crate::ui::settings::HeadPage;

/// Whether *Follow the dot* records the eyes unless the driver says not to.
///
/// On for the third pass's tuning (2026-10-11): the reading frame is being
/// chosen on Flynn's own recordings, and the Check step says plainly that
/// the crops are being saved and where. **The shipping default is off**:
/// set this back to `false` once the reading is settled.
pub const RECORD_EYES_BY_DEFAULT: bool = true;

/// The folder the Check step's switch records into, under the settings'
/// own (`%APPDATA%\race`): a session folder is made inside it each time.
fn default_record_dir() -> PathBuf {
    let settings = crate::config::config_path();
    settings.parent().map_or_else(|| PathBuf::from("eye-recordings"), |folder| folder.join("eye-recordings"))
}

/// Head tracking as the app sees it.
#[derive(Debug, Default)]
pub struct HeadControl {
    /// The threads, once started; they live for the process.
    handle: Option<HeadHandle>,
    /// The settings last handed over, so each change is handed over once.
    sent: Option<HeadConfig>,
    /// The link as of the last install, repair or release.
    link: link::LinkReport,
    /// The link went in while the sim was running, which read the registry
    /// at its own start: it needs restarting to load the DLL.
    restart_sim: bool,
    /// Whether the settings page's preview was last asked for.
    preview_wanted: bool,
    /// The calibration capture under way, the looks captured so far and
    /// the last result, for the settings page.
    calibration: Calibration,
    /// The eyes' calibration dots recorded this session, and the capture
    /// under way.
    dots: Dots,
    /// The last fit's leave-one-out check, for the setup assistant's Check
    /// step.
    eyes_check: Option<Check>,
    /// Whether the settings page wants the eyes read whatever the settings
    /// say: the setup assistant is open.
    eyes_wanted: bool,
    /// The eye recording's switch as the driver last set it this session;
    /// `None` is [`RECORD_EYES_BY_DEFAULT`].
    record_on: Option<bool>,
    /// The folder `--head-record-eyes` named, which the recording goes to
    /// instead of the default.
    record_dir_asked: Option<PathBuf>,
    /// The recording as last handed to the tracker.
    record_sent: RecordState,
}

impl HeadControl {
    /// Brings head tracking in line with `config`.
    ///
    /// Returns whether `config` itself changed — the remembered `TrackIR`
    /// link, or thresholds a calibration capture just set — and so needs
    /// saving. `sim_process` is the sim's executable name, for "is it
    /// running".
    pub fn update(&mut self, config: &mut HeadConfig, sim_process: &str) -> bool {
        let calibrated = self.advance_calibration(config) | self.advance_dots(config);
        self.hand_over_recording();
        if self.sent.as_ref() == Some(&*config) {
            return calibrated;
        }
        let was_enabled = self.sent.as_ref().is_some_and(|sent| sent.enabled);
        let mut changed = calibrated;
        if config.enabled && !was_enabled {
            changed |= self.install(config, sim_process);
        }
        if !config.enabled && was_enabled {
            let before = config.previous_npclient_path.clone();
            self.link = link::release(&mut config.previous_npclient_path);
            self.restart_sim = false;
            changed |= config.previous_npclient_path != before;
        }
        if let Some(handle) = &self.handle {
            handle.set_config(config);
        } else if config.enabled {
            let options =
                Options { write_link: true, sim_process: sim_process.to_owned(), eyes: false, compare: false };
            let handle = HeadHandle::spawn(config, options);
            // The preview, the assistant's eyes and the recording may have
            // been asked for before head tracking was on.
            handle.want_preview(self.preview_wanted);
            handle.want_eyes(self.eyes_wanted);
            handle.set_recording(&self.record_sent);
            self.handle = Some(handle);
        }
        self.sent = Some(config.clone());
        changed
    }

    /// Re-points the registry at this overlay — the settings page's
    /// **Repair link**. Returns whether `config` needs saving.
    pub fn repair(&mut self, config: &mut HeadConfig, sim_process: &str) -> bool {
        config.enabled && self.install(config, sim_process)
    }

    /// Recentres, if head tracking is running.
    pub fn recentre(&self) {
        if let Some(handle) = &self.handle {
            handle.recentre();
        }
    }

    /// Acts on the settings page's calibration `request` at `now`. Returns
    /// whether `config` changed (a reset) and so needs saving; a capture's
    /// own result arrives through [`Self::update`] when it ends.
    pub fn calibrate(&mut self, request: Request, config: &mut HeadConfig, now: Instant) -> bool {
        match request {
            Request::Start(capture) => {
                self.calibration.start(capture, now);
                false
            }
            Request::Widen(capture) => {
                self.calibration.widen(capture, now);
                false
            }
            Request::Forget => {
                self.calibration.forget();
                false
            }
            Request::Cancel => {
                self.calibration.cancel();
                false
            }
            Request::Reset => {
                self.calibration.reset(config);
                true
            }
            Request::Dot { index, afresh } => {
                if afresh {
                    self.dots.forget();
                    self.eyes_check = None;
                }
                self.dots.start(index, now);
                false
            }
            Request::CancelDot => {
                self.dots.cancel();
                false
            }
            Request::Refit => {
                let saved = config.gaze.samples.clone();
                self.refit(config, saved)
            }
            Request::RecordEyes(on) => {
                self.record_on = Some(on);
                self.hand_over_recording();
                false
            }
        }
    }

    /// Starts the session with the eye recording on, into `dir` —
    /// `--head-record-eyes=<dir>`.
    pub fn record_eyes_into(&mut self, dir: PathBuf) {
        self.record_dir_asked = Some(dir);
        self.record_on = Some(true);
    }

    /// The folder the eye recording goes to while it is on; `None` while it
    /// is off.
    fn record_dir(&self) -> Option<PathBuf> {
        self.record_on
            .unwrap_or(RECORD_EYES_BY_DEFAULT)
            .then(|| self.record_dir_asked.clone().unwrap_or_else(default_record_dir))
    }

    /// Tells the tracker what to record: the folder while the switch is on,
    /// and the dot capture under way.
    fn hand_over_recording(&mut self) {
        let dot = self.dots.running().and_then(|running| {
            let dot = gaze_fit::DOTS.get(running.index)?;
            Some(RecordDot { capture: running.serial, index: running.index, at: dot.at, since: running.since })
        });
        let dir = self.record_dir();
        let state = RecordState { dot: dot.filter(|_| dir.is_some()), dir };
        if state != self.record_sent {
            if let Some(handle) = &self.handle {
                handle.set_recording(&state);
            }
            self.record_sent = state;
        }
    }

    /// Asks for the eyes to be read whatever the settings say — while the
    /// setup assistant is open — or stops asking.
    pub fn set_eyes_wanted(&mut self, wanted: bool) {
        if wanted != self.eyes_wanted {
            self.eyes_wanted = wanted;
            if let Some(handle) = &self.handle {
                handle.want_eyes(wanted);
            }
        }
    }

    /// The calibration dot being captured, where it sits on the screen, and
    /// its stage — the app draws it on the overlay for the driver to follow.
    pub fn running_dot(&self) -> Option<(crate::head::gaze::ScreenPoint, gaze_fit::DotStage)> {
        let (index, stage) = self.dots.view(Instant::now()).running?;
        gaze_fit::DOTS.get(index).map(|dot| (dot.at, stage))
    }

    /// Passes on the sim's word that the car is on a straight, for the eyes'
    /// re-zero.
    pub fn set_straight(&self, straight: bool) {
        if let Some(handle) = &self.handle {
            handle.set_straight(straight);
        }
    }

    /// What the status chip needs; `None` before head tracking has started.
    pub fn summary(&self) -> Option<Summary> {
        self.handle.as_ref().map(HeadHandle::summary)
    }

    /// Whether the registry points at the DLL beside this exe.
    pub fn link_ready(&self) -> bool {
        self.link.is_ready()
    }

    /// Turns the settings page's preview on or off.
    pub fn set_preview_wanted(&mut self, wanted: bool) {
        if wanted != self.preview_wanted {
            self.preview_wanted = wanted;
            if let Some(handle) = &self.handle {
                handle.want_preview(wanted);
            }
        }
    }

    /// Everything the Head Tracking settings page shows.
    pub fn page(&mut self) -> HeadPage {
        let status = self.handle.as_ref().map(HeadHandle::status);
        let sim_running = status.as_ref().and_then(|status| status.sim_running);
        // Once the sim has been seen closed, the restart has happened (or
        // will, on its next start): the message no longer applies.
        if sim_running == Some(false) {
            self.restart_sim = false;
        }
        HeadPage {
            preview: self.handle.as_ref().and_then(HeadHandle::preview),
            status,
            link: self.link.clone(),
            sim_running: sim_running.unwrap_or(false),
            restart_sim: self.restart_sim,
            calibration: self.calibration.view(Instant::now()),
            dots: self.dots.view(Instant::now()),
            eyes_check: self.eyes_check.clone(),
            recording: self.record_dir().map(|dir| {
                let session = self.handle.as_ref().and_then(|handle| handle.status().recording);
                session.unwrap_or(dir)
            }),
        }
    }

    /// Moves a dot capture on, if one is under way; a recorded dot refits
    /// the eyes. Returns whether `config` changed.
    fn advance_dots(&mut self, config: &mut HeadConfig) -> bool {
        let Some(since) = self.dots.wanted_since() else {
            return false;
        };
        if !config.enabled {
            self.dots.cancel();
            return false;
        }
        let samples = self.handle.as_ref().map_or_else(Vec::new, |handle| handle.samples_since(since));
        if !self.dots.advance(Instant::now(), &samples) {
            return false;
        }
        let recorded = self.dots.targets();
        self.refit(config, recorded)
    }

    /// Fits the eyes on `targets`, writing the fit and the dots it came from
    /// into `config` if there are enough for one; fewer leave the fit in
    /// force alone. Returns whether `config` changed.
    fn refit(&mut self, config: &mut HeadConfig, targets: Vec<GazeTarget>) -> bool {
        let Some((fit, check)) = gaze_fit::fit_checked(&targets, gaze_fit::LIVE_FEATURES) else {
            return false;
        };
        self.eyes_check = Some(check);
        config.gaze.fit = Some(fit);
        config.gaze.samples = targets;
        true
    }

    /// Moves a calibration capture on, if one is under way, with what the
    /// tracker has seen since it needs. Returns whether `config` changed.
    fn advance_calibration(&mut self, config: &mut HeadConfig) -> bool {
        let Some(since) = self.calibration.wanted_since() else {
            return false;
        };
        // Before the threads exist there is nothing to measure; the capture
        // then ends as one that never saw a face.
        let samples = self.handle.as_ref().map_or_else(Vec::new, |handle| handle.samples_since(since));
        self.calibration.advance(Instant::now(), &samples, config)
    }

    /// Installs (or verifies) the link, noting whether the sim needs a
    /// restart to see it. Returns whether `config` changed.
    fn install(&mut self, config: &mut HeadConfig, sim_process: &str) -> bool {
        let before = config.previous_npclient_path.clone();
        self.link = link::ensure(&mut config.previous_npclient_path);
        // One process scan, only when the link changes — rare, and the
        // answer decides the message the driver needs.
        self.restart_sim = self.link.installed_now && crate::focus::is_process_running(sim_process);
        config.previous_npclient_path != before
    }
}
