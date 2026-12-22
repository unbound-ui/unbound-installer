//! 静谧剧场（Editorial Noir / Ivory）左侧建筑感章节舞台模块。
//!
//! 左侧固定宽度舞台随系统/应用主题无缝切换象牙纸浅色（`#F4F4F1`）与静谧炭黑深色（`#121419`），
//! 纵向贯穿全窗高（与无边框透明覆盖标题栏零割裂），仅保留克制的左上角微弱大气径向辉光、
//! 几何单色应用徽标、超大细字重步骤数字（`01`..`05` / 安装实时百分比）、页面标题、
//! 2px 极细章节进度导轨以及底部版本与发行商落款。

use unbound_abi::{Align, Dim, Edges, Justify, NodeFlags, RawNodeDesc};
use unbound_app::ViewBuilder;
use unbound_asset::AssetId;
use unbound_math::{Rect, Vec2};
use unbound_theme::ThemeKind;
use unbound_widgets::{
    GradientDirection, GradientSurfaceDesc, ImageDesc, ObjectFit, RichTextLineDesc,
};

use crate::app::keys;
use crate::editorial_theme::{EditorialSurfaceColors, editorial_surface_colors};
use crate::i18n::UiStrings;
use crate::view_model::{WizardPage, WizardViewModel};

/// 左侧静谧剧场建筑感导轨的固定逻辑宽度（像素）。
pub(crate) const STAGE_WIDTH: f32 = 244.0;

/// 提取应用名首字符作为无自定义图标时的单色几何徽章单字标识。
fn app_monogram(app_name: &str) -> String {
    app_name
        .trim()
        .chars()
        .next()
        .map(|ch| ch.to_uppercase().collect::<String>())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "U".to_owned())
}

/// 渲染静谧剧场左侧建筑感品牌与章节舞台。
pub(crate) fn view_aurora_stage(
    vm: &WizardViewModel,
    theme: ThemeKind,
    icon_asset: Option<AssetId>,
    page_title: &str,
    s: &UiStrings,
    ui: &mut ViewBuilder<'_>,
) {
    let manifest = vm.manifest();
    let app = &manifest.app;
    let colors = editorial_surface_colors(theme, manifest.theme.accent_color.as_deref());

    let mut stage_desc = RawNodeDesc::container()
        .column()
        .width(Dim::px(STAGE_WIDTH))
        .height(Dim::percent(100.0))
        .fill_rgba(colors.rail_bg)
        .flags(NodeFlags::CLIP);
    stage_desc.flex_shrink = 0.0;
    stage_desc.min_width = Dim::px(STAGE_WIDTH);
    stage_desc.min_height = Dim::px(0.0);

    ui.container(keys::AURORA_STAGE, stage_desc, |stage| {
        // 背景层：克制的左上角单光源冷银微弱大气径向辉光。
        let glow_layout = RawNodeDesc::container()
            .absolute()
            .width(Dim::px(280.0))
            .height(Dim::px(280.0))
            .inset(Edges::ltrb(-84.0, -92.0, 0.0, 0.0));
        let mut glow = GradientSurfaceDesc::new(
            Rect::ZERO,
            GradientDirection::Radial,
            colors.rail_glow_center,
            colors.rail_glow_edge,
        );
        glow.exponent = 1.85;
        glow.z = 4;
        stage.gradient_surface_with_layout(13010, glow_layout, glow);

        // 右侧 1px 极细建筑分割线（仅绘制右边缘，避免四边描边造成的框感）。
        let right_rule = RawNodeDesc::container()
            .absolute()
            .width(Dim::px(1.0))
            .height(Dim::percent(100.0))
            .inset(Edges::ltrb(STAGE_WIDTH - 1.0, 0.0, 0.0, 0.0))
            .fill_rgba(colors.hairline);
        stage.container(13015, right_rule, |_| {});

        // 前景内容层：顶部品牌 + 中部超大细字重章节焦点 + 底部极简元信息落款。
        let mut fg_desc = RawNodeDesc::container()
            .column()
            .justify(Justify::SpaceBetween)
            .width(Dim::percent(100.0))
            .height(Dim::percent(100.0))
            .padding(Edges::ltrb(26.0, 28.0, 26.0, 24.0));
        fg_desc.flex_grow = 1.0;
        fg_desc.min_width = Dim::px(0.0);
        fg_desc.min_height = Dim::px(0.0);

        stage.container(13020, fg_desc, |fg| {
            // 1. 顶部克制品牌标识行（26×26 几何单色徽章或应用图标 + 应用名）。
            let mut brand_row = RawNodeDesc::container()
                .row()
                .align(Align::Center)
                .gap(10.0);
            brand_row.min_width = Dim::px(0.0);
            fg.container(13021, brand_row, |row| {
                render_brand_emblem(row, icon_asset, &app.name, colors);

                let mut meta_col = RawNodeDesc::container().column().gap(1.0);
                meta_col.flex_grow = 1.0;
                meta_col.flex_shrink = 1.0;
                meta_col.min_width = Dim::px(0.0);
                row.container(13025, meta_col, |meta| {
                    stage_text_wrapped(meta, 13026, &app.name, 13.5, 600, colors.ink_1);
                });
            });

            // 2. 中部编辑感视觉焦点：超大细字重数字 + 页面标题 + 等宽阶段眉标 + 2px 分段导轨。
            let mut hero_col = RawNodeDesc::container().column().gap(10.0);
            hero_col.min_width = Dim::px(0.0);
            fg.container(13030, hero_col, |hero| {
                let is_builtin = vm.active_custom_page().is_none();
                let (hero_num, hero_color) = if is_builtin && vm.page() == WizardPage::Installing {
                    (format!("{}%", vm.progress_percent()), colors.ink_1)
                } else if is_builtin && vm.page() == WizardPage::Error {
                    ("—".to_owned(), colors.danger)
                } else if is_builtin && vm.page() == WizardPage::Complete {
                    (format!("{:02}", vm.step_index()), colors.ok)
                } else {
                    (format!("{:02}", vm.step_index()), colors.ink_1)
                };

                let hero_size = if is_builtin && vm.page() == WizardPage::Installing {
                    44.0
                } else {
                    52.0
                };
                stage_text(hero, 13032, &hero_num, hero_size, 300, hero_color, true);

                let mut caption_col = RawNodeDesc::container().column().gap(4.0);
                caption_col.min_width = Dim::px(0.0);
                hero.container(13034, caption_col, |cap| {
                    stage_text_wrapped(cap, 13035, page_title, 18.0, 500, colors.ink_1);
                    let step_kicker =
                        format!("STEP {:02} / {:02}", vm.step_index(), vm.total_steps());
                    stage_text(cap, 13031, &step_kicker, 10.5, 500, colors.ink_3, true);
                    if is_builtin && vm.page() == WizardPage::Complete {
                        stage_text_wrapped(
                            cap,
                            13033,
                            s.complete_alert_title,
                            12.0,
                            400,
                            colors.ok,
                        );
                    }
                });

                // 2px 极细 5 段式章节进度导轨，紧贴章节说明下方。
                let mut rail_wrap = RawNodeDesc::container()
                    .column()
                    .width(Dim::percent(100.0))
                    .padding(Edges::ltrb(0.0, 6.0, 0.0, 0.0));
                rail_wrap.min_width = Dim::px(0.0);
                hero.container(13038, rail_wrap, |rw| {
                    render_chapter_rail(rw, vm.step_index(), vm.total_steps(), colors);
                });
            });

            // 3. 底部静谧元信息落款（版本 + 发行商）。
            let mut bottom_col = RawNodeDesc::container().column().gap(2.0);
            bottom_col.min_width = Dim::px(0.0);
            fg.container(13040, bottom_col, |bottom| {
                stage_text(
                    bottom,
                    13048,
                    &format!("v{}", app.version),
                    11.0,
                    500,
                    colors.ink_2,
                    true,
                );
                stage_text_wrapped(bottom, 13049, &app.publisher, 11.0, 400, colors.ink_3);
            });
        });
    });
}

/// 渲染左侧舞台顶部 26×26 几何单色徽章（有自定义图标时展示无框图标容器）。
fn render_brand_emblem(
    ui: &mut ViewBuilder<'_>,
    icon_asset: Option<AssetId>,
    app_name: &str,
    colors: EditorialSurfaceColors,
) {
    if let Some(asset_id) = icon_asset {
        let mut badge_desc = RawNodeDesc::container()
            .width(Dim::px(28.0))
            .height(Dim::px(28.0))
            .align(Align::Center)
            .justify(Justify::Center)
            .fill_rgba(colors.subtle_plane)
            .border_rgba(colors.hairline_strong, 1.0)
            .radius(5.0);
        badge_desc.flex_shrink = 0.0;
        ui.container(13022, badge_desc, |badge| {
            badge.image(
                keys::WELCOME_APP_ICON,
                ImageDesc::new(Rect::new(0.0, 0.0, 18.0, 18.0), Vec2::new(18.0, 18.0), 0)
                    .with_asset(asset_id)
                    .with_fit(ObjectFit::Contain)
                    .without_placeholder(),
            );
        });
    } else {
        let mut mono_box = RawNodeDesc::container()
            .width(Dim::px(26.0))
            .height(Dim::px(26.0))
            .align(Align::Center)
            .justify(Justify::Center)
            .fill_rgba(colors.monogram_bg)
            .radius(4.0)
            .flags(NodeFlags::CLIP);
        mono_box.flex_shrink = 0.0;
        ui.container(13022, mono_box, |badge| {
            stage_text(
                badge,
                13024,
                &app_monogram(app_name),
                12.5,
                700,
                colors.monogram_fg,
                false,
            );
        });
    }
}

/// 渲染 2px 极细分段章节进度导轨。
fn render_chapter_rail(
    ui: &mut ViewBuilder<'_>,
    step_index: usize,
    total_steps: usize,
    colors: EditorialSurfaceColors,
) {
    let count = total_steps.clamp(1, 8);
    let current = step_index.clamp(1, count);

    let mut rail_desc = RawNodeDesc::container()
        .row()
        .gap(5.0)
        .width(Dim::percent(100.0))
        .height(Dim::px(2.0));
    rail_desc.min_width = Dim::px(0.0);

    ui.container(keys::AURORA_RAIL, rail_desc, |rail| {
        for idx in 1..=count {
            let color = if idx < current {
                colors.rail_done
            } else if idx == current {
                colors.rail_current
            } else {
                colors.rail_idle
            };
            let mut seg = RawNodeDesc::container()
                .height(Dim::px(2.0))
                .fill_rgba(color)
                .radius(1.0);
            seg.flex_grow = 1.0;
            seg.min_width = Dim::px(0.0);
            rail.container(13041 + idx as u64, seg, |_| {});
        }
    });
}

/// 发射单行指定 RGBA8 颜色文本。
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

/// 发射自动换行指定 RGBA8 颜色文本。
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_monogram_extracts_uppercase_first_char_or_defaults_to_u() {
        assert_eq!(app_monogram("Unbound Studio"), "U");
        assert_eq!(app_monogram("  nebula"), "N");
        assert_eq!(app_monogram(""), "U");
    }
}
