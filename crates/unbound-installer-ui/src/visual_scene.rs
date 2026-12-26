//! 确定性无副作用视觉预览场景构造器与窗口启动器。
//!
//! 供自动化实况视觉采集流水线（`--visual-scene <page>`）直接渲染全部 8 个
//! [`WizardPage`] 页面的真实 Variant B（顶部极简步骤条 + 居中单栏 + 折叠详情抽屉）界面，
//! 不读写磁盘或注册表，并禁用启动画面淡出延迟以便首帧稳定截取。

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use semver::Version;
use unbound_app::HostProfile;
use unbound_app::console_capture::{ConsoleCaptureConfig, install_console_capture};
use unbound_app::window_runner::run_windowed_with_host;
use unbound_platform::{WindowConfig, WindowCornerPreference, WindowPosition};

use unbound_installer_core::{
    AppMetadata, CURRENT_SCHEMA_VERSION, ComponentSpec, ExistingInstallState, ExitCode,
    InstallAction, InstallConfig, InstallOutcome, InstallProgress, InstallReceipt, InstallScope,
    InstallStage, InstallerError, InstallerManifest, PathEntrySpec, Result, ScopePolicy,
    ShortcutLocation, ShortcutSpec, StorageCategory, ThemePreference, ThemeSpec,
    UninstallSizeBreakdown,
};

use crate::app::{
    DEFAULT_WINDOW_HEIGHT, DEFAULT_WINDOW_WIDTH, InstallWorkerFn, InstallerApp, MIN_WINDOW_HEIGHT,
    MIN_WINDOW_WIDTH,
};
use crate::i18n::{Locale, UiStrings, from_locale_tag};
use crate::view_model::{WizardPage, WizardViewModel};

/// 解析命令行 `--visual-scene` 名称为对应的 [`WizardPage`] 变体。
#[must_use]
pub fn parse_visual_scene(raw: &str) -> Option<WizardPage> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "welcome" => Some(WizardPage::Welcome),
        "maintenance" => Some(WizardPage::Maintenance),
        "license" => Some(WizardPage::License),
        "options" => Some(WizardPage::Options),
        "uninstall-confirm" | "uninstall_confirm" | "uninstall" => {
            Some(WizardPage::UninstallConfirm)
        }
        "installing" => Some(WizardPage::Installing),
        "complete" => Some(WizardPage::Complete),
        "error" => Some(WizardPage::Error),
        _ => None,
    }
}

/// 解析命令行 `--visual-lang` 语言代码为 [`Locale`]（缺省回落至简体中文）。
#[must_use]
pub fn parse_visual_language(raw: Option<&str>) -> Locale {
    raw.and_then(from_locale_tag).unwrap_or(Locale::ZhCn)
}

/// 解析命令行 `--visual-theme` 或环境变量 `UNBOUND_THEME` 为 [`ThemePreference`]（缺省回落至浅色）。
#[must_use]
pub fn parse_visual_theme(raw: Option<&str>) -> ThemePreference {
    let env_val = std::env::var("UNBOUND_THEME").ok();
    let effective = raw.or(env_val.as_deref());
    match effective.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("dark") => ThemePreference::Dark,
        Some("system") => ThemePreference::System,
        Some("light") | None => ThemePreference::Light,
        _ => ThemePreference::Light,
    }
}

/// 构造用于视觉采图的丰富示例安装清单（含许可协议、快捷方式与多级组件树）。
fn demo_visual_manifest(theme_mode: ThemePreference) -> InstallerManifest {
    InstallerManifest {
        schema_version: CURRENT_SCHEMA_VERSION,
        app: AppMetadata {
            id: "dev.unbound-ui.studio".to_owned(),
            name: "Unbound Studio".to_owned(),
            version: "2.4.0".to_owned(),
            publisher: "Unbound Labs".to_owned(),
            description: Some(
                "High-craft native desktop creative workspace powered by Unbound-UI and GPU rendering."
                    .to_owned(),
            ),
            homepage: Some("https://unbound-ui.dev".to_owned()),
            support_url: None,
            license_file: None,
            license_text: Some(
                "Apache License 2.0 / MIT Dual License\n\n\
                 Copyright (c) 2026 Unbound Labs.\n\n\
                 Permission is hereby granted, free of charge, to any person obtaining a copy \
                 of this software and associated documentation files, to deal in the Software \
                 without restriction, including without limitation the rights to use, copy, \
                 modify, merge, publish, distribute, sublicense, and/or sell copies of the \
                 Software, subject to the standard license terms.\n\n\
                 THE SOFTWARE IS PROVIDED \"AS IS\", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR \
                 IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, \
                 FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT."
                    .to_owned(),
            ),
            executable: "unbound-studio.exe".to_owned(),
            icon: None,
            version_probe_args: Vec::new(),
        },
        install: InstallConfig {
            scope: ScopePolicy::UserChoice,
            default_scope: InstallScope::PerUser,
            default_dir_user: "%LOCALAPPDATA%\\Programs\\Unbound Studio".to_owned(),
            default_dir_machine: "%PROGRAMFILES%\\Unbound Studio".to_owned(),
            allow_dir_change: true,
            allow_scope_change: true,
            min_disk_space_bytes: 128 * 1024 * 1024,
            ..InstallConfig::default()
        },
        theme: ThemeSpec {
            mode: theme_mode,
            accent_color: Some("#4F46E5".to_owned()),
            use_mica: false,
            welcome_title: None,
            welcome_subtitle: None,
            icon_png_base64: None,
        },
        components: vec![
            ComponentSpec {
                id: "core".to_owned(),
                name: "Core Application".to_owned(),
                description: Some("Main desktop runtime and GPU renderer".to_owned()),
                required: true,
                default_selected: true,
                size_bytes: 96 * 1024 * 1024,
                payload_prefix: "core".to_owned(),
                parent: None,
                depends_on: Vec::new(),
            },
            ComponentSpec {
                id: "cli".to_owned(),
                name: "Command-Line Tools".to_owned(),
                description: Some("Terminal utilities and workspace automation CLI".to_owned()),
                required: false,
                default_selected: true,
                size_bytes: 24 * 1024 * 1024,
                payload_prefix: "cli".to_owned(),
                parent: Some("core".to_owned()),
                depends_on: Vec::new(),
            },
            ComponentSpec {
                id: "sdk".to_owned(),
                name: "Shader & Plugin SDK".to_owned(),
                description: Some("Headers, WGSL templates, and extension samples".to_owned()),
                required: false,
                default_selected: false,
                size_bytes: 38 * 1024 * 1024,
                payload_prefix: "sdk".to_owned(),
                parent: None,
                depends_on: Vec::new(),
            },
        ],
        storage_paths: Vec::new(),
        shortcuts: vec![
            ShortcutSpec {
                name: "Unbound Studio".to_owned(),
                target: "unbound-studio.exe".to_owned(),
                arguments: None,
                description: Some("Launch Unbound Studio".to_owned()),
                icon: None,
                icon_index: 0,
                working_dir: None,
                app_user_model_id: None,
                categories: Vec::new(),
                startup_wm_class: None,
                terminal: false,
                location: ShortcutLocation::StartMenuProgramFolder,
                component: None,
                default_enabled: true,
                optional: true,
            },
            ShortcutSpec {
                name: "Unbound Studio".to_owned(),
                target: "unbound-studio.exe".to_owned(),
                arguments: None,
                description: Some("Launch Unbound Studio".to_owned()),
                icon: None,
                icon_index: 0,
                working_dir: None,
                app_user_model_id: None,
                categories: Vec::new(),
                startup_wm_class: None,
                terminal: false,
                location: ShortcutLocation::Desktop,
                component: None,
                default_enabled: true,
                optional: true,
            },
        ],
        path_entries: vec![PathEntrySpec {
            relative_dir: "bin".to_owned(),
            component: Some("cli".to_owned()),
        }],
        file_associations: Vec::new(),
        registry_entries: Vec::new(),
        hooks: Default::default(),
    }
}

/// 构造指定视觉预览场景的 [`InstallerApp`] 与目标语言。
pub fn build_visual_scene_app(
    scene: &str,
    lang_code: Option<&str>,
    theme_mode: Option<&str>,
) -> Result<(InstallerApp, Arc<Mutex<ExitCode>>, Locale, String)> {
    let page = parse_visual_scene(scene).ok_or_else(|| {
        InstallerError::InvalidArguments(format!(
            "unknown --visual-scene '{scene}' (expected: welcome, maintenance, license, options, uninstall-confirm, installing, complete, error)"
        ))
    })?;
    let lang = parse_visual_language(lang_code);
    let theme = parse_visual_theme(theme_mode);
    let manifest = demo_visual_manifest(theme);
    let default_dir = PathBuf::from("C:\\Users\\Demo\\AppData\\Local\\Programs\\Unbound Studio");

    let existing_state = match page {
        WizardPage::Maintenance => ExistingInstallState::UpgradeAvailable {
            current: Version::new(2, 3, 0),
            target: Version::new(2, 4, 0),
            receipt: Box::new(InstallReceipt {
                schema_version: CURRENT_SCHEMA_VERSION,
                app_id: manifest.app.id.clone(),
                app_name: manifest.app.name.clone(),
                version: "2.3.0".to_owned(),
                scope: InstallScope::PerUser,
                install_dir: default_dir.clone(),
                installed_components: vec!["core".to_owned(), "cli".to_owned()],
                installed_files: vec![default_dir.join("unbound-studio.exe")],
                shortcuts: Vec::new(),
                shortcut_locations_offered: Vec::new(),
                path_entries: Vec::new(),
                file_associations: Vec::new(),
                registry_entries: Vec::new(),
                created_registry_keys: Vec::new(),
                arp_registered: true,
                uninstaller_path: Some(default_dir.join("uninstall.exe")),
                owns_install_dir: true,
                storage_paths: Vec::new(),
                storage_pointer_file: None,
                install_dir_cleanup_globs: Vec::new(),
                manifest_snapshot: None,
            }),
        },
        _ => ExistingInstallState::NotInstalled,
    };

    let mut vm = WizardViewModel::new(manifest.clone(), existing_state, default_dir.clone());
    match page {
        WizardPage::Welcome => {}
        WizardPage::Maintenance => {
            let _ = vm.go_next();
        }
        WizardPage::License => {
            let _ = vm.go_next();
        }
        WizardPage::Options => {
            let _ = vm.go_next();
            vm.set_license_accepted(true);
            let _ = vm.go_next();
        }
        WizardPage::UninstallConfirm => {
            vm.apply_initial_action(InstallAction::Uninstall);
            let category_bytes = BTreeMap::from([
                (StorageCategory::UserData, 14 * 1024 * 1024),
                (StorageCategory::Config, 4 * 1024 * 1024),
                (StorageCategory::Cache, 14 * 1024 * 1024),
                (StorageCategory::Logs, 3 * 1024 * 1024),
                (StorageCategory::CrashDumps, 1024 * 1024),
                (StorageCategory::Updates, 4 * 1024 * 1024),
                (StorageCategory::Runtime, 1024 * 1024),
                (StorageCategory::Temp, 1024 * 1024),
            ]);
            vm.set_uninstall_breakdown(UninstallSizeBreakdown {
                app_bytes: 128 * 1024 * 1024,
                cache_bytes: 24 * 1024 * 1024,
                data_bytes: 18 * 1024 * 1024,
                app_dir: default_dir.clone(),
                cache_dirs: vec![PathBuf::from(
                    "C:\\Users\\Demo\\AppData\\Local\\Unbound Studio\\Cache",
                )],
                data_dirs: vec![PathBuf::from(
                    "C:\\Users\\Demo\\AppData\\Roaming\\Unbound Studio",
                )],
                category_bytes,
                ..UninstallSizeBreakdown::default()
            });
        }
        WizardPage::Installing => {
            let _ = vm.go_next();
            vm.set_license_accepted(true);
            let _ = vm.go_next();
            let _ = vm.go_next();
            let total_bytes = 128 * 1024 * 1024;
            vm.apply_progress(
                InstallProgress::new(
                    InstallStage::Preflight,
                    12,
                    "Verified package signature and disk space",
                    None,
                )
                .with_bytes(0, total_bytes)
                .with_elapsed_ms(1_200)
                .with_stage_percent(100),
            );
            vm.apply_progress(
                InstallProgress::new(
                    InstallStage::Extracting,
                    38,
                    "Extracting core runtime binaries",
                    Some("unbound-studio.exe".to_owned()),
                )
                .with_bytes(48 * 1024 * 1024, total_bytes)
                .with_rate_and_eta(Some(14 * 1024 * 1024), Some(6))
                .with_elapsed_ms(4_600)
                .with_stage_percent(42),
            );
            vm.apply_progress(
                InstallProgress::new(
                    InstallStage::Extracting,
                    64,
                    "Extracting GPU shader pipeline assets",
                    Some("shaders/aurora_composite.spv".to_owned()),
                )
                .with_bytes(82 * 1024 * 1024, total_bytes)
                .with_rate_and_eta(Some(16 * 1024 * 1024), Some(3))
                .with_elapsed_ms(6_800)
                .with_stage_percent(76),
            );
        }
        WizardPage::Complete => {
            let _ = vm.go_next();
            vm.set_license_accepted(true);
            let _ = vm.go_next();
            let _ = vm.go_next();
            vm.finish_success(InstallOutcome {
                action: InstallAction::Install,
                install_dir: default_dir,
                scope: InstallScope::PerUser,
                dry_run: true,
                installed_components: vec!["core".to_owned(), "cli".to_owned()],
                installed_files: vec![PathBuf::from("unbound-studio.exe")],
                removed_files: Vec::new(),
                receipt: None,
                warnings: vec![
                    "Shell icon cache refresh skipped; restart Explorer if icons appear stale."
                        .to_owned(),
                ],
            });
        }
        WizardPage::Error => {
            let _ = vm.go_next();
            vm.set_license_accepted(true);
            let _ = vm.go_next();
            let _ = vm.go_next();
            vm.finish_error_with_processes(
                "Failed to replace locked file 'unbound-studio.exe': access denied by running process.",
                true,
                vec!["unbound-studio.exe".to_owned()],
            );
        }
    }

    let noop_worker: InstallWorkerFn = Arc::new(|_, _, _, _| {});
    let title = UiStrings::for_locale(lang).window_title(&manifest.app.name);
    let (app, exit_code) = InstallerApp::from_view_model(vm, noop_worker, lang);
    Ok((app, exit_code, lang, title))
}

/// 启动无副作用的视觉回归预览窗口（禁用启动画面淡出与 Mica 透明材质以确保软光栅首帧清晰）。
pub fn run_visual_scene_gui(
    scene: &str,
    lang_code: Option<&str>,
    theme_mode: Option<&str>,
) -> Result<ExitCode> {
    let _ = install_console_capture(ConsoleCaptureConfig::default());
    let (app, exit_code, _lang, title) = build_visual_scene_app(scene, lang_code, theme_mode)?;

    let window_config = WindowConfig {
        title,
        width: DEFAULT_WINDOW_WIDTH,
        height: DEFAULT_WINDOW_HEIGHT,
        min_width: MIN_WINDOW_WIDTH,
        min_height: MIN_WINDOW_HEIGHT,
        resizable: true,
        decorations: false,
        position: WindowPosition::CenterPrimary,
        backdrop: None,
        corner_preference: WindowCornerPreference::Round,
        ..WindowConfig::default()
    };

    run_windowed_with_host(HostProfile::DesktopApp, app, window_config).map_err(|err| {
        InstallerError::System {
            operation: "run_visual_scene_gui".to_owned(),
            detail: err.to_string(),
        }
    })?;

    let code = *exit_code
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    Ok(code)
}

#[cfg(test)]
mod tests {
    use unbound_app::testing::HeadlessTestHarness;

    use super::*;

    #[test]
    fn all_eight_visual_scenes_render_cleanly_in_headless_harness() {
        use crate::app::keys;

        let scenes = [
            ("welcome", WizardPage::Welcome),
            ("maintenance", WizardPage::Maintenance),
            ("license", WizardPage::License),
            ("options", WizardPage::Options),
            ("uninstall-confirm", WizardPage::UninstallConfirm),
            ("installing", WizardPage::Installing),
            ("complete", WizardPage::Complete),
            ("error", WizardPage::Error),
        ];

        for theme_arg in ["light", "dark"] {
            for (name, expected_page) in scenes {
                let (app, _exit, lang, _title) =
                    build_visual_scene_app(name, Some("zh-cn"), Some(theme_arg))
                        .expect("scene should build");
                assert_eq!(lang, Locale::ZhCn);
                let mut harness =
                    HeadlessTestHarness::new(app, DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT);
                harness.runtime_mut().enable_debug_sanitizers(true);
                let _ = harness.step_frame(1.0 / 60.0);
                let vm = harness.runtime().state().view_model();
                assert_eq!(
                    vm.page(),
                    expected_page,
                    "scene {name} ({theme_arg}) should start on {expected_page:?}"
                );
                // 核验 Variant B 公共壳层节点存在。
                assert!(
                    harness.runtime().widget_rect(keys::WIZARD_STEPS).is_some(),
                    "scene {name} ({theme_arg}) should render WIZARD_STEPS"
                );
                if matches!(expected_page, WizardPage::Installing | WizardPage::Error) {
                    assert!(
                        harness.runtime().widget_rect(keys::DRAWER_TOGGLE).is_none(),
                        "scene {name} ({theme_arg}) should hide DRAWER_TOGGLE to avoid duplicate log panels"
                    );
                } else {
                    assert!(
                        harness.runtime().widget_rect(keys::DRAWER_TOGGLE).is_some(),
                        "scene {name} ({theme_arg}) should render DRAWER_TOGGLE"
                    );
                }

                // 核验各场景对应的 Slice 1+2+3 新契约夹具数据完整。
                match expected_page {
                    WizardPage::Options => {
                        assert!(
                            vm.has_path_entries(),
                            "options scene should expose PATH entry"
                        );
                    }
                    WizardPage::UninstallConfirm => {
                        let breakdown = vm
                            .uninstall_breakdown()
                            .expect("uninstall-confirm scene should include breakdown");
                        assert_eq!(breakdown.category_bytes.len(), 8);
                    }
                    WizardPage::Installing => {
                        assert!(vm.bytes_processed() > 0);
                        assert!(vm.total_bytes() >= vm.bytes_processed());
                        assert!(vm.bytes_per_second().is_some());
                        assert!(vm.eta_seconds().is_some());
                        assert!(vm.elapsed_ms() > 0);
                        assert!(vm.stage_percent().is_some());
                    }
                    WizardPage::Complete => {
                        let outcome = vm.outcome().expect("complete scene should include outcome");
                        assert!(!outcome.warnings.is_empty());
                    }
                    WizardPage::Error => {
                        assert!(!vm.blocking_processes().is_empty());
                    }
                    _ => {}
                }
            }
        }
    }
}
