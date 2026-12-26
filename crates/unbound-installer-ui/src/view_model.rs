use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use unbound_widgets::{ConsoleBuffer, LogLevel, LogStream};

use crate::extension::CustomPageSpec;

use crate::i18n::UiStrings;

use unbound_installer_core::{
    ComponentSpec, ExistingInstallState, ExitCode, InstallAction, InstallEngine, InstallOutcome,
    InstallProgress, InstallRequest, InstallScope, InstallStage, InstallerManifest,
    PathValidationOptions, PathValidationReport, PathValidationSeverity, ResolvedShortcutDefaults,
    ScopePolicy, ShortcutRequirement, ShortcutResolveMode, SystemAdapter, UninstallSizeBreakdown,
    resolve_shortcut_defaults,
};

const STALL_HINT_THRESHOLD_MS: u64 = 15_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WizardPage {
    Welcome,
    Maintenance,
    License,
    Options,
    UninstallConfirm,
    Installing,
    Complete,
    Error,
}

impl WizardPage {
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Welcome => "Welcome",
            Self::Maintenance => "Maintenance",
            Self::License => "License Agreement",
            Self::Options => "Installation Options",
            Self::UninstallConfirm => "Uninstall Confirmation",
            Self::Installing => "Installing",
            Self::Complete => "Complete",
            Self::Error => "Installation Failed",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UninstallScanState {
    #[default]
    Idle,
    Scanning,
    Ready,
    Failed,
}

#[derive(Debug, Clone)]
pub struct WizardViewModel {
    manifest: InstallerManifest,
    existing_state: ExistingInstallState,
    page: WizardPage,
    action: InstallAction,
    license_accepted: bool,
    scope: InstallScope,
    install_dir: PathBuf,
    selected_components: HashSet<String>,
    create_start_menu_shortcuts: bool,
    create_desktop_shortcuts: bool,
    add_to_path: bool,
    launch_after_finish: bool,
    progress_percent: u8,
    current_stage: Option<InstallStage>,
    stage_label: String,
    recent_logs: Vec<String>,
    console_buffer: Arc<ConsoleBuffer>,
    cancelling: bool,
    outcome: Option<InstallOutcome>,
    error_message: Option<String>,
    rolled_back: bool,
    remove_cache: bool,
    remove_data: bool,
    uninstall_breakdown: Option<UninstallSizeBreakdown>,
    uninstall_scan_state: UninstallScanState,
    components_tree_expanded: bool,
    collapsed_components: HashSet<String>,
    custom_pages: Vec<CustomPageSpec>,
    active_custom_page: Option<String>,
    blocking_processes: Vec<String>,
    close_running_processes: bool,
    downgrade_confirmed: bool,
    default_install_dir: PathBuf,
    install_dir_customized: bool,
    pending_scope_conflict: Option<(InstallScope, PathBuf)>,
    path_validation: Option<PathValidationReport>,
    bytes_processed: u64,
    total_bytes: u64,
    bytes_per_second: Option<u64>,
    eta_seconds: Option<u64>,
    elapsed_ms: u64,
    stage_percent: Option<u8>,
    last_byte_progress_ms: u64,
    log_filter_warn_error: bool,
    wipe_data_dialog_open: bool,
    wipe_data_confirmed: bool,
    cancel_dialog_open: bool,
    drawer_open: bool,
}

impl WizardViewModel {
    #[must_use]
    pub fn new(
        manifest: InstallerManifest,
        existing_state: ExistingInstallState,
        default_dir: impl Into<PathBuf>,
    ) -> Self {
        let sys = unbound_installer_win::default_system_adapter();
        Self::new_with_system(manifest, existing_state, default_dir, sys.as_ref())
    }

    #[must_use]
    pub fn new_with_system(
        manifest: InstallerManifest,
        existing_state: ExistingInstallState,
        default_dir: impl Into<PathBuf>,
        sys: &dyn SystemAdapter,
    ) -> Self {
        let initial_default_dir: PathBuf = default_dir.into();
        let mut scope = manifest.install.default_scope;
        let mut install_dir = initial_default_dir.clone();
        let mut selected_components = HashSet::new();

        let (action, receipt_opt) = match &existing_state {
            ExistingInstallState::UpgradeAvailable { receipt, .. } => {
                (InstallAction::Upgrade, Some(receipt.as_ref()))
            }
            ExistingInstallState::SameVersion { receipt, .. } => {
                (InstallAction::Repair, Some(receipt.as_ref()))
            }
            ExistingInstallState::NotInstalled | ExistingInstallState::DowngradeDetected { .. } => {
                (InstallAction::Install, None)
            }
        };

        if let Some(receipt) = receipt_opt {
            scope = receipt.scope;
            if !receipt.install_dir.as_os_str().is_empty() {
                install_dir = receipt.install_dir.clone();
            }
            let valid_ids: HashSet<&str> =
                manifest.components.iter().map(|c| c.id.as_str()).collect();
            for comp_id in &receipt.installed_components {
                if valid_ids.contains(comp_id.as_str()) {
                    selected_components.insert(comp_id.clone());
                }
            }
        }

        if selected_components.is_empty() {
            for comp in &manifest.components {
                if comp.required || comp.default_selected {
                    selected_components.insert(comp.id.clone());
                }
            }
        }

        let has_path_entries = !manifest.path_entries.is_empty();
        let shortcut_defaults = resolve_shortcut_defaults(
            &manifest,
            action,
            receipt_opt,
            sys,
            ShortcutResolveMode::Interactive,
        );
        let mut vm = Self {
            manifest,
            existing_state,
            page: WizardPage::Welcome,
            action,
            license_accepted: false,
            scope,
            install_dir,
            selected_components,
            create_start_menu_shortcuts: shortcut_defaults.start_menu,
            create_desktop_shortcuts: shortcut_defaults.desktop,
            add_to_path: has_path_entries,
            launch_after_finish: true,
            progress_percent: 0,
            current_stage: None,
            stage_label: "Preparing installation...".to_owned(),
            recent_logs: Vec::new(),
            console_buffer: Arc::new(ConsoleBuffer::new()),
            cancelling: false,
            outcome: None,
            error_message: None,
            rolled_back: false,
            remove_cache: true,
            remove_data: false,
            uninstall_breakdown: None,
            uninstall_scan_state: UninstallScanState::Idle,
            components_tree_expanded: true,
            collapsed_components: HashSet::new(),
            custom_pages: Vec::new(),
            active_custom_page: None,
            blocking_processes: Vec::new(),
            close_running_processes: false,
            downgrade_confirmed: false,
            default_install_dir: initial_default_dir,
            install_dir_customized: false,
            pending_scope_conflict: None,
            path_validation: None,
            bytes_processed: 0,
            total_bytes: 0,
            bytes_per_second: None,
            eta_seconds: None,
            elapsed_ms: 0,
            stage_percent: None,
            last_byte_progress_ms: 0,
            log_filter_warn_error: false,
            wipe_data_dialog_open: false,
            wipe_data_confirmed: false,
            cancel_dialog_open: false,
            drawer_open: false,
        };
        vm.enforce_component_invariants();
        vm
    }

    pub fn apply_shortcut_defaults(&mut self, defaults: ResolvedShortcutDefaults) {
        self.create_start_menu_shortcuts = defaults.start_menu;
        self.create_desktop_shortcuts = defaults.desktop;
        self.enforce_shortcut_invariants();
    }

    pub fn apply_initial_action(&mut self, action: InstallAction) {
        self.action = action;
        if action == InstallAction::Uninstall {
            self.page = WizardPage::UninstallConfirm;
            self.stage_label = "Preparing uninstallation...".to_owned();
        }
    }

    pub fn set_uninstall_breakdown(&mut self, breakdown: UninstallSizeBreakdown) {
        self.uninstall_breakdown = Some(breakdown);
        self.uninstall_scan_state = UninstallScanState::Ready;
    }

    #[must_use]
    pub const fn uninstall_breakdown(&self) -> Option<&UninstallSizeBreakdown> {
        self.uninstall_breakdown.as_ref()
    }

    #[must_use]
    pub const fn uninstall_scan_state(&self) -> UninstallScanState {
        self.uninstall_scan_state
    }

    pub fn mark_uninstall_scan_started(&mut self) {
        if self.uninstall_breakdown.is_none() {
            self.uninstall_scan_state = UninstallScanState::Scanning;
        }
    }

    pub fn mark_uninstall_scan_failed(&mut self) {
        if self.uninstall_breakdown.is_none() {
            self.uninstall_scan_state = UninstallScanState::Failed;
        }
    }

    pub fn retry_uninstall_scan(&mut self) {
        self.uninstall_breakdown = None;
        self.uninstall_scan_state = UninstallScanState::Idle;
    }

    #[must_use]
    pub const fn remove_cache(&self) -> bool {
        self.remove_cache
    }

    pub fn set_remove_cache(&mut self, enabled: bool) {
        self.remove_cache = enabled;
    }

    #[must_use]
    pub const fn remove_data(&self) -> bool {
        self.remove_data
    }

    pub fn set_remove_data(&mut self, enabled: bool) {
        self.remove_data = enabled;
    }

    #[must_use]
    pub const fn is_components_tree_expanded(&self) -> bool {
        self.components_tree_expanded
    }

    pub fn toggle_components_tree_expanded(&mut self) {
        self.components_tree_expanded = !self.components_tree_expanded;
    }

    #[must_use]
    pub fn is_component_expanded(&self, id: &str) -> bool {
        !self.collapsed_components.contains(id)
    }

    pub fn toggle_component_expanded(&mut self, id: &str) {
        if !self.collapsed_components.remove(id) {
            self.collapsed_components.insert(id.to_owned());
        }
    }

    #[must_use]
    pub fn has_child_components(&self, id: &str) -> bool {
        self.manifest
            .components
            .iter()
            .any(|comp| comp.parent.as_deref() == Some(id))
    }

    #[must_use]
    pub fn are_all_components_locked(&self) -> bool {
        !self.manifest.components.is_empty()
            && self
                .manifest
                .components
                .iter()
                .all(|comp| self.is_component_locked(&comp.id))
    }

    #[must_use]
    pub fn are_any_components_selected(&self) -> bool {
        !self.selected_components.is_empty()
    }

    #[must_use]
    pub fn are_all_components_selected(&self) -> bool {
        !self.manifest.components.is_empty()
            && self
                .manifest
                .components
                .iter()
                .all(|comp| self.selected_components.contains(&comp.id))
    }

    pub fn toggle_all_components(&mut self) {
        if self.are_all_components_locked() {
            return;
        }
        if self.are_all_components_selected() {
            let locked_ids: Vec<String> = self
                .manifest
                .components
                .iter()
                .filter(|comp| self.is_component_locked(&comp.id))
                .map(|comp| comp.id.clone())
                .collect();
            self.selected_components.clear();
            self.selected_components.extend(locked_ids);
        } else {
            for comp in &self.manifest.components {
                self.selected_components.insert(comp.id.clone());
            }
        }
        self.enforce_component_invariants();
    }

    #[must_use]
    pub fn is_install_dir_valid(&self) -> bool {
        let raw = self.install_dir.to_string_lossy();
        unbound_widgets::path_picker::validate_path(&raw).is_ok()
    }

    #[must_use]
    pub const fn page(&self) -> WizardPage {
        self.page
    }

    #[must_use]
    pub const fn manifest(&self) -> &InstallerManifest {
        &self.manifest
    }

    #[must_use]
    pub const fn existing_state(&self) -> &ExistingInstallState {
        &self.existing_state
    }

    #[must_use]
    pub const fn action(&self) -> InstallAction {
        self.action
    }

    #[must_use]
    pub const fn license_accepted(&self) -> bool {
        self.license_accepted
    }

    #[must_use]
    pub const fn scope(&self) -> InstallScope {
        self.scope
    }

    #[must_use]
    pub fn install_dir(&self) -> &Path {
        &self.install_dir
    }

    #[must_use]
    pub fn selected_components(&self) -> Vec<String> {
        self.manifest
            .components
            .iter()
            .filter(|c| self.selected_components.contains(&c.id))
            .map(|c| c.id.clone())
            .collect()
    }

    #[must_use]
    pub fn is_component_selected(&self, id: &str) -> bool {
        self.selected_components.contains(id)
    }

    #[must_use]
    pub fn start_menu_shortcut_requirement(&self) -> ShortcutRequirement {
        let selected = self.selected_components();
        self.manifest
            .start_menu_shortcut_requirement(Some(&selected))
    }

    #[must_use]
    pub fn desktop_shortcut_requirement(&self) -> ShortcutRequirement {
        let selected = self.selected_components();
        self.manifest.desktop_shortcut_requirement(Some(&selected))
    }

    #[must_use]
    pub fn has_start_menu_shortcuts(&self) -> bool {
        self.start_menu_shortcut_requirement().has_any()
    }

    #[must_use]
    pub fn has_desktop_shortcuts(&self) -> bool {
        self.desktop_shortcut_requirement().has_any()
    }

    #[must_use]
    pub fn is_start_menu_shortcut_locked(&self) -> bool {
        self.start_menu_shortcut_requirement().is_locked_required()
    }

    #[must_use]
    pub fn is_desktop_shortcut_locked(&self) -> bool {
        self.desktop_shortcut_requirement().is_locked_required()
    }

    #[must_use]
    pub const fn create_start_menu_shortcuts(&self) -> bool {
        self.create_start_menu_shortcuts
    }

    #[must_use]
    pub const fn create_desktop_shortcuts(&self) -> bool {
        self.create_desktop_shortcuts
    }

    #[must_use]
    pub const fn add_to_path(&self) -> bool {
        self.add_to_path
    }

    #[must_use]
    pub const fn launch_after_finish(&self) -> bool {
        self.launch_after_finish
    }

    #[must_use]
    pub const fn progress_percent(&self) -> u8 {
        self.progress_percent
    }

    #[must_use]
    pub const fn current_stage(&self) -> Option<InstallStage> {
        self.current_stage
    }

    #[must_use]
    pub fn stage_label(&self) -> &str {
        &self.stage_label
    }

    #[must_use]
    pub fn recent_logs(&self) -> &[String] {
        &self.recent_logs
    }

    #[must_use]
    pub const fn console_buffer(&self) -> &Arc<ConsoleBuffer> {
        &self.console_buffer
    }

    #[must_use]
    pub const fn is_cancelling(&self) -> bool {
        self.cancelling
    }

    #[must_use]
    pub const fn outcome(&self) -> Option<&InstallOutcome> {
        self.outcome.as_ref()
    }

    #[must_use]
    pub fn error_message(&self) -> Option<&str> {
        self.error_message.as_deref()
    }

    #[must_use]
    pub const fn rolled_back(&self) -> bool {
        self.rolled_back
    }

    #[must_use]
    pub fn has_license(&self) -> bool {
        self.manifest
            .app
            .license_text
            .as_deref()
            .is_some_and(|text| !text.trim().is_empty())
    }

    #[must_use]
    pub const fn requires_maintenance(&self) -> bool {
        matches!(
            self.existing_state,
            ExistingInstallState::SameVersion { .. }
                | ExistingInstallState::UpgradeAvailable { .. }
        )
    }

    #[must_use]
    pub fn available_maintenance_actions(&self) -> Vec<InstallAction> {
        match self.existing_state {
            ExistingInstallState::UpgradeAvailable { .. } => vec![
                InstallAction::Upgrade,
                InstallAction::Repair,
                InstallAction::Modify,
                InstallAction::Uninstall,
            ],
            ExistingInstallState::SameVersion { .. } => vec![
                InstallAction::Repair,
                InstallAction::Modify,
                InstallAction::Uninstall,
            ],
            ExistingInstallState::NotInstalled | ExistingInstallState::DowngradeDetected { .. } => {
                vec![InstallAction::Install]
            }
        }
    }

    #[must_use]
    pub const fn can_change_scope(&self) -> bool {
        self.manifest.install.allow_scope_change
            && matches!(self.manifest.install.scope, ScopePolicy::UserChoice)
    }

    #[must_use]
    pub const fn can_change_dir(&self) -> bool {
        self.manifest.install.allow_dir_change
    }

    #[must_use]
    pub fn estimated_size_bytes(&self) -> u64 {
        let components_total: u64 = self
            .manifest
            .components
            .iter()
            .filter(|c| self.selected_components.contains(&c.id))
            .map(|c| c.size_bytes)
            .sum();
        components_total.max(self.manifest.install.min_disk_space_bytes)
    }

    pub fn set_custom_pages(&mut self, pages: Vec<CustomPageSpec>) {
        self.custom_pages = pages;
        self.active_custom_page = None;
    }

    #[must_use]
    pub fn active_custom_page(&self) -> Option<&str> {
        self.active_custom_page.as_deref()
    }

    #[must_use]
    pub fn active_custom_page_spec(&self) -> Option<&CustomPageSpec> {
        let id = self.active_custom_page.as_deref()?;
        self.custom_pages.iter().find(|p| p.id == id)
    }

    fn custom_pages_after(&self, anchor: WizardPage) -> Vec<&CustomPageSpec> {
        self.custom_pages
            .iter()
            .filter(|p| p.insert_after == anchor)
            .collect()
    }

    #[must_use]
    pub fn can_go_next(&self) -> bool {
        if self.active_custom_page.is_some() {
            return true;
        }
        match self.page {
            WizardPage::Welcome => !self.is_downgrade() || self.downgrade_confirmed,
            WizardPage::Maintenance => self.available_maintenance_actions().contains(&self.action),
            WizardPage::License => self.license_accepted,
            WizardPage::Options => {
                self.is_install_dir_valid()
                    && !self.selected_components.is_empty()
                    && !self.preflight_has_blocking_errors()
                    && (!self.is_downgrade() || self.downgrade_confirmed)
            }
            WizardPage::UninstallConfirm => true,
            WizardPage::Installing | WizardPage::Complete | WizardPage::Error => false,
        }
    }

    #[must_use]
    pub fn disabled_reason(&self, s: &UiStrings) -> Option<String> {
        if self.active_custom_page.is_some() {
            return None;
        }
        match self.page {
            WizardPage::Welcome if self.is_downgrade() && !self.downgrade_confirmed => {
                Some(s.disabled_reason_downgrade_unconfirmed.to_owned())
            }
            WizardPage::License if !self.license_accepted => {
                Some(s.disabled_reason_license.to_owned())
            }
            WizardPage::Options => {
                if !self.is_install_dir_valid() {
                    return Some(s.disabled_reason_invalid_dir.to_owned());
                }
                if let Some(report) = &self.path_validation
                    && let Some(err) = report.first_error()
                {
                    let reason = match err.code {
                        unbound_installer_core::PathValidationCode::SystemProtected => {
                            s.disabled_reason_system_protected
                        }
                        unbound_installer_core::PathValidationCode::NotWritable
                        | unbound_installer_core::PathValidationCode::ElevationRequired => {
                            s.disabled_reason_not_writable
                        }
                        unbound_installer_core::PathValidationCode::InsufficientDiskSpace => {
                            s.disabled_reason_no_space
                        }
                        unbound_installer_core::PathValidationCode::ProcessRunning => {
                            s.disabled_reason_process_running
                        }
                        _ => s.disabled_reason_invalid_dir,
                    };
                    return Some(reason.to_owned());
                }
                if self.is_downgrade() && !self.downgrade_confirmed {
                    return Some(s.disabled_reason_downgrade_unconfirmed.to_owned());
                }
                None
            }
            _ => None,
        }
    }

    #[must_use]
    pub const fn can_go_back(&self) -> bool {
        if self.active_custom_page.is_some() {
            return true;
        }
        matches!(
            self.page,
            WizardPage::Maintenance
                | WizardPage::License
                | WizardPage::Options
                | WizardPage::UninstallConfirm
        )
    }

    pub fn go_next(&mut self) -> bool {
        if !self.can_go_next() {
            return false;
        }

        let after_current: Vec<String> = self
            .custom_pages_after(self.page)
            .into_iter()
            .map(|p| p.id.clone())
            .collect();
        if let Some(cur_custom) = self.active_custom_page.as_deref() {
            if let Some(pos) = after_current.iter().position(|id| id == cur_custom)
                && let Some(next_custom) = after_current.get(pos + 1)
            {
                self.active_custom_page = Some(next_custom.clone());
                return true;
            }
            self.active_custom_page = None;
        } else if let Some(first_custom) = after_current.first() {
            self.active_custom_page = Some(first_custom.clone());
            return true;
        }

        let next = match self.page {
            WizardPage::Welcome => {
                if self.requires_maintenance() {
                    WizardPage::Maintenance
                } else if self.has_license() {
                    WizardPage::License
                } else {
                    WizardPage::Options
                }
            }
            WizardPage::Maintenance => match self.action {
                InstallAction::Uninstall => WizardPage::UninstallConfirm,
                InstallAction::Repair => WizardPage::Installing,
                InstallAction::Modify => WizardPage::Options,
                InstallAction::Upgrade | InstallAction::Install => {
                    if self.has_license() {
                        WizardPage::License
                    } else {
                        WizardPage::Options
                    }
                }
            },
            WizardPage::License => WizardPage::Options,
            WizardPage::Options | WizardPage::UninstallConfirm => WizardPage::Installing,
            WizardPage::Installing | WizardPage::Complete | WizardPage::Error => return false,
        };

        if next == WizardPage::Installing {
            self.reset_execution_state();
        }
        self.page = next;
        true
    }

    pub fn go_back(&mut self) -> bool {
        if !self.can_go_back() {
            return false;
        }

        if let Some(cur_custom) = self.active_custom_page.as_deref() {
            let after_current: Vec<String> = self
                .custom_pages_after(self.page)
                .into_iter()
                .map(|p| p.id.clone())
                .collect();
            if let Some(pos) = after_current.iter().position(|id| id == cur_custom)
                && pos > 0
            {
                self.active_custom_page = Some(after_current[pos - 1].clone());
            } else {
                self.active_custom_page = None;
            }
            return true;
        }

        let prev_builtin = match self.page {
            WizardPage::Maintenance => WizardPage::Welcome,
            WizardPage::License => {
                if self.requires_maintenance() {
                    WizardPage::Maintenance
                } else {
                    WizardPage::Welcome
                }
            }
            WizardPage::Options => {
                if self.requires_maintenance() && self.action == InstallAction::Modify {
                    WizardPage::Maintenance
                } else if self.has_license() {
                    WizardPage::License
                } else if self.requires_maintenance() {
                    WizardPage::Maintenance
                } else {
                    WizardPage::Welcome
                }
            }
            WizardPage::UninstallConfirm => {
                if self.requires_maintenance() {
                    WizardPage::Maintenance
                } else {
                    WizardPage::Welcome
                }
            }
            WizardPage::Welcome
            | WizardPage::Installing
            | WizardPage::Complete
            | WizardPage::Error => return false,
        };

        self.page = prev_builtin;
        if let Some(last_custom) = self
            .custom_pages_after(prev_builtin)
            .last()
            .map(|p| p.id.clone())
        {
            self.active_custom_page = Some(last_custom);
        }
        true
    }

    pub fn select_maintenance_action(&mut self, action: InstallAction) {
        if self.available_maintenance_actions().contains(&action) {
            self.action = action;
        }
    }

    pub fn set_license_accepted(&mut self, accepted: bool) {
        self.license_accepted = accepted;
    }

    pub fn set_scope(&mut self, scope: InstallScope, new_default_dir: impl Into<PathBuf>) {
        if !self.can_change_scope() {
            return;
        }
        let target = new_default_dir.into();
        self.scope = scope;
        if self.install_dir_customized && self.install_dir != target {
            self.pending_scope_conflict = Some((scope, target));
        } else {
            self.install_dir = target;
            self.pending_scope_conflict = None;
        }
        self.path_validation = None;
    }

    pub fn set_install_dir(&mut self, path: impl Into<PathBuf>) {
        if self.can_change_dir() || self.install_dir.as_os_str().is_empty() {
            let next = path.into();
            if next != self.install_dir {
                self.install_dir_customized = next != self.default_install_dir;
                self.pending_scope_conflict = None;
                self.path_validation = None;
                self.install_dir = next;
            }
        }
    }

    pub fn keep_custom_dir(&mut self) {
        self.pending_scope_conflict = None;
    }

    pub fn use_scope_default_dir(&mut self) {
        if let Some((_scope, default_dir)) = self.pending_scope_conflict.take() {
            self.install_dir = default_dir;
            self.install_dir_customized = false;
            self.path_validation = None;
        }
    }

    #[must_use]
    pub const fn pending_scope_conflict(&self) -> Option<&(InstallScope, PathBuf)> {
        self.pending_scope_conflict.as_ref()
    }

    #[must_use]
    pub const fn is_install_dir_customized(&self) -> bool {
        self.install_dir_customized
    }

    #[must_use]
    pub fn is_component_locked(&self, id: &str) -> bool {
        let Some(spec) = self.manifest.components.iter().find(|c| c.id == id) else {
            return false;
        };
        if spec.required {
            return true;
        }
        let mut cursor = spec.parent.as_deref();
        let mut depth = 0usize;
        while let Some(parent_id) = cursor {
            if depth > self.manifest.components.len() {
                break;
            }
            depth += 1;
            if let Some(parent_spec) = self.manifest.components.iter().find(|c| c.id == parent_id) {
                if parent_spec.required {
                    return true;
                }
                cursor = parent_spec.parent.as_deref();
            } else {
                break;
            }
        }
        let dependents = self.collect_reverse_dependents(id);
        dependents.iter().any(|dep_id| {
            self.manifest
                .components
                .iter()
                .find(|c| c.id == *dep_id)
                .is_some_and(|c| c.required)
        })
    }

    pub fn toggle_component(&mut self, id: &str) -> bool {
        let Some(_spec) = self.manifest.components.iter().find(|c| c.id == id) else {
            return false;
        };

        if self.selected_components.contains(id) {
            if self.is_component_locked(id) {
                return false;
            }
            let dependents = self.collect_reverse_dependents(id);
            let blocked_by_required = dependents.iter().any(|dep_id| {
                self.manifest
                    .components
                    .iter()
                    .find(|c| c.id == *dep_id)
                    .is_some_and(|c| c.required)
            });
            if blocked_by_required {
                return false;
            }
            self.selected_components.remove(id);
            for dep_id in dependents {
                self.selected_components.remove(&dep_id);
            }
            self.enforce_component_invariants();
            true
        } else {
            self.selected_components.insert(id.to_owned());
            self.enforce_component_invariants();
            true
        }
    }

    pub fn set_create_start_menu_shortcuts(&mut self, enabled: bool) {
        if !enabled && self.is_start_menu_shortcut_locked() {
            self.create_start_menu_shortcuts = true;
            return;
        }
        self.create_start_menu_shortcuts = enabled;
    }

    pub fn set_create_desktop_shortcuts(&mut self, enabled: bool) {
        if !enabled && self.is_desktop_shortcut_locked() {
            self.create_desktop_shortcuts = true;
            return;
        }
        self.create_desktop_shortcuts = enabled;
    }

    pub fn set_add_to_path(&mut self, enabled: bool) {
        self.add_to_path = enabled;
    }

    pub fn set_launch_after_finish(&mut self, enabled: bool) {
        self.launch_after_finish = enabled;
    }

    pub fn mark_cancelling(&mut self) {
        if self.page == WizardPage::Installing {
            self.cancelling = true;
            self.stage_label = "Cancelling installation...".to_owned();
            self.push_log_with(
                LogStream::System,
                LogLevel::Warn,
                "Cancellation requested by user".to_owned(),
            );
        }
    }

    #[must_use]
    pub fn build_elevation_args(&self) -> Vec<String> {
        let mut args = vec!["--silent".to_owned()];

        match self.action {
            InstallAction::Install => {}
            InstallAction::Upgrade => args.push("--upgrade".to_owned()),
            InstallAction::Repair => args.push("--repair".to_owned()),
            InstallAction::Modify => args.push("--modify".to_owned()),
            InstallAction::Uninstall => args.push("--uninstall".to_owned()),
        }

        let scope_arg = match self.scope {
            InstallScope::PerUser => "user",
            InstallScope::PerMachine => "machine",
        };
        args.push("--scope".to_owned());
        args.push(scope_arg.to_owned());

        if !self.install_dir.as_os_str().is_empty() {
            args.push("--dir".to_owned());
            args.push(self.install_dir.to_string_lossy().into_owned());
        }

        if self.action == InstallAction::Uninstall {
            if !self.remove_cache {
                args.push("--keep-cache".to_owned());
            }
            if self.remove_data {
                args.push("--remove-data".to_owned());
            }
        } else {
            let selected = self.selected_components();
            if !selected.is_empty() {
                args.push("--components".to_owned());
                args.push(selected.join(","));
            }

            let effective_start_menu =
                self.create_start_menu_shortcuts || self.is_start_menu_shortcut_locked();
            args.push(if effective_start_menu {
                "--start-menu-shortcut".to_owned()
            } else {
                "--no-start-menu-shortcut".to_owned()
            });

            let effective_desktop =
                self.create_desktop_shortcuts || self.is_desktop_shortcut_locked();
            args.push(if effective_desktop {
                "--desktop-shortcut".to_owned()
            } else {
                "--no-desktop-shortcut".to_owned()
            });

            if !self.add_to_path {
                args.push("--no-path".to_owned());
            }
        }

        if self.close_running_processes {
            args.push("--close-running".to_owned());
        }

        args
    }

    #[must_use]
    pub fn build_install_request(&self) -> InstallRequest {
        let create_start_menu_shortcuts =
            self.create_start_menu_shortcuts || self.is_start_menu_shortcut_locked();
        let create_desktop_shortcuts =
            self.create_desktop_shortcuts || self.is_desktop_shortcut_locked();
        InstallRequest {
            manifest: self.manifest.clone(),
            action: self.action,
            scope: self.scope,
            install_dir: Some(self.install_dir.clone()),
            selected_components: self.selected_components(),
            create_start_menu_shortcuts,
            create_desktop_shortcuts,
            add_to_path: self.add_to_path,
            allow_elevation: matches!(self.scope, InstallScope::PerMachine),
            allow_downgrade: self.is_downgrade() && self.downgrade_confirmed,
            dry_run: false,
            force: false,
            elevation_args: self.build_elevation_args(),
            remove_cache: self.remove_cache,
            remove_data: self.remove_data,
            remove_categories: None,
            close_running_processes: self.close_running_processes,
        }
    }

    pub fn apply_progress(&mut self, event: InstallProgress) {
        let _ = self.apply_progress_batch(std::iter::once(event));
    }

    pub fn apply_progress_batch<I>(&mut self, events: I) -> bool
    where
        I: IntoIterator<Item = InstallProgress>,
    {
        let mut iter = events.into_iter().peekable();
        if iter.peek().is_none() {
            return false;
        }
        let (lower_bound, _) = iter.size_hint();
        if lower_bound > 0 {
            self.recent_logs.reserve(lower_bound);
        }

        let console = Arc::make_mut(&mut self.console_buffer);
        let mut urgent_repaint = false;

        for event in iter {
            let clamped_percent = event.percent.min(100);
            if self.current_stage != Some(event.stage)
                || (clamped_percent >= 100 && self.progress_percent < 100)
            {
                urgent_repaint = true;
            }
            self.current_stage = Some(event.stage);
            self.progress_percent = clamped_percent;
            if self.stage_label != event.message {
                self.stage_label.clone_from(&event.message);
            }

            if event.bytes_processed > self.bytes_processed {
                self.last_byte_progress_ms = event.elapsed_ms;
            }
            if event.bytes_processed > 0 || event.total_bytes > 0 {
                self.bytes_processed = event.bytes_processed;
                self.total_bytes = event.total_bytes;
            }
            if event.bytes_per_second.is_some() {
                self.bytes_per_second = event.bytes_per_second;
            }
            if event.eta_seconds.is_some() {
                self.eta_seconds = event.eta_seconds;
            }
            if event.elapsed_ms > 0 {
                self.elapsed_ms = event.elapsed_ms;
            }
            self.stage_percent = event.stage_percent.map(|p| p.min(100));

            let log_line = match event.detail {
                Some(detail) if !detail.is_empty() => {
                    let mut line = String::with_capacity(event.message.len() + 3 + detail.len());
                    line.push_str(&event.message);
                    line.push_str(" - ");
                    line.push_str(&detail);
                    line
                }
                _ => event.message,
            };
            console.push_line(LogStream::Stdout, LogLevel::Info, &log_line);
            self.recent_logs.push(log_line);
        }

        urgent_repaint
    }

    pub fn finish_success(&mut self, outcome: InstallOutcome) {
        self.progress_percent = 100;
        self.current_stage = Some(InstallStage::Completed);
        self.cancelling = false;
        self.error_message = None;
        self.rolled_back = false;
        self.stage_label = match outcome.action {
            InstallAction::Uninstall => "Uninstallation completed".to_owned(),
            InstallAction::Repair => "Repair completed".to_owned(),
            InstallAction::Modify => "Modification completed".to_owned(),
            InstallAction::Upgrade => "Upgrade completed".to_owned(),
            InstallAction::Install => "Installation completed".to_owned(),
        };
        if outcome.action == InstallAction::Uninstall {
            self.launch_after_finish = false;
        }
        self.outcome = Some(outcome);
        self.page = WizardPage::Complete;
    }

    pub fn finish_error(&mut self, message: impl Into<String>, rolled_back: bool) {
        self.finish_error_with_processes(message, rolled_back, Vec::new());
    }

    pub fn finish_error_with_processes(
        &mut self,
        message: impl Into<String>,
        rolled_back: bool,
        running_processes: Vec<String>,
    ) {
        let msg = message.into();
        self.cancelling = false;
        self.rolled_back = rolled_back;
        self.blocking_processes = running_processes;
        self.error_message = Some(msg.clone());
        self.push_log_with(LogStream::Stderr, LogLevel::Error, format!("Error: {msg}"));
        self.page = WizardPage::Error;
    }

    #[must_use]
    pub fn blocking_processes(&self) -> &[String] {
        &self.blocking_processes
    }

    pub fn retry_with_close_running(&mut self) -> bool {
        if self.page != WizardPage::Error {
            return false;
        }
        self.close_running_processes = true;
        self.blocking_processes.clear();
        self.reset_execution_state();
        self.page = WizardPage::Installing;
        true
    }

    pub fn restart_from_error(&mut self) -> bool {
        if self.page != WizardPage::Error {
            return false;
        }
        self.error_message = None;
        self.rolled_back = false;
        self.cancelling = false;
        if self.requires_maintenance()
            && matches!(
                self.action,
                InstallAction::Repair | InstallAction::Uninstall
            )
        {
            self.reset_execution_state();
            self.page = WizardPage::Installing;
        } else {
            self.page = WizardPage::Options;
        }
        true
    }

    #[must_use]
    pub fn step_index(&self) -> usize {
        let steps = self.planned_steps();
        let target = if self.page == WizardPage::Error {
            WizardPage::Complete
        } else {
            self.page
        };
        steps
            .iter()
            .position(|step| *step == target)
            .map_or(1, |idx| idx + 1)
    }

    #[must_use]
    pub fn total_steps(&self) -> usize {
        self.planned_steps().len()
    }

    #[must_use]
    pub const fn suggested_exit_code(&self) -> ExitCode {
        match self.page {
            WizardPage::Complete => ExitCode::Success,
            WizardPage::Error => ExitCode::GeneralError,
            _ => ExitCode::Cancelled,
        }
    }

    #[must_use]
    pub fn planned_steps(&self) -> Vec<WizardPage> {
        if self.action == InstallAction::Uninstall {
            return vec![
                WizardPage::UninstallConfirm,
                WizardPage::Installing,
                WizardPage::Complete,
            ];
        }
        let mut steps = Vec::new();
        if self.requires_maintenance() {
            steps.push(WizardPage::Maintenance);
            match self.action {
                InstallAction::Uninstall => {
                    return vec![
                        WizardPage::UninstallConfirm,
                        WizardPage::Installing,
                        WizardPage::Complete,
                    ];
                }
                InstallAction::Repair => {}
                InstallAction::Modify => {
                    steps.push(WizardPage::Options);
                }
                InstallAction::Upgrade | InstallAction::Install => {
                    if self.has_license() {
                        steps.push(WizardPage::License);
                    }
                    steps.push(WizardPage::Options);
                }
            }
        } else {
            steps.push(WizardPage::Welcome);
            if self.has_license() {
                steps.push(WizardPage::License);
            }
            steps.push(WizardPage::Options);
        }
        steps.push(WizardPage::Installing);
        steps.push(WizardPage::Complete);
        steps
    }

    fn reset_execution_state(&mut self) {
        self.progress_percent = 0;
        self.current_stage = None;
        self.cancelling = false;
        self.outcome = None;
        self.error_message = None;
        self.rolled_back = false;
        self.bytes_processed = 0;
        self.total_bytes = 0;
        self.bytes_per_second = None;
        self.eta_seconds = None;
        self.elapsed_ms = 0;
        self.stage_percent = None;
        self.last_byte_progress_ms = 0;
        self.cancel_dialog_open = false;
        self.recent_logs.clear();
        Arc::make_mut(&mut self.console_buffer).clear();
        self.stage_label = match self.action {
            InstallAction::Uninstall => "Preparing uninstallation...".to_owned(),
            InstallAction::Repair => "Preparing repair...".to_owned(),
            InstallAction::Modify => "Preparing modification...".to_owned(),
            InstallAction::Upgrade => "Preparing upgrade...".to_owned(),
            InstallAction::Install => "Preparing installation...".to_owned(),
        };
    }

    fn push_log_with(&mut self, stream: LogStream, level: LogLevel, line: String) {
        Arc::make_mut(&mut self.console_buffer).push_line(stream, level, &line);
        self.recent_logs.push(line);
    }

    #[must_use]
    pub const fn is_downgrade(&self) -> bool {
        self.existing_state.is_downgrade()
    }

    #[must_use]
    pub const fn downgrade_confirmed(&self) -> bool {
        self.downgrade_confirmed
    }

    pub fn set_downgrade_confirmed(&mut self, confirmed: bool) {
        self.downgrade_confirmed = confirmed;
    }

    #[must_use]
    pub fn has_path_entries(&self) -> bool {
        !self.manifest.path_entries.is_empty()
    }

    #[must_use]
    pub fn preflight_has_blocking_errors(&self) -> bool {
        self.path_validation
            .as_ref()
            .is_some_and(PathValidationReport::has_errors)
    }

    #[must_use]
    pub const fn path_validation(&self) -> Option<&PathValidationReport> {
        self.path_validation.as_ref()
    }

    pub fn set_path_validation(&mut self, report: PathValidationReport) {
        self.path_validation = Some(report);
    }

    pub fn revalidate_install_dir(&mut self, sys: &dyn SystemAdapter) -> &PathValidationReport {
        let opts = PathValidationOptions {
            scope: self.scope,
            required_disk_bytes: self.estimated_size_bytes(),
            check_elevation: matches!(self.scope, InstallScope::PerMachine),
            running_process_names: InstallEngine::effective_running_process_names(&self.manifest),
            ..PathValidationOptions::default()
        };
        let engine = InstallEngine::new(sys);
        let report = engine.validate_install_dir(&self.install_dir, &opts);
        self.path_validation.insert(report)
    }

    pub fn revalidate_install_dir_with_default(&mut self) -> &PathValidationReport {
        let sys = unbound_installer_win::default_system_adapter();
        self.revalidate_install_dir(sys.as_ref())
    }

    pub fn set_close_running_processes(&mut self, enabled: bool) {
        self.close_running_processes = enabled;
    }

    #[must_use]
    pub const fn close_running_processes(&self) -> bool {
        self.close_running_processes
    }

    pub fn reset_options_to_default(&mut self, sys: &dyn SystemAdapter) {
        self.scope = self.manifest.install.default_scope;
        self.install_dir = self.default_install_dir.clone();
        self.install_dir_customized = false;
        self.pending_scope_conflict = None;
        self.path_validation = None;
        self.selected_components.clear();
        for comp in &self.manifest.components {
            if comp.required || comp.default_selected {
                self.selected_components.insert(comp.id.clone());
            }
        }
        let defaults = resolve_shortcut_defaults(
            &self.manifest,
            self.action,
            None,
            sys,
            ShortcutResolveMode::Interactive,
        );
        self.create_start_menu_shortcuts = defaults.start_menu;
        self.create_desktop_shortcuts = defaults.desktop;
        self.add_to_path = self.has_path_entries();
        self.close_running_processes = false;
        self.enforce_component_invariants();
    }

    #[must_use]
    pub const fn bytes_processed(&self) -> u64 {
        self.bytes_processed
    }

    #[must_use]
    pub const fn total_bytes(&self) -> u64 {
        self.total_bytes
    }

    #[must_use]
    pub const fn bytes_per_second(&self) -> Option<u64> {
        self.bytes_per_second
    }

    #[must_use]
    pub const fn eta_seconds(&self) -> Option<u64> {
        self.eta_seconds
    }

    #[must_use]
    pub const fn elapsed_ms(&self) -> u64 {
        self.elapsed_ms
    }

    #[must_use]
    pub const fn stage_percent(&self) -> Option<u8> {
        self.stage_percent
    }

    #[must_use]
    pub const fn is_stalled(&self) -> bool {
        self.total_bytes > 0
            && self.bytes_processed < self.total_bytes
            && self.elapsed_ms.saturating_sub(self.last_byte_progress_ms) >= STALL_HINT_THRESHOLD_MS
    }

    #[must_use]
    pub fn log_count(&self) -> usize {
        self.console_buffer.len()
    }

    #[must_use]
    pub const fn log_filter_warn_error(&self) -> bool {
        self.log_filter_warn_error
    }

    pub fn set_log_filter_warn_error(&mut self, only_warn_error: bool) {
        self.log_filter_warn_error = only_warn_error;
    }

    #[must_use]
    pub const fn console_filter(&self) -> unbound_widgets::ConsoleFilter {
        if self.log_filter_warn_error {
            unbound_widgets::ConsoleFilter {
                show_stdout: true,
                show_stderr: true,
                show_system: true,
                min_level: LogLevel::Warn,
            }
        } else {
            unbound_widgets::ConsoleFilter {
                show_stdout: true,
                show_stderr: true,
                show_system: true,
                min_level: LogLevel::Trace,
            }
        }
    }

    #[must_use]
    pub fn export_logs_text(&self) -> String {
        self.console_buffer
            .export_plain_text(self.console_filter(), "")
    }

    #[must_use]
    pub const fn wipe_data_dialog_open(&self) -> bool {
        self.wipe_data_dialog_open
    }

    pub fn set_wipe_data_dialog_open(&mut self, open: bool) {
        self.wipe_data_dialog_open = open;
        if !open {
            self.wipe_data_confirmed = false;
        }
    }

    #[must_use]
    pub const fn wipe_data_confirmed(&self) -> bool {
        self.wipe_data_confirmed
    }

    pub fn set_wipe_data_confirmed(&mut self, confirmed: bool) {
        self.wipe_data_confirmed = confirmed;
    }

    #[must_use]
    pub const fn cancel_dialog_open(&self) -> bool {
        self.cancel_dialog_open
    }

    pub fn set_cancel_dialog_open(&mut self, open: bool) {
        self.cancel_dialog_open = open;
    }

    #[must_use]
    pub const fn drawer_open(&self) -> bool {
        self.drawer_open
    }

    pub fn toggle_drawer(&mut self) {
        self.drawer_open = !self.drawer_open;
    }

    pub fn set_drawer_open(&mut self, open: bool) {
        self.drawer_open = open;
    }

    #[must_use]
    pub fn has_preflight_warnings(&self) -> bool {
        self.path_validation.as_ref().is_some_and(|r| {
            r.issues
                .iter()
                .any(|i| i.severity == PathValidationSeverity::Warning)
        })
    }

    fn enforce_component_invariants(&mut self) {
        let locked_ids: Vec<String> = self
            .manifest
            .components
            .iter()
            .filter(|comp| self.is_component_locked(&comp.id))
            .map(|comp| comp.id.clone())
            .collect();
        self.selected_components.extend(locked_ids);

        let comp_map: HashMap<&str, &ComponentSpec> = self
            .manifest
            .components
            .iter()
            .map(|c| (c.id.as_str(), c))
            .collect();

        let mut queue: Vec<String> = self.selected_components.iter().cloned().collect();
        let mut idx = 0;
        while idx < queue.len() {
            let current = queue[idx].clone();
            idx += 1;
            if let Some(spec) = comp_map.get(current.as_str()) {
                for dep in &spec.depends_on {
                    if comp_map.contains_key(dep.as_str())
                        && self.selected_components.insert(dep.clone())
                    {
                        queue.push(dep.clone());
                    }
                }
            }
        }
        self.enforce_shortcut_invariants();
    }

    fn enforce_shortcut_invariants(&mut self) {
        if self.is_start_menu_shortcut_locked() {
            self.create_start_menu_shortcuts = true;
        }
        if self.is_desktop_shortcut_locked() {
            self.create_desktop_shortcuts = true;
        }
    }

    fn collect_reverse_dependents(&self, target_id: &str) -> HashSet<String> {
        let mut dependents = HashSet::new();
        let mut queue = vec![target_id.to_owned()];
        let mut idx = 0;
        while idx < queue.len() {
            let current = queue[idx].clone();
            idx += 1;
            for comp in &self.manifest.components {
                if comp.depends_on.iter().any(|dep| dep == &current)
                    && dependents.insert(comp.id.clone())
                {
                    queue.push(comp.id.clone());
                }
            }
        }
        dependents
    }
}

#[must_use]
pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;

    let value = bytes as f64;
    if value >= GIB {
        format!("{:.2} GB", value / GIB)
    } else if value >= MIB {
        format!("{:.1} MB", value / MIB)
    } else if value >= KIB {
        format!("{:.1} KB", value / KIB)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use semver::Version;
    use unbound_installer_core::{
        AppMetadata, ArpEntry, CommandOutput, ComponentSpec, FileAssociationRequest, InstallConfig,
        InstallReceipt, RegistryHive, RegistryValue, Result, ShortcutRequest, ThemeSpec,
    };

    use super::*;

    fn sample_manifest(with_license: bool) -> InstallerManifest {
        InstallerManifest {
            schema_version: unbound_installer_core::CURRENT_SCHEMA_VERSION,
            app: AppMetadata {
                id: "dev.unbound.demo".to_owned(),
                name: "Unbound Demo".to_owned(),
                version: "2.0.0".to_owned(),
                publisher: "Unbound Studio".to_owned(),
                description: Some("Modern desktop utility".to_owned()),
                homepage: None,
                support_url: None,
                license_file: None,
                license_text: with_license
                    .then(|| "MIT License\nPermission is hereby granted.".to_owned()),
                executable: "demo.exe".to_owned(),
                icon: None,
                version_probe_args: Vec::new(),
            },
            install: InstallConfig {
                scope: ScopePolicy::UserChoice,
                default_scope: InstallScope::PerUser,
                min_disk_space_bytes: 10 * 1024 * 1024,
                ..InstallConfig::default()
            },
            components: vec![
                ComponentSpec {
                    id: "core".to_owned(),
                    name: "Core Runtime".to_owned(),
                    description: Some("Essential application binaries".to_owned()),
                    required: true,
                    default_selected: true,
                    size_bytes: 20 * 1024 * 1024,
                    depends_on: Vec::new(),
                    payload_prefix: "core".to_owned(),
                    parent: None,
                },
                ComponentSpec {
                    id: "cli".to_owned(),
                    name: "CLI Tools".to_owned(),
                    description: Some("Command-line interface".to_owned()),
                    required: false,
                    default_selected: false,
                    size_bytes: 5 * 1024 * 1024,
                    depends_on: vec!["core".to_owned()],
                    payload_prefix: "cli".to_owned(),
                    parent: None,
                },
                ComponentSpec {
                    id: "shell-ext".to_owned(),
                    name: "Shell Extension".to_owned(),
                    description: Some("Explorer context menu integration".to_owned()),
                    required: false,
                    default_selected: false,
                    size_bytes: 2 * 1024 * 1024,
                    depends_on: vec!["cli".to_owned()],
                    payload_prefix: "shell".to_owned(),
                    parent: None,
                },
            ],
            storage_paths: Vec::new(),
            shortcuts: Vec::new(),
            path_entries: Vec::new(),
            file_associations: Vec::new(),
            registry_entries: Vec::new(),
            hooks: Default::default(),
            theme: ThemeSpec::default(),
        }
    }

    fn sample_receipt(version: &str) -> InstallReceipt {
        InstallReceipt {
            schema_version: unbound_installer_core::CURRENT_SCHEMA_VERSION,
            app_id: "dev.unbound.demo".to_owned(),
            app_name: "Unbound Demo".to_owned(),
            version: version.to_owned(),
            scope: InstallScope::PerUser,
            install_dir: PathBuf::from("/opt/unbound-demo"),
            installed_components: vec!["core".to_owned(), "cli".to_owned()],
            installed_files: vec![PathBuf::from("/opt/unbound-demo/demo.exe")],
            shortcuts: Vec::new(),
            shortcut_locations_offered: Vec::new(),
            path_entries: Vec::new(),
            file_associations: Vec::new(),
            registry_entries: Vec::new(),
            created_registry_keys: Vec::new(),
            arp_registered: true,
            uninstaller_path: Some(PathBuf::from("/opt/unbound-demo/uninstall.exe")),
            owns_install_dir: true,
            storage_paths: Vec::new(),
            storage_pointer_file: None,
            install_dir_cleanup_globs: Vec::new(),
            manifest_snapshot: None,
        }
    }

    #[test]
    fn fresh_install_flow_with_license() {
        let mut vm = WizardViewModel::new(
            sample_manifest(true),
            ExistingInstallState::NotInstalled,
            "/apps/demo",
        );
        assert_eq!(vm.page(), WizardPage::Welcome);
        assert_eq!(vm.step_index(), 1);
        assert_eq!(vm.total_steps(), 5);
        assert!(!vm.can_go_back());
        assert!(vm.can_go_next());

        assert!(vm.go_next());
        assert_eq!(vm.page(), WizardPage::License);
        assert_eq!(vm.step_index(), 2);
        assert!(!vm.can_go_next());

        vm.set_license_accepted(true);
        assert!(vm.can_go_next());
        assert!(vm.go_next());
        assert_eq!(vm.page(), WizardPage::Options);
        assert_eq!(vm.step_index(), 3);

        vm.set_scope(InstallScope::PerMachine, "/program-files/demo");
        assert_eq!(vm.scope(), InstallScope::PerMachine);
        assert_eq!(vm.install_dir(), Path::new("/program-files/demo"));
        vm.set_create_start_menu_shortcuts(false);
        vm.set_create_desktop_shortcuts(false);
        vm.set_add_to_path(false);

        let req = vm.build_install_request();
        assert_eq!(req.action, InstallAction::Install);
        assert_eq!(req.scope, InstallScope::PerMachine);
        assert_eq!(req.install_dir, Some(PathBuf::from("/program-files/demo")));
        assert!(!req.create_start_menu_shortcuts);
        assert!(!req.create_desktop_shortcuts);
        assert!(!req.add_to_path);
        assert!(req.allow_elevation);

        assert!(vm.go_next());
        assert_eq!(vm.page(), WizardPage::Installing);
        assert_eq!(vm.step_index(), 4);
        assert!(!vm.can_go_back());
        assert!(!vm.can_go_next());
    }

    #[test]
    fn skips_license_page_when_manifest_has_no_license() {
        let mut vm = WizardViewModel::new(
            sample_manifest(false),
            ExistingInstallState::NotInstalled,
            "/apps/demo",
        );
        assert!(!vm.has_license());
        assert_eq!(vm.total_steps(), 4);

        assert!(vm.go_next());
        assert_eq!(vm.page(), WizardPage::Options);
        assert_eq!(vm.step_index(), 2);

        assert!(vm.go_back());
        assert_eq!(vm.page(), WizardPage::Welcome);
    }

    #[test]
    fn component_dependency_toggle_sync() {
        let mut vm = WizardViewModel::new(
            sample_manifest(false),
            ExistingInstallState::NotInstalled,
            "/apps/demo",
        );
        assert!(vm.is_component_selected("core"));
        assert!(!vm.is_component_selected("cli"));
        assert!(!vm.is_component_selected("shell-ext"));

        assert!(!vm.toggle_component("core"));
        assert!(vm.is_component_selected("core"));

        assert!(vm.toggle_component("shell-ext"));
        assert!(vm.is_component_selected("shell-ext"));
        assert!(vm.is_component_selected("cli"));
        assert_eq!(vm.estimated_size_bytes(), (20 + 5 + 2) * 1024 * 1024);

        assert!(vm.toggle_component("cli"));
        assert!(!vm.is_component_selected("cli"));
        assert!(!vm.is_component_selected("shell-ext"));
        assert!(vm.is_component_selected("core"));
    }

    #[test]
    fn maintenance_branches_for_upgrade_repair_modify_and_uninstall() {
        let state = ExistingInstallState::UpgradeAvailable {
            current: Version::new(1, 0, 0),
            target: Version::new(2, 0, 0),
            receipt: Box::new(sample_receipt("1.0.0")),
        };

        let mut vm = WizardViewModel::new(sample_manifest(true), state.clone(), "/fallback");
        assert!(vm.requires_maintenance());
        assert_eq!(vm.action(), InstallAction::Upgrade);
        assert_eq!(vm.install_dir(), Path::new("/opt/unbound-demo"));
        assert!(vm.go_next());
        assert_eq!(vm.page(), WizardPage::Maintenance);
        assert!(vm.go_next());
        assert_eq!(vm.page(), WizardPage::License);

        let mut vm_repair = WizardViewModel::new(sample_manifest(true), state.clone(), "/fallback");
        assert!(vm_repair.go_next());
        vm_repair.select_maintenance_action(InstallAction::Repair);
        assert!(vm_repair.go_next());
        assert_eq!(vm_repair.page(), WizardPage::Installing);

        let mut vm_modify = WizardViewModel::new(sample_manifest(true), state.clone(), "/fallback");
        assert!(vm_modify.go_next());
        vm_modify.select_maintenance_action(InstallAction::Modify);
        assert!(vm_modify.go_next());
        assert_eq!(vm_modify.page(), WizardPage::Options);
        assert!(vm_modify.go_back());
        assert_eq!(vm_modify.page(), WizardPage::Maintenance);

        let mut vm_uninst = WizardViewModel::new(sample_manifest(true), state, "/fallback");
        assert!(vm_uninst.go_next());
        vm_uninst.select_maintenance_action(InstallAction::Uninstall);
        assert!(vm_uninst.go_next());
        assert_eq!(vm_uninst.page(), WizardPage::UninstallConfirm);
        assert!(vm_uninst.go_next());
        assert_eq!(vm_uninst.page(), WizardPage::Installing);
        vm_uninst.finish_success(InstallOutcome {
            action: InstallAction::Uninstall,
            install_dir: PathBuf::from("/opt/unbound-demo"),
            scope: InstallScope::PerUser,
            dry_run: false,
            installed_components: Vec::new(),
            installed_files: Vec::new(),
            removed_files: vec![PathBuf::from("/opt/unbound-demo/demo.exe")],
            receipt: None,
            warnings: Vec::new(),
        });
        assert_eq!(vm_uninst.page(), WizardPage::Complete);
        assert!(!vm_uninst.launch_after_finish());
    }

    #[test]
    fn progress_updates_and_error_rollback_retry_flow() {
        let mut vm = WizardViewModel::new(
            sample_manifest(false),
            ExistingInstallState::NotInstalled,
            "/apps/demo",
        );
        assert!(vm.go_next());
        assert!(vm.go_next());

        vm.apply_progress(InstallProgress::new(
            InstallStage::Extracting,
            45,
            "Extracting component core",
            Some("/apps/demo/demo.exe".to_owned()),
        ));
        assert_eq!(vm.progress_percent(), 45);
        assert_eq!(vm.current_stage(), Some(InstallStage::Extracting));
        assert_eq!(vm.recent_logs().len(), 1);
        assert!(vm.recent_logs()[0].contains("demo.exe"));

        vm.mark_cancelling();
        assert!(vm.is_cancelling());

        vm.finish_error("Installation cancelled by user", true);
        assert_eq!(vm.page(), WizardPage::Error);
        assert!(vm.rolled_back());
        assert_eq!(vm.error_message(), Some("Installation cancelled by user"));
        assert_eq!(vm.step_index(), vm.total_steps());

        assert!(vm.restart_from_error());
        assert_eq!(vm.page(), WizardPage::Options);
        assert!(vm.error_message().is_none());
    }

    #[test]
    fn component_node_expand_collapse_and_children_detection() {
        let mut manifest = sample_manifest(false);
        manifest.components = vec![
            ComponentSpec {
                id: "core".to_owned(),
                name: "Core".to_owned(),
                description: None,
                required: true,
                default_selected: true,
                size_bytes: 10 * 1024 * 1024,
                depends_on: Vec::new(),
                payload_prefix: "core".to_owned(),
                parent: None,
            },
            ComponentSpec {
                id: "sdk".to_owned(),
                name: "SDK".to_owned(),
                description: None,
                required: false,
                default_selected: true,
                size_bytes: 5 * 1024 * 1024,
                depends_on: Vec::new(),
                payload_prefix: "sdk".to_owned(),
                parent: Some("core".to_owned()),
            },
            ComponentSpec {
                id: "sdk-docs".to_owned(),
                name: "SDK Docs".to_owned(),
                description: None,
                required: false,
                default_selected: false,
                size_bytes: 2 * 1024 * 1024,
                depends_on: Vec::new(),
                payload_prefix: "sdk-docs".to_owned(),
                parent: Some("sdk".to_owned()),
            },
            ComponentSpec {
                id: "cli".to_owned(),
                name: "CLI".to_owned(),
                description: None,
                required: false,
                default_selected: false,
                size_bytes: 1024 * 1024,
                depends_on: Vec::new(),
                payload_prefix: "cli".to_owned(),
                parent: None,
            },
        ];

        let mut vm =
            WizardViewModel::new(manifest, ExistingInstallState::NotInstalled, "/apps/demo");

        assert!(vm.is_component_expanded("core"));
        assert!(vm.is_component_expanded("sdk"));
        assert!(vm.is_component_expanded("cli"));

        assert!(vm.has_child_components("core"));
        assert!(vm.has_child_components("sdk"));
        assert!(!vm.has_child_components("sdk-docs"));
        assert!(!vm.has_child_components("cli"));
        assert!(!vm.has_child_components("nonexistent"));

        vm.toggle_component_expanded("core");
        assert!(!vm.is_component_expanded("core"));
        assert!(vm.is_component_expanded("sdk"));

        vm.toggle_component_expanded("sdk");
        assert!(!vm.is_component_expanded("core"));
        assert!(!vm.is_component_expanded("sdk"));

        vm.toggle_component_expanded("core");
        assert!(vm.is_component_expanded("core"));
        assert!(!vm.is_component_expanded("sdk"));
    }

    #[test]
    fn all_components_locked_and_any_selected_behavior() {
        let mut mixed_vm = WizardViewModel::new(
            sample_manifest(false),
            ExistingInstallState::NotInstalled,
            "/apps/demo",
        );
        assert!(!mixed_vm.are_all_components_locked());
        assert!(mixed_vm.are_any_components_selected());
        assert!(!mixed_vm.are_all_components_selected());
        mixed_vm.toggle_all_components();
        assert!(mixed_vm.are_all_components_selected());
        mixed_vm.toggle_all_components();
        assert!(!mixed_vm.are_all_components_selected());
        assert!(mixed_vm.are_any_components_selected());

        let mut locked_manifest = sample_manifest(false);
        locked_manifest.components = vec![
            ComponentSpec {
                id: "core".to_owned(),
                name: "Core".to_owned(),
                description: None,
                required: true,
                default_selected: true,
                size_bytes: 10 * 1024 * 1024,
                depends_on: Vec::new(),
                payload_prefix: "core".to_owned(),
                parent: None,
            },
            ComponentSpec {
                id: "core-sub".to_owned(),
                name: "Core Sub".to_owned(),
                description: None,
                required: false,
                default_selected: false,
                size_bytes: 1024 * 1024,
                depends_on: Vec::new(),
                payload_prefix: "core-sub".to_owned(),
                parent: Some("core".to_owned()),
            },
        ];
        let mut locked_vm = WizardViewModel::new(
            locked_manifest,
            ExistingInstallState::NotInstalled,
            "/apps/demo",
        );
        assert!(locked_vm.are_all_components_locked());
        assert!(locked_vm.are_all_components_selected());
        assert!(locked_vm.are_any_components_selected());
        let before = locked_vm.selected_components();
        locked_vm.toggle_all_components();
        assert_eq!(locked_vm.selected_components(), before);

        let mut optional_manifest = sample_manifest(false);
        optional_manifest.components = vec![ComponentSpec {
            id: "extra".to_owned(),
            name: "Extra".to_owned(),
            description: None,
            required: false,
            default_selected: false,
            size_bytes: 1024 * 1024,
            depends_on: Vec::new(),
            payload_prefix: "extra".to_owned(),
            parent: None,
        }];
        let mut optional_vm = WizardViewModel::new(
            optional_manifest,
            ExistingInstallState::NotInstalled,
            "/apps/demo",
        );
        assert!(!optional_vm.are_all_components_locked());
        assert!(!optional_vm.are_any_components_selected());
        optional_vm.toggle_all_components();
        assert!(optional_vm.are_any_components_selected());
        assert!(optional_vm.are_all_components_selected());
        optional_vm.toggle_all_components();
        assert!(!optional_vm.are_any_components_selected());

        let mut empty_manifest = sample_manifest(false);
        empty_manifest.components.clear();
        let empty_vm = WizardViewModel::new(
            empty_manifest,
            ExistingInstallState::NotInstalled,
            "/apps/demo",
        );
        assert!(!empty_vm.are_all_components_locked());
        assert!(!empty_vm.are_any_components_selected());
    }

    #[test]
    fn toggle_all_and_init_preserve_required_ancestor_locked_descendants() {
        let mut manifest = sample_manifest(false);
        manifest.components = vec![
            ComponentSpec {
                id: "core".to_owned(),
                name: "Core".to_owned(),
                description: None,
                required: true,
                default_selected: true,
                size_bytes: 10 * 1024 * 1024,
                depends_on: Vec::new(),
                payload_prefix: "core".to_owned(),
                parent: None,
            },
            ComponentSpec {
                id: "core-runtime".to_owned(),
                name: "Core Runtime".to_owned(),
                description: None,
                required: false,
                default_selected: false,
                size_bytes: 4 * 1024 * 1024,
                depends_on: Vec::new(),
                payload_prefix: "core-runtime".to_owned(),
                parent: Some("core".to_owned()),
            },
            ComponentSpec {
                id: "core-runtime-symbols".to_owned(),
                name: "Core Runtime Symbols".to_owned(),
                description: None,
                required: false,
                default_selected: false,
                size_bytes: 2 * 1024 * 1024,
                depends_on: Vec::new(),
                payload_prefix: "core-runtime-symbols".to_owned(),
                parent: Some("core-runtime".to_owned()),
            },
            ComponentSpec {
                id: "optional-cli".to_owned(),
                name: "Optional CLI".to_owned(),
                description: None,
                required: false,
                default_selected: false,
                size_bytes: 1024 * 1024,
                depends_on: Vec::new(),
                payload_prefix: "optional-cli".to_owned(),
                parent: None,
            },
        ];

        let mut vm =
            WizardViewModel::new(manifest, ExistingInstallState::NotInstalled, "/apps/demo");

        assert!(!vm.are_all_components_locked());
        assert!(!vm.are_all_components_selected());
        for locked_id in ["core", "core-runtime", "core-runtime-symbols"] {
            assert!(vm.is_component_locked(locked_id));
            assert!(vm.is_component_selected(locked_id));
        }
        assert!(!vm.is_component_locked("optional-cli"));
        assert!(!vm.is_component_selected("optional-cli"));

        for _ in 0..2 {
            vm.toggle_all_components();
            assert!(vm.are_all_components_selected());
            assert!(vm.is_component_selected("optional-cli"));
            for locked_id in ["core", "core-runtime", "core-runtime-symbols"] {
                assert!(vm.is_component_locked(locked_id));
                assert!(vm.is_component_selected(locked_id));
            }

            vm.toggle_all_components();
            assert!(!vm.are_all_components_selected());
            assert!(!vm.is_component_selected("optional-cli"));
            for locked_id in ["core", "core-runtime", "core-runtime-symbols"] {
                assert!(vm.is_component_locked(locked_id));
                assert!(vm.is_component_selected(locked_id));
            }
        }
    }

    #[test]
    fn dual_shortcut_defaults_and_visibility_follow_manifest() {
        use unbound_installer_core::{ShortcutLocation, ShortcutSpec};

        let mut manifest = sample_manifest(true);
        manifest.shortcuts = vec![
            ShortcutSpec {
                name: "Demo".to_owned(),
                target: "demo.exe".to_owned(),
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
                component: None,
                default_enabled: true,
                optional: true,
            },
            ShortcutSpec {
                name: "Demo".to_owned(),
                target: "demo.exe".to_owned(),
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
                default_enabled: false,
                optional: true,
            },
        ];

        let mut vm = WizardViewModel::new(manifest, ExistingInstallState::NotInstalled, "C:\\Demo");
        assert!(vm.has_start_menu_shortcuts());
        assert!(vm.has_desktop_shortcuts());
        assert!(vm.create_start_menu_shortcuts());
        assert!(!vm.create_desktop_shortcuts());

        vm.set_create_desktop_shortcuts(true);
        vm.set_create_start_menu_shortcuts(false);
        let req = vm.build_install_request();
        assert!(!req.create_start_menu_shortcuts);
        assert!(req.create_desktop_shortcuts);
    }

    #[test]
    fn uninstall_scan_state_transitions_cleanly() {
        let manifest = sample_manifest(true);
        let mut vm = WizardViewModel::new(manifest, ExistingInstallState::NotInstalled, "C:\\Demo");
        assert_eq!(vm.uninstall_scan_state(), UninstallScanState::Idle);
        vm.mark_uninstall_scan_started();
        assert_eq!(vm.uninstall_scan_state(), UninstallScanState::Scanning);
        vm.set_uninstall_breakdown(UninstallSizeBreakdown {
            app_bytes: 1024,
            cache_bytes: 2048,
            data_bytes: 4096,
            skipped_entries: 2,
            ..UninstallSizeBreakdown::default()
        });
        assert_eq!(vm.uninstall_scan_state(), UninstallScanState::Ready);
        assert_eq!(
            vm.uninstall_breakdown().expect("breakdown").skipped_entries,
            2
        );
    }

    struct MemoryShortcutProbe {
        existing_paths: HashSet<PathBuf>,
        desktop_roots: Vec<PathBuf>,
        start_menu_roots: Vec<PathBuf>,
    }

    impl MemoryShortcutProbe {
        fn new(
            existing_paths: impl IntoIterator<Item = PathBuf>,
            desktop_roots: Vec<PathBuf>,
            start_menu_roots: Vec<PathBuf>,
        ) -> Self {
            Self {
                existing_paths: existing_paths.into_iter().collect(),
                desktop_roots,
                start_menu_roots,
            }
        }
    }

    impl SystemAdapter for MemoryShortcutProbe {
        fn env_var(&self, _name: &str) -> Option<String> {
            None
        }

        fn available_disk_space(&self, _path: &Path) -> Result<u64> {
            Ok(0)
        }

        fn is_elevated(&self) -> bool {
            false
        }

        fn relaunch_elevated(&self, _args: &[String]) -> Result<()> {
            Ok(())
        }

        fn create_dir_all(&self, _path: &Path) -> Result<()> {
            Ok(())
        }

        fn remove_dir(&self, _path: &Path) -> Result<()> {
            Ok(())
        }

        fn remove_dir_all(&self, _path: &Path) -> Result<()> {
            Ok(())
        }

        fn path_exists(&self, path: &Path) -> bool {
            self.existing_paths.contains(path)
        }

        fn is_dir(&self, _path: &Path) -> bool {
            false
        }

        fn read_file(&self, _path: &Path) -> Result<Vec<u8>> {
            Ok(Vec::new())
        }

        fn write_file(&self, _path: &Path, _content: &[u8]) -> Result<()> {
            Ok(())
        }

        fn copy_file(&self, _from: &Path, _to: &Path) -> Result<()> {
            Ok(())
        }

        fn remove_file(&self, _path: &Path) -> Result<()> {
            Ok(())
        }

        fn current_executable(&self) -> Result<PathBuf> {
            Ok(PathBuf::from("installer.exe"))
        }

        fn read_registry(
            &self,
            _hive: RegistryHive,
            _scope: InstallScope,
            _subkey: &str,
            _value_name: &str,
        ) -> Result<Option<RegistryValue>> {
            Ok(None)
        }

        fn write_registry(
            &self,
            _hive: RegistryHive,
            _scope: InstallScope,
            _subkey: &str,
            _value_name: &str,
            _value: &RegistryValue,
        ) -> Result<()> {
            Ok(())
        }

        fn delete_registry_value(
            &self,
            _hive: RegistryHive,
            _scope: InstallScope,
            _subkey: &str,
            _value_name: &str,
        ) -> Result<()> {
            Ok(())
        }

        fn delete_registry_key(
            &self,
            _hive: RegistryHive,
            _scope: InstallScope,
            _subkey: &str,
        ) -> Result<()> {
            Ok(())
        }

        fn register_arp(&self, _entry: &ArpEntry) -> Result<()> {
            Ok(())
        }

        fn unregister_arp(&self, _app_id: &str, _scope: InstallScope) -> Result<()> {
            Ok(())
        }

        fn create_shortcut(&self, _req: &ShortcutRequest) -> Result<PathBuf> {
            Ok(PathBuf::new())
        }

        fn remove_shortcut(&self, _path: &Path) -> Result<()> {
            Ok(())
        }

        fn start_menu_roots(&self, _scope: InstallScope) -> Vec<PathBuf> {
            self.start_menu_roots.clone()
        }

        fn desktop_roots(&self, _scope: InstallScope) -> Vec<PathBuf> {
            self.desktop_roots.clone()
        }

        fn add_to_path(&self, _dir: &Path, _scope: InstallScope) -> Result<bool> {
            Ok(false)
        }

        fn remove_from_path(&self, _dir: &Path, _scope: InstallScope) -> Result<bool> {
            Ok(false)
        }

        fn broadcast_environment_change(&self) -> Result<()> {
            Ok(())
        }

        fn register_file_association(&self, _req: &FileAssociationRequest) -> Result<()> {
            Ok(())
        }

        fn unregister_file_association(
            &self,
            _extension: &str,
            _prog_id: &str,
            _scope: InstallScope,
        ) -> Result<()> {
            Ok(())
        }

        fn find_running_processes(&self, _names: &[String]) -> Result<Vec<String>> {
            Ok(Vec::new())
        }

        fn run_command(
            &self,
            _program: &str,
            _args: &[String],
            _working_dir: Option<&Path>,
        ) -> Result<CommandOutput> {
            Ok(CommandOutput {
                exit_code: Some(0),
                stdout: String::new(),
                stderr: String::new(),
            })
        }
    }

    fn make_shortcut(
        name: &str,
        location: unbound_installer_core::ShortcutLocation,
        default_enabled: bool,
        optional: bool,
        component: Option<&str>,
    ) -> unbound_installer_core::ShortcutSpec {
        unbound_installer_core::ShortcutSpec {
            name: name.to_owned(),
            target: "demo.exe".to_owned(),
            arguments: None,
            description: None,
            icon: None,
            icon_index: 0,
            working_dir: None,
            app_user_model_id: None,
            categories: Vec::new(),
            startup_wm_class: None,
            terminal: false,
            location,
            component: component.map(ToOwned::to_owned),
            default_enabled,
            optional,
        }
    }

    #[test]
    fn upgrade_and_modify_inherit_shortcut_non_resurrection_and_legacy_gui_defaults() {
        use semver::Version;
        use unbound_installer_core::ShortcutLocation;

        let desktop_root = PathBuf::from("C:/Users/Alice/Desktop");
        let start_root =
            PathBuf::from("C:/Users/Alice/AppData/Roaming/Microsoft/Windows/Start Menu/Programs");
        let desktop_lnk = desktop_root.join("Demo.lnk");
        let start_lnk = start_root.join("Demo").join("Demo.lnk");

        let mut manifest = sample_manifest(false);
        manifest.shortcuts = vec![
            make_shortcut(
                "Demo",
                ShortcutLocation::StartMenuProgramFolder,
                true,
                true,
                None,
            ),
            make_shortcut("Demo", ShortcutLocation::Desktop, true, true, None),
        ];

        let mut receipt_both = sample_receipt("1.0.0");
        receipt_both.shortcuts = vec![start_lnk.clone(), desktop_lnk.clone()];
        receipt_both.shortcut_locations_offered = vec![
            ShortcutLocation::StartMenuProgramFolder,
            ShortcutLocation::Desktop,
        ];
        let probe_present = MemoryShortcutProbe::new(
            [start_lnk.clone(), desktop_lnk.clone()],
            vec![desktop_root.clone()],
            vec![start_root.clone()],
        );
        let vm_present = WizardViewModel::new_with_system(
            manifest.clone(),
            ExistingInstallState::UpgradeAvailable {
                current: Version::new(1, 0, 0),
                target: Version::new(1, 2, 0),
                receipt: Box::new(receipt_both.clone()),
            },
            "C:/Demo",
            &probe_present,
        );
        assert!(vm_present.create_start_menu_shortcuts());
        assert!(vm_present.create_desktop_shortcuts());

        let probe_deleted_desktop = MemoryShortcutProbe::new(
            [start_lnk.clone()],
            vec![desktop_root.clone()],
            vec![start_root.clone()],
        );
        let vm_upgrade_deleted = WizardViewModel::new_with_system(
            manifest.clone(),
            ExistingInstallState::UpgradeAvailable {
                current: Version::new(1, 0, 0),
                target: Version::new(1, 2, 0),
                receipt: Box::new(receipt_both.clone()),
            },
            "C:/Demo",
            &probe_deleted_desktop,
        );
        assert!(vm_upgrade_deleted.create_start_menu_shortcuts());
        assert!(!vm_upgrade_deleted.create_desktop_shortcuts());

        let mut vm_modify_deleted = WizardViewModel::new_with_system(
            manifest.clone(),
            ExistingInstallState::SameVersion {
                version: Version::new(1, 2, 0),
                receipt: Box::new(receipt_both),
            },
            "C:/Demo",
            &probe_deleted_desktop,
        );
        vm_modify_deleted.select_maintenance_action(InstallAction::Modify);
        assert!(vm_modify_deleted.create_start_menu_shortcuts());
        assert!(!vm_modify_deleted.create_desktop_shortcuts());

        let mut receipt_opted_out = sample_receipt("1.0.0");
        receipt_opted_out.shortcuts = vec![start_lnk.clone()];
        receipt_opted_out.shortcut_locations_offered = vec![
            ShortcutLocation::StartMenuProgramFolder,
            ShortcutLocation::Desktop,
        ];
        let vm_opted_out = WizardViewModel::new_with_system(
            manifest.clone(),
            ExistingInstallState::UpgradeAvailable {
                current: Version::new(1, 0, 0),
                target: Version::new(1, 2, 0),
                receipt: Box::new(receipt_opted_out),
            },
            "C:/Demo",
            &probe_deleted_desktop,
        );
        assert!(vm_opted_out.create_start_menu_shortcuts());
        assert!(!vm_opted_out.create_desktop_shortcuts());

        let mut receipt_legacy = sample_receipt("1.0.0");
        receipt_legacy.shortcuts = vec![start_lnk];
        receipt_legacy.shortcut_locations_offered = Vec::new();
        let mut vm_legacy = WizardViewModel::new_with_system(
            manifest,
            ExistingInstallState::UpgradeAvailable {
                current: Version::new(1, 0, 0),
                target: Version::new(1, 2, 0),
                receipt: Box::new(receipt_legacy),
            },
            "C:/Demo",
            &probe_deleted_desktop,
        );
        assert!(vm_legacy.create_start_menu_shortcuts());
        assert!(vm_legacy.create_desktop_shortcuts());
        vm_legacy.set_create_desktop_shortcuts(false);
        assert!(!vm_legacy.create_desktop_shortcuts());
    }

    #[test]
    fn required_shortcuts_lock_checkbox_and_mixed_only_controls_optional() {
        use unbound_installer_core::ShortcutLocation;

        let mut manifest = sample_manifest(false);
        manifest.shortcuts = vec![
            make_shortcut(
                "Demo Core",
                ShortcutLocation::StartMenuProgramFolder,
                true,
                false,
                Some("core"),
            ),
            make_shortcut(
                "Demo CLI",
                ShortcutLocation::StartMenuProgramFolder,
                true,
                true,
                Some("cli"),
            ),
            make_shortcut("Demo", ShortcutLocation::Desktop, false, false, None),
        ];

        let mut vm = WizardViewModel::new(manifest, ExistingInstallState::NotInstalled, "C:/Demo");
        assert!(vm.toggle_component("cli"));
        assert_eq!(
            vm.start_menu_shortcut_requirement(),
            ShortcutRequirement::Mixed
        );
        assert!(!vm.is_start_menu_shortcut_locked());
        assert_eq!(
            vm.desktop_shortcut_requirement(),
            ShortcutRequirement::AllRequired
        );
        assert!(vm.is_desktop_shortcut_locked());
        assert!(vm.create_desktop_shortcuts());

        vm.set_create_desktop_shortcuts(false);
        assert!(vm.create_desktop_shortcuts());

        vm.set_create_start_menu_shortcuts(false);
        assert!(!vm.create_start_menu_shortcuts());
        let req = vm.build_install_request();
        assert!(!req.create_start_menu_shortcuts);
        assert!(req.create_desktop_shortcuts);

        assert!(vm.toggle_component("cli"));
        assert_eq!(
            vm.start_menu_shortcut_requirement(),
            ShortcutRequirement::AllRequired
        );
        assert!(vm.is_start_menu_shortcut_locked());
        assert!(vm.create_start_menu_shortcuts());
        vm.set_create_start_menu_shortcuts(false);
        assert!(vm.create_start_menu_shortcuts());
    }

    #[test]
    fn build_install_request_populates_full_elevation_args_roundtrip() {
        use unbound_installer_core::{RuntimeCliArgs, ShortcutLocation};

        let mut manifest = sample_manifest(false);
        manifest.shortcuts = vec![
            make_shortcut(
                "Demo",
                ShortcutLocation::StartMenuProgramFolder,
                true,
                true,
                None,
            ),
            make_shortcut("Demo", ShortcutLocation::Desktop, true, true, None),
        ];

        let mut vm = WizardViewModel::new(manifest, ExistingInstallState::NotInstalled, "C:/Demo");
        vm.set_scope(InstallScope::PerMachine, "C:/Program Files/Unbound Demo");
        vm.set_install_dir("D:/Apps/Unbound Demo");
        assert!(vm.toggle_component("shell-ext"));
        vm.set_create_start_menu_shortcuts(true);
        vm.set_create_desktop_shortcuts(false);
        vm.set_add_to_path(false);
        vm.apply_initial_action(InstallAction::Upgrade);
        vm.finish_error_with_processes("running", false, vec!["demo.exe".to_owned()]);
        assert!(vm.retry_with_close_running());

        let req = vm.build_install_request();
        assert!(req.allow_elevation);
        assert!(!req.elevation_args.is_empty());

        let parsed = RuntimeCliArgs::parse_args(&req.elevation_args)
            .expect("elevation_args must parse cleanly with RuntimeCliArgs");
        assert!(parsed.silent);
        assert_eq!(parsed.action, Some(InstallAction::Upgrade));
        assert_eq!(parsed.scope, Some(InstallScope::PerMachine));
        assert_eq!(parsed.dir, Some(PathBuf::from("D:/Apps/Unbound Demo")));
        assert_eq!(
            parsed.components,
            Some(vec![
                "core".to_owned(),
                "cli".to_owned(),
                "shell-ext".to_owned(),
            ])
        );
        assert_eq!(parsed.start_menu_shortcut, Some(true));
        assert_eq!(parsed.desktop_shortcut, Some(false));
        assert!(parsed.no_path);
        assert!(parsed.close_running);

        vm.apply_initial_action(InstallAction::Uninstall);
        vm.set_remove_cache(false);
        vm.set_remove_data(true);
        let uninstall_req = vm.build_install_request();
        let parsed_uninstall = RuntimeCliArgs::parse_args(&uninstall_req.elevation_args)
            .expect("uninstall elevation_args must parse cleanly");
        assert!(parsed_uninstall.silent);
        assert_eq!(parsed_uninstall.action, Some(InstallAction::Uninstall));
        assert!(parsed_uninstall.keep_cache);
        assert!(parsed_uninstall.remove_data);
    }

    #[test]
    fn bg01_disabled_reason_tracks_license_and_preflight_blockers() {
        use crate::i18n::Locale;
        let s = UiStrings::for_locale(Locale::EnUs);
        let mut vm = WizardViewModel::new(
            sample_manifest(true),
            ExistingInstallState::NotInstalled,
            "C:/Demo",
        );
        assert!(vm.go_next());
        assert!(!vm.can_go_next());
        assert_eq!(
            vm.disabled_reason(&s).as_deref(),
            Some(s.disabled_reason_license)
        );

        vm.set_license_accepted(true);
        assert!(vm.can_go_next());
        assert!(vm.disabled_reason(&s).is_none());

        assert!(vm.go_next());
        vm.set_install_dir("");
        assert!(!vm.can_go_next());
        assert_eq!(
            vm.disabled_reason(&s).as_deref(),
            Some(s.disabled_reason_invalid_dir)
        );
    }

    #[test]
    fn bg03_preflight_validation_blocks_error_and_allows_warning() {
        use unbound_installer_core::{PathValidationCode, PathValidationIssue};
        let mut vm = WizardViewModel::new(
            sample_manifest(false),
            ExistingInstallState::NotInstalled,
            "C:/Demo",
        );
        assert!(vm.go_next());

        let err_report = PathValidationReport {
            issues: vec![PathValidationIssue {
                code: PathValidationCode::InsufficientDiskSpace,
                severity: PathValidationSeverity::Error,
                required_bytes: Some(100),
                available_bytes: Some(10),
                conflicting_processes: Vec::new(),
            }],
            available_disk_bytes: Some(10),
            required_disk_bytes: 100,
            running_processes: Vec::new(),
        };
        vm.set_path_validation(err_report);
        assert!(vm.preflight_has_blocking_errors());
        assert!(!vm.can_go_next());

        let warn_report = PathValidationReport {
            issues: vec![PathValidationIssue {
                code: PathValidationCode::DiskSpaceCheckUnavailable,
                severity: PathValidationSeverity::Warning,
                required_bytes: Some(100),
                available_bytes: None,
                conflicting_processes: Vec::new(),
            }],
            available_disk_bytes: None,
            required_disk_bytes: 100,
            running_processes: Vec::new(),
        };
        vm.set_path_validation(warn_report);
        assert!(!vm.preflight_has_blocking_errors());
        assert!(vm.has_preflight_warnings());
        assert!(vm.can_go_next());
    }

    #[test]
    fn bg04_downgrade_requires_explicit_confirmation_and_sets_request_flag() {
        use semver::Version;
        let state = ExistingInstallState::DowngradeDetected {
            current: Version::new(2, 0, 0),
            target: Version::new(1, 0, 0),
            receipt: Box::new(sample_receipt("2.0.0")),
        };
        let mut vm = WizardViewModel::new(sample_manifest(false), state, "C:/Demo");
        assert!(vm.is_downgrade());
        assert!(!vm.can_go_next());
        assert!(!vm.build_install_request().allow_downgrade);

        vm.set_downgrade_confirmed(true);
        assert!(vm.can_go_next());
        assert!(vm.build_install_request().allow_downgrade);
    }

    #[test]
    fn bg05_progress_telemetry_and_stall_detection() {
        let mut vm = WizardViewModel::new(
            sample_manifest(false),
            ExistingInstallState::NotInstalled,
            "C:/Demo",
        );
        assert!(vm.go_next());
        assert!(vm.go_next());

        let p1 = InstallProgress::new(InstallStage::Extracting, 20, "Extracting", None)
            .with_bytes(1024, 4096)
            .with_rate_and_eta(Some(512), Some(6))
            .with_elapsed_ms(2_000)
            .with_stage_percent(25);
        vm.apply_progress(p1);
        assert_eq!(vm.bytes_processed(), 1024);
        assert_eq!(vm.total_bytes(), 4096);
        assert_eq!(vm.bytes_per_second(), Some(512));
        assert_eq!(vm.eta_seconds(), Some(6));
        assert_eq!(vm.stage_percent(), Some(25));
        assert!(!vm.is_stalled());

        let stalled = InstallProgress::new(InstallStage::Extracting, 20, "Extracting", None)
            .with_bytes(1024, 4096)
            .with_elapsed_ms(20_000);
        vm.apply_progress(stalled);
        assert!(vm.is_stalled());
    }

    #[test]
    fn bg06_logs_do_not_truncate_at_200_and_filter_exports() {
        let mut vm = WizardViewModel::new(
            sample_manifest(false),
            ExistingInstallState::NotInstalled,
            "C:/Demo",
        );
        assert!(vm.go_next());
        assert!(vm.go_next());

        for idx in 0..250 {
            vm.apply_progress(InstallProgress::new(
                InstallStage::Extracting,
                50,
                format!("line-{idx}"),
                None,
            ));
        }
        assert_eq!(vm.log_count(), 250);
        assert_eq!(vm.recent_logs().len(), 250);

        vm.finish_error("boom", true);
        assert_eq!(vm.log_count(), 251);
        vm.set_log_filter_warn_error(true);
        let filtered = vm.export_logs_text();
        assert!(filtered.contains("boom"));
        assert!(!filtered.contains("line-0"));
    }

    #[test]
    fn bg08_bg09_bg10_bg11_bg13_bg14_bg15_state_transitions() {
        use semver::Version;

        let mut vm = WizardViewModel::new(
            sample_manifest(false),
            ExistingInstallState::NotInstalled,
            "C:/Default",
        );
        vm.set_wipe_data_dialog_open(true);
        vm.set_wipe_data_confirmed(true);
        vm.set_wipe_data_dialog_open(false);
        assert!(!vm.wipe_data_confirmed());

        vm.set_cancel_dialog_open(true);
        assert!(vm.cancel_dialog_open());
        vm.set_cancel_dialog_open(false);
        assert!(!vm.cancel_dialog_open());

        assert!(!vm.has_path_entries());
        assert!(!vm.add_to_path());

        vm.set_install_dir("D:/Custom/Demo");
        assert!(vm.is_install_dir_customized());
        vm.set_scope(InstallScope::PerMachine, "C:/Program Files/Demo");
        assert_eq!(vm.install_dir(), Path::new("D:/Custom/Demo"));
        assert!(vm.pending_scope_conflict().is_some());
        vm.keep_custom_dir();
        assert_eq!(vm.install_dir(), Path::new("D:/Custom/Demo"));
        assert!(vm.pending_scope_conflict().is_none());

        vm.set_scope(InstallScope::PerUser, "C:/Users/Alice/Demo");
        assert!(vm.pending_scope_conflict().is_some());
        vm.use_scope_default_dir();
        assert_eq!(vm.install_dir(), Path::new("C:/Users/Alice/Demo"));
        assert!(!vm.is_install_dir_customized());

        let probe = MemoryShortcutProbe::new([], Vec::new(), Vec::new());
        vm.set_install_dir("E:/Temp/Demo");
        vm.reset_options_to_default(&probe);
        assert_eq!(vm.install_dir(), Path::new("C:/Default"));
        assert!(!vm.is_install_dir_customized());

        vm.mark_uninstall_scan_failed();
        assert_eq!(vm.uninstall_scan_state(), UninstallScanState::Failed);
        vm.retry_uninstall_scan();
        assert_eq!(vm.uninstall_scan_state(), UninstallScanState::Idle);

        let mut repair_vm = WizardViewModel::new(
            sample_manifest(false),
            ExistingInstallState::SameVersion {
                version: Version::new(1, 0, 0),
                receipt: Box::new(sample_receipt("1.0.0")),
            },
            "C:/Demo",
        );
        assert!(repair_vm.go_next());
        repair_vm.select_maintenance_action(InstallAction::Repair);
        assert!(repair_vm.go_next());
        repair_vm.finish_error("transient", false);
        assert_eq!(repair_vm.page(), WizardPage::Error);
        assert!(repair_vm.restart_from_error());
        assert_eq!(repair_vm.page(), WizardPage::Installing);
    }

    #[test]
    fn apply_progress_batch_reuses_console_buffer_and_detects_urgent_transitions() {
        let mut vm = WizardViewModel::new(
            sample_manifest(false),
            ExistingInstallState::NotInstalled,
            r"C:\Apps\Demo",
        );

        let prev_frame_buf = Arc::clone(vm.console_buffer());
        assert_eq!(Arc::strong_count(vm.console_buffer()), 2);

        let first_batch: Vec<InstallProgress> = (0..100)
            .map(|i| {
                InstallProgress::new(
                    InstallStage::Extracting,
                    (i / 2) as u8,
                    "Extracting files...",
                    Some(format!("file_{i}.bin")),
                )
            })
            .collect();
        assert!(vm.apply_progress_batch(first_batch));
        assert_eq!(prev_frame_buf.len(), 0);
        assert_eq!(vm.console_buffer().len(), 100);
        assert_eq!(vm.recent_logs().len(), 100);
        assert_eq!(vm.stage_label(), "Extracting files...");
        assert_eq!(vm.progress_percent(), 49);

        let mid_batch: Vec<InstallProgress> = (100..150)
            .map(|i| {
                InstallProgress::new(
                    InstallStage::Extracting,
                    60,
                    "Extracting files...",
                    Some(format!("file_{i}.bin")),
                )
            })
            .collect();
        assert!(!vm.apply_progress_batch(mid_batch));
        assert_eq!(vm.console_buffer().len(), 150);
        assert_eq!(vm.recent_logs().len(), 150);

        assert!(vm.apply_progress_batch(vec![InstallProgress::new(
            InstallStage::Extracting,
            100,
            "Extracting files...",
            None,
        )]));
        assert!(vm.apply_progress_batch(vec![InstallProgress::new(
            InstallStage::CreatingShortcuts,
            100,
            "Configuring shortcuts...",
            None,
        )]));
        assert_eq!(vm.stage_label(), "Configuring shortcuts...");
        assert_eq!(vm.console_buffer().len(), 152);
    }
}
