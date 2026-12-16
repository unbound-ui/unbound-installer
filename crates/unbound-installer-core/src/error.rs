//! 安装框架核心错误类型与结果别名定义。

use std::path::PathBuf;

use thiserror::Error;

use crate::cli::ExitCode;

/// 核心库统一结果类型别名。
pub type Result<T> = std::result::Result<T, InstallerError>;

/// 安装框架核心错误枚举，覆盖清单校验、前置检查、载荷校验与事务执行失败。
#[derive(Debug, Error)]
pub enum InstallerError {
    /// 清单 TOML 反序列化或序列化失败。
    #[error("failed to parse or serialize manifest: {0}")]
    ManifestParse(String),

    /// 清单语义校验失败。
    #[error("manifest validation failed: {0}")]
    ManifestValidation(String),

    /// 运行时命令行参数无效。
    #[error("invalid arguments: {0}")]
    InvalidArguments(String),

    /// 需要管理员权限执行机器级安装或卸载操作。
    #[error("administrator elevation is required for per-machine operation")]
    ElevationRequired,

    /// 用户取消了交互式提权（例如关闭或拒绝 Windows UAC 对话框）。
    #[error("elevation was cancelled by user")]
    ElevationCancelled,

    /// 目标应用相关进程正在运行，阻止安装或卸载。
    #[error("conflicting processes are currently running: {}", .0.join(", "))]
    ProcessRunning(Vec<String>),

    /// 目标卷可用磁盘空间不足。
    #[error("insufficient disk space: required {required} bytes, available {available} bytes")]
    InsufficientDiskSpace {
        /// 所需最小可用空间（字节）。
        required: u64,
        /// 当前检测到的可用空间（字节）。
        available: u64,
    },

    /// 载荷完整性校验失败（如 SHA-256 摘要不匹配）。
    #[error("payload integrity check failed: {0}")]
    IntegrityError(String),

    /// 操作被取消令牌中断。
    #[error("installation was cancelled")]
    Cancelled,

    /// 目标位置已安装相同版本且不允许覆盖。
    #[error("application version {current} is already installed (requested {requested})")]
    AlreadyInstalled {
        /// 已安装的版本号。
        current: String,
        /// 请求安装的版本号。
        requested: String,
    },

    /// 检测到降级且未显式允许降级。
    #[error("downgrade from {current} to {requested} is blocked")]
    DowngradeBlocked {
        /// 已安装的较新版本号。
        current: String,
        /// 请求安装的较旧版本号。
        requested: String,
    },

    /// 目标目录未找到已安装收据，无法执行卸载、修复或修改。
    #[error("no existing installation receipt found in {0}")]
    NotInstalled(PathBuf),

    /// 需要载荷源的操作未提供 PayloadSource。
    #[error("payload source is required for this action")]
    MissingPayload,

    /// 请求的组件 ID 在清单中不存在。
    #[error("unknown component id: {0}")]
    ComponentNotFound(String),

    /// 外部生命周期钩子命令执行失败。
    #[error("hook command '{program}' failed with exit code {exit_code:?}: {stderr}")]
    HookFailed {
        /// 失败的程序路径或名称。
        program: String,
        /// 子进程退出码。
        exit_code: Option<i32>,
        /// 标准错误输出摘要。
        stderr: String,
    },

    /// 载荷解包或读取过程中出现错误。
    #[error("payload error: {0}")]
    PayloadError(String),

    /// 收据读取、解析或写入失败。
    #[error("install receipt error: {0}")]
    ReceiptError(String),

    /// 操作系统适配器调用失败。
    #[error("system operation '{operation}' failed: {detail}")]
    System {
        /// 失败的操作名称。
        operation: String,
        /// 错误明细。
        detail: String,
    },

    /// 底层 I/O 错误。
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

impl InstallerError {
    /// 将核心错误映射为标准化的进程退出码。
    #[must_use]
    pub fn exit_code(&self) -> ExitCode {
        match self {
            Self::InvalidArguments(_) => ExitCode::InvalidArguments,
            Self::ElevationRequired => ExitCode::ElevationRequired,
            Self::ProcessRunning(_) => ExitCode::ProcessRunning,
            Self::InsufficientDiskSpace { .. } => ExitCode::InsufficientDiskSpace,
            Self::IntegrityError(_) => ExitCode::IntegrityError,
            Self::Cancelled | Self::ElevationCancelled => ExitCode::Cancelled,
            Self::AlreadyInstalled { .. } => ExitCode::AlreadyInstalled,
            Self::ManifestParse(_)
            | Self::ManifestValidation(_)
            | Self::DowngradeBlocked { .. }
            | Self::NotInstalled(_)
            | Self::MissingPayload
            | Self::ComponentNotFound(_)
            | Self::HookFailed { .. }
            | Self::PayloadError(_)
            | Self::ReceiptError(_)
            | Self::System { .. }
            | Self::Io(_) => ExitCode::GeneralError,
        }
    }
}
