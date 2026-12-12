//! 无头与静默运行时 CLI 参数解析器及标准化进程退出码定义。

use std::ffi::OsString;
use std::path::PathBuf;

use crate::engine::InstallAction;
use crate::error::{InstallerError, Result};
use crate::manifest::InstallScope;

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
    /// 禁止创建快捷方式。
    pub no_shortcuts: bool,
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
                other => {
                    if let Some(val) = other.strip_prefix("--dir=") {
                        if val.is_empty() {
                            return Err(InstallerError::InvalidArguments(
                                "--dir requires a non-empty path".to_owned(),
                            ));
                        }
                        parsed.dir = Some(PathBuf::from(val));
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
                   --no-shortcuts           Skip creating shortcuts\n\
                   --no-path                Skip modifying PATH\n\
                   --dry-run                Validate and simulate without modifying system\n\
                   --force                  Force operation even if warnings/conflicts exist\n\
                  --close-running          Automatically close running target processes\n\
                   --log <FILE>             Write execution log to file\n\
                   --package <FILE>         Use external UPKG package file\n\
               -h, --help                   Show this help message\n\
               -V, --version                Show version information\n"
        )
    }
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
