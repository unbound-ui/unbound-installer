//! `unbound-launcher` —— 通用声明式双轨薄启动器。
//!
//! 读取同级目录 `launcher.toml`，启动时静默快检游戏更新（默认 3s 超时，断网/无更新零弹窗秒启游戏）；
//! 当发现新版本时先校验 `min_launcher_version`，必要时走 `unbound-updater-helper.exe`（携带
//! `--skip-installer-version-sync`）低频自更新启动器，否则在 `game/` 目录原地原子增量更新游戏并同步
//! `.unbound-installer-receipt.json` 与 Windows ARP `DisplayVersion`。

pub mod config;
pub mod runner;
#[cfg(feature = "gui")]
pub mod ui;

#[cfg(feature = "gui")]
use std::path::Path;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

#[cfg(feature = "gui")]
use unbound_app::crash::{CrashPreset, CrashRuntime};

use config::LauncherConfig;
use runner::{
    CheckOnlyReport, FastCheckOutcome, LAUNCHER_VERSION, detect_current_game_version,
    download_and_apply_game_update, download_and_handoff_launcher_update, fast_check_game_update,
    launch_game, summarize_progress,
};

/// CLI 启动参数。
#[derive(Debug, Default)]
pub struct CliArgs {
    pub show_version: bool,
    pub config_path: Option<PathBuf>,
    pub offline: bool,
    pub check_only: bool,
    pub apply_headless: bool,
    pub no_launch: bool,
}

impl CliArgs {
    /// 解析命令行参数。
    pub fn parse_from_env() -> Result<Self, String> {
        let mut args = std::env::args().skip(1);
        let mut out = Self::default();
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "-V" | "--version" => out.show_version = true,
                "--offline" | "--no-update-check" => out.offline = true,
                "--check-only" => out.check_only = true,
                "--apply-headless" => out.apply_headless = true,
                "--no-launch" => out.no_launch = true,
                "--config" => {
                    let val = args
                        .next()
                        .ok_or_else(|| "`--config` requires a file path".to_owned())?;
                    out.config_path = Some(PathBuf::from(val));
                }
                other => return Err(format!("unknown argument: {other}")),
            }
        }
        Ok(out)
    }
}

/// 启动器统一崩溃报告议题链接。
#[cfg(feature = "gui")]
const LAUNCHER_ISSUE_URL: &str = "https://github.com/unbound-ui/unbound-installer/issues";

/// 解析薄启动器显式本地崩溃日志目录（遵守 ADR-0062，避免写入可能只读的 `install_dir`）。
#[cfg(feature = "gui")]
#[must_use]
pub fn resolve_launcher_crash_dir() -> PathBuf {
    let local_app_data = std::env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let xdg_state_home = std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let home_dir = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let temp_dir = std::env::temp_dir();

    resolve_launcher_crash_dir_from(
        local_app_data.as_deref(),
        xdg_state_home.as_deref(),
        home_dir.as_deref(),
        &temp_dir,
    )
}

/// 纯函数版本的薄启动器崩溃目录解析（便于确定性单元测试）。
#[cfg(feature = "gui")]
fn resolve_launcher_crash_dir_from(
    local_app_data: Option<&Path>,
    xdg_state_home: Option<&Path>,
    home_dir: Option<&Path>,
    temp_dir: &Path,
) -> PathBuf {
    if let Some(local) = local_app_data.filter(|p| !p.as_os_str().is_empty()) {
        return local.join("unbound-launcher").join("crashes");
    }
    if let Some(xdg) = xdg_state_home.filter(|p| !p.as_os_str().is_empty()) {
        return xdg.join("unbound-launcher").join("crashes");
    }
    if let Some(home) = home_dir.filter(|p| !p.as_os_str().is_empty()) {
        return home
            .join(".local")
            .join("state")
            .join("unbound-launcher")
            .join("crashes");
    }
    temp_dir.join("unbound-launcher").join("crashes")
}

/// 以静默工具预设（[`CrashPreset::SilentTool`]）初始化薄启动器崩溃运行时。
#[cfg(feature = "gui")]
#[must_use]
pub fn install_launcher_crash_runtime(crash_dir: PathBuf) -> CrashRuntime {
    let _ = std::fs::create_dir_all(&crash_dir);
    CrashRuntime::builder("unbound-launcher", crash_dir)
        .app_version(LAUNCHER_VERSION)
        .preset(CrashPreset::SilentTool)
        .file_prefix("unbound-launcher-crash")
        .issue_url(LAUNCHER_ISSUE_URL)
        .install()
}

/// 启动器统一执行入口。
pub fn run_from_env() -> ExitCode {
    let cli = match CliArgs::parse_from_env() {
        Ok(cli) => cli,
        Err(err) => {
            eprintln!("unbound-launcher: {err}");
            return ExitCode::from(2);
        }
    };
    if cli.show_version {
        println!("unbound-launcher {LAUNCHER_VERSION}");
        return ExitCode::SUCCESS;
    }

    // 尽早安装静默工具崩溃运行时并持有至退出（仅在启用默认 gui 特性时编译，保持 --no-default-features 极简零 UI 依赖）。
    #[cfg(feature = "gui")]
    let _crash_runtime = install_launcher_crash_runtime(resolve_launcher_crash_dir());

    let current_exe = match std::env::current_exe() {
        Ok(path) => path,
        Err(err) => {
            eprintln!("unbound-launcher: failed to locate current executable: {err}");
            return ExitCode::FAILURE;
        }
    };
    let exe_dir = current_exe
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));

    let config_path = cli
        .config_path
        .unwrap_or_else(|| exe_dir.join("launcher.toml"));
    let install_dir = config_path
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or(exe_dir);

    let config = match LauncherConfig::from_file(&config_path) {
        Ok(cfg) => cfg,
        Err(err) => {
            eprintln!("unbound-launcher: {err}");
            return ExitCode::FAILURE;
        }
    };

    let current_game_version = detect_current_game_version(&install_dir, &config);
    let outcome = fast_check_game_update(&install_dir, &config, cli.offline);

    if cli.check_only {
        let report = match &outcome {
            FastCheckOutcome::Skipped => CheckOnlyReport {
                launcher_version: LAUNCHER_VERSION.to_owned(),
                current_game_version,
                status: "skipped".to_owned(),
                target_game_version: None,
                min_launcher_version: None,
                download_bytes: None,
                detail: None,
            },
            FastCheckOutcome::UpToDate { current_version } => CheckOnlyReport {
                launcher_version: LAUNCHER_VERSION.to_owned(),
                current_game_version: current_version.clone(),
                status: "up_to_date".to_owned(),
                target_game_version: Some(current_version.clone()),
                min_launcher_version: None,
                download_bytes: Some(0),
                detail: None,
            },
            FastCheckOutcome::TimedOutOrOffline { reason } => CheckOnlyReport {
                launcher_version: LAUNCHER_VERSION.to_owned(),
                current_game_version,
                status: "offline_or_timeout".to_owned(),
                target_game_version: None,
                min_launcher_version: None,
                download_bytes: None,
                detail: Some(reason.clone()),
            },
            FastCheckOutcome::LauncherUpdateRequired {
                required_launcher_version,
                game_summary,
                ..
            } => CheckOnlyReport {
                launcher_version: LAUNCHER_VERSION.to_owned(),
                current_game_version,
                status: "launcher_update_required".to_owned(),
                target_game_version: Some(game_summary.target_version.clone()),
                min_launcher_version: Some(required_launcher_version.clone()),
                download_bytes: Some(game_summary.delta.download_bytes),
                detail: None,
            },
            FastCheckOutcome::GameUpdateAvailable { summary, .. } => CheckOnlyReport {
                launcher_version: LAUNCHER_VERSION.to_owned(),
                current_game_version,
                status: "game_update_available".to_owned(),
                target_game_version: Some(summary.target_version.clone()),
                min_launcher_version: summary.min_launcher_version.clone(),
                download_bytes: Some(summary.delta.download_bytes),
                detail: None,
            },
        };
        if let Ok(json) = serde_json::to_string_pretty(&report) {
            println!("{json}");
        }
        return ExitCode::SUCCESS;
    }

    match outcome {
        FastCheckOutcome::Skipped
        | FastCheckOutcome::UpToDate { .. }
        | FastCheckOutcome::TimedOutOrOffline { .. } => {
            if cli.no_launch {
                return ExitCode::SUCCESS;
            }
            match launch_game(&install_dir, &config) {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => {
                    eprintln!("unbound-launcher: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        FastCheckOutcome::GameUpdateAvailable { .. } if cli.apply_headless => {
            let sink = Arc::new(|snap| {
                eprintln!("[unbound-launcher] {}", summarize_progress(&snap));
            });
            match download_and_apply_game_update(&install_dir, &config, sink) {
                Ok(report) => {
                    println!("updated game to {}", report.target_version);
                    if cli.no_launch {
                        ExitCode::SUCCESS
                    } else {
                        match launch_game(&install_dir, &config) {
                            Ok(()) => ExitCode::SUCCESS,
                            Err(err) => {
                                eprintln!("unbound-launcher: {err}");
                                ExitCode::FAILURE
                            }
                        }
                    }
                }
                Err(err) => {
                    eprintln!("unbound-launcher: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        FastCheckOutcome::LauncherUpdateRequired { .. } if cli.apply_headless => {
            let sink = Arc::new(|snap| {
                eprintln!("[unbound-launcher] {}", summarize_progress(&snap));
            });
            match download_and_handoff_launcher_update(&install_dir, &config, &current_exe, sink) {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => {
                    eprintln!("unbound-launcher: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        other => {
            #[cfg(feature = "gui")]
            {
                match ui::run_update_dialog(install_dir, current_exe, config, other) {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(err) => {
                        eprintln!("unbound-launcher: {err}");
                        ExitCode::FAILURE
                    }
                }
            }
            #[cfg(not(feature = "gui"))]
            {
                let _ = other;
                if cli.no_launch {
                    ExitCode::SUCCESS
                } else {
                    match launch_game(&install_dir, &config) {
                        Ok(()) => ExitCode::SUCCESS,
                        Err(err) => {
                            eprintln!("unbound-launcher: {err}");
                            ExitCode::FAILURE
                        }
                    }
                }
            }
        }
    }
}

#[cfg(all(test, feature = "gui"))]
mod crash_tests {
    use super::*;

    #[test]
    fn launcher_crash_dir_obeys_explicit_state_hierarchy() {
        let temp = PathBuf::from("/tmp/launcher-fallback");

        let from_local = resolve_launcher_crash_dir_from(
            Some(Path::new("C:/Users/Bob/AppData/Local")),
            Some(Path::new("/home/bob/.state")),
            Some(Path::new("/home/bob")),
            &temp,
        );
        assert_eq!(
            from_local,
            PathBuf::from("C:/Users/Bob/AppData/Local/unbound-launcher/crashes")
        );

        let from_xdg = resolve_launcher_crash_dir_from(
            None,
            Some(Path::new("/home/bob/.state")),
            Some(Path::new("/home/bob")),
            &temp,
        );
        assert_eq!(
            from_xdg,
            PathBuf::from("/home/bob/.state/unbound-launcher/crashes")
        );

        let from_home =
            resolve_launcher_crash_dir_from(None, None, Some(Path::new("/home/bob")), &temp);
        assert_eq!(
            from_home,
            PathBuf::from("/home/bob/.local/state/unbound-launcher/crashes")
        );

        let from_temp = resolve_launcher_crash_dir_from(None, None, None, &temp);
        assert_eq!(
            from_temp,
            PathBuf::from("/tmp/launcher-fallback/unbound-launcher/crashes")
        );
    }

    #[test]
    fn launcher_crash_runtime_installs_silently_with_explicit_dir() {
        let dir = tempfile::tempdir().expect("create temp dir");
        let explicit_dir = dir.path().join("launcher-crashes");

        let runtime = install_launcher_crash_runtime(explicit_dir.clone());
        assert_eq!(runtime.preset(), CrashPreset::SilentTool);
        assert!(explicit_dir.is_dir());
        assert!(runtime.store().is_some());
        assert!(runtime.guard_status().is_active());
    }
}
