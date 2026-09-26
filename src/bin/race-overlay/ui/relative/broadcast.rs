//! Broadcast rows retain the configured columns, relative window and row actions.

use super::{
    BADGE_WIDTH, BADGE_WIDTH_WITH_DELTA, BAR_X, CarSnapshot, Metrics, Rect, RelativeConfig, RichText, RowContext,
    TrackLocation, Ui, draw_irating_badge, elide_to_width, format_short_lap_time, gap_color, gap_text,
    paint_danger_mark, paint_numeric_text, paint_text, position_text, row_text_color, text_secondary, theme, tint,
};
use crate::config::RelativeColumn as Column;
use crate::ui::broadcast as skin;

pub(super) fn draw_row(ui: &mut Ui, metrics: Metrics, car: &CarSnapshot, context: RowContext<'_>) -> Rect {
    let RowContext { odd, class_name, show_flags, marked, config, .. } = context;
    let height = if skin::retro() { 36.0 } else { 44.0 };
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), metrics.px(height)), egui::Sense::hover());
    skin::strip(ui, rect, car.is_focus, odd);
    let in_pits = matches!(car.track_location, TrackLocation::InPitStall | TrackLocation::ApproachingPits);
    let mut order = config.ordered_columns();
    if !skin::retro() && order == Column::ALL {
        order = vec![
            Column::Position,
            Column::Manufacturer,
            Column::CarNumber,
            Column::Driver,
            Column::LapTime,
            Column::Rating,
            Column::Gap,
        ];
    }
    let columns: Vec<_> = order.into_iter().filter(|c| config.column_visible(*c)).collect();
    let width = |column| match column {
        Column::Position => 40.0,
        Column::CarNumber => 44.0,
        Column::Manufacturer => 43.0,
        Column::LapTime => 58.0,
        Column::Rating => {
            if car.irating_change_estimate.is_some() {
                BADGE_WIDTH_WITH_DELTA + 8.0
            } else {
                BADGE_WIDTH + 8.0
            }
        }
        Column::Gap => 76.0,
        Column::Driver => 0.0,
    };
    let fixed: f32 = columns.iter().map(|column| width(*column)).sum();
    let name_width = (rect.width() / metrics.px(1.0) - fixed).max(20.0);
    let mut x = rect.left();
    for column in columns {
        let w = metrics.px(if column == Column::Driver { name_width } else { width(column) });
        let cell = Rect::from_min_max(egui::pos2(x, rect.top()), egui::pos2(x + w, rect.bottom()));
        paint_cell(ui, metrics, cell, column, car, class_name, in_pits, show_flags, marked, config);
        x += w;
    }
    rect
}

#[expect(
    clippy::too_many_arguments,
    reason = "a column paints from the same driver and visibility context as the normal row"
)]
fn paint_cell(
    ui: &mut Ui,
    metrics: Metrics,
    cell: Rect,
    column: Column,
    car: &CarSnapshot,
    class_name: &str,
    in_pits: bool,
    show_flags: bool,
    marked: Option<crate::config::DangerLevel>,
    config: &RelativeConfig,
) {
    match column {
        Column::Position => {
            skin::position(ui, metrics, cell, &position_text(car), car.is_focus);
            let edge = Rect::from_min_max(cell.right_top() - metrics.vec2(2.0, 0.0), cell.right_bottom());
            ui.painter().rect_filled(edge, 0.0, skin::class_colour(class_name, &car.car_class_color));
            if let Some(level) = marked {
                let shifted = cell.translate(egui::vec2(cell.width() - metrics.px(BAR_X + 3.0), 0.0));
                paint_danger_mark(ui, metrics, shifted, cell.center().y, level);
            }
        }
        Column::CarNumber => paint_text(
            ui,
            cell.center(),
            egui::Align2::CENTER_CENTER,
            skin::label(car.car_number.as_ref(), metrics.px(if skin::retro() { 14.0 } else { 20.0 }))
                .color(text_secondary()),
        ),
        Column::Manufacturer => {
            if !skin::retro() {
                ui.painter().rect_filled(
                    cell.shrink2(metrics.vec2(2.0, 2.0)),
                    0.0,
                    skin::manufacturer_colour(&car.car_screen_name),
                );
            }
            super::super::logos::draw(
                ui,
                cell.shrink(metrics.px(6.0)),
                &car.car_screen_name,
                metrics.px(13.0),
                in_pits,
            );
        }
        Column::Driver => {
            let mut left = cell.left() + metrics.px(9.0);
            if show_flags {
                super::super::flags::draw(
                    ui,
                    Rect::from_center_size(
                        egui::pos2(left + metrics.px(9.0), cell.center().y),
                        metrics.vec2(18.0, 13.5),
                    ),
                    car.flair_id,
                    in_pits,
                );
                left += metrics.px(25.0);
            }
            if marked == Some(crate::config::DangerLevel::Severe) {
                ui.painter().rect_filled(cell, 0.0, tint(theme::alert(), 55));
            }
            let name = elide_to_width(
                ui,
                &car.driver_name.to_uppercase(),
                (cell.right() - left - metrics.px(5.0)).max(0.0),
                |text| {
                    skin::label(text, metrics.px(if skin::retro() { 16.0 } else { 19.0 }))
                        .color(row_text_color(car, in_pits))
                },
            );
            paint_text(ui, egui::pos2(left, cell.center().y), egui::Align2::LEFT_CENTER, name);
        }
        Column::LapTime => {
            let value = config.lap_metric.value(car.recent_laps).map_or_else(|| "—".to_owned(), format_short_lap_time);
            paint_text(
                ui,
                cell.center(),
                egui::Align2::CENTER_CENTER,
                RichText::new(value).monospace().size(metrics.px(14.0)).color(if skin::retro() {
                    skin::accent()
                } else {
                    text_secondary()
                }),
            );
        }
        Column::Rating => draw_irating_badge(ui, metrics, car, cell.right_center() - metrics.vec2(4.0, 0.0), in_pits),
        Column::Gap => paint_numeric_text(
            ui,
            cell.right_center() - metrics.vec2(9.0, 0.0),
            egui::Align2::RIGHT_CENTER,
            skin::label(gap_text(car), metrics.px(21.0)).color(gap_color(car, in_pits)),
        ),
    }
}
