use std::env;

pub use unbound_i18n::{Locale, normalize_bcp47_tag};

include!(concat!(env!("OUT_DIR"), "/i18n_generated.rs"));

#[must_use]
pub fn detect_system_locale() -> Locale {
    const ENV_KEYS: [&str; 4] = ["LC_ALL", "LC_MESSAGES", "LANG", "LANGUAGE"];
    for key in ENV_KEYS {
        if let Ok(raw) = env::var(key) {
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
    #[must_use]
    pub fn window_title(&self, app_name: &str) -> String {
        format!("{app_name} {}", self.window_title_suffix)
    }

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

    #[must_use]
    pub fn welcome_title(&self, app_name: &str) -> String {
        self.fmt_welcome_title(app_name)
    }

    #[must_use]
    pub fn welcome_subtitle(&self, version: &str, publisher: &str) -> String {
        format!(
            "{} {version} {} {publisher}",
            self.welcome_version_label, self.welcome_publisher_by
        )
    }

    #[must_use]
    pub fn estimated_space(&self, formatted_size: &str) -> String {
        format!("{} {formatted_size}", self.estimated_space_label)
    }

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

    #[must_use]
    pub fn uninstall_item_with_size(&self, title: &str, size_hint: &str) -> String {
        format!("{title} ({size_hint})")
    }

    #[must_use]
    pub fn uninstall_total_reclaim(&self, formatted_size: &str) -> String {
        format!("{} {formatted_size}", self.uninstall_total_reclaim_label)
    }

    #[must_use]
    pub fn launch_app(&self, app_name: &str) -> String {
        format!("{} {app_name}", self.launch_app_prefix)
    }

    #[must_use]
    pub fn step_counter(&self, step: usize, total: usize) -> String {
        self.fmt_step_counter(step, total)
    }

    #[must_use]
    pub fn progress_eta(&self, remaining_seconds: u64) -> String {
        if remaining_seconds >= 60 {
            let minutes = remaining_seconds / 60;
            let seconds = remaining_seconds % 60;
            self.fmt_progress_eta_minutes(minutes, seconds)
        } else {
            self.fmt_progress_eta_seconds(remaining_seconds)
        }
    }

    #[must_use]
    pub fn progress_elapsed(&self, elapsed_seconds: u64) -> String {
        let duration = if elapsed_seconds >= 60 {
            let minutes = elapsed_seconds / 60;
            let seconds = elapsed_seconds % 60;
            self.fmt_progress_elapsed_minutes(minutes, seconds)
        } else {
            self.fmt_progress_elapsed_seconds(elapsed_seconds)
        };
        self.fmt_progress_elapsed_label(duration)
    }

    #[must_use]
    pub fn localize_engine_warning(&self, raw: &str) -> String {
        let trimmed = raw.trim();
        let path = extract_single_quoted(trimmed).unwrap_or("");
        if trimmed.contains("scheduled deletion on reboot") {
            if trimmed.contains("could not be scheduled") {
                return self.fmt_warn_reboot_delete_needs_admin(path);
            }
            return self.fmt_warn_reboot_delete_scheduled(path);
        }
        if trimmed.contains("without elevation") && trimmed.contains("locked") {
            return self.fmt_warn_reboot_delete_needs_admin(path);
        }
        if trimmed.contains("scheduling reboot deletion failed")
            || trimmed.contains("reboot cleanup failed")
        {
            return self.fmt_warn_reboot_delete_failed(path);
        }
        if trimmed.contains("failed to clean up backup directory") {
            return self.fmt_warn_backup_cleanup_failed(path);
        }
        if trimmed.contains("failed to refresh shortcut cache") {
            return self.warn_shortcut_cache_refresh_failed.to_owned();
        }
        if trimmed.contains("failed to remove shortcut") {
            return self.fmt_warn_shortcut_remove_failed(path);
        }
        if trimmed.contains("registry") || trimmed.contains("ARP entry") {
            return self.warn_registry_cleanup_failed.to_owned();
        }
        if trimmed.contains("retained ") && trimmed.contains("unmanaged item") {
            let count = trimmed
                .strip_prefix("retained ")
                .and_then(|rest| rest.split_whitespace().next())
                .and_then(|num| num.parse::<usize>().ok())
                .unwrap_or(1);
            return self.fmt_warn_unmanaged_items_retained(count, path);
        }
        if trimmed.contains("ignored hook failure") {
            return self.warn_hook_ignored.to_owned();
        }
        if trimmed.contains("cross-account") {
            return self.warn_cross_account_elevation.to_owned();
        }
        if trimmed.contains("unexpanded environment variable") {
            return self.fmt_warn_unexpanded_env_var(path);
        }
        if trimmed.contains("blocked unsafe") || trimmed.contains("skipped unsafe") {
            return self.fmt_warn_unsafe_path_blocked(path);
        }
        if trimmed.contains("while scanning size")
            || trimmed.contains("during glob scan")
            || trimmed.contains("while reading metadata")
            || trimmed.contains("skipped unreadable entry")
        {
            return self.fmt_warn_storage_scan_skipped(path);
        }
        if trimmed.contains("failed to remove") || trimmed.contains("failed to prune") {
            return self.fmt_warn_dir_cleanup_failed(path);
        }
        self.warn_generic.to_owned()
    }

    #[must_use]
    pub const fn stage_label(&self, stage: unbound_installer_core::InstallStage) -> &'static str {
        use unbound_installer_core::InstallStage;
        match stage {
            InstallStage::Preflight => self.stage_preflight,
            InstallStage::VerifyingPayload => self.stage_verifying_payload,
            InstallStage::RunningPreHooks => self.stage_running_pre_hooks,
            InstallStage::BackingUp => self.stage_backing_up,
            InstallStage::Extracting => self.stage_extracting,
            InstallStage::CreatingShortcuts => self.stage_creating_shortcuts,
            InstallStage::UpdatingPath => self.stage_updating_path,
            InstallStage::RegisteringFileAssociations => self.stage_registering_file_associations,
            InstallStage::WritingRegistry => self.stage_writing_registry,
            InstallStage::RegisteringUninstaller => self.stage_registering_uninstaller,
            InstallStage::WritingReceipt => self.stage_writing_receipt,
            InstallStage::RunningPostHooks => self.stage_running_post_hooks,
            InstallStage::Uninstalling => self.stage_uninstalling,
            InstallStage::RollingBack => self.stage_rolling_back,
            InstallStage::Completed => self.stage_completed,
        }
    }

    #[must_use]
    pub const fn storage_category_label(
        &self,
        category: unbound_installer_core::StorageCategory,
    ) -> &'static str {
        use unbound_installer_core::StorageCategory;
        match category {
            StorageCategory::UserData => self.uninstall_cat_user_data,
            StorageCategory::Config => self.uninstall_cat_config,
            StorageCategory::Cache => self.uninstall_cat_cache,
            StorageCategory::Logs => self.uninstall_cat_logs,
            StorageCategory::CrashDumps => self.uninstall_cat_other,
            StorageCategory::Updates => self.uninstall_cat_plugins,
            StorageCategory::Runtime => self.uninstall_cat_app_files,
            StorageCategory::Temp => self.uninstall_cat_temp,
        }
    }

    #[must_use]
    pub fn localize_error_message(&self, raw: &str) -> String {
        let lower = raw.to_ascii_lowercase();
        if lower.contains("elevation is required") {
            return self.err_elevation_required.to_owned();
        }
        if lower.contains("elevation was cancelled") {
            return self.err_elevation_cancelled.to_owned();
        }
        if lower.contains("insufficient disk space") {
            return self.err_insufficient_disk_space.to_owned();
        }
        if lower.contains("integrity check failed") {
            return self.err_integrity_failed.to_owned();
        }
        if lower.contains("cancelled") {
            return self.error_cancelled_by_user.to_owned();
        }
        if lower.contains("already installed") {
            return self.err_already_installed.to_owned();
        }
        if lower.contains("downgrade") && lower.contains("blocked") {
            return self.err_downgrade_blocked.to_owned();
        }
        if lower.contains("no existing installation receipt") {
            return self.err_not_installed.to_owned();
        }
        if lower.contains("payload source is required") {
            return self.err_missing_payload.to_owned();
        }
        if lower.contains("hook command") && lower.contains("failed") {
            return self.err_hook_failed.to_owned();
        }
        if lower.contains("system operation") {
            return self.err_system_operation.to_owned();
        }
        if lower.contains("io error") {
            return self.err_io_failure.to_owned();
        }
        self.error_default_detail.to_owned()
    }
}

fn extract_single_quoted(input: &str) -> Option<&str> {
    let start = input.find('\'')?;
    let rest = &input[start + 1..];
    let end = rest.find('\'')?;
    Some(&rest[..end])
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
