use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::engine::{
    classify_receipt_shortcut_is_desktop, is_cross_platform_absolute, is_start_menu_app_subfolder,
    paths_equivalent_case_insensitive,
};
use crate::error::{InstallerError, Result};
use crate::journal::{JournalEntry, TransactionJournal};
use crate::manifest::{
    FileAssociationSpec, InstallScope, PathEntrySpec, ShortcutSpec, derive_default_aumid,
};
use crate::receipt::{
    ARTIFACTS_PROTOCOL_VERSION, InstallReceipt, ReceiptFileAssociation, ReceiptManifestSnapshot,
};
use crate::storage::{is_safe_cleanup_path, is_shared_namespace_path};
use crate::traits::{FileAssociationRequest, ProbeStatus, ShortcutRequest, SystemAdapter};
use crate::vars::{VarContext, expand_path, expand_template};

pub const ARTIFACT_ID_DESKTOP_SHORTCUT: &str = "shortcut.desktop";

pub const ARTIFACT_ID_START_MENU_SHORTCUT: &str = "shortcut.start_menu";

pub const ARTIFACT_ID_PATH_ENTRY: &str = "integration.path";

pub const ARTIFACT_ID_FILE_ASSOCIATIONS: &str = "integration.file_associations";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactCategory {
    Shortcuts,
    SystemIntegration,
    Maintenance,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactKind {
    Toggle,
    Action,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactState {
    Present,
    Missing,
    Drifted,
    Unavailable,
}

impl From<ProbeStatus> for ArtifactState {
    fn from(status: ProbeStatus) -> Self {
        match status {
            ProbeStatus::Present => Self::Present,
            ProbeStatus::Missing => Self::Missing,
            ProbeStatus::Drifted => Self::Drifted,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactDescriptor {
    pub id: String,
    pub category: ArtifactCategory,
    pub kind: ArtifactKind,
    pub state: ArtifactState,
    pub mandatory: bool,
    pub requires_elevation: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub builtin_i18n_key: Option<String>,
    #[serde(default)]
    pub label: BTreeMap<String, String>,
    #[serde(default)]
    pub description: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactsQueryResponse {
    pub protocol_version: u32,
    pub app_id: String,
    pub scope: InstallScope,
    pub elevation_required: bool,
    pub elevation_supported: bool,
    pub artifacts: Vec<ArtifactDescriptor>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactAction {
    Enable,
    Disable,
    Repair,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactOperation {
    pub id: String,
    pub action: ArtifactAction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactsApplyPlan {
    pub protocol_version: u32,
    #[serde(default)]
    pub operations: Vec<ArtifactOperation>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactOperationOutcome {
    Applied,
    Unchanged,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactOperationResult {
    pub id: String,
    pub outcome: ArtifactOperationOutcome,
    pub new_state: ArtifactState,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApplyOverallStatus {
    Ok,
    Partial,
    ElevationCancelled,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactsApplyResult {
    pub protocol_version: u32,
    pub status: ApplyOverallStatus,
    pub results: Vec<ArtifactOperationResult>,
    pub snapshot: ArtifactsQueryResponse,
}

pub struct ArtifactQueryContext<'a> {
    pub sys: &'a dyn SystemAdapter,
    pub receipt: &'a InstallReceipt,
    pub var_ctx: VarContext,
}

pub struct ArtifactApplyContext<'a> {
    pub sys: &'a dyn SystemAdapter,
    pub receipt: &'a mut InstallReceipt,
    pub var_ctx: VarContext,
    pub journal: &'a TransactionJournal,
    pub env_changed: bool,
    pub shortcuts_changed: bool,
}

pub trait ArtifactProvider: Send + Sync {
    fn id(&self) -> &str;

    fn query(&self, ctx: &ArtifactQueryContext<'_>) -> Result<Option<ArtifactDescriptor>>;

    fn apply(
        &self,
        action: ArtifactAction,
        ctx: &mut ArtifactApplyContext<'_>,
    ) -> Result<ArtifactOperationOutcome>;
}

pub struct ArtifactRegistry {
    providers: Vec<Box<dyn ArtifactProvider>>,
}

impl Default for ArtifactRegistry {
    fn default() -> Self {
        Self::with_builtins()
    }
}

impl fmt::Debug for ArtifactRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ArtifactRegistry")
            .field("providers", &self.provider_ids())
            .finish()
    }
}

impl ArtifactRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self {
            providers: Vec::new(),
        }
    }

    #[must_use]
    pub fn with_builtins() -> Self {
        let mut registry = Self::new();
        registry
            .register(DesktopShortcutProvider)
            .register(StartMenuShortcutProvider)
            .register(PathEntryProvider)
            .register(FileAssociationProvider);
        registry
    }

    pub fn register(&mut self, provider: impl ArtifactProvider + 'static) -> &mut Self {
        if let Some(slot) = self
            .providers
            .iter_mut()
            .find(|existing| existing.id() == provider.id())
        {
            *slot = Box::new(provider);
        } else {
            self.providers.push(Box::new(provider));
        }
        self
    }

    #[must_use]
    pub fn provider_ids(&self) -> Vec<&str> {
        self.providers.iter().map(|p| p.id()).collect()
    }

    pub fn query_install_dir(
        &self,
        sys: &dyn SystemAdapter,
        install_dir: &Path,
    ) -> Result<ArtifactsQueryResponse> {
        let receipt = InstallReceipt::load_from_adapter(sys, install_dir)?
            .ok_or_else(|| InstallerError::NotInstalled(install_dir.to_path_buf()))?;
        self.query(sys, &receipt)
    }

    pub fn apply_install_dir(
        &self,
        sys: &dyn SystemAdapter,
        install_dir: &Path,
        plan: &ArtifactsApplyPlan,
    ) -> Result<ArtifactsApplyResult> {
        let mut receipt = InstallReceipt::load_from_adapter(sys, install_dir)?
            .ok_or_else(|| InstallerError::NotInstalled(install_dir.to_path_buf()))?;
        self.apply(sys, &mut receipt, plan)
    }

    pub fn query(
        &self,
        sys: &dyn SystemAdapter,
        receipt: &InstallReceipt,
    ) -> Result<ArtifactsQueryResponse> {
        let ctx = ArtifactQueryContext {
            sys,
            receipt,
            var_ctx: build_var_context(receipt),
        };
        let mut artifacts = Vec::new();
        for provider in &self.providers {
            if let Some(descriptor) = provider.query(&ctx)? {
                artifacts.push(descriptor);
            }
        }
        Ok(ArtifactsQueryResponse {
            protocol_version: ARTIFACTS_PROTOCOL_VERSION,
            app_id: receipt.app_id.clone(),
            scope: receipt.scope,
            elevation_required: receipt.scope == InstallScope::PerMachine && !sys.is_elevated(),
            elevation_supported: sys.supports_interactive_elevation(),
            artifacts,
        })
    }

    pub fn apply(
        &self,
        sys: &dyn SystemAdapter,
        receipt: &mut InstallReceipt,
        plan: &ArtifactsApplyPlan,
    ) -> Result<ArtifactsApplyResult> {
        if plan.protocol_version != ARTIFACTS_PROTOCOL_VERSION {
            return Err(InstallerError::InvalidArguments(format!(
                "unsupported artifacts protocol version {}; expected {}",
                plan.protocol_version, ARTIFACTS_PROTOCOL_VERSION
            )));
        }

        if !plan.operations.is_empty()
            && receipt.scope == InstallScope::PerMachine
            && !sys.is_elevated()
        {
            return Err(InstallerError::ElevationRequired);
        }

        let original_receipt = receipt.clone();
        let mut committed_journals: Vec<TransactionJournal> = Vec::new();
        let mut results: Vec<ArtifactOperationResult> = Vec::with_capacity(plan.operations.len());
        let mut any_env_changed = false;
        let mut any_shortcuts_changed = false;

        for op in &plan.operations {
            let Some(provider) = self.providers.iter().find(|p| p.id() == op.id) else {
                results.push(ArtifactOperationResult {
                    id: op.id.clone(),
                    outcome: ArtifactOperationOutcome::Failed,
                    new_state: ArtifactState::Unavailable,
                    error: Some(format!("unknown artifact id '{}'", op.id)),
                });
                continue;
            };

            let query_ctx = ArtifactQueryContext {
                sys,
                receipt,
                var_ctx: build_var_context(receipt),
            };
            let current_descriptor = match provider.query(&query_ctx) {
                Ok(Some(desc)) => desc,
                Ok(None) => {
                    results.push(ArtifactOperationResult {
                        id: op.id.clone(),
                        outcome: ArtifactOperationOutcome::Failed,
                        new_state: ArtifactState::Unavailable,
                        error: Some(format!(
                            "artifact '{}' is not declared or available in this installation",
                            op.id
                        )),
                    });
                    continue;
                }
                Err(err) => {
                    results.push(ArtifactOperationResult {
                        id: op.id.clone(),
                        outcome: ArtifactOperationOutcome::Failed,
                        new_state: ArtifactState::Unavailable,
                        error: Some(err.to_string()),
                    });
                    continue;
                }
            };

            if current_descriptor.mandatory {
                if op.action == ArtifactAction::Disable {
                    results.push(ArtifactOperationResult {
                        id: op.id.clone(),
                        outcome: ArtifactOperationOutcome::Failed,
                        new_state: current_descriptor.state,
                        error: Some(format!(
                            "mandatory artifact '{}' cannot be disabled; only repair is allowed when missing or drifted",
                            op.id
                        )),
                    });
                    continue;
                }
                if current_descriptor.state == ArtifactState::Unavailable {
                    results.push(ArtifactOperationResult {
                        id: op.id.clone(),
                        outcome: ArtifactOperationOutcome::Failed,
                        new_state: ArtifactState::Unavailable,
                        error: Some(format!(
                            "mandatory artifact '{}' is unavailable and cannot be repaired",
                            op.id
                        )),
                    });
                    continue;
                }
                if current_descriptor.state == ArtifactState::Present {
                    results.push(ArtifactOperationResult {
                        id: op.id.clone(),
                        outcome: ArtifactOperationOutcome::Unchanged,
                        new_state: ArtifactState::Present,
                        error: None,
                    });
                    continue;
                }
            }

            let op_journal = TransactionJournal::new();
            let mut candidate_receipt = receipt.clone();
            let mut apply_ctx = ArtifactApplyContext {
                sys,
                receipt: &mut candidate_receipt,
                var_ctx: build_var_context(receipt),
                journal: &op_journal,
                env_changed: false,
                shortcuts_changed: false,
            };

            match provider.apply(op.action, &mut apply_ctx) {
                Ok(outcome) => {
                    let op_env_changed = apply_ctx.env_changed;
                    let op_shortcuts_changed = apply_ctx.shortcuts_changed;
                    *receipt = candidate_receipt;
                    if outcome == ArtifactOperationOutcome::Applied {
                        committed_journals.push(op_journal);
                        any_env_changed |= op_env_changed;
                        any_shortcuts_changed |= op_shortcuts_changed;
                    }
                    let new_state = probe_provider_state(provider.as_ref(), sys, receipt);
                    results.push(ArtifactOperationResult {
                        id: op.id.clone(),
                        outcome,
                        new_state,
                        error: None,
                    });
                }
                Err(err) => {
                    let _ = op_journal.rollback(sys);
                    let new_state = probe_provider_state(provider.as_ref(), sys, receipt);
                    results.push(ArtifactOperationResult {
                        id: op.id.clone(),
                        outcome: ArtifactOperationOutcome::Failed,
                        new_state,
                        error: Some(err.to_string()),
                    });
                }
            }
        }

        if !committed_journals.is_empty() || *receipt != original_receipt {
            if let Err(save_err) = receipt.save_to_adapter(sys) {
                for journal in committed_journals.into_iter().rev() {
                    let _ = journal.rollback(sys);
                }
                *receipt = original_receipt;
                return Err(save_err);
            }
            if any_env_changed {
                let _ = sys.broadcast_environment_change();
            }
            if any_shortcuts_changed {
                let _ = sys.refresh_shortcut_cache(receipt.scope);
            }
        }

        let status = aggregate_overall_status(&results);
        let snapshot = self.query(sys, receipt)?;
        Ok(ArtifactsApplyResult {
            protocol_version: ARTIFACTS_PROTOCOL_VERSION,
            status,
            results,
            snapshot,
        })
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct DesktopShortcutProvider;

impl ArtifactProvider for DesktopShortcutProvider {
    fn id(&self) -> &str {
        ARTIFACT_ID_DESKTOP_SHORTCUT
    }

    fn query(&self, ctx: &ArtifactQueryContext<'_>) -> Result<Option<ArtifactDescriptor>> {
        query_shortcut_group(true, ctx)
    }

    fn apply(
        &self,
        action: ArtifactAction,
        ctx: &mut ArtifactApplyContext<'_>,
    ) -> Result<ArtifactOperationOutcome> {
        apply_shortcut_group(true, action, ctx)
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct StartMenuShortcutProvider;

impl ArtifactProvider for StartMenuShortcutProvider {
    fn id(&self) -> &str {
        ARTIFACT_ID_START_MENU_SHORTCUT
    }

    fn query(&self, ctx: &ArtifactQueryContext<'_>) -> Result<Option<ArtifactDescriptor>> {
        query_shortcut_group(false, ctx)
    }

    fn apply(
        &self,
        action: ArtifactAction,
        ctx: &mut ArtifactApplyContext<'_>,
    ) -> Result<ArtifactOperationOutcome> {
        apply_shortcut_group(false, action, ctx)
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct PathEntryProvider;

impl ArtifactProvider for PathEntryProvider {
    fn id(&self) -> &str {
        ARTIFACT_ID_PATH_ENTRY
    }

    fn query(&self, ctx: &ArtifactQueryContext<'_>) -> Result<Option<ArtifactDescriptor>> {
        let active_dirs = resolve_active_path_dirs(ctx.receipt);
        if active_dirs.is_empty() {
            return Ok(None);
        }

        let mut statuses = Vec::with_capacity(active_dirs.len());
        for dir in &active_dirs {
            let present = ctx.sys.is_in_path(dir, ctx.receipt.scope)?;
            statuses.push(if present {
                ProbeStatus::Present
            } else {
                ProbeStatus::Missing
            });
        }

        Ok(Some(ArtifactDescriptor {
            id: ARTIFACT_ID_PATH_ENTRY.to_owned(),
            category: ArtifactCategory::SystemIntegration,
            kind: ArtifactKind::Toggle,
            state: aggregate_probe_statuses(&statuses),
            mandatory: false,
            requires_elevation: ctx.receipt.scope == InstallScope::PerMachine,
            builtin_i18n_key: Some("artifact.integration.path".to_owned()),
            label: localized_pair(
                "Add to PATH",
                "添加到 PATH 环境变量", // lang-ok: localized Chinese fallback label for artifacts protocol
            ),
            description: localized_pair(
                "Add the application command-line directory to PATH",
                "将应用命令行目录添加到 PATH 环境变量", // lang-ok: localized Chinese fallback description for artifacts protocol
            ),
        }))
    }

    fn apply(
        &self,
        action: ArtifactAction,
        ctx: &mut ArtifactApplyContext<'_>,
    ) -> Result<ArtifactOperationOutcome> {
        let active_dirs = resolve_active_path_dirs(ctx.receipt);
        if active_dirs.is_empty() {
            return Err(InstallerError::InvalidArguments(format!(
                "artifact '{ARTIFACT_ID_PATH_ENTRY}' is not declared in receipt snapshot"
            )));
        }
        let scope = ctx.receipt.scope;

        match action {
            ArtifactAction::Enable | ArtifactAction::Repair => {
                let mut all_present = true;
                for dir in &active_dirs {
                    if !ctx.sys.is_in_path(dir, scope)? {
                        all_present = false;
                        break;
                    }
                }
                let all_in_receipt = active_dirs.iter().all(|dir| {
                    ctx.receipt
                        .path_entries
                        .iter()
                        .any(|recorded| paths_equivalent_case_insensitive(recorded, dir))
                });
                if all_present && all_in_receipt {
                    return Ok(ArtifactOperationOutcome::Unchanged);
                }

                for dir in &active_dirs {
                    if !ctx.sys.is_in_path(dir, scope)? {
                        let added = ctx.sys.add_to_path(dir, scope)?;
                        if added {
                            ctx.journal.record(JournalEntry::AddedToPath {
                                dir: dir.clone(),
                                scope,
                            });
                            ctx.env_changed = true;
                        }
                    }
                    if !ctx
                        .receipt
                        .path_entries
                        .iter()
                        .any(|recorded| paths_equivalent_case_insensitive(recorded, dir))
                    {
                        ctx.receipt.path_entries.push(dir.clone());
                    }
                }
                Ok(ArtifactOperationOutcome::Applied)
            }
            ArtifactAction::Disable => {
                let mut any_present = false;
                for dir in &active_dirs {
                    if ctx.sys.is_in_path(dir, scope)? {
                        any_present = true;
                        break;
                    }
                }
                let any_in_receipt = active_dirs.iter().any(|dir| {
                    ctx.receipt
                        .path_entries
                        .iter()
                        .any(|recorded| paths_equivalent_case_insensitive(recorded, dir))
                });
                if !any_present && !any_in_receipt {
                    return Ok(ArtifactOperationOutcome::Unchanged);
                }

                for dir in &active_dirs {
                    let removed = ctx.sys.remove_from_path(dir, scope)?;
                    if removed {
                        ctx.journal.record(JournalEntry::RemovedFromPath {
                            dir: dir.clone(),
                            scope,
                        });
                        ctx.env_changed = true;
                    }
                }
                ctx.receipt.path_entries.retain(|recorded| {
                    !active_dirs
                        .iter()
                        .any(|dir| paths_equivalent_case_insensitive(recorded, dir))
                });
                Ok(ArtifactOperationOutcome::Applied)
            }
        }
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct FileAssociationProvider;

impl ArtifactProvider for FileAssociationProvider {
    fn id(&self) -> &str {
        ARTIFACT_ID_FILE_ASSOCIATIONS
    }

    fn query(&self, ctx: &ArtifactQueryContext<'_>) -> Result<Option<ArtifactDescriptor>> {
        let requests = resolve_active_file_association_requests(ctx.receipt, &ctx.var_ctx, ctx.sys);
        if requests.is_empty() {
            return Ok(None);
        }

        let mut statuses = Vec::with_capacity(requests.len());
        for req in &requests {
            statuses.push(ctx.sys.probe_file_association(req)?);
        }

        Ok(Some(ArtifactDescriptor {
            id: ARTIFACT_ID_FILE_ASSOCIATIONS.to_owned(),
            category: ArtifactCategory::SystemIntegration,
            kind: ArtifactKind::Toggle,
            state: aggregate_probe_statuses(&statuses),
            mandatory: false,
            requires_elevation: ctx.receipt.scope == InstallScope::PerMachine,
            builtin_i18n_key: Some("artifact.integration.file_associations".to_owned()),
            label: localized_pair(
                "File associations",
                "文件关联", // lang-ok: localized Chinese fallback label for artifacts protocol
            ),
            description: localized_pair(
                "Associate supported file extensions with this application",
                "将支持的文件扩展名关联到此应用", // lang-ok: localized Chinese fallback description for artifacts protocol
            ),
        }))
    }

    fn apply(
        &self,
        action: ArtifactAction,
        ctx: &mut ArtifactApplyContext<'_>,
    ) -> Result<ArtifactOperationOutcome> {
        let requests = resolve_active_file_association_requests(ctx.receipt, &ctx.var_ctx, ctx.sys);
        if requests.is_empty() {
            return Err(InstallerError::InvalidArguments(format!(
                "artifact '{ARTIFACT_ID_FILE_ASSOCIATIONS}' is not declared in receipt snapshot"
            )));
        }

        let mut prior_statuses = Vec::with_capacity(requests.len());
        for req in &requests {
            prior_statuses.push(ctx.sys.probe_file_association(req)?);
        }
        let current_state = aggregate_probe_statuses(&prior_statuses);

        match action {
            ArtifactAction::Enable | ArtifactAction::Repair => {
                let all_in_receipt = requests.iter().all(|req| {
                    ctx.receipt.file_associations.iter().any(|recorded| {
                        recorded.extension.eq_ignore_ascii_case(&req.extension)
                            && recorded.prog_id == req.prog_id
                    })
                });
                if current_state == ArtifactState::Present && all_in_receipt {
                    return Ok(ArtifactOperationOutcome::Unchanged);
                }

                for (req, prior) in requests.iter().zip(prior_statuses.iter().copied()) {
                    ctx.sys.register_file_association(req)?;
                    if prior == ProbeStatus::Missing {
                        ctx.journal.record(JournalEntry::RegisteredFileAssociation {
                            extension: req.extension.clone(),
                            prog_id: req.prog_id.clone(),
                            scope: req.scope,
                        });
                    }
                    if !ctx.receipt.file_associations.iter().any(|recorded| {
                        recorded.extension.eq_ignore_ascii_case(&req.extension)
                            && recorded.prog_id == req.prog_id
                    }) {
                        ctx.receipt.file_associations.push(ReceiptFileAssociation {
                            extension: req.extension.clone(),
                            prog_id: req.prog_id.clone(),
                        });
                    }
                    ctx.env_changed = true;
                }
                Ok(ArtifactOperationOutcome::Applied)
            }
            ArtifactAction::Disable => {
                let any_in_receipt = requests.iter().any(|req| {
                    ctx.receipt.file_associations.iter().any(|recorded| {
                        recorded.extension.eq_ignore_ascii_case(&req.extension)
                            && recorded.prog_id == req.prog_id
                    })
                });
                if current_state == ArtifactState::Missing && !any_in_receipt {
                    return Ok(ArtifactOperationOutcome::Unchanged);
                }

                for (req, prior) in requests.iter().zip(prior_statuses.iter().copied()) {
                    ctx.sys
                        .unregister_file_association(&req.extension, &req.prog_id, req.scope)?;
                    if prior == ProbeStatus::Present {
                        ctx.journal
                            .record(JournalEntry::UnregisteredFileAssociation(Box::new(
                                req.clone(),
                            )));
                    }
                    ctx.env_changed = true;
                }
                ctx.receipt.file_associations.retain(|recorded| {
                    !requests.iter().any(|req| {
                        recorded.extension.eq_ignore_ascii_case(&req.extension)
                            && recorded.prog_id == req.prog_id
                    })
                });
                Ok(ArtifactOperationOutcome::Applied)
            }
        }
    }
}

fn query_shortcut_group(
    is_desktop: bool,
    ctx: &ArtifactQueryContext<'_>,
) -> Result<Option<ArtifactDescriptor>> {
    let Some(snapshot) = ctx.receipt.manifest_snapshot.as_ref() else {
        return Ok(None);
    };
    let active_specs = active_shortcut_specs(snapshot, ctx.receipt, is_desktop);
    if active_specs.is_empty() {
        return Ok(None);
    }

    let mandatory = active_specs.iter().all(|spec| !spec.optional);
    let mut statuses = Vec::with_capacity(active_specs.len());
    for spec in &active_specs {
        let req = build_shortcut_request(spec, snapshot, ctx.receipt, &ctx.var_ctx, ctx.sys);
        statuses.push(ctx.sys.probe_shortcut(&req)?);
    }

    let (id, i18n_key, label, description) = if is_desktop {
        (
            ARTIFACT_ID_DESKTOP_SHORTCUT,
            "artifact.shortcut.desktop",
            localized_pair(
                "Desktop shortcut",
                "桌面快捷方式", // lang-ok: localized Chinese fallback label for artifacts protocol
            ),
            localized_pair(
                "Create a shortcut on the desktop",
                "在桌面创建应用快捷方式", // lang-ok: localized Chinese fallback description for artifacts protocol
            ),
        )
    } else {
        (
            ARTIFACT_ID_START_MENU_SHORTCUT,
            "artifact.shortcut.start_menu",
            localized_pair(
                "Start Menu shortcut",
                "开始菜单快捷方式", // lang-ok: localized Chinese fallback label for artifacts protocol
            ),
            localized_pair(
                "Create a shortcut in the Start Menu or application launcher",
                "在开始菜单或应用启动器中创建应用快捷方式", // lang-ok: localized Chinese fallback description for artifacts protocol
            ),
        )
    };

    Ok(Some(ArtifactDescriptor {
        id: id.to_owned(),
        category: ArtifactCategory::Shortcuts,
        kind: ArtifactKind::Toggle,
        state: aggregate_probe_statuses(&statuses),
        mandatory,
        requires_elevation: ctx.receipt.scope == InstallScope::PerMachine,
        builtin_i18n_key: Some(i18n_key.to_owned()),
        label,
        description,
    }))
}

fn apply_shortcut_group(
    is_desktop: bool,
    action: ArtifactAction,
    ctx: &mut ArtifactApplyContext<'_>,
) -> Result<ArtifactOperationOutcome> {
    let id = if is_desktop {
        ARTIFACT_ID_DESKTOP_SHORTCUT
    } else {
        ARTIFACT_ID_START_MENU_SHORTCUT
    };
    let Some(snapshot) = ctx.receipt.manifest_snapshot.clone() else {
        return Err(InstallerError::InvalidArguments(format!(
            "artifact '{id}' is not declared in receipt snapshot"
        )));
    };
    let active_specs: Vec<ShortcutSpec> = active_shortcut_specs(&snapshot, ctx.receipt, is_desktop)
        .into_iter()
        .cloned()
        .collect();
    if active_specs.is_empty() {
        return Err(InstallerError::InvalidArguments(format!(
            "artifact '{id}' is not declared in receipt snapshot"
        )));
    }

    let mandatory = active_specs.iter().all(|spec| !spec.optional);
    let requests: Vec<(ShortcutSpec, ShortcutRequest)> = active_specs
        .into_iter()
        .map(|spec| {
            let req = build_shortcut_request(&spec, &snapshot, ctx.receipt, &ctx.var_ctx, ctx.sys);
            (spec, req)
        })
        .collect();

    let mut prior_statuses = Vec::with_capacity(requests.len());
    for (_, req) in &requests {
        prior_statuses.push(ctx.sys.probe_shortcut(req)?);
    }
    let current_state = aggregate_probe_statuses(&prior_statuses);

    match action {
        ArtifactAction::Enable | ArtifactAction::Repair => {
            let receipt_has_location_paths = ctx.receipt.shortcuts.iter().any(|path| {
                classify_receipt_shortcut_is_desktop(path, ctx.receipt.scope, ctx.sys)
                    == Some(is_desktop)
            });
            let receipt_has_all_offered = requests.iter().all(|(spec, _)| {
                ctx.receipt
                    .shortcut_locations_offered
                    .contains(&spec.location)
            });
            if current_state == ArtifactState::Present
                && receipt_has_location_paths
                && receipt_has_all_offered
            {
                return Ok(ArtifactOperationOutcome::Unchanged);
            }

            for ((spec, req), prior) in requests.iter().zip(prior_statuses.iter().copied()) {
                let created_paths = ctx.sys.create_shortcuts(req)?;
                for shortcut_path in created_paths {
                    if prior == ProbeStatus::Missing {
                        ctx.journal
                            .record(JournalEntry::CreatedShortcut(shortcut_path.clone()));
                    }
                    if !ctx
                        .receipt
                        .shortcuts
                        .iter()
                        .any(|cur| paths_equivalent_case_insensitive(cur, &shortcut_path))
                    {
                        ctx.receipt.shortcuts.push(shortcut_path);
                    }
                }
                if !ctx
                    .receipt
                    .shortcut_locations_offered
                    .contains(&spec.location)
                {
                    ctx.receipt.shortcut_locations_offered.push(spec.location);
                }
            }
            ctx.shortcuts_changed = true;
            Ok(ArtifactOperationOutcome::Applied)
        }
        ArtifactAction::Disable => {
            if mandatory {
                return Err(InstallerError::InvalidArguments(format!(
                    "mandatory artifact '{id}' cannot be disabled; only repair is allowed when missing or drifted"
                )));
            }

            let all_optional = requests.iter().all(|(spec, _)| spec.optional);
            let optional_names: Vec<String> = requests
                .iter()
                .filter(|(spec, _)| spec.optional)
                .map(|(spec, _)| spec.name.to_ascii_lowercase())
                .collect();

            let mut matching_paths: Vec<PathBuf> = ctx
                .receipt
                .shortcuts
                .iter()
                .filter(|path| {
                    if classify_receipt_shortcut_is_desktop(path, ctx.receipt.scope, ctx.sys)
                        != Some(is_desktop)
                    {
                        return false;
                    }
                    if all_optional {
                        return true;
                    }
                    path.file_stem()
                        .map(|stem| stem.to_string_lossy().to_ascii_lowercase())
                        .is_some_and(|stem| optional_names.iter().any(|name| name == &stem))
                })
                .cloned()
                .collect();

            for ((spec, req), prior) in requests.iter().zip(prior_statuses.iter().copied()) {
                if spec.optional && prior != ProbeStatus::Missing {
                    for expected_path in ctx.sys.expected_shortcut_paths(req) {
                        if !matching_paths
                            .iter()
                            .any(|cur| paths_equivalent_case_insensitive(cur, &expected_path))
                        {
                            matching_paths.push(expected_path);
                        }
                    }
                }
            }

            let all_offered_recorded = requests.iter().all(|(spec, _)| {
                ctx.receipt
                    .shortcut_locations_offered
                    .contains(&spec.location)
            });
            if current_state == ArtifactState::Missing
                && matching_paths.is_empty()
                && all_offered_recorded
            {
                return Ok(ArtifactOperationOutcome::Unchanged);
            }

            for path in &matching_paths {
                let exists_or_link = ctx.sys.path_exists(path)
                    || ctx.sys.is_symlink_or_reparse_point(path).unwrap_or(false);
                if exists_or_link && !ctx.sys.is_dir(path) {
                    ctx.sys.remove_shortcut(path)?;
                    if !is_desktop
                        && let Some(parent) = path.parent()
                        && is_start_menu_app_subfolder(parent, ctx.receipt.scope, ctx.sys)
                        && is_safe_cleanup_path(parent, ctx.sys)
                        && !is_shared_namespace_path(parent)
                        && ctx.sys.is_dir(parent)
                        && ctx
                            .sys
                            .list_dir_entries(parent)
                            .is_ok_and(|entries| entries.is_empty())
                    {
                        let _ = ctx.sys.remove_dir(parent);
                    }
                }
            }

            for ((spec, req), prior) in requests.iter().zip(prior_statuses.iter().copied()) {
                if spec.optional && prior == ProbeStatus::Present {
                    ctx.journal
                        .record(JournalEntry::RemovedShortcut(Box::new(req.clone())));
                }
            }

            ctx.receipt.shortcuts.retain(|existing| {
                !matching_paths
                    .iter()
                    .any(|removed| paths_equivalent_case_insensitive(existing, removed))
            });
            for (spec, _) in &requests {
                if !ctx
                    .receipt
                    .shortcut_locations_offered
                    .contains(&spec.location)
                {
                    ctx.receipt.shortcut_locations_offered.push(spec.location);
                }
            }
            ctx.shortcuts_changed = true;
            Ok(ArtifactOperationOutcome::Applied)
        }
    }
}

fn build_var_context(receipt: &InstallReceipt) -> VarContext {
    let publisher = receipt
        .manifest_snapshot
        .as_ref()
        .map(|snapshot| snapshot.publisher.clone())
        .unwrap_or_default();
    VarContext {
        app_id: receipt.app_id.clone(),
        app_name: receipt.app_name.clone(),
        app_version: receipt.version.clone(),
        publisher,
        install_dir: Some(receipt.install_dir.clone()),
    }
}

fn receipt_component_is_active(component: &Option<String>, receipt: &InstallReceipt) -> bool {
    match component {
        Some(id) => receipt.installed_components.iter().any(|c| c == id),
        None => true,
    }
}

fn active_shortcut_specs<'a>(
    snapshot: &'a ReceiptManifestSnapshot,
    receipt: &InstallReceipt,
    is_desktop: bool,
) -> Vec<&'a ShortcutSpec> {
    let Some(shortcuts) = snapshot.shortcuts.as_ref() else {
        return Vec::new();
    };
    shortcuts
        .iter()
        .filter(|spec| {
            receipt_component_is_active(&spec.component, receipt)
                && if is_desktop {
                    spec.location.is_desktop()
                } else {
                    spec.location.is_start_menu()
                }
        })
        .collect()
}

fn build_shortcut_request(
    spec: &ShortcutSpec,
    snapshot: &ReceiptManifestSnapshot,
    receipt: &InstallReceipt,
    var_ctx: &VarContext,
    sys: &dyn SystemAdapter,
) -> ShortcutRequest {
    let target_path = receipt.install_dir.join(&spec.target);
    let icon_path = spec
        .icon
        .as_deref()
        .or(snapshot.icon.as_deref())
        .map(|rel| receipt.install_dir.join(rel));
    let working_dir = match &spec.working_dir {
        Some(template) => {
            let expanded = expand_path(template, var_ctx, sys);
            if is_cross_platform_absolute(&expanded) {
                expanded
            } else {
                receipt.install_dir.join(expanded)
            }
        }
        None => receipt.install_dir.clone(),
    };
    let arguments = spec
        .arguments
        .as_ref()
        .map(|args| expand_template(args, var_ctx, sys));
    let app_user_model_id = Some(
        spec.app_user_model_id
            .clone()
            .unwrap_or_else(|| derive_default_aumid(&receipt.app_id)),
    );

    ShortcutRequest {
        app_id: receipt.app_id.clone(),
        name: spec.name.clone(),
        target: target_path,
        arguments,
        working_dir,
        description: spec.description.clone(),
        icon: icon_path,
        icon_index: spec.icon_index,
        app_user_model_id,
        categories: spec.categories.clone(),
        startup_wm_class: spec.startup_wm_class.clone(),
        terminal: spec.terminal,
        location: spec.location,
        scope: receipt.scope,
        program_folder: Some(receipt.app_name.clone()),
    }
}

fn resolve_active_path_dirs(receipt: &InstallReceipt) -> Vec<PathBuf> {
    let Some(entries) = receipt
        .manifest_snapshot
        .as_ref()
        .and_then(|snapshot| snapshot.path_entries.as_ref())
    else {
        return Vec::new();
    };

    let mut dirs: Vec<PathBuf> = Vec::new();
    for entry in entries {
        if !receipt_component_is_active(&entry.component, receipt) {
            continue;
        }
        let dir = resolve_path_entry_dir(&receipt.install_dir, entry);
        if !dirs
            .iter()
            .any(|existing| paths_equivalent_case_insensitive(existing, &dir))
        {
            dirs.push(dir);
        }
    }
    dirs
}

fn resolve_path_entry_dir(install_dir: &Path, entry: &PathEntrySpec) -> PathBuf {
    if entry.relative_dir.is_empty() || entry.relative_dir == "." {
        install_dir.to_path_buf()
    } else {
        install_dir.join(&entry.relative_dir)
    }
}

fn resolve_active_file_association_requests(
    receipt: &InstallReceipt,
    var_ctx: &VarContext,
    sys: &dyn SystemAdapter,
) -> Vec<FileAssociationRequest> {
    let Some(snapshot) = receipt.manifest_snapshot.as_ref() else {
        return Vec::new();
    };
    let Some(assocs) = snapshot.file_associations.as_ref() else {
        return Vec::new();
    };

    let exe_path = receipt.install_dir.join(&snapshot.executable);
    assocs
        .iter()
        .filter(|assoc| receipt_component_is_active(&assoc.component, receipt))
        .map(|assoc| build_file_association_request(assoc, &exe_path, receipt, var_ctx, sys))
        .collect()
}

fn build_file_association_request(
    assoc: &FileAssociationSpec,
    exe_path: &Path,
    receipt: &InstallReceipt,
    var_ctx: &VarContext,
    sys: &dyn SystemAdapter,
) -> FileAssociationRequest {
    let args = assoc.command_args.as_deref().unwrap_or("\"%1\"");
    let expanded_args = expand_template(args, var_ctx, sys);
    let command = format!("\"{}\" {expanded_args}", exe_path.display());
    let icon = assoc.icon.as_ref().map(|rel| receipt.install_dir.join(rel));

    FileAssociationRequest {
        extension: assoc.extension.clone(),
        prog_id: assoc.prog_id.clone(),
        description: assoc.description.clone(),
        command,
        icon,
        scope: receipt.scope,
    }
}

fn aggregate_probe_statuses(statuses: &[ProbeStatus]) -> ArtifactState {
    if statuses.is_empty() {
        return ArtifactState::Unavailable;
    }
    if statuses
        .iter()
        .all(|status| *status == ProbeStatus::Present)
    {
        return ArtifactState::Present;
    }
    if statuses
        .iter()
        .all(|status| *status == ProbeStatus::Missing)
    {
        return ArtifactState::Missing;
    }
    ArtifactState::Drifted
}

fn aggregate_overall_status(results: &[ArtifactOperationResult]) -> ApplyOverallStatus {
    if results.is_empty() {
        return ApplyOverallStatus::Ok;
    }
    let failed_count = results
        .iter()
        .filter(|res| res.outcome == ArtifactOperationOutcome::Failed)
        .count();
    if failed_count == 0 {
        ApplyOverallStatus::Ok
    } else if failed_count == results.len() {
        ApplyOverallStatus::Failed
    } else {
        ApplyOverallStatus::Partial
    }
}

fn probe_provider_state(
    provider: &dyn ArtifactProvider,
    sys: &dyn SystemAdapter,
    receipt: &InstallReceipt,
) -> ArtifactState {
    let ctx = ArtifactQueryContext {
        sys,
        receipt,
        var_ctx: build_var_context(receipt),
    };
    match provider.query(&ctx) {
        Ok(Some(desc)) => desc.state,
        Ok(None) | Err(_) => ArtifactState::Unavailable,
    }
}

fn localized_pair(en: &str, zh_cn: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    map.insert("en".to_owned(), en.to_owned());
    map.insert("zh-CN".to_owned(), zh_cn.to_owned());
    map
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use crate::artifacts::{
        ARTIFACT_ID_DESKTOP_SHORTCUT, ARTIFACT_ID_FILE_ASSOCIATIONS, ARTIFACT_ID_PATH_ENTRY,
        ARTIFACT_ID_START_MENU_SHORTCUT, ApplyOverallStatus, ArtifactAction, ArtifactApplyContext,
        ArtifactCategory, ArtifactDescriptor, ArtifactKind, ArtifactOperation,
        ArtifactOperationOutcome, ArtifactOperationResult, ArtifactProvider, ArtifactQueryContext,
        ArtifactRegistry, ArtifactState, ArtifactsApplyPlan, ArtifactsApplyResult,
        ArtifactsQueryResponse, aggregate_overall_status, aggregate_probe_statuses,
    };
    use crate::error::Result;
    use crate::manifest::InstallScope;
    use crate::receipt::ARTIFACTS_PROTOCOL_VERSION;
    use crate::traits::ProbeStatus;

    #[test]
    fn protocol_query_plan_and_result_json_roundtrip_matches_v1_schema() {
        let mut label = BTreeMap::new();
        label.insert("en".to_owned(), "Desktop shortcut".to_owned());
        label.insert(
            "zh-CN".to_owned(),
            "桌面快捷方式".to_owned(), // lang-ok: protocol v1 schema test literal
        );
        let mut description = BTreeMap::new();
        description.insert(
            "en".to_owned(),
            "Create a shortcut on the desktop".to_owned(),
        );
        description.insert(
            "zh-CN".to_owned(),
            "在桌面创建应用快捷方式".to_owned(), // lang-ok: protocol v1 schema test literal
        );

        let query = ArtifactsQueryResponse {
            protocol_version: ARTIFACTS_PROTOCOL_VERSION,
            app_id: "com.example.app".to_owned(),
            scope: InstallScope::PerUser,
            elevation_required: false,
            elevation_supported: true,
            artifacts: vec![ArtifactDescriptor {
                id: ARTIFACT_ID_DESKTOP_SHORTCUT.to_owned(),
                category: ArtifactCategory::Shortcuts,
                kind: ArtifactKind::Toggle,
                state: ArtifactState::Present,
                mandatory: false,
                requires_elevation: false,
                builtin_i18n_key: Some("artifact.shortcut.desktop".to_owned()),
                label,
                description,
            }],
        };

        let query_json = serde_json::to_string(&query).expect("serialize query response");
        let parsed_query: ArtifactsQueryResponse =
            serde_json::from_str(&query_json).expect("deserialize query response");
        assert_eq!(parsed_query, query);
        assert!(query_json.contains("\"protocol_version\":1"));
        assert!(query_json.contains("\"scope\":\"per_user\""));
        assert!(query_json.contains("\"category\":\"shortcuts\""));
        assert!(query_json.contains("\"kind\":\"toggle\""));
        assert!(query_json.contains("\"state\":\"present\""));

        let plan = ArtifactsApplyPlan {
            protocol_version: ARTIFACTS_PROTOCOL_VERSION,
            operations: vec![ArtifactOperation {
                id: ARTIFACT_ID_DESKTOP_SHORTCUT.to_owned(),
                action: ArtifactAction::Repair,
            }],
        };
        let plan_json = serde_json::to_string(&plan).expect("serialize apply plan");
        let parsed_plan: ArtifactsApplyPlan =
            serde_json::from_str(&plan_json).expect("deserialize apply plan");
        assert_eq!(parsed_plan, plan);
        assert!(plan_json.contains("\"action\":\"repair\""));

        let result = ArtifactsApplyResult {
            protocol_version: ARTIFACTS_PROTOCOL_VERSION,
            status: ApplyOverallStatus::Partial,
            results: vec![ArtifactOperationResult {
                id: ARTIFACT_ID_DESKTOP_SHORTCUT.to_owned(),
                outcome: ArtifactOperationOutcome::Applied,
                new_state: ArtifactState::Present,
                error: None,
            }],
            snapshot: query,
        };
        let result_json = serde_json::to_string(&result).expect("serialize apply result");
        let parsed_result: ArtifactsApplyResult =
            serde_json::from_str(&result_json).expect("deserialize apply result");
        assert_eq!(parsed_result, result);
        assert!(result_json.contains("\"status\":\"partial\""));
        assert!(result_json.contains("\"outcome\":\"applied\""));
        assert!(result_json.contains("\"error\":null"));
    }

    #[test]
    fn aggregate_probe_statuses_and_overall_status_cover_all_branches() {
        assert_eq!(aggregate_probe_statuses(&[]), ArtifactState::Unavailable);
        assert_eq!(
            aggregate_probe_statuses(&[ProbeStatus::Present, ProbeStatus::Present]),
            ArtifactState::Present
        );
        assert_eq!(
            aggregate_probe_statuses(&[ProbeStatus::Missing, ProbeStatus::Missing]),
            ArtifactState::Missing
        );
        assert_eq!(
            aggregate_probe_statuses(&[ProbeStatus::Present, ProbeStatus::Missing]),
            ArtifactState::Drifted
        );
        assert_eq!(
            aggregate_probe_statuses(&[ProbeStatus::Drifted]),
            ArtifactState::Drifted
        );

        assert_eq!(aggregate_overall_status(&[]), ApplyOverallStatus::Ok);
        let applied = ArtifactOperationResult {
            id: "a".to_owned(),
            outcome: ArtifactOperationOutcome::Applied,
            new_state: ArtifactState::Present,
            error: None,
        };
        let failed = ArtifactOperationResult {
            id: "b".to_owned(),
            outcome: ArtifactOperationOutcome::Failed,
            new_state: ArtifactState::Missing,
            error: Some("boom".to_owned()),
        };
        assert_eq!(
            aggregate_overall_status(std::slice::from_ref(&applied)),
            ApplyOverallStatus::Ok
        );
        assert_eq!(
            aggregate_overall_status(std::slice::from_ref(&failed)),
            ApplyOverallStatus::Failed
        );
        assert_eq!(
            aggregate_overall_status(&[applied, failed]),
            ApplyOverallStatus::Partial
        );
    }

    #[test]
    fn registry_with_builtins_registers_four_first_class_providers_and_supports_override() {
        struct CustomProvider;
        impl ArtifactProvider for CustomProvider {
            fn id(&self) -> &str {
                "maintenance.custom_check"
            }
            fn query(&self, _ctx: &ArtifactQueryContext<'_>) -> Result<Option<ArtifactDescriptor>> {
                Ok(None)
            }
            fn apply(
                &self,
                _action: ArtifactAction,
                _ctx: &mut ArtifactApplyContext<'_>,
            ) -> Result<ArtifactOperationOutcome> {
                Ok(ArtifactOperationOutcome::Unchanged)
            }
        }

        let mut registry = ArtifactRegistry::with_builtins();
        assert_eq!(
            registry.provider_ids(),
            vec![
                ARTIFACT_ID_DESKTOP_SHORTCUT,
                ARTIFACT_ID_START_MENU_SHORTCUT,
                ARTIFACT_ID_PATH_ENTRY,
                ARTIFACT_ID_FILE_ASSOCIATIONS,
            ]
        );
        registry.register(CustomProvider);
        assert_eq!(registry.provider_ids().len(), 5);
        assert_eq!(registry.provider_ids()[4], "maintenance.custom_check");
    }
}
