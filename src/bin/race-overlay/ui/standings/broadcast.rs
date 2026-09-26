//! Broadcast standings reuse the same row plan, gap calculations and actions.

use super::{
    ClassSection, Color32, ColumnsSpec, ENDURANCE_WIDTH, GUTTER_GAP, GUTTER_WIDTH, Metrics, Rect, RichText, Rounding,
    Row, RowStyle, SUMMARY_HEIGHT, StandingsAction, StandingsClicks, StandingsEntry, StandingsGapMode, TopBarMeta, Ui,
    draw_gutter_row, draw_right_row, draw_right_top_bar, draw_strategy_line, draw_strategy_row, draw_strategy_top_bar,
    draw_team_strength, flags, format_irating, is_dimmed, logos, paint_text, stint_tooltip, team_strength_layout,
    text_secondary, text_tertiary, theme, timing_width,
};
use crate::ui::broadcast as skin;

fn row_height(row: &Row<'_>) -> f32 {
    match row {
        Row::ClassHeader(_) => 25.0,
        Row::Skip => 8.0,
        Row::Driver(_) => {
            if skin::retro() {
                34.0
            } else {
                42.0
            }
        }
    }
}

pub(super) fn draw(
    ui: &mut Ui,
    metrics: Metrics,
    rows: &[Row<'_>],
    meta: &TopBarMeta,
    spec: ColumnsSpec<'_>,
) -> Option<StandingsAction> {
    let width =
        spec.name_width + timing_width(spec.show_tyres) + if spec.show_endurance { ENDURANCE_WIDTH } else { 0.0 };
    let mut clicks = StandingsClicks::default();
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        ui.set_width(metrics.px(width + GUTTER_GAP + GUTTER_WIDTH));
        let (title, _) =
            ui.allocate_exact_size(metrics.vec2(width, if skin::retro() { 38.0 } else { 50.0 }), egui::Sense::hover());
        let title_text = format!("{} / CLASSIFICATION", meta.session_kind.label());
        let detail =
            meta.lap.as_ref().map_or_else(|| meta.clock_text(), |lap| format!("{}  /  LAP {lap}", meta.clock_text()));
        skin::heading(ui, metrics, title, &title_text, &detail);
        if spec.watching {
            let (watch, _) = ui.allocate_exact_size(metrics.vec2(width, 25.0), egui::Sense::hover());
            ui.painter().rect_filled(watch, 0.0, theme::colours().panel);
            let name = meta.spectating.as_deref().or(meta.team_mate.as_deref()).unwrap_or("Team car");
            paint_text(
                ui,
                watch.left_center() + metrics.vec2(10.0, 0.0),
                egui::Align2::LEFT_CENTER,
                skin::label(name, metrics.px(13.0)).color(text_secondary()),
            );
            let toggle = Rect::from_min_max(watch.right_top() - metrics.vec2(90.0, 0.0), watch.right_bottom());
            paint_text(
                ui,
                toggle.center(),
                egui::Align2::CENTER_CENTER,
                skin::label(if spec.spectator_full { "COMPACT" } else { "FULL FIELD" }, metrics.px(12.0))
                    .color(skin::accent()),
            );
            clicks.spectator_full = ui.interact(toggle, ui.id().with("broadcast-full"), egui::Sense::click()).clicked();
        }
        let (head, _) = ui.allocate_exact_size(metrics.vec2(width, 26.0), egui::Sense::hover());
        ui.painter().rect_filled(head, 0.0, theme::colours().panel);
        let (_, timing, strategy) = bands(metrics, head, spec);
        paint_text(
            ui,
            head.left_center() + metrics.vec2(10.0, 0.0),
            egui::Align2::LEFT_CENTER,
            skin::label(if skin::retro() { "POS   DRIVER" } else { "POS   CAR / DRIVER" }, metrics.px(12.0))
                .color(text_secondary()),
        );
        clicks.gap_mode = draw_right_top_bar(ui, metrics, timing, spec.show_tyres, spec.timing_order, spec.gap);
        if spec.show_endurance {
            draw_strategy_top_bar(ui, metrics, strategy);
        }
        if spec.spectator_full {
            #[expect(clippy::cast_precision_loss, reason = "at most 30 configured rows")]
            let wanted = metrics.px(spec.full_rows as f32 * if skin::retro() { 34.0 } else { 42.0 } + 50.0);
            let height =
                wanted.min((ui.clip_rect().bottom() - ui.cursor().top() - metrics.px(65.0)).max(metrics.px(90.0)));
            egui::ScrollArea::vertical()
                .id_salt("broadcast-standings-scroll")
                .max_height(height)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    draw_rows(ui, metrics, width, rows, spec);
                });
        } else {
            draw_rows(ui, metrics, width, rows, spec);
        }
        if spec.show_summary {
            let (footer, _) = ui.allocate_exact_size(metrics.vec2(width, SUMMARY_HEIGHT), egui::Sense::hover());
            ui.painter().rect_filled(footer, 0.0, theme::colours().panel);
            draw_strategy_line(ui, metrics, footer, spec.snapshot.endurance);
        }
    });
    if clicks.spectator_full {
        Some(StandingsAction::SpectatorFull(!spec.spectator_full))
    } else if clicks.gap_mode {
        Some(StandingsAction::GapMode(
            if spec.gap.automatic { StandingsGapMode::Auto } else { spec.gap.mode }.toggled(),
        ))
    } else {
        None
    }
}

fn bands(metrics: Metrics, rect: Rect, spec: ColumnsSpec<'_>) -> (Rect, Rect, Rect) {
    let name_end = rect.left() + metrics.px(spec.name_width);
    let time_end = name_end + metrics.px(timing_width(spec.show_tyres));
    (
        Rect::from_min_max(rect.min, egui::pos2(name_end, rect.bottom())),
        Rect::from_min_max(egui::pos2(name_end, rect.top()), egui::pos2(time_end, rect.bottom())),
        Rect::from_min_max(egui::pos2(time_end, rect.top()), rect.max),
    )
}

fn draw_rows(ui: &mut Ui, metrics: Metrics, width: f32, rows: &[Row<'_>], spec: ColumnsSpec<'_>) {
    let mut ordinal = 0;
    for row in rows {
        let (whole, _) = ui.allocate_exact_size(
            metrics.vec2(width + GUTTER_GAP + GUTTER_WIDTH, row_height(row)),
            egui::Sense::hover(),
        );
        let rect = Rect::from_min_size(whole.min, egui::vec2(metrics.px(width), whole.height()));
        let (names, timing, strategy) = bands(metrics, rect, spec);
        match row {
            Row::ClassHeader(section) => class_header(ui, metrics, rect, section),
            Row::Skip => {
                paint_text(
                    ui,
                    rect.left_center() + metrics.vec2(16.0, -1.0),
                    egui::Align2::LEFT_CENTER,
                    RichText::new("···").size(metrics.px(15.0)).color(text_secondary()),
                );
            }
            Row::Driver(entry) => {
                let style = RowStyle { odd: ordinal % 2 != 0, rounding: Rounding::ZERO };
                skin::strip(ui, rect, entry.is_focus, style.odd);
                driver(ui, metrics, names, entry, spec);
                draw_right_row(
                    ui,
                    metrics,
                    timing,
                    row,
                    style,
                    spec.show_tyres,
                    spec.timing_order,
                    spec.gap.mode,
                    spec.snapshot,
                );
                if spec.show_endurance {
                    draw_strategy_row(
                        ui,
                        metrics,
                        strategy,
                        row,
                        style,
                        spec.player_avg_stint_laps,
                        spec.show_stint_laps,
                    );
                }
                let gutter =
                    Rect::from_min_max(egui::pos2(rect.right() + metrics.px(GUTTER_GAP), rect.top()), whole.max);
                draw_gutter_row(ui, metrics, gutter, row, style, spec.show_off_tracks);
                ordinal += 1;
            }
        }
    }
}

fn class_header(ui: &Ui, metrics: Metrics, rect: Rect, section: &ClassSection) {
    let class = skin::class_colour(&section.short_name, &section.color);
    let tag = Rect::from_min_size(rect.min, egui::vec2(metrics.px(90.0), rect.height()));
    ui.painter().rect_filled(rect, 0.0, theme::colours().panel);
    ui.painter().rect_filled(tag, 0.0, class);
    paint_text(
        ui,
        tag.center(),
        egui::Align2::CENTER_CENTER,
        skin::label(skin::class_name(&section.short_name), metrics.px(14.0)).color(skin::class_ink(class)),
    );
    paint_text(
        ui,
        tag.right_center() + metrics.vec2(12.0, 0.0),
        egui::Align2::LEFT_CENTER,
        skin::label(format!("{} CARS", section.car_count), metrics.px(12.0)).color(text_secondary()),
    );
    if let Some(sof) = section.sof {
        paint_text(
            ui,
            rect.right_center() - metrics.vec2(12.0, 0.0),
            egui::Align2::RIGHT_CENTER,
            skin::label(format!("SOF {sof}"), metrics.px(12.0)).color(text_secondary()),
        );
    }
}

fn driver(ui: &mut Ui, metrics: Metrics, rect: Rect, entry: &StandingsEntry, spec: ColumnsSpec<'_>) {
    let dimmed = is_dimmed(entry);
    let ink = if dimmed && !entry.is_focus { text_tertiary() } else { Color32::WHITE };
    let position = Rect::from_min_size(rect.min, egui::vec2(metrics.px(38.0), rect.height()));
    skin::position(ui, metrics, position, &entry.class_position.to_string(), entry.is_focus);
    let mut x = position.right() + metrics.px(6.0);
    if spec.show_position_change {
        if let Some(delta) = entry.race_position_change {
            let (text, colour) = match delta {
                n if n > 0 => (format!("▲{n}"), theme::signal()),
                n if n < 0 => (format!("▼{}", -n), theme::alert()),
                _ => ("–".to_owned(), text_tertiary()),
            };
            paint_text(
                ui,
                egui::pos2(x + metrics.px(11.0), rect.center().y),
                egui::Align2::CENTER_CENTER,
                RichText::new(text).size(metrics.px(10.0)).color(colour),
            );
        }
        x += metrics.px(27.0);
    }
    if !skin::retro() {
        let brand = Rect::from_min_size(egui::pos2(x, rect.top() + metrics.px(2.0)), metrics.vec2(38.0, 38.0));
        ui.painter().rect_filled(brand, 0.0, skin::manufacturer_colour(&entry.car_screen_name));
        logos::draw(ui, brand.shrink(metrics.px(5.0)), &entry.car_screen_name, metrics.px(12.0), dimmed);
        x = brand.right() + metrics.px(5.0);
        let number = Rect::from_min_size(egui::pos2(x, rect.top()), metrics.vec2(38.0, 42.0));
        paint_text(
            ui,
            number.center(),
            egui::Align2::CENTER_CENTER,
            skin::label(entry.car_number.as_ref(), metrics.px(21.0)).color(ink),
        );
        x = number.right() + metrics.px(8.0);
        ui.painter().line_segment(
            [
                egui::pos2(x - metrics.px(4.0), rect.top() + metrics.px(9.0)),
                egui::pos2(x - metrics.px(4.0), rect.bottom() - metrics.px(9.0)),
            ],
            egui::Stroke::new(metrics.px(2.0), skin::manufacturer_colour(&entry.car_screen_name)),
        );
    }
    if spec.show_flags {
        let flag = Rect::from_center_size(egui::pos2(x + metrics.px(9.0), rect.center().y), metrics.vec2(18.0, 13.5));
        flags::draw(ui, flag, entry.flair_id, dimmed);
        x += metrics.px(25.0);
    }
    let rating = Rect::from_min_max(egui::pos2(rect.right() - metrics.px(60.0), rect.top()), rect.right_bottom());
    let name = super::super::elide_to_width(
        ui,
        &entry.driver_name.to_uppercase(),
        (rating.left() - x - metrics.px(8.0)).max(0.0),
        |text| skin::label(text, metrics.px(if skin::retro() { 16.0 } else { 19.0 })).color(ink),
    );
    paint_text(ui, egui::pos2(x, rect.center().y), egui::Align2::LEFT_CENTER, name);
    let (rating_text, strength) = team_strength_layout(rating, metrics);
    paint_text(
        ui,
        rating_text.center(),
        egui::Align2::CENTER_CENTER,
        RichText::new(format_irating(entry.irating)).size(metrics.px(13.0)).color(text_secondary()),
    );
    draw_team_strength(ui, metrics, strength, rating, entry, dimmed);
    stint_tooltip(ui, rect, entry);
}
