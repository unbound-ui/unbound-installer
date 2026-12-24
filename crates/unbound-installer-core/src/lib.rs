//! `unbound-installer-core`：跨平台声明式事务安装核心库。
//!
//! 本 crate 零操作系统 API 依赖，提供声明式清单（`InstallerManifest`）、模板变量展开、
//! 强类型存储路径分类与运行期指针发现、单一最长前缀去重体积引擎（`PathOwnershipBudget`）、
//! 四大核心抽象接缝（`SystemAdapter`、`PayloadSource`、`ProgressSink`、`CancellationToken`）、
//! 事务日志与 LIFO 回滚（`TransactionJournal`）、安装收据（`InstallReceipt`）、
//! 核心安装引擎（`InstallEngine`）以及标准化无头静默运行时 CLI 解析。

pub mod artifacts;
pub mod budget;
pub mod cli;
pub mod engine;
pub mod error;
pub mod journal;
pub mod manifest;
pub mod receipt;
pub mod step;
pub mod storage;
pub mod traits;
pub mod vars;

#[cfg(test)]
mod tests;

pub use crate::artifacts::{
    ARTIFACT_ID_DESKTOP_SHORTCUT, ARTIFACT_ID_FILE_ASSOCIATIONS, ARTIFACT_ID_PATH_ENTRY,
    ARTIFACT_ID_START_MENU_SHORTCUT, ApplyOverallStatus, ArtifactAction, ArtifactApplyContext,
    ArtifactCategory, ArtifactDescriptor, ArtifactKind, ArtifactOperation,
    ArtifactOperationOutcome, ArtifactOperationResult, ArtifactProvider, ArtifactQueryContext,
    ArtifactRegistry, ArtifactState, ArtifactsApplyPlan, ArtifactsApplyResult,
    ArtifactsQueryResponse, DesktopShortcutProvider, FileAssociationProvider, PathEntryProvider,
    StartMenuShortcutProvider,
};
pub use crate::budget::{
    BudgetRule, BudgetSummary, OwnershipBucket, PathOwnershipBudget, SizeScanReport,
};
pub use crate::cli::{ArtifactsSubcommand, ExitCode, RuntimeCliArgs};
pub use crate::engine::{
    ExistingInstallState, InstallAction, InstallEngine, InstallOutcome, InstallRequest,
    PathValidationCode, PathValidationIssue, PathValidationOptions, PathValidationReport,
    PathValidationSeverity, ResolvedShortcutDefaults, ShortcutResolveMode, UninstallSizeBreakdown,
    is_protected_system_path, parse_loose_semver, resolve_shortcut_defaults,
};
pub use crate::error::{InstallerError, Result};
pub use crate::journal::{JournalEntry, TransactionJournal};
pub use crate::manifest::{
    AppMetadata, CURRENT_SCHEMA_VERSION, ComponentSpec, FileAssociationSpec, HookCommand,
    HooksSpec, InstallConfig, InstallScope, InstallerManifest, PathEntrySpec, RegistryEntrySpec,
    RegistryHive, RegistryValue, ScopePolicy, ShortcutLocation, ShortcutRequirement, ShortcutSpec,
    ThemePreference, ThemeSpec, derive_default_aumid, validate_aumid, validate_shortcut_name,
};
pub use crate::receipt::{
    ARTIFACTS_PROTOCOL_VERSION, InstallReceipt, RECEIPT_FILENAME, ReceiptCreatedRegistryKey,
    ReceiptFileAssociation, ReceiptManifestSnapshot, ReceiptRegistryEntry,
};
pub use crate::step::{CustomStep, CustomStepPhase, StepContext};
pub use crate::storage::{
    CleanupPolicy, LoadedStoragePointers, ResolvedStoragePath, STORAGE_POINTER_SCHEMA_VERSION,
    StorageCategory, StoragePathSpec, StoragePointerFile, glob_matches, is_protected_registry_key,
    is_safe_cleanup_path, is_scoped_match_glob, is_shared_namespace_path,
    load_storage_pointer_file, merge_storage_paths, resolve_storage_paths, validate_match_glob,
    validate_storage_path_spec,
};
pub use crate::traits::{
    ArpEntry, CancellationToken, CommandOutput, FileAssociationRequest, FileExtractCallback,
    FnProgressSink, InstallProgress, InstallStage, NoopProgressSink, PayloadSource, ProbeStatus,
    ProgressSink, ProgressTelemetry, ShortcutRequest, SystemAdapter,
};
pub use crate::vars::{
    ResolvedDefaultDirs, TemplateScope, VarContext, expand_path, expand_path_checked,
    expand_template, find_all_unexpanded_placeholders, find_unexpanded_brace_vars,
    find_unexpanded_env_vars, find_unexpanded_unix_env_vars, preview_default_dirs,
    validate_template, validate_template_env_vars,
};
