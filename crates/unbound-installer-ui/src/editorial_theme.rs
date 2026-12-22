//! 静谧剧场（Editorial Noir / Ivory）三层自定义主题与组件样式表。
//!
//! 基于 `unbound-ui` ADR-0169 自定义主题能力，以纯数据形式成对注入 Light（Ivory 象牙纸）
//! 与 Dark（Noir 静谧炭黑）双套调色板、应用级自定义令牌（`Token::custom(0..)`）与
//! `WidgetStyleDefaults`，彻底褪去默认 Fluent 卡片与强调色痕迹，实现高对比、克制且随系统
//! 浅深主题自动切换的编辑感视觉体系。

use std::sync::Arc;

use unbound_app::{CustomPaletteSet, StylePatch, WidgetStyleDefaults};
use unbound_math::Color;
use unbound_theme::{ThemeKind, Token};

/// 1px 极细分割线与表格线（Light `#EAEBEF` / Dark `#212329`）。
pub(crate) const TOKEN_HAIRLINE: Token = Token::custom(1);
/// 较强描边与输入框边框（Light `#DCDDE2` / Dark `#2E313A`）。
pub(crate) const TOKEN_HAIRLINE_STRONG: Token = Token::custom(2);
/// 轻量下沉平面（许可正文框、日志框底色：Light `#F5F5F3` / Dark `#15171C`）。
pub(crate) const TOKEN_SUBTLE_PLANE: Token = Token::custom(3);
/// 克制信号强调色（进度条填充、已完成导轨段：Light `#4F46E5` / Dark `#818CF8`）。
pub(crate) const TOKEN_SIGNAL: Token = Token::custom(4);
/// 单色高对比主按钮底色（Light `#0F1115` / Dark `#F5F5F7`）。
pub(crate) const TOKEN_MONO_CTA_BG: Token = Token::custom(5);
/// 单色高对比主按钮悬停底色（Light `#272B34` / Dark `#FFFFFF`）。
pub(crate) const TOKEN_MONO_CTA_HOVER: Token = Token::custom(6);
/// 单色高对比主按钮前景色（Light `#FCFCFB` / Dark `#0E0F12`）。
pub(crate) const TOKEN_MONO_CTA_FG: Token = Token::custom(7);
/// 主墨色正文（Light `#0F1115` / Dark `#F5F5F7`）。
pub(crate) const TOKEN_INK_1: Token = Token::custom(8);

/// 静谧剧场在当前浅/深主题下的直接 RGBA8 色板（供自定义容器与左侧舞台使用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EditorialSurfaceColors {
    /// 主工作区画布底色。
    pub window_bg: [u8; 4],
    /// 左侧建筑感导轨底色。
    pub rail_bg: [u8; 4],
    /// 轻量下沉平面底色（如许可协议框、状态提示带）。
    pub subtle_plane: [u8; 4],
    /// 1px 极细分割线色。
    pub hairline: [u8; 4],
    /// 较强 1px 描边色。
    pub hairline_strong: [u8; 4],
    /// 主墨色文字。
    pub ink_1: [u8; 4],
    /// 次级正文文字。
    pub ink_2: [u8; 4],
    /// 弱化元信息文字。
    pub ink_3: [u8; 4],
    /// 左侧导轨单色几何徽章底色。
    pub monogram_bg: [u8; 4],
    /// 左侧导轨单色几何徽章前景色。
    pub monogram_fg: [u8; 4],
    /// 左侧导轨左上角微弱大气径向辉光中心色。
    pub rail_glow_center: [u8; 4],
    /// 左侧导轨左上角微弱大气径向辉光外缘透明色。
    pub rail_glow_edge: [u8; 4],
    /// 进度导轨已完成段颜色（信号强调色）。
    pub rail_done: [u8; 4],
    /// 进度导轨当前段颜色（高对比主墨色）。
    pub rail_current: [u8; 4],
    /// 进度导轨未到达段颜色。
    pub rail_idle: [u8; 4],
    /// 成功状态指示色。
    pub ok: [u8; 4],
    /// 成功状态柔底色。
    pub ok_soft: [u8; 4],
    /// 警示状态指示色。
    pub warn: [u8; 4],
    /// 错误/危险状态指示色。
    pub danger: [u8; 4],
    /// 错误/危险状态柔底色。
    pub danger_soft: [u8; 4],
    /// 信号强调色（用于进度数值、空间统计等少量聚焦点）。
    pub signal: [u8; 4],
}

/// 根据当前生效的 `ThemeKind` 与可选清单强调色解析静谧剧场直接 RGBA8 色板。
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

/// 构造静谧剧场（Editorial Noir / Ivory）成对 Light / Dark 自定义调色板。
///
/// `high_contrast` 保持缺省回落，确保系统高对比度辅助模式下自动使用框架高对比度色板。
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

/// 构造应用级静谧剧场组件默认样式表（锐利 4px 按钮、3px 复选框、3px 纤细进度条、平直细线输入框）。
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

/// 主操作按钮的单色高对比样式补丁（Light 炭黑底象牙字 / Dark 象牙底炭黑字）。
#[must_use]
pub(crate) const fn primary_cta_patch() -> StylePatch {
    StylePatch::new()
        .with_bg(TOKEN_MONO_CTA_BG)
        .with_bg_hover(TOKEN_MONO_CTA_HOVER)
        .with_fg(TOKEN_MONO_CTA_FG)
        .with_border(TOKEN_MONO_CTA_BG)
        .with_radius(4.0)
}

/// 危险主操作按钮样式补丁（用于卸载确认等不可逆操作）。
#[must_use]
pub(crate) const fn danger_cta_patch() -> StylePatch {
    StylePatch::new()
        .with_bg(Token::ERROR)
        .with_fg(Token::ON_ERROR)
        .with_border(Token::ERROR)
        .with_radius(4.0)
}

/// 解析 `#RRGGBB` 十六进制颜色为 sRGB 8-bit 三元组。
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

/// 线性混合两个 8-bit 颜色通道（`t = 0.0` 取 `a`，`t = 1.0` 取 `b`）。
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
