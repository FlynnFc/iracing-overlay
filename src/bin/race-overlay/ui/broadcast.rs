//! Shared drawing vocabulary for the two broadcast appearances.

use egui::{Color32, Mesh, Pos2, Rect, RichText, Shape, Stroke, Ui};

use super::{Metrics, READOUT_FAMILY, paint_text, theme};

pub fn active() -> bool {
    theme::visual_theme() != theme::VisualTheme::Normal
}

pub fn retro() -> bool {
    theme::visual_theme() == theme::VisualTheme::RetroF1
}

/// Presentation aliases only: class IDs, race positions and telemetry stay intact.
pub fn class_name(name: &str) -> &str {
    class_name_for(theme::visual_theme(), name)
}

fn class_name_for(theme: theme::VisualTheme, name: &str) -> &str {
    if theme != theme::VisualTheme::ModernWec {
        return name;
    }
    match name.trim().to_ascii_uppercase().as_str() {
        "GTP" | "HYPERCAR" | "HYP" | "LMH" | "LMDH" => "HYP",
        "GT3" | "LMGT3" => "LMGT3",
        "LMP2" => "LMP2",
        _ => name,
    }
}

pub fn class_colour(name: &str, original: &str) -> Color32 {
    if theme::visual_theme() == theme::VisualTheme::ModernWec {
        match class_name(name) {
            "HYP" => return Color32::from_rgb(205, 35, 50),
            "LMP2" => return Color32::from_rgb(30, 95, 191),
            "LMGT3" => return Color32::from_rgb(0, 119, 70),
            _ => {}
        }
    }
    super::class_color(original)
}

pub fn class_ink(fill: Color32) -> Color32 {
    let brightness = u32::from(fill.r()) * 299 + u32::from(fill.g()) * 587 + u32::from(fill.b()) * 114;
    if brightness > 140_000 { Color32::from_rgb(15, 16, 19) } else { Color32::WHITE }
}

pub fn accent() -> Color32 {
    if retro() { Color32::from_rgb(255, 229, 74) } else { Color32::from_rgb(0, 189, 244) }
}

pub fn label(text: impl Into<String>, size: f32) -> RichText {
    let text = text.into().to_uppercase();
    if retro() {
        RichText::new(text).size(size).strong().italics()
    } else {
        RichText::new(text).family(egui::FontFamily::Name(READOUT_FAMILY.into())).size(size * 1.15)
    }
}

/// A metal strip with a clipped end for F1, or a flat indigo band for WEC.
pub fn strip(ui: &Ui, rect: Rect, focus: bool, odd: bool) {
    if retro() {
        let top = if focus { Color32::from_rgb(105, 100, 65) } else { Color32::from_rgb(92, 96, 101) };
        let bottom = if focus { Color32::from_rgb(53, 50, 30) } else { Color32::from_rgb(37, 39, 43) };
        gradient_strip(ui, rect.shrink2(egui::vec2(0.0, 1.0)), top, bottom, 7.0);
    } else {
        let fill = if focus {
            Color32::from_rgb(51, 46, 86)
        } else if odd {
            Color32::from_rgb(33, 26, 65)
        } else {
            Color32::from_rgb(19, 12, 47)
        };
        ui.painter().rect_filled(rect.shrink2(egui::vec2(0.0, 0.7)), 0.0, fill);
    }
}

pub fn gradient_strip(ui: &Ui, rect: Rect, top: Color32, bottom: Color32, cut: f32) {
    let cut = cut.min(rect.width() / 3.0).min(rect.height() / 2.0);
    let mut mesh = Mesh::default();
    for (pos, color) in [
        (rect.left_top(), top),
        (Pos2::new(rect.right(), rect.top()), top),
        (Pos2::new(rect.right() - cut, rect.bottom()), bottom),
        (rect.left_bottom(), bottom),
    ] {
        mesh.colored_vertex(pos, color);
    }
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    ui.painter().add(Shape::mesh(mesh));
    ui.painter().line_segment([rect.left_top(), rect.right_top()], Stroke::new(1.0, Color32::from_white_alpha(45)));
}

pub fn heading(ui: &Ui, metrics: Metrics, rect: Rect, title: &str, detail: &str) {
    if retro() {
        gradient_strip(ui, rect, Color32::from_rgb(101, 104, 109), Color32::from_rgb(44, 46, 50), metrics.px(10.0));
        ui.painter().rect_filled(
            Rect::from_min_size(rect.min, egui::vec2(metrics.px(5.0), rect.height())),
            0.0,
            accent(),
        );
    } else {
        ui.painter().rect_filled(rect, 0.0, Color32::from_rgb(13, 6, 42));
        ui.painter().rect_filled(
            Rect::from_min_max(rect.left_bottom() - metrics.vec2(0.0, 3.0), rect.right_bottom()),
            0.0,
            accent(),
        );
    }
    paint_text(
        ui,
        rect.left_center() + metrics.vec2(16.0, 0.0),
        egui::Align2::LEFT_CENTER,
        label(title, metrics.px(if retro() { 20.0 } else { 25.0 })).color(Color32::WHITE),
    );
    paint_text(
        ui,
        rect.right_center() - metrics.vec2(16.0, 0.0),
        egui::Align2::RIGHT_CENTER,
        label(detail, metrics.px(18.0)).color(accent()),
    );
}

/// A marque's familiar identification colour, confined to its logo/number tile.
pub fn manufacturer_colour(name: &str) -> Color32 {
    let name = name.to_ascii_lowercase();
    if name.contains("ferrari") || name.contains("toyota") {
        Color32::from_rgb(218, 18, 28)
    } else if name.contains("cadillac") {
        Color32::from_rgb(213, 171, 0)
    } else if name.contains("aston") || name.contains("bentley") {
        Color32::from_rgb(0, 93, 81)
    } else if name.contains("bmw") || name.contains("alpine") || name.contains("ford") {
        Color32::from_rgb(0, 83, 182)
    } else if name.contains("mclaren") {
        Color32::from_rgb(223, 103, 0)
    } else {
        Color32::from_rgb(35, 38, 43)
    }
}

pub fn position(ui: &Ui, metrics: Metrics, rect: Rect, value: &str, focused: bool) {
    let ink = if retro() {
        gradient_strip(ui, rect.shrink2(metrics.vec2(2.0, 2.0)), accent(), Color32::from_rgb(167, 155, 63), 0.0);
        Color32::from_rgb(21, 21, 19)
    } else if focused {
        ui.painter().rect_filled(rect.shrink2(metrics.vec2(1.0, 2.0)), 0.0, Color32::WHITE);
        Color32::from_rgb(20, 10, 48)
    } else {
        Color32::WHITE
    };
    paint_text(ui, rect.center(), egui::Align2::CENTER_CENTER, label(value, metrics.px(22.0)).color(ink));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wec_aliases_only_equivalent_classes_and_preserves_other_series() {
        for (source, display) in [
            ("GTP", "HYP"),
            ("LMDh", "HYP"),
            ("Hypercar", "HYP"),
            ("GT3", "LMGT3"),
            ("LMP2", "LMP2"),
            ("GT4", "GT4"),
            ("LMP3", "LMP3"),
            ("LMP1", "LMP1"),
            ("GT3 Cup", "GT3 Cup"),
            ("", ""),
        ] {
            assert_eq!(class_name_for(theme::VisualTheme::ModernWec, source), display);
            for theme in [theme::VisualTheme::Normal, theme::VisualTheme::RetroF1] {
                assert_eq!(class_name_for(theme, source), source);
            }
        }
    }
}
