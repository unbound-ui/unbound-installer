//! 安装向导多语言国际化模块（基于 `unbound-i18n` 与 `unbound-i18n-codegen`）。
//!
//! 词条单一真相源位于 `crates/unbound-installer-ui/locales/*.toml`（内置 7 语种：
//! `en-US` / `zh-CN` / `zh-TW` / `ja-JP` / `ko-KR` / `de-DE` / `fr-FR`），由 `build.rs`
//! 调用 `unbound-i18n-codegen` 在编译期校验完整性、占位符一致性与繁简脚本隔离，并生成
//! 零分配静态 `Copy` 结构 [`UiStrings`]。

use std::env;

pub use unbound_i18n::{Locale, normalize_bcp47_tag};

include!(concat!(env!("OUT_DIR"), "/i18n_generated.rs"));

/// 自动探测操作系统首选语言（Windows 优先读取 `GetUserDefaultLocaleName`，类 Unix 读取 POSIX 环境变量），
/// 无法识别或不在支持列表时回退为 [`Locale::EnUs`]。
#[must_use]
pub fn detect_system_locale() -> Locale {
    const ENV_KEYS: [&str; 4] = ["LC_ALL", "LC_MESSAGES", "LANG", "LANGUAGE"];
    for key in ENV_KEYS {
        if let Ok(raw) = env::var(key) {
            // `LANGUAGE` 可能包含冒号分隔的候选列表（如 `zh_TW:zh_CN:en`）。
            for candidate in raw.split(':') {
                if let Some(locale) = from_locale_tag(candidate) {
                    return locale;
                }
            }
        }
    }
    #[cfg(windows)]
    if let Some(win_locale) = detect_windows_user_locale()
        && let Some(locale) = from_locale_tag(&win_locale)
    {
        return locale;
    }
    Locale::EnUs
}

/// 解析常见 POSIX、BCP-47 或 Windows CRT 区域标签并映射到 [`Locale`]。
///
/// 复用 [`unbound_i18n::normalize_bcp47_tag`] 与 [`Locale::from_tag`]，并补充 Windows CRT
/// 别名映射（如 `chs`、`cht`、`Chinese_China.936`、`Chinese_Taiwan.950`、`Korean_Korea.949`）。
#[must_use]
pub fn from_locale_tag(raw: &str) -> Option<Locale> {
    let normalized = normalize_bcp47_tag(raw);
    if normalized.is_empty() {
        return None;
    }

    if normalized == "chs" {
        return Some(Locale::ZhCn);
    }
    if normalized == "cht" {
        return Some(Locale::ZhTw);
    }
    if normalized.starts_with("chinese") {
        if normalized.contains("hant")
            || normalized.contains("taiwan")
            || normalized.contains("hong-kong")
            || normalized.contains("hongkong")
            || normalized.contains("macao")
            || normalized.contains("macau")
            || normalized.contains("traditional")
        {
            return Some(Locale::ZhTw);
        }
        return Some(Locale::ZhCn);
    }
    if normalized.starts_with("japanese") {
        return Some(Locale::JaJp);
    }
    if normalized.starts_with("korean") {
        return Some(Locale::KoKr);
    }
    if normalized.starts_with("german") {
        return Some(Locale::DeDe);
    }
    if normalized.starts_with("french") {
        return Some(Locale::FrFr);
    }
    if normalized.starts_with("english") {
        return Some(Locale::EnUs);
    }

    let primary = normalized.split('-').next().unwrap_or("");
    if matches!(primary, "en" | "zh" | "ja" | "ko" | "de" | "fr") {
        return Some(Locale::from_tag(&normalized));
    }

    None
}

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

impl UiStrings {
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
        self.fmt_step_indicator(app_name, step, total, version)
    }

    /// 格式化默认欢迎主标题。
    #[must_use]
    pub fn welcome_title(&self, app_name: &str) -> String {
        self.fmt_welcome_title(app_name)
    }

    /// 格式化默认欢迎副标题（版本与发布者）。
    #[must_use]
    pub fn welcome_subtitle(&self, version: &str, publisher: &str) -> String {
        format!(
            "{} {version} {} {publisher}",
            self.welcome_version_label, self.welcome_publisher_by
        )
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_seven_locales_have_non_empty_core_strings_and_script_isolation() {
        assert_eq!(Locale::ALL.len(), 7);
        let en = UiStrings::for_locale(Locale::EnUs);
        let zh_cn = UiStrings::for_locale(Locale::ZhCn);
        let zh_tw = UiStrings::for_locale(Locale::ZhTw);

        type CatalogField = (&'static str, fn(&UiStrings) -> &str);
        let fields: &[CatalogField] = &[
            ("page_welcome", |s| s.page_welcome),
            ("page_maintenance", |s| s.page_maintenance),
            ("page_license", |s| s.page_license),
            ("page_options", |s| s.page_options),
            ("page_uninstall_confirm", |s| s.page_uninstall_confirm),
            ("page_installing", |s| s.page_installing),
            ("page_complete", |s| s.page_complete),
            ("page_error", |s| s.page_error),
            ("uninstall_app_files_title", |s| s.uninstall_app_files_title),
            ("uninstall_cache_title", |s| s.uninstall_cache_title),
            ("uninstall_user_data_title", |s| s.uninstall_user_data_title),
            ("path_err_empty", |s| s.path_err_empty),
            ("language_menu_tooltip", |s| s.language_menu_tooltip),
            ("window_title_suffix", |s| s.window_title_suffix),
            ("btn_browse", |s| s.btn_browse),
            ("btn_install", |s| s.btn_install),
            ("btn_uninstall", |s| s.btn_uninstall),
            ("destination_placeholder", |s| s.destination_placeholder),
        ];

        for locale in Locale::ALL {
            assert!(!locale.display_name().is_empty());
            assert!(!locale.tag().is_empty());
            let s = UiStrings::for_locale(locale);
            for (key, getter) in fields {
                assert!(!getter(&s).is_empty(), "empty `{key}` for {locale:?}");
            }
        }

        // 繁简隔离：以下术语在台湾繁体与大陆简体间必须严格不同。
        let isolated_fields: &[CatalogField] = &[
            ("window_title_suffix", |s| s.window_title_suffix),
            ("page_license", |s| s.page_license),
            ("page_uninstall_confirm", |s| s.page_uninstall_confirm),
            ("destination_heading", |s| s.destination_heading),
            ("uninstall_cache_title", |s| s.uninstall_cache_title),
            ("uninstall_user_data_title", |s| s.uninstall_user_data_title),
            ("btn_uninstall", |s| s.btn_uninstall),
            ("language_menu_tooltip", |s| s.language_menu_tooltip),
        ];
        for (key, getter) in isolated_fields {
            assert_ne!(
                getter(&zh_tw),
                getter(&zh_cn),
                "zh-TW `{key}` must not collapse to zh-CN"
            );
        }

        // 日/韩/德/法不得静默回退到英文。
        for locale in [Locale::JaJp, Locale::KoKr, Locale::DeDe, Locale::FrFr] {
            let s = UiStrings::for_locale(locale);
            assert_ne!(
                s.page_welcome, en.page_welcome,
                "{locale:?} page_welcome must not fall back to en-US"
            );
            assert_ne!(
                s.language_menu_tooltip, en.language_menu_tooltip,
                "{locale:?} language_menu_tooltip must not fall back to en-US"
            );
        }
    }

    #[test]
    fn locale_tag_parsing_covers_posix_bcp47_and_windows_crt_aliases() {
        assert_eq!(from_locale_tag("en_US.UTF-8"), Some(Locale::EnUs));
        assert_eq!(from_locale_tag("zh_CN.UTF-8"), Some(Locale::ZhCn));
        assert_eq!(from_locale_tag("zh-Hans-CN"), Some(Locale::ZhCn));
        assert_eq!(from_locale_tag("Chinese_China.936"), Some(Locale::ZhCn));
        assert_eq!(from_locale_tag("chs"), Some(Locale::ZhCn));
        assert_eq!(from_locale_tag("zh_TW.UTF-8"), Some(Locale::ZhTw));
        assert_eq!(from_locale_tag("zh-Hant-HK"), Some(Locale::ZhTw));
        assert_eq!(from_locale_tag("Chinese_Taiwan.950"), Some(Locale::ZhTw));
        assert_eq!(from_locale_tag("cht"), Some(Locale::ZhTw));
        assert_eq!(from_locale_tag("ja_JP.UTF-8"), Some(Locale::JaJp));
        assert_eq!(from_locale_tag("ko_KR.UTF-8"), Some(Locale::KoKr));
        assert_eq!(from_locale_tag("Korean_Korea.949"), Some(Locale::KoKr));
        assert_eq!(from_locale_tag("de_DE@euro"), Some(Locale::DeDe));
        assert_eq!(from_locale_tag("fr-CA"), Some(Locale::FrFr));
        assert_eq!(from_locale_tag("C"), None);
        assert_eq!(from_locale_tag("POSIX"), None);
        assert_eq!(from_locale_tag(""), None);
        assert_eq!(from_locale_tag("xx-YY"), None);
    }

    #[test]
    fn formatted_messages_include_dynamic_values_across_all_seven_locales() {
        let zh_cn = UiStrings::for_locale(Locale::ZhCn);
        let zh_tw = UiStrings::for_locale(Locale::ZhTw);
        let en = UiStrings::for_locale(Locale::EnUs);

        for locale in Locale::ALL {
            let s = UiStrings::for_locale(locale);
            let title = s.window_title("MyApp");
            assert!(title.contains("MyApp"));
            let welcome = s.welcome_title("MyApp");
            assert!(welcome.contains("MyApp"));
            let step = s.step_indicator("MyApp", "1.2.3", 2, 5);
            assert!(step.contains("1.2.3"));
            assert!(step.contains('2'));
            assert!(step.contains('5'));
            let summary = s.fmt_complete_summary_install("MyApp", "/opt/dunting", "1.2.3");
            assert!(summary.contains("MyApp"));
            assert!(summary.contains("/opt/dunting"));
            assert!(summary.contains("1.2.3"));
            let partial = s.fmt_uninstall_size_partial_note(7);
            assert!(partial.contains('7'));
            let upgrade = s.fmt_upgrade_available_message("1.0.0", "2.0.0");
            assert!(upgrade.contains("1.0.0"));
            assert!(upgrade.contains("2.0.0"));
            let same = s.fmt_same_version_message("1.5.0");
            assert!(same.contains("1.5.0"));
            let downgrade = s.fmt_downgrade_detected_message("2.0.0", "1.0.0");
            assert!(downgrade.contains("2.0.0"));
            assert!(downgrade.contains("1.0.0"));
        }

        assert_ne!(
            zh_tw.fmt_complete_summary_uninstall("MyApp"),
            zh_cn.fmt_complete_summary_uninstall("MyApp")
        );
        assert_ne!(
            UiStrings::for_locale(Locale::KoKr)
                .fmt_complete_summary_install("MyApp", "/opt", "1.0"),
            en.fmt_complete_summary_install("MyApp", "/opt", "1.0")
        );
    }

    #[test]
    fn locale_maps_to_builtin_path_picker_labels_across_all_seven_locales() {
        for locale in Locale::ALL {
            let s = UiStrings::for_locale(locale);
            let desc = unbound_widgets::PathPickerDesc::directory("")
                .with_placeholder(s.destination_placeholder)
                .with_locale(locale)
                .with_auto_validate(true);
            assert_eq!(desc.effective_browse_label(), s.btn_browse);
            assert_eq!(desc.effective_browse_tooltip(), s.btn_browse);
            assert_eq!(desc.placeholder, s.destination_placeholder);
            let (_, err_msg) = desc.effective_validation("");
            assert!(err_msg.is_some());
        }
        let zh_desc =
            unbound_widgets::PathPickerDesc::directory("C:\\App").with_locale(Locale::ZhCn);
        assert_eq!(zh_desc.effective_browse_label(), "浏览...");
    }
}
