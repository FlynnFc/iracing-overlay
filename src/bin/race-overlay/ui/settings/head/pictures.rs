// Rust guideline compliant 2026-02-16

//! The Head Tracking page's pictures, drawn with the painter: where to look,
//! the drink, and what the camera finds.
//!
//! No icons and no images: a monitor outline (a 16:9 rectangle on a thin
//! stand, the driver sitting below it), targets placed inside it, at its
//! edges or outside it, a bottle meeting a mouth, and the landmark dots on
//! black. Every edge is straight except the targets' rings, which are what
//! a target is. Everything is measured from the picture's own height in the
//! window's logical points, so the pictures scale with the window.
//!
//! A target the assistant is waiting on pulses — its ring ±15 % at 1 Hz —
//! and holds still, filled, once it is taken: green inside the screen,
//! amber outside it, the colours the Calibrate bars use for racing and
//! looking away. The eyes' calibration dots sit on the glass where they sit
//! on the real screen, so the picture is a map of the dots the driver is
//! following; on the Check step a dot can be clicked to redo it.

use egui::{Align2, Color32, FontId, Painter, Pos2, Rect, Shape, Stroke, Ui, pos2, vec2};

use super::super::{CONTROL_BG, EDGE, MUTED, TEXT, WINDOW_BG};
use crate::head::Preview;
use crate::head::gaze_fit::DOTS;
use crate::ui::{CAUTION, SIGNAL};

/// How far a waiting target's ring swells and shrinks: ±15 %.
const PULSE: f32 = 0.15;

/// The picture's ground: the same rounding as the page's cards.
const STAGE_ROUNDING: f32 = 10.0;

/// The monitor's glass, as a share of the picture's height. The rest is
/// room for the stand, a target below it and a margin.
const GLASS_SHARE: f32 = 0.58;

/// The glass's top edge, as a share of the picture's height.
const GLASS_TOP: f32 = 0.09;

/// A target ring's radius, as a share of the picture's height: big enough
/// to read as a place to look from a metre away.
const RING_SHARE: f32 = 0.058;

/// The dot inside a ring, as a share of the ring.
const DOT_SHARE: f32 = 0.3;

/// How far beside the screen the look-away target sits, as a share of the
/// glass's width: clearly outside, still inside the picture.
const BESIDE_SHARE: f32 = 0.32;

/// The display behind the glass: darker than the stage, so the screen
/// reads as a screen.
const GLASS: Color32 = Color32::from_rgb(11, 13, 16);

/// The bezel and stand: `MUTED` taken down a step, quieter than the targets.
const BEZEL: Color32 = Color32::from_rgb(104, 112, 125);

/// The horizon across the glass — straight ahead, in the sim.
const HORIZON: Color32 = Color32::from_rgb(44, 50, 59);

/// The dots picture's corner radius: the settings window's controls use 6.
const DOTS_ROUNDING: f32 = 6.0;

/// How much of the frame the status card shows around a face: twice the
/// face's height, so the whole head and a margin round it fit.
const CLOSE_FRAMING: f32 = 2.0;

/// Landmarks at or above this confidence are drawn green, below it amber —
/// the tracker keeps a face whose landmarks average half.
const CONFIDENT: f32 = 0.5;

/// A click this many ring radii from a target's centre is a click on it:
/// the ring is small, and a near miss should still count.
const CLICK_REACH: f32 = 1.6;

/// Where a target sits on the monitor picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Spot {
    /// The middle of the screen, on the horizon.
    Centre,
    /// Just inside the screen's left edge.
    LeftEdge,
    /// Just inside its right edge.
    RightEdge,
    /// Just inside its bottom edge: the wheel.
    BottomEdge,
    /// Outside the screen, to its right.
    Beside,
    /// Below the screen and its stand.
    Below,
    /// The eyes' calibration dot of this index in `head::gaze_fit::DOTS`,
    /// placed on the glass as it is on the real screen, the outermost just
    /// inside the bezel as the edge targets are.
    Dot(usize),
}

/// How a target is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Mark {
    /// Still to come in this step: a faint ring.
    Next,
    /// The look being asked for: a pulsing ring and its dot.
    Waiting,
    /// Captured: filled, still, in this colour.
    Taken(Color32),
    /// Captured in an earlier step, shown for reference: a small faint dot.
    Context,
}

/// One target on the monitor picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Target {
    pub spot: Spot,
    pub mark: Mark,
}

/// Where the drink step is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Sip {
    /// Not yet asked for: the bottle waits at a distance.
    Idle,
    /// Watching for a sip: the bottle moves to the mouth and back.
    Watching,
    /// A sip was detected: the bottle at the mouth, in green.
    Got,
    /// Nothing was detected: the bottle at a distance, in amber.
    Missed,
}

/// The monitor's parts, placed in a picture.
#[derive(Debug, Clone, Copy)]
struct Monitor {
    glass: Rect,
    neck: Rect,
    foot: Rect,
    ring: f32,
}

impl Monitor {
    /// The monitor centred in `stage`, sized from its height.
    fn in_stage(stage: Rect) -> Self {
        let unit = stage.height();
        let height = unit * GLASS_SHARE;
        let width = height * 16.0 / 9.0;
        let glass = Rect::from_min_size(
            pos2(stage.center().x - width / 2.0, stage.top() + unit * GLASS_TOP),
            vec2(width, height),
        );
        let neck =
            Rect::from_min_size(pos2(glass.center().x - unit * 0.016, glass.bottom()), vec2(unit * 0.032, unit * 0.06));
        let foot = Rect::from_center_size(pos2(glass.center().x, neck.bottom() + 1.5), vec2(width * 0.3, 3.0));
        Self { glass, neck, foot, ring: unit * RING_SHARE }
    }

    /// Where `spot` is: edges are inset by a ring and a margin so a target
    /// sits wholly on the glass.
    fn at(&self, spot: Spot) -> Pos2 {
        let (glass, inset) = (self.glass, self.ring + 6.0);
        match spot {
            Spot::Centre => glass.center(),
            Spot::LeftEdge => pos2(glass.left() + inset, glass.center().y),
            Spot::RightEdge => pos2(glass.right() - inset, glass.center().y),
            Spot::BottomEdge => pos2(glass.center().x, glass.bottom() - inset),
            Spot::Beside => pos2(glass.right() + glass.width() * BESIDE_SHARE, glass.center().y),
            Spot::Below => pos2(glass.center().x, self.foot.bottom() + self.ring + 8.0),
            // Where the dot is on the real screen: 0.6 of the way out sits 0.6
            // of the way out here too, not at the glass's edge.
            Spot::Dot(index) => {
                let [x, y] = DOTS.get(index).map_or([0.0, 0.0], |dot| dot.at);
                pos2(
                    glass.center().x + x * (glass.width() / 2.0 - inset),
                    glass.center().y - y * (glass.height() / 2.0 - inset),
                )
            }
        }
    }
}

/// The monitor, its horizon and `targets`, in a picture `height` points
/// tall and as wide as the page.
pub(super) fn screen(ui: &mut Ui, height: f32, targets: &[Target]) {
    let (stage, painter) = stage(ui, height);
    draw_screen(ui, &painter, stage, targets);
}

/// [`screen`], with each target a button: returns the index in `targets`
/// of the one clicked this frame.
pub(super) fn clickable_screen(ui: &mut Ui, height: f32, targets: &[Target]) -> Option<usize> {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), height), egui::Sense::click());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, STAGE_ROUNDING, WINDOW_BG);
    draw_screen(ui, &painter, rect, targets);
    let monitor = Monitor::in_stage(rect);
    let near = |pointer: Pos2| {
        targets.iter().position(|target| monitor.at(target.spot).distance(pointer) <= monitor.ring * CLICK_REACH)
    };
    let hovered = response.hover_pos().and_then(near);
    let response = if hovered.is_some() { response.on_hover_cursor(egui::CursorIcon::PointingHand) } else { response };
    response.clicked().then(|| response.interact_pointer_pos().and_then(near)).flatten()
}

/// The monitor and `targets` inside `stage`.
fn draw_screen(ui: &Ui, painter: &Painter, stage: Rect, targets: &[Target]) {
    let monitor = Monitor::in_stage(stage);
    let glass = monitor.glass;
    painter.rect_filled(glass, 4.0, GLASS);
    painter.rect_stroke(glass, 4.0, Stroke::new(1.5, BEZEL));
    let horizon = glass.center().y;
    painter.line_segment(
        [pos2(glass.left() + 2.0, horizon), pos2(glass.right() - 2.0, horizon)],
        Stroke::new(1.0, HORIZON),
    );
    painter.rect_filled(monitor.neck, 0.0, BEZEL);
    painter.rect_filled(monitor.foot, 1.0, BEZEL);
    let swell = 1.0 + PULSE * wave(ui);
    for target in targets {
        draw_target(painter, monitor.at(target.spot), monitor.ring, target.mark, swell);
    }
}

/// A head in profile and a bottle meeting its mouth, for the drink step.
///
/// The bottle is held level, neck to the mouth, so the glyph needs no
/// slanted line; while the assistant watches, it moves in and out once a
/// second.
pub(super) fn drink(ui: &mut Ui, height: f32, sip: Sip) {
    let (stage, painter) = stage(ui, height);
    // Proportions drawn at 190 points tall, then scaled with the picture.
    let unit = stage.height() / 190.0;
    let (head_width, head_height, nose) = (62.0 * unit, 96.0 * unit, 9.0 * unit);
    let far = 34.0 * unit;
    let bottle = vec2(7.0 + 12.0 + 78.0, 30.0) * unit;
    let group = head_width + nose + far + bottle.x;
    let left = stage.center().x - group / 2.0;
    let top = stage.center().y - head_height / 2.0 - 8.0 * unit;
    let right = left + head_width;
    let (nose_top, nose_bottom) = (top + head_height * 0.42, top + head_height * 0.58);
    let profile = vec![
        pos2(left, top),
        pos2(right, top),
        pos2(right, nose_top),
        pos2(right + nose, nose_top),
        pos2(right + nose, nose_bottom),
        pos2(right, nose_bottom),
        pos2(right, top + head_height),
        pos2(left, top + head_height),
    ];
    painter.add(Shape::closed_line(profile, Stroke::new(1.5, BEZEL)));
    let neck_left = left + head_width * 0.22;
    let neck_right = left + head_width * 0.64;
    let neck_bottom = top + head_height + 20.0 * unit;
    for x in [neck_left, neck_right] {
        painter.line_segment([pos2(x, top + head_height), pos2(x, neck_bottom)], Stroke::new(1.5, BEZEL));
    }
    let eye = Rect::from_center_size(pos2(left + head_width * 0.68, top + head_height * 0.3), vec2(6.0, 6.0) * unit);
    painter.rect_filled(eye, 1.0, BEZEL);
    let mouth_y = top + head_height * 0.74;
    painter.line_segment([pos2(right - 12.0 * unit, mouth_y), pos2(right, mouth_y)], Stroke::new(1.5, BEZEL));
    let gap = match sip {
        Sip::Idle | Sip::Missed => far,
        Sip::Watching => (4.0 + 26.0 * (0.5 + 0.5 * wave(ui))) * unit,
        Sip::Got => 2.0 * unit,
    };
    let colour = match sip {
        Sip::Idle | Sip::Watching => TEXT,
        Sip::Got => SIGNAL,
        Sip::Missed => CAUTION,
    };
    let cap = Rect::from_min_size(pos2(right + gap, mouth_y - 5.0 * unit), vec2(7.0, 10.0) * unit);
    let neck = Rect::from_min_size(pos2(cap.right(), mouth_y - 7.0 * unit), vec2(12.0, 14.0) * unit);
    let body = Rect::from_min_size(pos2(neck.right(), mouth_y - bottle.y / 2.0), vec2(78.0 * unit, bottle.y));
    // Held level, the water lies along the bottle's lower side.
    let water = Rect::from_min_max(pos2(body.left() + 2.0, body.center().y + 2.0 * unit), body.max - vec2(2.0, 2.0));
    painter.rect_filled(body, 4.0 * unit, CONTROL_BG);
    painter.rect_filled(water, 2.0 * unit, colour.gamma_multiply(0.25));
    for (part, rounding) in [(body, 4.0 * unit), (neck, 1.0), (cap, 1.0)] {
        painter.rect_stroke(part, rounding, Stroke::new(1.5, colour));
    }
}

/// The landmark dots on black in a `size` rectangle, as the status card
/// shows them beside the status.
///
/// At this size the whole frame would make a face a few points across, so
/// the card shows the face close, [`CLOSE_FRAMING`] faces tall: the job here
/// is "it sees me", and the camera step shows where in the frame.
pub(super) fn dots(ui: &mut Ui, size: egui::Vec2, preview: Option<&Preview>, enabled: bool) {
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    paint_dots(&ui.painter_at(rect), rect, preview, enabled, true);
}

/// The dots large, centred in a picture `height` points tall: the camera
/// step's picture.
pub(super) fn camera(ui: &mut Ui, height: f32, preview: Option<&Preview>, enabled: bool) {
    let (stage, painter) = stage(ui, height);
    let inner = stage.height() - 20.0;
    let rect = Rect::from_center_size(stage.center(), vec2(inner * 4.0 / 3.0, inner));
    paint_dots(&painter, rect, preview, enabled, false);
}

/// The landmarks and face box of `preview` on black, fitted into `rect`:
/// the whole frame, or with `close` the face and the space around it.
///
/// Never the camera's picture — the tracker does not hand one over — and
/// mirrored, as a self-view is: lean left and the dots go left.
fn paint_dots(painter: &Painter, rect: Rect, preview: Option<&Preview>, enabled: bool, close: bool) {
    painter.rect_filled(rect, DOTS_ROUNDING, Color32::BLACK);
    painter.rect_stroke(rect, DOTS_ROUNDING, Stroke::new(1.0, EDGE));
    let note = |text: &str| {
        painter.text(rect.center(), Align2::CENTER_CENTER, text, FontId::proportional(12.0), MUTED);
    };
    if !enabled {
        note("Camera off");
        return;
    }
    let Some(preview) = preview.filter(|preview| preview.width > 0 && preview.height > 0) else {
        note("Waiting for the camera\u{2026}");
        return;
    };
    if preview.points.is_empty() && preview.face.is_none() {
        note("No face yet");
        return;
    }
    let frame = Rect::from_min_size(Pos2::ZERO, vec2(pixels(preview.width), pixels(preview.height)));
    let shown = match preview.face {
        Some(face) if close => around(face, frame, rect.aspect_ratio()),
        _ => frame,
    };
    let scale = (rect.width() / shown.width()).min(rect.height() / shown.height());
    let origin = rect.center() - shown.size() * scale / 2.0;
    let at = |x: f32, y: f32| pos2(origin.x + (shown.right() - x) * scale, origin.y + (y - shown.top()) * scale);
    if let Some([x, y, face_width, face_height]) = preview.face {
        let face = Rect::from_two_pos(at(x, y), at(x + face_width, y + face_height));
        painter.rect_stroke(face, 0.0, Stroke::new(1.0, Color32::from_gray(60)));
    }
    let radius = (2.5 * scale).clamp(1.2, 3.0);
    for [x, y, confidence] in &preview.points {
        let colour = if *confidence >= CONFIDENT { SIGNAL } else { CAUTION };
        painter.circle_filled(at(*x, *y), radius, colour);
    }
}

/// The part of `frame` to show around `face` (`[x, y, width, height]`) at
/// `aspect`, width over height: [`CLOSE_FRAMING`] faces tall, centred on
/// the face and kept inside the frame. A face with no height shows the
/// whole frame.
fn around(face: [f32; 4], frame: Rect, aspect: f32) -> Rect {
    let [x, y, width, height] = face;
    if !(height >= 1.0 && aspect > 0.0) {
        return frame;
    }
    let wanted = vec2(height * CLOSE_FRAMING * aspect, height * CLOSE_FRAMING);
    let size = wanted * (frame.width() / wanted.x).min(frame.height() / wanted.y).min(1.0);
    let centre = pos2(x + width / 2.0, y + height / 2.0);
    let min = (centre - size / 2.0).clamp(frame.min, frame.max - size);
    Rect::from_min_size(min, size)
}

/// The picture's ground, as wide as the page and `height` tall.
fn stage(ui: &mut Ui, height: f32) -> (Rect, Painter) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, STAGE_ROUNDING, WINDOW_BG);
    (rect, painter)
}

/// One target, at `at`, with a ring `ring` points across its radius;
/// `swell` scales a waiting ring.
fn draw_target(painter: &Painter, at: Pos2, ring: f32, mark: Mark, swell: f32) {
    match mark {
        Mark::Next => {
            painter.circle_stroke(at, ring, Stroke::new(1.0, MUTED.gamma_multiply(0.45)));
        }
        Mark::Waiting => {
            painter.circle_stroke(at, ring * swell, Stroke::new(2.0, TEXT));
            painter.circle_filled(at, ring * DOT_SHARE, TEXT);
        }
        Mark::Taken(colour) => {
            painter.circle_filled(at, ring, colour);
            painter.circle_filled(at, ring * DOT_SHARE, WINDOW_BG);
        }
        Mark::Context => {
            painter.circle_filled(at, ring * 0.45, MUTED.gamma_multiply(0.5));
        }
    }
}

/// A sine at 1 Hz on egui's clock, from −1 to 1: the pulse's phase.
#[expect(clippy::cast_possible_truncation, reason = "a sine in [-1, 1]; f32 draws it exactly enough")]
fn wave(ui: &Ui) -> f32 {
    let phase = ui.input(|input| input.time).fract() * std::f64::consts::TAU;
    phase.sin() as f32
}

/// A preview dimension as a float; previews are a few hundred pixels.
fn pixels(count: usize) -> f32 {
    f32::from(u16::try_from(count).unwrap_or(u16::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stage_of(height: f32) -> Rect {
        Rect::from_min_size(pos2(0.0, 0.0), vec2(680.0, height))
    }

    #[test]
    fn the_glass_is_sixteen_by_nine_and_inside_the_picture() {
        for height in [120.0, 190.0, 260.0] {
            let monitor = Monitor::in_stage(stage_of(height));
            let ratio = monitor.glass.width() / monitor.glass.height();
            assert!((ratio - 16.0 / 9.0).abs() < 1e-4, "{ratio}");
            assert!(stage_of(height).contains_rect(monitor.glass));
        }
    }

    #[test]
    fn a_close_view_frames_the_face_inside_the_picture() {
        let frame = Rect::from_min_size(Pos2::ZERO, vec2(320.0, 240.0));
        let centred = around([130.0, 90.0, 60.0, 60.0], frame, 4.0 / 3.0);
        assert!((centred.height() - 120.0).abs() < 1e-3 && (centred.width() - 160.0).abs() < 1e-3);
        assert!((centred.center() - pos2(160.0, 120.0)).length() < 1e-3, "centred on the face");
        let cornered = around([290.0, 0.0, 30.0, 40.0], frame, 4.0 / 3.0);
        assert!(frame.contains_rect(cornered), "kept inside the frame: {cornered:?}");
        let huge = around([0.0, 0.0, 300.0, 220.0], frame, 4.0 / 3.0);
        assert!(frame.contains_rect(huge) && (huge.height() - 240.0).abs() < 1e-3);
        assert_eq!(around([10.0, 10.0, 5.0, 0.0], frame, 4.0 / 3.0), frame);
    }

    #[test]
    fn every_calibration_dot_sits_wholly_on_the_glass_where_it_is_on_the_screen() {
        let monitor = Monitor::in_stage(stage_of(190.0));
        for index in 0..DOTS.len() {
            let at = monitor.at(Spot::Dot(index));
            let target = Rect::from_center_size(at, vec2(2.0, 2.0) * monitor.ring);
            assert!(monitor.glass.contains_rect(target), "dot {index} at {at:?}");
        }
        let centre = monitor.at(Spot::Dot(0));
        assert!((centre - monitor.glass.center()).length() < 1e-3);
        assert!(monitor.at(Spot::Dot(3)).y < monitor.glass.center().y, "a top corner is above the middle");
        // A side dot sits as far out as on the screen, well in from the edge.
        let side = monitor.at(Spot::Dot(2)).x - monitor.glass.center().x;
        let reach = monitor.glass.width() / 2.0 - (monitor.ring + 6.0);
        assert!((side / reach - DOTS[2].at[0]).abs() < 1e-3, "{side} of {reach}");
    }

    #[test]
    fn racing_targets_sit_on_the_glass_and_away_targets_off_it() {
        let stage = stage_of(190.0);
        let monitor = Monitor::in_stage(stage);
        for spot in [Spot::Centre, Spot::LeftEdge, Spot::RightEdge, Spot::BottomEdge] {
            let target = Rect::from_center_size(monitor.at(spot), vec2(2.0, 2.0) * monitor.ring);
            assert!(monitor.glass.contains_rect(target), "{spot:?} is on the screen");
        }
        for spot in [Spot::Beside, Spot::Below] {
            let target = Rect::from_center_size(monitor.at(spot), vec2(2.0, 2.0) * monitor.ring);
            assert!(!monitor.glass.intersects(target), "{spot:?} is off the screen");
            assert!(stage.contains_rect(target), "{spot:?} is still in the picture");
            assert!(!monitor.foot.intersects(target) && !monitor.neck.intersects(target), "{spot:?} clears the stand");
        }
    }
}
