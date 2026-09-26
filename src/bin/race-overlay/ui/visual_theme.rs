//! Overlay appearances and their shared colour roles. Normal uses the compact
//! panel layout; the broadcast appearances select their own presentation while
//! sharing telemetry and controls. These never select legacy Instrument geometry.

use std::sync::atomic::{AtomicU8, Ordering};

use egui::Color32;
use serde::{Deserialize, Serialize};

/// The three supported overlay presentations.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum VisualTheme {
    /// Silver television graphics with yellow timing and selection accents.
    RetroF1 = 1,
    /// Indigo endurance timing rows with manufacturer blocks and cyan accents.
    ModernWec = 2,
    /// Neutral racing overlays with a muted gold player row.
    #[default]
    #[serde(other)]
    Normal = 0,
}

impl VisualTheme {
    pub const ALL: [Self; 3] = [Self::Normal, Self::RetroF1, Self::ModernWec];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Normal => "Normal",
            Self::RetroF1 => "Retro F1",
            Self::ModernWec => "Modern WEC",
        }
    }

    #[must_use]
    pub const fn palette(self) -> &'static Colours {
        match self {
            Self::Normal => &NORMAL,
            Self::RetroF1 => &RETRO_F1,
            Self::ModernWec => &MODERN_WEC,
        }
    }
}

/// Shared colour roles. Class colours, flags and manufacturer artwork retain
/// their identity across themes rather than being recoloured for decoration.
#[derive(Debug)]
pub struct Colours {
    pub panel: Color32,
    pub timing: Color32,
    pub strategy: Color32,
    pub control: Color32,
    pub armed: Color32,
    pub armed_edge: Color32,
    pub player_row: Color32,
    pub player_plate: Color32,
    pub position_plate: Color32,
    pub primary: Color32,
    pub secondary: Color32,
    pub tertiary: Color32,
    pub timing_text: Color32,
    pub selected_tab: Color32,
    pub selected_tab_text: Color32,
    pub rating: Color32,
    pub rating_text: Color32,
    pub rating_gain: Color32,
    pub rating_loss: Color32,
    pub signal: Color32,
    pub alert: Color32,
    pub caution: Color32,
    pub lapped: Color32,
    pub fastest: Color32,
    pub fastest_cell: Color32,
    pub fastest_text: Color32,
    pub stripe: Color32,
}

const fn rgb(hex: u32) -> Color32 {
    let bytes = hex.to_be_bytes();
    Color32::from_rgb(bytes[1], bytes[2], bytes[3])
}

const NORMAL: Colours = Colours {
    panel: rgb(0x11_11_11),
    timing: rgb(0x19_19_19),
    strategy: rgb(0x21_21_21),
    control: rgb(0x29_29_29),
    armed: rgb(0x35_2B_1A),
    armed_edge: rgb(0xB1_8B_39),
    player_row: rgb(0x75_67_2F),
    player_plate: rgb(0xF2_F2_F2),
    position_plate: rgb(0x24_24_24),
    primary: rgb(0xF2_F2_F2),
    secondary: rgb(0xC5_C5_C5),
    tertiary: rgb(0x97_97_97),
    timing_text: rgb(0xEE_EE_EE),
    selected_tab: rgb(0x3C_3C_3C),
    selected_tab_text: rgb(0xFF_FF_FF),
    rating: rgb(0xEE_EE_EE),
    rating_text: rgb(0x20_20_20),
    rating_gain: rgb(0x17_6B_39),
    rating_loss: rgb(0xAD_29_29),
    signal: rgb(0x45_D1_78),
    alert: rgb(0xFF_5C_57),
    caution: rgb(0xFF_BF_45),
    lapped: rgb(0x72_B7_FF),
    fastest: rgb(0x98_34_DE),
    fastest_cell: rgb(0x54_23_6E),
    fastest_text: rgb(0xE0_BA_FF),
    stripe: Color32::from_rgba_premultiplied(7, 7, 7, 7),
};

const RETRO_F1: Colours = Colours {
    panel: rgb(0x44_48_4D),
    timing: rgb(0x49_4D_52),
    strategy: rgb(0x50_54_59),
    control: rgb(0x5A_5F_65),
    armed: rgb(0x51_4A_2C),
    armed_edge: rgb(0xD3_BB_40),
    player_row: rgb(0x6B_62_35),
    player_plate: rgb(0xFF_E5_4A),
    position_plate: rgb(0x34_38_3D),
    primary: rgb(0xFF_FF_FF),
    secondary: rgb(0xEC_ED_EC),
    tertiary: rgb(0xD0_D2_D2),
    timing_text: rgb(0xFF_F0_6A),
    selected_tab: rgb(0xFF_E5_4A),
    selected_tab_text: rgb(0x20_20_20),
    rating: rgb(0x30_34_38),
    rating_text: rgb(0xFF_FF_FF),
    rating_gain: rgb(0x80_F4_7C),
    rating_loss: rgb(0xFF_99_91),
    signal: rgb(0x80_F4_7C),
    alert: rgb(0xFF_99_91),
    caution: rgb(0xFF_E5_4A),
    lapped: rgb(0xA6_D8_FF),
    fastest: rgb(0xB6_53_E8),
    fastest_cell: rgb(0x59_3E_68),
    fastest_text: rgb(0xF0_CB_FF),
    stripe: Color32::from_rgba_premultiplied(12, 12, 12, 12),
};

const MODERN_WEC: Colours = Colours {
    panel: rgb(0x11_0A_2F),
    timing: rgb(0x20_18_44),
    strategy: rgb(0x29_21_4D),
    control: rgb(0x32_29_53),
    armed: rgb(0x3B_30_21),
    armed_edge: rgb(0xB4_84_3C),
    player_row: rgb(0x33_2E_56),
    player_plate: rgb(0xF3_F6_FB),
    position_plate: rgb(0x20_31_49),
    primary: rgb(0xF8_FA_FF),
    secondary: rgb(0xCD_C7_E3),
    tertiary: rgb(0xA7_A0_C0),
    timing_text: rgb(0xF1_F5_FC),
    selected_tab: rgb(0xEF_F4_FA),
    selected_tab_text: rgb(0x14_22_37),
    rating: rgb(0x33_2B_54),
    rating_text: rgb(0xF8_FA_FF),
    rating_gain: rgb(0x80_F4_7C),
    rating_loss: rgb(0xFF_99_91),
    signal: rgb(0x67_D6_8C),
    alert: rgb(0xFF_6B_72),
    caution: rgb(0xFF_C1_5A),
    lapped: rgb(0x8C_C8_FF),
    fastest: rgb(0x9D_56_DF),
    fastest_cell: rgb(0x44_29_66),
    fastest_text: rgb(0xDE_BA_FF),
    stripe: Color32::from_rgba_premultiplied(6, 6, 6, 6),
};

static ACTIVE: AtomicU8 = AtomicU8::new(0);

/// Published once at the start of a frame, alongside the shared logo choice.
pub fn apply_visual_theme(theme: VisualTheme) {
    ACTIVE.store(theme as u8, Ordering::Relaxed);
}

#[must_use]
pub fn colours() -> &'static Colours {
    visual_theme().palette()
}

#[must_use]
pub fn visual_theme() -> VisualTheme {
    match ACTIVE.load(Ordering::Relaxed) {
        1 => VisualTheme::RetroF1,
        2 => VisualTheme::ModernWec,
        _ => VisualTheme::Normal,
    }
}

/// Apply opacity to a palette ink without interpreting unmultiplied RGB as
/// premultiplied data (particularly visible on the silver Retro F1 surface).
#[must_use]
pub fn with_alpha(ink: Color32, alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(ink.r(), ink.g(), ink.b(), alpha)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance(ink: Color32) -> f32 {
        let linear = |channel: u8| {
            let value = f32::from(channel) / 255.0;
            if value <= 0.04045 { value / 12.92 } else { ((value + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * linear(ink.r()) + 0.7152 * linear(ink.g()) + 0.0722 * linear(ink.b())
    }

    #[test]
    fn text_stays_legible_on_each_themes_surfaces() {
        for theme in VisualTheme::ALL {
            let p = theme.palette();
            for (role, ink, surface) in [
                ("primary", p.primary, p.control),
                ("secondary", p.secondary, p.control),
                ("player", p.primary, p.player_row),
                ("timing", p.timing_text, p.timing),
                ("rating", p.rating_text, p.rating),
                ("rating gain", p.rating_gain, p.rating),
                ("rating loss", p.rating_loss, p.rating),
                ("tab", p.selected_tab_text, p.selected_tab),
                ("armed", p.caution, p.armed),
                ("fastest", p.fastest_text, p.fastest_cell),
            ] {
                let a = luminance(ink);
                let b = luminance(surface);
                let contrast = (a.max(b) + 0.05) / (a.min(b) + 0.05);
                assert!(contrast >= 4.5, "{theme:?} {role}: contrast {contrast}");
            }
        }
    }

    #[test]
    fn opacity_is_applied_to_palette_inks() {
        let ink = VisualTheme::RetroF1.palette().panel;
        let faded = with_alpha(ink, 128);
        assert_eq!(faded.a(), 128);
        let channels = faded.to_srgba_unmultiplied();
        assert!(channels[0].abs_diff(ink.r()) <= 1);
        assert!(channels[1].abs_diff(ink.g()) <= 1);
        assert!(channels[2].abs_diff(ink.b()) <= 1);
    }
}
