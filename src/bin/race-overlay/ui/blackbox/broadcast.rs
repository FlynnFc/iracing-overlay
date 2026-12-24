//! Alternative presentation of the existing page model and control indices.

use super::{
    Action, Click, Color32, Control, FuelGauge, Metrics, PageLayout, Rail, Rect, RichText, Row, RowKind, Shape, Stroke,
    TYRE_WEAR_WORN, Tile, TyreReadout, Ui, draw_fuel_legend, draw_heading_arrow, draw_pit_window, draw_tank,
    grouped_control_cell, hit, paint_hover, paint_text, stints, text_primary, text_secondary, text_tertiary, theme,
};
use crate::ui::broadcast as skin;

pub(super) fn rail(ui: &mut Ui, metrics: Metrics, rail: Rail, clicks: &mut Vec<Click>) {
    let (head, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), metrics.px(48.0)), egui::Sense::hover());
    skin::heading(ui, metrics, head, rail.current.tab_label(), "RACE CONTROL");
    let (band, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), metrics.px(28.0)), egui::Sense::hover());
    ui.painter().rect_filled(band, 0.0, Color32::from_black_alpha(210));
    let tabs: Vec<_> = rail.pages.iter().collect();
    for (slot, page) in tabs.iter().enumerate() {
        let tab = grouped_control_cell(band, slot, tabs.len(), 1.0);
        let selected = *page == rail.current;
        if selected {
            if skin::retro() {
                ui.painter().rect_filled(tab, 0.0, skin::accent());
            } else {
                ui.painter().line_segment(
                    [tab.left_bottom(), tab.right_bottom()],
                    Stroke::new(metrics.px(2.0), skin::accent()),
                );
            }
        }
        let hovered = hit(ui, tab, ("broadcast-tab", page.ordinal()), clicks, Click::Page(*page));
        if hovered && !selected {
            paint_hover(ui, tab, 0.0);
        }
        let ink = if selected && skin::retro() {
            Color32::BLACK
        } else if selected {
            skin::accent()
        } else {
            text_secondary()
        };
        paint_text(
            ui,
            tab.center(),
            egui::Align2::CENTER_CENTER,
            skin::label(page.tab_label(), metrics.px(11.0)).color(ink),
        );
    }
}

pub(super) fn body(ui: &mut Ui, metrics: Metrics, layout: &PageLayout, cursor: usize, clicks: &mut Vec<Click>) {
    match &layout.shape {
        Shape::Fuel { gauge, fast_repairs, margin_laps } => {
            fuel_readout(ui, metrics, *gauge);
            for (index, row) in layout.controls.iter().enumerate() {
                let note = match row.kind.control() {
                    Some(Control::FastRepair) => Some(fast_repairs.clone()),
                    Some(Control::AutoFuel) => margin_laps.map(|laps| format!("{laps:.1} LAP MARGIN")),
                    _ => None,
                };
                control(ui, metrics, row, index, cursor, note.as_deref(), clicks);
            }
        }
        Shape::Corners { readouts, bars, wear_threshold_pct, .. } => {
            for (index, row) in layout.controls.iter().enumerate() {
                control(ui, metrics, row, index, cursor, None, clicks);
                if let Some(Control::Tyre(corner)) = row.kind.control() {
                    let slot = crate::telemetry::pit::corner_index(corner);
                    tread(ui, metrics, readouts[slot], *bars, *wear_threshold_pct);
                }
            }
        }
        Shape::Tiles(tiles) => tiles_readout(ui, metrics, tiles),
        Shape::PitWindow { window, this_lap_litres, labels, skip_hint } => {
            draw_pit_window(ui, metrics, window, *this_lap_litres, labels, skip_hint.as_deref());
            controls(ui, metrics, &layout.controls, cursor, clicks);
        }
        Shape::Stints(view) => stints::draw(ui, metrics, view),
        Shape::Rows => controls(ui, metrics, &layout.controls, cursor, clicks),
    }
}

fn controls(ui: &mut Ui, metrics: Metrics, rows: &[Row], cursor: usize, clicks: &mut Vec<Click>) {
    for (index, row) in rows.iter().enumerate() {
        control(ui, metrics, row, index, cursor, None, clicks);
    }
}

struct ControlPresentation {
    value: String,
    toggle: bool,
    step: bool,
    armed: bool,
}

fn presentation(kind: &RowKind, note: Option<&str>) -> ControlPresentation {
    match kind {
        RowKind::Static { value } => {
            ControlPresentation { value: value.clone(), toggle: false, step: false, armed: false }
        }
        RowKind::Toggle { checked, control } => ControlPresentation {
            value: format!(
                "{}{}",
                if *checked { "ON" } else { "OFF" },
                note.map_or_else(String::new, |n| format!(" / {n}"))
            ),
            toggle: true,
            step: *control == Control::AutoFuel && *checked && note.is_some(),
            armed: *checked,
        },
        RowKind::Stepper { value, .. } => {
            ControlPresentation { value: value.clone(), toggle: true, step: true, armed: false }
        }
        RowKind::Fuel { litres, armed, automatic } => ControlPresentation {
            value: format!(
                "{litres} L / {}{}",
                if *armed { "REFUEL" } else { "SKIP" },
                if *automatic { " / AUTO" } else { "" }
            ),
            toggle: true,
            step: !automatic,
            armed: *armed,
        },
        RowKind::Corner { armed, pressure_kpa, .. } => ControlPresentation {
            value: format!("{pressure_kpa} kPa / {}", if *armed { "CHANGE" } else { "KEEP" }),
            toggle: true,
            step: true,
            armed: *armed,
        },
        RowKind::Compound { name, changing, .. } => ControlPresentation {
            value: format!("{name}{}", if *changing { " / CHANGE" } else { "" }),
            toggle: true,
            step: false,
            armed: *changing,
        },
    }
}

fn control(
    ui: &mut Ui,
    metrics: Metrics,
    row: &Row,
    index: usize,
    cursor: usize,
    note: Option<&str>,
    clicks: &mut Vec<Click>,
) {
    let p = presentation(&row.kind, note);
    let selected = cursor == index && row.kind.is_selectable();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), metrics.px(43.0)), egui::Sense::hover());
    skin::strip(ui, rect, selected, !index.is_multiple_of(2));
    let ink = if selected && !skin::retro() {
        ui.painter().rect_filled(rect.shrink2(metrics.vec2(0.0, 1.0)), 0.0, Color32::from_rgb(239, 241, 248));
        Color32::from_rgb(20, 10, 48)
    } else {
        text_primary()
    };
    if selected {
        ui.painter().rect_filled(
            Rect::from_min_size(rect.min, egui::vec2(metrics.px(5.0), rect.height())),
            0.0,
            skin::accent(),
        );
    }
    let value_left = rect.left() + rect.width() * 0.39;
    let name =
        crate::ui::elide_to_width(ui, &row.label.to_uppercase(), value_left - rect.left() - metrics.px(24.0), |text| {
            skin::label(text, metrics.px(16.0)).color(ink)
        });
    paint_text(ui, rect.left_center() + metrics.vec2(15.0, 0.0), egui::Align2::LEFT_CENTER, name);
    let end = metrics.px(42.0);
    let minus = Rect::from_min_max(egui::pos2(value_left, rect.top()), egui::pos2(value_left + end, rect.bottom()));
    let plus = Rect::from_min_max(egui::pos2(rect.right() - end, rect.top()), rect.max);
    let value = Rect::from_min_max(minus.right_top(), plus.left_bottom());
    let value_ink = if p.armed && (!selected || skin::retro()) { theme::caution() } else { ink };
    let text = crate::ui::elide_to_width(ui, &p.value, value.width() - metrics.px(8.0), |text| {
        skin::label(text, metrics.px(17.0)).color(value_ink)
    });
    paint_text(ui, value.center(), egui::Align2::CENTER_CENTER, text);
    if p.toggle {
        let toggle = Rect::from_min_max(rect.min, if p.step { minus.left_bottom() } else { rect.max });
        if hit(ui, toggle, ("broadcast-toggle-label", index), clicks, Click::Control { index, action: Action::Toggle })
        {
            paint_hover(ui, toggle, 0.0);
        }
        if p.step
            && hit(
                ui,
                value,
                ("broadcast-toggle-value", index),
                clicks,
                Click::Control { index, action: Action::Toggle },
            )
        {
            paint_hover(ui, value, 0.0);
        }
    }
    if p.step {
        for (button, glyph, action) in [(minus, "−", Action::Decrement), (plus, "+", Action::Increment)] {
            if hit(ui, button, ("broadcast-step", index, glyph), clicks, Click::Control { index, action }) {
                paint_hover(ui, button, 0.0);
            }
            paint_text(
                ui,
                button.center(),
                egui::Align2::CENTER_CENTER,
                RichText::new(glyph).size(metrics.px(23.0)).color(ink),
            );
        }
    }
}

fn fuel_readout(ui: &mut Ui, metrics: Metrics, gauge: FuelGauge) {
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), metrics.px(if skin::retro() { 132.0 } else { 151.0 })),
        egui::Sense::hover(),
    );
    ui.painter().rect_filled(rect, 0.0, theme::colours().panel);
    let split = rect.left() + rect.width() * 0.29;
    let left =
        Rect::from_min_max(rect.min + metrics.vec2(15.0, 7.0), egui::pos2(split, rect.bottom() - metrics.px(8.0)));
    paint_text(
        ui,
        left.left_top(),
        egui::Align2::LEFT_TOP,
        skin::label("IN TANK", metrics.px(13.0)).color(text_secondary()),
    );
    paint_text(
        ui,
        left.left_center() - metrics.vec2(0.0, 1.0),
        egui::Align2::LEFT_CENTER,
        skin::label(format!("{:.0} L", gauge.in_tank_litres), metrics.px(if skin::retro() { 37.0 } else { 54.0 }))
            .color(Color32::WHITE),
    );
    let laps = gauge.laps_covered.map_or_else(|| "—".to_owned(), |n| format!("{n:.1}"));
    paint_text(
        ui,
        left.left_bottom(),
        egui::Align2::LEFT_BOTTOM,
        skin::label(format!("{laps} LAPS RANGE"), metrics.px(13.0)).color(skin::accent()),
    );
    let right = Rect::from_min_max(
        egui::pos2(split + metrics.px(12.0), rect.top() + metrics.px(12.0)),
        rect.max - metrics.vec2(15.0, 12.0),
    );
    let head = Rect::from_min_size(right.min, egui::vec2(right.width(), metrics.px(22.0)));
    let tank = Rect::from_min_max(
        head.left_bottom() + metrics.vec2(0.0, 5.0),
        egui::pos2(right.right(), head.bottom() + metrics.px(39.0)),
    );
    paint_text(
        ui,
        head.left_center(),
        egui::Align2::LEFT_CENTER,
        skin::label("TANK & REFILL", metrics.px(13.0)).color(text_secondary()),
    );
    let shortfall = draw_tank(ui, metrics, tank, head, gauge);
    let legend =
        Rect::from_min_size(tank.left_bottom() + metrics.vec2(0.0, 4.0), egui::vec2(right.width(), metrics.px(24.0)));
    if gauge.capacity_litres.is_some() {
        draw_fuel_legend(ui, metrics, legend, shortfall);
    }
    let remaining = gauge.laps_remaining.map_or_else(|| "—".to_owned(), |laps| laps.to_string());
    let after = gauge.laps_after_stop.map_or_else(|| "—".to_owned(), |laps| format!("{laps:.1}"));
    paint_text(
        ui,
        right.left_bottom(),
        egui::Align2::LEFT_BOTTOM,
        skin::label(format!("{remaining} LAPS TO GO    /    {after} AFTER STOP"), metrics.px(13.0))
            .color(text_secondary()),
    );
}

fn tread(
    ui: &mut Ui,
    metrics: Metrics,
    reading: Option<TyreReadout>,
    bars: crate::config::TyreBars,
    threshold: Option<u8>,
) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), metrics.px(35.0)), egui::Sense::hover());
    ui.painter().rect_filled(rect, 0.0, theme::colours().panel);
    let Some(reading) = reading else {
        paint_text(
            ui,
            rect.left_center() + metrics.vec2(15.0, 0.0),
            egui::Align2::LEFT_CENTER,
            skin::label("NO STOP READING", metrics.px(12.0)).color(text_tertiary()),
        );
        return;
    };
    let inner = rect.shrink2(metrics.vec2(15.0, 2.0));
    let hot = format!("{:.0} kPa HOT", reading.pressure_kpa);
    paint_text(
        ui,
        inner.right_center(),
        egui::Align2::RIGHT_CENTER,
        skin::label(hot, metrics.px(12.0)).color(text_secondary()),
    );
    let strip = Rect::from_min_size(inner.min, egui::vec2(inner.width() * 0.73, inner.height()));
    for slot in 0..3 {
        let cell = grouped_control_cell(strip, slot, 3, metrics.px(14.0));
        let wear = reading.wear[slot].clamp(0.0, 1.0);
        let worn = wear < threshold.map_or(TYRE_WEAR_WORN, |n| f32::from(n) / 100.0);
        let ink = if worn { theme::alert() } else { skin::accent() };
        let label = match bars {
            crate::config::TyreBars::Wear => format!("{:.0}%", wear * 100.0),
            crate::config::TyreBars::Temps => format!("{:.0}°", reading.temps_c[slot]),
        };
        paint_text(
            ui,
            cell.left_center() - metrics.vec2(0.0, 3.0),
            egui::Align2::LEFT_CENTER,
            skin::label(label, metrics.px(13.0)).color(text_secondary()),
        );
        let track = Rect::from_min_max(cell.left_bottom() - metrics.vec2(0.0, 4.0), cell.right_bottom());
        ui.painter().rect_filled(track, 0.0, theme::colours().control);
        ui.painter().rect_filled(
            Rect::from_min_size(track.min, egui::vec2(track.width() * wear, track.height())),
            0.0,
            ink,
        );
    }
}

fn tiles_readout(ui: &mut Ui, metrics: Metrics, tiles: &[Tile]) {
    for (index, tile) in tiles.iter().enumerate() {
        let (rect, _) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), metrics.px(if skin::retro() { 43.0 } else { 53.0 })),
            egui::Sense::hover(),
        );
        skin::strip(ui, rect, false, index % 2 != 0);
        paint_text(
            ui,
            rect.left_center() + metrics.vec2(16.0, 0.0),
            egui::Align2::LEFT_CENTER,
            skin::label(&tile.label, metrics.px(16.0)).color(text_secondary()),
        );
        paint_text(
            ui,
            rect.right_center() - metrics.vec2(18.0, 0.0),
            egui::Align2::RIGHT_CENTER,
            skin::label(&tile.value, metrics.px(26.0)).color(if skin::retro() {
                skin::accent()
            } else {
                text_primary()
            }),
        );
        if let Some(heading) = tile.heading_rad {
            draw_heading_arrow(ui, rect.center(), metrics.px(14.0), heading, skin::accent());
        }
        if let Some(split) = tile.split {
            let bar = Rect::from_center_size(rect.center(), metrics.vec2(160.0, 5.0));
            ui.painter().rect_filled(bar, 0.0, theme::colours().control);
            ui.painter().rect_filled(
                Rect::from_min_size(bar.min, egui::vec2(bar.width() * split.clamp(0.0, 1.0), bar.height())),
                0.0,
                skin::accent(),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mouse_steps_and_toggle_emit_separate_actions_in_broadcast_rows() {
        for automatic in [false, true] {
            let ctx = egui::Context::default();
            crate::app::install_fonts(&ctx);
            let row = Row { label: "Next stop".into(), kind: RowKind::Fuel { litres: 40, armed: true, automatic } };
            let frame = |events| {
                let mut clicks = Vec::new();
                let mut bounds = Rect::NOTHING;
                drop(ctx.run(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0))),
                        events,
                        ..Default::default()
                    },
                    |ctx| {
                        egui::CentralPanel::default().show(ctx, |ui| {
                            ui.set_width(722.0);
                            bounds = Rect::from_min_size(ui.cursor().min, egui::vec2(ui.available_width(), 43.0));
                            control(ui, Metrics::new(1.0), &row, 2, 2, None, &mut clicks);
                        });
                    },
                ));
                (clicks, bounds)
            };
            let (_, bounds) = frame(vec![]);
            for (fraction, expected) in [
                (0.10, Action::Toggle),
                (0.43, if automatic { Action::Toggle } else { Action::Decrement }),
                (0.70, Action::Toggle),
                (0.975, if automatic { Action::Toggle } else { Action::Increment }),
            ] {
                let pos = egui::pos2(bounds.left() + bounds.width() * fraction, bounds.center().y);
                frame(vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                ]);
                let (got, _) = frame(vec![egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                }]);
                assert_eq!(got, vec![Click::Control { index: 2, action: expected }]);
            }
        }
    }

    #[test]
    fn automatic_fuel_keeps_its_toggle_but_never_exposes_manual_steps() {
        let p = presentation(&RowKind::Fuel { litres: 40, armed: true, automatic: true }, None);
        assert!(p.toggle);
        assert!(!p.step);
        assert!(p.armed);
    }

    #[test]
    fn auto_margin_can_only_be_stepped_when_the_control_is_on() {
        for checked in [false, true] {
            let p = presentation(&RowKind::Toggle { checked, control: Control::AutoFuel }, Some("1.5 LAP MARGIN"));
            assert_eq!(p.step, checked);
        }
    }
}
