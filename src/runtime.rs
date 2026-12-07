//! 双模式自包含安装运行时调度器（静默无头 CLI 与 Win11 Fluent GUI 向导）。

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;

use unbound_installer_core::{
    AppMetadata, CURRENT_SCHEMA_VERSION, CancellationToken, ComponentSpec, ExitCode,
    FnProgressSink, InstallAction, InstallConfig, InstallEngine, InstallProgress, InstallReceipt,
    InstallRequest, InstallScope, InstallerError, InstallerManifest, PayloadSource, ProgressSink,
    Result, RuntimeCliArgs, ScopePolicy, SystemAdapter, ThemeSpec,
};
use unbound_installer_pack::{UpkgPayloadSource, has_embedded_payload};
use unbound_installer_ui::{
    DefaultDirResolverFn, GuiLaunchConfig, InstallWorkerFn, LaunchAppFn, WorkerCompletion,
    run_installer_gui,
};
use unbound_installer_win::default_system_adapter;

/// 解析当前运行应当读取的 `UPKG` 安装包路径。
///
/// 解析优先级：
/// 1. 显式传入的 `--package <FILE>`；
/// 2. 当前可执行文件自身尾部是否挂载了 `UPKG` 载荷（`has_embedded_payload`）；
/// 3. 若未挂载载荷且当前动作明确为 `--uninstall`，返回 `Ok(None)` 以回退至安装收据卸载；
/// 4. 其余无载荷场景返回清晰的 `InstallerError::InvalidArguments`。
pub fn resolve_package_path(
    args: &RuntimeCliArgs,
    sys: &dyn SystemAdapter,
) -> Result<Option<PathBuf>> {
    if let Some(package) = &args.package {
        return Ok(Some(package.clone()));
    }

    if let Ok(exe_path) = sys.current_executable()
        && let Ok(true) = has_embedded_payload(&exe_path)
    {
        return Ok(Some(exe_path));
    }

    if args.action == Some(InstallAction::Uninstall) {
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
            eprintln!("Error: {err}");
            return err.exit_code();
        }
    };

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
    let action = args.action.unwrap_or(InstallAction::Install);
    let scope = args.scope.unwrap_or(manifest.install.default_scope);

    let mut request = InstallRequest::for_manifest(manifest, action);
    request.scope = scope;
    request.install_dir = args.dir.clone().or(fallback_dir);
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

/// 图形向导模式执行：探测既有安装状态、装配后台线程执行器并启动 Fluent 向导窗口。
fn run_gui(
    args: &RuntimeCliArgs,
    sys: Arc<dyn SystemAdapter>,
    manifest: InstallerManifest,
    payload: Option<Arc<UpkgPayloadSource>>,
    fallback_dir: Option<PathBuf>,
) -> Result<ExitCode> {
    let engine = InstallEngine::new(sys.as_ref());
    let initial_scope = args.scope.unwrap_or(manifest.install.default_scope);
    let dir_override = args.dir.as_deref().or(fallback_dir.as_deref());
    let default_dir = engine.resolve_install_dir(&manifest, initial_scope, dir_override);
    let existing_state = engine.detect_existing_install(&manifest, initial_scope, dir_override)?;

    let log_path = args.log.clone();
    let sys_worker = Arc::clone(&sys);
    let worker: InstallWorkerFn = Arc::new(move |request, progress, cancel, done| {
        let sys_thread = Arc::clone(&sys_worker);
        let payload_thread = payload.clone();
        let log_thread = log_path.clone();

        thread::spawn(move || {
            let file_logger = log_thread
                .as_deref()
                .and_then(|p| LogSink::new(Some(p)).ok());
            let combined_sink = FnProgressSink::new(move |event: InstallProgress| {
                if let Some(logger) = &file_logger {
                    logger.on_progress(event.clone());
                }
                progress.on_progress(event);
            });

            let engine = InstallEngine::new(sys_thread.as_ref());
            let payload_ref = payload_thread
                .as_deref()
                .map(|src| src as &dyn PayloadSource);
            let completion = match engine.execute(request, payload_ref, &combined_sink, &cancel) {
                Ok(outcome) => WorkerCompletion::Succeeded(Box::new(outcome)),
                Err(err) => WorkerCompletion::Failed {
                    rolled_back: error_implies_rollback(&err),
                    exit_code: err.exit_code(),
                    message: err.to_string(),
                },
            };
            done(completion);
        });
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

    let config = GuiLaunchConfig {
        manifest,
        existing_state,
        default_dir,
        worker,
        default_dir_resolver: Some(default_dir_resolver),
        on_launch_app: Some(on_launch_app),
    };

    run_installer_gui(config)
}

/// 判断给定错误是否发生在事务副作用之后（需要提示已回滚）。
const fn error_implies_rollback(err: &InstallerError) -> bool {
    !matches!(
        err,
        InstallerError::ManifestParse(_)
            | InstallerError::ManifestValidation(_)
            | InstallerError::InvalidArguments(_)
            | InstallerError::ElevationRequired
            | InstallerError::ProcessRunning(_)
            | InstallerError::InsufficientDiskSpace { .. }
            | InstallerError::IntegrityError(_)
            | InstallerError::AlreadyInstalled { .. }
            | InstallerError::DowngradeBlocked { .. }
            | InstallerError::NotInstalled(_)
            | InstallerError::MissingPayload
            | InstallerError::ComponentNotFound(_)
    )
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
}
