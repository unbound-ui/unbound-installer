//! lang-allow: i18n 词条与多语言翻译文案，包含中/日/德/法等非英文字符串字面量
//!
//! 安装向导多语言国际化模块（`Language` 与 `UiStrings`）。
//!
//! 本模块采用零运行时外部依赖设计，所有静态文案以 `&'static str` 零分配常驻只读数据段，
//! 动态插值由强类型辅助方法完成，确保在所有支持语言下均无缺失键、无运行时 `unwrap`/`expect`。

use std::env;

/// 安装向导支持的界面语言枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Language {
    /// English（默认回退语言）。
    #[default]
    En,
    /// 简体中文（`zh-CN`）。
    ZhCn,
    /// 繁體中文（`zh-TW`）。
    ZhTw,
    /// 日本語（`ja`）。
    Ja,
    /// Deutsch（`de`）。
    De,
    /// Français（`fr`）。
    Fr,
}

/// 全部受支持语言的有序切片（供语言切换下拉菜单遍历渲染）。
const ALL_LANGUAGES: [Language; 6] = [
    Language::En,
    Language::ZhCn,
    Language::ZhTw,
    Language::Ja,
    Language::De,
    Language::Fr,
];

impl Language {
    /// 返回所有受支持语言的固定顺序切片。
    #[must_use]
    pub const fn all() -> &'static [Self] {
        &ALL_LANGUAGES
    }

    /// 返回语言的本地自称显示名称（用于语言切换菜单项）。
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::En => "English",
            Self::ZhCn => "简体中文",
            Self::ZhTw => "繁體中文",
            Self::Ja => "日本語",
            Self::De => "Deutsch",
            Self::Fr => "Français",
        }
    }

    /// 返回语言对应的 BCP-47 短代码（如 `"en"`、`"zh-CN"`、`"zh-TW"`）。
    #[must_use]
    pub const fn short_code(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::ZhCn => "zh-CN",
            Self::ZhTw => "zh-TW",
            Self::Ja => "ja",
            Self::De => "de",
            Self::Fr => "fr",
        }
    }

    /// 自动探测操作系统首选语言（Windows 优先读取 `GetUserDefaultLocaleName`，类 Unix 读取 POSIX 环境变量），
    /// 无法识别或不在支持列表时回退为 [`Language::En`]。
    #[must_use]
    pub fn detect_system() -> Self {
        const ENV_KEYS: [&str; 4] = ["LC_ALL", "LC_MESSAGES", "LANG", "LANGUAGE"];
        for key in ENV_KEYS {
            if let Ok(raw) = env::var(key) {
                // `LANGUAGE` 可能包含冒号分隔的候选列表（如 `zh_TW:zh_CN:en`）。
                for candidate in raw.split(':') {
                    if let Some(lang) = Self::from_locale_tag(candidate) {
                        return lang;
                    }
                }
            }
        }
        #[cfg(windows)]
        if let Some(win_locale) = detect_windows_user_locale()
            && let Some(lang) = Self::from_locale_tag(&win_locale)
        {
            return lang;
        }
        Self::En
    }

    /// 解析常见 POSIX、BCP-47 或 Windows CRT 区域标签并映射到受支持语言。
    ///
    /// 支持示例：`en_US.UTF-8`、`zh-CN`、`zh_Hans_CN`、`zh_TW`、`zh-Hant-HK`、
    /// `Chinese_China.936`、`Chinese_Taiwan.950`、`ja_JP.UTF-8`、`de-DE`、`fr_FR`。
    #[must_use]
    pub fn from_locale_tag(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        // 剥离编码后缀（`.UTF-8`）与修饰符（`@euro`）。
        let without_encoding = trimmed.split('.').next().unwrap_or(trimmed);
        let base = without_encoding
            .split('@')
            .next()
            .unwrap_or(without_encoding);
        let normalized = base.to_ascii_lowercase().replace('_', "-");
        if normalized.is_empty() || normalized == "c" || normalized == "posix" {
            return None;
        }

        if normalized == "zh" || normalized.starts_with("zh-") || normalized.starts_with("chinese")
        {
            if normalized.contains("hant")
                || normalized.contains("-tw")
                || normalized.contains("-hk")
                || normalized.contains("-mo")
                || normalized.contains("taiwan")
                || normalized.contains("hong-kong")
                || normalized.contains("hongkong")
                || normalized.contains("macao")
                || normalized.contains("macau")
                || normalized.contains("traditional")
            {
                return Some(Self::ZhTw);
            }
            return Some(Self::ZhCn);
        }

        if normalized == "ja" || normalized.starts_with("ja-") || normalized.starts_with("japanese")
        {
            return Some(Self::Ja);
        }
        if normalized == "de" || normalized.starts_with("de-") || normalized.starts_with("german") {
            return Some(Self::De);
        }
        if normalized == "fr" || normalized.starts_with("fr-") || normalized.starts_with("french") {
            return Some(Self::Fr);
        }
        if normalized == "en" || normalized.starts_with("en-") || normalized.starts_with("english")
        {
            return Some(Self::En);
        }

        None
    }

    /// 返回当前语言对应的静态强类型文案表引用。
    #[must_use]
    pub const fn strings(self) -> &'static UiStrings {
        match self {
            Self::En => &STRINGS_EN,
            Self::ZhCn => &STRINGS_ZH_CN,
            Self::ZhTw => &STRINGS_ZH_TW,
            Self::Ja => &STRINGS_JA,
            Self::De => &STRINGS_DE,
            Self::Fr => &STRINGS_FR,
        }
    }
}

/// 安装向导全页面强类型静态文案表。
/// 在 Windows 桌面端直接调用 `kernel32!GetUserDefaultLocaleName` 读取用户首选 BCP-47 区域标签（如 `zh-CN`）。
#[cfg(windows)]
fn detect_windows_user_locale() -> Option<String> {
    const LOCALE_NAME_MAX_LENGTH: usize = 85;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetUserDefaultLocaleName(lp_locale_name: *mut u16, cch_locale_name: i32) -> i32;
    }

    let mut buf = [0u16; LOCALE_NAME_MAX_LENGTH];
    // SAFETY: `buf` 指向有效可写 UTF-16 缓冲区，长度以元素数传入且不超出 `LOCALE_NAME_MAX_LENGTH`。
    let len = unsafe { GetUserDefaultLocaleName(buf.as_mut_ptr(), LOCALE_NAME_MAX_LENGTH as i32) };
    if len <= 1 {
        return None;
    }
    let slice = &buf[..(len as usize - 1)];
    Some(String::from_utf16_lossy(slice))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UiStrings {
    /// 窗口标题后缀（如 `"Setup"`）。
    pub window_title_suffix: &'static str,

    // --- 页面标题 ---
    /// 欢迎页标题。
    pub page_welcome: &'static str,
    /// 维护模式页标题。
    pub page_maintenance: &'static str,
    /// 许可协议页标题。
    pub page_license: &'static str,
    /// 安装选项页标题。
    pub page_options: &'static str,
    /// 卸载确认页标题。
    pub page_uninstall_confirm: &'static str,
    /// 安装执行页标题。
    pub page_installing: &'static str,
    /// 完成页标题。
    pub page_complete: &'static str,
    /// 错误页标题。
    pub page_error: &'static str,

    // --- 步骤条标签 ---
    /// 步骤条前缀（如 `"Step"`）。
    pub step_prefix: &'static str,
    /// 步骤条分隔词（如 `"of"`）。
    pub step_of: &'static str,
    /// 步骤条短标签：欢迎。
    pub step_welcome: &'static str,
    /// 步骤条短标签：维护。
    pub step_maintenance: &'static str,
    /// 步骤条短标签：协议。
    pub step_license: &'static str,
    /// 步骤条短标签：选项。
    pub step_options: &'static str,
    /// 步骤条短标签：卸载。
    pub step_uninstall: &'static str,
    /// 步骤条短标签：执行。
    pub step_installing: &'static str,
    /// 步骤条短标签：完成。
    pub step_complete: &'static str,

    // --- 欢迎页 ---
    /// 默认欢迎主标题模板前缀（与 `app_name` 拼接）。
    pub welcome_title_prefix: &'static str,
    /// 默认欢迎主标题模板后缀（与 `app_name` 拼接）。
    pub welcome_title_suffix: &'static str,
    /// 版本标签前缀（如 `"Version"`）。
    pub welcome_version_label: &'static str,
    /// 发布者连接词（如 `"by"`）。
    pub welcome_publisher_by: &'static str,
    /// 未检测到既有安装时的引导正文。
    pub welcome_default_guide: &'static str,
    /// 可升级提示标题。
    pub alert_upgrade_title: &'static str,
    /// 已安装同版本提示标题。
    pub alert_same_version_title: &'static str,
    /// 检测到更新版本（降级警告）提示标题。
    pub alert_downgrade_title: &'static str,

    // --- 维护模式页 ---
    /// 升级动作标题。
    pub maint_upgrade_title: &'static str,
    /// 升级动作说明。
    pub maint_upgrade_desc: &'static str,
    /// 修复动作标题。
    pub maint_repair_title: &'static str,
    /// 修复动作说明。
    pub maint_repair_desc: &'static str,
    /// 修改组件动作标题。
    pub maint_modify_title: &'static str,
    /// 修改组件动作说明。
    pub maint_modify_desc: &'static str,
    /// 卸载动作标题。
    pub maint_uninstall_title: &'static str,
    /// 卸载动作说明。
    pub maint_uninstall_desc: &'static str,
    /// 维护动作未选中按钮文案。
    pub btn_select: &'static str,
    /// 维护动作已选中按钮文案。
    pub btn_selected: &'static str,

    // --- 许可协议页 ---
    /// 许可协议阅读提示。
    pub license_instruction: &'static str,
    /// 清单未提供许可协议时的回退文案。
    pub license_empty_fallback: &'static str,
    /// 勾选同意许可协议复选框文案。
    pub license_accept_checkbox: &'static str,

    // --- 安装选项页 ---
    /// 安装作用域标题。
    pub scope_heading: &'static str,
    /// 当前用户作用域按钮文案。
    pub scope_current_user: &'static str,
    /// 所有用户（全机）作用域按钮文案。
    pub scope_all_users: &'static str,
    /// 目标安装目录标题。
    pub destination_heading: &'static str,
    /// 目标安装目录输入框占位符。
    pub destination_placeholder: &'static str,
    /// 目录浏览按钮文案。
    pub btn_browse: &'static str,
    /// 创建开始菜单快捷方式复选框文案。
    pub opt_create_start_menu_shortcuts: &'static str,
    /// 创建桌面快捷方式复选框文案。
    pub opt_create_desktop_shortcuts: &'static str,
    /// 加入 PATH 复选框文案。
    pub opt_add_to_path: &'static str,
    /// 组件列表区域标题。
    pub components_heading: &'static str,
    /// 预估磁盘空间前缀文案。
    pub estimated_space_label: &'static str,

    // --- 树形组件 ---
    /// 必选组件标签。
    pub component_required_badge: &'static str,
    /// 可选组件标签。
    pub component_optional_badge: &'static str,
    /// 展开组件分组提示。
    pub component_expand_tooltip: &'static str,
    /// 折叠组件分组提示。
    pub component_collapse_tooltip: &'static str,
    /// 全选组件按钮文案。
    pub component_select_all: &'static str,
    /// 仅保留必选组件按钮文案。
    pub component_deselect_optional: &'static str,
    /// 组件依赖自动联动说明。
    pub component_dependency_note: &'static str,

    // --- 路径校验错误提示 ---
    /// 路径为空错误。
    pub path_err_empty: &'static str,
    /// 非绝对路径错误。
    pub path_err_relative: &'static str,
    /// 路径包含非法字符错误。
    pub path_err_invalid_chars: &'static str,
    /// 目标目录不可写错误。
    pub path_err_not_writable: &'static str,
    /// 目标磁盘可用空间不足错误。
    pub path_err_insufficient_space: &'static str,
    /// 目标路径指向已有文件而非目录错误。
    pub path_err_is_file: &'static str,
    /// 目标路径为系统受保护目录错误。
    pub path_err_system_protected: &'static str,
    /// 目标路径超出系统长度限制错误。
    pub path_err_too_long: &'static str,

    // --- 卸载确认页（软件本体 / 缓存 / 用户数据三类） ---
    /// 卸载确认页主提示。
    pub uninstall_confirm_heading: &'static str,
    /// 卸载确认页风险警告。
    pub uninstall_confirm_warning: &'static str,
    /// 软件本体名称。
    pub uninstall_app_files_title: &'static str,
    /// 软件本体说明。
    pub uninstall_app_files_desc: &'static str,
    /// 软件本体必选卸载提示。
    pub uninstall_app_files_required_hint: &'static str,
    /// 缓存数据名称。
    pub uninstall_cache_title: &'static str,
    /// 缓存数据说明。
    pub uninstall_cache_desc: &'static str,
    /// 用户数据与配置名称。
    pub uninstall_user_data_title: &'static str,
    /// 用户数据与配置说明。
    pub uninstall_user_data_desc: &'static str,
    /// 用户数据删除不可恢复警告。
    pub uninstall_user_data_warning: &'static str,
    /// 预计释放空间总计前缀。
    pub uninstall_total_reclaim_label: &'static str,
    /// 目录大小计算中占位提示。
    pub uninstall_size_calculating: &'static str,
    /// 目录大小无法读取时的占位提示。
    pub uninstall_size_unknown: &'static str,
    /// 扫描遇到局部权限拒绝跳过部分条目时的提示模板（包含 `{count}` 占位符）。
    pub uninstall_size_partial_note: &'static str,

    // --- 安装执行页 ---
    /// 准备安装阶段文案。
    pub stage_preparing_install: &'static str,
    /// 准备升级阶段文案。
    pub stage_preparing_upgrade: &'static str,
    /// 准备修复阶段文案。
    pub stage_preparing_repair: &'static str,
    /// 准备修改组件阶段文案。
    pub stage_preparing_modify: &'static str,
    /// 准备卸载阶段文案。
    pub stage_preparing_uninstall: &'static str,
    /// 正在取消阶段文案。
    pub stage_cancelling: &'static str,
    /// 日志区等待首条任务提示。
    pub log_waiting_tasks: &'static str,
    /// 用户请求取消的日志记录。
    pub log_cancellation_requested: &'static str,
    /// 执行页底部等待提示。
    pub installing_please_wait: &'static str,

    // --- 完成页 ---
    /// 完成页成功提示标题。
    pub complete_alert_title: &'static str,
    /// 完成页底部引导提示。
    pub complete_footer_hint: &'static str,
    /// 安装完成阶段文案。
    pub complete_stage_install: &'static str,
    /// 升级完成阶段文案。
    pub complete_stage_upgrade: &'static str,
    /// 修复完成阶段文案。
    pub complete_stage_repair: &'static str,
    /// 修改完成阶段文案。
    pub complete_stage_modify: &'static str,
    /// 卸载完成阶段文案。
    pub complete_stage_uninstall: &'static str,
    /// 启动主应用复选框前缀。
    pub launch_app_prefix: &'static str,

    // --- 错误页 ---
    /// 错误页主提示标题。
    pub error_alert_title: &'static str,
    /// 缺失错误详情时的默认说明。
    pub error_default_detail: &'static str,
    /// 事务已自动回滚说明。
    pub error_rolled_back_note: &'static str,
    /// 未执行回滚或无法自动回滚说明。
    pub error_no_rollback_note: &'static str,

    // --- 通用按钮与窗口控制无障碍文案 ---
    /// 上一步按钮。
    pub btn_back: &'static str,
    /// 下一步按钮。
    pub btn_next: &'static str,
    /// 安装按钮。
    pub btn_install: &'static str,
    /// 升级按钮。
    pub btn_upgrade: &'static str,
    /// 修复按钮。
    pub btn_repair: &'static str,
    /// 应用更改按钮。
    pub btn_apply: &'static str,
    /// 卸载按钮。
    pub btn_uninstall: &'static str,
    /// 取消按钮。
    pub btn_cancel: &'static str,
    /// 正在取消状态按钮。
    pub btn_cancelling: &'static str,
    /// 关闭按钮。
    pub btn_close: &'static str,
    /// 完成按钮。
    pub btn_finish: &'static str,
    /// 重试按钮。
    pub btn_retry: &'static str,
    /// 关闭运行中程序并重试按钮。
    pub btn_close_and_retry: &'static str,
    /// 检测到运行中程序告警标题。
    pub error_running_process_title: &'static str,
    /// 检测到运行中程序操作提示。
    pub error_running_process_hint: &'static str,
    /// 标题栏最小化按钮无障碍文案。
    pub caption_minimize: &'static str,
    /// 标题栏最大化按钮无障碍文案。
    pub caption_maximize: &'static str,
    /// 标题栏还原按钮无障碍文案。
    pub caption_restore: &'static str,
    /// 标题栏关闭按钮无障碍文案。
    pub caption_close: &'static str,

    // --- 语言切换菜单 ---
    /// 标题栏语言切换按钮提示（Tooltip 与无障碍名称）。
    pub language_menu_tooltip: &'static str,
    /// 语言菜单分组标题。
    pub language_menu_title: &'static str,
}

impl UiStrings {
    /// 构造与当前界面语言同步的 [`unbound_widgets::PathPickerLabels`]，
    /// 同步本地化路径选择器的宽态浏览按钮、窄态提示、目录占位符与静态校验提示文案。
    #[must_use]
    pub fn path_picker_labels(&self) -> unbound_widgets::PathPickerLabels {
        unbound_widgets::PathPickerLabels {
            placeholder_directory: self.destination_placeholder.to_owned(),
            browse_label: self.btn_browse.to_owned(),
            browse_tooltip: self.btn_browse.to_owned(),
            error_empty: self.path_err_empty.to_owned(),
            error_control_character: self.path_err_invalid_chars.to_owned(),
            error_invalid_character: self.path_err_invalid_chars.to_owned(),
            error_trailing_dot_or_space: self.path_err_invalid_chars.to_owned(),
            error_reserved_device_name: self.path_err_invalid_chars.to_owned(),
            ..unbound_widgets::PathPickerLabels::default()
        }
    }

    /// 格式化窗口标题（如 `"MyApp Setup"` / `"MyApp 安装程序"`）。
    #[must_use]
    pub fn window_title(&self, app_name: &str) -> String {
        format!("{app_name} {}", self.window_title_suffix)
    }

    /// 格式化顶部步骤条副标题（如 `"MyApp 1.0.0  |  Step 1 of 4"`）。
    #[must_use]
    pub fn step_indicator(
        &self,
        app_name: &str,
        version: &str,
        step: usize,
        total: usize,
    ) -> String {
        if self.step_of.is_empty() {
            format!(
                "{app_name} {version}  |  {} {step}/{total}",
                self.step_prefix
            )
        } else {
            format!(
                "{app_name} {version}  |  {} {step} {} {total}",
                self.step_prefix, self.step_of
            )
        }
    }

    /// 格式化默认欢迎主标题。
    #[must_use]
    pub fn welcome_title(&self, app_name: &str) -> String {
        let mut out = String::new();
        if !self.welcome_title_prefix.is_empty() {
            out.push_str(self.welcome_title_prefix);
            out.push(' ');
        }
        out.push_str(app_name);
        if !self.welcome_title_suffix.is_empty() {
            out.push(' ');
            out.push_str(self.welcome_title_suffix);
        }
        out
    }

    /// 格式化默认欢迎副标题（版本与发布者）。
    #[must_use]
    pub fn welcome_subtitle(&self, version: &str, publisher: &str) -> String {
        format!(
            "{} {version} {} {publisher}",
            self.welcome_version_label, self.welcome_publisher_by
        )
    }

    /// 格式化检测到可升级旧版本的提示正文。
    #[must_use]
    pub fn upgrade_available_message(&self, lang: Language, current: &str, target: &str) -> String {
        match lang {
            Language::En => format!(
                "Version {current} is currently installed. You can upgrade to {target} or manage the installation."
            ),
            Language::ZhCn => {
                format!("当前已安装版本 {current}。您可以升级到 {target} 或管理现有安装。")
            }
            Language::ZhTw => {
                format!("目前已安裝版本 {current}。您可以升級至 {target} 或管理現有安裝。")
            }
            Language::Ja => format!(
                "現在バージョン {current} がインストールされています。{target} へアップグレードするか、既存のインストールを管理できます。"
            ),
            Language::De => format!(
                "Version {current} ist derzeit installiert. Sie können auf {target} aktualisieren oder die Installation verwalten."
            ),
            Language::Fr => format!(
                "La version {current} est actuellement installée. Vous pouvez mettre à niveau vers {target} ou gérer l'installation."
            ),
        }
    }

    /// 格式化检测到同版本已安装的提示正文。
    #[must_use]
    pub fn same_version_message(&self, lang: Language, version: &str) -> String {
        match lang {
            Language::En => format!(
                "Version {version} is already installed. Continue to repair, modify, or uninstall."
            ),
            Language::ZhCn => {
                format!("版本 {version} 已经安装。继续操作可进行修复、修改组件或卸载。")
            }
            Language::ZhTw => {
                format!("版本 {version} 已經安裝。繼續操作可進行修復、修改元件或解除安裝。")
            }
            Language::Ja => format!(
                "バージョン {version} は既にインストールされています。修復、変更、またはアンインストールを続行できます。"
            ),
            Language::De => format!(
                "Version {version} ist bereits installiert. Fahren Sie fort, um zu reparieren, zu ändern oder zu deinstallieren."
            ),
            Language::Fr => format!(
                "La version {version} est déjà installée. Continuez pour réparer, modifier ou désinstaller."
            ),
        }
    }

    /// 格式化检测到更高版本已安装（降级警告）的提示正文。
    #[must_use]
    pub fn downgrade_detected_message(
        &self,
        lang: Language,
        current: &str,
        target: &str,
    ) -> String {
        match lang {
            Language::En => format!(
                "A newer version ({current}) is installed compared to this package ({target})."
            ),
            Language::ZhCn => {
                format!("系统中已安装更新的版本（{current}），高于当前安装包版本（{target}）。")
            }
            Language::ZhTw => {
                format!("系統中已安裝較新的版本（{current}），高於目前安裝套件版本（{target}）。")
            }
            Language::Ja => format!(
                "このパッケージ（{target}）より新しいバージョン（{current}）が既にインストールされています。"
            ),
            Language::De => format!(
                "Es ist bereits eine neuere Version ({current}) als dieses Paket ({target}) installiert."
            ),
            Language::Fr => format!(
                "Une version plus récente ({current}) est déjà installée par rapport à ce paquet ({target})."
            ),
        }
    }

    /// 格式化预估磁盘占用空间提示（如 `"Estimated space: 120.5 MB"`）。
    #[must_use]
    pub fn estimated_space(&self, formatted_size: &str) -> String {
        format!("{} {formatted_size}", self.estimated_space_label)
    }

    /// 格式化树形组件行标签（含必选标记与占用大小）。
    #[must_use]
    pub fn component_label(&self, name: &str, formatted_size: &str, required: bool) -> String {
        if required {
            format!(
                "{name} ({}, {formatted_size})",
                self.component_required_badge
            )
        } else {
            format!("{name} ({formatted_size})")
        }
    }

    /// 格式化卸载确认页单个清理项标题与大小提示（如 `"Cache files (42.8 MB)"`）。
    #[must_use]
    pub fn uninstall_item_with_size(&self, title: &str, size_hint: &str) -> String {
        format!("{title} ({size_hint})")
    }

    /// 格式化卸载确认页预计释放总空间提示。
    #[must_use]
    pub fn uninstall_total_reclaim(&self, formatted_size: &str) -> String {
        format!("{} {formatted_size}", self.uninstall_total_reclaim_label)
    }

    /// 格式化完成页“启动主应用”复选框文案。
    #[must_use]
    pub fn launch_app(&self, app_name: &str) -> String {
        format!("{} {app_name}", self.launch_app_prefix)
    }

    /// 格式化完成页安装成功摘要。
    #[must_use]
    pub fn complete_summary_install(
        &self,
        lang: Language,
        app_name: &str,
        version: &str,
        dir: &str,
    ) -> String {
        match lang {
            Language::En => format!("{app_name} {version} has been installed to {dir}."),
            Language::ZhCn => format!("{app_name} {version} 已成功安装至 {dir}。"),
            Language::ZhTw => format!("{app_name} {version} 已成功安裝至 {dir}。"),
            Language::Ja => format!("{app_name} {version} が {dir} にインストールされました。"),
            Language::De => format!("{app_name} {version} wurde in {dir} installiert."),
            Language::Fr => format!("{app_name} {version} a été installé dans {dir}."),
        }
    }

    /// 格式化完成页升级成功摘要。
    #[must_use]
    pub fn complete_summary_upgrade(
        &self,
        lang: Language,
        app_name: &str,
        version: &str,
        dir: &str,
    ) -> String {
        match lang {
            Language::En => {
                format!("{app_name} has been upgraded to version {version} in {dir}.")
            }
            Language::ZhCn => format!("{app_name} 已在 {dir} 升级至版本 {version}。"),
            Language::ZhTw => format!("{app_name} 已於 {dir} 升級至版本 {version}。"),
            Language::Ja => {
                format!("{app_name} は {dir} でバージョン {version} にアップグレードされました。")
            }
            Language::De => {
                format!("{app_name} wurde in {dir} auf Version {version} aktualisiert.")
            }
            Language::Fr => {
                format!("{app_name} a été mis à niveau vers la version {version} dans {dir}.")
            }
        }
    }

    /// 格式化完成页修复成功摘要。
    #[must_use]
    pub fn complete_summary_repair(&self, lang: Language, app_name: &str, dir: &str) -> String {
        match lang {
            Language::En => format!("{app_name} has been repaired in {dir}."),
            Language::ZhCn => format!("{app_name} 已在 {dir} 完成修复。"),
            Language::ZhTw => format!("{app_name} 已於 {dir} 完成修復。"),
            Language::Ja => format!("{app_name} は {dir} で修復されました。"),
            Language::De => format!("{app_name} wurde in {dir} repariert."),
            Language::Fr => format!("{app_name} a été réparé dans {dir}."),
        }
    }

    /// 格式化完成页修改组件成功摘要。
    #[must_use]
    pub fn complete_summary_modify(&self, lang: Language, app_name: &str, dir: &str) -> String {
        match lang {
            Language::En => format!("{app_name} components have been updated in {dir}."),
            Language::ZhCn => format!("{app_name} 的组件已在 {dir} 更新完成。"),
            Language::ZhTw => format!("{app_name} 的元件已於 {dir} 更新完成。"),
            Language::Ja => format!("{app_name} のコンポーネントが {dir} で更新されました。"),
            Language::De => format!("Die Komponenten von {app_name} wurden in {dir} aktualisiert."),
            Language::Fr => format!("Les composants de {app_name} ont été mis à jour dans {dir}."),
        }
    }

    /// 格式化完成页卸载成功摘要。
    #[must_use]
    pub fn complete_summary_uninstall(&self, lang: Language, app_name: &str) -> String {
        match lang {
            Language::En => format!("{app_name} has been removed from your computer."),
            Language::ZhCn => format!("{app_name} 已从您的计算机中卸载。"),
            Language::ZhTw => format!("{app_name} 已從您的電腦中解除安裝。"),
            Language::Ja => format!("{app_name} はお使いのコンピューターから削除されました。"),
            Language::De => format!("{app_name} wurde von Ihrem Computer entfernt."),
            Language::Fr => format!("{app_name} a été supprimé de votre ordinateur."),
        }
    }

    /// 格式化完成页通用兜底摘要。
    #[must_use]
    pub fn complete_summary_generic(&self, lang: Language, app_name: &str) -> String {
        match lang {
            Language::En => format!("{app_name} setup has finished."),
            Language::ZhCn => format!("{app_name} 安装向导已完成。"),
            Language::ZhTw => format!("{app_name} 安裝精靈已完成。"),
            Language::Ja => format!("{app_name} のセットアップが完了しました。"),
            Language::De => format!("Die Einrichtung von {app_name} wurde abgeschlossen."),
            Language::Fr => format!("L'installation de {app_name} est terminée."),
        }
    }
}

/// 英文（English）文案表。
const STRINGS_EN: UiStrings = UiStrings {
    window_title_suffix: "Setup",

    page_welcome: "Welcome",
    page_maintenance: "Maintenance",
    page_license: "License Agreement",
    page_options: "Installation Options",
    page_uninstall_confirm: "Confirm Uninstall",
    page_installing: "Installing",
    page_complete: "Complete",
    page_error: "Installation Failed",

    step_prefix: "Step",
    step_of: "of",
    step_welcome: "Welcome",
    step_maintenance: "Maintenance",
    step_license: "License",
    step_options: "Options",
    step_uninstall: "Uninstall",
    step_installing: "Progress",
    step_complete: "Finish",

    welcome_title_prefix: "Welcome to",
    welcome_title_suffix: "Setup",
    welcome_version_label: "Version",
    welcome_publisher_by: "by",
    welcome_default_guide: "This wizard will guide you through installing the application on your computer.",
    alert_upgrade_title: "Upgrade Available",
    alert_same_version_title: "Existing Installation Found",
    alert_downgrade_title: "Newer Version Detected",

    maint_upgrade_title: "Upgrade",
    maint_upgrade_desc: "Update the existing installation to the latest version while keeping settings.",
    maint_repair_title: "Repair",
    maint_repair_desc: "Reinstall missing or corrupted files and restore shortcuts.",
    maint_modify_title: "Modify",
    maint_modify_desc: "Add or remove optional application components.",
    maint_uninstall_title: "Uninstall",
    maint_uninstall_desc: "Remove the application, shortcuts, and registered entries from this computer.",
    btn_select: "Select",
    btn_selected: "Selected",

    license_instruction: "Please read the following license agreement carefully before continuing.",
    license_empty_fallback: "No license agreement provided.",
    license_accept_checkbox: "I accept the license agreement",

    scope_heading: "Installation Scope",
    scope_current_user: "Current User",
    scope_all_users: "All Users",
    destination_heading: "Destination Folder",
    destination_placeholder: "Select installation directory...",
    btn_browse: "Browse...",
    opt_create_start_menu_shortcuts: "Create Start Menu shortcut",
    opt_create_desktop_shortcuts: "Create Desktop shortcut",
    opt_add_to_path: "Add to PATH",
    components_heading: "Components",
    estimated_space_label: "Estimated space:",

    component_required_badge: "Required",
    component_optional_badge: "Optional",
    component_expand_tooltip: "Expand group",
    component_collapse_tooltip: "Collapse group",
    component_select_all: "Select all",
    component_deselect_optional: "Required only",
    component_dependency_note: "Required dependencies are selected automatically.",

    path_err_empty: "Installation folder cannot be empty.",
    path_err_relative: "Please enter an absolute folder path.",
    path_err_invalid_chars: "The path contains unsupported characters.",
    path_err_not_writable: "Cannot write to the selected folder. Choose another location or run as administrator.",
    path_err_insufficient_space: "There is not enough free disk space on the target drive.",
    path_err_is_file: "The selected path points to an existing file instead of a folder.",
    path_err_system_protected: "Installing directly into a protected system root directory is not allowed.",
    path_err_too_long: "The installation path exceeds the maximum length allowed by the system.",

    uninstall_confirm_heading: "Choose which items to remove from this computer:",
    uninstall_confirm_warning: "Selected items will be permanently deleted during uninstallation.",
    uninstall_app_files_title: "Application files",
    uninstall_app_files_desc: "Core binaries, libraries, shortcuts, and system registration entries.",
    uninstall_app_files_required_hint: "Always removed",
    uninstall_cache_title: "Cache & temporary files",
    uninstall_cache_desc: "Downloaded assets, shader caches, thumbnails, and temporary logs.",
    uninstall_user_data_title: "User data & settings",
    uninstall_user_data_desc: "Preferences, saved workspaces, profiles, and local databases.",
    uninstall_user_data_warning: "Warning: Removing user data cannot be undone.",
    uninstall_total_reclaim_label: "Estimated space to free:",
    uninstall_size_calculating: "Calculating...",
    uninstall_size_unknown: "Size unavailable",
    uninstall_size_partial_note: "Skipped {count} inaccessible item(s); shown sizes are partial totals.",

    stage_preparing_install: "Preparing installation...",
    stage_preparing_upgrade: "Preparing upgrade...",
    stage_preparing_repair: "Preparing repair...",
    stage_preparing_modify: "Preparing modification...",
    stage_preparing_uninstall: "Preparing uninstallation...",
    stage_cancelling: "Cancelling installation...",
    log_waiting_tasks: "Waiting for installation tasks...",
    log_cancellation_requested: "Cancellation requested by user",
    installing_please_wait: "Please wait...",

    complete_alert_title: "Setup Completed",
    complete_footer_hint: "Click Finish to exit Setup.",
    complete_stage_install: "Installation completed",
    complete_stage_upgrade: "Upgrade completed",
    complete_stage_repair: "Repair completed",
    complete_stage_modify: "Modification completed",
    complete_stage_uninstall: "Uninstallation completed",
    launch_app_prefix: "Launch",

    error_alert_title: "Setup Did Not Complete",
    error_default_detail: "An unexpected error occurred during setup.",
    error_rolled_back_note: "All partial changes were automatically rolled back to keep your system clean.",
    error_no_rollback_note: "No rollback was required or changes could not be reverted automatically.",

    btn_back: "Back",
    btn_next: "Next",
    btn_install: "Install",
    btn_upgrade: "Upgrade",
    btn_repair: "Repair",
    btn_apply: "Apply",
    btn_uninstall: "Uninstall",
    btn_cancel: "Cancel",
    btn_cancelling: "Cancelling...",
    btn_close: "Close",
    btn_finish: "Finish",
    btn_retry: "Retry",
    btn_close_and_retry: "Close & Retry",
    error_running_process_title: "Application Currently Running",
    error_running_process_hint: "The following running application(s) must be closed before continuing. Close them manually or click Close & Retry:",
    caption_minimize: "Minimize window",
    caption_maximize: "Maximize window",
    caption_restore: "Restore window",
    caption_close: "Close window",

    language_menu_tooltip: "Switch language",
    language_menu_title: "Language",
};

/// 简体中文（`zh-CN`）文案表。
const STRINGS_ZH_CN: UiStrings = UiStrings {
    window_title_suffix: "安装程序",

    page_welcome: "欢迎",
    page_maintenance: "维护安装",
    page_license: "许可协议",
    page_options: "安装选项",
    page_uninstall_confirm: "确认卸载",
    page_installing: "正在执行",
    page_complete: "完成",
    page_error: "安装失败",

    step_prefix: "步骤",
    step_of: "",
    step_welcome: "欢迎",
    step_maintenance: "维护",
    step_license: "协议",
    step_options: "选项",
    step_uninstall: "卸载",
    step_installing: "进度",
    step_complete: "完成",

    welcome_title_prefix: "欢迎使用",
    welcome_title_suffix: "安装向导",
    welcome_version_label: "版本",
    welcome_publisher_by: "发布者：",
    welcome_default_guide: "本向导将引导您在本计算机上完成应用程序的安装。",
    alert_upgrade_title: "发现可用升级",
    alert_same_version_title: "检测到已有安装",
    alert_downgrade_title: "检测到更新版本",

    maint_upgrade_title: "升级",
    maint_upgrade_desc: "将现有安装更新至最新版本，同时保留原有配置。",
    maint_repair_title: "修复",
    maint_repair_desc: "重新安装缺失或损坏的文件并恢复快捷方式。",
    maint_modify_title: "修改",
    maint_modify_desc: "添加或移除应用程序的可选组件。",
    maint_uninstall_title: "卸载",
    maint_uninstall_desc: "从此计算机移除应用程序、快捷方式及系统注册项。",
    btn_select: "选择",
    btn_selected: "已选择",

    license_instruction: "继续之前，请仔细阅读以下许可协议。",
    license_empty_fallback: "未提供许可协议内容。",
    license_accept_checkbox: "我已阅读并同意许可协议",

    scope_heading: "安装范围",
    scope_current_user: "仅当前用户",
    scope_all_users: "所有用户",
    destination_heading: "目标安装目录",
    destination_placeholder: "请选择安装目录...",
    btn_browse: "浏览...",
    opt_create_start_menu_shortcuts: "创建开始菜单快捷方式",
    opt_create_desktop_shortcuts: "创建桌面快捷方式",
    opt_add_to_path: "添加到 PATH 环境变量",
    components_heading: "安装组件",
    estimated_space_label: "预计占用空间：",

    component_required_badge: "必选",
    component_optional_badge: "可选",
    component_expand_tooltip: "展开组件分组",
    component_collapse_tooltip: "折叠组件分组",
    component_select_all: "全选",
    component_deselect_optional: "仅选必选",
    component_dependency_note: "所需的依赖组件会自动联动勾选。",

    path_err_empty: "安装目录不能为空。",
    path_err_relative: "请输入有效的绝对路径。",
    path_err_invalid_chars: "路径包含系统不支持的非法字符。",
    path_err_not_writable: "无法写入所选目录，请更换位置或以管理员身份运行。",
    path_err_insufficient_space: "目标磁盘可用空间不足。",
    path_err_is_file: "所选路径指向一个已存在的文件，而非目录。",
    path_err_system_protected: "不允许直接安装到受保护的系统根目录。",
    path_err_too_long: "安装路径超出系统允许的最大长度。",

    uninstall_confirm_heading: "请选择需要从此计算机移除的项目：",
    uninstall_confirm_warning: "卸载过程中将永久删除所选项目。",
    uninstall_app_files_title: "软件本体",
    uninstall_app_files_desc: "程序主文件、运行库、快捷方式及系统注册信息。",
    uninstall_app_files_required_hint: "必选移除",
    uninstall_cache_title: "缓存与临时文件",
    uninstall_cache_desc: "下载缓存、着色器缓存、缩略图与临时日志。",
    uninstall_user_data_title: "用户数据与配置",
    uninstall_user_data_desc: "个人偏好设置、工作区配置、档案与本地数据库。",
    uninstall_user_data_warning: "注意：删除用户数据后无法恢复。",
    uninstall_total_reclaim_label: "预计释放空间：",
    uninstall_size_calculating: "正在计算大小...",
    uninstall_size_unknown: "大小未知",
    uninstall_size_partial_note: "已跳过 {count} 个无权限访问的条目，当前显示为已统计到的局部体积。",

    stage_preparing_install: "正在准备安装...",
    stage_preparing_upgrade: "正在准备升级...",
    stage_preparing_repair: "正在准备修复...",
    stage_preparing_modify: "正在准备修改...",
    stage_preparing_uninstall: "正在准备卸载...",
    stage_cancelling: "正在取消操作...",
    log_waiting_tasks: "正在等待任务启动...",
    log_cancellation_requested: "用户请求取消操作",
    installing_please_wait: "请稍候...",

    complete_alert_title: "操作已完成",
    complete_footer_hint: "点击“完成”退出向导。",
    complete_stage_install: "安装已完成",
    complete_stage_upgrade: "升级已完成",
    complete_stage_repair: "修复已完成",
    complete_stage_modify: "修改已完成",
    complete_stage_uninstall: "卸载已完成",
    launch_app_prefix: "启动",

    error_alert_title: "操作未能完成",
    error_default_detail: "执行过程中发生未知错误。",
    error_rolled_back_note: "所有部分更改已自动回滚，系统保持整洁状态。",
    error_no_rollback_note: "无需回滚或部分更改未能自动还原。",

    btn_back: "上一步",
    btn_next: "下一步",
    btn_install: "安装",
    btn_upgrade: "升级",
    btn_repair: "修复",
    btn_apply: "应用",
    btn_uninstall: "卸载",
    btn_cancel: "取消",
    btn_cancelling: "正在取消...",
    btn_close: "关闭",
    btn_finish: "完成",
    btn_retry: "重试",
    btn_close_and_retry: "关闭程序并重试",
    error_running_process_title: "检测到程序正在运行",
    error_running_process_hint: "以下程序正在运行并占用目标文件，请手动关闭或点击「关闭程序并重试」由安装程序自动关闭后继续：",
    caption_minimize: "最小化窗口",
    caption_maximize: "最大化窗口",
    caption_restore: "还原窗口",
    caption_close: "关闭窗口",

    language_menu_tooltip: "切换界面语言",
    language_menu_title: "界面语言",
};

/// 繁體中文（`zh-TW`）文案表。
const STRINGS_ZH_TW: UiStrings = UiStrings {
    window_title_suffix: "安裝程式",

    page_welcome: "歡迎",
    page_maintenance: "維護安裝",
    page_license: "授權合約",
    page_options: "安裝選項",
    page_uninstall_confirm: "確認解除安裝",
    page_installing: "正在執行",
    page_complete: "完成",
    page_error: "安裝失敗",

    step_prefix: "步驟",
    step_of: "",
    step_welcome: "歡迎",
    step_maintenance: "維護",
    step_license: "授權",
    step_options: "選項",
    step_uninstall: "解除安裝",
    step_installing: "進度",
    step_complete: "完成",

    welcome_title_prefix: "歡迎使用",
    welcome_title_suffix: "安裝精靈",
    welcome_version_label: "版本",
    welcome_publisher_by: "發行者：",
    welcome_default_guide: "本精靈將引導您在這部電腦上完成應用程式的安裝。",
    alert_upgrade_title: "發現可用升級",
    alert_same_version_title: "偵測到現有安裝",
    alert_downgrade_title: "偵測到較新版本",

    maint_upgrade_title: "升級",
    maint_upgrade_desc: "將現有安裝更新至最新版本，同時保留既有設定。",
    maint_repair_title: "修復",
    maint_repair_desc: "重新安裝遺失或損毀的檔案並還原捷徑。",
    maint_modify_title: "修改",
    maint_modify_desc: "新增或移除應用程式的選用元件。",
    maint_uninstall_title: "解除安裝",
    maint_uninstall_desc: "從這部電腦移除應用程式、捷徑及系統登錄項目。",
    btn_select: "選擇",
    btn_selected: "已選擇",

    license_instruction: "繼續之前，請仔細閱讀以下授權合約。",
    license_empty_fallback: "未提供授權合約內容。",
    license_accept_checkbox: "我已閱讀並同意授權合約",

    scope_heading: "安裝範圍",
    scope_current_user: "僅限目前使用者",
    scope_all_users: "所有使用者",
    destination_heading: "目標安裝資料夾",
    destination_placeholder: "請選擇安裝目錄...",
    btn_browse: "瀏覽...",
    opt_create_start_menu_shortcuts: "建立開始功能表捷徑",
    opt_create_desktop_shortcuts: "建立桌面捷徑",
    opt_add_to_path: "加入 PATH 環境變數",
    components_heading: "安裝元件",
    estimated_space_label: "預估所需空間：",

    component_required_badge: "必選",
    component_optional_badge: "選用",
    component_expand_tooltip: "展開元件群組",
    component_collapse_tooltip: "摺疊元件群組",
    component_select_all: "全選",
    component_deselect_optional: "僅選必選",
    component_dependency_note: "必要的相依元件將會自動連動勾選。",

    path_err_empty: "安裝資料夾不得為空。",
    path_err_relative: "請輸入有效的絕對路徑。",
    path_err_invalid_chars: "路徑包含系統不支援的無效字元。",
    path_err_not_writable: "無法寫入所選資料夾，請更換位置或以系統管理員身分執行。",
    path_err_insufficient_space: "目標磁碟的可用空間不足。",
    path_err_is_file: "所選路徑指向現有檔案，而非資料夾。",
    path_err_system_protected: "不允許直接安裝至受保護的系統根目錄。",
    path_err_too_long: "安裝路徑超出系統允許的最大長度。",

    uninstall_confirm_heading: "請選擇要從這部電腦移除的項目：",
    uninstall_confirm_warning: "解除安裝過程中將永久刪除所選項目。",
    uninstall_app_files_title: "軟體本體",
    uninstall_app_files_desc: "主程式檔案、執行階段函式庫、捷徑及系統登錄資訊。",
    uninstall_app_files_required_hint: "必選移除",
    uninstall_cache_title: "快取與暫存檔",
    uninstall_cache_desc: "下載快取、著色器快取、縮圖與暫存記錄檔。",
    uninstall_user_data_title: "使用者資料與設定",
    uninstall_user_data_desc: "偏好設定、工作區設定、設定檔與本機資料庫。",
    uninstall_user_data_warning: "警告：刪除使用者資料後無法復原。",
    uninstall_total_reclaim_label: "預估釋放空間：",
    uninstall_size_calculating: "正在計算大小...",
    uninstall_size_unknown: "無法取得大小",
    uninstall_size_partial_note: "已略過 {count} 個無法存取的項目，目前顯示為已統計的局部大小。",

    stage_preparing_install: "正在準備安裝...",
    stage_preparing_upgrade: "正在準備升級...",
    stage_preparing_repair: "正在準備修復...",
    stage_preparing_modify: "正在準備修改...",
    stage_preparing_uninstall: "正在準備解除安裝...",
    stage_cancelling: "正在取消作業...",
    log_waiting_tasks: "正在等待作業啟動...",
    log_cancellation_requested: "使用者要求取消作業",
    installing_please_wait: "請稍候...",

    complete_alert_title: "作業已完成",
    complete_footer_hint: "按一下「完成」以結束安裝精靈。",
    complete_stage_install: "安裝已完成",
    complete_stage_upgrade: "升級已完成",
    complete_stage_repair: "修復已完成",
    complete_stage_modify: "修改已完成",
    complete_stage_uninstall: "解除安裝已完成",
    launch_app_prefix: "啟動",

    error_alert_title: "作業未能完成",
    error_default_detail: "執行過程中發生未預期的錯誤。",
    error_rolled_back_note: "所有部分變更已自動復原，系統維持整潔狀態。",
    error_no_rollback_note: "無需復原或部分變更無法自動還原。",

    btn_back: "上一步",
    btn_next: "下一步",
    btn_install: "安裝",
    btn_upgrade: "升級",
    btn_repair: "修復",
    btn_apply: "套用",
    btn_uninstall: "解除安裝",
    btn_cancel: "取消",
    btn_cancelling: "正在取消...",
    btn_close: "關閉",
    btn_finish: "完成",
    btn_retry: "重試",
    btn_close_and_retry: "關閉程式並重試",
    error_running_process_title: "偵測到程式正在執行",
    error_running_process_hint: "以下程式正在執行並佔用目標檔案，請手動關閉或點擊「關閉程式並重試」由安裝程式自動關閉後繼續：",
    caption_minimize: "最小化視窗",
    caption_maximize: "最大化視窗",
    caption_restore: "還原視窗",
    caption_close: "關閉視窗",

    language_menu_tooltip: "切換介面語言",
    language_menu_title: "介面語言",
};

/// 日语（`ja`）文案表。
const STRINGS_JA: UiStrings = UiStrings {
    window_title_suffix: "セットアップ",

    page_welcome: "ようこそ",
    page_maintenance: "メンテナンス",
    page_license: "使用許諾契約",
    page_options: "インストールオプション",
    page_uninstall_confirm: "アンインストールの確認",
    page_installing: "実行中",
    page_complete: "完了",
    page_error: "インストールに失敗しました",

    step_prefix: "ステップ",
    step_of: "",
    step_welcome: "開始",
    step_maintenance: "保守",
    step_license: "規約",
    step_options: "設定",
    step_uninstall: "削除",
    step_installing: "進行",
    step_complete: "完了",

    welcome_title_prefix: "",
    welcome_title_suffix: "セットアップへようこそ",
    welcome_version_label: "バージョン",
    welcome_publisher_by: "発行元:",
    welcome_default_guide: "このウィザードでは、お使いのコンピューターへのアプリケーションのインストールを案内します。",
    alert_upgrade_title: "アップグレード可能",
    alert_same_version_title: "既存のインストールを検出",
    alert_downgrade_title: "より新しいバージョンを検出",

    maint_upgrade_title: "アップグレード",
    maint_upgrade_desc: "設定を保持したまま、既存のインストールを最新バージョンへ更新します。",
    maint_repair_title: "修復",
    maint_repair_desc: "不足または破損したファイルを再インストールし、ショートカットを復元します。",
    maint_modify_title: "変更",
    maint_modify_desc: "オプションのコンポーネントを追加または削除します。",
    maint_uninstall_title: "アンインストール",
    maint_uninstall_desc: "このコンピューターからアプリケーション、ショートカット、登録情報を削除します。",
    btn_select: "選択",
    btn_selected: "選択中",

    license_instruction: "続行する前に、以下の使用許諾契約書をよくお読みください。",
    license_empty_fallback: "使用許諾契約書は提供されていません。",
    license_accept_checkbox: "使用許諾契約に同意する",

    scope_heading: "インストール範囲",
    scope_current_user: "現在のユーザーのみ",
    scope_all_users: "すべてのユーザー",
    destination_heading: "インストール先フォルダー",
    destination_placeholder: "インストール先ディレクトリを選択...",
    btn_browse: "参照...",
    opt_create_start_menu_shortcuts: "スタートメニューにショートカットを作成",
    opt_create_desktop_shortcuts: "デスクトップにショートカットを作成",
    opt_add_to_path: "PATH 環境変数に追加",
    components_heading: "コンポーネント",
    estimated_space_label: "推定必要容量:",

    component_required_badge: "必須",
    component_optional_badge: "オプション",
    component_expand_tooltip: "グループを展開",
    component_collapse_tooltip: "グループを折りたたむ",
    component_select_all: "すべて選択",
    component_deselect_optional: "必須のみ",
    component_dependency_note: "必要な依存コンポーネントは自動的に選択されます。",

    path_err_empty: "インストール先フォルダーを入力してください。",
    path_err_relative: "有効な絶対パスを指定してください。",
    path_err_invalid_chars: "パスに使用できない文字が含まれています。",
    path_err_not_writable: "選択したフォルダーに書き込めません。別の場所を選ぶか管理者として実行してください。",
    path_err_insufficient_space: "対象ドライブの空き容量が不足しています。",
    path_err_is_file: "指定されたパスはフォルダーではなく既存のファイルを指しています。",
    path_err_system_protected: "保護されたシステムルートディレクトリへの直接インストールはできません。",
    path_err_too_long: "インストールパスがシステムの上限長を超えています。",

    uninstall_confirm_heading: "このコンピューターから削除する項目を選択してください:",
    uninstall_confirm_warning: "選択した項目はアンインストール時に完全に削除されます。",
    uninstall_app_files_title: "ソフトウェア本体",
    uninstall_app_files_desc: "実行ファイル、ライブラリ、ショートカット、システム登録情報。",
    uninstall_app_files_required_hint: "必ず削除",
    uninstall_cache_title: "キャッシュ・一時ファイル",
    uninstall_cache_desc: "ダウンロードキャッシュ、シェーダーキャッシュ、サムネイル、一時ログ。",
    uninstall_user_data_title: "ユーザーデータ・設定",
    uninstall_user_data_desc: "環境設定、ワークスペース、プロファイル、ローカルデータベース。",
    uninstall_user_data_warning: "警告: ユーザーデータの削除は元に戻せません。",
    uninstall_total_reclaim_label: "解放予定容量:",
    uninstall_size_calculating: "計算中...",
    uninstall_size_unknown: "サイズ不明",
    uninstall_size_partial_note: "アクセスできない {count} 件の項目をスキップしました。表示サイズは部分的な合計です。",

    stage_preparing_install: "インストールを準備しています...",
    stage_preparing_upgrade: "アップグレードを準備しています...",
    stage_preparing_repair: "修復を準備しています...",
    stage_preparing_modify: "変更を準備しています...",
    stage_preparing_uninstall: "アンインストールを準備しています...",
    stage_cancelling: "キャンセルしています...",
    log_waiting_tasks: "処理の開始を待っています...",
    log_cancellation_requested: "ユーザーによりキャンセルが要求されました",
    installing_please_wait: "しばらくお待ちください...",

    complete_alert_title: "セットアップ完了",
    complete_footer_hint: "「完了」をクリックしてセットアップを終了します。",
    complete_stage_install: "インストールが完了しました",
    complete_stage_upgrade: "アップグレードが完了しました",
    complete_stage_repair: "修復が完了しました",
    complete_stage_modify: "変更が完了しました",
    complete_stage_uninstall: "アンインストールが完了しました",
    launch_app_prefix: "起動:",

    error_alert_title: "セットアップを完了できませんでした",
    error_default_detail: "セットアップ中に予期しないエラーが発生しました。",
    error_rolled_back_note: "途中の変更はすべて自動的にロールバックされました。",
    error_no_rollback_note: "ロールバックは不要だったか、一部の変更を自動復元できませんでした。",

    btn_back: "戻る",
    btn_next: "次へ",
    btn_install: "インストール",
    btn_upgrade: "アップグレード",
    btn_repair: "修復",
    btn_apply: "適用",
    btn_uninstall: "アンインストール",
    btn_cancel: "キャンセル",
    btn_cancelling: "キャンセル中...",
    btn_close: "閉じる",
    btn_finish: "完了",
    btn_retry: "再試行",
    btn_close_and_retry: "終了して再試行",
    error_running_process_title: "アプリケーションが実行中です",
    error_running_process_hint: "続行する前に以下の実行中アプリケーションを終了する必要があります。手動で閉じるか「終了して再試行」をクリックしてください：",
    caption_minimize: "ウィンドウを最小化",
    caption_maximize: "ウィンドウを最大化",
    caption_restore: "ウィンドウを元に戻す",
    caption_close: "ウィンドウを閉じる",

    language_menu_tooltip: "言語を切り替え",
    language_menu_title: "言語",
};

/// 德语（`de`）文案表。
const STRINGS_DE: UiStrings = UiStrings {
    window_title_suffix: "Setup",

    page_welcome: "Willkommen",
    page_maintenance: "Wartung",
    page_license: "Lizenzvereinbarung",
    page_options: "Installationsoptionen",
    page_uninstall_confirm: "Deinstallation bestätigen",
    page_installing: "Wird ausgeführt",
    page_complete: "Abgeschlossen",
    page_error: "Installation fehlgeschlagen",

    step_prefix: "Schritt",
    step_of: "von",
    step_welcome: "Start",
    step_maintenance: "Wartung",
    step_license: "Lizenz",
    step_options: "Optionen",
    step_uninstall: "Entfernen",
    step_installing: "Fortschritt",
    step_complete: "Fertig",

    welcome_title_prefix: "Willkommen beim",
    welcome_title_suffix: "Setup",
    welcome_version_label: "Version",
    welcome_publisher_by: "von",
    welcome_default_guide: "Dieser Assistent führt Sie durch die Installation der Anwendung auf Ihrem Computer.",
    alert_upgrade_title: "Aktualisierung verfügbar",
    alert_same_version_title: "Vorhandene Installation gefunden",
    alert_downgrade_title: "Neuere Version erkannt",

    maint_upgrade_title: "Aktualisieren",
    maint_upgrade_desc: "Bestehende Installation unter Beibehaltung der Einstellungen auf die neueste Version aktualisieren.",
    maint_repair_title: "Reparieren",
    maint_repair_desc: "Fehlende oder beschädigte Dateien neu installieren und Verknüpfungen wiederherstellen.",
    maint_modify_title: "Ändern",
    maint_modify_desc: "Optionale Anwendungskomponenten hinzufügen oder entfernen.",
    maint_uninstall_title: "Deinstallieren",
    maint_uninstall_desc: "Anwendung, Verknüpfungen und Systemeinträge von diesem Computer entfernen.",
    btn_select: "Auswählen",
    btn_selected: "Ausgewählt",

    license_instruction: "Bitte lesen Sie die folgende Lizenzvereinbarung sorgfältig durch, bevor Sie fortfahren.",
    license_empty_fallback: "Keine Lizenzvereinbarung vorhanden.",
    license_accept_checkbox: "Ich akzeptiere die Lizenzvereinbarung",

    scope_heading: "Installationsbereich",
    scope_current_user: "Aktueller Benutzer",
    scope_all_users: "Alle Benutzer",
    destination_heading: "Zielordner",
    destination_placeholder: "Installationsverzeichnis auswählen...",
    btn_browse: "Durchsuchen...",
    opt_create_start_menu_shortcuts: "Startmenü-Verknüpfung erstellen",
    opt_create_desktop_shortcuts: "Desktop-Verknüpfung erstellen",
    opt_add_to_path: "Zu PATH hinzufügen",
    components_heading: "Komponenten",
    estimated_space_label: "Geschätzter Speicherplatz:",

    component_required_badge: "Erforderlich",
    component_optional_badge: "Optional",
    component_expand_tooltip: "Gruppe erweitern",
    component_collapse_tooltip: "Gruppe einklappen",
    component_select_all: "Alle auswählen",
    component_deselect_optional: "Nur erforderliche",
    component_dependency_note: "Erforderliche Abhängigkeiten werden automatisch ausgewählt.",

    path_err_empty: "Der Installationsordner darf nicht leer sein.",
    path_err_relative: "Bitte geben Sie einen absoluten Ordnerpfad an.",
    path_err_invalid_chars: "Der Pfad enthält nicht unterstützte Zeichen.",
    path_err_not_writable: "In den ausgewählten Ordner kann nicht geschrieben werden. Wählen Sie einen anderen Ort oder starten Sie als Administrator.",
    path_err_insufficient_space: "Auf dem Ziellaufwerk ist nicht genügend freier Speicherplatz vorhanden.",
    path_err_is_file: "Der angegebene Pfad verweist auf eine vorhandene Datei statt auf einen Ordner.",
    path_err_system_protected: "Eine Installation direkt in ein geschütztes Systemstammverzeichnis ist nicht zulässig.",
    path_err_too_long: "Der Installationspfad überschreitet die maximal zulässige Systemlänge.",

    uninstall_confirm_heading: "Wählen Sie die Elemente aus, die entfernt werden sollen:",
    uninstall_confirm_warning: "Ausgewählte Elemente werden bei der Deinstallation dauerhaft gelöscht.",
    uninstall_app_files_title: "Anwendungsdateien",
    uninstall_app_files_desc: "Programmdateien, Bibliotheken, Verknüpfungen und Systemeinträge.",
    uninstall_app_files_required_hint: "Wird immer entfernt",
    uninstall_cache_title: "Cache & temporäre Dateien",
    uninstall_cache_desc: "Heruntergeladene Daten, Shader-Caches, Vorschaubilder und temporäre Protokolle.",
    uninstall_user_data_title: "Benutzerdaten & Einstellungen",
    uninstall_user_data_desc: "Einstellungen, Arbeitsbereiche, Profile und lokale Datenbanken.",
    uninstall_user_data_warning: "Warnung: Das Entfernen von Benutzerdaten kann nicht rückgängig gemacht werden.",
    uninstall_total_reclaim_label: "Voraussichtlich freigegebener Speicher:",
    uninstall_size_calculating: "Wird berechnet...",
    uninstall_size_unknown: "Größe nicht verfügbar",
    uninstall_size_partial_note: "{count} nicht zugängliche Einträge übersprungen; angezeigte Größen sind Teilsummen.",

    stage_preparing_install: "Installation wird vorbereitet...",
    stage_preparing_upgrade: "Aktualisierung wird vorbereitet...",
    stage_preparing_repair: "Reparatur wird vorbereitet...",
    stage_preparing_modify: "Änderung wird vorbereitet...",
    stage_preparing_uninstall: "Deinstallation wird vorbereitet...",
    stage_cancelling: "Vorgang wird abgebrochen...",
    log_waiting_tasks: "Warten auf Installationsaufgaben...",
    log_cancellation_requested: "Abbruch durch Benutzer angefordert",
    installing_please_wait: "Bitte warten...",

    complete_alert_title: "Setup abgeschlossen",
    complete_footer_hint: "Klicken Sie auf „Fertigstellen“, um das Setup zu beenden.",
    complete_stage_install: "Installation abgeschlossen",
    complete_stage_upgrade: "Aktualisierung abgeschlossen",
    complete_stage_repair: "Reparatur abgeschlossen",
    complete_stage_modify: "Änderung abgeschlossen",
    complete_stage_uninstall: "Deinstallation abgeschlossen",
    launch_app_prefix: "Starten:",

    error_alert_title: "Setup konnte nicht abgeschlossen werden",
    error_default_detail: "Während des Setups ist ein unerwarteter Fehler aufgetreten.",
    error_rolled_back_note: "Alle Teiländerungen wurden automatisch rückgängig gemacht.",
    error_no_rollback_note: "Kein Rollback erforderlich oder Änderungen konnten nicht automatisch zurückgesetzt werden.",

    btn_back: "Zurück",
    btn_next: "Weiter",
    btn_install: "Installieren",
    btn_upgrade: "Aktualisieren",
    btn_repair: "Reparieren",
    btn_apply: "Anwenden",
    btn_uninstall: "Deinstallieren",
    btn_cancel: "Abbrechen",
    btn_cancelling: "Wird abgebrochen...",
    btn_close: "Schließen",
    btn_finish: "Fertigstellen",
    btn_retry: "Erneut versuchen",
    btn_close_and_retry: "Schließen & erneut versuchen",
    error_running_process_title: "Anwendung wird derzeit ausgeführt",
    error_running_process_hint: "Die folgenden laufenden Anwendungen müssen vor dem Fortfahren geschlossen werden. Schließen Sie sie manuell oder klicken Sie auf Schließen & erneut versuchen:",
    caption_minimize: "Fenster minimieren",
    caption_maximize: "Fenster maximieren",
    caption_restore: "Fenster wiederherstellen",
    caption_close: "Fenster schließen",

    language_menu_tooltip: "Sprache wechseln",
    language_menu_title: "Sprache",
};

/// 法语（`fr`）文案表。
const STRINGS_FR: UiStrings = UiStrings {
    window_title_suffix: "Installation",

    page_welcome: "Bienvenue",
    page_maintenance: "Maintenance",
    page_license: "Contrat de licence",
    page_options: "Options d'installation",
    page_uninstall_confirm: "Confirmer la désinstallation",
    page_installing: "En cours",
    page_complete: "Terminé",
    page_error: "Échec de l'installation",

    step_prefix: "Étape",
    step_of: "sur",
    step_welcome: "Accueil",
    step_maintenance: "Maintenance",
    step_license: "Licence",
    step_options: "Options",
    step_uninstall: "Suppression",
    step_installing: "Progression",
    step_complete: "Fin",

    welcome_title_prefix: "Bienvenue dans l'assistant",
    welcome_title_suffix: "",
    welcome_version_label: "Version",
    welcome_publisher_by: "par",
    welcome_default_guide: "Cet assistant va vous guider tout au long de l'installation de l'application sur votre ordinateur.",
    alert_upgrade_title: "Mise à niveau disponible",
    alert_same_version_title: "Installation existante détectée",
    alert_downgrade_title: "Version plus récente détectée",

    maint_upgrade_title: "Mettre à niveau",
    maint_upgrade_desc: "Mettre à jour l'installation existante vers la dernière version tout en conservant les paramètres.",
    maint_repair_title: "Réparer",
    maint_repair_desc: "Réinstaller les fichiers manquants ou corrompus et restaurer les raccourcis.",
    maint_modify_title: "Modifier",
    maint_modify_desc: "Ajouter ou supprimer des composants facultatifs de l'application.",
    maint_uninstall_title: "Désinstaller",
    maint_uninstall_desc: "Supprimer l'application, les raccourcis et les entrées système de cet ordinateur.",
    btn_select: "Sélectionner",
    btn_selected: "Sélectionné",

    license_instruction: "Veuillez lire attentivement le contrat de licence suivant avant de continuer.",
    license_empty_fallback: "Aucun contrat de licence fourni.",
    license_accept_checkbox: "J'accepte le contrat de licence",

    scope_heading: "Portée de l'installation",
    scope_current_user: "Utilisateur actuel",
    scope_all_users: "Tous les utilisateurs",
    destination_heading: "Dossier de destination",
    destination_placeholder: "Sélectionner le répertoire d'installation...",
    btn_browse: "Parcourir...",
    opt_create_start_menu_shortcuts: "Créer un raccourci dans le menu Démarrer",
    opt_create_desktop_shortcuts: "Créer un raccourci sur le Bureau",
    opt_add_to_path: "Ajouter au PATH",
    components_heading: "Composants",
    estimated_space_label: "Espace estimé :",

    component_required_badge: "Requis",
    component_optional_badge: "Facultatif",
    component_expand_tooltip: "Développer le groupe",
    component_collapse_tooltip: "Réduire le groupe",
    component_select_all: "Tout sélectionner",
    component_deselect_optional: "Requis uniquement",
    component_dependency_note: "Les dépendances requises sont sélectionnées automatiquement.",

    path_err_empty: "Le dossier d'installation ne peut pas être vide.",
    path_err_relative: "Veuillez saisir un chemin de dossier absolu.",
    path_err_invalid_chars: "Le chemin contient des caractères non pris en charge.",
    path_err_not_writable: "Impossible d'écrire dans le dossier sélectionné. Choisissez un autre emplacement ou exécutez en tant qu'administrateur.",
    path_err_insufficient_space: "L'espace disque disponible sur le lecteur cible est insuffisant.",
    path_err_is_file: "Le chemin sélectionné pointe vers un fichier existant et non vers un dossier.",
    path_err_system_protected: "L'installation directe dans un répertoire système racine protégé n'est pas autorisée.",
    path_err_too_long: "Le chemin d'installation dépasse la longueur maximale autorisée par le système.",

    uninstall_confirm_heading: "Choisissez les éléments à supprimer de cet ordinateur :",
    uninstall_confirm_warning: "Les éléments sélectionnés seront définitivement supprimés lors de la désinstallation.",
    uninstall_app_files_title: "Fichiers de l'application",
    uninstall_app_files_desc: "Exécutables principaux, bibliothèques, raccourcis et entrées système.",
    uninstall_app_files_required_hint: "Toujours supprimé",
    uninstall_cache_title: "Cache et fichiers temporaires",
    uninstall_cache_desc: "Ressources téléchargées, caches de shaders, vignettes et journaux temporaires.",
    uninstall_user_data_title: "Données utilisateur et paramètres",
    uninstall_user_data_desc: "Préférences, espaces de travail, profils et bases de données locales.",
    uninstall_user_data_warning: "Avertissement : la suppression des données utilisateur est irréversible.",
    uninstall_total_reclaim_label: "Espace libéré estimé :",
    uninstall_size_calculating: "Calcul en cours...",
    uninstall_size_unknown: "Taille indisponible",
    uninstall_size_partial_note: "{count} élément(s) inaccessible(s) ignoré(s) ; les tailles affichées sont partielles.",

    stage_preparing_install: "Préparation de l'installation...",
    stage_preparing_upgrade: "Préparation de la mise à niveau...",
    stage_preparing_repair: "Préparation de la réparation...",
    stage_preparing_modify: "Préparation de la modification...",
    stage_preparing_uninstall: "Préparation de la désinstallation...",
    stage_cancelling: "Annulation en cours...",
    log_waiting_tasks: "En attente des tâches d'installation...",
    log_cancellation_requested: "Annulation demandée par l'utilisateur",
    installing_please_wait: "Veuillez patienter...",

    complete_alert_title: "Installation terminée",
    complete_footer_hint: "Cliquez sur Terminer pour quitter l'assistant.",
    complete_stage_install: "Installation terminée",
    complete_stage_upgrade: "Mise à niveau terminée",
    complete_stage_repair: "Réparation terminée",
    complete_stage_modify: "Modification terminée",
    complete_stage_uninstall: "Désinstallation terminée",
    launch_app_prefix: "Lancer",

    error_alert_title: "L'installation n'a pas pu se terminer",
    error_default_detail: "Une erreur inattendue s'est produite lors de l'installation.",
    error_rolled_back_note: "Toutes les modifications partielles ont été annulées automatiquement.",
    error_no_rollback_note: "Aucune restauration n'était nécessaire ou les modifications n'ont pas pu être annulées automatiquement.",

    btn_back: "Précédent",
    btn_next: "Suivant",
    btn_install: "Installer",
    btn_upgrade: "Mettre à niveau",
    btn_repair: "Réparer",
    btn_apply: "Appliquer",
    btn_uninstall: "Désinstaller",
    btn_cancel: "Annuler",
    btn_cancelling: "Annulation...",
    btn_close: "Fermer",
    btn_finish: "Terminer",
    btn_retry: "Réessayer",
    btn_close_and_retry: "Fermer et réessayer",
    error_running_process_title: "Application en cours d'exécution",
    error_running_process_hint: "Les applications suivantes doivent être fermées avant de continuer. Fermez-les manuellement ou cliquez sur Fermer et réessayer :",
    caption_minimize: "Réduire la fenêtre",
    caption_maximize: "Agrandir la fenêtre",
    caption_restore: "Restaurer la fenêtre",
    caption_close: "Fermer la fenêtre",

    language_menu_tooltip: "Changer de langue",
    language_menu_title: "Langue",
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_languages_have_non_empty_core_strings() {
        assert_eq!(Language::all().len(), 6);
        for &lang in Language::all() {
            assert!(!lang.display_name().is_empty());
            assert!(!lang.short_code().is_empty());
            let s = lang.strings();
            assert!(!s.page_welcome.is_empty());
            assert!(!s.page_maintenance.is_empty());
            assert!(!s.page_license.is_empty());
            assert!(!s.page_options.is_empty());
            assert!(!s.page_uninstall_confirm.is_empty());
            assert!(!s.page_installing.is_empty());
            assert!(!s.page_complete.is_empty());
            assert!(!s.page_error.is_empty());
            assert!(!s.uninstall_app_files_title.is_empty());
            assert!(!s.uninstall_cache_title.is_empty());
            assert!(!s.uninstall_user_data_title.is_empty());
            assert!(!s.path_err_empty.is_empty());
            assert!(!s.language_menu_tooltip.is_empty());
        }
    }

    #[test]
    fn locale_tag_parsing_covers_posix_bcp47_and_windows_tags() {
        assert_eq!(Language::from_locale_tag("en_US.UTF-8"), Some(Language::En));
        assert_eq!(
            Language::from_locale_tag("zh_CN.UTF-8"),
            Some(Language::ZhCn)
        );
        assert_eq!(
            Language::from_locale_tag("zh-Hans-CN"),
            Some(Language::ZhCn)
        );
        assert_eq!(
            Language::from_locale_tag("Chinese_China.936"),
            Some(Language::ZhCn)
        );
        assert_eq!(
            Language::from_locale_tag("zh_TW.UTF-8"),
            Some(Language::ZhTw)
        );
        assert_eq!(
            Language::from_locale_tag("zh-Hant-HK"),
            Some(Language::ZhTw)
        );
        assert_eq!(
            Language::from_locale_tag("Chinese_Taiwan.950"),
            Some(Language::ZhTw)
        );
        assert_eq!(Language::from_locale_tag("ja_JP.UTF-8"), Some(Language::Ja));
        assert_eq!(Language::from_locale_tag("de_DE@euro"), Some(Language::De));
        assert_eq!(Language::from_locale_tag("fr-CA"), Some(Language::Fr));
        assert_eq!(Language::from_locale_tag("C"), None);
        assert_eq!(Language::from_locale_tag("POSIX"), None);
        assert_eq!(Language::from_locale_tag(""), None);
    }

    #[test]
    fn formatted_messages_include_dynamic_values() {
        for &lang in Language::all() {
            let s = lang.strings();
            let title = s.window_title("MyApp");
            assert!(title.contains("MyApp"));
            let step = s.step_indicator("MyApp", "1.2.3", 2, 5);
            assert!(step.contains("1.2.3"));
            assert!(step.contains('2'));
            assert!(step.contains('5'));
            let summary = s.complete_summary_install(lang, "MyApp", "1.2.3", "/opt/dunting");
            assert!(summary.contains("MyApp"));
            assert!(summary.contains("/opt/dunting"));
        }
    }

    #[test]
    fn path_picker_labels_localize_browse_button_and_errors() {
        for &lang in Language::all() {
            let s = lang.strings();
            let desc = unbound_widgets::PathPickerDesc::directory("")
                .with_labels(s.path_picker_labels())
                .with_auto_validate(true);
            assert_eq!(desc.effective_browse_label(), s.btn_browse);
            assert_eq!(desc.effective_browse_tooltip(), s.btn_browse);
            assert_eq!(desc.placeholder, s.destination_placeholder);
            let (_, err_msg) = desc.effective_validation("");
            assert_eq!(err_msg.as_deref(), Some(s.path_err_empty));
        }
        let zh = Language::ZhCn.strings();
        let zh_desc = unbound_widgets::PathPickerDesc::directory("C:\\App")
            .with_labels(zh.path_picker_labels());
        assert_eq!(zh_desc.effective_browse_label(), "浏览...");
    }
}
