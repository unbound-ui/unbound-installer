//! 双模式自包含安装运行时调度器（静默无头 CLI 与 Win11 Fluent GUI 向导）。

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use unbound_installer_core::{
    AppMetadata, CURRENT_SCHEMA_VERSION, CancellationToken, ComponentSpec, ExistingInstallState,
    ExitCode, FnProgressSink, InstallAction, InstallConfig, InstallEngine, InstallProgress,
    InstallReceipt, InstallRequest, InstallScope, InstallStage, InstallerError, InstallerManifest,
    PayloadSource, ProgressSink, Result, RuntimeCliArgs, ScopePolicy, SystemAdapter, ThemeSpec,
};
use unbound_installer_pack::{UpkgPayloadSource, has_embedded_payload};
use unbound_installer_ui::{
    DefaultDirResolverFn, GuiLaunchConfig, InstallWorkerFn, LaunchAppFn, WorkerCompletion,
    run_installer_gui,
};
use unbound_installer_win::{attach_parent_console, default_system_adapter};

/// 判断给定可执行文件路径的文件名（忽略 ASCII 大小写）是否为 `uninstall` 或 `uninstall.exe`。
#[must_use]
pub fn is_uninstaller_executable(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            name.eq_ignore_ascii_case("uninstall") || name.eq_ignore_ascii_case("uninstall.exe")
        })
}

/// 判定当前启动是否应强制进入卸载流程，并返回命中的收据所在安装目录。
///
/// 当可执行文件名为 `uninstall` / `uninstall.exe`（忽略大小写）或显式传入 `--uninstall`，
/// 且目标目录（优先 `--dir`，其次可执行文件所在目录）存在 `.unbound-installer-receipt.json` 时，
/// 即使当前可执行文件自身携带内嵌 `UPKG` 载荷，也强制视为维护/卸载启动。
#[must_use]
pub fn detect_uninstall_launch(args: &RuntimeCliArgs, sys: &dyn SystemAdapter) -> Option<PathBuf> {
    let is_uninst_exe = sys
        .current_executable()
        .ok()
        .is_some_and(|exe| is_uninstaller_executable(&exe));
    let wants_uninstall = args.action == Some(InstallAction::Uninstall) || is_uninst_exe;
    if !wants_uninstall {
        return None;
    }

    let candidate_dir = args.dir.clone().or_else(|| {
        sys.current_executable()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_path_buf))
    })?;

    if sys.path_exists(&InstallReceipt::receipt_path(&candidate_dir)) {
        Some(candidate_dir)
    } else {
        None
    }
}

/// 解析当前运行应当读取的 `UPKG` 安装包路径。
///
/// 解析优先级：
/// 1. 显式传入的 `--package <FILE>`；
/// 2. 当前可执行文件自身尾部是否挂载了 `UPKG` 载荷（`has_embedded_payload`）；
/// 3. 若未挂载载荷且当前为卸载启动（`--uninstall` 或可执行文件名为 `uninstall`/`uninstall.exe`），
///    返回 `Ok(None)` 以回退至安装收据卸载；
/// 4. 其余无载荷场景返回清晰的 `InstallerError::InvalidArguments`。
pub fn resolve_package_path(
    args: &RuntimeCliArgs,
    sys: &dyn SystemAdapter,
) -> Result<Option<PathBuf>> {
    if let Some(package) = &args.package {
        return Ok(Some(package.clone()));
    }

    let current_exe = sys.current_executable().ok();
    if let Some(exe_path) = &current_exe
        && let Ok(true) = has_embedded_payload(exe_path)
    {
        return Ok(Some(exe_path.clone()));
    }

    let is_uninst_exe = current_exe
        .as_deref()
        .is_some_and(is_uninstaller_executable);
    if args.action == Some(InstallAction::Uninstall) || is_uninst_exe {
        return Ok(None);
    }

    Err(InstallerError::InvalidArguments(
        "no embedded UPKG payload found in executable; pass --package <FILE>".to_owned(),
    ))
}

/// 使用指定的 [`SystemAdapter`] 执行安装运行时（支持静默 CLI 与图形向导双模式）。
#[must_use]
pub fn run_with_adapter(args: &RuntimeCliArgs, sys: Arc<dyn SystemAdapter>) -> ExitCode {
    if args.help {
        print!("{}", RuntimeCliArgs::help_text("unbound-installer"));
        return ExitCode::Success;
    }

    if args.version {
        println!("unbound-installer {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::Success;
    }

    match run_with_adapter_inner(args, sys) {
        Ok(code) => code,
        Err(err) => {
            let line = format!("Error: {err}");
            eprintln!("{line}");
            if let Some(log_path) = &args.log {
                let _ = append_log_line(log_path, &line);
            }
            err.exit_code()
        }
    }
}

/// 从当前进程环境变量与命令行参数启动安装运行时并返回标准化退出码。
#[must_use]
pub fn run_from_env() -> ExitCode {
    let args = match RuntimeCliArgs::parse_args(std::env::args_os().skip(1)) {
        Ok(parsed) => parsed,
        Err(err) => {
            attach_parent_console();
            eprintln!("Error: {err}");
            return err.exit_code();
        }
    };

    // Windows GUI 子系统下仅在 CLI 静默/帮助/版本模式按需附加父进程控制台，双击启动绝不弹黑框。
    if args.silent || args.help || args.version {
        attach_parent_console();
    }

    let sys: Arc<dyn SystemAdapter> = Arc::from(default_system_adapter());
    run_with_adapter(&args, sys)
}

/// 内部可返回 `Result<ExitCode>` 的运行时调度实现。
fn run_with_adapter_inner(args: &RuntimeCliArgs, sys: Arc<dyn SystemAdapter>) -> Result<ExitCode> {
    let package_path = resolve_package_path(args, sys.as_ref())?;
    let (manifest, payload, fallback_dir) =
        load_runtime_context(package_path.as_deref(), args, sys.as_ref())?;

    if args.silent {
        return run_silent(
            args,
            sys.as_ref(),
            manifest,
            payload.as_deref(),
            fallback_dir,
        );
    }

    run_gui(args, sys, manifest, payload, fallback_dir)
}

/// 加载清单、可选 `UPKG` 载荷源，以及无载荷卸载场景下的收据回退目录。
fn load_runtime_context(
    package_path: Option<&Path>,
    args: &RuntimeCliArgs,
    sys: &dyn SystemAdapter,
) -> Result<(
    InstallerManifest,
    Option<Arc<UpkgPayloadSource>>,
    Option<PathBuf>,
)> {
    if let Some(path) = package_path {
        let source = UpkgPayloadSource::from_path(path)?;
        let manifest = source.manifest()?;
        return Ok((manifest, Some(Arc::new(source)), None));
    }

    // 无内嵌载荷的已安装卸载器回退路径：读取安装目录下的 InstallReceipt。
    let receipt_dir = resolve_receipt_fallback_dir(args, sys)?;
    let Some(receipt) = InstallReceipt::load_from_adapter(sys, &receipt_dir)? else {
        return Err(InstallerError::NotInstalled(receipt_dir));
    };
    let manifest = manifest_from_receipt(&receipt);
    Ok((manifest, None, Some(receipt.install_dir)))
}

/// 解析无载荷卸载场景下的收据查找目录（优先 `--dir`，其次当前可执行文件所在目录）。
fn resolve_receipt_fallback_dir(args: &RuntimeCliArgs, sys: &dyn SystemAdapter) -> Result<PathBuf> {
    if let Some(dir) = &args.dir {
        return Ok(dir.clone());
    }

    let exe = sys.current_executable()?;
    exe.parent().map(Path::to_path_buf).ok_or_else(|| {
        InstallerError::InvalidArguments(
            "cannot determine installation directory for uninstall; pass --dir <PATH>".to_owned(),
        )
    })
}

/// 从本地持久化收据合成最小合法清单，供无载荷卸载器直接驱动 `InstallEngine`。
fn manifest_from_receipt(receipt: &InstallReceipt) -> InstallerManifest {
    let components = if receipt.installed_components.is_empty() {
        vec![ComponentSpec {
            id: "core".to_owned(),
            name: "Core".to_owned(),
            description: None,
            required: true,
            default_selected: true,
            size_bytes: 0,
            depends_on: Vec::new(),
            payload_prefix: String::new(),
        }]
    } else {
        receipt
            .installed_components
            .iter()
            .enumerate()
            .map(|(idx, id)| ComponentSpec {
                id: id.clone(),
                name: id.clone(),
                description: None,
                required: idx == 0,
                default_selected: true,
                size_bytes: 0,
                depends_on: Vec::new(),
                payload_prefix: String::new(),
            })
            .collect()
    };

    let scope_policy = match receipt.scope {
        InstallScope::PerUser => ScopePolicy::PerUser,
        InstallScope::PerMachine => ScopePolicy::PerMachine,
    };

    InstallerManifest {
        schema_version: CURRENT_SCHEMA_VERSION,
        app: AppMetadata {
            id: receipt.app_id.clone(),
            name: receipt.app_name.clone(),
            version: receipt.version.clone(),
            publisher: "Unknown Publisher".to_owned(),
            description: None,
            homepage: None,
            support_url: None,
            license_file: None,
            license_text: None,
            executable: "app.exe".to_owned(),
            icon: None,
        },
        install: InstallConfig {
            scope: scope_policy,
            default_scope: receipt.scope,
            ..InstallConfig::default()
        },
        components,
        shortcuts: Vec::new(),
        path_entries: Vec::new(),
        file_associations: Vec::new(),
        registry_entries: Vec::new(),
        hooks: Default::default(),
        theme: ThemeSpec::default(),
    }
}

/// 静默无头模式执行：构造请求、挂载日志进度接收器并驱动 `InstallEngine`。
fn run_silent(
    args: &RuntimeCliArgs,
    sys: &dyn SystemAdapter,
    manifest: InstallerManifest,
    payload: Option<&UpkgPayloadSource>,
    fallback_dir: Option<PathBuf>,
) -> Result<ExitCode> {
    let uninstall_receipt_dir = detect_uninstall_launch(args, sys);
    let action = args.action.unwrap_or_else(|| {
        if uninstall_receipt_dir.is_some() {
            InstallAction::Uninstall
        } else {
            InstallAction::Install
        }
    });
    let scope = args.scope.unwrap_or(manifest.install.default_scope);

    let mut request = InstallRequest::for_manifest(manifest, action);
    request.scope = scope;
    request.install_dir = args.dir.clone().or(fallback_dir).or(uninstall_receipt_dir);
    request.selected_components = args.components.clone().unwrap_or_default();
    request.create_shortcuts = !args.no_shortcuts;
    request.add_to_path = !args.no_path;
    request.dry_run = args.dry_run;
    request.force = args.force;

    let logger = LogSink::new(args.log.as_deref())?;
    let engine = InstallEngine::new(sys);
    let payload_ref = payload.map(|src| src as &dyn PayloadSource);
    let cancel = CancellationToken::new();

    match engine.execute(request, payload_ref, &logger, &cancel) {
        Ok(outcome) => {
            logger.write_line(&format!(
                "Completed {:?} in {}",
                outcome.action,
                outcome.install_dir.display()
            ));
            Ok(ExitCode::Success)
        }
        Err(err) => {
            logger.write_line(&format!("Failed: {err}"));
            Err(err)
        }
    }
}

/// 装配图形向导启动配置（含既有安装探测、卸载直达判定与分类磁盘体积明细）。
pub fn prepare_gui_launch_config(
    args: &RuntimeCliArgs,
    sys: Arc<dyn SystemAdapter>,
    manifest: InstallerManifest,
    payload: Option<Arc<UpkgPayloadSource>>,
    fallback_dir: Option<PathBuf>,
) -> Result<GuiLaunchConfig> {
    let engine = InstallEngine::new(sys.as_ref());
    let uninstall_receipt_dir = detect_uninstall_launch(args, sys.as_ref());
    let initial_scope = args.scope.unwrap_or(manifest.install.default_scope);
    let dir_override = args
        .dir
        .as_deref()
        .or(fallback_dir.as_deref())
        .or(uninstall_receipt_dir.as_deref());
    let default_dir = engine.resolve_install_dir(&manifest, initial_scope, dir_override);
    let existing_state = engine.detect_existing_install(&manifest, initial_scope, dir_override)?;

    let initial_action =
        if uninstall_receipt_dir.is_some() || args.action == Some(InstallAction::Uninstall) {
            Some(InstallAction::Uninstall)
        } else {
            args.action
        };
    let uninstall_breakdown = if initial_action == Some(InstallAction::Uninstall)
        || !matches!(existing_state, ExistingInstallState::NotInstalled)
    {
        engine.calculate_uninstall_sizes(&default_dir).ok()
    } else {
        None
    };

    let log_path = args.log.clone();
    let sys_worker = Arc::clone(&sys);
    // `InstallerApp::start_worker` 已在独立后台线程中调用该回调，此处直接同步执行避免双层建线程。
    let worker: InstallWorkerFn = Arc::new(move |request, progress, cancel, done| {
        let file_logger = log_path
            .as_deref()
            .and_then(|p| LogSink::new(Some(p)).ok())
            .map(Arc::new);
        let logger_for_sink = file_logger.clone();
        let saw_rollback = Arc::new(AtomicBool::new(false));
        let saw_rollback_sink = Arc::clone(&saw_rollback);

        let combined_sink = FnProgressSink::new(move |event: InstallProgress| {
            if event.stage == InstallStage::RollingBack {
                saw_rollback_sink.store(true, Ordering::SeqCst);
            }
            if let Some(logger) = &logger_for_sink {
                logger.on_progress(event.clone());
            }
            progress.on_progress(event);
        });

        let engine = InstallEngine::new(sys_worker.as_ref());
        let payload_ref = payload.as_deref().map(|src| src as &dyn PayloadSource);
        let completion = match engine.execute(request, payload_ref, &combined_sink, &cancel) {
            Ok(outcome) => {
                if let Some(logger) = &file_logger {
                    logger.write_line(&format!(
                        "Completed {:?} in {}",
                        outcome.action,
                        outcome.install_dir.display()
                    ));
                }
                WorkerCompletion::Succeeded(Box::new(outcome))
            }
            Err(err) => {
                if let Some(logger) = &file_logger {
                    logger.write_line(&format!("Failed: {err}"));
                }
                WorkerCompletion::Failed {
                    rolled_back: saw_rollback.load(Ordering::SeqCst),
                    exit_code: err.exit_code(),
                    message: err.to_string(),
                }
            }
        };
        done(completion);
    });

    let sys_resolver = Arc::clone(&sys);
    let manifest_resolver = manifest.clone();
    let default_dir_resolver: DefaultDirResolverFn = Arc::new(move |scope| {
        let engine = InstallEngine::new(sys_resolver.as_ref());
        engine.resolve_install_dir(&manifest_resolver, scope, None)
    });

    let executable = manifest.app.executable.clone();
    let on_launch_app: LaunchAppFn = Arc::new(move |outcome| {
        let exe_path = outcome.install_dir.join(&executable);
        let _ = Command::new(&exe_path)
            .current_dir(&outcome.install_dir)
            .spawn();
    });

    Ok(GuiLaunchConfig {
        manifest,
        existing_state,
        default_dir,
        worker,
        default_dir_resolver: Some(default_dir_resolver),
        on_launch_app: Some(on_launch_app),
        initial_action,
        uninstall_breakdown,
    })
}

/// 图形向导模式执行：探测既有安装状态、装配后台线程执行器并启动 Fluent 向导窗口。
fn run_gui(
    args: &RuntimeCliArgs,
    sys: Arc<dyn SystemAdapter>,
    manifest: InstallerManifest,
    payload: Option<Arc<UpkgPayloadSource>>,
    fallback_dir: Option<PathBuf>,
) -> Result<ExitCode> {
    let config = prepare_gui_launch_config(args, sys, manifest, payload, fallback_dir)?;
    run_installer_gui(config)
}

/// 静默模式进度日志接收器：将每条进度同步写入可选日志文件。
struct LogSink {
    file: Option<Mutex<File>>,
}

impl LogSink {
    /// 打开或创建可选日志文件（自动创建缺失父目录，采用追加写入模式）。
    fn new(log_path: Option<&Path>) -> Result<Self> {
        let file = match log_path {
            Some(path) => {
                if let Some(parent) = path.parent()
                    && !parent.as_os_str().is_empty()
                {
                    fs::create_dir_all(parent)?;
                }
                let handle = OpenOptions::new().create(true).append(true).open(path)?;
                Some(Mutex::new(handle))
            }
            None => None,
        };
        Ok(Self { file })
    }

    /// 向日志文件追加写入一行文本。
    fn write_line(&self, line: &str) {
        if let Some(mutex) = &self.file
            && let Ok(mut file) = mutex.lock()
        {
            let _ = writeln!(file, "{line}");
            let _ = file.flush();
        }
    }
}

impl ProgressSink for LogSink {
    fn on_progress(&self, event: InstallProgress) {
        let line = match &event.detail {
            Some(detail) => format!(
                "[{:3}%] [{:?}] {} ({detail})",
                event.percent, event.stage, event.message
            ),
            None => format!(
                "[{:3}%] [{:?}] {}",
                event.percent, event.stage, event.message
            ),
        };
        self.write_line(&line);
    }
}

/// 向指定日志文件追加写入单行文本（用于顶层错误记录）。
fn append_log_line(path: &Path, line: &str) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    writeln!(file, "{line}")?;
    file.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use unbound_installer_core::{ExitCode, InstallAction, InstallerError, RuntimeCliArgs};
    use unbound_installer_win::MockSystemAdapter;

    use super::{resolve_package_path, run_with_adapter};

    #[test]
    fn resolve_package_path_errors_without_payload_for_install() {
        let mock = MockSystemAdapter::new();
        let args = RuntimeCliArgs {
            silent: true,
            ..RuntimeCliArgs::default()
        };
        let err = resolve_package_path(&args, &mock)
            .expect_err("install without payload or --package should fail");
        assert!(matches!(err, InstallerError::InvalidArguments(_)));
    }

    #[test]
    fn resolve_package_path_returns_none_for_uninstall_without_payload() {
        let mock = MockSystemAdapter::new();
        let args = RuntimeCliArgs {
            silent: true,
            action: Some(InstallAction::Uninstall),
            ..RuntimeCliArgs::default()
        };
        let resolved =
            resolve_package_path(&args, &mock).expect("uninstall allows receipt fallback");
        assert!(resolved.is_none());
    }

    #[test]
    fn help_and_version_return_success() {
        let mock: Arc<dyn unbound_installer_core::SystemAdapter> =
            Arc::new(MockSystemAdapter::new());

        let help_args = RuntimeCliArgs {
            help: true,
            ..RuntimeCliArgs::default()
        };
        assert_eq!(
            run_with_adapter(&help_args, Arc::clone(&mock)),
            ExitCode::Success
        );

        let version_args = RuntimeCliArgs {
            version: true,
            ..RuntimeCliArgs::default()
        };
        assert_eq!(run_with_adapter(&version_args, mock), ExitCode::Success);
    }

    #[test]
    fn is_uninstaller_executable_matches_case_insensitively() {
        use std::path::Path;

        use super::is_uninstaller_executable;

        assert!(is_uninstaller_executable(Path::new("/opt/app/uninstall")));
        assert!(is_uninstaller_executable(Path::new(
            "C:/Program Files/App/uninstall.exe"
        )));
        assert!(is_uninstaller_executable(Path::new("UNINSTALL.EXE")));
        assert!(!is_uninstaller_executable(Path::new("setup.exe")));
        assert!(!is_uninstaller_executable(Path::new("app-uninstaller.exe")));
    }

    #[test]
    fn double_click_uninstall_exe_enters_uninstall_gui_with_and_without_payload() {
        use std::path::PathBuf;

        use tempfile::TempDir;
        use unbound_installer_core::{
            AppMetadata, CURRENT_SCHEMA_VERSION, ComponentSpec, InstallConfig, InstallReceipt,
            InstallScope, InstallerManifest, ScopePolicy, SystemAdapter, ThemeSpec,
        };
        use unbound_installer_pack::UpkgPacker;

        use super::{detect_uninstall_launch, load_runtime_context, prepare_gui_launch_config};

        let tmp = TempDir::new().expect("tempdir");
        let install_dir = tmp.path().join("installed_app");
        let cache_dir = tmp.path().join("cache_dir");
        let data_dir = tmp.path().join("data_dir");
        let payload_src = tmp.path().join("src");
        std::fs::create_dir_all(&payload_src).expect("create payload src");
        std::fs::write(payload_src.join("demo.exe"), b"payload-demo-bin").expect("write demo");

        let manifest = InstallerManifest {
            schema_version: CURRENT_SCHEMA_VERSION,
            app: AppMetadata {
                id: "com.unbound.uninst-test".to_owned(),
                name: "Uninstall Test".to_owned(),
                version: "1.0.0".to_owned(),
                publisher: "Unbound".to_owned(),
                description: None,
                homepage: None,
                support_url: None,
                license_file: None,
                license_text: None,
                executable: "demo.exe".to_owned(),
                icon: None,
            },
            install: InstallConfig {
                scope: ScopePolicy::PerUser,
                default_scope: InstallScope::PerUser,
                ..InstallConfig::default()
            },
            components: vec![ComponentSpec {
                id: "core".to_owned(),
                name: "Core".to_owned(),
                description: None,
                required: true,
                default_selected: true,
                size_bytes: 1024,
                depends_on: Vec::new(),
                payload_prefix: String::new(),
            }],
            shortcuts: Vec::new(),
            path_entries: Vec::new(),
            file_associations: Vec::new(),
            registry_entries: Vec::new(),
            hooks: Default::default(),
            theme: ThemeSpec::default(),
        };

        // 1. 带内嵌 UPKG 载荷的 uninstall.exe 双击启动（无命令行参数）应强制切入卸载模式。
        let embedded_uninstaller = install_dir.join("uninstall.exe");
        UpkgPacker::new()
            .pack_with_stub_bytes(b"STUB", &manifest, &payload_src, &embedded_uninstaller)
            .expect("pack embedded uninstaller");

        let mock = Arc::new(MockSystemAdapter::new());
        mock.set_current_executable(&embedded_uninstaller, b"EMBEDDED".to_vec());
        mock.seed_file(install_dir.join("demo.exe"), vec![0x11u8; 2048]);
        mock.seed_file(cache_dir.join("c.bin"), vec![0x22u8; 512]);
        mock.seed_file(data_dir.join("d.db"), vec![0x33u8; 1024]);

        let receipt = InstallReceipt {
            schema_version: CURRENT_SCHEMA_VERSION,
            app_id: manifest.app.id.clone(),
            app_name: manifest.app.name.clone(),
            version: manifest.app.version.clone(),
            scope: InstallScope::PerUser,
            install_dir: install_dir.clone(),
            installed_components: vec!["core".to_owned()],
            installed_files: vec![install_dir.join("demo.exe")],
            shortcuts: Vec::new(),
            path_entries: Vec::new(),
            file_associations: Vec::new(),
            registry_entries: Vec::new(),
            arp_registered: true,
            uninstaller_path: Some(embedded_uninstaller.clone()),
            data_dirs: vec![data_dir.clone()],
            cache_dirs: vec![cache_dir.clone()],
        };
        receipt
            .save_to_adapter(mock.as_ref())
            .expect("save receipt");

        let double_click_args = RuntimeCliArgs::default();
        assert_eq!(
            detect_uninstall_launch(&double_click_args, mock.as_ref()),
            Some(install_dir.clone())
        );

        let sys_dyn: Arc<dyn SystemAdapter> = mock.clone();
        let pkg_path = resolve_package_path(&double_click_args, sys_dyn.as_ref())
            .expect("resolve embedded package");
        assert!(pkg_path.is_some());

        let (loaded_manifest, payload, fallback_dir) =
            load_runtime_context(pkg_path.as_deref(), &double_click_args, sys_dyn.as_ref())
                .expect("load context with embedded payload");
        let gui_cfg = prepare_gui_launch_config(
            &double_click_args,
            Arc::clone(&sys_dyn),
            loaded_manifest,
            payload,
            fallback_dir,
        )
        .expect("prepare gui launch config");
        assert_eq!(gui_cfg.initial_action, Some(InstallAction::Uninstall));
        let breakdown = gui_cfg
            .uninstall_breakdown
            .expect("uninstall breakdown populated");
        assert_eq!(breakdown.cache_bytes, 512);
        assert_eq!(breakdown.data_bytes, 1024);

        // 2. 无内嵌载荷（纯收据回退）的 uninstall.exe 双击启动同样应正常进入 GUI 卸载流程。
        let plain_uninstaller = install_dir.join("UNINSTALL.EXE");
        std::fs::write(&plain_uninstaller, b"PLAIN_STUB_NO_PAYLOAD").expect("write plain stub");
        mock.set_current_executable(&plain_uninstaller, b"PLAIN_STUB_NO_PAYLOAD".to_vec());

        let pkg_none = resolve_package_path(&double_click_args, sys_dyn.as_ref())
            .expect("plain uninstaller falls back to receipt");
        assert!(pkg_none.is_none());

        let (receipt_manifest, receipt_payload, receipt_fallback) =
            load_runtime_context(None, &double_click_args, sys_dyn.as_ref())
                .expect("load receipt fallback context");
        assert!(receipt_payload.is_none());
        assert_eq!(receipt_fallback, Some(PathBuf::from(&install_dir)));
        let fallback_cfg = prepare_gui_launch_config(
            &double_click_args,
            sys_dyn,
            receipt_manifest,
            receipt_payload,
            receipt_fallback,
        )
        .expect("prepare fallback uninstall gui config");
        assert_eq!(fallback_cfg.initial_action, Some(InstallAction::Uninstall));
        assert!(fallback_cfg.uninstall_breakdown.is_some());
    }
}
