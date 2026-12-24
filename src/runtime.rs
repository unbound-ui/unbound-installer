//! 双模式自包含安装运行时调度器（静默无头 CLI 与 Win11 Fluent GUI 向导）。

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
#[cfg(feature = "gui")]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use unbound_installer_core::{
    ARTIFACTS_PROTOCOL_VERSION, AppMetadata, ApplyOverallStatus, ArtifactOperationOutcome,
    ArtifactOperationResult, ArtifactRegistry, ArtifactState, ArtifactsApplyPlan,
    ArtifactsApplyResult, ArtifactsQueryResponse, ArtifactsSubcommand, CURRENT_SCHEMA_VERSION,
    CancellationToken, ComponentSpec, CustomStep, ExistingInstallState, ExitCode, InstallAction,
    InstallConfig, InstallEngine, InstallProgress, InstallReceipt, InstallRequest, InstallScope,
    InstallerError, InstallerManifest, PayloadSource, ProgressSink, Result, RuntimeCliArgs,
    ScopePolicy, ShortcutResolveMode, SystemAdapter, ThemeSpec, UninstallSizeBreakdown,
    resolve_shortcut_defaults,
};
#[cfg(feature = "gui")]
use unbound_installer_core::{FnProgressSink, InstallStage};
use unbound_installer_pack::{UpkgPayloadSource, has_embedded_payload};
#[cfg(feature = "gui")]
use unbound_installer_ui::crash::{CrashPreset, CrashRuntime};
#[cfg(feature = "gui")]
use unbound_installer_ui::{
    DefaultDirResolverFn, GuiLaunchConfig, InstallWorkerFn, LaunchAppFn, SplashConfig,
    UninstallSizeScannerFn, WizardExtension, WorkerCompletion, run_installer_gui,
    run_visual_scene_gui,
};
use unbound_installer_win::{attach_parent_console, default_system_adapter};

/// 维护模式临时文件与会话目录的进程内递增序号（防同毫秒碰撞）。
static TEMP_ARTIFACT_SEQ: AtomicU64 = AtomicU64::new(1);

/// 安装器统一崩溃报告议题链接。
#[cfg(feature = "gui")]
const INSTALLER_ISSUE_URL: &str = "https://github.com/unbound-ui/unbound-installer/issues";

/// 按命令行运行模式选择安装器崩溃运行时预设：
/// 静默/CLI/产物维护/孤儿清理等无交互场景使用 [`CrashPreset::SilentTool`]，
/// 其余图形向导场景使用 [`CrashPreset::DesktopApp`]。
#[cfg(feature = "gui")]
#[must_use]
pub fn select_installer_crash_preset(args: &RuntimeCliArgs) -> CrashPreset {
    if args.silent
        || args.help
        || args.version
        || args.artifacts.is_some()
        || args.cleanup_orphan.is_some()
    {
        CrashPreset::SilentTool
    } else {
        CrashPreset::DesktopApp
    }
}

/// 解析安装器显式本地崩溃日志目录（遵守 ADR-0062，不依赖隐式全局默认路径）。
///
/// 优先级：
/// 1. 若用户显式指定 `--log <path>`，则落在日志同级目录下的 `crashes/` 子目录；
/// 2. Windows 使用 `%LOCALAPPDATA%/unbound-installer/crashes`；
/// 3. Unix 优先使用 `$XDG_STATE_HOME/unbound-installer/crashes`，其次 `$HOME/.local/state/unbound-installer/crashes`；
/// 4. 兜底回落至系统临时目录下的 `unbound-installer/crashes`。
#[cfg(feature = "gui")]
#[must_use]
pub fn resolve_installer_crash_dir(args: &RuntimeCliArgs) -> PathBuf {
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

    resolve_installer_crash_dir_from(
        args.log.as_deref(),
        local_app_data.as_deref(),
        xdg_state_home.as_deref(),
        home_dir.as_deref(),
        &temp_dir,
    )
}

/// 纯函数版本的安装器崩溃目录解析（便于跨平台确定性单元测试，不触碰真实环境变量）。
#[cfg(feature = "gui")]
fn resolve_installer_crash_dir_from(
    log_path: Option<&Path>,
    local_app_data: Option<&Path>,
    xdg_state_home: Option<&Path>,
    home_dir: Option<&Path>,
    temp_dir: &Path,
) -> PathBuf {
    if let Some(log) = log_path {
        let base = log
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        return base.join("crashes");
    }

    if let Some(local) = local_app_data.filter(|p| !p.as_os_str().is_empty()) {
        return local.join("unbound-installer").join("crashes");
    }

    if let Some(xdg) = xdg_state_home.filter(|p| !p.as_os_str().is_empty()) {
        return xdg.join("unbound-installer").join("crashes");
    }

    if let Some(home) = home_dir.filter(|p| !p.as_os_str().is_empty()) {
        return home
            .join(".local")
            .join("state")
            .join("unbound-installer")
            .join("crashes");
    }

    temp_dir.join("unbound-installer").join("crashes")
}

/// 按命令行参数与显式崩溃目录安装并启动双平台统一 [`CrashRuntime`]。
///
/// 对 `--help` / `--version` 等只读速返路径采用 [`CrashRuntime::memory_only`]，确保零磁盘副作用；
/// 其余路径预先创建显式目录以保证 Linux 异步信号安全写盘可直接落盘。
#[cfg(feature = "gui")]
#[must_use]
pub fn install_installer_crash_runtime(args: &RuntimeCliArgs, crash_dir: PathBuf) -> CrashRuntime {
    if args.help || args.version {
        return CrashRuntime::memory_only("unbound-installer")
            .app_version(env!("CARGO_PKG_VERSION"))
            .preset(CrashPreset::SilentTool)
            .install();
    }

    let _ = fs::create_dir_all(&crash_dir);
    let preset = select_installer_crash_preset(args);
    CrashRuntime::builder("unbound-installer", crash_dir)
        .app_version(env!("CARGO_PKG_VERSION"))
        .preset(preset)
        .file_prefix("unbound-installer-crash")
        .issue_url(INSTALLER_ISSUE_URL)
        .install()
}

/// 传递给 L3 完全自定义 GUI 运行器的已解析上下文。
pub struct RuntimeLaunchContext {
    /// 解析后的命令行参数。
    pub args: RuntimeCliArgs,
    /// 操作系统副作用抽象适配器。
    pub sys: Arc<dyn SystemAdapter>,
    /// 已校验的安装清单。
    pub manifest: InstallerManifest,
    /// 可选的内嵌或外部 `UPKG` 载荷源（无载荷卸载回退模式下为 `None`）。
    pub payload: Option<Arc<UpkgPayloadSource>>,
    /// 启动前探测到的既有安装状态。
    pub existing_state: ExistingInstallState,
    /// 初始默认安装目录（若本机已安装且未指定 `--dir`，自动指向既有自定义路径）。
    pub default_dir: PathBuf,
    /// 可选的初始生命周期动作覆盖（例如双击 `uninstall.exe` 时为 `Some(InstallAction::Uninstall)`）。
    pub initial_action: Option<InstallAction>,
    /// 可选的卸载前分类磁盘体积明细。
    pub uninstall_breakdown: Option<UninstallSizeBreakdown>,
    /// 已注册的原生自定义事务步骤列表。
    pub custom_steps: Vec<Arc<dyn CustomStep>>,
}

/// L3 完全自定义 GUI 入口回调签名。
pub type GuiRunnerFn = Arc<dyn Fn(RuntimeLaunchContext) -> Result<ExitCode> + Send + Sync>;

/// 可扩展的安装运行时门面（同时服务 L1 默认轨、L2 扩展轨与 L3 完全自定义 GUI 轨）。
#[derive(Default)]
pub struct InstallerRuntime {
    custom_steps: Vec<Arc<dyn CustomStep>>,
    #[cfg(feature = "gui")]
    wizard_extension: Option<Arc<dyn WizardExtension>>,
    #[cfg(feature = "gui")]
    splash: Option<SplashConfig>,
    gui_runner: Option<GuiRunnerFn>,
}

/// [`InstallerRuntime`] 链式构建器。
#[derive(Default)]
pub struct InstallerRuntimeBuilder {
    runtime: InstallerRuntime,
}

impl InstallerRuntimeBuilder {
    /// 注册一个原生 Rust 自定义事务步骤（参与 `TransactionJournal` 严格 LIFO 逆序回滚）。
    #[must_use]
    pub fn with_custom_step(mut self, step: impl CustomStep + 'static) -> Self {
        self.runtime.custom_steps.push(Arc::new(step));
        self
    }

    /// 注册共享引用形式的原生 Rust 自定义事务步骤。
    #[must_use]
    pub fn with_custom_step_arc(mut self, step: Arc<dyn CustomStep>) -> Self {
        self.runtime.custom_steps.push(step);
        self
    }

    /// 注册 L2 图形向导扩展（支持覆写内置页、插入自定义步骤页与拦截事件）。
    #[cfg(feature = "gui")]
    #[must_use]
    pub fn with_wizard_extension(mut self, extension: Arc<dyn WizardExtension>) -> Self {
        self.runtime.wizard_extension = Some(extension);
        self
    }

    /// 配置内置图形向导的启动画面参数（默认启用 `SplashConfig::default()`）。
    #[cfg(feature = "gui")]
    #[must_use]
    pub fn with_splash(mut self, splash: SplashConfig) -> Self {
        self.runtime.splash = Some(splash);
        self
    }

    /// 注册 L3 完全自定义 GUI 运行器（接管图形模式启动，同时继续复用载荷解析、ARP 探测与静默 CLI）。
    #[must_use]
    pub fn with_gui_runner(mut self, runner: GuiRunnerFn) -> Self {
        self.runtime.gui_runner = Some(runner);
        self
    }

    /// 完成构建并返回 [`InstallerRuntime`]。
    #[must_use]
    pub fn build(self) -> InstallerRuntime {
        self.runtime
    }
}

impl InstallerRuntime {
    /// 创建链式运行时构建器。
    #[must_use]
    pub fn builder() -> InstallerRuntimeBuilder {
        InstallerRuntimeBuilder::default()
    }

    /// 使用指定的 [`SystemAdapter`] 执行安装运行时（支持静默 CLI 与图形向导双模式）。
    #[must_use]
    pub fn run_with_adapter(&self, args: &RuntimeCliArgs, sys: Arc<dyn SystemAdapter>) -> ExitCode {
        if args.help {
            print!("{}", RuntimeCliArgs::help_text("unbound-installer"));
            return ExitCode::Success;
        }

        if args.version {
            println!("unbound-installer {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::Success;
        }

        match self.run_with_adapter_inner(args, sys) {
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
    pub fn run_from_env(&self) -> ExitCode {
        let args = match RuntimeCliArgs::parse_args(std::env::args_os().skip(1)) {
            Ok(parsed) => parsed,
            Err(err) => {
                attach_parent_console();
                eprintln!("Error: {err}");
                return err.exit_code();
            }
        };

        // Windows GUI 子系统下仅在 CLI 静默/维护/帮助/版本模式按需附加父进程控制台，双击启动绝不弹黑框。
        if args.silent || args.help || args.version || args.artifacts.is_some() {
            attach_parent_console();
        }

        // 在进入任何实际安装/GUI 逻辑前尽早接入双平台统一崩溃运行时，并持有至进程退出。
        #[cfg(feature = "gui")]
        let _crash_runtime =
            install_installer_crash_runtime(&args, resolve_installer_crash_dir(&args));

        let sys: Arc<dyn SystemAdapter> = Arc::from(default_system_adapter());
        self.run_with_adapter(&args, sys)
    }

    /// 使用指定的系统适配器与标准输入/输出流执行安装产物维护子命令（便于无进程隔离集成测试）。
    pub fn run_artifacts_with_io(
        &self,
        args: &RuntimeCliArgs,
        sys: &dyn SystemAdapter,
        stdin: &mut dyn Read,
        stdout: &mut dyn Write,
    ) -> Result<ExitCode> {
        if args.help {
            write!(stdout, "{}", RuntimeCliArgs::help_text("unbound-installer"))?;
            stdout.flush()?;
            return Ok(ExitCode::Success);
        }
        if args.version {
            writeln!(stdout, "unbound-installer {}", env!("CARGO_PKG_VERSION"))?;
            stdout.flush()?;
            return Ok(ExitCode::Success);
        }
        let Some(subcmd) = &args.artifacts else {
            return Err(InstallerError::InvalidArguments(
                "expected 'artifacts' subcommand".to_owned(),
            ));
        };
        run_artifacts_subcommand(subcmd, args.dir.as_deref(), sys, stdin, stdout)
    }

    /// 内部可返回 `Result<ExitCode>` 的运行时调度实现。
    fn run_with_adapter_inner(
        &self,
        args: &RuntimeCliArgs,
        sys: Arc<dyn SystemAdapter>,
    ) -> Result<ExitCode> {
        // 内部轻量孤儿清理模式：无需加载 UPKG 载荷或收据，等待原进程退出后直接删净目标文件与空目录。
        if let Some((parent_pid, target_file)) = &args.cleanup_orphan {
            return run_cleanup_orphan(
                sys.as_ref(),
                *parent_pid,
                target_file,
                args.cleanup_dir.as_deref(),
            );
        }

        // 无载荷纯 Stub 安装产物维护模式（artifacts query / artifacts apply）：
        // 直接走无头维护分发，既不要求内嵌 UPKG 载荷，也不弹 GUI。
        if let Some(scene) = &args.visual_scene {
            #[cfg(feature = "gui")]
            {
                return run_visual_scene_gui(
                    scene,
                    args.visual_lang.as_deref(),
                    args.visual_theme.as_deref(),
                );
            }
            #[cfg(not(feature = "gui"))]
            {
                let _ = scene;
                return Err(InstallerError::InvalidArguments(
                    "GUI support is disabled; cannot render --visual-scene".to_owned(),
                ));
            }
        }

        if let Some(subcmd) = &args.artifacts {
            let mut stdin = std::io::stdin().lock();
            let mut stdout = std::io::stdout().lock();
            return run_artifacts_subcommand(
                subcmd,
                args.dir.as_deref(),
                sys.as_ref(),
                &mut stdin,
                &mut stdout,
            );
        }

        // 若当前为 GUI 卸载接力子进程，先等待原安装目录内的卸载进程退出释放文件句柄。
        let relay_self_exe = if let Some((parent_pid, _original_exe)) = &args.uninstall_relay {
            let _ = sys.wait_for_process_exit(*parent_pid, 15_000);
            sys.current_executable().ok()
        } else {
            None
        };

        // GUI 模式从安装目录内直接启动卸载时，复制到 %TEMP% 拉起 UninstallRelay 接力进程并立即退出，
        // 彻底避免运行中自身锁定 <install_dir>\uninstall.exe 与 <install_dir>。
        let uninstall_receipt_dir = detect_uninstall_launch(args, sys.as_ref());
        if !args.silent
            && args.uninstall_relay.is_none()
            && let Some(install_dir) = &uninstall_receipt_dir
            && let Ok(current_exe) = sys.current_executable()
            && unbound_installer_core::traits::path_is_within(&current_exe, install_dir)
        {
            spawn_gui_uninstall_relay(args, sys.as_ref(), &current_exe, install_dir)?;
            return Ok(ExitCode::Success);
        }

        let (manifest, payload, fallback_dir) = load_runtime_context_from_args(args, sys.as_ref())?;

        let result = if args.silent {
            run_silent(
                args,
                sys.as_ref(),
                manifest,
                payload.as_deref(),
                fallback_dir,
                uninstall_receipt_dir,
                &self.custom_steps,
            )
        } else if let Some(custom_runner) = &self.gui_runner {
            let launch_ctx = build_launch_context(
                args,
                Arc::clone(&sys),
                manifest,
                payload,
                fallback_dir,
                uninstall_receipt_dir,
                self.custom_steps.clone(),
            )?;
            custom_runner(launch_ctx)
        } else {
            #[cfg(feature = "gui")]
            {
                let config = prepare_gui_launch_config_with_options(
                    args,
                    Arc::clone(&sys),
                    manifest,
                    payload,
                    fallback_dir,
                    uninstall_receipt_dir,
                    self.custom_steps.clone(),
                    self.wizard_extension.clone(),
                    self.splash.clone(),
                )?;
                run_installer_gui(config)
            }

            #[cfg(not(feature = "gui"))]
            {
                let _ = (manifest, payload, fallback_dir);
                Err(InstallerError::InvalidArguments(
                    "GUI support is disabled (enable feature `gui`, register a custom GUI runner, or pass --silent)".to_owned(),
                ))
            }
        };

        // 接力子进程退出前安排自身 %TEMP% 临时副本清理（无论用户确认卸载还是取消）。
        if let Some(self_exe) = relay_self_exe {
            let _ = sys.schedule_orphan_self_cleanup(&self_exe);
        }

        result
    }
}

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
    if args.artifacts.is_some() {
        return None;
    }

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
    if args.artifacts.is_some() {
        return Ok(None);
    }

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

/// 使用指定的 [`SystemAdapter`] 执行默认轨安装运行时（向后兼容便捷入口）。
#[must_use]
pub fn run_with_adapter(args: &RuntimeCliArgs, sys: Arc<dyn SystemAdapter>) -> ExitCode {
    InstallerRuntime::default().run_with_adapter(args, sys)
}

/// 从当前进程环境变量与命令行参数启动默认轨安装运行时并返回标准化退出码（向后兼容便捷入口）。
#[must_use]
pub fn run_from_env() -> ExitCode {
    InstallerRuntime::default().run_from_env()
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

/// 合并包路径探测与内嵌载荷打开：优先 `--package`，其次仅单次打开当前可执行文件探测 `UPKG` 载荷。
fn load_runtime_context_from_args(
    args: &RuntimeCliArgs,
    sys: &dyn SystemAdapter,
) -> Result<(
    InstallerManifest,
    Option<Arc<UpkgPayloadSource>>,
    Option<PathBuf>,
)> {
    if args.artifacts.is_some() {
        return load_runtime_context(None, args, sys);
    }

    if let Some(package) = &args.package {
        return load_runtime_context(Some(package.as_path()), args, sys);
    }

    let current_exe = sys.current_executable().ok();
    if let Some(exe_path) = &current_exe
        && let Ok(Some(source)) = UpkgPayloadSource::try_from_path(exe_path)
    {
        let manifest = source.manifest()?;
        return Ok((manifest, Some(Arc::new(source)), None));
    }

    let is_uninst_exe = current_exe
        .as_deref()
        .is_some_and(is_uninstaller_executable);
    if args.action == Some(InstallAction::Uninstall) || is_uninst_exe {
        return load_runtime_context(None, args, sys);
    }

    Err(InstallerError::InvalidArguments(
        "no embedded UPKG payload found in executable; pass --package <FILE>".to_owned(),
    ))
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
            parent: None,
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
                parent: None,
            })
            .collect()
    };

    let scope_policy = match receipt.scope {
        InstallScope::PerUser => ScopePolicy::PerUser,
        InstallScope::PerMachine => ScopePolicy::PerMachine,
    };

    let snapshot = receipt.manifest_snapshot.as_ref();
    let publisher = snapshot
        .map(|s| s.publisher.clone())
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| "Unknown Publisher".to_owned());
    let executable = snapshot
        .map(|s| s.executable.clone())
        .filter(|v| !v.trim().is_empty())
        .or_else(|| infer_executable_from_receipt(receipt))
        .unwrap_or_else(|| format!("{}.exe", receipt.app_id));
    let running_processes = snapshot
        .map(|s| s.running_processes.clone())
        .unwrap_or_default();
    let hooks = snapshot.map(|s| s.hooks.clone()).unwrap_or_default();
    let icon = snapshot.and_then(|s| s.icon.clone());
    let shortcuts = snapshot
        .and_then(|s| s.shortcuts.clone())
        .unwrap_or_default();
    let path_entries = snapshot
        .and_then(|s| s.path_entries.clone())
        .unwrap_or_default();
    let file_associations = snapshot
        .and_then(|s| s.file_associations.clone())
        .unwrap_or_default();
    let install_dir_cleanup_globs = if !receipt.install_dir_cleanup_globs.is_empty() {
        receipt.install_dir_cleanup_globs.clone()
    } else {
        snapshot
            .map(|s| s.install_dir_cleanup_globs.clone())
            .unwrap_or_default()
    };
    let storage_pointer_file = receipt
        .storage_pointer_file
        .as_ref()
        .or_else(|| snapshot.and_then(|s| s.storage_pointer_file.as_ref()))
        .map(|p| p.to_string_lossy().into_owned());
    let storage_paths = receipt
        .storage_paths
        .iter()
        .map(|item| unbound_installer_core::StoragePathSpec {
            path: item.path.to_string_lossy().into_owned(),
            category: item.category,
            cleanup_policy: item.cleanup_policy,
            prune_empty_parent: item.prune_empty_parent,
            match_glob: item.match_glob.clone(),
        })
        .collect();

    InstallerManifest {
        schema_version: CURRENT_SCHEMA_VERSION,
        app: AppMetadata {
            id: receipt.app_id.clone(),
            name: receipt.app_name.clone(),
            version: receipt.version.clone(),
            publisher,
            description: None,
            homepage: None,
            support_url: None,
            license_file: None,
            license_text: None,
            executable,
            icon,
            version_probe_args: Vec::new(),
        },
        install: InstallConfig {
            scope: scope_policy,
            default_scope: receipt.scope,
            running_processes,
            storage_pointer_file,
            install_dir_cleanup_globs,
            ..InstallConfig::default()
        },
        components,
        storage_paths,
        shortcuts,
        path_entries,
        file_associations,
        registry_entries: Vec::new(),
        hooks,
        theme: ThemeSpec::default(),
    }
}

/// 仅对缺少 `manifest_snapshot` 的旧版 v1 收据，从 `installed_files` 推断主可执行文件相对路径。
fn infer_executable_from_receipt(receipt: &InstallReceipt) -> Option<String> {
    for path in &receipt.installed_files {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.eq_ignore_ascii_case("uninstall.exe") || name.eq_ignore_ascii_case("uninstall") {
            continue;
        }
        if name.to_ascii_lowercase().ends_with(".exe") {
            if let Ok(rel) = path.strip_prefix(&receipt.install_dir) {
                return Some(rel.to_string_lossy().into_owned());
            }
            return Some(name.to_owned());
        }
    }
    None
}

/// 将应用标识符规范化为安全的临时文件名片段。
fn sanitize_relay_token(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() {
        "app".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// 复制位于安装目录内的卸载程序至 `%TEMP%` 并拉起 `UninstallRelay` 接力进程。
fn spawn_gui_uninstall_relay(
    args: &RuntimeCliArgs,
    sys: &dyn SystemAdapter,
    current_exe: &Path,
    install_dir: &Path,
) -> Result<PathBuf> {
    let temp_dir = sys
        .env_var("TEMP")
        .or_else(|| sys.env_var("TMP"))
        .filter(|v| !v.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);

    let app_token = InstallReceipt::load_from_adapter(sys, install_dir)
        .ok()
        .flatten()
        .map(|r| sanitize_relay_token(&r.app_id))
        .unwrap_or_else(|| "app".to_owned());
    let pid = std::process::id();
    let ext = current_exe
        .extension()
        .and_then(|e| e.to_str())
        .filter(|e| !e.is_empty());
    let relay_filename = match ext {
        Some(e) => format!("unbound-uninstall-{app_token}-{pid}.{e}"),
        None => format!("unbound-uninstall-{app_token}-{pid}"),
    };
    let relay_exe = temp_dir.join(relay_filename);
    sys.copy_file(current_exe, &relay_exe)?;

    let mut relay_args = vec![
        "--uninstall-relay".to_owned(),
        pid.to_string(),
        current_exe.to_string_lossy().into_owned(),
        "--uninstall".to_owned(),
        "--dir".to_owned(),
        install_dir.to_string_lossy().into_owned(),
    ];
    if let Some(scope) = args.scope {
        relay_args.push("--scope".to_owned());
        relay_args.push(match scope {
            InstallScope::PerUser => "user".to_owned(),
            InstallScope::PerMachine => "machine".to_owned(),
        });
    }
    if args.dry_run {
        relay_args.push("--dry-run".to_owned());
    }
    if args.force {
        relay_args.push("--force".to_owned());
    }
    if args.close_running {
        relay_args.push("--close-running".to_owned());
    }
    if let Some(log_path) = &args.log {
        relay_args.push("--log".to_owned());
        relay_args.push(log_path.to_string_lossy().into_owned());
    }
    if let Some(pkg) = &args.package {
        relay_args.push("--package".to_owned());
        relay_args.push(pkg.to_string_lossy().into_owned());
    }

    sys.spawn_detached(&relay_exe, &relay_args, &temp_dir)?;
    Ok(relay_exe)
}

/// 执行轻量孤儿清理模式：等待原进程退出后删净目标孤儿文件与可选空安装目录，并安排自身清理。
fn run_cleanup_orphan(
    sys: &dyn SystemAdapter,
    parent_pid: u32,
    target_file: &Path,
    cleanup_dir: Option<&Path>,
) -> Result<ExitCode> {
    let _ = sys.wait_for_process_exit(parent_pid, 30_000);

    // 应对防病毒扫描或文件系统释放句柄的极短延迟，做有界重试。
    for attempt in 0..10 {
        if !sys.path_exists(target_file) {
            break;
        }
        match sys.remove_file(target_file) {
            Ok(()) => break,
            Err(InstallerError::Io(io_err)) if io_err.kind() == std::io::ErrorKind::NotFound => {
                break;
            }
            Err(_) if attempt + 1 < 10 => {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(_) => {
                let _ = sys.schedule_delete_on_reboot(target_file);
                break;
            }
        }
    }

    if let Some(dir) = cleanup_dir
        && sys.is_dir(dir)
        && unbound_installer_core::is_safe_cleanup_path(dir, sys)
        && let Ok(entries) = sys.list_dir_entries(dir)
        && entries.is_empty()
    {
        let _ = sys.remove_dir(dir);
    }

    if let Ok(self_exe) = sys.current_executable() {
        let _ = sys.schedule_orphan_self_cleanup(&self_exe);
    }

    Ok(ExitCode::Success)
}

/// 临时维护会话目录 RAII 清理守卫，确保退出前自动清理临时 `plan.json` / `result.json` 与目录。
struct TempSessionDirGuard<'a> {
    sys: &'a dyn SystemAdapter,
    dir: PathBuf,
}

impl Drop for TempSessionDirGuard<'_> {
    fn drop(&mut self) {
        let _ = self.sys.remove_dir_all(&self.dir);
    }
}

/// 分发无头安装产物维护子命令（`artifacts query` / `artifacts apply`）。
fn run_artifacts_subcommand(
    subcmd: &ArtifactsSubcommand,
    dir_override: Option<&Path>,
    sys: &dyn SystemAdapter,
    stdin: &mut dyn Read,
    stdout: &mut dyn Write,
) -> Result<ExitCode> {
    match subcmd {
        ArtifactsSubcommand::Query { json: _ } => run_artifacts_query(dir_override, sys, stdout),
        ArtifactsSubcommand::Apply {
            json: _,
            plan_file,
            result_file,
        } => run_artifacts_apply(
            dir_override,
            plan_file.as_deref(),
            result_file.as_deref(),
            sys,
            stdin,
            stdout,
        ),
    }
}

/// 解析安装产物维护命令的目标安装目录（优先 `--dir`，缺省取当前可执行文件所在目录）。
fn resolve_artifacts_install_dir(
    dir_override: Option<&Path>,
    sys: &dyn SystemAdapter,
) -> Result<PathBuf> {
    if let Some(dir) = dir_override {
        return Ok(dir.to_path_buf());
    }
    let exe = sys.current_executable()?;
    exe.parent().map(Path::to_path_buf).ok_or_else(|| {
        InstallerError::InvalidArguments(
            "cannot determine installation directory for artifacts command; pass --dir <PATH>"
                .to_owned(),
        )
    })
}

/// 构造收据缺失时的平稳降级空查询快照。
fn empty_artifacts_query_response(sys: &dyn SystemAdapter) -> ArtifactsQueryResponse {
    ArtifactsQueryResponse {
        protocol_version: ARTIFACTS_PROTOCOL_VERSION,
        app_id: String::new(),
        scope: InstallScope::PerUser,
        elevation_required: false,
        elevation_supported: sys.supports_interactive_elevation(),
        artifacts: Vec::new(),
    }
}

/// 执行 `artifacts query --json`：加载收据并通过 `ArtifactRegistry` 探测实时状态。
fn run_artifacts_query(
    dir_override: Option<&Path>,
    sys: &dyn SystemAdapter,
    stdout: &mut dyn Write,
) -> Result<ExitCode> {
    let install_dir = resolve_artifacts_install_dir(dir_override, sys)?;
    let registry = ArtifactRegistry::with_builtins();
    let response = match InstallReceipt::load_from_adapter(sys, &install_dir)? {
        Some(receipt) => registry.query(sys, &receipt)?,
        None => empty_artifacts_query_response(sys),
    };
    let json = serde_json::to_string_pretty(&response).map_err(|err| InstallerError::System {
        operation: "serialize_artifacts_query".to_owned(),
        detail: err.to_string(),
    })?;
    writeln!(stdout, "{json}")?;
    stdout.flush()?;
    Ok(ExitCode::Success)
}

/// 执行 `artifacts apply`：支持 stdin/stdout 与 `--plan-file`/`--result-file` 双通道、`PerMachine` 自提权与防重解析点校验。
fn run_artifacts_apply(
    dir_override: Option<&Path>,
    plan_file: Option<&Path>,
    result_file: Option<&Path>,
    sys: &dyn SystemAdapter,
    stdin: &mut dyn Read,
    stdout: &mut dyn Write,
) -> Result<ExitCode> {
    let plan_bytes = if let Some(path) = plan_file {
        ensure_not_symlink_or_reparse_point(sys, path, "--plan-file")?;
        sys.read_file(path)?
    } else {
        let mut buf = Vec::new();
        stdin.read_to_end(&mut buf)?;
        buf
    };

    let plan: ArtifactsApplyPlan = serde_json::from_slice(&plan_bytes).map_err(|err| {
        InstallerError::InvalidArguments(format!(
            "failed to parse artifacts apply plan JSON: {err}"
        ))
    })?;
    if plan.protocol_version != ARTIFACTS_PROTOCOL_VERSION {
        return Err(InstallerError::InvalidArguments(format!(
            "unsupported artifacts protocol version {}; expected {}",
            plan.protocol_version, ARTIFACTS_PROTOCOL_VERSION
        )));
    }

    if let Some(path) = result_file {
        ensure_not_symlink_or_reparse_point(sys, path, "--result-file")?;
    }

    let install_dir = resolve_artifacts_install_dir(dir_override, sys)?;
    let registry = ArtifactRegistry::with_builtins();

    let Some(mut receipt) = InstallReceipt::load_from_adapter(sys, &install_dir)? else {
        let snapshot = empty_artifacts_query_response(sys);
        if plan.operations.is_empty() {
            let result = ArtifactsApplyResult {
                protocol_version: ARTIFACTS_PROTOCOL_VERSION,
                status: ApplyOverallStatus::Ok,
                results: Vec::new(),
                snapshot,
            };
            emit_apply_result(sys, &result, result_file, stdout)?;
            return Ok(ExitCode::Success);
        }
        let missing_msg = format!(
            "no existing installation receipt found in {}",
            install_dir.display()
        );
        let results = plan
            .operations
            .iter()
            .map(|op| ArtifactOperationResult {
                id: op.id.clone(),
                outcome: ArtifactOperationOutcome::Failed,
                new_state: ArtifactState::Unavailable,
                error: Some(missing_msg.clone()),
            })
            .collect();
        let result = ArtifactsApplyResult {
            protocol_version: ARTIFACTS_PROTOCOL_VERSION,
            status: ApplyOverallStatus::Failed,
            results,
            snapshot,
        };
        emit_apply_result(sys, &result, result_file, stdout)?;
        return Ok(ExitCode::GeneralError);
    };

    if !plan.operations.is_empty()
        && receipt.scope == InstallScope::PerMachine
        && !sys.is_elevated()
    {
        if !sys.supports_interactive_elevation() {
            let snapshot = registry.query(sys, &receipt)?;
            let err_msg = "administrator elevation is required for per-machine artifacts, but interactive elevation is not supported on this platform".to_owned();
            let results = build_failed_operation_results(&plan, &snapshot, &err_msg);
            let result = ArtifactsApplyResult {
                protocol_version: ARTIFACTS_PROTOCOL_VERSION,
                status: ApplyOverallStatus::Failed,
                results,
                snapshot,
            };
            emit_apply_result(sys, &result, result_file, stdout)?;
            return Ok(ExitCode::ElevationRequired);
        }

        return run_artifacts_apply_elevated(
            &registry,
            &install_dir,
            &receipt,
            &plan,
            plan_file,
            result_file,
            sys,
            stdout,
        );
    }

    let result = registry.apply(sys, &mut receipt, &plan)?;
    emit_apply_result(sys, &result, result_file, stdout)?;
    Ok(exit_code_for_apply_status(result.status))
}

/// 在支持交互式提权的平台（如 Windows）上自动拉起同步无窗提权子进程并回读结果。
#[expect(
    clippy::too_many_arguments,
    reason = "elevated maintenance bridge carries install directory, receipt, plan, and dual-channel paths"
)]
fn run_artifacts_apply_elevated(
    registry: &ArtifactRegistry,
    install_dir: &Path,
    receipt: &InstallReceipt,
    plan: &ArtifactsApplyPlan,
    plan_file: Option<&Path>,
    result_file: Option<&Path>,
    sys: &dyn SystemAdapter,
    stdout: &mut dyn Write,
) -> Result<ExitCode> {
    let temp_guard = if plan_file.is_none() || result_file.is_none() {
        let session_dir = create_artifacts_temp_session_dir(sys)?;
        Some(TempSessionDirGuard {
            sys,
            dir: session_dir,
        })
    } else {
        None
    };

    let effective_plan_path = if let Some(path) = plan_file {
        path.to_path_buf()
    } else {
        let session_dir = temp_guard
            .as_ref()
            .map(|g| g.dir.as_path())
            .unwrap_or_else(|| Path::new("."));
        let temp_plan = session_dir.join("plan.json");
        let plan_json = serde_json::to_vec_pretty(plan).map_err(|err| InstallerError::System {
            operation: "serialize_artifacts_plan".to_owned(),
            detail: err.to_string(),
        })?;
        ensure_not_symlink_or_reparse_point(sys, &temp_plan, "temporary plan file")?;
        sys.write_file(&temp_plan, &plan_json)?;
        temp_plan
    };

    let effective_result_path = if let Some(path) = result_file {
        path.to_path_buf()
    } else {
        let session_dir = temp_guard
            .as_ref()
            .map(|g| g.dir.as_path())
            .unwrap_or_else(|| Path::new("."));
        session_dir.join("result.json")
    };

    let elevated_args = vec![
        "artifacts".to_owned(),
        "apply".to_owned(),
        "--dir".to_owned(),
        install_dir.to_string_lossy().into_owned(),
        "--plan-file".to_owned(),
        effective_plan_path.to_string_lossy().into_owned(),
        "--result-file".to_owned(),
        effective_result_path.to_string_lossy().into_owned(),
    ];

    match sys.run_elevated_and_wait(&elevated_args) {
        Ok(child_exit_code) => {
            ensure_not_symlink_or_reparse_point(
                sys,
                &effective_result_path,
                "elevated result file",
            )?;
            if sys.path_exists(&effective_result_path) {
                let raw = sys.read_file(&effective_result_path)?;
                let parsed: ArtifactsApplyResult =
                    serde_json::from_slice(&raw).map_err(|err| InstallerError::System {
                        operation: "parse_elevated_artifacts_result".to_owned(),
                        detail: format!(
                            "failed to parse elevated result JSON at {}: {err}",
                            effective_result_path.display()
                        ),
                    })?;
                let json = serde_json::to_string_pretty(&parsed).map_err(|err| {
                    InstallerError::System {
                        operation: "serialize_artifacts_result".to_owned(),
                        detail: err.to_string(),
                    }
                })?;
                writeln!(stdout, "{json}")?;
                stdout.flush()?;

                let code = if child_exit_code == 0 {
                    exit_code_for_apply_status(parsed.status)
                } else if parsed.status == ApplyOverallStatus::ElevationCancelled {
                    ExitCode::Cancelled
                } else {
                    ExitCode::GeneralError
                };
                return Ok(code);
            }

            let latest_receipt = InstallReceipt::load_from_adapter(sys, install_dir)?
                .unwrap_or_else(|| receipt.clone());
            let snapshot = registry.query(sys, &latest_receipt)?;
            let err_msg = format!(
                "elevated maintenance process exited with code {child_exit_code} without producing a result file"
            );
            let results = build_failed_operation_results(plan, &snapshot, &err_msg);
            let failed = ArtifactsApplyResult {
                protocol_version: ARTIFACTS_PROTOCOL_VERSION,
                status: ApplyOverallStatus::Failed,
                results,
                snapshot,
            };
            emit_apply_result(sys, &failed, result_file, stdout)?;
            Ok(ExitCode::GeneralError)
        }
        Err(InstallerError::ElevationCancelled) => {
            let snapshot = registry.query(sys, receipt)?;
            let cancelled = ArtifactsApplyResult {
                protocol_version: ARTIFACTS_PROTOCOL_VERSION,
                status: ApplyOverallStatus::ElevationCancelled,
                results: Vec::new(),
                snapshot,
            };
            emit_apply_result(sys, &cancelled, result_file, stdout)?;
            Ok(ExitCode::Cancelled)
        }
        Err(err) => {
            let snapshot = registry.query(sys, receipt)?;
            let err_msg = err.to_string();
            let results = build_failed_operation_results(plan, &snapshot, &err_msg);
            let failed = ArtifactsApplyResult {
                protocol_version: ARTIFACTS_PROTOCOL_VERSION,
                status: ApplyOverallStatus::Failed,
                results,
                snapshot,
            };
            emit_apply_result(sys, &failed, result_file, stdout)?;
            Ok(ExitCode::GeneralError)
        }
    }
}

/// 为当前非提权维护调用创建独立临时会话子目录并校验其非符号链接/重解析点。
fn create_artifacts_temp_session_dir(sys: &dyn SystemAdapter) -> Result<PathBuf> {
    let base_temp = sys
        .env_var("TEMP")
        .or_else(|| sys.env_var("TMP"))
        .filter(|v| !v.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let seq = TEMP_ARTIFACT_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let session_dir = base_temp.join(format!(
        "unbound-artifacts-{}-{seq}-{nanos}",
        std::process::id()
    ));
    sys.create_dir_all(&session_dir)?;
    ensure_not_symlink_or_reparse_point(sys, &session_dir, "temporary artifacts directory")?;
    Ok(session_dir)
}

/// 按当前快照状态为计划中的每条操作构造统一的失败回执列表。
fn build_failed_operation_results(
    plan: &ArtifactsApplyPlan,
    snapshot: &ArtifactsQueryResponse,
    error_message: &str,
) -> Vec<ArtifactOperationResult> {
    plan.operations
        .iter()
        .map(|op| {
            let state = snapshot
                .artifacts
                .iter()
                .find(|desc| desc.id == op.id)
                .map_or(ArtifactState::Unavailable, |desc| desc.state);
            ArtifactOperationResult {
                id: op.id.clone(),
                outcome: ArtifactOperationOutcome::Failed,
                new_state: state,
                error: Some(error_message.to_owned()),
            }
        })
        .collect()
}

/// 将 `ArtifactsApplyResult` 序列化为 JSON，同步原子写入可选 `--result-file` 并输出至标准输出。
fn emit_apply_result(
    sys: &dyn SystemAdapter,
    result: &ArtifactsApplyResult,
    result_file: Option<&Path>,
    stdout: &mut dyn Write,
) -> Result<()> {
    let json = serde_json::to_string_pretty(result).map_err(|err| InstallerError::System {
        operation: "serialize_artifacts_result".to_owned(),
        detail: err.to_string(),
    })?;
    if let Some(path) = result_file {
        write_result_file_atomic(sys, path, json.as_bytes())?;
    }
    writeln!(stdout, "{json}")?;
    stdout.flush()?;
    Ok(())
}

/// 防重解析点校验后，以同目录临时文件 + 原子重命名方式安全写回 `--result-file`。
fn write_result_file_atomic(
    sys: &dyn SystemAdapter,
    result_path: &Path,
    payload: &[u8],
) -> Result<()> {
    ensure_not_symlink_or_reparse_point(sys, result_path, "--result-file")?;

    let parent = result_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let base_name = result_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("artifacts-result.json");
    let seq = TEMP_ARTIFACT_SEQ.fetch_add(1, Ordering::Relaxed);
    let temp_path = parent.join(format!(".{base_name}.tmp-{}-{seq}", std::process::id()));

    ensure_not_symlink_or_reparse_point(sys, &temp_path, "temporary result file")?;
    sys.write_file(&temp_path, payload)?;

    if sys.is_symlink_or_reparse_point(result_path)? {
        let _ = sys.remove_file(&temp_path);
        return Err(InstallerError::InvalidArguments(format!(
            "refusing to overwrite --result-file via symlink or reparse point: {}",
            result_path.display()
        )));
    }

    if let Err(err) = sys.rename_file(&temp_path, result_path) {
        let _ = sys.remove_file(&temp_path);
        return Err(err);
    }
    Ok(())
}

/// 校验目标路径及其所有已存在祖先目录（排除系统根与常见系统临时根目录）均非符号链接或 Windows 重解析点。
fn ensure_not_symlink_or_reparse_point(
    sys: &dyn SystemAdapter,
    path: &Path,
    label: &str,
) -> Result<()> {
    if sys.is_symlink_or_reparse_point(path)? {
        return Err(InstallerError::InvalidArguments(format!(
            "refusing to access {label} through symlink or reparse point: {}",
            path.display()
        )));
    }
    for ancestor in path.ancestors().skip(1) {
        if ancestor.as_os_str().is_empty() || !should_check_ancestor_reparse_point(ancestor) {
            continue;
        }
        if sys.is_symlink_or_reparse_point(ancestor)? {
            return Err(InstallerError::InvalidArguments(format!(
                "refusing to access {label} inside symlink or reparse point directory: {}",
                ancestor.display()
            )));
        }
    }
    Ok(())
}

/// 判断祖先目录是否需要纳入重解析点校验（跳过盘符根、`/` 及系统级 `/tmp`、`/var`）。
fn should_check_ancestor_reparse_point(ancestor: &Path) -> bool {
    if ancestor.parent().is_none() {
        return false;
    }
    let raw = ancestor.to_string_lossy();
    !matches!(
        raw.as_ref(),
        "/tmp" | "/var" | "/private/tmp" | "/private/var"
    )
}

/// 将 `ApplyOverallStatus` 映射为标准化进程退出码。
const fn exit_code_for_apply_status(status: ApplyOverallStatus) -> ExitCode {
    match status {
        ApplyOverallStatus::Ok => ExitCode::Success,
        ApplyOverallStatus::ElevationCancelled => ExitCode::Cancelled,
        ApplyOverallStatus::Partial | ApplyOverallStatus::Failed => ExitCode::GeneralError,
    }
}

/// 构造静默模式执行请求，并在 Upgrade/Repair/Modify 未显式传开关时复用核心不复活推导逻辑。
fn build_silent_install_request(
    args: &RuntimeCliArgs,
    sys: &dyn SystemAdapter,
    manifest: InstallerManifest,
    fallback_dir: Option<PathBuf>,
    uninstall_receipt_dir: Option<PathBuf>,
) -> Result<InstallRequest> {
    let action = args.action.unwrap_or_else(|| {
        if uninstall_receipt_dir.is_some() {
            InstallAction::Uninstall
        } else {
            InstallAction::Install
        }
    });
    let scope = args.scope.unwrap_or(manifest.install.default_scope);
    let dir_override = args.dir.clone().or(fallback_dir).or(uninstall_receipt_dir);

    let engine = InstallEngine::new(sys);
    let existing_state = if matches!(
        action,
        InstallAction::Upgrade | InstallAction::Repair | InstallAction::Modify
    ) {
        Some(engine.detect_existing_install(&manifest, scope, dir_override.as_deref())?)
    } else {
        None
    };
    let existing_receipt = existing_state
        .as_ref()
        .and_then(ExistingInstallState::receipt);
    let resolved_shortcuts = resolve_shortcut_defaults(
        &manifest,
        action,
        existing_receipt,
        sys,
        ShortcutResolveMode::Silent,
    );

    let resolved_install_dir = if let Some(dir) = dir_override {
        Some(dir)
    } else {
        existing_receipt
            .filter(|r| !r.install_dir.as_os_str().is_empty())
            .map(|r| r.install_dir.clone())
    };

    let mut request = InstallRequest::for_manifest(manifest, action);
    request.scope = scope;
    request.install_dir = resolved_install_dir;
    request.selected_components = args.components.clone().unwrap_or_default();
    let default_start_menu = if args.no_shortcuts {
        false
    } else {
        resolved_shortcuts.start_menu
    };
    let default_desktop = if args.no_shortcuts {
        false
    } else {
        resolved_shortcuts.desktop
    };
    request.create_start_menu_shortcuts = args.start_menu_shortcut.unwrap_or(default_start_menu);
    request.create_desktop_shortcuts = args.desktop_shortcut.unwrap_or(default_desktop);
    request.add_to_path = !args.no_path;
    request.dry_run = args.dry_run;
    request.force = args.force;
    request.close_running_processes = args.close_running;
    request.remove_cache = !args.keep_cache;
    request.remove_data = args.remove_data;
    request.remove_categories = args.remove_categories.clone();
    Ok(request)
}

/// 静默无头模式执行：构造请求、挂载日志进度接收器并驱动 `InstallEngine`。
fn run_silent(
    args: &RuntimeCliArgs,
    sys: &dyn SystemAdapter,
    manifest: InstallerManifest,
    payload: Option<&UpkgPayloadSource>,
    fallback_dir: Option<PathBuf>,
    uninstall_receipt_dir: Option<PathBuf>,
    custom_steps: &[Arc<dyn CustomStep>],
) -> Result<ExitCode> {
    let request =
        build_silent_install_request(args, sys, manifest, fallback_dir, uninstall_receipt_dir)?;

    let logger = LogSink::new(args.log.as_deref())?;
    let engine = InstallEngine::new(sys).with_custom_steps(custom_steps.to_vec());
    let payload_ref = payload.map(|src| src as &dyn PayloadSource);
    let cancel = CancellationToken::new();

    match engine.execute(request, payload_ref, &logger, &cancel) {
        Ok(outcome) => {
            for warning in &outcome.warnings {
                logger.write_line(&format!("Warning: {warning}"));
            }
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

/// 装配供 L3 自定义 GUI 运行器或内置向导共用的启动上下文（含 ARP 自定义路径自动定位与分类体积统计）。
fn build_launch_context(
    args: &RuntimeCliArgs,
    sys: Arc<dyn SystemAdapter>,
    manifest: InstallerManifest,
    payload: Option<Arc<UpkgPayloadSource>>,
    fallback_dir: Option<PathBuf>,
    uninstall_receipt_dir: Option<PathBuf>,
    custom_steps: Vec<Arc<dyn CustomStep>>,
) -> Result<RuntimeLaunchContext> {
    let engine = InstallEngine::new(sys.as_ref());
    let initial_scope = args.scope.unwrap_or(manifest.install.default_scope);
    let dir_override = args
        .dir
        .as_deref()
        .or(fallback_dir.as_deref())
        .or(uninstall_receipt_dir.as_deref());
    let existing_state = engine.detect_existing_install(&manifest, initial_scope, dir_override)?;
    let default_dir = if let Some(dir) = dir_override {
        dir.to_path_buf()
    } else if let Some(receipt) = existing_state.receipt()
        && !receipt.install_dir.as_os_str().is_empty()
    {
        receipt.install_dir.clone()
    } else {
        engine.resolve_install_dir(&manifest, initial_scope, None)
    };

    let initial_action =
        if uninstall_receipt_dir.is_some() || args.action == Some(InstallAction::Uninstall) {
            Some(InstallAction::Uninstall)
        } else {
            args.action
        };
    // 卸载确认页体积扫描改由 GUI 启动后在后台线程异步执行，避免大媒体库目录阻塞窗口首帧弹出。
    let uninstall_breakdown = None;

    Ok(RuntimeLaunchContext {
        args: args.clone(),
        sys,
        manifest,
        payload,
        existing_state,
        default_dir,
        initial_action,
        uninstall_breakdown,
        custom_steps,
    })
}

/// 装配图形向导启动配置（含既有安装探测、卸载直达判定与分类磁盘体积明细）。
#[cfg(feature = "gui")]
pub fn prepare_gui_launch_config(
    args: &RuntimeCliArgs,
    sys: Arc<dyn SystemAdapter>,
    manifest: InstallerManifest,
    payload: Option<Arc<UpkgPayloadSource>>,
    fallback_dir: Option<PathBuf>,
) -> Result<GuiLaunchConfig> {
    let uninstall_receipt_dir = detect_uninstall_launch(args, sys.as_ref());
    prepare_gui_launch_config_with_options(
        args,
        sys,
        manifest,
        payload,
        fallback_dir,
        uninstall_receipt_dir,
        Vec::new(),
        None,
        None,
    )
}

/// 带自定义事务步骤、向导扩展与启动画面参数的图形向导启动配置装配器。
#[cfg(feature = "gui")]
#[expect(
    clippy::too_many_arguments,
    reason = "internal GUI launch assembler bridges runtime options, payload, and extension hooks"
)]
fn prepare_gui_launch_config_with_options(
    args: &RuntimeCliArgs,
    sys: Arc<dyn SystemAdapter>,
    manifest: InstallerManifest,
    payload: Option<Arc<UpkgPayloadSource>>,
    fallback_dir: Option<PathBuf>,
    uninstall_receipt_dir: Option<PathBuf>,
    custom_steps: Vec<Arc<dyn CustomStep>>,
    extension: Option<Arc<dyn WizardExtension>>,
    splash: Option<SplashConfig>,
) -> Result<GuiLaunchConfig> {
    let ctx = build_launch_context(
        args,
        sys,
        manifest,
        payload,
        fallback_dir,
        uninstall_receipt_dir,
        custom_steps,
    )?;

    let log_path = ctx.args.log.clone();
    let sys_worker = Arc::clone(&ctx.sys);
    let payload_worker = ctx.payload.clone();
    let steps_worker = ctx.custom_steps.clone();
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

        let engine =
            InstallEngine::new(sys_worker.as_ref()).with_custom_steps(steps_worker.clone());
        let payload_ref = payload_worker
            .as_deref()
            .map(|src| src as &dyn PayloadSource);
        let completion = match engine.execute(request, payload_ref, &combined_sink, &cancel) {
            Ok(outcome) => {
                if let Some(logger) = &file_logger {
                    for warning in &outcome.warnings {
                        logger.write_line(&format!("Warning: {warning}"));
                    }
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
                let running_processes = match &err {
                    InstallerError::ProcessRunning(procs) => procs.clone(),
                    _ => Vec::new(),
                };
                WorkerCompletion::Failed {
                    rolled_back: saw_rollback.load(Ordering::SeqCst),
                    exit_code: err.exit_code(),
                    message: err.to_string(),
                    running_processes,
                }
            }
        };
        done(completion);
    });

    let sys_resolver = Arc::clone(&ctx.sys);
    let manifest_resolver = ctx.manifest.clone();
    let default_dir_resolver: DefaultDirResolverFn = Arc::new(move |scope| {
        let engine = InstallEngine::new(sys_resolver.as_ref());
        engine.resolve_install_dir(&manifest_resolver, scope, None)
    });

    let sys_launch = Arc::clone(&ctx.sys);
    let executable = ctx.manifest.app.executable.clone();
    let launch_log_path = ctx.args.log.clone();
    let on_launch_app: LaunchAppFn = Arc::new(move |outcome| {
        let exe_path = outcome.install_dir.join(&executable);
        if let Err(err) = sys_launch.launch_application(&exe_path, &outcome.install_dir) {
            let line = format!("Warning: failed to launch '{}': {err}", exe_path.display());
            eprintln!("{line}");
            if let Some(log_path) = &launch_log_path {
                let _ = append_log_line(log_path, &line);
            }
        }
    });

    let sys_scanner = Arc::clone(&ctx.sys);
    let uninstall_size_scanner: UninstallSizeScannerFn = Arc::new(move |install_dir| {
        let engine = InstallEngine::new(sys_scanner.as_ref());
        engine.calculate_uninstall_sizes(install_dir)
    });

    Ok(GuiLaunchConfig {
        manifest: ctx.manifest,
        existing_state: ctx.existing_state,
        default_dir: ctx.default_dir,
        worker,
        default_dir_resolver: Some(default_dir_resolver),
        on_launch_app: Some(on_launch_app),
        initial_action: ctx.initial_action,
        uninstall_breakdown: ctx.uninstall_breakdown,
        uninstall_size_scanner: Some(uninstall_size_scanner),
        extension,
        splash,
        system: Some(Arc::clone(&ctx.sys)),
    })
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

    #[cfg(feature = "gui")]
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
                version_probe_args: Vec::new(),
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
                parent: None,
            }],
            storage_paths: Vec::new(),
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
            shortcut_locations_offered: Vec::new(),
            path_entries: Vec::new(),
            file_associations: Vec::new(),
            registry_entries: Vec::new(),
            created_registry_keys: Vec::new(),
            arp_registered: true,
            uninstaller_path: Some(embedded_uninstaller.clone()),
            owns_install_dir: true,
            storage_paths: vec![
                unbound_installer_core::ResolvedStoragePath {
                    path: data_dir.clone(),
                    category: unbound_installer_core::StorageCategory::UserData,
                    cleanup_policy: unbound_installer_core::CleanupPolicy::KeepByDefault,
                    prune_empty_parent: false,
                    match_glob: None,
                },
                unbound_installer_core::ResolvedStoragePath {
                    path: cache_dir.clone(),
                    category: unbound_installer_core::StorageCategory::Cache,
                    cleanup_policy: unbound_installer_core::CleanupPolicy::RemoveByDefault,
                    prune_empty_parent: false,
                    match_glob: None,
                },
            ],
            storage_pointer_file: None,
            install_dir_cleanup_globs: Vec::new(),
            manifest_snapshot: None,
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
        assert!(
            gui_cfg.uninstall_breakdown.is_none(),
            "startup should not block main thread with synchronous uninstall size scan"
        );
        let scanner = gui_cfg
            .uninstall_size_scanner
            .expect("async uninstall size scanner wired");
        let breakdown = scanner(&gui_cfg.default_dir).expect("async scanner computes breakdown");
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
        assert!(fallback_cfg.uninstall_breakdown.is_none());
        let fallback_scanner = fallback_cfg
            .uninstall_size_scanner
            .expect("fallback uninstall size scanner wired");
        assert!(fallback_scanner(&fallback_cfg.default_dir).is_ok());
    }

    #[test]
    fn runtime_builder_invokes_custom_gui_runner_with_detected_arp_path() {
        use super::*;
        use unbound_installer_pack::UpkgPacker;

        let temp = tempfile::tempdir().expect("create tempdir");
        let payload_src = temp.path().join("payload");
        std::fs::create_dir_all(&payload_src).expect("create payload dir");
        std::fs::write(payload_src.join("demo.exe"), b"DEMO").expect("write demo.exe");

        let manifest = InstallerManifest {
            schema_version: CURRENT_SCHEMA_VERSION,
            app: AppMetadata {
                id: "dev.unbound.runtime.test".to_owned(),
                name: "Runtime Test App".to_owned(),
                version: "1.0.0".to_owned(),
                publisher: "Unbound Labs".to_owned(),
                description: None,
                homepage: None,
                support_url: None,
                license_file: None,
                license_text: None,
                executable: "demo.exe".to_owned(),
                icon: None,
                version_probe_args: Vec::new(),
            },
            install: InstallConfig::default(),
            components: vec![ComponentSpec {
                id: "core".to_owned(),
                name: "Core".to_owned(),
                description: None,
                required: true,
                default_selected: true,
                size_bytes: 4,
                depends_on: Vec::new(),
                payload_prefix: String::new(),
                parent: None,
            }],
            storage_paths: Vec::new(),
            shortcuts: Vec::new(),
            path_entries: Vec::new(),
            file_associations: Vec::new(),
            registry_entries: Vec::new(),
            hooks: Default::default(),
            theme: ThemeSpec::default(),
        };
        let pkg_path = temp.path().join("setup.upkg");
        UpkgPacker::new()
            .pack_with_stub_bytes(b"STUB", &manifest, &payload_src, &pkg_path)
            .expect("pack test installer");

        let custom_dir = temp.path().join("CustomInstallLocation");
        let mock = Arc::new(MockSystemAdapter::new());
        mock.seed_file(custom_dir.join("demo.exe"), vec![1u8; 64]);
        let receipt = InstallReceipt {
            schema_version: CURRENT_SCHEMA_VERSION,
            app_id: manifest.app.id.clone(),
            app_name: manifest.app.name.clone(),
            version: manifest.app.version.clone(),
            scope: InstallScope::PerUser,
            install_dir: custom_dir.clone(),
            installed_components: vec!["core".to_owned()],
            installed_files: vec![custom_dir.join("demo.exe")],
            shortcuts: Vec::new(),
            shortcut_locations_offered: Vec::new(),
            path_entries: Vec::new(),
            file_associations: Vec::new(),
            registry_entries: Vec::new(),
            created_registry_keys: Vec::new(),
            arp_registered: true,
            uninstaller_path: None,
            owns_install_dir: true,
            storage_paths: Vec::new(),
            storage_pointer_file: None,
            install_dir_cleanup_globs: Vec::new(),
            manifest_snapshot: None,
        };
        receipt
            .save_to_adapter(mock.as_ref())
            .expect("save existing receipt");
        mock.register_arp(&unbound_installer_core::ArpEntry {
            app_id: manifest.app.id.clone(),
            display_name: manifest.app.name.clone(),
            display_version: manifest.app.version.clone(),
            publisher: manifest.app.publisher.clone(),
            install_location: custom_dir.clone(),
            uninstall_string: String::new(),
            quiet_uninstall_string: None,
            display_icon: None,
            url_info_about: None,
            help_link: None,
            estimated_size_kb: 1,
            scope: InstallScope::PerUser,
        })
        .expect("register arp");

        let seen_dir = Arc::new(Mutex::new(None::<PathBuf>));
        let seen_dir_clone = Arc::clone(&seen_dir);
        let runtime = InstallerRuntime::builder()
            .with_gui_runner(Arc::new(move |ctx| {
                *seen_dir_clone
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(ctx.default_dir);
                Ok(ExitCode::Success)
            }))
            .build();

        let args = RuntimeCliArgs {
            package: Some(pkg_path),
            ..RuntimeCliArgs::default()
        };
        let code = runtime.run_with_adapter(&args, mock);
        assert_eq!(code, ExitCode::Success);
        assert_eq!(
            seen_dir
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_ref(),
            Some(&custom_dir)
        );
    }

    #[test]
    fn gui_uninstall_from_install_dir_spawns_temp_relay_and_exits() {
        use super::InstallerRuntime;
        use std::path::PathBuf;
        use std::sync::atomic::{AtomicBool, Ordering};
        use unbound_installer_core::{
            CURRENT_SCHEMA_VERSION, InstallReceipt, InstallScope, ReceiptManifestSnapshot,
            SystemAdapter,
        };

        let install_dir =
            PathBuf::from("C:/Users/TestUser/AppData/Local/Programs/com.unbound.relay");
        let uninstaller = install_dir.join("uninstall.exe");
        let mock = Arc::new(MockSystemAdapter::new());
        mock.set_current_executable(&uninstaller, b"PURE_STUB_BYTES".to_vec());
        mock.seed_file(install_dir.join("app-real.exe"), b"APP".to_vec());

        let receipt = InstallReceipt {
            schema_version: CURRENT_SCHEMA_VERSION,
            app_id: "com.unbound.relay".to_owned(),
            app_name: "Relay Demo".to_owned(),
            version: "1.0.0".to_owned(),
            scope: InstallScope::PerUser,
            install_dir: install_dir.clone(),
            installed_components: vec!["core".to_owned()],
            installed_files: vec![install_dir.join("app-real.exe")],
            shortcuts: Vec::new(),
            shortcut_locations_offered: Vec::new(),
            path_entries: Vec::new(),
            file_associations: Vec::new(),
            registry_entries: Vec::new(),
            created_registry_keys: Vec::new(),
            arp_registered: true,
            uninstaller_path: Some(uninstaller.clone()),
            owns_install_dir: true,
            storage_paths: Vec::new(),
            storage_pointer_file: None,
            install_dir_cleanup_globs: Vec::new(),
            manifest_snapshot: Some(ReceiptManifestSnapshot {
                publisher: "Unbound".to_owned(),
                executable: "app-real.exe".to_owned(),
                running_processes: vec!["worker.exe".to_owned()],
                ..ReceiptManifestSnapshot::default()
            }),
        };
        receipt
            .save_to_adapter(mock.as_ref())
            .expect("save receipt");

        let gui_called = Arc::new(AtomicBool::new(false));
        let gui_called_clone = Arc::clone(&gui_called);
        let runtime = InstallerRuntime::builder()
            .with_gui_runner(Arc::new(move |_ctx| {
                gui_called_clone.store(true, Ordering::SeqCst);
                Ok(ExitCode::Success)
            }))
            .build();

        // 非静默（GUI）双击 install_dir\uninstall.exe 时应派生 %TEMP% 中继副本并立即退出。
        let args = RuntimeCliArgs::default();
        let code = runtime.run_with_adapter(&args, mock.clone());
        assert_eq!(code, ExitCode::Success);
        assert!(
            !gui_called.load(Ordering::SeqCst),
            "original process inside install_dir should delegate GUI to temp relay"
        );

        let spawned = mock.spawned_detached();
        assert_eq!(spawned.len(), 1, "expected exactly one spawned relay");
        let relay_exe = PathBuf::from(&spawned[0].program);
        let relay_args = &spawned[0].args;
        assert!(
            !relay_exe.starts_with(&install_dir),
            "relay executable must be outside install_dir, got {}",
            relay_exe.display()
        );
        assert!(mock.path_exists(&relay_exe));
        assert!(relay_args.iter().any(|a| a == "--uninstall-relay"));
        assert!(relay_args.iter().any(|a| a == "--uninstall"));
    }

    #[test]
    fn uninstall_relay_waits_for_parent_and_cleans_self_on_exit() {
        use super::InstallerRuntime;
        use std::path::PathBuf;
        use std::sync::atomic::{AtomicBool, Ordering};
        use unbound_installer_core::{
            CURRENT_SCHEMA_VERSION, InstallReceipt, InstallScope, ReceiptManifestSnapshot,
        };

        let install_dir =
            PathBuf::from("C:/Users/TestUser/AppData/Local/Programs/com.unbound.relay2");
        let orig_exe = install_dir.join("uninstall.exe");
        let relay_exe =
            PathBuf::from("C:/Users/TestUser/AppData/Local/Temp/unbound-uninstall-relay.exe");

        let mock = Arc::new(MockSystemAdapter::new());
        mock.set_current_executable(&relay_exe, b"RELAY_STUB".to_vec());
        mock.seed_file(&orig_exe, b"ORIG_STUB".to_vec());

        let receipt = InstallReceipt {
            schema_version: CURRENT_SCHEMA_VERSION,
            app_id: "com.unbound.relay2".to_owned(),
            app_name: "Relay Demo 2".to_owned(),
            version: "1.0.0".to_owned(),
            scope: InstallScope::PerUser,
            install_dir: install_dir.clone(),
            installed_components: vec!["core".to_owned()],
            installed_files: vec![install_dir.join("bin/demo.exe")],
            shortcuts: Vec::new(),
            shortcut_locations_offered: Vec::new(),
            path_entries: Vec::new(),
            file_associations: Vec::new(),
            registry_entries: Vec::new(),
            created_registry_keys: Vec::new(),
            arp_registered: true,
            uninstaller_path: Some(orig_exe.clone()),
            owns_install_dir: true,
            storage_paths: Vec::new(),
            storage_pointer_file: None,
            install_dir_cleanup_globs: Vec::new(),
            manifest_snapshot: Some(ReceiptManifestSnapshot {
                publisher: "Unbound".to_owned(),
                executable: "bin/demo.exe".to_owned(),
                ..ReceiptManifestSnapshot::default()
            }),
        };
        receipt
            .save_to_adapter(mock.as_ref())
            .expect("save receipt");

        let gui_seen = Arc::new(AtomicBool::new(false));
        let gui_seen_clone = Arc::clone(&gui_seen);
        let runtime = InstallerRuntime::builder()
            .with_gui_runner(Arc::new(move |ctx| {
                gui_seen_clone.store(true, Ordering::SeqCst);
                assert_eq!(ctx.manifest.app.executable, "bin/demo.exe");
                Ok(ExitCode::Success)
            }))
            .build();

        let args = RuntimeCliArgs {
            action: Some(InstallAction::Uninstall),
            dir: Some(install_dir),
            uninstall_relay: Some((7777, orig_exe)),
            ..RuntimeCliArgs::default()
        };
        let code = runtime.run_with_adapter(&args, mock.clone());
        assert_eq!(code, ExitCode::Success);
        assert!(gui_seen.load(Ordering::SeqCst));
        assert!(mock.waited_pids().contains(&7777));
        assert!(mock.orphan_cleanup_calls().contains(&relay_exe));
    }

    #[test]
    fn cleanup_orphan_mode_waits_for_parent_removes_target_and_empty_dir() {
        use std::path::PathBuf;
        use unbound_installer_core::SystemAdapter;

        let target = PathBuf::from("C:/Users/TestUser/AppData/Local/Temp/orphan-uninstaller.exe");
        let empty_dir =
            PathBuf::from("C:/Users/TestUser/AppData/Local/Programs/com.unbound.orphan");
        let self_exe = PathBuf::from("C:/Users/TestUser/AppData/Local/Temp/cleanup-helper.exe");

        let mock = Arc::new(MockSystemAdapter::new());
        mock.set_current_executable(&self_exe, b"HELPER".to_vec());
        mock.seed_file(&target, b"ORPHAN".to_vec());
        mock.create_dir_all(&empty_dir).expect("create empty dir");

        let args = RuntimeCliArgs {
            cleanup_orphan: Some((8888, target.clone())),
            cleanup_dir: Some(empty_dir.clone()),
            ..RuntimeCliArgs::default()
        };
        let code = run_with_adapter(&args, mock.clone());
        assert_eq!(code, ExitCode::Success);
        assert!(mock.waited_pids().contains(&8888));
        assert!(!mock.path_exists(&target));
        assert!(!mock.path_exists(&empty_dir));
        assert!(mock.orphan_cleanup_calls().contains(&self_exe));
    }

    #[test]
    fn manifest_from_receipt_restores_snapshot_or_infers_executable() {
        use std::path::PathBuf;
        use unbound_installer_core::{
            ARTIFACTS_PROTOCOL_VERSION, CURRENT_SCHEMA_VERSION, FileAssociationSpec, HookCommand,
            HooksSpec, InstallReceipt, InstallScope, PathEntrySpec, ReceiptManifestSnapshot,
            ShortcutLocation, ShortcutSpec,
        };

        use super::manifest_from_receipt;

        let install_dir = PathBuf::from("C:/Apps/MyProduct");
        let with_snapshot = InstallReceipt {
            schema_version: CURRENT_SCHEMA_VERSION,
            app_id: "com.unbound.myproduct".to_owned(),
            app_name: "My Product".to_owned(),
            version: "2.1.0".to_owned(),
            scope: InstallScope::PerUser,
            install_dir: install_dir.clone(),
            installed_components: vec!["core".to_owned()],
            installed_files: vec![install_dir.join("bin/myproduct.exe")],
            shortcuts: Vec::new(),
            shortcut_locations_offered: Vec::new(),
            path_entries: Vec::new(),
            file_associations: Vec::new(),
            registry_entries: Vec::new(),
            created_registry_keys: Vec::new(),
            arp_registered: true,
            uninstaller_path: Some(install_dir.join("uninstall.exe")),
            owns_install_dir: true,
            storage_paths: Vec::new(),
            storage_pointer_file: None,
            install_dir_cleanup_globs: vec!["*.old".to_owned()],
            manifest_snapshot: Some(ReceiptManifestSnapshot {
                publisher: "Unbound Labs".to_owned(),
                executable: "bin/myproduct.exe".to_owned(),
                running_processes: vec!["helper.exe".to_owned()],
                hooks: HooksSpec {
                    pre_uninstall: vec![HookCommand {
                        program: "cmd.exe".to_owned(),
                        args: vec!["/C".to_owned(), "echo".to_owned()],
                        working_dir: None,
                        ignore_failure: true,
                    }],
                    ..HooksSpec::default()
                },
                storage_paths: Vec::new(),
                storage_pointer_file: None,
                install_dir_cleanup_globs: vec!["*.old".to_owned()],
                icon: Some("assets/app.ico".to_owned()),
                artifacts_protocol_version: Some(ARTIFACTS_PROTOCOL_VERSION),
                shortcuts: Some(vec![ShortcutSpec {
                    name: "My Product".to_owned(),
                    target: "bin/myproduct.exe".to_owned(),
                    arguments: None,
                    description: None,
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
                }]),
                path_entries: Some(vec![PathEntrySpec {
                    relative_dir: "bin".to_owned(),
                    component: None,
                }]),
                file_associations: Some(vec![FileAssociationSpec {
                    extension: ".myprod".to_owned(),
                    prog_id: "Unbound.MyProduct.v1".to_owned(),
                    description: Some("My Product Document".to_owned()),
                    command_args: Some(r#""%1""#.to_owned()),
                    icon: None,
                    component: None,
                }]),
            }),
        };

        let restored = manifest_from_receipt(&with_snapshot);
        assert_eq!(restored.app.publisher, "Unbound Labs");
        assert_eq!(restored.app.executable, "bin/myproduct.exe");
        assert_eq!(restored.install.running_processes, vec!["helper.exe"]);
        assert_eq!(restored.hooks.pre_uninstall.len(), 1);
        assert_eq!(restored.install.install_dir_cleanup_globs, vec!["*.old"]);
        assert_eq!(restored.app.icon.as_deref(), Some("assets/app.ico"));
        assert_eq!(restored.shortcuts.len(), 1);
        assert_eq!(restored.path_entries.len(), 1);
        assert_eq!(restored.file_associations.len(), 1);

        // 无快照（v1 历史收据）时从 installed_files 推断，不硬编码 app.exe。
        let mut legacy = with_snapshot;
        legacy.manifest_snapshot = None;
        let inferred = manifest_from_receipt(&legacy);
        assert_eq!(inferred.app.executable, "bin/myproduct.exe");
    }

    #[test]
    fn silent_upgrade_reuses_non_resurrection_and_respects_explicit_cli_override() {
        use super::build_silent_install_request;
        use std::path::PathBuf;
        use unbound_installer_core::{
            AppMetadata, CURRENT_SCHEMA_VERSION, ComponentSpec, InstallConfig, InstallReceipt,
            InstallScope, InstallerManifest, ShortcutLocation, ShortcutSpec, SystemAdapter,
            ThemeSpec,
        };

        let mock = MockSystemAdapter::new();
        let install_dir =
            PathBuf::from("C:/Users/TestUser/AppData/Local/Programs/com.example.silent");
        let desktop_lnk = PathBuf::from("C:/Users/TestUser/Desktop/SilentApp.lnk");
        let start_lnk = PathBuf::from(
            "C:/Users/TestUser/AppData/Roaming/Microsoft/Windows/Start Menu/Programs/SilentApp/SilentApp.lnk",
        );
        mock.seed_file(&desktop_lnk, b"lnk".to_vec());
        mock.seed_file(&start_lnk, b"lnk".to_vec());

        let manifest = InstallerManifest {
            schema_version: CURRENT_SCHEMA_VERSION,
            app: AppMetadata {
                id: "com.example.silent".to_owned(),
                name: "SilentApp".to_owned(),
                version: "2.0.0".to_owned(),
                publisher: "Example".to_owned(),
                description: None,
                homepage: None,
                support_url: None,
                license_file: None,
                license_text: None,
                executable: "silent.exe".to_owned(),
                icon: None,
                version_probe_args: Vec::new(),
            },
            install: InstallConfig::default(),
            components: vec![ComponentSpec {
                id: "core".to_owned(),
                name: "Core".to_owned(),
                description: None,
                required: true,
                default_selected: true,
                size_bytes: 1024,
                depends_on: Vec::new(),
                payload_prefix: String::new(),
                parent: None,
            }],
            storage_paths: Vec::new(),
            shortcuts: vec![
                ShortcutSpec {
                    name: "SilentApp".to_owned(),
                    target: "silent.exe".to_owned(),
                    arguments: None,
                    description: None,
                    icon: None,
                    icon_index: 0,
                    working_dir: None,
                    app_user_model_id: None,
                    categories: Vec::new(),
                    startup_wm_class: None,
                    terminal: false,
                    location: ShortcutLocation::StartMenuProgramFolder,
                    component: Some("core".to_owned()),
                    default_enabled: true,
                    optional: true,
                },
                ShortcutSpec {
                    name: "SilentApp".to_owned(),
                    target: "silent.exe".to_owned(),
                    arguments: None,
                    description: None,
                    icon: None,
                    icon_index: 0,
                    working_dir: None,
                    app_user_model_id: None,
                    categories: Vec::new(),
                    startup_wm_class: None,
                    terminal: false,
                    location: ShortcutLocation::Desktop,
                    component: Some("core".to_owned()),
                    default_enabled: true,
                    optional: true,
                },
            ],
            path_entries: Vec::new(),
            file_associations: Vec::new(),
            registry_entries: Vec::new(),
            hooks: Default::default(),
            theme: ThemeSpec::default(),
        };

        let mut receipt = InstallReceipt {
            schema_version: CURRENT_SCHEMA_VERSION,
            app_id: manifest.app.id.clone(),
            app_name: manifest.app.name.clone(),
            version: "1.0.0".to_owned(),
            scope: InstallScope::PerUser,
            install_dir: install_dir.clone(),
            installed_components: vec!["core".to_owned()],
            installed_files: vec![install_dir.join("silent.exe")],
            shortcuts: vec![desktop_lnk.clone(), start_lnk.clone()],
            shortcut_locations_offered: vec![
                ShortcutLocation::StartMenuProgramFolder,
                ShortcutLocation::Desktop,
            ],
            path_entries: Vec::new(),
            file_associations: Vec::new(),
            registry_entries: Vec::new(),
            created_registry_keys: Vec::new(),
            arp_registered: true,
            uninstaller_path: None,
            owns_install_dir: true,
            storage_paths: Vec::new(),
            storage_pointer_file: None,
            install_dir_cleanup_globs: Vec::new(),
            manifest_snapshot: None,
        };
        receipt.save_to_adapter(&mock).expect("save receipt");

        // 1. 磁盘仍有桌面快捷方式：静默升级未传开关应继承 true。
        let args = RuntimeCliArgs::parse_args(["--silent", "--upgrade"]).expect("parse");
        let req_present = build_silent_install_request(&args, &mock, manifest.clone(), None, None)
            .expect("build silent upgrade request");
        assert!(req_present.create_desktop_shortcuts);
        assert!(req_present.create_start_menu_shortcuts);

        // 2. 用户手动删除桌面快捷方式：静默升级未传开关应不复活（false）。
        mock.remove_file(&desktop_lnk)
            .expect("delete desktop shortcut");
        let req_deleted = build_silent_install_request(&args, &mock, manifest.clone(), None, None)
            .expect("build silent upgrade request after delete");
        assert!(!req_deleted.create_desktop_shortcuts);
        assert!(req_deleted.create_start_menu_shortcuts);

        // 3. 显式传入 --desktop-shortcut 覆盖不复活默认，强制重建桌面快捷方式。
        let override_args =
            RuntimeCliArgs::parse_args(["--silent", "--upgrade", "--desktop-shortcut"])
                .expect("parse");
        let req_override =
            build_silent_install_request(&override_args, &mock, manifest.clone(), None, None)
                .expect("build silent upgrade with explicit override");
        assert!(req_override.create_desktop_shortcuts);
        assert!(req_override.create_start_menu_shortcuts);

        // 4. 历史旧收据缺失 shortcut_locations_offered 且无桌面快捷方式：静默升级保守不突袭新增桌面图标。
        receipt.shortcuts = vec![start_lnk];
        receipt.shortcut_locations_offered.clear();
        receipt.save_to_adapter(&mock).expect("save legacy receipt");
        let req_legacy = build_silent_install_request(&args, &mock, manifest, None, None)
            .expect("build silent upgrade for legacy receipt");
        assert!(!req_legacy.create_desktop_shortcuts);
        assert!(req_legacy.create_start_menu_shortcuts);
    }

    #[cfg(feature = "gui")]
    #[test]
    fn gui_on_launch_app_delegates_to_system_adapter_and_logs_failures() {
        use std::path::PathBuf;

        use tempfile::TempDir;
        use unbound_installer_core::{
            AppMetadata, CURRENT_SCHEMA_VERSION, ComponentSpec, InstallConfig, InstallOutcome,
            InstallScope, InstallerManifest, SystemAdapter, ThemeSpec,
        };

        use super::prepare_gui_launch_config;

        let tmp = TempDir::new().expect("tempdir");
        let log_file = tmp.path().join("launch.log");
        let install_dir = PathBuf::from("C:/Users/TestUser/AppData/Local/Programs/LaunchDemo");

        let manifest = InstallerManifest {
            schema_version: CURRENT_SCHEMA_VERSION,
            app: AppMetadata {
                id: "com.unbound.launch-demo".to_owned(),
                name: "Launch Demo".to_owned(),
                version: "1.0.0".to_owned(),
                publisher: "Unbound".to_owned(),
                description: None,
                homepage: None,
                support_url: None,
                license_file: None,
                license_text: None,
                executable: "bin/demo.exe".to_owned(),
                icon: None,
                version_probe_args: Vec::new(),
            },
            install: InstallConfig::default(),
            components: vec![ComponentSpec {
                id: "core".to_owned(),
                name: "Core".to_owned(),
                description: None,
                required: true,
                default_selected: true,
                size_bytes: 1024,
                depends_on: Vec::new(),
                payload_prefix: String::new(),
                parent: None,
            }],
            storage_paths: Vec::new(),
            shortcuts: Vec::new(),
            path_entries: Vec::new(),
            file_associations: Vec::new(),
            registry_entries: Vec::new(),
            hooks: Default::default(),
            theme: ThemeSpec::default(),
        };

        let mock = Arc::new(MockSystemAdapter::new());
        let sys_dyn: Arc<dyn SystemAdapter> = mock.clone();
        let args = RuntimeCliArgs {
            log: Some(log_file.clone()),
            ..RuntimeCliArgs::default()
        };

        let cfg = prepare_gui_launch_config(&args, sys_dyn, manifest, None, None)
            .expect("prepare gui launch config");
        let on_launch = cfg.on_launch_app.expect("on_launch_app should be wired");

        let outcome = InstallOutcome {
            action: InstallAction::Install,
            install_dir: install_dir.clone(),
            scope: InstallScope::PerUser,
            dry_run: false,
            installed_components: vec!["core".to_owned()],
            installed_files: vec![install_dir.join("bin/demo.exe")],
            removed_files: Vec::new(),
            receipt: None,
            warnings: Vec::new(),
        };

        // 正常路径应经 SystemAdapter::launch_application 传入完整可执行路径与安装目录。
        on_launch(&outcome);
        assert_eq!(
            mock.launched_applications(),
            vec![(
                PathBuf::from("C:/Users/TestUser/AppData/Local/Programs/LaunchDemo/bin/demo.exe"),
                PathBuf::from("C:/Users/TestUser/AppData/Local/Programs/LaunchDemo"),
            )]
        );
        assert!(
            !log_file.exists(),
            "successful launch should not emit warning log"
        );

        // 失败路径不应静默吞错，应将告警写入指定日志文件。
        mock.inject_fail_on_launch_application();
        on_launch(&outcome);
        let logged = std::fs::read_to_string(&log_file).expect("failure should be logged");
        assert!(logged.contains("Warning: failed to launch"));
        assert!(logged.contains("demo.exe"));
        assert!(logged.contains("injected launch_application failure"));
    }

    fn seed_artifacts_install(
        mock: &MockSystemAdapter,
        install_dir: &std::path::Path,
        scope: unbound_installer_core::InstallScope,
        with_snapshot: bool,
    ) -> unbound_installer_core::InstallReceipt {
        use unbound_installer_core::{
            ARTIFACTS_PROTOCOL_VERSION, CURRENT_SCHEMA_VERSION, InstallReceipt,
            ReceiptManifestSnapshot, ShortcutLocation, ShortcutSpec,
        };

        let uninstaller = install_dir.join("uninstall.exe");
        mock.set_current_executable(&uninstaller, b"PURE_STUB_NO_PAYLOAD".to_vec());
        mock.seed_file(install_dir.join("demo.exe"), b"DEMO_APP".to_vec());

        let snapshot = with_snapshot.then(|| ReceiptManifestSnapshot {
            publisher: "Unbound Labs".to_owned(),
            executable: "demo.exe".to_owned(),
            artifacts_protocol_version: Some(ARTIFACTS_PROTOCOL_VERSION),
            shortcuts: Some(vec![ShortcutSpec {
                name: "Demo App".to_owned(),
                target: "demo.exe".to_owned(),
                arguments: None,
                description: Some("Launch Demo App".to_owned()),
                icon: None,
                icon_index: 0,
                working_dir: None,
                app_user_model_id: None,
                categories: Vec::new(),
                startup_wm_class: None,
                terminal: false,
                location: ShortcutLocation::Desktop,
                component: Some("core".to_owned()),
                default_enabled: true,
                optional: true,
            }]),
            ..ReceiptManifestSnapshot::default()
        });

        let receipt = InstallReceipt {
            schema_version: CURRENT_SCHEMA_VERSION,
            app_id: "com.unbound.stub-artifacts".to_owned(),
            app_name: "Demo App".to_owned(),
            version: "1.0.0".to_owned(),
            scope,
            install_dir: install_dir.to_path_buf(),
            installed_components: vec!["core".to_owned()],
            installed_files: vec![install_dir.join("demo.exe")],
            shortcuts: Vec::new(),
            shortcut_locations_offered: vec![ShortcutLocation::Desktop],
            path_entries: Vec::new(),
            file_associations: Vec::new(),
            registry_entries: Vec::new(),
            created_registry_keys: Vec::new(),
            arp_registered: true,
            uninstaller_path: Some(uninstaller),
            owns_install_dir: true,
            storage_paths: Vec::new(),
            storage_pointer_file: None,
            install_dir_cleanup_globs: Vec::new(),
            manifest_snapshot: snapshot,
        };
        receipt
            .save_to_adapter(mock)
            .expect("save seeded artifacts receipt");
        receipt
    }

    #[test]
    fn pure_stub_artifacts_dispatch_skips_payload_and_uninstall_launch() {
        use std::io::Cursor;
        use std::path::PathBuf;
        use unbound_installer_core::{
            ARTIFACT_ID_DESKTOP_SHORTCUT, ArtifactState, ArtifactsQueryResponse, InstallScope,
        };

        use super::{InstallerRuntime, detect_uninstall_launch};

        let install_dir = PathBuf::from("C:/Users/TestUser/AppData/Local/Programs/DemoStub");
        let mock = MockSystemAdapter::new();
        seed_artifacts_install(&mock, &install_dir, InstallScope::PerUser, true);

        let args = RuntimeCliArgs::parse_args(["artifacts", "query", "--json"])
            .expect("parse artifacts query");
        assert!(
            detect_uninstall_launch(&args, &mock).is_none(),
            "artifacts subcommand must never enter uninstall launch flow"
        );
        assert!(
            resolve_package_path(&args, &mock)
                .expect("artifacts does not require UPKG payload")
                .is_none()
        );

        let runtime = InstallerRuntime::default();
        let mut stdin = Cursor::new(Vec::<u8>::new());
        let mut stdout = Vec::<u8>::new();
        let code = runtime
            .run_artifacts_with_io(&args, &mock, &mut stdin, &mut stdout)
            .expect("run artifacts query");
        assert_eq!(code, ExitCode::Success);

        let resp: ArtifactsQueryResponse =
            serde_json::from_slice(&stdout).expect("parse query response JSON");
        assert_eq!(resp.app_id, "com.unbound.stub-artifacts");
        assert_eq!(resp.scope, InstallScope::PerUser);
        assert!(!resp.elevation_required);
        assert_eq!(resp.artifacts.len(), 1);
        assert_eq!(resp.artifacts[0].id, ARTIFACT_ID_DESKTOP_SHORTCUT);
        assert_eq!(resp.artifacts[0].state, ArtifactState::Missing);
    }

    #[test]
    fn artifacts_query_and_apply_gracefully_degrade_on_legacy_or_missing_receipt() {
        use std::io::Cursor;
        use std::path::PathBuf;
        use unbound_installer_core::{
            ARTIFACT_ID_DESKTOP_SHORTCUT, ARTIFACTS_PROTOCOL_VERSION, ApplyOverallStatus,
            ArtifactAction, ArtifactOperation, ArtifactsApplyPlan, ArtifactsApplyResult,
            ArtifactsQueryResponse, InstallScope,
        };

        use super::InstallerRuntime;

        let runtime = InstallerRuntime::default();

        // 1. 旧收据缺少 manifest_snapshot：query 平稳返回空列表，不崩溃。
        let legacy_dir = PathBuf::from("C:/Users/TestUser/AppData/Local/Programs/LegacyApp");
        let mock = MockSystemAdapter::new();
        seed_artifacts_install(&mock, &legacy_dir, InstallScope::PerUser, false);

        let query_args =
            RuntimeCliArgs::parse_args(["artifacts", "query", "--json"]).expect("parse query");
        let mut stdin = Cursor::new(Vec::<u8>::new());
        let mut stdout = Vec::<u8>::new();
        let code = runtime
            .run_artifacts_with_io(&query_args, &mock, &mut stdin, &mut stdout)
            .expect("legacy query should succeed");
        assert_eq!(code, ExitCode::Success);
        let legacy_resp: ArtifactsQueryResponse =
            serde_json::from_slice(&stdout).expect("parse legacy query JSON");
        assert_eq!(legacy_resp.app_id, "com.unbound.stub-artifacts");
        assert!(legacy_resp.artifacts.is_empty());

        // 2. 收据完全缺失：query 平稳返回空列表，apply 输出结构化 Failed JSON 并返回非零退出码。
        let missing_dir = PathBuf::from("C:/Users/TestUser/AppData/Local/Programs/MissingApp");
        let query_missing = RuntimeCliArgs::parse_args([
            "artifacts",
            "query",
            "--json",
            "--dir",
            "C:/Users/TestUser/AppData/Local/Programs/MissingApp",
        ])
        .expect("parse query missing");
        let mut stdout_missing = Vec::<u8>::new();
        let missing_code = runtime
            .run_artifacts_with_io(&query_missing, &mock, &mut stdin, &mut stdout_missing)
            .expect("missing receipt query should degrade cleanly");
        assert_eq!(missing_code, ExitCode::Success);
        let missing_resp: ArtifactsQueryResponse =
            serde_json::from_slice(&stdout_missing).expect("parse missing query JSON");
        assert!(missing_resp.artifacts.is_empty());

        let plan = ArtifactsApplyPlan {
            protocol_version: ARTIFACTS_PROTOCOL_VERSION,
            operations: vec![ArtifactOperation {
                id: ARTIFACT_ID_DESKTOP_SHORTCUT.to_owned(),
                action: ArtifactAction::Enable,
            }],
        };
        let plan_bytes = serde_json::to_vec(&plan).expect("serialize plan");
        let apply_missing = RuntimeCliArgs::parse_args([
            "artifacts",
            "apply",
            "--dir",
            &missing_dir.to_string_lossy(),
        ])
        .expect("parse apply missing");
        let mut plan_reader = Cursor::new(plan_bytes);
        let mut apply_out = Vec::<u8>::new();
        let apply_code = runtime
            .run_artifacts_with_io(&apply_missing, &mock, &mut plan_reader, &mut apply_out)
            .expect("missing receipt apply emits structured JSON");
        assert_eq!(apply_code, ExitCode::GeneralError);
        let apply_resp: ArtifactsApplyResult =
            serde_json::from_slice(&apply_out).expect("parse missing apply result JSON");
        assert_eq!(apply_resp.status, ApplyOverallStatus::Failed);
        assert_eq!(apply_resp.results.len(), 1);
        assert!(apply_resp.results[0].error.is_some());
    }

    #[test]
    fn artifacts_apply_supports_stdio_and_file_channels() {
        use std::io::Cursor;
        use std::path::PathBuf;
        use unbound_installer_core::{
            ARTIFACT_ID_DESKTOP_SHORTCUT, ARTIFACTS_PROTOCOL_VERSION, ApplyOverallStatus,
            ArtifactAction, ArtifactOperation, ArtifactOperationOutcome, ArtifactState,
            ArtifactsApplyPlan, ArtifactsApplyResult, InstallReceipt, InstallScope, SystemAdapter,
        };

        use super::InstallerRuntime;

        let install_dir = PathBuf::from("C:/Users/TestUser/AppData/Local/Programs/DualChannel");
        let mock = MockSystemAdapter::new();
        seed_artifacts_install(&mock, &install_dir, InstallScope::PerUser, true);
        let runtime = InstallerRuntime::default();

        // 1. stdin/stdout 通道启用桌面快捷方式。
        let enable_plan = ArtifactsApplyPlan {
            protocol_version: ARTIFACTS_PROTOCOL_VERSION,
            operations: vec![ArtifactOperation {
                id: ARTIFACT_ID_DESKTOP_SHORTCUT.to_owned(),
                action: ArtifactAction::Enable,
            }],
        };
        let mut stdin = Cursor::new(serde_json::to_vec(&enable_plan).expect("serialize enable"));
        let mut stdout = Vec::<u8>::new();
        let args_stdio = RuntimeCliArgs::parse_args(["artifacts", "apply", "--json"])
            .expect("parse stdio apply");
        let code = runtime
            .run_artifacts_with_io(&args_stdio, &mock, &mut stdin, &mut stdout)
            .expect("apply via stdio");
        assert_eq!(code, ExitCode::Success);
        let res_stdio: ArtifactsApplyResult =
            serde_json::from_slice(&stdout).expect("parse stdio result");
        assert_eq!(res_stdio.status, ApplyOverallStatus::Ok);
        assert_eq!(
            res_stdio.results[0].outcome,
            ArtifactOperationOutcome::Applied
        );
        assert_eq!(res_stdio.results[0].new_state, ArtifactState::Present);
        assert_eq!(mock.shortcuts().len(), 1);

        // 2. --plan-file / --result-file 通道禁用桌面快捷方式并核验收据同步与原子写回。
        let plan_path = PathBuf::from("C:/Temp/maintenance-channel/plan.json");
        let result_path = PathBuf::from("C:/Temp/maintenance-channel/result.json");
        let disable_plan = ArtifactsApplyPlan {
            protocol_version: ARTIFACTS_PROTOCOL_VERSION,
            operations: vec![ArtifactOperation {
                id: ARTIFACT_ID_DESKTOP_SHORTCUT.to_owned(),
                action: ArtifactAction::Disable,
            }],
        };
        mock.write_file(
            &plan_path,
            &serde_json::to_vec(&disable_plan).expect("serialize disable"),
        )
        .expect("write plan file");

        let args_file = RuntimeCliArgs::parse_args([
            "artifacts",
            "apply",
            "--plan-file",
            "C:/Temp/maintenance-channel/plan.json",
            "--result-file",
            "C:/Temp/maintenance-channel/result.json",
        ])
        .expect("parse file apply");
        let mut empty_stdin = Cursor::new(Vec::<u8>::new());
        let mut stdout_file = Vec::<u8>::new();
        let code_file = runtime
            .run_artifacts_with_io(&args_file, &mock, &mut empty_stdin, &mut stdout_file)
            .expect("apply via files");
        assert_eq!(code_file, ExitCode::Success);

        let file_bytes = mock.read_file(&result_path).expect("read result file");
        let res_file: ArtifactsApplyResult =
            serde_json::from_slice(&file_bytes).expect("parse result file JSON");
        assert_eq!(res_file.status, ApplyOverallStatus::Ok);
        assert_eq!(
            res_file.results[0].outcome,
            ArtifactOperationOutcome::Applied
        );
        assert_eq!(res_file.results[0].new_state, ArtifactState::Missing);
        assert!(mock.shortcuts().is_empty());

        let updated_receipt = InstallReceipt::load_from_adapter(&mock, &install_dir)
            .expect("load updated receipt")
            .expect("receipt exists");
        assert!(updated_receipt.shortcuts.is_empty());
    }

    #[test]
    fn artifacts_apply_per_machine_elevates_and_cleans_temp_session_or_handles_cancel() {
        use std::io::Cursor;
        use std::path::PathBuf;
        use std::sync::Mutex;
        use unbound_installer_core::{
            ARTIFACT_ID_DESKTOP_SHORTCUT, ARTIFACTS_PROTOCOL_VERSION, ApplyOverallStatus,
            ArtifactAction, ArtifactOperation, ArtifactState, ArtifactsApplyPlan,
            ArtifactsApplyResult, InstallScope, SystemAdapter,
        };

        use super::InstallerRuntime;

        let install_dir = PathBuf::from("C:/Program Files/ElevatedDemo");
        let mock = Arc::new(MockSystemAdapter::new());
        mock.set_elevated(false);
        mock.set_interactive_elevation_supported(true);
        seed_artifacts_install(&mock, &install_dir, InstallScope::PerMachine, true);

        let plan = ArtifactsApplyPlan {
            protocol_version: ARTIFACTS_PROTOCOL_VERSION,
            operations: vec![ArtifactOperation {
                id: ARTIFACT_ID_DESKTOP_SHORTCUT.to_owned(),
                action: ArtifactAction::Enable,
            }],
        };
        let plan_bytes = serde_json::to_vec(&plan).expect("serialize plan");

        // 1. Windows PerMachine 非提权 + stdin/stdout：自动落盘临时目录、提权透传、回读 stdout 并清理临时目录。
        let mock_child = Arc::clone(&mock);
        let seen_temp_plan = Arc::new(Mutex::new(None::<PathBuf>));
        let seen_temp_plan_clone = Arc::clone(&seen_temp_plan);
        mock.set_elevated_run_handler(Arc::new(move |child_argv| {
            let child_args = RuntimeCliArgs::parse_args(child_argv.iter().cloned())?;
            if let Some(unbound_installer_core::ArtifactsSubcommand::Apply {
                plan_file: Some(ref p),
                ..
            }) = child_args.artifacts
            {
                *seen_temp_plan_clone
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(p.clone());
            }
            mock_child.set_elevated(true);
            let mut empty_in = Cursor::new(Vec::<u8>::new());
            let mut child_out = Vec::<u8>::new();
            let code = InstallerRuntime::default().run_artifacts_with_io(
                &child_args,
                mock_child.as_ref(),
                &mut empty_in,
                &mut child_out,
            )?;
            mock_child.set_elevated(false);
            Ok(u32::try_from(code.code()).unwrap_or(1))
        }));

        let runtime = InstallerRuntime::default();
        let args = RuntimeCliArgs::parse_args(["artifacts", "apply", "--json"])
            .expect("parse elevated stdio apply");
        let mut stdin = Cursor::new(plan_bytes.clone());
        let mut stdout = Vec::<u8>::new();
        let code = runtime
            .run_artifacts_with_io(&args, mock.as_ref(), &mut stdin, &mut stdout)
            .expect("elevated apply should succeed");
        assert_eq!(code, ExitCode::Success);
        assert_eq!(mock.elevated_run_calls().len(), 1);
        assert_eq!(mock.shortcuts().len(), 1);

        let parsed: ArtifactsApplyResult =
            serde_json::from_slice(&stdout).expect("parse elevated stdout JSON");
        assert_eq!(parsed.status, ApplyOverallStatus::Ok);
        assert_eq!(parsed.results[0].new_state, ArtifactState::Present);

        // 临时会话目录应在退出前被清理。
        let recorded_temp_plan = seen_temp_plan
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .expect("elevated child should receive temp plan path");
        assert!(
            !mock.path_exists(&recorded_temp_plan),
            "temporary plan file must be cleaned up after elevated run"
        );
        if let Some(session_dir) = recorded_temp_plan.parent() {
            assert!(
                !mock.path_exists(session_dir),
                "temporary session directory must be cleaned up after elevated run"
            );
        }

        // 2. UAC 取消（ElevationCancelled）：返回 ExitCode::Cancelled 并同步写 --result-file 与 stdout。
        let cancel_result_path = PathBuf::from("C:/Temp/uac-cancel/result.json");
        mock.inject_elevation_cancelled();
        let cancel_args = RuntimeCliArgs::parse_args([
            "artifacts",
            "apply",
            "--result-file",
            "C:/Temp/uac-cancel/result.json",
        ])
        .expect("parse cancel args");
        let mut stdin_cancel = Cursor::new(plan_bytes.clone());
        let mut stdout_cancel = Vec::<u8>::new();
        let cancel_code = runtime
            .run_artifacts_with_io(
                &cancel_args,
                mock.as_ref(),
                &mut stdin_cancel,
                &mut stdout_cancel,
            )
            .expect("elevation cancelled emits valid JSON");
        assert_eq!(cancel_code, ExitCode::Cancelled);

        let cancel_stdout: ArtifactsApplyResult =
            serde_json::from_slice(&stdout_cancel).expect("parse cancel stdout JSON");
        assert_eq!(cancel_stdout.status, ApplyOverallStatus::ElevationCancelled);
        let cancel_file: ArtifactsApplyResult = serde_json::from_slice(
            &mock
                .read_file(&cancel_result_path)
                .expect("cancel result file written"),
        )
        .expect("parse cancel result file JSON");
        assert_eq!(cancel_file.status, ApplyOverallStatus::ElevationCancelled);

        // 3. Linux 非 root（不支持交互式提权）：直接输出 Failed JSON 并返回 ElevationRequired。
        mock.set_interactive_elevation_supported(false);
        let linux_result_path = PathBuf::from("C:/Temp/linux-denied/result.json");
        let linux_args = RuntimeCliArgs::parse_args([
            "artifacts",
            "apply",
            "--result-file",
            "C:/Temp/linux-denied/result.json",
        ])
        .expect("parse linux args");
        let mut stdin_linux = Cursor::new(plan_bytes);
        let mut stdout_linux = Vec::<u8>::new();
        let linux_code = runtime
            .run_artifacts_with_io(
                &linux_args,
                mock.as_ref(),
                &mut stdin_linux,
                &mut stdout_linux,
            )
            .expect("unsupported elevation emits Failed JSON");
        assert_eq!(linux_code, ExitCode::ElevationRequired);
        let linux_res: ArtifactsApplyResult =
            serde_json::from_slice(&stdout_linux).expect("parse linux failed JSON");
        assert_eq!(linux_res.status, ApplyOverallStatus::Failed);
        assert!(!linux_res.snapshot.elevation_supported);
        assert!(mock.path_exists(&linux_result_path));
    }

    #[test]
    fn artifacts_apply_rejects_symlink_or_reparse_point_plan_and_result_files() {
        use std::io::Cursor;
        use std::path::PathBuf;
        use unbound_installer_core::{
            ARTIFACT_ID_DESKTOP_SHORTCUT, ARTIFACTS_PROTOCOL_VERSION, ArtifactAction,
            ArtifactOperation, ArtifactsApplyPlan, InstallScope, SystemAdapter,
        };

        use super::InstallerRuntime;

        let install_dir = PathBuf::from("C:/Users/TestUser/AppData/Local/Programs/SafeCheck");
        let mock = MockSystemAdapter::new();
        seed_artifacts_install(&mock, &install_dir, InstallScope::PerUser, true);
        let runtime = InstallerRuntime::default();

        let plan = ArtifactsApplyPlan {
            protocol_version: ARTIFACTS_PROTOCOL_VERSION,
            operations: vec![ArtifactOperation {
                id: ARTIFACT_ID_DESKTOP_SHORTCUT.to_owned(),
                action: ArtifactAction::Enable,
            }],
        };
        let plan_bytes = serde_json::to_vec(&plan).expect("serialize plan");

        // 1. --plan-file 为符号链接/重解析点时必须拒绝。
        let evil_plan = PathBuf::from("C:/Temp/safe-check/plan-link.json");
        mock.write_file(&evil_plan, &plan_bytes)
            .expect("seed plan file");
        mock.add_symlink(&evil_plan);

        let args_bad_plan = RuntimeCliArgs::parse_args([
            "artifacts",
            "apply",
            "--plan-file",
            "C:/Temp/safe-check/plan-link.json",
        ])
        .expect("parse bad plan");
        let mut empty_in = Cursor::new(Vec::<u8>::new());
        let mut out = Vec::<u8>::new();
        let err_plan = runtime
            .run_artifacts_with_io(&args_bad_plan, &mock, &mut empty_in, &mut out)
            .expect_err("symlink plan file must be rejected");
        assert!(matches!(err_plan, InstallerError::InvalidArguments(_)));
        assert!(mock.shortcuts().is_empty());

        // 2. --result-file 为符号链接/重解析点时必须拒绝且不执行任何副作用。
        let evil_result = PathBuf::from("C:/Temp/safe-check/result-link.json");
        mock.add_symlink(&evil_result);
        let args_bad_result = RuntimeCliArgs::parse_args([
            "artifacts",
            "apply",
            "--result-file",
            "C:/Temp/safe-check/result-link.json",
        ])
        .expect("parse bad result");
        let mut stdin_plan = Cursor::new(plan_bytes.clone());
        let mut out2 = Vec::<u8>::new();
        let err_result = runtime
            .run_artifacts_with_io(&args_bad_result, &mock, &mut stdin_plan, &mut out2)
            .expect_err("symlink result file must be rejected");
        assert!(matches!(err_result, InstallerError::InvalidArguments(_)));
        assert!(mock.shortcuts().is_empty());

        // 3. 多层祖先目录存在符号链接/重解析点时同样必须拒绝（纵深防护）。
        let junction_ancestor = PathBuf::from("C:/Temp/junction-ancestor");
        mock.add_symlink(&junction_ancestor);
        let args_nested_result = RuntimeCliArgs::parse_args([
            "artifacts",
            "apply",
            "--result-file",
            "C:/Temp/junction-ancestor/nested/result.json",
        ])
        .expect("parse nested junction result");
        let mut stdin_plan3 = Cursor::new(plan_bytes);
        let mut out3 = Vec::<u8>::new();
        let err_nested = runtime
            .run_artifacts_with_io(&args_nested_result, &mock, &mut stdin_plan3, &mut out3)
            .expect_err("nested ancestor symlink must be rejected");
        assert!(matches!(err_nested, InstallerError::InvalidArguments(_)));
        assert!(mock.shortcuts().is_empty());
    }
}

#[cfg(all(test, feature = "gui"))]
mod crash_tests {
    use super::*;

    #[test]
    fn crash_preset_selection_matches_interactive_and_silent_modes() {
        let gui_args = RuntimeCliArgs::default();
        assert_eq!(
            select_installer_crash_preset(&gui_args),
            CrashPreset::DesktopApp
        );

        let silent_args = RuntimeCliArgs::parse_args(["--silent"]).expect("parse --silent");
        assert_eq!(
            select_installer_crash_preset(&silent_args),
            CrashPreset::SilentTool
        );

        let artifacts_args =
            RuntimeCliArgs::parse_args(["artifacts", "query"]).expect("parse artifacts query");
        assert_eq!(
            select_installer_crash_preset(&artifacts_args),
            CrashPreset::SilentTool
        );

        let help_args = RuntimeCliArgs::parse_args(["--help"]).expect("parse --help");
        assert_eq!(
            select_installer_crash_preset(&help_args),
            CrashPreset::SilentTool
        );
    }

    #[cfg(feature = "gui")]
    #[test]
    fn crash_dir_resolution_obeys_explicit_priority_order() {
        let temp = PathBuf::from("/tmp/fallback");

        // 1. --log 优先派生同级 crashes 子目录。
        let from_log = resolve_installer_crash_dir_from(
            Some(Path::new("/var/log/installer/run.log")),
            Some(Path::new("C:/Users/Alice/AppData/Local")),
            Some(Path::new("/home/alice/.state")),
            Some(Path::new("/home/alice")),
            &temp,
        );
        assert_eq!(from_log, PathBuf::from("/var/log/installer/crashes"));

        // 2. Windows LOCALAPPDATA 显式目录。
        let from_local_app_data = resolve_installer_crash_dir_from(
            None,
            Some(Path::new("C:/Users/Alice/AppData/Local")),
            None,
            None,
            &temp,
        );
        assert_eq!(
            from_local_app_data,
            PathBuf::from("C:/Users/Alice/AppData/Local/unbound-installer/crashes")
        );

        // 3. Unix XDG_STATE_HOME 显式目录。
        let from_xdg = resolve_installer_crash_dir_from(
            None,
            None,
            Some(Path::new("/home/alice/.custom-state")),
            Some(Path::new("/home/alice")),
            &temp,
        );
        assert_eq!(
            from_xdg,
            PathBuf::from("/home/alice/.custom-state/unbound-installer/crashes")
        );

        // 4. Unix HOME/.local/state 显式目录。
        let from_home = resolve_installer_crash_dir_from(
            None,
            None,
            None,
            Some(Path::new("/home/alice")),
            &temp,
        );
        assert_eq!(
            from_home,
            PathBuf::from("/home/alice/.local/state/unbound-installer/crashes")
        );

        // 5. 兜底回落至 temp_dir。
        let from_temp = resolve_installer_crash_dir_from(None, None, None, None, &temp);
        assert_eq!(
            from_temp,
            PathBuf::from("/tmp/fallback/unbound-installer/crashes")
        );
    }

    #[cfg(feature = "gui")]
    #[test]
    fn install_crash_runtime_respects_explicit_dir_and_memory_only_contract() {
        let dir = tempfile::tempdir().expect("create temp crash dir");
        let explicit_dir = dir.path().join("nested").join("crashes");

        // 静默模式安装：显式目录被创建，预设为 SilentTool，原生守卫激活，不 panic。
        let silent_args = RuntimeCliArgs::parse_args(["--silent"]).expect("parse --silent");
        let runtime = install_installer_crash_runtime(&silent_args, explicit_dir.clone());
        assert_eq!(runtime.preset(), CrashPreset::SilentTool);
        assert!(explicit_dir.is_dir());
        assert!(runtime.store().is_some());
        assert!(runtime.guard_status().is_active());
        drop(runtime);

        // --help 路径使用 memory_only，不触碰磁盘。
        let untouched_dir = dir.path().join("should-not-exist");
        let help_args = RuntimeCliArgs::parse_args(["--help"]).expect("parse --help");
        let mem_runtime = install_installer_crash_runtime(&help_args, untouched_dir.clone());
        assert!(mem_runtime.store().is_none());
        assert!(!untouched_dir.exists());
    }
}
