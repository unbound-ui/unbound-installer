//! 无头与静默运行时 CLI 参数解析器及标准化进程退出码定义。

use std::ffi::OsString;
use std::path::PathBuf;

use std::str::FromStr;

use crate::engine::InstallAction;
use crate::error::{InstallerError, Result};
use crate::manifest::InstallScope;
use crate::storage::StorageCategory;

/// 标准化安装程序进程退出码。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ExitCode {
    /// 执行成功。
    Success = 0,
    /// 未分类通用错误。
    GeneralError = 1,
    /// 命令行参数无效。
    InvalidArguments = 2,
    /// 需要管理员权限提权。
    ElevationRequired = 3,
    /// 检测到冲突进程正在运行。
    ProcessRunning = 4,
    /// 目标磁盘空间不足。
    InsufficientDiskSpace = 5,
    /// 载荷完整性校验失败。
    IntegrityError = 6,
    /// 用户或外部信号取消操作。
    Cancelled = 7,
    /// 相同版本已安装。
    AlreadyInstalled = 8,
}

impl ExitCode {
    /// 返回对应的进程整数退出码。
    #[must_use]
    pub const fn code(self) -> i32 {
        self as i32
    }
}

impl From<ExitCode> for std::process::ExitCode {
    fn from(value: ExitCode) -> Self {
        Self::from(value as u8)
    }
}

/// 安装产物维护子命令枚举（供无载荷纯 Stub 执行 `artifacts query/apply`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArtifactsSubcommand {
    /// 查询当前安装目录已声明安装产物的实时状态（`artifacts query`）。
    Query {
        /// 是否显式指定 `--json` 输出标志。
        json: bool,
    },
    /// 按声明式变更计划批量应用产物维护操作（`artifacts apply`）。
    Apply {
        /// 是否显式指定 `--json` 输出标志。
        json: bool,
        /// 可选的输入计划 JSON 文件路径（缺省时从标准输入读取）。
        plan_file: Option<PathBuf>,
        /// 可选的输出结果 JSON 文件路径（缺省时仅输出至标准输出；指定时原子写回该文件并输出至标准输出）。
        result_file: Option<PathBuf>,
    },
}

/// 运行时安装包 CLI 参数结构体（支持静默安装、覆盖目录、作用域与动作选择）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RuntimeCliArgs {
    /// 是否以无头静默模式运行（不启动图形界面）。
    pub silent: bool,
    /// 覆盖目标安装目录。
    pub dir: Option<PathBuf>,
    /// 覆盖安装作用域（user 或 machine）。
    pub scope: Option<InstallScope>,
    /// 显式指定要安装的组件 ID 列表。
    pub components: Option<Vec<String>>,
    /// 显式指定的生命周期动作。
    pub action: Option<InstallAction>,
    /// 禁止创建所有快捷方式（总开关）。
    pub no_shortcuts: bool,
    /// 显式控制是否创建桌面快捷方式（`Some(true)` 启用、`Some(false)` 禁用、`None` 遵循清单默认值）。
    pub desktop_shortcut: Option<bool>,
    /// 显式控制是否创建开始菜单快捷方式（`Some(true)` 启用、`Some(false)` 禁用、`None` 遵循清单默认值）。
    pub start_menu_shortcut: Option<bool>,
    /// 卸载时一并清理用户数据与配置（对应 GUI 第二档，默认 `false`）。
    pub remove_data: bool,
    /// 卸载时保留可再生资产（缓存/日志/崩溃转储等，默认 `false` 即默认清理）。
    pub keep_cache: bool,
    /// 卸载时显式指定需要清理的存储分类列表（覆盖两档默认开关）。
    pub remove_categories: Option<Vec<StorageCategory>>,
    /// 禁止修改 PATH 环境变量。
    pub no_path: bool,
    /// 演练模式：仅执行前置校验与计划推演，不写入系统副作用。
    pub dry_run: bool,
    /// 强制执行（忽略进程冲突或同版本限制）。
    pub force: bool,
    /// 检测到目标应用正在运行时自动关闭相关进程后再继续。
    pub close_running: bool,
    /// 日志输出文件路径。
    pub log: Option<PathBuf>,
    /// 外部 UPKG 包路径（覆盖内嵌载荷）。
    pub package: Option<PathBuf>,
    /// 打印帮助信息并退出。
    pub help: bool,
    /// 打印版本信息并退出。
    pub version: bool,
    /// 内部卸载接力参数（原卸载进程 PID 与原卸载器路径）。
    pub uninstall_relay: Option<(u32, PathBuf)>,
    /// 内部孤儿清理参数（原卸载进程 PID 与待删除孤儿文件路径）。
    pub cleanup_orphan: Option<(u32, PathBuf)>,
    /// 内部孤儿清理附带尝试删除的空安装目录路径（用于跨卷回退场景）。
    pub cleanup_dir: Option<PathBuf>,
    /// 可选的安装产物维护子命令（`artifacts query` / `artifacts apply`）。
    pub artifacts: Option<ArtifactsSubcommand>,
    /// 内部视觉回归预览场景名（零副作用直接渲染指定向导页）。
    pub visual_scene: Option<String>,
    /// 内部视觉回归预览界面语言（如 `zh-cn` / `en`）。
    pub visual_lang: Option<String>,
    /// 内部视觉回归预览主题模式（`light` / `dark` / `system`）。
    pub visual_theme: Option<String>,
}

impl RuntimeCliArgs {
    /// 解析传入的命令行参数序列（不含 argv[0] 程序名）。
    pub fn parse_args<I, S>(args: I) -> Result<Self>
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        let mut parsed = Self::default();
        let mut iter = args.into_iter().map(Into::into);

        while let Some(raw_arg) = iter.next() {
            let arg = raw_arg.to_string_lossy();
            match arg.as_ref() {
                "--silent" | "-S" => parsed.silent = true,
                "--no-shortcuts" => parsed.no_shortcuts = true,
                "--desktop-shortcut" => set_shortcut_flag(
                    &mut parsed.desktop_shortcut,
                    true,
                    "--desktop-shortcut",
                    "--no-desktop-shortcut",
                )?,
                "--no-desktop-shortcut" => set_shortcut_flag(
                    &mut parsed.desktop_shortcut,
                    false,
                    "--desktop-shortcut",
                    "--no-desktop-shortcut",
                )?,
                "--start-menu-shortcut" => set_shortcut_flag(
                    &mut parsed.start_menu_shortcut,
                    true,
                    "--start-menu-shortcut",
                    "--no-start-menu-shortcut",
                )?,
                "--no-start-menu-shortcut" => set_shortcut_flag(
                    &mut parsed.start_menu_shortcut,
                    false,
                    "--start-menu-shortcut",
                    "--no-start-menu-shortcut",
                )?,
                "--remove-data" => parsed.remove_data = true,
                "--keep-cache" => parsed.keep_cache = true,
                "--remove-categories" => {
                    let val = next_value(&mut iter, "--remove-categories")?;
                    parsed.remove_categories =
                        Some(parse_storage_categories(&val.to_string_lossy())?);
                }
                "--no-path" => parsed.no_path = true,
                "--dry-run" => parsed.dry_run = true,
                "--force" => parsed.force = true,
                "--close-running" => parsed.close_running = true,
                "--help" | "-h" => parsed.help = true,
                "--version" | "-V" => parsed.version = true,
                "--uninstall" => set_action(&mut parsed.action, InstallAction::Uninstall)?,
                "--repair" => set_action(&mut parsed.action, InstallAction::Repair)?,
                "--upgrade" => set_action(&mut parsed.action, InstallAction::Upgrade)?,
                "--modify" => set_action(&mut parsed.action, InstallAction::Modify)?,
                "--dir" => {
                    let val = next_value(&mut iter, "--dir")?;
                    parsed.dir = Some(PathBuf::from(val));
                }
                "--scope" => {
                    let val = next_value(&mut iter, "--scope")?;
                    parsed.scope = Some(parse_scope(&val.to_string_lossy())?);
                }
                "--components" => {
                    let val = next_value(&mut iter, "--components")?;
                    parsed.components = Some(parse_components(&val.to_string_lossy())?);
                }
                "--log" => {
                    let val = next_value(&mut iter, "--log")?;
                    parsed.log = Some(PathBuf::from(val));
                }
                "--package" => {
                    let val = next_value(&mut iter, "--package")?;
                    parsed.package = Some(PathBuf::from(val));
                }
                "--uninstall-relay" => {
                    let pid_raw = next_value(&mut iter, "--uninstall-relay")?;
                    let pid = parse_pid(&pid_raw.to_string_lossy(), "--uninstall-relay")?;
                    let orig_exe = next_value(&mut iter, "--uninstall-relay")?;
                    parsed.uninstall_relay = Some((pid, PathBuf::from(orig_exe)));
                }
                "--cleanup-orphan" => {
                    let pid_raw = next_value(&mut iter, "--cleanup-orphan")?;
                    let pid = parse_pid(&pid_raw.to_string_lossy(), "--cleanup-orphan")?;
                    let target = next_value(&mut iter, "--cleanup-orphan")?;
                    parsed.cleanup_orphan = Some((pid, PathBuf::from(target)));
                }
                "--cleanup-dir" => {
                    let val = next_value(&mut iter, "--cleanup-dir")?;
                    parsed.cleanup_dir = Some(PathBuf::from(val));
                }
                "--visual-scene" => {
                    let val = next_value(&mut iter, "--visual-scene")?;
                    parsed.visual_scene = Some(val.to_string_lossy().into_owned());
                }
                "--visual-lang" => {
                    let val = next_value(&mut iter, "--visual-lang")?;
                    parsed.visual_lang = Some(val.to_string_lossy().into_owned());
                }
                "--visual-theme" => {
                    let val = next_value(&mut iter, "--visual-theme")?;
                    parsed.visual_theme = Some(val.to_string_lossy().into_owned());
                }
                "artifacts" => {
                    if parsed.artifacts.is_some() {
                        return Err(InstallerError::InvalidArguments(
                            "duplicate 'artifacts' subcommand".to_owned(),
                        ));
                    }
                    parse_artifacts_subcommand(&mut iter, &mut parsed)?;
                }
                other => {
                    if let Some(val) = other.strip_prefix("--dir=") {
                        if val.is_empty() {
                            return Err(InstallerError::InvalidArguments(
                                "--dir requires a non-empty path".to_owned(),
                            ));
                        }
                        parsed.dir = Some(PathBuf::from(val));
                    } else if let Some(val) = other.strip_prefix("--visual-scene=") {
                        if val.is_empty() {
                            return Err(InstallerError::InvalidArguments(
                                "--visual-scene requires a non-empty scene name".to_owned(),
                            ));
                        }
                        parsed.visual_scene = Some(val.to_owned());
                    } else if let Some(val) = other.strip_prefix("--visual-lang=") {
                        if val.is_empty() {
                            return Err(InstallerError::InvalidArguments(
                                "--visual-lang requires a non-empty language code".to_owned(),
                            ));
                        }
                        parsed.visual_lang = Some(val.to_owned());
                    } else if let Some(val) = other.strip_prefix("--visual-theme=") {
                        if val.is_empty() {
                            return Err(InstallerError::InvalidArguments(
                                "--visual-theme requires a non-empty theme mode".to_owned(),
                            ));
                        }
                        parsed.visual_theme = Some(val.to_owned());
                    } else if let Some(val) = other.strip_prefix("--scope=") {
                        parsed.scope = Some(parse_scope(val)?);
                    } else if let Some(val) = other.strip_prefix("--components=") {
                        parsed.components = Some(parse_components(val)?);
                    } else if let Some(val) = other.strip_prefix("--log=") {
                        if val.is_empty() {
                            return Err(InstallerError::InvalidArguments(
                                "--log requires a non-empty file path".to_owned(),
                            ));
                        }
                        parsed.log = Some(PathBuf::from(val));
                    } else if let Some(val) = other.strip_prefix("--package=") {
                        if val.is_empty() {
                            return Err(InstallerError::InvalidArguments(
                                "--package requires a non-empty file path".to_owned(),
                            ));
                        }
                        parsed.package = Some(PathBuf::from(val));
                    } else if let Some(val) = other.strip_prefix("--remove-categories=") {
                        parsed.remove_categories = Some(parse_storage_categories(val)?);
                    } else if let Some(val) = other.strip_prefix("--cleanup-dir=") {
                        if val.is_empty() {
                            return Err(InstallerError::InvalidArguments(
                                "--cleanup-dir requires a non-empty path".to_owned(),
                            ));
                        }
                        parsed.cleanup_dir = Some(PathBuf::from(val));
                    } else {
                        return Err(InstallerError::InvalidArguments(format!(
                            "unknown argument: {other}"
                        )));
                    }
                }
            }
        }

        if parsed.artifacts.is_some() && !parsed.help && has_conflicting_install_flags(&parsed) {
            return Err(InstallerError::InvalidArguments(
                "'artifacts' subcommand cannot be combined with install or uninstall flags"
                    .to_owned(),
            ));
        }

        Ok(parsed)
    }

    /// 生成标准英文 CLI 帮助说明文本。
    #[must_use]
    pub fn help_text(program_name: &str) -> String {
        format!(
            "Usage: {program_name} [OPTIONS]\n\n\
             Options:\n\
               -S, --silent                 Run in headless silent mode\n\
                   --dir <PATH>             Override target installation directory\n\
                   --scope <user|machine>   Set installation scope\n\
                   --components <A,B>       Comma-separated list of component IDs\n\
                   --uninstall              Uninstall existing installation\n\
                   --repair                 Repair existing installation\n\
                   --upgrade                Upgrade existing installation\n\
                   --modify                 Modify installed components\n\
                   --no-shortcuts           Skip creating all shortcuts\n\
                   --desktop-shortcut       Force creating desktop shortcuts\n\
                   --no-desktop-shortcut    Skip creating desktop shortcuts\n\
                   --start-menu-shortcut    Force creating start menu shortcuts\n\
                   --no-start-menu-shortcut Skip creating start menu shortcuts\n\
                   --remove-data            Also remove user data and config on uninstall\n\
                   --keep-cache             Keep regenerable cache/log directories on uninstall\n\
                   --remove-categories <L>  Comma-separated storage categories to remove on uninstall\n\
                   --no-path                Skip modifying PATH\n\
                   --dry-run                Validate and simulate without modifying system\n\
                   --force                  Force operation even if warnings/conflicts exist\n\
                  --close-running          Automatically close running target processes\n\
                   --log <FILE>             Write execution log to file\n\
                   --package <FILE>         Use external UPKG package file\n\
               -h, --help                   Show this help message\n\
               -V, --version                Show version information\n\n\
             Maintenance Subcommands:\n\
               artifacts query --json [--dir <PATH>]\n\
                                            Query declared installation artifacts as JSON\n\
               artifacts apply [--json] [--dir <PATH>] [--plan-file <FILE>] [--result-file <FILE>]\n\
                                            Apply an installation artifacts plan from file or stdin\n"
        )
    }
}

/// 解析 `artifacts` 维护子命令及其专用选项参数。
fn parse_artifacts_subcommand(
    iter: &mut impl Iterator<Item = OsString>,
    parsed: &mut RuntimeCliArgs,
) -> Result<()> {
    let Some(sub_raw) = iter.next() else {
        return Err(InstallerError::InvalidArguments(
            "subcommand 'artifacts' requires an action ('query' or 'apply')".to_owned(),
        ));
    };
    let sub = sub_raw.to_string_lossy();
    match sub.as_ref() {
        "--help" | "-h" => {
            parsed.help = true;
            Ok(())
        }
        "query" => {
            let mut json = false;
            while let Some(raw_arg) = iter.next() {
                let arg = raw_arg.to_string_lossy();
                match arg.as_ref() {
                    "--json" => json = true,
                    "--help" | "-h" => parsed.help = true,
                    "--dir" => {
                        let val = next_value(iter, "--dir")?;
                        parsed.dir = Some(PathBuf::from(val));
                    }
                    "--log" => {
                        let val = next_value(iter, "--log")?;
                        parsed.log = Some(PathBuf::from(val));
                    }
                    other => {
                        if let Some(val) = other.strip_prefix("--dir=") {
                            if val.is_empty() {
                                return Err(InstallerError::InvalidArguments(
                                    "--dir requires a non-empty path".to_owned(),
                                ));
                            }
                            parsed.dir = Some(PathBuf::from(val));
                        } else if let Some(val) = other.strip_prefix("--log=") {
                            if val.is_empty() {
                                return Err(InstallerError::InvalidArguments(
                                    "--log requires a non-empty file path".to_owned(),
                                ));
                            }
                            parsed.log = Some(PathBuf::from(val));
                        } else {
                            return Err(InstallerError::InvalidArguments(format!(
                                "unknown argument for 'artifacts query': {other}"
                            )));
                        }
                    }
                }
            }
            parsed.artifacts = Some(ArtifactsSubcommand::Query { json });
            Ok(())
        }
        "apply" => {
            let mut json = false;
            let mut plan_file: Option<PathBuf> = None;
            let mut result_file: Option<PathBuf> = None;
            while let Some(raw_arg) = iter.next() {
                let arg = raw_arg.to_string_lossy();
                match arg.as_ref() {
                    "--json" => json = true,
                    "--help" | "-h" => parsed.help = true,
                    "--dir" => {
                        let val = next_value(iter, "--dir")?;
                        parsed.dir = Some(PathBuf::from(val));
                    }
                    "--plan-file" => {
                        let val = next_value(iter, "--plan-file")?;
                        plan_file = Some(PathBuf::from(val));
                    }
                    "--result-file" => {
                        let val = next_value(iter, "--result-file")?;
                        result_file = Some(PathBuf::from(val));
                    }
                    "--log" => {
                        let val = next_value(iter, "--log")?;
                        parsed.log = Some(PathBuf::from(val));
                    }
                    other => {
                        if let Some(val) = other.strip_prefix("--dir=") {
                            if val.is_empty() {
                                return Err(InstallerError::InvalidArguments(
                                    "--dir requires a non-empty path".to_owned(),
                                ));
                            }
                            parsed.dir = Some(PathBuf::from(val));
                        } else if let Some(val) = other.strip_prefix("--plan-file=") {
                            if val.is_empty() {
                                return Err(InstallerError::InvalidArguments(
                                    "--plan-file requires a non-empty file path".to_owned(),
                                ));
                            }
                            plan_file = Some(PathBuf::from(val));
                        } else if let Some(val) = other.strip_prefix("--result-file=") {
                            if val.is_empty() {
                                return Err(InstallerError::InvalidArguments(
                                    "--result-file requires a non-empty file path".to_owned(),
                                ));
                            }
                            result_file = Some(PathBuf::from(val));
                        } else if let Some(val) = other.strip_prefix("--log=") {
                            if val.is_empty() {
                                return Err(InstallerError::InvalidArguments(
                                    "--log requires a non-empty file path".to_owned(),
                                ));
                            }
                            parsed.log = Some(PathBuf::from(val));
                        } else {
                            return Err(InstallerError::InvalidArguments(format!(
                                "unknown argument for 'artifacts apply': {other}"
                            )));
                        }
                    }
                }
            }
            parsed.artifacts = Some(ArtifactsSubcommand::Apply {
                json,
                plan_file,
                result_file,
            });
            Ok(())
        }
        other => Err(InstallerError::InvalidArguments(format!(
            "unknown 'artifacts' subcommand '{other}', expected 'query' or 'apply'"
        ))),
    }
}

/// 检查是否同时传入了与 `artifacts` 维护子命令互斥的安装或卸载扁平选项。
fn has_conflicting_install_flags(args: &RuntimeCliArgs) -> bool {
    args.silent
        || args.action.is_some()
        || args.scope.is_some()
        || args.components.is_some()
        || args.no_shortcuts
        || args.desktop_shortcut.is_some()
        || args.start_menu_shortcut.is_some()
        || args.remove_data
        || args.keep_cache
        || args.remove_categories.is_some()
        || args.no_path
        || args.dry_run
        || args.force
        || args.close_running
        || args.package.is_some()
        || args.uninstall_relay.is_some()
        || args.cleanup_orphan.is_some()
        || args.cleanup_dir.is_some()
}

/// 读取需要跟随值的选项参数。
fn next_value(iter: &mut impl Iterator<Item = OsString>, flag: &str) -> Result<OsString> {
    match iter.next() {
        Some(val) if !val.is_empty() => Ok(val),
        _ => Err(InstallerError::InvalidArguments(format!(
            "option {flag} requires a value"
        ))),
    }
}

/// 设置互斥的快捷方式布尔开关，同时传入正反两项时返回明确参数错误。
fn set_shortcut_flag(
    slot: &mut Option<bool>,
    value: bool,
    enable_flag: &str,
    disable_flag: &str,
) -> Result<()> {
    if let Some(existing) = *slot
        && existing != value
    {
        return Err(InstallerError::InvalidArguments(format!(
            "conflicting shortcut flags: {enable_flag} and {disable_flag}"
        )));
    }
    *slot = Some(value);
    Ok(())
}

/// 设置互斥的生命周期动作选项。
fn set_action(slot: &mut Option<InstallAction>, action: InstallAction) -> Result<()> {
    if let Some(existing) = *slot
        && existing != action
    {
        return Err(InstallerError::InvalidArguments(format!(
            "conflicting action flags: {existing:?} and {action:?}"
        )));
    }
    *slot = Some(action);
    Ok(())
}

/// 解析作用域字符串（支持 user/per_user 与 machine/per_machine）。
fn parse_scope(value: &str) -> Result<InstallScope> {
    match value.to_ascii_lowercase().as_str() {
        "user" | "per_user" | "per-user" => Ok(InstallScope::PerUser),
        "machine" | "per_machine" | "per-machine" => Ok(InstallScope::PerMachine),
        _ => Err(InstallerError::InvalidArguments(format!(
            "invalid scope '{value}', expected 'user' or 'machine'"
        ))),
    }
}

/// 解析逗号分隔的组件 ID 列表。
fn parse_components(value: &str) -> Result<Vec<String>> {
    let items: Vec<String> = value
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    if items.is_empty() {
        return Err(InstallerError::InvalidArguments(
            "--components requires at least one component id".to_owned(),
        ));
    }
    Ok(items)
}

/// 解析无符号进程 ID 参数。
fn parse_pid(value: &str, flag: &str) -> Result<u32> {
    value.trim().parse::<u32>().map_err(|_| {
        InstallerError::InvalidArguments(format!(
            "option {flag} requires a valid numeric process id, got '{value}'"
        ))
    })
}

/// 解析逗号分隔的存储分类列表（如 `cache,logs,temp`）。
fn parse_storage_categories(value: &str) -> Result<Vec<StorageCategory>> {
    let mut categories = Vec::new();
    for raw in value
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
    {
        let cat = StorageCategory::from_str(raw)?;
        if !categories.contains(&cat) {
            categories.push(cat);
        }
    }
    if categories.is_empty() {
        return Err(InstallerError::InvalidArguments(
            "--remove-categories requires at least one storage category".to_owned(),
        ));
    }
    Ok(categories)
}
