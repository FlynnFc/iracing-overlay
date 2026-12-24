// Rust guideline compliant 2026-02-16

//! Show where I'm looking: the eyes' estimate, drawn on the overlay.
//!
//! Flynn, 2026-10-10: "allow a setting to draw something on the overlay
//! mapping to where it thinks I'm looking so I can give feedback / tune."
//! The overlay already covers the screen and passes every click through, so
//! this is one painter on a foreground layer, never a panel:
//!
//! - a faint **ring** at the raw, per-frame estimate — the noise, as it is;
//! - a solid **dot** at the fixation, what the lean follows, with a **trail**
//!   of the last 300 ms of fixations fading behind it;
//! - a small **cross** (two straight bars) where the head itself points, so
//!   "is that the eyes or the head?" is answered by looking.
//!
//! The dot and the trail turn to the caution colour while the eyes are
//! judged off the screen, held at its edge so they stay in view. The eye
//! marks vanish while either eye is not seen; nothing at all is drawn while
//! the attention state is Drink or Away, or no face is tracked. Colours
//! come from the theme. Off by default (`crate::config::GazeConfig::marker`)
//! — and drawing changes nothing the sim sees.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use egui::{Color32, Painter, Pos2, Rect, Stroke, pos2, vec2};

use crate::head::Summary;
use crate::head::gaze::{self, ScreenPoint};
use crate::head::state::Attention;

/// How much of the fixations' past the trail shows.
const TRAIL: Duration = Duration::from_millis(300);

/// The ring's radius at 1080 lines, in pixels: wide enough to read the noise
/// inside it at a glance from the seat.
const RING_RADIUS: f32 = 18.0;

/// The fixation dot's radius at 1080 lines.
const DOT_RADIUS: f32 = 7.0;

/// The head cross's half-length and thickness at 1080 lines.
const CROSS_ARM: f32 = 11.0;
const CROSS_BAR: f32 = 2.0;

/// The screen height the sizes above are drawn for.
const DESIGN_HEIGHT: f32 = 1080.0;

/// How far inside the screen's edge a mark off the screen is held, at 1080
/// lines: its own radius and a little air.
const EDGE_INSET: f32 = 12.0;

/// The marker between frames: the fixations' recent past.
#[derive(Debug, Default)]
pub struct Marker {
    trail: VecDeque<(Instant, ScreenPoint)>,
}

/// What one frame draws, worked out from the tracker's summary.
#[derive(Debug, Clone, PartialEq)]
pub struct Marks {
    /// The raw estimate: the ring.
    pub raw: Option<ScreenPoint>,
    /// The fixation: the dot.
    pub fixation: Option<ScreenPoint>,
    /// Earlier fixations, oldest first, each with how faded it is (1 fresh,
    /// 0 gone).
    pub trail: Vec<(ScreenPoint, f32)>,
    /// Where the head points: the cross.
    pub head: Option<ScreenPoint>,
    /// The eyes are judged off the screen.
    pub off_screen: bool,
}

impl Marker {
    /// What to draw at `now` for `summary`; `None` draws nothing — no face
    /// tracked, or the attention state is Drink or Away.
    pub fn marks(&mut self, summary: Option<&Summary>, now: Instant) -> Option<Marks> {
        while self.trail.front().is_some_and(|(at, _)| now.saturating_duration_since(*at) > TRAIL) {
            self.trail.pop_front();
        }
        let summary = summary.filter(|summary| summary.tracked)?;
        if matches!(summary.attention, Attention::Drink | Attention::Away) {
            self.trail.clear();
            return None;
        }
        let head = Some(gaze::head_point(&summary.centred));
        // An eye in is enough: the point is the eyes in, confidence-weighted.
        // A blink keeps the fixation (the eyes are not lost), not the ring.
        let seen = summary.gaze.filter(|frame| frame.point.is_some() || (frame.blink && frame.fixation.is_some()));
        let Some(frame) = seen else {
            self.trail.clear();
            return Some(Marks { raw: None, fixation: None, trail: Vec::new(), head, off_screen: false });
        };
        if let Some(fixation) = frame.fixation
            && self.trail.back().is_none_or(|(_, last)| !same_point(*last, fixation))
        {
            self.trail.push_back((now, fixation));
        }
        // The newest is the dot itself; the trail is everything before it.
        let earlier = self.trail.len().saturating_sub(1);
        let trail = self
            .trail
            .iter()
            .take(earlier)
            .map(|(at, point)| (*point, 1.0 - now.saturating_duration_since(*at).as_secs_f32() / TRAIL.as_secs_f32()))
            .collect();
        Some(Marks {
            raw: frame.point,
            fixation: frame.fixation,
            trail,
            head,
            off_screen: frame.on_screen == Some(false),
        })
    }
}

/// Where a screen point lands in `screen`: −1 to 1 left to right, top to
/// bottom 1 to −1, held `inset` inside the edges.
fn place(point: ScreenPoint, screen: Rect, inset: f32) -> Pos2 {
    let x = screen.left() + f32::midpoint(point[0], 1.0) * screen.width();
    let y = screen.top() + f32::midpoint(1.0, -point[1]) * screen.height();
    let inner = screen.shrink(inset);
    if inner.width() <= 0.0 || inner.height() <= 0.0 {
        return screen.center();
    }
    pos2(x.clamp(inner.left(), inner.right()), y.clamp(inner.top(), inner.bottom()))
}

/// Draws `marks` across `screen` with `painter`.
pub fn draw(painter: &Painter, screen: Rect, marks: &Marks) {
    let unit = (screen.height() / DESIGN_HEIGHT).max(0.25);
    let inset = EDGE_INSET * unit;
    let eyes = if marks.off_screen { crate::ui::theme::caution() } else { crate::ui::theme::signal() };
    if let Some(head) = marks.head {
        let at = place(head, screen, inset);
        let colour = crate::ui::text_secondary();
        let (arm, bar) = (CROSS_ARM * unit, CROSS_BAR * unit);
        painter.rect_filled(Rect::from_center_size(at, vec2(arm * 2.0, bar)), 0.0, colour);
        painter.rect_filled(Rect::from_center_size(at, vec2(bar, arm * 2.0)), 0.0, colour);
    }
    for (point, fresh) in &marks.trail {
        let radius = DOT_RADIUS * unit * (0.4 + 0.4 * fresh);
        painter.circle_filled(place(*point, screen, inset), radius, faded(eyes, 0.5 * fresh));
    }
    if let Some(raw) = marks.raw {
        let stroke = Stroke::new(1.5 * unit, faded(crate::ui::text_primary(), 0.55));
        painter.circle_stroke(place(raw, screen, inset), RING_RADIUS * unit, stroke);
    }
    if let Some(fixation) = marks.fixation {
        let at = place(fixation, screen, inset);
        painter.circle_filled(at, DOT_RADIUS * unit + unit, Color32::from_black_alpha(140));
        painter.circle_filled(at, DOT_RADIUS * unit, eyes);
    }
}

/// The setup assistant's calibration dot's ring radius at 1080 lines: a
/// target to find from the corner of the eye.
const DOT_RING_RADIUS: f32 = 26.0;

/// How far the dot's ring swells while the eyes find it: ±15 % at 1 Hz, as
/// the assistant's pictures pulse.
const DOT_PULSE: f32 = 0.15;

/// Draws the setup assistant's calibration dot at `at` across `screen`: a
/// pulsing ring while the eyes find it, filled and still while `holding`
/// (recording). `phase` is egui's clock, in seconds.
pub fn draw_dot(painter: &Painter, screen: Rect, at: ScreenPoint, holding: bool, phase: f64) {
    let unit = (screen.height() / DESIGN_HEIGHT).max(0.25);
    let radius = DOT_RING_RADIUS * unit;
    let centre = place(at, screen, radius + EDGE_INSET * unit);
    let ink = crate::ui::text_primary();
    if holding {
        painter.circle_filled(centre, radius, crate::ui::theme::signal());
        painter.circle_filled(centre, radius * 0.3, Color32::BLACK);
    } else {
        #[expect(clippy::cast_possible_truncation, reason = "a sine in [-1, 1]; f32 draws it exactly enough")]
        let swell = 1.0 + DOT_PULSE * (phase.fract() * std::f64::consts::TAU).sin() as f32;
        painter.circle_filled(centre, radius * swell + 2.0 * unit, Color32::from_black_alpha(160));
        painter.circle_stroke(centre, radius * swell, Stroke::new(3.0 * unit, ink));
        painter.circle_filled(centre, radius * 0.3, ink);
    }
}

/// Whether two points are the very same: a fixation held, not a new one.
fn same_point(a: ScreenPoint, b: ScreenPoint) -> bool {
    a.iter().zip(b).all(|(a, b)| a.to_bits() == b.to_bits())
}

/// `colour` at `share` of its opacity.
fn faded(colour: Color32, share: f32) -> Color32 {
    colour.gamma_multiply(share.clamp(0.0, 1.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::head::gaze::{EyeReading, GazeFrame};

    fn eye(conf: f32) -> EyeReading {
        EyeReading { open: 0.33, iris: 0.4, score: 0.95, openness: 1.0, conf, width_px: 75.0, ..EyeReading::default() }
    }

    fn summary(attention: Attention, on_screen: Option<bool>) -> Summary {
        Summary {
            attention,
            tracked: true,
            centred: [10.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            gaze: Some(GazeFrame {
                eyes: [Some(eye(0.9)), Some(eye(0.9))],
                point: Some([0.3, 0.1]),
                fixation: Some([0.25, 0.1]),
                on_screen,
                blink: false,
                moving: false,
                traces: [None, None],
            }),
            ..Summary::default()
        }
    }

    #[test]
    fn tracking_draws_ring_dot_and_cross() {
        let marks = Marker::default().marks(Some(&summary(Attention::Tracking, Some(true))), Instant::now());
        let marks = marks.expect("drawn while tracking");
        assert_eq!((marks.raw, marks.fixation, marks.off_screen), (Some([0.3, 0.1]), Some([0.25, 0.1]), false));
        let head = marks.head.expect("the head's aim");
        assert!(head[0] < -0.3, "the head turned 10° left points left of centre: {head:?}");
    }

    #[test]
    fn nothing_is_drawn_while_drinking_away_or_lost() {
        let mut marker = Marker::default();
        let now = Instant::now();
        assert!(marker.marks(Some(&summary(Attention::Drink, Some(true))), now).is_none());
        assert!(marker.marks(Some(&summary(Attention::Away, Some(false))), now).is_none());
        let lost = Summary { tracked: false, ..summary(Attention::Hold, None) };
        assert!(marker.marks(Some(&lost), now).is_none());
        assert!(marker.marks(None, now).is_none());
    }

    #[test]
    fn eyes_unseen_leave_only_the_head() {
        let mut lost = summary(Attention::Tracking, None);
        if let Some(frame) = lost.gaze.as_mut() {
            frame.eyes = [Some(eye(0.1)), None];
            frame.point = None;
        }
        let marks = Marker::default().marks(Some(&lost), Instant::now()).expect("the head still shows");
        assert!(marks.raw.is_none() && marks.fixation.is_none() && marks.trail.is_empty());
        assert!(marks.head.is_some());
    }

    #[test]
    fn a_blink_holds_the_dot_without_a_ring() {
        let mut blink = summary(Attention::Tracking, None);
        if let Some(frame) = blink.gaze.as_mut() {
            frame.point = None;
            frame.blink = true;
        }
        let marks = Marker::default().marks(Some(&blink), Instant::now()).expect("drawn");
        assert_eq!((marks.raw, marks.fixation), (None, Some([0.25, 0.1])));
    }

    #[test]
    fn off_the_screen_turns_the_dot_and_the_trail_fades_in_300_ms() {
        let mut marker = Marker::default();
        let start = Instant::now();
        let mut moving = summary(Attention::Tracking, Some(false));
        for (step, x) in [0.0_f32, 0.2, 0.4].into_iter().enumerate() {
            if let Some(frame) = moving.gaze.as_mut() {
                frame.fixation = Some([x, 0.0]);
            }
            let at = start + Duration::from_millis(100 * u64::try_from(step).unwrap_or(0));
            let marks = marker.marks(Some(&moving), at).expect("drawn");
            assert!(marks.off_screen);
            assert_eq!(marks.trail.len(), step, "every earlier fixation, the current one being the dot");
        }
        let later = marker.marks(Some(&moving), start + Duration::from_millis(550)).expect("drawn");
        assert!(later.trail.is_empty(), "older than 300 ms is gone: {:?}", later.trail);
    }

    #[test]
    fn points_land_on_the_screen_and_off_screen_ones_at_its_edge() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        assert_eq!(place([0.0, 0.0], screen, 12.0), pos2(960.0, 540.0));
        assert_eq!(place([-0.5, 0.5], screen, 12.0), pos2(480.0, 270.0), "y up is toward the top");
        assert_eq!(place([3.0, -4.0], screen, 12.0), pos2(1908.0, 1068.0), "held inside the edge");
    }
}
