//! `unbound-installer-core`：跨平台声明式事务安装核心库。
//!
//! 本 crate 零操作系统 API 依赖，提供声明式清单（`InstallerManifest`）、模板变量展开、
//! 四大核心抽象接缝（`SystemAdapter`、`PayloadSource`、`ProgressSink`、`CancellationToken`）、
//! 事务日志与 LIFO 回滚（`TransactionJournal`）、安装收据（`InstallReceipt`）、
//! 核心安装引擎（`InstallEngine`）以及标准化无头静默运行时 CLI 解析。

pub mod cli;
pub mod engine;
pub mod error;
pub mod journal;
pub mod manifest;
pub mod receipt;
pub mod step;
pub mod traits;
pub mod vars;

#[cfg(test)]
mod tests;

pub use crate::cli::{ExitCode, RuntimeCliArgs};
pub use crate::engine::{
    ExistingInstallState, InstallAction, InstallEngine, InstallOutcome, InstallRequest,
    UninstallSizeBreakdown,
};
pub use crate::error::{InstallerError, Result};
pub use crate::journal::{JournalEntry, TransactionJournal};
pub use crate::manifest::{
    AppMetadata, CURRENT_SCHEMA_VERSION, ComponentSpec, FileAssociationSpec, HookCommand,
    HooksSpec, InstallConfig, InstallScope, InstallerManifest, PathEntrySpec, RegistryEntrySpec,
    RegistryHive, RegistryValue, ScopePolicy, ShortcutLocation, ShortcutSpec, ThemePreference,
    ThemeSpec,
};
pub use crate::receipt::{
    InstallReceipt, RECEIPT_FILENAME, ReceiptFileAssociation, ReceiptRegistryEntry,
};
pub use crate::step::{CustomStep, CustomStepPhase, StepContext};
pub use crate::traits::{
    ArpEntry, CancellationToken, CommandOutput, FileAssociationRequest, FileExtractCallback,
    FnProgressSink, InstallProgress, InstallStage, NoopProgressSink, PayloadSource, ProgressSink,
    ShortcutRequest, SystemAdapter,
};
pub use crate::vars::{VarContext, expand_path, expand_template};
