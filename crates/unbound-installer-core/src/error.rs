use std::path::PathBuf;

use thiserror::Error;

use crate::cli::ExitCode;

pub type Result<T> = std::result::Result<T, InstallerError>;

#[derive(Debug, Error)]
pub enum InstallerError {
    #[error("failed to parse or serialize manifest: {0}")]
    ManifestParse(String),

    #[error("manifest validation failed: {0}")]
    ManifestValidation(String),

    #[error("invalid arguments: {0}")]
    InvalidArguments(String),

    #[error("administrator elevation is required for per-machine operation")]
    ElevationRequired,

    #[error("elevation was cancelled by user")]
    ElevationCancelled,

    #[error("conflicting processes are currently running: {}", .0.join(", "))]
    ProcessRunning(Vec<String>),

    #[error("insufficient disk space: required {required} bytes, available {available} bytes")]
    InsufficientDiskSpace { required: u64, available: u64 },

    #[error("payload integrity check failed: {0}")]
    IntegrityError(String),

    #[error("installation was cancelled")]
    Cancelled,

    #[error("application version {current} is already installed (requested {requested})")]
    AlreadyInstalled { current: String, requested: String },

    #[error("downgrade from {current} to {requested} is blocked")]
    DowngradeBlocked { current: String, requested: String },

    #[error("no existing installation receipt found in {0}")]
    NotInstalled(PathBuf),

    #[error("payload source is required for this action")]
    MissingPayload,

    #[error("unknown component id: {0}")]
    ComponentNotFound(String),

    #[error("hook command '{program}' failed with exit code {exit_code:?}: {stderr}")]
    HookFailed {
        program: String,
        exit_code: Option<i32>,
        stderr: String,
    },

    #[error("payload error: {0}")]
    PayloadError(String),

    #[error("install receipt error: {0}")]
    ReceiptError(String),

    #[error("system operation '{operation}' failed: {detail}")]
    System { operation: String, detail: String },

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

impl InstallerError {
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
