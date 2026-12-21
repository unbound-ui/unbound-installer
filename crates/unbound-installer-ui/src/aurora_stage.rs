//! 曜石极光剧场（Obsidian Split）左侧深色极光舞台模块。
//!
//! 无论宿主处于浅色还是深色主题，左侧固定宽度的深曜石（`#0C0E15`）舞台均保持高对比材质反差，
//! 基于清单主题强调色派生双层径向 GPU 极光辉光，并承载应用标识、超低透明度建筑感版本水印、
//! 极简章节序号（安装中切换为超大实时进度数字）与底部章节进度导轨。

use unbound_abi::{Align, Dim, Edges, Justify, NodeFlags, RawNodeDesc};
use unbound_app::ViewBuilder;
use unbound_asset::AssetId;
use unbound_math::{Rect, Vec2};
use unbound_widgets::{
    GradientDirection, GradientSurfaceDesc, ImageDesc, ObjectFit, RichTextLineDesc,
};

use crate::app::keys;
use crate::i18n::UiStrings;
use crate::view_model::{WizardPage, WizardViewModel};

/// 左侧曜石极光舞台的固定逻辑宽度（像素）。
pub(crate) const STAGE_WIDTH: f32 = 248.0;

/// 深曜石舞台基底色（`#0C0E15`）。
const OBSIDIAN_BG: [u8; 4] = [12, 14, 21, 255];

/// 深曜石舞台与右侧工作区之间的细微高光分隔边框。
const STAGE_BORDER: [u8; 4] = [255, 255, 255, 18];

/// 舞台主前景色（高对比冷白）。
const STAGE_TEXT_PRIMARY: [u8; 4] = [248, 250, 252, 255];

/// 舞台次级信息色（柔和半透明白）。
const STAGE_TEXT_MUTED: [u8; 4] = [255, 255, 255, 148];

/// 舞台底部发行商弱化色。
const STAGE_TEXT_SUBTLE: [u8; 4] = [255, 255, 255, 112];

/// 舞台背景超大版本水印色（极低透明度建筑感层次）。
const WATERMARK_COLOR: [u8; 4] = [255, 255, 255, 11];

/// 应用图标磨砂徽章底座色。
const ICON_BADGE_BG: [u8; 4] = [255, 255, 255, 18];

/// 应用图标磨砂徽章描边色。
const ICON_BADGE_BORDER: [u8; 4] = [255, 255, 255, 34];

/// 进度导轨未到达段颜色。
const RAIL_IDLE: [u8; 4] = [255, 255, 255, 38];

/// 进度导轨当前段高亮色。
const RAIL_CURRENT: [u8; 4] = [248, 250, 252, 255];

/// 默认极光主强调色（深靛蓝 `#4F46E5`）。
const DEFAULT_AURORA_PRIMARY: [u8; 3] = [79, 70, 229];

/// 默认极光次伴生色（极光青 `#0EA5E9`）。
const DEFAULT_AURORA_SECONDARY: [u8; 3] = [14, 165, 233];

/// 左侧极光舞台派生调色板。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AuroraPalette {
    /// 左上主径向极光中心色（含透明度）。
    pub primary_glow: [u8; 4],
    /// 左上主径向极光外缘色（完全透明）。
    pub primary_glow_edge: [u8; 4],
    /// 右下次级径向极光中心色（含透明度）。
    pub secondary_glow: [u8; 4],
    /// 右下次级径向极光外缘色（完全透明）。
    pub secondary_glow_edge: [u8; 4],
    /// 章节序号眉标提亮色（保证在深曜石底色上高可读）。
    pub eyebrow_text: [u8; 4],
    /// 底部进度导轨已完成段颜色。
    pub rail_done: [u8; 4],
    /// 无图标时的首字母徽章渐变起点。
    pub monogram_start: [u8; 4],
    /// 无图标时的首字母徽章渐变终点。
    pub monogram_end: [u8; 4],
}

/// 根据清单可选的 `#RRGGBB` 强调色派生双色极光调色板。
#[must_use]
pub(crate) fn derive_aurora_palette(accent_hex: Option<&str>) -> AuroraPalette {
    let primary = accent_hex
        .and_then(parse_hex_rgb)
        .unwrap_or(DEFAULT_AURORA_PRIMARY);
    let secondary = if accent_hex.and_then(parse_hex_rgb).is_some() {
        // 将自定义强调色向极光青偏移，避免单色发闷并保留双色折射层次。
        [
            blend_channel(primary[0], DEFAULT_AURORA_SECONDARY[0], 0.45),
            blend_channel(primary[1], DEFAULT_AURORA_SECONDARY[1], 0.50),
            blend_channel(primary[2], DEFAULT_AURORA_SECONDARY[2], 0.55),
        ]
    } else {
        DEFAULT_AURORA_SECONDARY
    };

    let eyebrow = [
        blend_channel(primary[0], 255, 0.48),
        blend_channel(primary[1], 255, 0.48),
        blend_channel(primary[2], 255, 0.48),
        255,
    ];
    let rail_done = [
        blend_channel(primary[0], 255, 0.30),
        blend_channel(primary[1], 255, 0.30),
        blend_channel(primary[2], 255, 0.30),
        255,
    ];

    AuroraPalette {
        primary_glow: [primary[0], primary[1], primary[2], 145],
        primary_glow_edge: [primary[0], primary[1], primary[2], 0],
        secondary_glow: [secondary[0], secondary[1], secondary[2], 102],
        secondary_glow_edge: [secondary[0], secondary[1], secondary[2], 0],
        eyebrow_text: eyebrow,
        rail_done,
        monogram_start: [primary[0], primary[1], primary[2], 255],
        monogram_end: [secondary[0], secondary[1], secondary[2], 255],
    }
}

/// 从完整版本号中提取建筑感短水印（如 `"2.4.0-rc.1"` -> `"2.4"`）。
#[must_use]
pub(crate) fn version_watermark(version: &str) -> String {
    let core = version.trim().trim_start_matches(['v', 'V']);
    let core = core.split(['-', '+']).next().unwrap_or(core);
    let mut parts = core.split('.');
    match (parts.next(), parts.next()) {
        (Some(major), Some(minor)) if !major.is_empty() && !minor.is_empty() => {
            format!("{major}.{minor}")
        }
        (Some(major), _) if !major.is_empty() => major.to_owned(),
        _ => String::new(),
    }
}

/// 提取应用名首字符作为无自定义图标时的极简徽章单字标识。
fn app_monogram(app_name: &str) -> String {
    app_name
        .trim()
        .chars()
        .next()
        .map(|ch| ch.to_uppercase().collect::<String>())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "U".to_owned())
}

/// 渲染曜石极光剧场左侧品牌与章节舞台。
pub(crate) fn view_aurora_stage(
    vm: &WizardViewModel,
    icon_asset: Option<AssetId>,
    page_title: &str,
    s: &UiStrings,
    ui: &mut ViewBuilder<'_>,
) {
    let manifest = vm.manifest();
    let app = &manifest.app;
    let palette = derive_aurora_palette(manifest.theme.accent_color.as_deref());
    let watermark = version_watermark(&app.version);

    let mut stage_desc = RawNodeDesc::container()
        .column()
        .width(Dim::px(STAGE_WIDTH))
        .height(Dim::percent(100.0))
        .fill_rgba(OBSIDIAN_BG)
        .border_rgba(STAGE_BORDER, 1.0)
        .flags(NodeFlags::CLIP);
    stage_desc.flex_shrink = 0.0;
    stage_desc.min_width = Dim::px(STAGE_WIDTH);
    stage_desc.min_height = Dim::px(0.0);

    ui.container(keys::AURORA_STAGE, stage_desc, |stage| {
        // 背景层 1：左上角主极光径向辉光。
        let primary_orb_layout = RawNodeDesc::container()
            .absolute()
            .width(Dim::px(290.0))
            .height(Dim::px(290.0))
            .inset(Edges::ltrb(-72.0, -80.0, 0.0, 0.0));
        let mut primary_orb = GradientSurfaceDesc::new(
            Rect::ZERO,
            GradientDirection::Radial,
            palette.primary_glow,
            palette.primary_glow_edge,
        );
        primary_orb.exponent = 1.55;
        primary_orb.z = 5;
        stage.gradient_surface_with_layout(13010, primary_orb_layout, primary_orb);

        // 背景层 2：右下角次级极光伴生辉光。
        let secondary_orb_layout = RawNodeDesc::container()
            .absolute()
            .width(Dim::px(260.0))
            .height(Dim::px(260.0))
            .inset(Edges::ltrb(36.0, 260.0, -56.0, -64.0));
        let mut secondary_orb = GradientSurfaceDesc::new(
            Rect::ZERO,
            GradientDirection::Radial,
            palette.secondary_glow,
            palette.secondary_glow_edge,
        );
        secondary_orb.exponent = 1.65;
        secondary_orb.z = 6;
        stage.gradient_surface_with_layout(13011, secondary_orb_layout, secondary_orb);

        // 背景层 3：左下角超低透明度建筑感版本大字水印。
        if !watermark.is_empty() {
            let wm_layout = RawNodeDesc::container()
                .absolute()
                .inset(Edges::ltrb(14.0, 340.0, 0.0, 14.0));
            stage.container(13012, wm_layout, |wm| {
                stage_text(wm, 13013, &watermark, 96.0, 800, WATERMARK_COLOR, false);
            });
        }

        // 前景内容层：顶部品牌 + 中部章节焦点 + 底部极简进度导轨。
        let mut fg_desc = RawNodeDesc::container()
            .column()
            .justify(Justify::SpaceBetween)
            .width(Dim::percent(100.0))
            .height(Dim::percent(100.0))
            .padding(Edges::xy(22.0, 22.0));
        fg_desc.flex_grow = 1.0;
        fg_desc.min_width = Dim::px(0.0);
        fg_desc.min_height = Dim::px(0.0);

        stage.container(13020, fg_desc, |fg| {
            // 1. 顶部品牌标识行（应用图标/极光徽章 + 应用名 + 版本号）。
            let mut brand_row = RawNodeDesc::container()
                .row()
                .align(Align::Center)
                .gap(12.0);
            brand_row.min_width = Dim::px(0.0);
            fg.container(13021, brand_row, |row| {
                render_brand_emblem(row, icon_asset, &app.name, palette);

                let mut meta_col = RawNodeDesc::container().column().gap(2.0);
                meta_col.flex_grow = 1.0;
                meta_col.flex_shrink = 1.0;
                meta_col.min_width = Dim::px(0.0);
                row.container(13025, meta_col, |meta| {
                    stage_text_wrapped(meta, 13026, &app.name, 14.0, 600, STAGE_TEXT_PRIMARY);
                    stage_text(
                        meta,
                        13027,
                        &format!("v{}", app.version),
                        11.5,
                        500,
                        STAGE_TEXT_MUTED,
                        true,
                    );
                });
            });

            // 2. 中部视觉焦点：安装中展示超大实时百分比，其余页展示极简章节索引与本地化页面标题。
            let mut hero_col = RawNodeDesc::container().column().gap(8.0);
            hero_col.min_width = Dim::px(0.0);
            fg.container(13030, hero_col, |hero| {
                let step_tag = format!("{:02} / {:02}", vm.step_index(), vm.total_steps());
                if vm.page() == WizardPage::Installing && vm.active_custom_page().is_none() {
                    stage_text(
                        hero,
                        13031,
                        &step_tag,
                        12.0,
                        600,
                        palette.eyebrow_text,
                        true,
                    );
                    stage_text(
                        hero,
                        13032,
                        &format!("{}%", vm.progress_percent()),
                        48.0,
                        700,
                        STAGE_TEXT_PRIMARY,
                        true,
                    );
                    stage_text_wrapped(hero, 13033, page_title, 14.0, 500, STAGE_TEXT_MUTED);
                } else {
                    stage_text(
                        hero,
                        13031,
                        &step_tag,
                        12.0,
                        600,
                        palette.eyebrow_text,
                        true,
                    );
                    stage_text_wrapped(hero, 13032, page_title, 24.0, 600, STAGE_TEXT_PRIMARY);
                    if vm.page() == WizardPage::Complete && vm.active_custom_page().is_none() {
                        stage_text_wrapped(
                            hero,
                            13033,
                            s.complete_alert_title,
                            12.5,
                            400,
                            STAGE_TEXT_MUTED,
                        );
                    }
                }
            });

            // 3. 底部章节导轨 + 发行商落款。
            let mut bottom_col = RawNodeDesc::container().column().gap(10.0);
            bottom_col.min_width = Dim::px(0.0);
            fg.container(13040, bottom_col, |bottom| {
                render_chapter_rail(bottom, vm.step_index(), vm.total_steps(), palette);
                stage_text_wrapped(bottom, 13049, &app.publisher, 11.5, 400, STAGE_TEXT_SUBTLE);
            });
        });
    });
}

/// 渲染左侧舞台顶部应用图标磨砂徽章（无自定义图标时退回极光首字母徽章）。
fn render_brand_emblem(
    ui: &mut ViewBuilder<'_>,
    icon_asset: Option<AssetId>,
    app_name: &str,
    palette: AuroraPalette,
) {
    if let Some(asset_id) = icon_asset {
        let mut badge_desc = RawNodeDesc::container()
            .width(Dim::px(38.0))
            .height(Dim::px(38.0))
            .align(Align::Center)
            .justify(Justify::Center)
            .fill_rgba(ICON_BADGE_BG)
            .border_rgba(ICON_BADGE_BORDER, 1.0)
            .radius(10.0);
        badge_desc.flex_shrink = 0.0;
        ui.container(13022, badge_desc, |badge| {
            badge.image(
                keys::WELCOME_APP_ICON,
                ImageDesc::new(Rect::new(0.0, 0.0, 24.0, 24.0), Vec2::new(24.0, 24.0), 0)
                    .with_asset(asset_id)
                    .with_fit(ObjectFit::Contain)
                    .without_placeholder(),
            );
        });
    } else {
        let mut mono_box = RawNodeDesc::container()
            .width(Dim::px(36.0))
            .height(Dim::px(36.0))
            .align(Align::Center)
            .justify(Justify::Center)
            .radius(10.0)
            .flags(NodeFlags::CLIP);
        mono_box.flex_shrink = 0.0;
        ui.container(13022, mono_box, |badge| {
            let grad_layout = RawNodeDesc::container().absolute().inset(Edges::all(0.0));
            let mut grad = GradientSurfaceDesc::new(
                Rect::ZERO,
                GradientDirection::Diagonal,
                palette.monogram_start,
                palette.monogram_end,
            );
            grad.radius = [10.0; 4];
            badge.gradient_surface_with_layout(13023, grad_layout, grad);
            stage_text(
                badge,
                13024,
                &app_monogram(app_name),
                16.0,
                700,
                STAGE_TEXT_PRIMARY,
                false,
            );
        });
    }
}

/// 渲染底部极简分段章节进度导轨。
fn render_chapter_rail(
    ui: &mut ViewBuilder<'_>,
    step_index: usize,
    total_steps: usize,
    palette: AuroraPalette,
) {
    let count = total_steps.clamp(1, 8);
    let current = step_index.clamp(1, count);

    let mut rail_desc = RawNodeDesc::container()
        .row()
        .gap(5.0)
        .width(Dim::percent(100.0))
        .height(Dim::px(3.0));
    rail_desc.min_width = Dim::px(0.0);

    ui.container(keys::AURORA_RAIL, rail_desc, |rail| {
        for idx in 1..=count {
            let color = if idx < current {
                palette.rail_done
            } else if idx == current {
                RAIL_CURRENT
            } else {
                RAIL_IDLE
            };
            let mut seg = RawNodeDesc::container()
                .height(Dim::px(3.0))
                .fill_rgba(color)
                .radius(1.5);
            seg.flex_grow = 1.0;
            seg.min_width = Dim::px(0.0);
            rail.container(13041 + idx as u64, seg, |_| {});
        }
    });
}

/// 在深色舞台上发射单行指定 RGBA8 颜色文本（跨浅/深主题恒定高对比）。
fn stage_text(
    ui: &mut ViewBuilder<'_>,
    key: u64,
    text: &str,
    size: f32,
    weight: u16,
    color: [u8; 4],
    monospace: bool,
) {
    let mut desc = RichTextLineDesc::new(Rect::ZERO, text, Vec::new())
        .with_default_color(color)
        .with_monospace(monospace);
    desc.base_style.font_size = size;
    desc.base_style.weight = weight;
    ui.rich_text_line(key, desc);
}

/// 在深色舞台上发射自动换行指定 RGBA8 颜色文本（跨浅/深主题恒定高对比）。
fn stage_text_wrapped(
    ui: &mut ViewBuilder<'_>,
    key: u64,
    text: &str,
    size: f32,
    weight: u16,
    color: [u8; 4],
) {
    let mut desc = RichTextLineDesc::new(Rect::ZERO, text, Vec::new())
        .with_default_color(color)
        .with_word_wrap(true);
    desc.base_style.font_size = size;
    desc.base_style.weight = weight;
    ui.rich_text_line(key, desc);
}

/// 解析 `#RRGGBB` 十六进制颜色为 sRGB 8-bit 三元组。
fn parse_hex_rgb(hex: &str) -> Option<[u8; 3]> {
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
fn blend_channel(a: u8, b: u8, t: f32) -> u8 {
    let mixed = f32::from(a) + (f32::from(b) - f32::from(a)) * t.clamp(0.0, 1.0);
    mixed.round().clamp(0.0, 255.0) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derive_aurora_palette_uses_default_indigo_cyan_when_accent_missing_or_invalid() {
        let default_pal = derive_aurora_palette(None);
        let invalid_pal = derive_aurora_palette(Some("not-a-hex"));
        assert_eq!(default_pal, invalid_pal);
        assert_eq!(default_pal.primary_glow[..3], DEFAULT_AURORA_PRIMARY);
        assert_eq!(default_pal.secondary_glow[..3], DEFAULT_AURORA_SECONDARY);
    }

    #[test]
    fn derive_aurora_palette_adapts_to_custom_manifest_accent() {
        let pal = derive_aurora_palette(Some("#FF6B00"));
        assert_eq!(pal.primary_glow[..3], [255, 107, 0]);
        assert_eq!(pal.primary_glow_edge[3], 0);
        assert_eq!(pal.eyebrow_text[0], 255);
        assert!(pal.eyebrow_text[1] > 107);
    }

    #[test]
    fn version_watermark_extracts_major_minor_cleanly() {
        assert_eq!(version_watermark("2.4.0"), "2.4");
        assert_eq!(version_watermark("v1.12.3-rc.1"), "1.12");
        assert_eq!(version_watermark("3"), "3");
        assert_eq!(version_watermark(""), "");
    }
}
