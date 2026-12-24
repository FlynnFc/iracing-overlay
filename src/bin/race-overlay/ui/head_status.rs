// Rust guideline compliant 2026-02-16

//! Head tracking's status chip: `HEAD`, and what the view is doing.
//!
//! One straight-edged block — a card with a small solid square in the
//! state's colour and the state word beside it, no slant anywhere. The word is
//! the attention state while all is well (`TRACKING`, `HOLD`, `DRINK` in
//! amber, `AWAY`) and the most urgent problem otherwise: `NO CAMERA`, then
//! `NO LINK`, then `SIM NOT POLLING`. It is shown only while head tracking is
//! on and the chip is switched on (see `crate::config::HeadConfig`), so a
//! driver who never uses head tracking never sees it.

use egui::{Color32, Ui};

use super::{ALERT, BLOCK_ROUNDING, CAUTION, Metrics, PANEL_BG, SIGNAL, card_frame, card_rounding, margin, readout};
use crate::head::Summary;
use crate::head::state::Attention;

/// The chip's label size, in design pixels.
const LABEL_SIZE: f32 = 13.0;

/// The state word's size, in design pixels.
const WORD_SIZE: f32 = 15.0;

/// The state square's side, in design pixels.
const SQUARE: f32 = 10.0;

/// What the chip says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Chip {
    /// All is well: the attention state.
    State(Attention),
    /// The camera is missing, blocked or failing.
    NoCamera,
    /// The registry does not point at the DLL, or the shared memory failed.
    NoLink,
    /// Everything is in place but the sim is not reading it.
    SimNotPolling,
}

impl Chip {
    /// The chip's word.
    pub fn word(self) -> &'static str {
        match self {
            Self::State(attention) => attention.word(),
            Self::NoCamera => "NO CAMERA",
            Self::NoLink => "NO LINK",
            Self::SimNotPolling => "SIM NOT POLLING",
        }
    }

    /// The word's colour: green tracking, amber drinking, quiet while holding
    /// or away, red for a problem.
    fn colour(self) -> Color32 {
        match self {
            Self::State(Attention::Tracking) => SIGNAL,
            Self::State(Attention::Drink) => CAUTION,
            Self::State(Attention::Hold | Attention::Away) => super::text_secondary(),
            Self::NoCamera | Self::NoLink | Self::SimNotPolling => ALERT,
        }
    }
}

/// What the chip should say, most urgent problem first.
///
/// `summary` is `None` before head tracking has started; `link_ready` is
/// whether the registry points at the DLL beside the exe. "Not polling" needs
/// a measured rate of zero — no rate yet is not a problem yet.
pub fn chip_for(summary: Option<&Summary>, link_ready: bool) -> Chip {
    let Some(summary) = summary else {
        return Chip::State(Attention::Away);
    };
    if summary.camera_missing {
        return Chip::NoCamera;
    }
    if !link_ready || summary.link_failed {
        return Chip::NoLink;
    }
    if summary.polls_per_second.is_some_and(|rate| rate <= 0.0) {
        return Chip::SimNotPolling;
    }
    Chip::State(summary.attention)
}

/// Draws the chip at `scale`.
pub fn draw(ui: &mut Ui, chip: Chip, scale: f32) {
    let metrics = Metrics::new(scale);
    card_frame(metrics, PANEL_BG, margin(metrics, 12.0, 7.0), card_rounding(metrics)).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = metrics.px(8.0);
            ui.label(readout("HEAD", metrics.px(LABEL_SIZE)).color(super::text_tertiary()));
            let (square, _) = ui.allocate_exact_size(metrics.vec2(SQUARE, SQUARE), egui::Sense::hover());
            ui.painter().rect_filled(square, metrics.px(BLOCK_ROUNDING), chip.colour());
            ui.label(readout(chip.word(), metrics.px(WORD_SIZE)).color(chip.colour()));
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(attention: Attention) -> Summary {
        Summary { attention, polls_per_second: Some(60.0), ..Summary::default() }
    }

    #[test]
    fn a_problem_outranks_the_state() {
        let missing = Summary { camera_missing: true, ..summary(Attention::Tracking) };
        assert_eq!(chip_for(Some(&missing), false), Chip::NoCamera, "no camera first");
        assert_eq!(chip_for(Some(&summary(Attention::Tracking)), false), Chip::NoLink);
        let silent = Summary { polls_per_second: Some(0.0), ..summary(Attention::Tracking) };
        assert_eq!(chip_for(Some(&silent), true), Chip::SimNotPolling);
    }

    #[test]
    fn with_nothing_wrong_the_chip_names_the_state() {
        assert_eq!(chip_for(Some(&summary(Attention::Drink)), true).word(), "DRINK");
        let unmeasured = Summary { polls_per_second: None, ..summary(Attention::Hold) };
        assert_eq!(chip_for(Some(&unmeasured), true), Chip::State(Attention::Hold), "no rate yet is not silence");
        assert_eq!(chip_for(None, true), Chip::State(Attention::Away));
    }

    #[test]
    fn drink_is_amber_and_problems_are_red() {
        assert_eq!(Chip::State(Attention::Drink).colour(), CAUTION);
        assert_eq!(Chip::NoLink.colour(), ALERT);
    }
}
