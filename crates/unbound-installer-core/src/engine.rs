use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use semver::Version;

use crate::budget::{OwnershipBucket, PathOwnershipBudget};
use crate::error::{InstallerError, Result};
use crate::journal::{JournalEntry, TransactionJournal};
use crate::manifest::{
    ComponentSpec, HookCommand, InstallScope, InstallerManifest, ScopePolicy, ShortcutLocation,
    derive_default_aumid,
};
use crate::receipt::{
    InstallReceipt, ReceiptCreatedRegistryKey, ReceiptFileAssociation, ReceiptManifestSnapshot,
    ReceiptRegistryEntry,
};
use crate::step::{CustomStep, CustomStepPhase, StepContext};
use crate::storage::{
    CleanupPolicy, ResolvedStoragePath, StorageCategory, glob_matches, is_protected_registry_key,
    is_safe_cleanup_path, is_scoped_match_glob, is_shared_namespace_path,
    load_storage_pointer_file, merge_storage_paths, resolve_storage_paths,
};
use crate::traits::{
    ArpEntry, CancellationToken, FileAssociationRequest, InstallProgress, InstallStage,
    PayloadSource, ProgressSink, ProgressTelemetry, ShortcutRequest, SystemAdapter,
};
use crate::vars::{
    VarContext, expand_path, expand_template, find_all_unexpanded_placeholders,
    has_invalid_install_path_chars, is_absolute_install_path,
};

const BACKUP_DIR_NAME: &str = ".unbound-backup";

const UNINSTALLER_FILENAME_WINDOWS: &str = "uninstall.exe";

const UNINSTALLER_FILENAME_UNIX: &str = "uninstall";

fn uninstaller_filename_for(manifest: &InstallerManifest) -> &'static str {
    if manifest
        .app
        .executable
        .to_ascii_lowercase()
        .ends_with(".exe")
    {
        UNINSTALLER_FILENAME_WINDOWS
    } else {
        UNINSTALLER_FILENAME_UNIX
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InstallAction {
    Install,
    Upgrade,
    Repair,
    Modify,
    Uninstall,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShortcutResolveMode {
    Interactive,
    Silent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedShortcutDefaults {
    pub start_menu: bool,
    pub desktop: bool,
}

#[must_use]
pub fn resolve_shortcut_defaults(
    manifest: &InstallerManifest,
    action: InstallAction,
    existing_receipt: Option<&InstallReceipt>,
    sys: &dyn SystemAdapter,
    mode: ShortcutResolveMode,
) -> ResolvedShortcutDefaults {
    if !matches!(
        action,
        InstallAction::Upgrade | InstallAction::Repair | InstallAction::Modify
    ) {
        return ResolvedShortcutDefaults {
            start_menu: manifest.default_start_menu_shortcuts_enabled(),
            desktop: manifest.default_desktop_shortcuts_enabled(),
        };
    }

    let Some(receipt) = existing_receipt else {
        return ResolvedShortcutDefaults {
            start_menu: manifest.default_start_menu_shortcuts_enabled(),
            desktop: manifest.default_desktop_shortcuts_enabled(),
        };
    };

    let start_menu = resolve_single_location_default(
        manifest.has_start_menu_shortcuts(),
        manifest
            .start_menu_shortcut_requirement(None)
            .is_locked_required(),
        manifest.default_start_menu_shortcuts_enabled(),
        receipt,
        false,
        sys,
        mode,
    );
    let desktop = resolve_single_location_default(
        manifest.has_desktop_shortcuts(),
        manifest
            .desktop_shortcut_requirement(None)
            .is_locked_required(),
        manifest.default_desktop_shortcuts_enabled(),
        receipt,
        true,
        sys,
        mode,
    );

    ResolvedShortcutDefaults {
        start_menu,
        desktop,
    }
}

fn resolve_single_location_default(
    manifest_has_location: bool,
    all_required: bool,
    manifest_default: bool,
    receipt: &InstallReceipt,
    is_desktop: bool,
    sys: &dyn SystemAdapter,
    mode: ShortcutResolveMode,
) -> bool {
    if !manifest_has_location {
        return false;
    }
    if all_required {
        return true;
    }

    let matching_paths: Vec<&PathBuf> = receipt
        .shortcuts
        .iter()
        .filter(|path| {
            classify_receipt_shortcut_is_desktop(path, receipt.scope, sys) == Some(is_desktop)
        })
        .collect();

    if !matching_paths.is_empty() {
        return matching_paths.iter().any(|path| sys.path_exists(path));
    }

    let was_offered = receipt.shortcut_locations_offered.iter().any(|loc| {
        if is_desktop {
            loc.is_desktop()
        } else {
            loc.is_start_menu()
        }
    });
    if was_offered {
        return false;
    }

    match mode {
        ShortcutResolveMode::Interactive => manifest_default,
        ShortcutResolveMode::Silent => false,
    }
}

pub(crate) fn classify_receipt_shortcut_is_desktop(
    path: &Path,
    receipt_scope: InstallScope,
    sys: &dyn SystemAdapter,
) -> Option<bool> {
    let other_scope = match receipt_scope {
        InstallScope::PerUser => InstallScope::PerMachine,
        InstallScope::PerMachine => InstallScope::PerUser,
    };

    for scope in [receipt_scope, other_scope] {
        if sys
            .desktop_roots(scope)
            .iter()
            .any(|root| path_is_strict_descendant_ci(path, root))
        {
            return Some(true);
        }
        if sys
            .start_menu_roots(scope)
            .iter()
            .any(|root| path_is_strict_descendant_ci(path, root))
        {
            return Some(false);
        }
    }

    let norm = normalize_path_ci(path);
    const DESKTOP_SEGMENT_ZH: &str = "桌面"; // lang-ok: localized Chinese desktop folder name fallback
    if norm
        .split('/')
        .any(|seg| seg == "desktop" || seg == DESKTOP_SEGMENT_ZH)
    {
        return Some(true);
    }
    if norm.contains("/start menu/")
        || norm.contains("/start_menu/")
        || norm.contains("/startmenu/")
        || norm.contains("/applications/")
    {
        return Some(false);
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExistingInstallState {
    NotInstalled,
    UpgradeAvailable {
        current: Version,
        target: Version,
        receipt: Box<InstallReceipt>,
    },
    SameVersion {
        version: Version,
        receipt: Box<InstallReceipt>,
    },
    DowngradeDetected {
        current: Version,
        target: Version,
        receipt: Box<InstallReceipt>,
    },
}

impl ExistingInstallState {
    #[must_use]
    pub fn receipt(&self) -> Option<&InstallReceipt> {
        match self {
            Self::NotInstalled => None,
            Self::UpgradeAvailable { receipt, .. }
            | Self::SameVersion { receipt, .. }
            | Self::DowngradeDetected { receipt, .. } => Some(receipt),
        }
    }

    #[must_use]
    pub const fn is_downgrade(&self) -> bool {
        matches!(self, Self::DowngradeDetected { .. })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PathValidationSeverity {
    Error,
    Warning,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PathValidationCode {
    Empty,
    Relative,
    InvalidChars,
    TooLong,
    IsFile,
    SystemProtected,
    NotWritable,
    ElevationRequired,
    InsufficientDiskSpace,
    ProcessRunning,
    DiskSpaceCheckUnavailable,
    WritabilityCheckUnavailable,
    ProcessCheckUnavailable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathValidationIssue {
    pub code: PathValidationCode,
    pub severity: PathValidationSeverity,
    pub required_bytes: Option<u64>,
    pub available_bytes: Option<u64>,
    pub conflicting_processes: Vec<String>,
}

impl PathValidationIssue {
    #[must_use]
    pub const fn error(code: PathValidationCode) -> Self {
        Self {
            code,
            severity: PathValidationSeverity::Error,
            required_bytes: None,
            available_bytes: None,
            conflicting_processes: Vec::new(),
        }
    }

    #[must_use]
    pub const fn warning(code: PathValidationCode) -> Self {
        Self {
            code,
            severity: PathValidationSeverity::Warning,
            required_bytes: None,
            available_bytes: None,
            conflicting_processes: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PathValidationReport {
    pub issues: Vec<PathValidationIssue>,
    pub available_disk_bytes: Option<u64>,
    pub required_disk_bytes: u64,
    pub running_processes: Vec<String>,
}

impl PathValidationReport {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        !self.has_errors()
    }

    #[must_use]
    pub fn has_errors(&self) -> bool {
        self.issues
            .iter()
            .any(|issue| issue.severity == PathValidationSeverity::Error)
    }

    #[must_use]
    pub fn has_warnings(&self) -> bool {
        self.issues
            .iter()
            .any(|issue| issue.severity == PathValidationSeverity::Warning)
    }

    #[must_use]
    pub fn first_error(&self) -> Option<&PathValidationIssue> {
        self.errors().next()
    }

    pub fn errors(&self) -> impl Iterator<Item = &PathValidationIssue> {
        self.issues
            .iter()
            .filter(|issue| issue.severity == PathValidationSeverity::Error)
    }

    pub fn warnings(&self) -> impl Iterator<Item = &PathValidationIssue> {
        self.issues
            .iter()
            .filter(|issue| issue.severity == PathValidationSeverity::Warning)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathValidationOptions {
    pub scope: InstallScope,
    pub required_disk_bytes: u64,
    pub max_path_len: usize,
    pub check_elevation: bool,
    pub check_writable: bool,
    pub check_disk_space: bool,
    pub check_system_protected: bool,
    pub running_process_names: Vec<String>,
}

impl Default for PathValidationOptions {
    fn default() -> Self {
        Self {
            scope: InstallScope::PerUser,
            required_disk_bytes: 0,
            max_path_len: 240,
            check_elevation: true,
            check_writable: true,
            check_disk_space: true,
            check_system_protected: true,
            running_process_names: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct InstallRequest {
    pub manifest: InstallerManifest,
    pub action: InstallAction,
    pub scope: InstallScope,
    pub install_dir: Option<PathBuf>,
    pub selected_components: Vec<String>,
    pub create_start_menu_shortcuts: bool,
    pub create_desktop_shortcuts: bool,
    pub add_to_path: bool,
    pub allow_elevation: bool,
    pub allow_downgrade: bool,
    pub dry_run: bool,
    pub force: bool,
    pub elevation_args: Vec<String>,
    pub remove_cache: bool,
    pub remove_data: bool,
    pub remove_categories: Option<Vec<StorageCategory>>,
    pub close_running_processes: bool,
}

impl InstallRequest {
    #[must_use]
    pub fn for_manifest(manifest: InstallerManifest, action: InstallAction) -> Self {
        let scope = manifest.install.default_scope;
        let create_start_menu_shortcuts = manifest.default_start_menu_shortcuts_enabled();
        let create_desktop_shortcuts = manifest.default_desktop_shortcuts_enabled();
        Self {
            manifest,
            action,
            scope,
            install_dir: None,
            selected_components: Vec::new(),
            create_start_menu_shortcuts,
            create_desktop_shortcuts,
            add_to_path: true,
            allow_elevation: false,
            allow_downgrade: false,
            dry_run: false,
            force: false,
            elevation_args: Vec::new(),
            remove_cache: true,
            remove_data: false,
            remove_categories: None,
            close_running_processes: false,
        }
    }

    #[must_use]
    pub const fn with_allow_downgrade(mut self, allow: bool) -> Self {
        self.allow_downgrade = allow;
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UninstallSizeBreakdown {
    pub app_bytes: u64,
    pub cache_bytes: u64,
    pub data_bytes: u64,
    pub app_dir: PathBuf,
    pub cache_dirs: Vec<PathBuf>,
    pub data_dirs: Vec<PathBuf>,
    pub category_bytes: BTreeMap<StorageCategory, u64>,
    pub skipped_entries: u64,
    pub warnings: Vec<String>,
}

impl UninstallSizeBreakdown {
    #[must_use]
    pub const fn total_selected_bytes(&self, remove_cache: bool, remove_data: bool) -> u64 {
        let mut total = self.app_bytes;
        if remove_cache {
            total = total.saturating_add(self.cache_bytes);
        }
        if remove_data {
            total = total.saturating_add(self.data_bytes);
        }
        total
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallOutcome {
    pub action: InstallAction,
    pub install_dir: PathBuf,
    pub scope: InstallScope,
    pub dry_run: bool,
    pub installed_components: Vec<String>,
    pub installed_files: Vec<PathBuf>,
    pub removed_files: Vec<PathBuf>,
    pub receipt: Option<InstallReceipt>,
    pub warnings: Vec<String>,
}

pub struct InstallEngine<'a> {
    sys: &'a dyn SystemAdapter,
    custom_steps: Vec<Arc<dyn CustomStep>>,
}

impl<'a> InstallEngine<'a> {
    #[must_use]
    pub fn new(sys: &'a dyn SystemAdapter) -> Self {
        Self {
            sys,
            custom_steps: Vec::new(),
        }
    }

    #[must_use]
    pub fn with_custom_step(mut self, step: Arc<dyn CustomStep>) -> Self {
        self.custom_steps.push(step);
        self
    }

    #[must_use]
    pub fn with_custom_steps(mut self, steps: Vec<Arc<dyn CustomStep>>) -> Self {
        self.custom_steps.extend(steps);
        self
    }

    fn expand_default_dir(&self, manifest: &InstallerManifest, scope: InstallScope) -> PathBuf {
        let raw_template = manifest.default_dir_for_scope(scope);
        let effective_template = if cfg!(not(windows))
            && raw_template.contains("%LOCALAPPDATA%")
            && self.sys.env_var("LOCALAPPDATA").is_none()
        {
            "$HOME/.local/share/{app_id}"
        } else if cfg!(not(windows))
            && raw_template.contains("%PROGRAMFILES%")
            && self.sys.env_var("PROGRAMFILES").is_none()
        {
            "/opt/{app_id}"
        } else {
            raw_template
        };
        let ctx = VarContext::from_manifest(manifest, None);
        expand_path(effective_template, &ctx, self.sys)
    }

    #[must_use]
    pub fn find_existing_install_dir(
        &self,
        manifest: &InstallerManifest,
        scope: InstallScope,
    ) -> Option<PathBuf> {
        if let Ok(Some(arp_dir)) = self.sys.find_installed_location(&manifest.app.id, scope)
            && self
                .sys
                .path_exists(&InstallReceipt::receipt_path(&arp_dir))
        {
            return Some(arp_dir);
        }
        let default_dir = self.expand_default_dir(manifest, scope);
        if self
            .sys
            .path_exists(&InstallReceipt::receipt_path(&default_dir))
        {
            return Some(default_dir);
        }
        None
    }

    #[must_use]
    pub fn resolve_install_dir(
        &self,
        manifest: &InstallerManifest,
        scope: InstallScope,
        dir_override: Option<&Path>,
    ) -> PathBuf {
        if let Some(dir) = dir_override {
            return dir.to_path_buf();
        }
        if let Some(existing_dir) = self.find_existing_install_dir(manifest, scope) {
            return existing_dir;
        }
        self.expand_default_dir(manifest, scope)
    }

    pub fn detect_existing_install(
        &self,
        manifest: &InstallerManifest,
        scope: InstallScope,
        dir_override: Option<&Path>,
    ) -> Result<ExistingInstallState> {
        let target_version = manifest.parsed_version()?;
        let install_dir = self.resolve_install_dir(manifest, scope, dir_override);
        let receipt = match InstallReceipt::load_from_adapter(self.sys, &install_dir)? {
            Some(found) => Some(found),
            None if dir_override.is_none() => {
                let alt_scope = match scope {
                    InstallScope::PerUser => InstallScope::PerMachine,
                    InstallScope::PerMachine => InstallScope::PerUser,
                };
                if let Some(alt_dir) = self.find_existing_install_dir(manifest, alt_scope) {
                    InstallReceipt::load_from_adapter(self.sys, &alt_dir)?
                } else {
                    None
                }
            }
            None => None,
        };
        let Some(mut receipt) = receipt else {
            return Ok(ExistingInstallState::NotInstalled);
        };

        let receipt_version = Version::parse(&receipt.version).map_err(|err| {
            InstallerError::ReceiptError(format!(
                "invalid semver version '{}' in existing receipt: {err}",
                receipt.version
            ))
        })?;

        let effective_install_dir = if receipt.install_dir.as_os_str().is_empty() {
            install_dir
        } else {
            receipt.install_dir.clone()
        };
        let current_version = self.resolve_live_installed_version(
            manifest,
            &receipt,
            &effective_install_dir,
            &receipt_version,
        );
        if current_version != receipt_version {
            receipt.version = current_version.to_string();
        }

        if target_version > current_version {
            Ok(ExistingInstallState::UpgradeAvailable {
                current: current_version,
                target: target_version,
                receipt: Box::new(receipt),
            })
        } else if target_version == current_version {
            Ok(ExistingInstallState::SameVersion {
                version: current_version,
                receipt: Box::new(receipt),
            })
        } else {
            Ok(ExistingInstallState::DowngradeDetected {
                current: current_version,
                target: target_version,
                receipt: Box::new(receipt),
            })
        }
    }

    fn resolve_live_installed_version(
        &self,
        manifest: &InstallerManifest,
        receipt: &InstallReceipt,
        install_dir: &Path,
        receipt_version: &Version,
    ) -> Version {
        const CLI_VERSION_PROBE_TIMEOUT_MS: u64 = 2_000;

        let exe_rel = receipt
            .manifest_snapshot
            .as_ref()
            .map(|snap| snap.executable.as_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&manifest.app.executable);
        let exe_path = install_dir.join(exe_rel);

        if self.sys.path_exists(&exe_path) {
            if let Ok(Some(raw)) = self.sys.read_executable_version(&exe_path)
                && let Some(ver) = parse_loose_semver(&raw)
            {
                return ver;
            }
            if !manifest.app.version_probe_args.is_empty()
                && let Ok(Some(raw)) = self.sys.probe_executable_cli_version(
                    &exe_path,
                    &manifest.app.version_probe_args,
                    CLI_VERSION_PROBE_TIMEOUT_MS,
                )
                && let Some(ver) = parse_loose_semver(&raw)
            {
                return ver;
            }
        }

        if receipt.arp_registered
            && let Ok(Some(raw)) = self
                .sys
                .find_installed_version(&receipt.app_id, receipt.scope)
            && let Some(ver) = parse_loose_semver(&raw)
            && ver > *receipt_version
        {
            return ver;
        }

        receipt_version.clone()
    }

    pub fn calculate_uninstall_sizes(&self, install_dir: &Path) -> Result<UninstallSizeBreakdown> {
        let Some(receipt) = InstallReceipt::load_from_adapter(self.sys, install_dir)? else {
            return Err(InstallerError::NotInstalled(install_dir.to_path_buf()));
        };

        let app_dir = if receipt.install_dir.as_os_str().is_empty() {
            install_dir.to_path_buf()
        } else {
            receipt.install_dir.clone()
        };

        let var_ctx = VarContext {
            app_id: receipt.app_id.clone(),
            app_name: receipt.app_name.clone(),
            app_version: receipt.version.clone(),
            publisher: receipt
                .manifest_snapshot
                .as_ref()
                .map(|s| s.publisher.clone())
                .unwrap_or_default(),
            install_dir: Some(app_dir.clone()),
        };

        let mut warnings = Vec::new();
        let merged_storage_paths = if let Some(pointer_path) = &receipt.storage_pointer_file {
            let loaded = load_storage_pointer_file(self.sys, pointer_path, &var_ctx);
            warnings.extend(loaded.warnings);
            merge_storage_paths(&receipt.storage_paths, &loaded.paths)
        } else {
            receipt.storage_paths.clone()
        };

        let mut budget = PathOwnershipBudget::new();
        budget.add_storage_paths(&merged_storage_paths);
        if receipt.owns_install_dir {
            budget.add_path(&app_dir, OwnershipBucket::App);
        }

        let mut summary = budget.compute(self.sys);
        if !receipt.owns_install_dir {
            let mut explicit_files = receipt.installed_files.clone();
            if let Some(uninstaller) = &receipt.uninstaller_path {
                explicit_files.push(uninstaller.clone());
            }
            explicit_files.push(InstallReceipt::receipt_path(&app_dir));
            let conservative_app = budget.compute_conservative_app_bytes(
                self.sys,
                &explicit_files,
                &app_dir,
                &receipt.install_dir_cleanup_globs,
            );
            summary.app.merge(conservative_app);
        }

        warnings.extend(summary.all_warnings());

        let cache_dirs = merged_storage_paths
            .iter()
            .filter(|entry| entry.category.is_regenerable())
            .map(|entry| entry.path.clone())
            .collect();
        let data_dirs = merged_storage_paths
            .iter()
            .filter(|entry| entry.category.is_user_data_tier())
            .map(|entry| entry.path.clone())
            .collect();

        Ok(UninstallSizeBreakdown {
            app_bytes: summary.app.bytes,
            cache_bytes: summary.regenerable_bytes(),
            data_bytes: summary.user_data_bytes(),
            app_dir,
            cache_dirs,
            data_dirs,
            category_bytes: summary.category_bytes_map(),
            skipped_entries: summary.skipped_entries(),
            warnings,
        })
    }

    pub fn resolve_components(
        &self,
        manifest: &InstallerManifest,
        requested: &[String],
    ) -> Result<Vec<String>> {
        let comp_map: HashMap<&str, &ComponentSpec> = manifest
            .components
            .iter()
            .map(|c| (c.id.as_str(), c))
            .collect();

        let mut selected: HashSet<&str> = HashSet::with_capacity(manifest.components.len());
        let mut queue: Vec<&str> = Vec::with_capacity(manifest.components.len());

        for comp in &manifest.components {
            if comp.required && selected.insert(comp.id.as_str()) {
                queue.push(comp.id.as_str());
            }
        }

        if requested.is_empty() {
            for comp in &manifest.components {
                if comp.default_selected && selected.insert(comp.id.as_str()) {
                    queue.push(comp.id.as_str());
                }
            }
        } else {
            for id in requested {
                let Some(spec) = comp_map.get(id.as_str()) else {
                    return Err(InstallerError::ComponentNotFound(id.clone()));
                };
                if selected.insert(spec.id.as_str()) {
                    queue.push(spec.id.as_str());
                }
            }
        }

        let mut cursor = 0;
        while cursor < queue.len() {
            let current_id = queue[cursor];
            cursor += 1;
            if let Some(spec) = comp_map.get(current_id) {
                for dep in &spec.depends_on {
                    let Some(dep_spec) = comp_map.get(dep.as_str()) else {
                        return Err(InstallerError::ComponentNotFound(dep.clone()));
                    };
                    if selected.insert(dep_spec.id.as_str()) {
                        queue.push(dep_spec.id.as_str());
                    }
                }
            }
        }

        let ordered = manifest
            .components
            .iter()
            .filter(|c| selected.contains(c.id.as_str()))
            .map(|c| c.id.clone())
            .collect();

        Ok(ordered)
    }

    pub fn execute(
        &self,
        request: InstallRequest,
        payload: Option<&dyn PayloadSource>,
        progress: &dyn ProgressSink,
        cancel: &CancellationToken,
    ) -> Result<InstallOutcome> {
        request.manifest.validate()?;
        cancel.check()?;

        if request.action == InstallAction::Uninstall {
            return self.execute_uninstall(&request, progress, cancel);
        }

        let payload = payload.ok_or(InstallerError::MissingPayload)?;
        self.execute_install_like(&request, payload, progress, cancel)
    }

    fn execute_install_like(
        &self,
        request: &InstallRequest,
        payload: &dyn PayloadSource,
        progress: &dyn ProgressSink,
        cancel: &CancellationToken,
    ) -> Result<InstallOutcome> {
        let manifest = &request.manifest;
        progress.on_progress(InstallProgress::new(
            InstallStage::Preflight,
            5,
            "Running preflight checks",
            None,
        ));
        cancel.check()?;

        validate_scope_policy(manifest.install.scope, request.scope)?;
        self.check_elevation(
            request.scope,
            request.allow_elevation,
            &request.elevation_args,
        )?;

        let install_dir =
            self.resolve_install_dir(manifest, request.scope, request.install_dir.as_deref());
        self.enforce_install_dir_safety(&install_dir)?;
        let existing = self.detect_existing_install(manifest, request.scope, Some(&install_dir))?;
        let existing_receipt = match (&request.action, existing) {
            (InstallAction::Install, ExistingInstallState::SameVersion { version, receipt }) => {
                if !request.force {
                    return Err(InstallerError::AlreadyInstalled {
                        current: version.to_string(),
                        requested: manifest.app.version.clone(),
                    });
                }
                Some(*receipt)
            }
            (
                InstallAction::Install | InstallAction::Upgrade,
                ExistingInstallState::DowngradeDetected {
                    current,
                    target,
                    receipt,
                },
            ) => {
                if !request.allow_downgrade && !request.force {
                    return Err(InstallerError::DowngradeBlocked {
                        current: current.to_string(),
                        requested: target.to_string(),
                    });
                }
                Some(*receipt)
            }
            (InstallAction::Repair | InstallAction::Modify, ExistingInstallState::NotInstalled) => {
                if !request.force {
                    return Err(InstallerError::NotInstalled(install_dir));
                }
                None
            }
            (_, ExistingInstallState::NotInstalled) => None,
            (
                _,
                ExistingInstallState::UpgradeAvailable { receipt, .. }
                | ExistingInstallState::SameVersion { receipt, .. }
                | ExistingInstallState::DowngradeDetected { receipt, .. },
            ) => Some(*receipt),
        };

        self.check_running_processes(
            manifest,
            request.force,
            request.close_running_processes,
            progress,
        )?;

        let resolved_components =
            self.resolve_components(manifest, &request.selected_components)?;
        let selected_set: HashSet<&str> = resolved_components.iter().map(String::as_str).collect();
        let components_size: u64 = manifest
            .components
            .iter()
            .filter(|c| selected_set.contains(c.id.as_str()))
            .map(|c| c.size_bytes)
            .fold(0u64, u64::saturating_add);
        let stub_bytes = if manifest.install.register_uninstaller {
            payload.stub_size_bytes().unwrap_or_else(|| {
                self.sys
                    .current_executable()
                    .ok()
                    .map_or(0, |exe| self.sys.scan_size_report(&exe, &[]).bytes)
            })
        } else {
            0
        };
        let estimated_payload_bytes = components_size.saturating_add(stub_bytes);
        let required_bytes = manifest
            .install
            .min_disk_space_bytes
            .max(estimated_payload_bytes);
        let available_bytes = self.sys.available_disk_space(&install_dir)?;
        if available_bytes < required_bytes {
            return Err(InstallerError::InsufficientDiskSpace {
                required: required_bytes,
                available: available_bytes,
            });
        }

        progress.on_progress(InstallProgress::new(
            InstallStage::VerifyingPayload,
            15,
            "Verifying payload integrity",
            None,
        ));
        cancel.check()?;
        payload.verify_integrity()?;

        if request.dry_run {
            progress.on_progress(InstallProgress::new(
                InstallStage::Completed,
                100,
                "Dry run completed",
                Some(install_dir.display().to_string()),
            ));
            return Ok(InstallOutcome {
                action: request.action,
                install_dir,
                scope: request.scope,
                dry_run: true,
                installed_components: resolved_components,
                installed_files: Vec::new(),
                removed_files: Vec::new(),
                receipt: None,
                warnings: Vec::new(),
            });
        }

        let journal = TransactionJournal::new();
        let backup_root = install_dir.join(BACKUP_DIR_NAME);
        let tx_result = self.run_install_transaction(
            request,
            payload,
            &install_dir,
            &backup_root,
            &resolved_components,
            existing_receipt.as_ref(),
            &journal,
            progress,
            cancel,
        );

        match tx_result {
            Ok(mut outcome) => {
                journal.cleanup_backups(self.sys);
                if self.sys.is_dir(&backup_root)
                    && let Err(err) = self.sys.remove_dir_all(&backup_root)
                {
                    outcome.warnings.push(format!(
                        "failed to clean up backup directory '{}': {err}",
                        backup_root.display()
                    ));
                }
                progress.on_progress(InstallProgress::new(
                    InstallStage::Completed,
                    100,
                    "Installation completed",
                    Some(install_dir.display().to_string()),
                ));
                Ok(outcome)
            }
            Err(err) => {
                progress.on_progress(InstallProgress::new(
                    InstallStage::RollingBack,
                    0,
                    "Rolling back changes",
                    Some(err.to_string()),
                ));
                let rollback_ctx = StepContext {
                    manifest,
                    action: request.action,
                    scope: request.scope,
                    install_dir: &install_dir,
                    sys: self.sys,
                    progress,
                    cancel,
                };
                let _diagnostics =
                    journal.rollback_with_steps(self.sys, &self.custom_steps, Some(&rollback_ctx));
                if self.sys.is_dir(&backup_root)
                    && let Err(cleanup_err) = self.sys.remove_dir_all(&backup_root)
                {
                    progress.on_progress(InstallProgress::new(
                        InstallStage::RollingBack,
                        0,
                        format!(
                            "Failed to clean temporary rollback backup '{}': {cleanup_err}",
                            backup_root.display()
                        ),
                        None,
                    ));
                }
                Err(err)
            }
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal transaction orchestration requires passing context, journal, and progress handles"
    )]
    fn run_install_transaction(
        &self,
        request: &InstallRequest,
        payload: &dyn PayloadSource,
        install_dir: &Path,
        backup_root: &Path,
        resolved_components: &[String],
        existing_receipt: Option<&InstallReceipt>,
        journal: &TransactionJournal,
        progress: &dyn ProgressSink,
        cancel: &CancellationToken,
    ) -> Result<InstallOutcome> {
        let manifest = &request.manifest;
        let var_ctx = VarContext::from_manifest(manifest, Some(install_dir.to_path_buf()));
        let selected_set: HashSet<&str> = resolved_components.iter().map(String::as_str).collect();
        let mut warnings = Vec::new();
        let mut removed_files = Vec::new();

        if let Some(warning) = self
            .sys
            .check_cross_account_elevation_warning(request.scope)
        {
            warnings.push(warning);
        }

        if !manifest.hooks.pre_install.is_empty() {
            progress.on_progress(InstallProgress::new(
                InstallStage::RunningPreHooks,
                20,
                "Running pre-install hooks",
                None,
            ));
            self.run_hooks(&manifest.hooks.pre_install, &var_ctx, cancel, &mut warnings)?;
        }

        cancel.check()?;

        let owns_install_dir = if let Some(old_receipt) = existing_receipt {
            old_receipt.owns_install_dir
        } else if !self.sys.path_exists(install_dir) {
            true
        } else if self.sys.is_dir(install_dir) {
            self.sys
                .list_dir_entries(install_dir)
                .map(|entries| entries.is_empty())
                .unwrap_or(false)
        } else {
            false
        };

        if !self.sys.path_exists(install_dir) {
            self.sys.create_dir_all(install_dir)?;
            journal.record(JournalEntry::CreatedDir(install_dir.to_path_buf()));
        }

        self.run_custom_steps(
            CustomStepPhase::PreExtract,
            request,
            install_dir,
            Some(journal),
            progress,
            cancel,
        )?;

        let mut backed_up_originals: HashSet<PathBuf> = HashSet::new();
        let mut backup_index: usize = 0;
        if let Some(old_receipt) = existing_receipt {
            progress.on_progress(InstallProgress::new(
                InstallStage::BackingUp,
                25,
                "Backing up existing installation",
                None,
            ));
            self.sys.create_dir_all(backup_root)?;

            let mut files_to_backup = old_receipt.installed_files.clone();
            let old_receipt_path = InstallReceipt::receipt_path(install_dir);
            if self.sys.path_exists(&old_receipt_path) {
                files_to_backup.push(old_receipt_path);
            }

            for original in files_to_backup {
                cancel.check()?;
                if self.sys.path_exists(&original) && !self.sys.is_dir(&original) {
                    let backup_path = backup_root.join(format!("file_{backup_index}.bak"));
                    backup_index += 1;
                    self.sys.copy_file(&original, &backup_path)?;
                    journal.record(JournalEntry::BackedUpFile {
                        original: original.clone(),
                        backup: backup_path,
                    });
                    backed_up_originals.insert(original);
                }
            }

            if matches!(
                request.action,
                InstallAction::Upgrade | InstallAction::Modify
            ) {
                for old_file in &old_receipt.installed_files {
                    cancel.check()?;
                    if self.sys.path_exists(old_file) && !self.sys.is_dir(old_file) {
                        self.sys.remove_file(old_file)?;
                        removed_files.push(old_file.clone());
                    }
                }
            }
        }

        let comp_map: HashMap<&str, &ComponentSpec> = manifest
            .components
            .iter()
            .map(|c| (c.id.as_str(), c))
            .collect();
        let total_extract_bytes: u64 = resolved_components
            .iter()
            .filter_map(|comp_id| comp_map.get(comp_id.as_str()))
            .map(|spec| spec.size_bytes)
            .fold(0u64, u64::saturating_add);
        let extract_started = Instant::now();
        let mut telemetry = ProgressTelemetry::new(total_extract_bytes);

        progress.on_progress(
            telemetry.enrich(
                InstallProgress::new(
                    InstallStage::Extracting,
                    35,
                    "Extracting component files",
                    None,
                )
                .with_stage_percent(0),
            ),
        );
        let mut installed_files: Vec<PathBuf> = Vec::new();
        let mut installed_files_seen: HashSet<PathBuf> = HashSet::new();
        let mut recorded_created_dirs: HashSet<PathBuf> = HashSet::new();
        let total_components = resolved_components.len().max(1);

        for (idx, comp_id) in resolved_components.iter().enumerate() {
            cancel.check()?;
            let Some(spec) = comp_map.get(comp_id.as_str()).copied() else {
                return Err(InstallerError::ComponentNotFound(comp_id.clone()));
            };

            let (preview_files, preview_dirs) =
                payload.preview_component_entries(&spec.id, &spec.payload_prefix)?;
            for rel_dir in preview_dirs {
                let full_dir = install_dir.join(&rel_dir);
                if !self.sys.path_exists(&full_dir)
                    && recorded_created_dirs.insert(full_dir.clone())
                {
                    journal.record(JournalEntry::CreatedDir(full_dir));
                }
            }
            for rel_file in preview_files {
                cancel.check()?;
                let full_file = install_dir.join(&rel_file);
                if self.sys.path_exists(&full_file)
                    && !self.sys.is_dir(&full_file)
                    && !backed_up_originals.contains(&full_file)
                {
                    if !self.sys.is_dir(backup_root) {
                        self.sys.create_dir_all(backup_root)?;
                    }
                    let backup_path = backup_root.join(format!("file_{backup_index}.bak"));
                    backup_index += 1;
                    self.sys.copy_file(&full_file, &backup_path)?;
                    journal.record(JournalEntry::BackedUpFile {
                        original: full_file.clone(),
                        backup: backup_path,
                    });
                    backed_up_originals.insert(full_file);
                }
            }

            let component_stage_percent =
                u8::try_from((idx * 100) / total_components).unwrap_or(100);
            let component_extract_msg = format!("Extracted component {comp_id}");
            let mut on_file = |file_path: &Path, bytes: u64| -> Result<()> {
                let owned = file_path.to_path_buf();
                if !backed_up_originals.contains(&owned) {
                    journal.record(JournalEntry::CreatedFile(owned.clone()));
                }
                cancel.check()?;
                let elapsed_ms =
                    u64::try_from(extract_started.elapsed().as_millis()).unwrap_or(u64::MAX);
                telemetry.record_bytes(bytes, elapsed_ms);
                let sub_percent = telemetry.stage_percent().unwrap_or(component_stage_percent);
                let overall_percent = 35u8.saturating_add(
                    u8::try_from((u16::from(sub_percent) * 35) / 100).unwrap_or(35),
                );
                progress.on_progress(
                    telemetry.enrich(
                        InstallProgress::new(
                            InstallStage::Extracting,
                            overall_percent,
                            component_extract_msg.as_str(),
                            Some(owned.display().to_string()),
                        )
                        .with_stage_percent(sub_percent),
                    ),
                );
                Ok(())
            };

            let extracted = payload.extract_component(
                &spec.id,
                &spec.payload_prefix,
                install_dir,
                cancel,
                &mut on_file,
            )?;

            for path in extracted {
                if installed_files_seen.insert(path.clone()) {
                    installed_files.push(path);
                }
            }
        }

        let installed_set: HashSet<&PathBuf> = installed_files.iter().collect();
        removed_files.retain(|path| !installed_set.contains(path));

        let preserve_existing_integrations = existing_receipt.is_some()
            && matches!(
                request.action,
                InstallAction::Upgrade | InstallAction::Repair | InstallAction::Modify
            );
        let existing_shortcuts: HashSet<PathBuf> = existing_receipt
            .map(|r| r.shortcuts.iter().cloned().collect())
            .unwrap_or_default();
        let existing_assocs: HashSet<(String, String)> = existing_receipt
            .map(|r| {
                r.file_associations
                    .iter()
                    .map(|a| (a.extension.clone(), a.prog_id.clone()))
                    .collect()
            })
            .unwrap_or_default();

        self.run_custom_steps(
            CustomStepPhase::PostExtract,
            request,
            install_dir,
            Some(journal),
            progress,
            cancel,
        )?;

        let mut created_shortcuts: Vec<PathBuf> = Vec::new();
        let mut shortcut_locations_offered: Vec<ShortcutLocation> = Vec::new();
        for spec in &manifest.shortcuts {
            if component_is_active(&spec.component, &selected_set)
                && !shortcut_locations_offered.contains(&spec.location)
            {
                shortcut_locations_offered.push(spec.location);
            }
        }
        let mut shortcuts_changed = false;
        let any_shortcut_requested =
            request.create_start_menu_shortcuts || request.create_desktop_shortcuts;
        let has_required_active_shortcut = manifest
            .shortcuts
            .iter()
            .any(|spec| !spec.optional && component_is_active(&spec.component, &selected_set));
        let has_existing_shortcuts = existing_receipt.is_some_and(|r| !r.shortcuts.is_empty());
        if any_shortcut_requested
            || has_required_active_shortcut
            || (matches!(
                request.action,
                InstallAction::Upgrade | InstallAction::Modify
            ) && has_existing_shortcuts)
        {
            progress.on_progress(InstallProgress::new(
                InstallStage::CreatingShortcuts,
                75,
                "Creating shortcuts",
                None,
            ));

            let mut backed_up_shortcuts: Vec<PathBuf> = Vec::new();
            if preserve_existing_integrations && let Some(old_receipt) = existing_receipt {
                for old_shortcut in &old_receipt.shortcuts {
                    cancel.check()?;
                    if self.sys.path_exists(old_shortcut) && !self.sys.is_dir(old_shortcut) {
                        if !self.sys.is_dir(backup_root) {
                            self.sys.create_dir_all(backup_root)?;
                        }
                        let backup_path = backup_root.join(format!("shortcut_{backup_index}.bak"));
                        backup_index += 1;
                        self.sys.copy_file(old_shortcut, &backup_path)?;
                        journal.record(JournalEntry::BackedUpFile {
                            original: old_shortcut.clone(),
                            backup: backup_path,
                        });
                        backed_up_shortcuts.push(old_shortcut.clone());
                    }
                }
            }

            for spec in &manifest.shortcuts {
                cancel.check()?;
                if !component_is_active(&spec.component, &selected_set) {
                    continue;
                }
                let enabled_for_location = if spec.location.is_desktop() {
                    request.create_desktop_shortcuts
                } else {
                    request.create_start_menu_shortcuts
                };
                if spec.optional && !enabled_for_location {
                    continue;
                }
                let target_path = install_dir.join(&spec.target);
                let icon_path = spec
                    .icon
                    .as_deref()
                    .or(manifest.app.icon.as_deref())
                    .map(|rel| install_dir.join(rel));
                let working_dir = match &spec.working_dir {
                    Some(template) => {
                        let expanded = expand_path(template, &var_ctx, self.sys);
                        if is_cross_platform_absolute(&expanded) {
                            expanded
                        } else {
                            install_dir.join(expanded)
                        }
                    }
                    None => install_dir.to_path_buf(),
                };
                let arguments = spec
                    .arguments
                    .as_ref()
                    .map(|args| expand_template(args, &var_ctx, self.sys));
                let app_user_model_id = Some(
                    spec.app_user_model_id
                        .clone()
                        .unwrap_or_else(|| derive_default_aumid(&manifest.app.id)),
                );
                let req = ShortcutRequest {
                    app_id: manifest.app.id.clone(),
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
                    scope: request.scope,
                    program_folder: Some(manifest.app.name.clone()),
                };
                let shortcut_paths = self.sys.create_shortcuts(&req)?;
                for shortcut_path in shortcut_paths {
                    shortcuts_changed = true;
                    let already_backed_up = backed_up_shortcuts
                        .iter()
                        .any(|old| paths_equivalent_case_insensitive(old, &shortcut_path));
                    let was_existing = preserve_existing_integrations
                        && existing_shortcuts
                            .iter()
                            .any(|old| paths_equivalent_case_insensitive(old, &shortcut_path));
                    if !already_backed_up && !was_existing {
                        journal.record(JournalEntry::CreatedShortcut(shortcut_path.clone()));
                    }
                    if !created_shortcuts
                        .iter()
                        .any(|cur| paths_equivalent_case_insensitive(cur, &shortcut_path))
                    {
                        created_shortcuts.push(shortcut_path);
                    }
                }
            }

            if matches!(
                request.action,
                InstallAction::Upgrade | InstallAction::Modify
            ) && let Some(old_receipt) = existing_receipt
            {
                for old_shortcut in &old_receipt.shortcuts {
                    cancel.check()?;
                    let still_active = created_shortcuts
                        .iter()
                        .any(|cur| paths_equivalent_case_insensitive(cur, old_shortcut));
                    if still_active {
                        continue;
                    }
                    if self.sys.path_exists(old_shortcut) && !self.sys.is_dir(old_shortcut) {
                        let already_backed_up = backed_up_shortcuts
                            .iter()
                            .any(|b| paths_equivalent_case_insensitive(b, old_shortcut));
                        if !already_backed_up {
                            if !self.sys.is_dir(backup_root) {
                                self.sys.create_dir_all(backup_root)?;
                            }
                            let backup_path =
                                backup_root.join(format!("shortcut_{backup_index}.bak"));
                            backup_index += 1;
                            self.sys.copy_file(old_shortcut, &backup_path)?;
                            journal.record(JournalEntry::BackedUpFile {
                                original: old_shortcut.clone(),
                                backup: backup_path,
                            });
                            backed_up_shortcuts.push(old_shortcut.clone());
                        }
                        self.sys.remove_shortcut(old_shortcut)?;
                        shortcuts_changed = true;
                        if let Some(parent) = old_shortcut.parent()
                            && is_start_menu_app_subfolder(parent, old_receipt.scope, self.sys)
                            && is_safe_cleanup_path(parent, self.sys)
                            && !is_shared_namespace_path(parent)
                            && self.sys.is_dir(parent)
                            && self
                                .sys
                                .list_dir_entries(parent)
                                .is_ok_and(|entries| entries.is_empty())
                        {
                            let _ = self.sys.remove_dir(parent);
                        }
                    }
                }
            }
        }

        let mut added_path_entries: Vec<PathBuf> = Vec::new();
        let mut env_changed = false;
        if request.add_to_path {
            progress.on_progress(InstallProgress::new(
                InstallStage::UpdatingPath,
                80,
                "Updating PATH environment",
                None,
            ));
            for entry in &manifest.path_entries {
                cancel.check()?;
                if !component_is_active(&entry.component, &selected_set) {
                    continue;
                }
                let dir = if entry.relative_dir.is_empty() || entry.relative_dir == "." {
                    install_dir.to_path_buf()
                } else {
                    install_dir.join(&entry.relative_dir)
                };
                let added = self.sys.add_to_path(&dir, request.scope)?;
                if added {
                    journal.record(JournalEntry::AddedToPath {
                        dir: dir.clone(),
                        scope: request.scope,
                    });
                    env_changed = true;
                }
                added_path_entries.push(dir);
            }
        }

        let mut registered_assocs: Vec<ReceiptFileAssociation> = Vec::new();
        if !manifest.file_associations.is_empty() {
            progress.on_progress(InstallProgress::new(
                InstallStage::RegisteringFileAssociations,
                84,
                "Registering file associations",
                None,
            ));
            let exe_path = install_dir.join(&manifest.app.executable);
            for assoc in &manifest.file_associations {
                cancel.check()?;
                if !component_is_active(&assoc.component, &selected_set) {
                    continue;
                }
                let args = assoc.command_args.as_deref().unwrap_or("\"%1\"");
                let expanded_args = expand_template(args, &var_ctx, self.sys);
                let command = format!("{} {expanded_args}", quote_command_path(&exe_path));
                let icon_path = assoc.icon.as_ref().map(|rel| install_dir.join(rel));
                let req = FileAssociationRequest {
                    extension: assoc.extension.clone(),
                    prog_id: assoc.prog_id.clone(),
                    description: assoc.description.clone(),
                    command,
                    icon: icon_path,
                    scope: request.scope,
                };
                self.sys.register_file_association(&req)?;
                if !(preserve_existing_integrations
                    && existing_assocs.contains(&(assoc.extension.clone(), assoc.prog_id.clone())))
                {
                    journal.record(JournalEntry::RegisteredFileAssociation {
                        extension: assoc.extension.clone(),
                        prog_id: assoc.prog_id.clone(),
                        scope: request.scope,
                    });
                }
                registered_assocs.push(ReceiptFileAssociation {
                    extension: assoc.extension.clone(),
                    prog_id: assoc.prog_id.clone(),
                });
                env_changed = true;
            }
        }

        let mut written_registry: Vec<ReceiptRegistryEntry> = Vec::new();
        let mut created_registry_keys: Vec<ReceiptCreatedRegistryKey> = existing_receipt
            .map(|r| r.created_registry_keys.clone())
            .unwrap_or_default();
        let mut recorded_reg_keys: HashSet<(crate::manifest::RegistryHive, String)> =
            created_registry_keys
                .iter()
                .map(|k| (k.hive, normalize_registry_subkey_key(&k.subkey)))
                .collect();
        if !manifest.registry_entries.is_empty() {
            progress.on_progress(InstallProgress::new(
                InstallStage::WritingRegistry,
                88,
                "Writing registry entries",
                None,
            ));
            for reg in &manifest.registry_entries {
                cancel.check()?;
                if !component_is_active(&reg.component, &selected_set) {
                    continue;
                }
                let resolved_hive = reg.hive.resolve(request.scope);
                let subkey = expand_template(&reg.subkey, &var_ctx, self.sys);
                for ancestor in collect_registry_subkey_chain(&subkey) {
                    if is_protected_registry_key(&ancestor) {
                        continue;
                    }
                    let key_id = (resolved_hive, normalize_registry_subkey_key(&ancestor));
                    if recorded_reg_keys.contains(&key_id) {
                        continue;
                    }
                    if !self
                        .sys
                        .registry_key_exists(resolved_hive, request.scope, &ancestor)?
                    {
                        recorded_reg_keys.insert(key_id);
                        created_registry_keys.push(ReceiptCreatedRegistryKey {
                            hive: resolved_hive,
                            subkey: ancestor,
                        });
                    }
                }
                let previous = self.sys.read_registry(
                    resolved_hive,
                    request.scope,
                    &subkey,
                    &reg.value_name,
                )?;
                let expanded_value = match &reg.value {
                    crate::manifest::RegistryValue::String(s) => {
                        crate::manifest::RegistryValue::String(expand_template(
                            s, &var_ctx, self.sys,
                        ))
                    }
                    crate::manifest::RegistryValue::ExpandString(s) => {
                        crate::manifest::RegistryValue::ExpandString(expand_template(
                            s, &var_ctx, self.sys,
                        ))
                    }
                    crate::manifest::RegistryValue::Dword(v) => {
                        crate::manifest::RegistryValue::Dword(*v)
                    }
                };
                self.sys.write_registry(
                    resolved_hive,
                    request.scope,
                    &subkey,
                    &reg.value_name,
                    &expanded_value,
                )?;
                journal.record(JournalEntry::RegistryValueChanged {
                    hive: resolved_hive,
                    scope: request.scope,
                    subkey: subkey.clone(),
                    value_name: reg.value_name.clone(),
                    previous,
                });
                written_registry.push(ReceiptRegistryEntry {
                    hive: resolved_hive,
                    subkey,
                    value_name: reg.value_name.clone(),
                });
            }
        }

        let (expanded_storage_paths, storage_warnings) =
            resolve_storage_paths(&manifest.storage_paths, &var_ctx, self.sys);
        warnings.extend(storage_warnings);

        let expanded_pointer_file = manifest
            .install
            .storage_pointer_file
            .as_deref()
            .and_then(|tpl| {
                let expanded = expand_path(tpl.trim(), &var_ctx, self.sys);
                let unexpanded = find_all_unexpanded_placeholders(&expanded.to_string_lossy());
                if !unexpanded.is_empty() {
                    warnings.push(format!(
                        "ignored storage_pointer_file '{tpl}' due to unexpanded environment variable(s): {}",
                        unexpanded.join(", ")
                    ));
                    None
                } else {
                    Some(expanded)
                }
            });

        let mut arp_registered = false;
        let mut uninstaller_path: Option<PathBuf> = None;
        if manifest.install.register_uninstaller {
            progress.on_progress(InstallProgress::new(
                InstallStage::RegisteringUninstaller,
                92,
                "Registering uninstaller",
                None,
            ));
            cancel.check()?;
            let target_uninstaller = install_dir.join(uninstaller_filename_for(manifest));
            if let Ok(current_exe) = self.sys.current_executable()
                && current_exe != target_uninstaller
                && self.sys.path_exists(&current_exe)
            {
                if self.sys.path_exists(&target_uninstaller)
                    && !backed_up_originals.contains(&target_uninstaller)
                {
                    if !self.sys.is_dir(backup_root) {
                        self.sys.create_dir_all(backup_root)?;
                    }
                    let backup_path = backup_root.join("uninstaller.bak");
                    self.sys.copy_file(&target_uninstaller, &backup_path)?;
                    journal.record(JournalEntry::BackedUpFile {
                        original: target_uninstaller.clone(),
                        backup: backup_path,
                    });
                    backed_up_originals.insert(target_uninstaller.clone());
                } else if !backed_up_originals.contains(&target_uninstaller) {
                    journal.record(JournalEntry::CreatedFile(target_uninstaller.clone()));
                }
                if let Some(stub_len) = payload.stub_size_bytes()
                    && stub_len > 0
                    && self.sys.scan_size_report(&current_exe, &[]).bytes > stub_len
                {
                    self.sys
                        .copy_file_prefix(&current_exe, &target_uninstaller, stub_len)?;
                } else {
                    self.sys.copy_file(&current_exe, &target_uninstaller)?;
                }
            }

            let declared_bytes = total_extract_bytes;
            let merged_arp_storage = if let Some(ptr_path) = &expanded_pointer_file {
                let loaded = load_storage_pointer_file(self.sys, ptr_path, &var_ctx);
                warnings.extend(loaded.warnings);
                merge_storage_paths(&expanded_storage_paths, &loaded.paths)
            } else {
                expanded_storage_paths.clone()
            };
            let mut arp_budget = PathOwnershipBudget::new();
            arp_budget.add_path(install_dir, OwnershipBucket::App);
            if self.sys.is_dir(backup_root) {
                arp_budget.add_excluded(backup_root);
            }
            arp_budget.add_storage_paths(&merged_arp_storage);
            let arp_summary = arp_budget.compute(self.sys);
            warnings.extend(arp_summary.all_warnings());
            let estimated_size_kb = arp_summary.total_bytes().max(declared_bytes).div_ceil(1024);

            let uninstall_cmd = format!(
                "{} --uninstall --dir {}",
                quote_command_path(&target_uninstaller),
                quote_command_path(install_dir)
            );
            let quiet_uninstall_cmd = format!("{uninstall_cmd} --silent");
            let display_icon = manifest
                .app
                .icon
                .as_ref()
                .map(|rel| install_dir.join(rel))
                .or_else(|| Some(install_dir.join(&manifest.app.executable)));

            let arp_entry = ArpEntry {
                app_id: manifest.app.id.clone(),
                display_name: manifest.app.name.clone(),
                display_version: manifest.app.version.clone(),
                publisher: manifest.app.publisher.clone(),
                install_location: install_dir.to_path_buf(),
                uninstall_string: uninstall_cmd,
                quiet_uninstall_string: Some(quiet_uninstall_cmd),
                display_icon: display_icon.clone(),
                url_info_about: manifest.app.homepage.clone(),
                help_link: manifest.app.support_url.clone(),
                estimated_size_kb,
                scope: request.scope,
            };
            self.sys.register_arp(&arp_entry)?;
            if preserve_existing_integrations
                && let Some(old_receipt) = existing_receipt
                && old_receipt.arp_registered
                && old_receipt.app_id == manifest.app.id
                && old_receipt.scope == request.scope
            {
                let old_uninstaller = old_receipt.uninstaller_path.clone().unwrap_or_else(|| {
                    old_receipt
                        .install_dir
                        .join(uninstaller_filename_for(manifest))
                });
                let old_uninstall_cmd = format!(
                    "{} --uninstall --dir {}",
                    quote_command_path(&old_uninstaller),
                    quote_command_path(&old_receipt.install_dir)
                );
                let old_quiet_cmd = format!("{old_uninstall_cmd} --silent");
                let previous_arp = ArpEntry {
                    app_id: old_receipt.app_id.clone(),
                    display_name: old_receipt.app_name.clone(),
                    display_version: old_receipt.version.clone(),
                    publisher: manifest.app.publisher.clone(),
                    install_location: old_receipt.install_dir.clone(),
                    uninstall_string: old_uninstall_cmd,
                    quiet_uninstall_string: Some(old_quiet_cmd),
                    display_icon,
                    url_info_about: manifest.app.homepage.clone(),
                    help_link: manifest.app.support_url.clone(),
                    estimated_size_kb,
                    scope: old_receipt.scope,
                };
                journal.record(JournalEntry::ReplacedArp(Box::new(previous_arp)));
            } else {
                journal.record(JournalEntry::RegisteredArp {
                    app_id: manifest.app.id.clone(),
                    scope: request.scope,
                });
            }
            arp_registered = true;
            uninstaller_path = Some(target_uninstaller);
        }

        progress.on_progress(InstallProgress::new(
            InstallStage::WritingReceipt,
            95,
            "Writing install receipt",
            None,
        ));
        cancel.check()?;
        let manifest_snapshot = ReceiptManifestSnapshot {
            publisher: manifest.app.publisher.clone(),
            executable: manifest.app.executable.clone(),
            running_processes: manifest.install.running_processes.clone(),
            hooks: manifest.hooks.clone(),
            storage_paths: expanded_storage_paths.clone(),
            storage_pointer_file: expanded_pointer_file.clone(),
            install_dir_cleanup_globs: manifest.install.install_dir_cleanup_globs.clone(),
            icon: manifest.app.icon.clone(),
            artifacts_protocol_version: Some(crate::receipt::ARTIFACTS_PROTOCOL_VERSION),
            shortcuts: Some(manifest.shortcuts.clone()),
            path_entries: Some(manifest.path_entries.clone()),
            file_associations: Some(manifest.file_associations.clone()),
        };
        let receipt = InstallReceipt {
            schema_version: crate::manifest::CURRENT_SCHEMA_VERSION,
            app_id: manifest.app.id.clone(),
            app_name: manifest.app.name.clone(),
            version: manifest.app.version.clone(),
            scope: request.scope,
            install_dir: install_dir.to_path_buf(),
            installed_components: resolved_components.to_vec(),
            installed_files: installed_files.clone(),
            shortcuts: created_shortcuts,
            shortcut_locations_offered,
            path_entries: added_path_entries,
            file_associations: registered_assocs,
            registry_entries: written_registry,
            created_registry_keys,
            arp_registered,
            uninstaller_path,
            owns_install_dir,
            storage_paths: expanded_storage_paths,
            storage_pointer_file: expanded_pointer_file,
            install_dir_cleanup_globs: manifest.install.install_dir_cleanup_globs.clone(),
            manifest_snapshot: Some(manifest_snapshot),
        };
        let receipt_path = receipt.save_to_adapter(self.sys)?;
        if !backed_up_originals.contains(&receipt_path) {
            journal.record(JournalEntry::CreatedFile(receipt_path));
        }

        if !manifest.hooks.post_install.is_empty() {
            progress.on_progress(InstallProgress::new(
                InstallStage::RunningPostHooks,
                97,
                "Running post-install hooks",
                None,
            ));
            self.run_hooks(
                &manifest.hooks.post_install,
                &var_ctx,
                cancel,
                &mut warnings,
            )?;
        }

        if env_changed {
            self.sys.broadcast_environment_change()?;
        }
        if shortcuts_changed {
            self.sys.refresh_shortcut_cache(request.scope)?;
        }

        self.run_custom_steps(
            CustomStepPhase::PostRegister,
            request,
            install_dir,
            Some(journal),
            progress,
            cancel,
        )?;

        Ok(InstallOutcome {
            action: request.action,
            install_dir: install_dir.to_path_buf(),
            scope: request.scope,
            dry_run: false,
            installed_components: resolved_components.to_vec(),
            installed_files,
            removed_files,
            receipt: Some(receipt),
            warnings,
        })
    }

    fn execute_uninstall(
        &self,
        request: &InstallRequest,
        progress: &dyn ProgressSink,
        cancel: &CancellationToken,
    ) -> Result<InstallOutcome> {
        progress.on_progress(InstallProgress::new(
            InstallStage::Preflight,
            5,
            "Preparing uninstallation",
            None,
        ));
        cancel.check()?;

        let install_dir = self.resolve_install_dir(
            &request.manifest,
            request.scope,
            request.install_dir.as_deref(),
        );
        let Some(receipt) = InstallReceipt::load_from_adapter(self.sys, &install_dir)? else {
            return Err(InstallerError::NotInstalled(install_dir));
        };

        let effective_manifest = merge_manifest_with_receipt_snapshot(&request.manifest, &receipt);

        self.check_elevation(
            receipt.scope,
            request.allow_elevation,
            &request.elevation_args,
        )?;
        self.check_running_processes(
            &effective_manifest,
            request.force,
            request.close_running_processes,
            progress,
        )?;

        if request.dry_run {
            progress.on_progress(InstallProgress::new(
                InstallStage::Completed,
                100,
                "Dry run uninstall completed",
                Some(install_dir.display().to_string()),
            ));
            return Ok(InstallOutcome {
                action: InstallAction::Uninstall,
                install_dir,
                scope: receipt.scope,
                dry_run: true,
                installed_components: Vec::new(),
                installed_files: Vec::new(),
                removed_files: receipt.installed_files,
                receipt: None,
                warnings: Vec::new(),
            });
        }

        let var_ctx = VarContext::from_manifest(&effective_manifest, Some(install_dir.clone()));
        let mut warnings = Vec::new();
        let mut removed_files = Vec::new();

        if !effective_manifest.hooks.pre_uninstall.is_empty() {
            progress.on_progress(InstallProgress::new(
                InstallStage::RunningPreHooks,
                15,
                "Running pre-uninstall hooks",
                None,
            ));
            self.run_hooks(
                &effective_manifest.hooks.pre_uninstall,
                &var_ctx,
                cancel,
                &mut warnings,
            )?;
        }

        self.run_custom_steps(
            CustomStepPhase::PreUninstall,
            request,
            &install_dir,
            None,
            progress,
            cancel,
        )?;

        progress.on_progress(InstallProgress::new(
            InstallStage::Uninstalling,
            30,
            "Removing shortcuts, registrations, and files",
            None,
        ));
        cancel.check()?;

        let mut shortcuts_changed = false;
        let mut shortcut_parents: Vec<PathBuf> = Vec::new();
        for shortcut in &receipt.shortcuts {
            if self.sys.path_exists(shortcut) {
                match self.sys.remove_shortcut(shortcut) {
                    Ok(()) => shortcuts_changed = true,
                    Err(err) => warnings.push(format!(
                        "failed to remove shortcut '{}': {err}",
                        shortcut.display()
                    )),
                }
            }
            if let Some(parent) = shortcut.parent()
                && !parent.as_os_str().is_empty()
            {
                shortcut_parents.push(parent.to_path_buf());
            }
        }
        shortcut_parents.sort();
        shortcut_parents.dedup();
        for parent in shortcut_parents {
            if is_start_menu_app_subfolder(&parent, receipt.scope, self.sys)
                && is_safe_cleanup_path(&parent, self.sys)
                && !is_shared_namespace_path(&parent)
                && self.sys.is_dir(&parent)
            {
                match self.sys.list_dir_entries(&parent) {
                    Ok(entries) if entries.is_empty() => {
                        if let Err(err) = self.sys.remove_dir(&parent) {
                            warnings.push(format!(
                                "failed to prune empty Start Menu folder '{}': {err}",
                                parent.display()
                            ));
                        }
                    }
                    Ok(_) => {}
                    Err(err) => warnings.push(format!(
                        "failed to inspect Start Menu folder '{}': {err}",
                        parent.display()
                    )),
                }
            }
        }

        let mut env_changed = false;
        for dir in &receipt.path_entries {
            if self.sys.remove_from_path(dir, receipt.scope)? {
                env_changed = true;
            }
        }

        for assoc in &receipt.file_associations {
            self.sys.unregister_file_association(
                &assoc.extension,
                &assoc.prog_id,
                receipt.scope,
            )?;
            env_changed = true;
        }

        for reg in &receipt.registry_entries {
            if let Err(err) = self.sys.delete_registry_value(
                reg.hive,
                receipt.scope,
                &reg.subkey,
                &reg.value_name,
            ) {
                warnings.push(format!(
                    "failed to delete registry value '{}\\{}': {err}",
                    reg.subkey, reg.value_name
                ));
            }
        }
        let mut created_keys = receipt.created_registry_keys.clone();
        created_keys.sort_by(|a, b| {
            let depth_a = a
                .subkey
                .split(['\\', '/'])
                .filter(|s| !s.is_empty())
                .count();
            let depth_b = b
                .subkey
                .split(['\\', '/'])
                .filter(|s| !s.is_empty())
                .count();
            depth_b.cmp(&depth_a).then_with(|| a.subkey.cmp(&b.subkey))
        });
        let mut visited_reg_keys: HashSet<(crate::manifest::RegistryHive, String)> = HashSet::new();
        for key in created_keys {
            if is_protected_registry_key(&key.subkey) {
                continue;
            }
            let dedup_id = (key.hive, normalize_registry_subkey_key(&key.subkey));
            if !visited_reg_keys.insert(dedup_id) {
                continue;
            }
            if let Err(err) =
                self.sys
                    .delete_registry_key_if_empty(key.hive, receipt.scope, &key.subkey)
            {
                warnings.push(format!(
                    "failed to prune empty registry key '{}': {err}",
                    key.subkey
                ));
            }
        }

        if receipt.arp_registered {
            self.sys.unregister_arp(&receipt.app_id, receipt.scope)?;
        }
        let alt_scope = match receipt.scope {
            InstallScope::PerUser => InstallScope::PerMachine,
            InstallScope::PerMachine => InstallScope::PerUser,
        };
        match self.sys.find_installed_location(&receipt.app_id, alt_scope) {
            Ok(Some(alt_location))
                if paths_equivalent_case_insensitive(&alt_location, &install_dir) =>
            {
                if let Err(err) = self.sys.unregister_arp(&receipt.app_id, alt_scope) {
                    warnings.push(format!(
                        "failed to clean up stale cross-scope ARP entry ({alt_scope:?}) for '{}': {err}",
                        receipt.app_id
                    ));
                }
            }
            Ok(_) => {}
            Err(err) => warnings.push(format!(
                "failed to probe cross-scope ARP entry ({alt_scope:?}) for '{}': {err}",
                receipt.app_id
            )),
        }

        let merged_storage = if let Some(ptr_path) = &receipt.storage_pointer_file {
            let loaded = load_storage_pointer_file(self.sys, ptr_path, &var_ctx);
            warnings.extend(loaded.warnings);
            merge_storage_paths(&receipt.storage_paths, &loaded.paths)
        } else {
            receipt.storage_paths.clone()
        };
        let to_preserve = collect_preserved_storage_dirs(
            &merged_storage,
            request.remove_cache,
            request.remove_data,
            request.remove_categories.as_deref(),
        );

        for file_path in &receipt.installed_files {
            cancel.check()?;
            if !path_is_strict_descendant_ci(file_path, &install_dir) {
                warnings.push(format!(
                    "blocked unsafe removal of receipt file outside install directory '{}'",
                    file_path.display()
                ));
                continue;
            }
            if self.sys.path_exists(file_path)
                && remove_file_with_reboot_fallback(self.sys, file_path, &mut warnings)?
            {
                removed_files.push(file_path.clone());
            }
        }
        let receipt_path = InstallReceipt::receipt_path(&install_dir);
        if self.sys.path_exists(&receipt_path) {
            let _removed =
                remove_file_with_reboot_fallback(self.sys, &receipt_path, &mut warnings)?;
        }

        let mut cleanup_globs: Vec<String> = receipt.install_dir_cleanup_globs.clone();
        for glob in &effective_manifest.install.install_dir_cleanup_globs {
            if !cleanup_globs.iter().any(|g| g.eq_ignore_ascii_case(glob)) {
                cleanup_globs.push(glob.clone());
            }
        }
        if !cleanup_globs.is_empty() && self.sys.is_dir(&install_dir) {
            match self.sys.list_dir_entries(&install_dir) {
                Ok(entries) => {
                    for entry_path in entries {
                        cancel.check()?;
                        if receipt
                            .uninstaller_path
                            .as_ref()
                            .is_some_and(|u| paths_equivalent_case_insensitive(&entry_path, u))
                        {
                            continue;
                        }
                        if to_preserve
                            .iter()
                            .any(|p| crate::traits::path_is_within(&entry_path, p))
                        {
                            continue;
                        }
                        let Some(name) = entry_path.file_name().and_then(|n| n.to_str()) else {
                            continue;
                        };
                        let matched = cleanup_globs
                            .iter()
                            .any(|pat| is_scoped_match_glob(pat) && glob_matches(pat, name));
                        if !matched {
                            continue;
                        }
                        if self.sys.is_dir(&entry_path) {
                            remove_dir_all_with_reboot_fallback(
                                self.sys,
                                &entry_path,
                                cancel,
                                &mut warnings,
                            )?;
                        } else if remove_file_with_reboot_fallback(
                            self.sys,
                            &entry_path,
                            &mut warnings,
                        )? {
                            removed_files.push(entry_path);
                        }
                    }
                }
                Err(err) => warnings.push(format!(
                    "failed to list install directory '{}' for cleanup globs: {err}",
                    install_dir.display()
                )),
            }
        }

        remove_storage_paths(
            self.sys,
            &merged_storage,
            request.remove_cache,
            request.remove_data,
            request.remove_categories.as_deref(),
            cancel,
            &mut warnings,
        )?;

        let mut deferred_self_uninstaller: Option<PathBuf> = None;
        if let Some(uninstaller) = &receipt.uninstaller_path {
            if !path_is_strict_descendant_ci(uninstaller, &install_dir) {
                warnings.push(format!(
                    "blocked unsafe removal of uninstaller outside install directory '{}'",
                    uninstaller.display()
                ));
            } else if self.sys.path_exists(uninstaller) {
                let is_self_exe = self
                    .sys
                    .current_executable()
                    .ok()
                    .is_some_and(|cur| paths_equivalent_case_insensitive(uninstaller, &cur));
                if is_self_exe {
                    deferred_self_uninstaller = Some(uninstaller.clone());
                } else if remove_file_with_reboot_fallback(self.sys, uninstaller, &mut warnings)? {
                    removed_files.push(uninstaller.clone());
                }
            }
        }

        let mut preserve_in_install_dir = to_preserve.clone();
        if let Some(self_exe) = &deferred_self_uninstaller {
            preserve_in_install_dir.push(self_exe.clone());
        }

        if receipt.owns_install_dir {
            if is_safe_cleanup_path(&install_dir, self.sys)
                && !is_shared_namespace_path(&install_dir)
            {
                if self.sys.is_dir(&install_dir) {
                    remove_entries_preserving_nested(
                        self.sys,
                        &install_dir,
                        &preserve_in_install_dir,
                        cancel,
                        &mut warnings,
                    )?;
                }
            } else {
                warnings.push(format!(
                    "blocked unsafe recursive cleanup of install directory '{}'",
                    install_dir.display()
                ));
            }
        } else {
            let mut candidate_dirs: Vec<PathBuf> = Vec::new();
            for file_path in &receipt.installed_files {
                let mut cur = file_path.parent();
                while let Some(dir) = cur {
                    if !dir.starts_with(&install_dir) || dir == install_dir {
                        break;
                    }
                    candidate_dirs.push(dir.to_path_buf());
                    cur = dir.parent();
                }
            }
            candidate_dirs.sort_by(|a, b| {
                b.components()
                    .count()
                    .cmp(&a.components().count())
                    .then_with(|| a.cmp(b))
            });
            candidate_dirs.dedup();
            for dir in candidate_dirs {
                if self.sys.is_dir(&dir) {
                    match self.sys.list_dir_entries(&dir) {
                        Ok(entries) if entries.is_empty() => {
                            if let Err(err) = self.sys.remove_dir(&dir) {
                                warnings.push(format!(
                                    "failed to remove empty directory '{}': {err}",
                                    dir.display()
                                ));
                            }
                        }
                        Ok(_) => {}
                        Err(err) => warnings.push(format!(
                            "failed to inspect directory '{}': {err}",
                            dir.display()
                        )),
                    }
                }
            }
            if self.sys.is_dir(&install_dir)
                && let Ok(remaining) = self.sys.list_dir_entries(&install_dir)
            {
                let unmanaged: Vec<PathBuf> = remaining
                    .into_iter()
                    .filter(|p| {
                        !preserve_in_install_dir
                            .iter()
                            .any(|keep| crate::traits::path_is_within(p, keep))
                    })
                    .collect();
                if !unmanaged.is_empty() {
                    warnings.push(format!(
                        "retained {} unmanaged item(s) in shared install directory '{}' (owns_install_dir=false)",
                        unmanaged.len(),
                        install_dir.display()
                    ));
                }
            }
        }

        if deferred_self_uninstaller.is_none()
            && self.sys.is_dir(&install_dir)
            && is_safe_cleanup_path(&install_dir, self.sys)
            && !is_shared_namespace_path(&install_dir)
        {
            match self.sys.list_dir_entries(&install_dir) {
                Ok(entries) if entries.is_empty() => {
                    if let Err(err) = self.sys.remove_dir(&install_dir) {
                        warnings.push(format!(
                            "failed to remove empty install directory '{}': {err}",
                            install_dir.display()
                        ));
                    }
                }
                Ok(_) => {}
                Err(err) => warnings.push(format!(
                    "failed to inspect install directory '{}': {err}",
                    install_dir.display()
                )),
            }
        }

        if env_changed {
            self.sys.broadcast_environment_change()?;
        }
        if shortcuts_changed && let Err(err) = self.sys.refresh_shortcut_cache(receipt.scope) {
            warnings.push(format!("failed to refresh shortcut cache: {err}"));
        }

        if !effective_manifest.hooks.post_uninstall.is_empty() {
            progress.on_progress(InstallProgress::new(
                InstallStage::RunningPostHooks,
                90,
                "Running post-uninstall hooks",
                None,
            ));
            self.run_hooks(
                &effective_manifest.hooks.post_uninstall,
                &var_ctx,
                cancel,
                &mut warnings,
            )?;
        }

        self.run_custom_steps(
            CustomStepPhase::PostUninstall,
            request,
            &install_dir,
            None,
            progress,
            cancel,
        )?;

        if let Some(uninstaller_exe) = deferred_self_uninstaller
            && let Err(err) = self
                .sys
                .schedule_self_delete(&uninstaller_exe, &install_dir)
        {
            warnings.push(format!(
                "failed to schedule self-delete for '{}': {err}",
                uninstaller_exe.display()
            ));
        }

        progress.on_progress(InstallProgress::new(
            InstallStage::Completed,
            100,
            "Uninstallation completed",
            Some(install_dir.display().to_string()),
        ));

        Ok(InstallOutcome {
            action: InstallAction::Uninstall,
            install_dir,
            scope: receipt.scope,
            dry_run: false,
            installed_components: Vec::new(),
            installed_files: Vec::new(),
            removed_files,
            receipt: None,
            warnings,
        })
    }

    fn run_custom_steps(
        &self,
        phase: CustomStepPhase,
        request: &InstallRequest,
        install_dir: &Path,
        journal: Option<&TransactionJournal>,
        progress: &dyn ProgressSink,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let ctx = StepContext {
            manifest: &request.manifest,
            action: request.action,
            scope: request.scope,
            install_dir,
            sys: self.sys,
            progress,
            cancel,
        };
        for step in &self.custom_steps {
            if step.phase() != phase {
                continue;
            }
            cancel.check()?;
            step.execute(&ctx)?;
            if let Some(j) = journal {
                j.record(JournalEntry::CustomStepExecuted {
                    step_id: step.id().to_owned(),
                });
            }
        }
        Ok(())
    }

    #[must_use]
    pub fn validate_install_dir(
        &self,
        path: &Path,
        options: &PathValidationOptions,
    ) -> PathValidationReport {
        let mut report = PathValidationReport {
            required_disk_bytes: options.required_disk_bytes,
            ..PathValidationReport::default()
        };

        let raw = path.to_string_lossy();
        let trimmed = raw.trim();

        let mut path_syntax_ok = true;
        if trimmed.is_empty() {
            report
                .issues
                .push(PathValidationIssue::error(PathValidationCode::Empty));
            path_syntax_ok = false;
        } else {
            if has_invalid_install_path_chars(trimmed) {
                report
                    .issues
                    .push(PathValidationIssue::error(PathValidationCode::InvalidChars));
                path_syntax_ok = false;
            }
            if !is_absolute_install_path(trimmed) {
                report
                    .issues
                    .push(PathValidationIssue::error(PathValidationCode::Relative));
                path_syntax_ok = false;
            }
            if options.max_path_len > 0 && trimmed.chars().count() > options.max_path_len {
                report
                    .issues
                    .push(PathValidationIssue::error(PathValidationCode::TooLong));
            }
        }

        if path_syntax_ok {
            let trimmed_path = Path::new(trimmed);

            if options.check_system_protected && is_protected_system_path(trimmed_path, self.sys) {
                report.issues.push(PathValidationIssue::error(
                    PathValidationCode::SystemProtected,
                ));
            }

            let is_existing_file =
                self.sys.path_exists(trimmed_path) && !self.sys.is_dir(trimmed_path);
            if is_existing_file {
                report
                    .issues
                    .push(PathValidationIssue::error(PathValidationCode::IsFile));
            }

            if options.check_writable && !is_existing_file {
                match self.sys.is_path_writable(trimmed_path) {
                    Ok(true) => {}
                    Ok(false) => report
                        .issues
                        .push(PathValidationIssue::error(PathValidationCode::NotWritable)),
                    Err(_) => report.issues.push(PathValidationIssue::warning(
                        PathValidationCode::WritabilityCheckUnavailable,
                    )),
                }
            }

            if options.check_disk_space {
                match self.sys.available_disk_space(trimmed_path) {
                    Ok(available) => {
                        report.available_disk_bytes = Some(available);
                        if options.required_disk_bytes > 0
                            && available < options.required_disk_bytes
                        {
                            report.issues.push(PathValidationIssue {
                                code: PathValidationCode::InsufficientDiskSpace,
                                severity: PathValidationSeverity::Error,
                                required_bytes: Some(options.required_disk_bytes),
                                available_bytes: Some(available),
                                conflicting_processes: Vec::new(),
                            });
                        }
                    }
                    Err(_) => report.issues.push(PathValidationIssue::warning(
                        PathValidationCode::DiskSpaceCheckUnavailable,
                    )),
                }
            }
        }

        if options.check_elevation
            && options.scope == InstallScope::PerMachine
            && !self.sys.is_elevated()
        {
            report.issues.push(PathValidationIssue::error(
                PathValidationCode::ElevationRequired,
            ));
        }

        if !options.running_process_names.is_empty() {
            match self
                .sys
                .find_running_processes(&options.running_process_names)
            {
                Ok(running) if !running.is_empty() => {
                    report.running_processes = running.clone();
                    report.issues.push(PathValidationIssue {
                        code: PathValidationCode::ProcessRunning,
                        severity: PathValidationSeverity::Error,
                        required_bytes: None,
                        available_bytes: None,
                        conflicting_processes: running,
                    });
                }
                Ok(_) => {}
                Err(_) => report.issues.push(PathValidationIssue::warning(
                    PathValidationCode::ProcessCheckUnavailable,
                )),
            }
        }

        report
    }

    fn check_elevation(
        &self,
        scope: InstallScope,
        allow_elevation: bool,
        elevation_args: &[String],
    ) -> Result<()> {
        if scope == InstallScope::PerMachine && !self.sys.is_elevated() {
            if allow_elevation {
                self.sys.relaunch_elevated(elevation_args)?;
            }
            return Err(InstallerError::ElevationRequired);
        }
        Ok(())
    }

    #[must_use]
    pub fn effective_running_process_names(manifest: &InstallerManifest) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        let mut push_unique = |raw: &str| {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return;
            }
            if !names.iter().any(|item| item.eq_ignore_ascii_case(trimmed)) {
                names.push(trimmed.to_owned());
            }
        };
        if let Some(exe_name) = Path::new(&manifest.app.executable)
            .file_name()
            .and_then(|n| n.to_str())
        {
            push_unique(exe_name);
        }
        for name in &manifest.install.running_processes {
            push_unique(name);
        }
        names
    }

    fn check_running_processes(
        &self,
        manifest: &InstallerManifest,
        force: bool,
        close_running: bool,
        progress: &dyn ProgressSink,
    ) -> Result<()> {
        let targets = Self::effective_running_process_names(manifest);
        if targets.is_empty() {
            return Ok(());
        }
        let running = self.sys.find_running_processes(&targets)?;
        if running.is_empty() {
            return Ok(());
        }
        if close_running || force {
            progress.on_progress(InstallProgress::new(
                InstallStage::Preflight,
                8,
                "Closing running applications",
                Some(running.join(", ")),
            ));
            let _terminated = self.sys.terminate_processes(&running)?;
            let still_running = self.sys.find_running_processes(&targets)?;
            if still_running.is_empty() || force {
                return Ok(());
            }
            return Err(InstallerError::ProcessRunning(still_running));
        }
        Err(InstallerError::ProcessRunning(running))
    }

    fn run_hooks(
        &self,
        hooks: &[HookCommand],
        var_ctx: &VarContext,
        cancel: &CancellationToken,
        warnings: &mut Vec<String>,
    ) -> Result<()> {
        for hook in hooks {
            cancel.check()?;
            let program = expand_template(&hook.program, var_ctx, self.sys);
            let args: Vec<String> = hook
                .args
                .iter()
                .map(|a| expand_template(a, var_ctx, self.sys))
                .collect();
            let working_dir = hook
                .working_dir
                .as_ref()
                .map(|dir| expand_path(dir, var_ctx, self.sys));

            let output = self
                .sys
                .run_command(&program, &args, working_dir.as_deref())?;
            if output.exit_code != Some(0) {
                if hook.ignore_failure {
                    warnings.push(format!(
                        "ignored hook failure for '{program}' (exit {:?}): {}",
                        output.exit_code, output.stderr
                    ));
                } else {
                    return Err(InstallerError::HookFailed {
                        program,
                        exit_code: output.exit_code,
                        stderr: output.stderr,
                    });
                }
            }
        }
        Ok(())
    }

    fn enforce_install_dir_safety(&self, install_dir: &Path) -> Result<()> {
        let raw = install_dir.to_string_lossy();
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(InstallerError::InvalidArguments(
                "install directory must not be empty".to_owned(),
            ));
        }
        if has_invalid_install_path_chars(trimmed)
            || trimmed.starts_with(r"\\.\")
            || trimmed.starts_with("//./")
        {
            return Err(InstallerError::InvalidArguments(format!(
                "install directory '{trimmed}' contains invalid characters or forbidden device prefix"
            )));
        }
        if !is_absolute_install_path(trimmed) {
            return Err(InstallerError::InvalidArguments(format!(
                "install directory '{trimmed}' must be an absolute path"
            )));
        }
        if is_protected_system_path(install_dir, self.sys) {
            return Err(InstallerError::InvalidArguments(format!(
                "install directory '{trimmed}' targets a protected system directory"
            )));
        }

        for ancestor in install_dir.ancestors() {
            if !should_check_install_ancestor(ancestor) {
                break;
            }
            if self.sys.is_symlink_or_reparse_point(ancestor)? {
                return Err(InstallerError::InvalidArguments(format!(
                    "install directory '{}' traverses or targets forbidden symlink or junction '{}'",
                    install_dir.display(),
                    ancestor.display()
                )));
            }
        }

        Ok(())
    }
}

fn should_check_install_ancestor(path: &Path) -> bool {
    let norm = normalize_path_ci(path);
    if norm.is_empty() || norm == "/" {
        return false;
    }
    let bytes = norm.as_bytes();
    if bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return false;
    }
    !matches!(
        norm.as_str(),
        "/tmp" | "/var" | "/private" | "/private/tmp" | "/private/var"
    )
}

fn quote_command_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in raw.chars() {
        if ch.is_control() {
            continue;
        }
        match ch {
            '\\' => {
                backslashes += 1;
            }
            '"' => {
                for _ in 0..(backslashes * 2 + 1) {
                    out.push('\\');
                }
                out.push('"');
                backslashes = 0;
            }
            other => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push(other);
            }
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

fn path_eq_or_under(candidate: &str, prefix: &str) -> bool {
    candidate
        .strip_prefix(prefix)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

fn validate_scope_policy(policy: ScopePolicy, requested: InstallScope) -> Result<()> {
    match (policy, requested) {
        (ScopePolicy::PerUser, InstallScope::PerMachine) => Err(InstallerError::InvalidArguments(
            "per_machine scope is not permitted by this manifest".to_owned(),
        )),
        (ScopePolicy::PerMachine, InstallScope::PerUser) => Err(InstallerError::InvalidArguments(
            "per_user scope is not permitted by this manifest".to_owned(),
        )),
        _ => Ok(()),
    }
}

#[must_use]
pub fn is_protected_system_path(path: &Path, sys: &dyn SystemAdapter) -> bool {
    let norm = crate::traits::normalize_lexical_path(path, true);
    let trimmed = norm.as_str();

    if trimmed == "/" || trimmed.is_empty() {
        return true;
    }
    if let Some(unc_rest) = trimmed.strip_prefix("//") {
        if unc_rest.is_empty()
            || unc_rest == "."
            || unc_rest.starts_with("./")
            || unc_rest == "?"
            || unc_rest.starts_with("?/")
        {
            return true;
        }
        let non_empty_segments = unc_rest.split('/').filter(|s| !s.is_empty()).count();
        if non_empty_segments <= 2 {
            return true;
        }
    }
    const POSIX_EXACT_PROTECTED: &[&str] = &[
        "/bin",
        "/sbin",
        "/usr",
        "/usr/bin",
        "/usr/sbin",
        "/usr/local",
        "/lib",
        "/lib64",
        "/var",
        "/opt",
        "/home",
        "/root",
    ];
    const POSIX_SUBTREE_PROTECTED: &[&str] = &["/etc", "/proc", "/sys", "/dev", "/boot"];
    if POSIX_EXACT_PROTECTED.contains(&trimmed) {
        return true;
    }
    if POSIX_SUBTREE_PROTECTED
        .iter()
        .any(|prefix| path_eq_or_under(trimmed, prefix))
    {
        return true;
    }

    let bytes = trimmed.as_bytes();
    if bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return true;
    }

    for env_key in ["SYSTEMROOT", "WINDIR"] {
        if let Some(val) = sys.env_var(env_key) {
            let env_norm = crate::traits::normalize_lexical_path_str(&val, true);
            if !env_norm.is_empty() && path_eq_or_under(trimmed, &env_norm) {
                return true;
            }
        }
    }

    if bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'/' {
        let after_drive = &trimmed[2..];
        const WIN_SUBTREE_PROTECTED: &[&str] =
            &["/windows", "/$recycle.bin", "/system volume information"];
        if WIN_SUBTREE_PROTECTED
            .iter()
            .any(|prefix| path_eq_or_under(after_drive, prefix))
        {
            return true;
        }
        const WIN_EXACT_PROTECTED: &[&str] = &[
            "/program files",
            "/program files (x86)",
            "/programdata",
            "/users",
            "/users/default",
            "/users/public",
        ];
        if WIN_EXACT_PROTECTED.contains(&after_drive) {
            return true;
        }
    }

    false
}

fn component_is_active(component: &Option<String>, selected: &HashSet<&str>) -> bool {
    match component {
        Some(id) => selected.contains(id.as_str()),
        None => true,
    }
}

pub(crate) fn paths_equivalent_case_insensitive(lhs: &Path, rhs: &Path) -> bool {
    crate::traits::normalize_lexical_path(lhs, true)
        == crate::traits::normalize_lexical_path(rhs, true)
}

fn should_remove_storage_entry(
    entry: &ResolvedStoragePath,
    remove_cache: bool,
    remove_data: bool,
    remove_categories: Option<&[StorageCategory]>,
) -> bool {
    match entry.cleanup_policy {
        CleanupPolicy::AlwaysRemove => true,
        CleanupPolicy::NeverRemove => false,
        CleanupPolicy::RemoveByDefault | CleanupPolicy::KeepByDefault => {
            if let Some(categories) = remove_categories {
                categories.contains(&entry.category)
            } else if entry.cleanup_policy == CleanupPolicy::RemoveByDefault {
                remove_cache
            } else {
                remove_data
            }
        }
    }
}

fn collect_preserved_storage_dirs(
    entries: &[ResolvedStoragePath],
    remove_cache: bool,
    remove_data: bool,
    remove_categories: Option<&[StorageCategory]>,
) -> Vec<PathBuf> {
    entries
        .iter()
        .filter(|entry| {
            !should_remove_storage_entry(entry, remove_cache, remove_data, remove_categories)
                && entry.match_glob.is_none()
                && !entry.path.as_os_str().is_empty()
        })
        .map(|entry| entry.path.clone())
        .collect()
}

fn merge_manifest_with_receipt_snapshot(
    manifest: &InstallerManifest,
    receipt: &InstallReceipt,
) -> InstallerManifest {
    let mut merged = manifest.clone();
    if let Some(snapshot) = &receipt.manifest_snapshot {
        if !snapshot.publisher.trim().is_empty()
            && (merged.app.publisher.trim().is_empty()
                || merged.app.publisher == "Unknown Publisher")
        {
            merged.app.publisher = snapshot.publisher.clone();
        }
        if !snapshot.executable.trim().is_empty() {
            merged.app.executable = snapshot.executable.clone();
        }
        for proc_name in &snapshot.running_processes {
            if !merged
                .install
                .running_processes
                .iter()
                .any(|p| p.eq_ignore_ascii_case(proc_name))
            {
                merged.install.running_processes.push(proc_name.clone());
            }
        }
        if merged.hooks.pre_uninstall.is_empty() && !snapshot.hooks.pre_uninstall.is_empty() {
            merged.hooks.pre_uninstall = snapshot.hooks.pre_uninstall.clone();
        }
        if merged.hooks.post_uninstall.is_empty() && !snapshot.hooks.post_uninstall.is_empty() {
            merged.hooks.post_uninstall = snapshot.hooks.post_uninstall.clone();
        }
        for glob in &snapshot.install_dir_cleanup_globs {
            if !merged
                .install
                .install_dir_cleanup_globs
                .iter()
                .any(|g| g.eq_ignore_ascii_case(glob))
            {
                merged.install.install_dir_cleanup_globs.push(glob.clone());
            }
        }
    }
    merged
}

fn collect_registry_subkey_chain(subkey: &str) -> Vec<String> {
    let mut chain = Vec::new();
    let mut current = String::new();
    for segment in subkey.split(['\\', '/']).filter(|s| !s.is_empty()) {
        if !current.is_empty() {
            current.push('\\');
        }
        current.push_str(segment);
        chain.push(current.clone());
    }
    chain
}

fn normalize_registry_subkey_key(subkey: &str) -> String {
    subkey
        .trim()
        .replace('/', "\\")
        .trim_matches('\\')
        .to_ascii_lowercase()
}

pub(crate) fn is_cross_platform_absolute(path: &Path) -> bool {
    if path.is_absolute() {
        return true;
    }
    let raw = path.to_string_lossy();
    if raw.starts_with('/') || raw.starts_with(r"\\") || raw.starts_with("//") {
        return true;
    }
    let bytes = raw.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
}

fn normalize_path_ci(path: &Path) -> String {
    crate::traits::normalize_lexical_path(path, true)
}

fn path_is_strict_descendant_ci(candidate: &Path, root: &Path) -> bool {
    let c = normalize_path_ci(candidate);
    let r = normalize_path_ci(root);
    if r.is_empty() || c == r {
        return false;
    }
    if r == "/" {
        return c.starts_with('/') && !c.starts_with("//");
    }
    c.strip_prefix(&r).is_some_and(|rest| rest.starts_with('/'))
}

pub(crate) fn is_start_menu_app_subfolder(
    dir: &Path,
    scope: InstallScope,
    sys: &dyn SystemAdapter,
) -> bool {
    sys.start_menu_roots(scope)
        .iter()
        .any(|root| path_is_strict_descendant_ci(dir, root))
}

fn is_file_locked_error(err: &InstallerError) -> bool {
    match err {
        InstallerError::Io(io_err) => {
            matches!(
                io_err.kind(),
                std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::WouldBlock
            ) || matches!(io_err.raw_os_error(), Some(5 | 32 | 33))
        }
        InstallerError::System { detail, .. } => {
            let lower = detail.to_ascii_lowercase();
            lower.contains("sharing violation")
                || lower.contains("access denied")
                || lower.contains("being used by another process")
                || lower.contains("locked")
        }
        _ => false,
    }
}

fn remove_file_with_reboot_fallback(
    sys: &dyn SystemAdapter,
    path: &Path,
    warnings: &mut Vec<String>,
) -> Result<bool> {
    match sys.remove_file(path) {
        Ok(()) => Ok(true),
        Err(InstallerError::Io(io_err)) if io_err.kind() == std::io::ErrorKind::NotFound => {
            Ok(false)
        }
        Err(err) if is_file_locked_error(&err) => {
            match sys.schedule_delete_on_reboot(path) {
                Ok(true) => warnings.push(format!(
                    "file '{}' is locked by another process; scheduled deletion on reboot ({err})",
                    path.display()
                )),
                Ok(false) => warnings.push(format!(
                    "file '{}' is locked by another process and could not be scheduled for reboot deletion without elevation ({err})",
                    path.display()
                )),
                Err(reboot_err) => warnings.push(format!(
                    "file '{}' is locked ({err}) and scheduling reboot deletion failed: {reboot_err}",
                    path.display()
                )),
            }
            Ok(false)
        }
        Err(err) => Err(err),
    }
}

fn remove_dir_all_with_reboot_fallback(
    sys: &dyn SystemAdapter,
    dir: &Path,
    cancel: &CancellationToken,
    warnings: &mut Vec<String>,
) -> Result<()> {
    if !sys.path_exists(dir) {
        return Ok(());
    }
    match sys.remove_dir_all(dir) {
        Ok(()) => Ok(()),
        Err(err) if is_file_locked_error(&err) => {
            let entries = match sys.list_dir_entries(dir) {
                Ok(list) => list,
                Err(list_err) => {
                    match sys.schedule_delete_on_reboot(dir) {
                        Ok(true) => warnings.push(format!(
                            "failed to list locked directory '{}' ({list_err}); scheduled deletion on reboot",
                            dir.display()
                        )),
                        Ok(false) => warnings.push(format!(
                            "failed to list locked directory '{}' ({list_err})",
                            dir.display()
                        )),
                        Err(reboot_err) => warnings.push(format!(
                            "failed to list locked directory '{}' ({list_err}) and reboot cleanup failed: {reboot_err}",
                            dir.display()
                        )),
                    }
                    return Ok(());
                }
            };
            for child in entries {
                cancel.check()?;
                if sys.is_dir(&child) {
                    remove_dir_all_with_reboot_fallback(sys, &child, cancel, warnings)?;
                } else {
                    let _removed = remove_file_with_reboot_fallback(sys, &child, warnings)?;
                }
            }
            if sys.is_dir(dir)
                && let Err(dir_err) = sys.remove_dir(dir)
            {
                match sys.schedule_delete_on_reboot(dir) {
                    Ok(true) => warnings.push(format!(
                        "directory '{}' could not be removed immediately; scheduled deletion on reboot ({dir_err})",
                        dir.display()
                    )),
                    Ok(false) => warnings.push(format!(
                        "directory '{}' could not be removed immediately ({dir_err})",
                        dir.display()
                    )),
                    Err(reboot_err) => warnings.push(format!(
                        "directory '{}' could not be removed ({dir_err}) and reboot cleanup failed: {reboot_err}",
                        dir.display()
                    )),
                }
            }
            Ok(())
        }
        Err(err) => {
            warnings.push(format!(
                "failed to remove directory '{}': {err}",
                dir.display()
            ));
            Ok(())
        }
    }
}

fn remove_storage_paths(
    sys: &dyn SystemAdapter,
    entries: &[ResolvedStoragePath],
    remove_cache: bool,
    remove_data: bool,
    remove_categories: Option<&[StorageCategory]>,
    cancel: &CancellationToken,
    warnings: &mut Vec<String>,
) -> Result<()> {
    let mut to_remove: Vec<&ResolvedStoragePath> = Vec::new();
    let to_preserve =
        collect_preserved_storage_dirs(entries, remove_cache, remove_data, remove_categories);

    for entry in entries {
        if should_remove_storage_entry(entry, remove_cache, remove_data, remove_categories) {
            to_remove.push(entry);
        }
    }

    for entry in to_remove {
        cancel.check()?;
        if entry.path.as_os_str().is_empty() || !sys.path_exists(&entry.path) {
            continue;
        }

        if let Some(pattern) = entry.match_glob.as_deref() {
            if !is_scoped_match_glob(pattern) {
                warnings.push(format!(
                    "skipped unsafe broad glob '{}' under '{}'",
                    pattern,
                    entry.path.display()
                ));
                continue;
            }
            if sys.is_dir(&entry.path) {
                match sys.list_dir_entries(&entry.path) {
                    Ok(children) => {
                        for child in children {
                            cancel.check()?;
                            let Some(name) = child.file_name().and_then(|n| n.to_str()) else {
                                continue;
                            };
                            if !glob_matches(pattern, name) {
                                continue;
                            }
                            if to_preserve
                                .iter()
                                .any(|p| crate::traits::path_is_within(&child, p))
                            {
                                continue;
                            }
                            if sys.is_dir(&child) {
                                remove_dir_all_with_reboot_fallback(sys, &child, cancel, warnings)?;
                            } else {
                                let _removed =
                                    remove_file_with_reboot_fallback(sys, &child, warnings)?;
                            }
                        }
                    }
                    Err(err) => warnings.push(format!(
                        "failed to list directory '{}' for glob cleanup: {err}",
                        entry.path.display()
                    )),
                }
            }
            continue;
        }

        if is_shared_namespace_path(&entry.path) || !is_safe_cleanup_path(&entry.path, sys) {
            warnings.push(format!(
                "blocked unsafe whole-directory removal for '{}'",
                entry.path.display()
            ));
            continue;
        }

        let has_nested_preserve = to_preserve
            .iter()
            .any(|p| crate::traits::path_is_within(p, &entry.path));
        if !has_nested_preserve {
            if sys.is_dir(&entry.path) {
                remove_dir_all_with_reboot_fallback(sys, &entry.path, cancel, warnings)?;
            } else {
                let _removed = remove_file_with_reboot_fallback(sys, &entry.path, warnings)?;
            }
        } else {
            remove_entries_preserving_nested(sys, &entry.path, &to_preserve, cancel, warnings)?;
        }

        if entry.prune_empty_parent
            && let Some(parent) = entry.path.parent()
            && is_safe_cleanup_path(parent, sys)
            && !is_shared_namespace_path(parent)
            && sys.is_dir(parent)
            && let Ok(remaining) = sys.list_dir_entries(parent)
            && remaining.is_empty()
            && let Err(err) = sys.remove_dir(parent)
        {
            warnings.push(format!(
                "failed to prune empty parent directory '{}': {err}",
                parent.display()
            ));
        }
    }

    Ok(())
}

fn remove_entries_preserving_nested(
    sys: &dyn SystemAdapter,
    dir: &Path,
    preserve: &[PathBuf],
    cancel: &CancellationToken,
    warnings: &mut Vec<String>,
) -> Result<()> {
    let entries = match sys.list_dir_entries(dir) {
        Ok(list) => list,
        Err(err) => {
            warnings.push(format!(
                "failed to list directory '{}' during preserved cleanup: {err}",
                dir.display()
            ));
            return Ok(());
        }
    };

    for path in entries {
        cancel.check()?;
        if preserve
            .iter()
            .any(|p| crate::traits::path_is_within(&path, p))
        {
            continue;
        }
        let is_ancestor_of_preserve = preserve
            .iter()
            .any(|p| crate::traits::path_is_within(p, &path));
        if is_ancestor_of_preserve && sys.is_dir(&path) {
            remove_entries_preserving_nested(sys, &path, preserve, cancel, warnings)?;
        } else if sys.is_dir(&path) {
            remove_dir_all_with_reboot_fallback(sys, &path, cancel, warnings)?;
        } else {
            let _removed = remove_file_with_reboot_fallback(sys, &path, warnings)?;
        }
    }
    Ok(())
}

#[must_use]
pub fn parse_loose_semver(raw: &str) -> Option<Version> {
    let first_line = raw.lines().map(str::trim).find(|line| !line.is_empty())?;
    if let Some(ver) = parse_semver_token(first_line) {
        return Some(ver);
    }
    for token in first_line.split_whitespace() {
        let trimmed = token.trim_matches(|c: char| {
            matches!(c, '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';' | ':')
        });
        if let Some(ver) = parse_semver_token(trimmed) {
            return Some(ver);
        }
    }
    None
}

fn parse_semver_token(token: &str) -> Option<Version> {
    let stripped = token
        .trim()
        .strip_prefix('v')
        .or_else(|| token.trim().strip_prefix('V'))
        .unwrap_or_else(|| token.trim());
    if stripped.is_empty() {
        return None;
    }
    if let Ok(ver) = Version::parse(stripped) {
        return Some(ver);
    }
    let parts: Vec<&str> = stripped.split('.').collect();
    if parts.len() == 4
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()))
    {
        let major: u64 = parts[0].parse().ok()?;
        let minor: u64 = parts[1].parse().ok()?;
        let patch: u64 = parts[2].parse().ok()?;
        let build: u64 = parts[3].parse().ok()?;
        if major == 0 && minor == 0 && patch == 0 && build == 0 {
            return None;
        }
        return Some(Version::new(major, minor, patch));
    }
    None
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::is_cross_platform_absolute;

    #[test]
    fn cross_platform_absolute_recognizes_unix_windows_and_unc_paths() {
        assert!(is_cross_platform_absolute(Path::new("/opt/unbound/bin")));
        assert!(is_cross_platform_absolute(Path::new(r"C:\Apps\Demo\bin")));
        assert!(is_cross_platform_absolute(Path::new("C:/Apps/Demo/bin")));
        assert!(is_cross_platform_absolute(Path::new(r"\\server\share\bin")));
        assert!(is_cross_platform_absolute(Path::new("//server/share/bin")));

        assert!(!is_cross_platform_absolute(Path::new("bin")));
        assert!(!is_cross_platform_absolute(Path::new("sub/dir")));
        assert!(!is_cross_platform_absolute(Path::new("C:relative")));
        assert!(!is_cross_platform_absolute(Path::new("")));
    }
}
