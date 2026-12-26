use std::sync::Arc;

use unbound_app::{CustomPaletteSet, StylePatch, WidgetStyleDefaults};
use unbound_math::Color;
use unbound_theme::{ThemeKind, Token};

pub(crate) const TOKEN_HAIRLINE: Token = Token::custom(1);
pub(crate) const TOKEN_HAIRLINE_STRONG: Token = Token::custom(2);
pub(crate) const TOKEN_SUBTLE_PLANE: Token = Token::custom(3);
pub(crate) const TOKEN_SIGNAL: Token = Token::custom(4);
pub(crate) const TOKEN_MONO_CTA_BG: Token = Token::custom(5);
pub(crate) const TOKEN_MONO_CTA_HOVER: Token = Token::custom(6);
pub(crate) const TOKEN_MONO_CTA_FG: Token = Token::custom(7);
pub(crate) const TOKEN_INK_1: Token = Token::custom(8);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EditorialSurfaceColors {
    pub window_bg: [u8; 4],
    pub rail_bg: [u8; 4],
    pub subtle_plane: [u8; 4],
    pub hairline: [u8; 4],
    pub hairline_strong: [u8; 4],
    pub ink_1: [u8; 4],
    pub ink_2: [u8; 4],
    pub ink_3: [u8; 4],
    pub monogram_bg: [u8; 4],
    pub monogram_fg: [u8; 4],
    pub rail_glow_center: [u8; 4],
    pub rail_glow_edge: [u8; 4],
    pub rail_done: [u8; 4],
    pub rail_current: [u8; 4],
    pub rail_idle: [u8; 4],
    pub ok: [u8; 4],
    pub ok_soft: [u8; 4],
    pub warn: [u8; 4],
    pub danger: [u8; 4],
    pub danger_soft: [u8; 4],
    pub signal: [u8; 4],
}

#[must_use]
pub(crate) fn editorial_surface_colors(
    theme: ThemeKind,
    accent_hex: Option<&str>,
) -> EditorialSurfaceColors {
    let custom_rgb = accent_hex.and_then(parse_hex_rgb);
    match theme {
        ThemeKind::Dark => {
            let signal_rgb = custom_rgb
                .map(|c| {
                    [
                        blend_u8(c[0], 255, 0.32),
                        blend_u8(c[1], 255, 0.32),
                        blend_u8(c[2], 255, 0.32),
                    ]
                })
                .unwrap_or([129, 140, 248]);
            EditorialSurfaceColors {
                window_bg: [14, 15, 18, 255],
                rail_bg: [18, 20, 25, 255],
                subtle_plane: [21, 23, 28, 255],
                hairline: [33, 35, 41, 255],
                hairline_strong: [46, 49, 58, 255],
                ink_1: [245, 245, 247, 255],
                ink_2: [159, 164, 178, 255],
                ink_3: [99, 104, 118, 255],
                monogram_bg: [245, 245, 247, 255],
                monogram_fg: [14, 15, 18, 255],
                rail_glow_center: [148, 163, 184, 34],
                rail_glow_edge: [148, 163, 184, 0],
                rail_done: [signal_rgb[0], signal_rgb[1], signal_rgb[2], 255],
                rail_current: [245, 245, 247, 255],
                rail_idle: [46, 49, 58, 255],
                ok: [52, 211, 153, 255],
                ok_soft: [16, 36, 29, 255],
                warn: [251, 191, 36, 255],
                danger: [248, 113, 113, 255],
                danger_soft: [38, 20, 23, 255],
                signal: [signal_rgb[0], signal_rgb[1], signal_rgb[2], 255],
            }
        }
        ThemeKind::Light | ThemeKind::HighContrast => {
            let signal_rgb = custom_rgb.unwrap_or([79, 70, 229]);
            EditorialSurfaceColors {
                window_bg: [252, 252, 251, 255],
                rail_bg: [244, 244, 241, 255],
                subtle_plane: [245, 245, 243, 255],
                hairline: [234, 235, 239, 255],
                hairline_strong: [220, 221, 226, 255],
                ink_1: [15, 17, 21, 255],
                ink_2: [75, 80, 92, 255],
                ink_3: [131, 136, 149, 255],
                monogram_bg: [15, 17, 21, 255],
                monogram_fg: [252, 252, 251, 255],
                rail_glow_center: [148, 163, 184, 42],
                rail_glow_edge: [148, 163, 184, 0],
                rail_done: [signal_rgb[0], signal_rgb[1], signal_rgb[2], 255],
                rail_current: [15, 17, 21, 255],
                rail_idle: [220, 221, 226, 255],
                ok: [5, 150, 105, 255],
                ok_soft: [236, 253, 245, 255],
                warn: [217, 119, 6, 255],
                danger: [220, 38, 38, 255],
                danger_soft: [254, 242, 242, 255],
                signal: [signal_rgb[0], signal_rgb[1], signal_rgb[2], 255],
            }
        }
    }
}

#[must_use]
pub(crate) fn build_editorial_palettes(accent_hex: Option<&str>) -> CustomPaletteSet {
    let custom_rgb = accent_hex.and_then(parse_hex_rgb);
    let light_signal = custom_rgb.unwrap_or([79, 70, 229]);
    let dark_signal = custom_rgb
        .map(|c| {
            [
                blend_u8(c[0], 255, 0.32),
                blend_u8(c[1], 255, 0.32),
                blend_u8(c[2], 255, 0.32),
            ]
        })
        .unwrap_or([129, 140, 248]);

    let light = unbound_theme::win11::light()
        .with_color(Token::SURFACE, Color::from_srgb8(252, 252, 251, 255))
        .with_color(Token::SURFACE_RAISED, Color::from_srgb8(247, 247, 245, 255))
        .with_color(Token::SURFACE_SUNKEN, Color::from_srgb8(245, 245, 243, 255))
        .with_color(Token::CARD_BG, Color::from_srgb8(245, 245, 243, 255))
        .with_color(Token::CARD_BORDER, Color::from_srgb8(234, 235, 239, 255))
        .with_color(Token::CODE_BG, Color::from_srgb8(245, 245, 243, 255))
        .with_color(Token::CODE_TEXT, Color::from_srgb8(15, 17, 21, 255))
        .with_color(Token::HEADER_BG, Color::from_srgb8(252, 252, 251, 255))
        .with_color(Token::TEXT_PRIMARY, Color::from_srgb8(15, 17, 21, 255))
        .with_color(Token::ON_SURFACE, Color::from_srgb8(15, 17, 21, 255))
        .with_color(Token::TEXT_SECONDARY, Color::from_srgb8(75, 80, 92, 255))
        .with_color(Token::ON_SURFACE_MUTED, Color::from_srgb8(75, 80, 92, 255))
        .with_color(Token::TEXT_DISABLED, Color::from_srgb8(131, 136, 149, 255))
        .with_color(Token::OUTLINE, Color::from_srgb8(234, 235, 239, 255))
        .with_color(Token::OUTLINE_STRONG, Color::from_srgb8(220, 221, 226, 255))
        .with_color(Token::DIVIDER, Color::from_srgb8(234, 235, 239, 255))
        .with_color(
            Token::CONTROL_STROKE_SUBTLE,
            Color::from_srgb8(220, 221, 226, 255),
        )
        .with_color(Token::PRIMARY, Color::from_srgb8(15, 17, 21, 255))
        .with_color(Token::PRIMARY_HOVER, Color::from_srgb8(39, 43, 52, 255))
        .with_color(Token::PRIMARY_PRESSED, Color::from_srgb8(56, 61, 73, 255))
        .with_color(Token::ON_PRIMARY, Color::from_srgb8(252, 252, 251, 255))
        .with_color(
            Token::ACCENT,
            Color::from_srgb8(light_signal[0], light_signal[1], light_signal[2], 255),
        )
        .with_color(Token::SUCCESS, Color::from_srgb8(5, 150, 105, 255))
        .with_color(Token::SUCCESS_SOFT, Color::from_srgb8(236, 253, 245, 255))
        .with_color(Token::ERROR, Color::from_srgb8(220, 38, 38, 255))
        .with_color(Token::ERROR_SOFT, Color::from_srgb8(254, 242, 242, 255))
        .with_color(Token::CONTROL_TRACK, Color::from_srgb8(234, 235, 239, 255))
        .with_color(Token::HOVER, Color::from_srgb8(241, 242, 244, 255))
        .with_color(Token::PRESSED, Color::from_srgb8(229, 231, 235, 255))
        .with_custom_color(0, Color::from_srgb8(244, 244, 241, 255))
        .with_custom_color(1, Color::from_srgb8(234, 235, 239, 255))
        .with_custom_color(2, Color::from_srgb8(220, 221, 226, 255))
        .with_custom_color(3, Color::from_srgb8(245, 245, 243, 255))
        .with_custom_color(
            4,
            Color::from_srgb8(light_signal[0], light_signal[1], light_signal[2], 255),
        )
        .with_custom_color(5, Color::from_srgb8(15, 17, 21, 255))
        .with_custom_color(6, Color::from_srgb8(39, 43, 52, 255))
        .with_custom_color(7, Color::from_srgb8(252, 252, 251, 255))
        .with_custom_color(8, Color::from_srgb8(15, 17, 21, 255))
        .with_custom_color(9, Color::from_srgb8(75, 80, 92, 255))
        .with_custom_color(10, Color::from_srgb8(131, 136, 149, 255))
        .with_custom_color(11, Color::from_srgb8(236, 253, 245, 255))
        .with_custom_color(12, Color::from_srgb8(254, 242, 242, 255));

    let dark = unbound_theme::win11::dark()
        .with_color(Token::SURFACE, Color::from_srgb8(14, 15, 18, 255))
        .with_color(Token::SURFACE_RAISED, Color::from_srgb8(21, 23, 28, 255))
        .with_color(Token::SURFACE_SUNKEN, Color::from_srgb8(18, 20, 25, 255))
        .with_color(Token::CARD_BG, Color::from_srgb8(21, 23, 28, 255))
        .with_color(Token::CARD_BORDER, Color::from_srgb8(33, 35, 41, 255))
        .with_color(Token::CODE_BG, Color::from_srgb8(18, 20, 25, 255))
        .with_color(Token::CODE_TEXT, Color::from_srgb8(245, 245, 247, 255))
        .with_color(Token::HEADER_BG, Color::from_srgb8(14, 15, 18, 255))
        .with_color(Token::TEXT_PRIMARY, Color::from_srgb8(245, 245, 247, 255))
        .with_color(Token::ON_SURFACE, Color::from_srgb8(245, 245, 247, 255))
        .with_color(Token::TEXT_SECONDARY, Color::from_srgb8(159, 164, 178, 255))
        .with_color(
            Token::ON_SURFACE_MUTED,
            Color::from_srgb8(159, 164, 178, 255),
        )
        .with_color(Token::TEXT_DISABLED, Color::from_srgb8(99, 104, 118, 255))
        .with_color(Token::OUTLINE, Color::from_srgb8(33, 35, 41, 255))
        .with_color(Token::OUTLINE_STRONG, Color::from_srgb8(46, 49, 58, 255))
        .with_color(Token::DIVIDER, Color::from_srgb8(33, 35, 41, 255))
        .with_color(
            Token::CONTROL_STROKE_SUBTLE,
            Color::from_srgb8(46, 49, 58, 255),
        )
        .with_color(Token::PRIMARY, Color::from_srgb8(245, 245, 247, 255))
        .with_color(Token::PRIMARY_HOVER, Color::from_srgb8(255, 255, 255, 255))
        .with_color(
            Token::PRIMARY_PRESSED,
            Color::from_srgb8(226, 228, 234, 255),
        )
        .with_color(Token::ON_PRIMARY, Color::from_srgb8(14, 15, 18, 255))
        .with_color(
            Token::ACCENT,
            Color::from_srgb8(dark_signal[0], dark_signal[1], dark_signal[2], 255),
        )
        .with_color(Token::SUCCESS, Color::from_srgb8(52, 211, 153, 255))
        .with_color(Token::SUCCESS_SOFT, Color::from_srgb8(16, 36, 29, 255))
        .with_color(Token::ERROR, Color::from_srgb8(248, 113, 113, 255))
        .with_color(Token::ERROR_SOFT, Color::from_srgb8(38, 20, 23, 255))
        .with_color(Token::CONTROL_TRACK, Color::from_srgb8(33, 35, 41, 255))
        .with_color(Token::HOVER, Color::from_srgb8(26, 29, 36, 255))
        .with_color(Token::PRESSED, Color::from_srgb8(34, 38, 48, 255))
        .with_custom_color(0, Color::from_srgb8(18, 20, 25, 255))
        .with_custom_color(1, Color::from_srgb8(33, 35, 41, 255))
        .with_custom_color(2, Color::from_srgb8(46, 49, 58, 255))
        .with_custom_color(3, Color::from_srgb8(21, 23, 28, 255))
        .with_custom_color(
            4,
            Color::from_srgb8(dark_signal[0], dark_signal[1], dark_signal[2], 255),
        )
        .with_custom_color(5, Color::from_srgb8(245, 245, 247, 255))
        .with_custom_color(6, Color::from_srgb8(255, 255, 255, 255))
        .with_custom_color(7, Color::from_srgb8(14, 15, 18, 255))
        .with_custom_color(8, Color::from_srgb8(245, 245, 247, 255))
        .with_custom_color(9, Color::from_srgb8(159, 164, 178, 255))
        .with_custom_color(10, Color::from_srgb8(99, 104, 118, 255))
        .with_custom_color(11, Color::from_srgb8(16, 36, 29, 255))
        .with_custom_color(12, Color::from_srgb8(38, 20, 23, 255));

    CustomPaletteSet::new(light, dark)
}

#[must_use]
pub(crate) fn build_editorial_style_defaults() -> Arc<WidgetStyleDefaults> {
    Arc::new(
        WidgetStyleDefaults::new()
            .with_button(StylePatch::new().with_radius(4.0))
            .with_checkbox(
                StylePatch::new()
                    .with_radius(3.0)
                    .with_border(TOKEN_HAIRLINE_STRONG)
                    .with_bg_checked(TOKEN_MONO_CTA_BG)
                    .with_fg(TOKEN_INK_1),
            )
            .with_progress(
                StylePatch::new()
                    .with_height(3.0)
                    .with_radius(2.0)
                    .with_track(TOKEN_HAIRLINE)
                    .with_accent(TOKEN_SIGNAL),
            )
            .with_text_input(
                StylePatch::new()
                    .with_bg(TOKEN_SUBTLE_PLANE)
                    .with_border(TOKEN_HAIRLINE_STRONG)
                    .with_radius(4.0),
            )
            .with_card(
                StylePatch::new()
                    .with_bg(TOKEN_SUBTLE_PLANE)
                    .with_border(TOKEN_HAIRLINE)
                    .with_radius(4.0),
            ),
    )
}

#[must_use]
pub(crate) const fn primary_cta_patch() -> StylePatch {
    StylePatch::new()
        .with_bg(TOKEN_MONO_CTA_BG)
        .with_bg_hover(TOKEN_MONO_CTA_HOVER)
        .with_fg(TOKEN_MONO_CTA_FG)
        .with_border(TOKEN_MONO_CTA_BG)
        .with_radius(4.0)
}

#[must_use]
pub(crate) const fn danger_cta_patch() -> StylePatch {
    StylePatch::new()
        .with_bg(Token::ERROR)
        .with_fg(Token::ON_ERROR)
        .with_border(Token::ERROR)
        .with_radius(4.0)
}

pub(crate) fn parse_hex_rgb(hex: &str) -> Option<[u8; 3]> {
    let raw = hex.trim().strip_prefix('#')?;
    if raw.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&raw[0..2], 16).ok()?;
    let g = u8::from_str_radix(&raw[2..4], 16).ok()?;
    let b = u8::from_str_radix(&raw[4..6], 16).ok()?;
    Some([r, g, b])
}

fn blend_u8(a: u8, b: u8, t: f32) -> u8 {
    let mixed = f32::from(a) + (f32::from(b) - f32::from(a)) * t.clamp(0.0, 1.0);
    mixed.round().clamp(0.0, 255.0) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_tokens_occupy_distinct_slots_in_custom_range() {
        assert_eq!(TOKEN_HAIRLINE.raw(), 257);
        assert_eq!(TOKEN_SIGNAL.raw(), 260);
        assert_eq!(TOKEN_MONO_CTA_BG.raw(), 261);
    }

    #[test]
    fn editorial_surface_colors_switch_cleanly_between_ivory_and_noir() {
        let light = editorial_surface_colors(ThemeKind::Light, None);
        let dark = editorial_surface_colors(ThemeKind::Dark, None);
        assert_eq!(light.window_bg, [252, 252, 251, 255]);
        assert_eq!(light.rail_bg, [244, 244, 241, 255]);
        assert_eq!(dark.window_bg, [14, 15, 18, 255]);
        assert_eq!(dark.rail_bg, [18, 20, 25, 255]);
    }
}
