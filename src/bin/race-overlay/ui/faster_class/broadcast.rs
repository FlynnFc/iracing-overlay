//! Compact broadcast traffic alert, sharing the normal alarm and distance axis.

use super::{
    Approaching, Color32, Level, Metrics, Rect, Thresholds, Ui, approach_bar, arrival_text, faster_class, paint_text,
    state_word, text_secondary, theme,
};
use crate::ui::broadcast as skin;

#[expect(clippy::too_many_arguments, reason = "the alarm supplies the same subject, level and distance axis as Normal")]
pub(super) fn draw(
    ui: &mut Ui,
    metrics: Metrics,
    cars: &[Approaching],
    subject: usize,
    level: Level,
    urgency: Color32,
    thresholds: Thresholds,
    preview: bool,
    others: usize,
) {
    let car = &cars[subject];
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        let (rect, _) = ui.allocate_exact_size(metrics.vec2(360.0, 161.0), egui::Sense::hover());
        ui.painter().rect_filled(rect, 0.0, theme::colours().panel);
        let head = Rect::from_min_size(rect.min, metrics.vec2(360.0, 32.0));
        skin::heading(ui, metrics, head, "FASTER CLASS", "");
        paint_text(
            ui,
            head.right_center() - metrics.vec2(12.0, 0.0),
            egui::Align2::RIGHT_CENTER,
            skin::label(state_word(level), metrics.px(17.0)).color(urgency),
        );

        let row = Rect::from_min_size(head.left_bottom(), metrics.vec2(360.0, 35.0));
        skin::strip(ui, row, false, false);
        let tag = Rect::from_min_size(row.min, metrics.vec2(72.0, 35.0));
        let class = skin::class_colour(&car.car_class_short_name, &car.car_class_color);
        ui.painter().rect_filled(tag, 0.0, class);
        paint_text(
            ui,
            tag.center(),
            egui::Align2::CENTER_CENTER,
            skin::label(skin::class_name(&car.car_class_short_name), metrics.px(17.0)).color(skin::class_ink(class)),
        );
        let number = Rect::from_min_size(tag.right_top(), metrics.vec2(48.0, 35.0));
        if skin::retro() {
            ui.painter().rect_filled(number.shrink2(metrics.vec2(2.0, 2.0)), 0.0, skin::accent());
        }
        paint_text(
            ui,
            number.center(),
            egui::Align2::CENTER_CENTER,
            skin::label(car.car_number.as_ref(), metrics.px(20.0)).color(if skin::retro() {
                Color32::BLACK
            } else {
                Color32::WHITE
            }),
        );
        let name_width = row.right() - number.right() - metrics.px(if others > 0 { 48.0 } else { 14.0 });
        let name = crate::ui::elide_to_width(ui, &car.driver_name.to_uppercase(), name_width, |text| {
            skin::label(text, metrics.px(16.0)).color(Color32::WHITE)
        });
        paint_text(ui, number.right_center() + metrics.vec2(8.0, 0.0), egui::Align2::LEFT_CENTER, name);
        if others > 0 {
            paint_text(
                ui,
                row.right_center() - metrics.vec2(10.0, 0.0),
                egui::Align2::RIGHT_CENTER,
                skin::label(format!("+{others}"), metrics.px(15.0)).color(skin::accent()),
            );
        }

        let middle = Rect::from_min_size(row.left_bottom(), metrics.vec2(360.0, 62.0));
        ui.painter().rect_filled(Rect::from_min_size(middle.min, metrics.vec2(4.0, 62.0)), 0.0, urgency);
        paint_text(
            ui,
            middle.left_center() + metrics.vec2(14.0, -1.0),
            egui::Align2::LEFT_CENTER,
            skin::label(format!("{:.1} S", car.behind_secs.max(0.0)), metrics.px(35.0)).color(if skin::retro() {
                skin::accent()
            } else {
                Color32::WHITE
            }),
        );
        let at = egui::pos2(middle.left() + metrics.px(158.0), middle.center().y);
        paint_text(
            ui,
            at - metrics.vec2(0.0, 10.0),
            egui::Align2::LEFT_CENTER,
            skin::label(if level == Level::Passing { "ALONGSIDE" } else { "APPROACHING" }, metrics.px(16.0))
                .color(urgency),
        );
        if let Some(arrival) = faster_class::arrival_secs(car.behind_secs, car.closing_rate) {
            paint_text(
                ui,
                at + metrics.vec2(0.0, 11.0),
                egui::Align2::LEFT_CENTER,
                skin::label(arrival_text(arrival), metrics.px(12.0)).color(text_secondary()),
            );
        }
        let track = Rect::from_min_size(rect.left_bottom() + metrics.vec2(14.0, -21.0), metrics.vec2(332.0, 10.0));
        approach_bar(ui, metrics, track, cars, subject, thresholds, preview);
    });
}
