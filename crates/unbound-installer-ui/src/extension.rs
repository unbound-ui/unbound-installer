//! 图形安装向导 L2 扩展接缝（`WizardExtension` 与 `CustomPageSpec`）。
//!
//! 允许自定义安装器在不 fork 向导外壳的前提下：
//! - 覆写任意内置向导页（如自定义品牌欢迎页或自定义安装选项页）；
//! - 在指定内置页面之后插入一个或多个自定义步骤页（如激活码校验、环境检测）；
//! - 拦截并处理自定义控件事件以及控制自定义页的“下一步”放行守卫。

use unbound_app::{AppContext, AppEvent, DirtyFlags, EventOutcome, ViewBuilder};

use crate::i18n::Language;
use crate::view_model::{WizardPage, WizardViewModel};

/// 自定义向导步骤页的声明元数据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomPageSpec {
    /// 自定义页面唯一标识符（不可为空，在单个扩展内唯一）。
    pub id: String,
    /// 自定义页面顶部展示标题。
    pub title: String,
    /// 指定该自定义页面紧跟在哪个内置 [`WizardPage`] 之后出现。
    pub insert_after: WizardPage,
}

impl CustomPageSpec {
    /// 构造一个新的自定义向导页声明。
    #[must_use]
    pub fn new(
        id: impl Into<String>,
        title: impl Into<String>,
        insert_after: WizardPage,
    ) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            insert_after,
        }
    }
}

/// 图形安装向导 L2 扩展接口。
///
/// 通过 `GuiLaunchConfig::extension` 或根包 `InstallerRuntimeBuilder::with_wizard_extension`
/// 注册到内置 Fluent 向导中。所有方法均提供无副作用默认实现，调用方只需按需覆写关心的钩子。
pub trait WizardExtension: Send + Sync {
    /// 声明需要插入向导流程的自定义页面列表（按返回顺序依次流转）。
    fn custom_pages(&self) -> Vec<CustomPageSpec> {
        Vec::new()
    }

    /// 尝试覆写某个内置向导页的渲染。
    ///
    /// 返回 `true` 表示扩展已接管该页渲染，内置默认渲染将被跳过；
    /// 返回 `false`（默认）则继续使用内置标准页面渲染。
    fn render_builtin_page(
        &self,
        page: WizardPage,
        vm: &WizardViewModel,
        lang: Language,
        ui: &mut ViewBuilder<'_>,
    ) -> bool {
        let _ = (page, vm, lang, ui);
        false
    }

    /// 渲染通过 [`Self::custom_pages`] 声明的自定义向导页主体内容。
    fn render_custom_page(
        &self,
        page_id: &str,
        vm: &WizardViewModel,
        lang: Language,
        ui: &mut ViewBuilder<'_>,
    ) {
        let _ = (page_id, vm, lang, ui);
    }

    /// 处理自定义页面或覆写页面中的控件事件。
    ///
    /// 若返回非 `DirtyFlags::NONE` 的 [`EventOutcome`]，向导将立即调度重绘。
    fn on_event(
        &self,
        event: &AppEvent,
        vm: &mut WizardViewModel,
        ctx: &mut AppContext,
    ) -> EventOutcome {
        let _ = (event, vm, ctx);
        EventOutcome::new(DirtyFlags::NONE)
    }

    /// 判定指定自定义页面当前是否允许点击“下一步”进入后续步骤（默认返回 `true`）。
    fn can_go_next(&self, page_id: &str, vm: &WizardViewModel) -> bool {
        let _ = (page_id, vm);
        true
    }
}
