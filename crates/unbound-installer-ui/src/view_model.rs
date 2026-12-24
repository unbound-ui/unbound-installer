//! 无头安装向导状态机（`WizardViewModel`），与图形渲染完全解耦。
//!
//! 负责管理页面流转、许可协议确认、作用域与目录选择、组件依赖联动勾选、
//! 维护模式（升级/修复/修改/卸载）分支、实时安装进度日志以及完成/失败回滚状态。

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

/// 大文件长时间无字节推进时触发停滞提示的阈值（毫秒）。
const STALL_HINT_THRESHOLD_MS: u64 = 15_000;

/// 安装向导页面枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WizardPage {
    /// 欢迎页：展示应用名称、版本、发布者、简介及既有安装检测提示。
    Welcome,
    /// 维护页：检测到同版本或旧版本时，选择 Upgrade / Repair / Modify / Uninstall。
    Maintenance,
    /// 许可协议页：清单包含 `license_text` 时展示协议并要求勾选同意。
    License,
    /// 安装选项页：配置安装范围、目录、快捷方式/PATH 与可选组件。
    Options,
    /// 卸载确认页：展示软件本体、缓存与用户数据分类大小并确认清理选项。
    UninstallConfirm,
    /// 安装执行页：实时展示阶段、进度条、最近日志并支持取消。
    Installing,
    /// 完成页：展示成功摘要、可选启动应用勾选项与 Finish 按钮。
    Complete,
    /// 错误页：展示错误明细、回滚状态并支持 Retry 或 Close。
    Error,
}

impl WizardPage {
    /// 返回页面对应的英文标题。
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

/// 卸载确认页后台异步磁盘体积扫描状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UninstallScanState {
    /// 尚未触发扫描。
    #[default]
    Idle,
    /// 后台线程正在异步扫描磁盘占用。
    Scanning,
    /// 扫描已完成并已回填去重体积明细。
    Ready,
    /// 扫描失败（无法取得体积明细）。
    Failed,
}

/// 与渲染解耦的安装向导视图模型与状态机。
#[derive(Debug, Clone)]
pub struct WizardViewModel {
    /// 解析后的安装清单。
    manifest: InstallerManifest,
    /// 启动时探测到的目标环境已有安装状态。
    existing_state: ExistingInstallState,
    /// 当前所在向导页面。
    page: WizardPage,
    /// 当前选定的生命周期动作。
    action: InstallAction,
    /// 用户是否已勾选同意许可协议。
    license_accepted: bool,
    /// 当前选定的安装作用域。
    scope: InstallScope,
    /// 当前目标安装目录。
    install_dir: PathBuf,
    /// 已勾选的组件 ID 集合。
    selected_components: HashSet<String>,
    /// 是否创建清单声明的开始菜单快捷方式（含应用子文件夹）。
    create_start_menu_shortcuts: bool,
    /// 是否创建清单声明的桌面快捷方式。
    create_desktop_shortcuts: bool,
    /// 是否将清单声明的目录加入 PATH。
    add_to_path: bool,
    /// 安装完成后是否启动主应用。
    launch_after_finish: bool,
    /// 当前安装进度百分比（0..=100）。
    progress_percent: u8,
    /// 最近一次上报的安装阶段。
    current_stage: Option<InstallStage>,
    /// 当前阶段展示文案。
    stage_label: String,
    /// 最近收到的安装日志列表。
    recent_logs: Vec<String>,
    /// 供高性能虚拟化终端控件绑定的共享 ANSI 日志环形缓冲区。
    console_buffer: Arc<ConsoleBuffer>,
    /// 是否已请求取消安装。
    cancelling: bool,
    /// 成功执行后的结果摘要。
    outcome: Option<InstallOutcome>,
    /// 失败时的错误文案。
    error_message: Option<String>,
    /// 失败时事务是否已执行回滚。
    rolled_back: bool,
    /// 卸载时是否一并清理缓存目录（默认 `true`）。
    remove_cache: bool,
    /// 卸载时是否一并清理用户数据目录（默认 `false`）。
    remove_data: bool,
    /// 可选的卸载前分类磁盘体积明细。
    uninstall_breakdown: Option<UninstallSizeBreakdown>,
    /// 卸载前后台异步磁盘体积扫描状态。
    uninstall_scan_state: UninstallScanState,
    /// 树形组件列表是否处于展开状态。
    components_tree_expanded: bool,
    /// 已折叠的组件节点 ID 集合（默认空，即所有节点默认展开）。
    collapsed_components: HashSet<String>,
    /// 通过 `WizardExtension` 注册的自定义向导页列表。
    custom_pages: Vec<CustomPageSpec>,
    /// 当前正在展示的自定义页面 ID；为 `None` 时展示内置 [`WizardPage`]。
    active_custom_page: Option<String>,
    /// 阻塞本次操作的运行中进程名列表（非空时错误页提供“关闭程序并重试”按钮）。
    blocking_processes: Vec<String>,
    /// 下次执行安装/卸载时是否自动关闭阻塞进程。
    close_running_processes: bool,
    /// BG-04：降级检测时用户是否已显式勾选知情确认。
    downgrade_confirmed: bool,
    /// BG-15：初始默认安装目录（用于恢复默认与作用域对比）。
    default_install_dir: PathBuf,
    /// BG-15：用户是否手动修改过安装目录。
    install_dir_customized: bool,
    /// BG-15：切换作用域时保留了自定义目录后的待确认冲突 `(新作用域, 该作用域默认目录)`。
    pending_scope_conflict: Option<(InstallScope, PathBuf)>,
    /// BG-03：安装目录前置环境校验报告。
    path_validation: Option<PathValidationReport>,
    /// BG-05：累计已处理字节数。
    bytes_processed: u64,
    /// BG-05：总字节数。
    total_bytes: u64,
    /// BG-05：平滑速率（B/s）。
    bytes_per_second: Option<u64>,
    /// BG-05：预估剩余秒数。
    eta_seconds: Option<u64>,
    /// BG-05：已耗时（毫秒）。
    elapsed_ms: u64,
    /// BG-05：当前阶段子进度（0..=100）。
    stage_percent: Option<u8>,
    /// BG-05：上次字节数推进时的已耗时时间戳（毫秒），用于停滞提示判定。
    last_byte_progress_ms: u64,
    /// BG-06：日志区是否仅显示警告与错误。
    log_filter_warn_error: bool,
    /// BG-08：清理用户数据高危卸载二次确认对话框是否打开。
    wipe_data_dialog_open: bool,
    /// BG-08：高危卸载对话框内确认复选框状态。
    wipe_data_confirmed: bool,
    /// BG-09：取消与回滚确认对话框是否打开。
    cancel_dialog_open: bool,
    /// Variant B：底部详情/日志折叠抽屉是否展开。
    drawer_open: bool,
}

impl WizardViewModel {
    /// 使用安装清单、既有安装状态与默认安装目录初始化向导状态机。
    ///
    /// 默认使用当前平台的 `default_system_adapter()` 调用 `resolve_shortcut_defaults(..., ShortcutResolveMode::Interactive)`，
    /// 在 Upgrade / Repair / Modify 场景下落实“磁盘实存不复活”与历史旧收据 GUI 过渡策略。
    #[must_use]
    pub fn new(
        manifest: InstallerManifest,
        existing_state: ExistingInstallState,
        default_dir: impl Into<PathBuf>,
    ) -> Self {
        let sys = unbound_installer_win::default_system_adapter();
        Self::new_with_system(manifest, existing_state, default_dir, sys.as_ref())
    }

    /// 使用显式注入的 `SystemAdapter` 初始化向导状态机（供宿主或单测精确控制磁盘与根目录探测）。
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

        // 根据既有安装状态推导默认生命周期动作，并尽量继承已有收据的组件与作用域。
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

    /// 显式应用快捷方式默认启用状态并立即执行全必选锁定不变量。
    pub fn apply_shortcut_defaults(&mut self, defaults: ResolvedShortcutDefaults) {
        self.create_start_menu_shortcuts = defaults.start_menu;
        self.create_desktop_shortcuts = defaults.desktop;
        self.enforce_shortcut_invariants();
    }

    /// 应用启动器指定的初始生命周期动作（例如双击 `uninstall.exe` 时直接切入卸载确认页）。
    pub fn apply_initial_action(&mut self, action: InstallAction) {
        self.action = action;
        if action == InstallAction::Uninstall {
            self.page = WizardPage::UninstallConfirm;
            self.stage_label = "Preparing uninstallation...".to_owned();
        }
    }

    /// 注入卸载前计算完成的分类磁盘体积明细，并将异步扫描状态置为就绪。
    pub fn set_uninstall_breakdown(&mut self, breakdown: UninstallSizeBreakdown) {
        self.uninstall_breakdown = Some(breakdown);
        self.uninstall_scan_state = UninstallScanState::Ready;
    }

    /// 返回卸载前分类磁盘体积明细引用。
    #[must_use]
    pub const fn uninstall_breakdown(&self) -> Option<&UninstallSizeBreakdown> {
        self.uninstall_breakdown.as_ref()
    }

    /// 返回卸载前后台异步体积扫描状态。
    #[must_use]
    pub const fn uninstall_scan_state(&self) -> UninstallScanState {
        self.uninstall_scan_state
    }

    /// 标记后台异步磁盘体积扫描已启动。
    pub fn mark_uninstall_scan_started(&mut self) {
        if self.uninstall_breakdown.is_none() {
            self.uninstall_scan_state = UninstallScanState::Scanning;
        }
    }

    /// 标记后台异步磁盘体积扫描失败。
    pub fn mark_uninstall_scan_failed(&mut self) {
        if self.uninstall_breakdown.is_none() {
            self.uninstall_scan_state = UninstallScanState::Failed;
        }
    }

    /// 重置卸载体积扫描状态，允许在扫描失败后重新触发后台扫描。
    pub fn retry_uninstall_scan(&mut self) {
        self.uninstall_breakdown = None;
        self.uninstall_scan_state = UninstallScanState::Idle;
    }

    /// 返回卸载时是否清理缓存目录。
    #[must_use]
    pub const fn remove_cache(&self) -> bool {
        self.remove_cache
    }

    /// 设置卸载时是否清理缓存目录。
    pub fn set_remove_cache(&mut self, enabled: bool) {
        self.remove_cache = enabled;
    }

    /// 返回卸载时是否清理用户数据目录。
    #[must_use]
    pub const fn remove_data(&self) -> bool {
        self.remove_data
    }

    /// 设置卸载时是否清理用户数据目录。
    pub fn set_remove_data(&mut self, enabled: bool) {
        self.remove_data = enabled;
    }

    /// 返回树形组件列表当前是否展开。
    #[must_use]
    pub const fn is_components_tree_expanded(&self) -> bool {
        self.components_tree_expanded
    }

    /// 切换树形组件列表的展开/折叠状态。
    pub fn toggle_components_tree_expanded(&mut self) {
        self.components_tree_expanded = !self.components_tree_expanded;
    }

    /// 返回指定组件节点当前是否处于展开状态（默认全部展开）。
    #[must_use]
    pub fn is_component_expanded(&self, id: &str) -> bool {
        !self.collapsed_components.contains(id)
    }

    /// 切换指定组件节点的展开/折叠状态。
    pub fn toggle_component_expanded(&mut self, id: &str) {
        if !self.collapsed_components.remove(id) {
            self.collapsed_components.insert(id.to_owned());
        }
    }

    /// 判断指定组件是否存在直接子组件。
    #[must_use]
    pub fn has_child_components(&self, id: &str) -> bool {
        self.manifest
            .components
            .iter()
            .any(|comp| comp.parent.as_deref() == Some(id))
    }

    /// 判断清单是否非空且所有组件均被锁定（全必选或被必选祖先/依赖锁定）。
    #[must_use]
    pub fn are_all_components_locked(&self) -> bool {
        !self.manifest.components.is_empty()
            && self
                .manifest
                .components
                .iter()
                .all(|comp| self.is_component_locked(&comp.id))
    }

    /// 判断当前是否至少选中了一个组件。
    #[must_use]
    pub fn are_any_components_selected(&self) -> bool {
        !self.selected_components.is_empty()
    }

    /// 判断清单中的全部组件是否均已被选中。
    #[must_use]
    pub fn are_all_components_selected(&self) -> bool {
        !self.manifest.components.is_empty()
            && self
                .manifest
                .components
                .iter()
                .all(|comp| self.selected_components.contains(&comp.id))
    }

    /// 点击树形组件根节点复选框：未全选时一键全选，已全选时仅保留被锁定的组件。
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

    /// 判断当前安装目录文本是否通过跨平台路径合法性校验。
    #[must_use]
    pub fn is_install_dir_valid(&self) -> bool {
        let raw = self.install_dir.to_string_lossy();
        unbound_widgets::path_picker::validate_path(&raw).is_ok()
    }

    /// 返回当前所在向导页面。
    #[must_use]
    pub const fn page(&self) -> WizardPage {
        self.page
    }

    /// 返回安装清单只读引用。
    #[must_use]
    pub const fn manifest(&self) -> &InstallerManifest {
        &self.manifest
    }

    /// 返回探测到的既有安装状态。
    #[must_use]
    pub const fn existing_state(&self) -> &ExistingInstallState {
        &self.existing_state
    }

    /// 返回当前选定的安装动作。
    #[must_use]
    pub const fn action(&self) -> InstallAction {
        self.action
    }

    /// 返回用户是否已接受许可协议。
    #[must_use]
    pub const fn license_accepted(&self) -> bool {
        self.license_accepted
    }

    /// 返回当前安装作用域。
    #[must_use]
    pub const fn scope(&self) -> InstallScope {
        self.scope
    }

    /// 返回当前安装目录。
    #[must_use]
    pub fn install_dir(&self) -> &Path {
        &self.install_dir
    }

    /// 返回按清单顺序排列的已勾选组件 ID 列表。
    #[must_use]
    pub fn selected_components(&self) -> Vec<String> {
        self.manifest
            .components
            .iter()
            .filter(|c| self.selected_components.contains(&c.id))
            .map(|c| c.id.clone())
            .collect()
    }

    /// 查询指定组件当前是否处于勾选状态。
    #[must_use]
    pub fn is_component_selected(&self, id: &str) -> bool {
        self.selected_components.contains(id)
    }

    /// 评估当前选中组件集合下开始菜单快捷方式的必选/可选组合状态。
    #[must_use]
    pub fn start_menu_shortcut_requirement(&self) -> ShortcutRequirement {
        let selected = self.selected_components();
        self.manifest
            .start_menu_shortcut_requirement(Some(&selected))
    }

    /// 评估当前选中组件集合下桌面快捷方式的必选/可选组合状态。
    #[must_use]
    pub fn desktop_shortcut_requirement(&self) -> ShortcutRequirement {
        let selected = self.selected_components();
        self.manifest.desktop_shortcut_requirement(Some(&selected))
    }

    /// 判断当前选中组件下是否激活了开始菜单快捷方式条目。
    #[must_use]
    pub fn has_start_menu_shortcuts(&self) -> bool {
        self.start_menu_shortcut_requirement().has_any()
    }

    /// 判断当前选中组件下是否激活了桌面快捷方式条目。
    #[must_use]
    pub fn has_desktop_shortcuts(&self) -> bool {
        self.desktop_shortcut_requirement().has_any()
    }

    /// 判断开始菜单快捷方式复选框是否因全为 `optional = false` 而锁定为强制勾选且禁用。
    #[must_use]
    pub fn is_start_menu_shortcut_locked(&self) -> bool {
        self.start_menu_shortcut_requirement().is_locked_required()
    }

    /// 判断桌面快捷方式复选框是否因全为 `optional = false` 而锁定为强制勾选且禁用。
    #[must_use]
    pub fn is_desktop_shortcut_locked(&self) -> bool {
        self.desktop_shortcut_requirement().is_locked_required()
    }

    /// 返回是否创建开始菜单快捷方式。
    #[must_use]
    pub const fn create_start_menu_shortcuts(&self) -> bool {
        self.create_start_menu_shortcuts
    }

    /// 返回是否创建桌面快捷方式。
    #[must_use]
    pub const fn create_desktop_shortcuts(&self) -> bool {
        self.create_desktop_shortcuts
    }

    /// 返回是否更新 PATH 环境变量。
    #[must_use]
    pub const fn add_to_path(&self) -> bool {
        self.add_to_path
    }

    /// 返回完成后是否启动主应用。
    #[must_use]
    pub const fn launch_after_finish(&self) -> bool {
        self.launch_after_finish
    }

    /// 返回当前安装进度百分比（0..=100）。
    #[must_use]
    pub const fn progress_percent(&self) -> u8 {
        self.progress_percent
    }

    /// 返回当前安装阶段枚举。
    #[must_use]
    pub const fn current_stage(&self) -> Option<InstallStage> {
        self.current_stage
    }

    /// 返回当前安装阶段展示文案。
    #[must_use]
    pub fn stage_label(&self) -> &str {
        &self.stage_label
    }

    /// 返回最近记录的安装日志切片。
    #[must_use]
    pub fn recent_logs(&self) -> &[String] {
        &self.recent_logs
    }

    /// 返回共享 ANSI 控制台日志缓冲区（供 `TerminalViewDesc::with_buffer` 零拷贝绑定）。
    #[must_use]
    pub const fn console_buffer(&self) -> &Arc<ConsoleBuffer> {
        &self.console_buffer
    }

    /// 返回当前是否正在取消安装。
    #[must_use]
    pub const fn is_cancelling(&self) -> bool {
        self.cancelling
    }

    /// 返回安装成功后的结果摘要。
    #[must_use]
    pub const fn outcome(&self) -> Option<&InstallOutcome> {
        self.outcome.as_ref()
    }

    /// 返回失败页的错误说明文案。
    #[must_use]
    pub fn error_message(&self) -> Option<&str> {
        self.error_message.as_deref()
    }

    /// 返回失败时事务是否已回滚。
    #[must_use]
    pub const fn rolled_back(&self) -> bool {
        self.rolled_back
    }

    /// 检查清单是否包含非空的内联许可协议文本。
    #[must_use]
    pub fn has_license(&self) -> bool {
        self.manifest
            .app
            .license_text
            .as_deref()
            .is_some_and(|text| !text.trim().is_empty())
    }

    /// 判断当前是否应展示维护模式页（检测到同版本或可升级旧版本）。
    #[must_use]
    pub const fn requires_maintenance(&self) -> bool {
        matches!(
            self.existing_state,
            ExistingInstallState::SameVersion { .. }
                | ExistingInstallState::UpgradeAvailable { .. }
        )
    }

    /// 返回维护页可选的动作列表。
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

    /// 判断是否允许用户在向导中切换安装作用域。
    #[must_use]
    pub const fn can_change_scope(&self) -> bool {
        self.manifest.install.allow_scope_change
            && matches!(self.manifest.install.scope, ScopePolicy::UserChoice)
    }

    /// 判断是否允许用户在向导中修改安装目录。
    #[must_use]
    pub const fn can_change_dir(&self) -> bool {
        self.manifest.install.allow_dir_change
    }

    /// 计算当前选中组件与清单最小要求中较大的预估磁盘占用空间（字节）。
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

    /// 注册通过 `WizardExtension` 提供的自定义向导步骤页。
    pub fn set_custom_pages(&mut self, pages: Vec<CustomPageSpec>) {
        self.custom_pages = pages;
        self.active_custom_page = None;
    }

    /// 返回当前正在展示的自定义页面 ID（若处于内置页则返回 `None`）。
    #[must_use]
    pub fn active_custom_page(&self) -> Option<&str> {
        self.active_custom_page.as_deref()
    }

    /// 返回当前正在展示的自定义页面声明元数据（若有）。
    #[must_use]
    pub fn active_custom_page_spec(&self) -> Option<&CustomPageSpec> {
        let id = self.active_custom_page.as_deref()?;
        self.custom_pages.iter().find(|p| p.id == id)
    }

    /// 查找指定内置页之后的自定义页列表。
    fn custom_pages_after(&self, anchor: WizardPage) -> Vec<&CustomPageSpec> {
        self.custom_pages
            .iter()
            .filter(|p| p.insert_after == anchor)
            .collect()
    }

    /// 判断当前页面是否允许点击“下一步 / 安装”。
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

    /// 返回当前主按钮处于禁用态时的本地化内联原因（BG-01）；可用时返回 `None`。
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

    /// 判断当前页面是否允许点击“上一步”。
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

    /// 执行向前页面跳转；成功跳转时返回 `true`。
    pub fn go_next(&mut self) -> bool {
        if !self.can_go_next() {
            return false;
        }

        // 若当前锚点页后挂载了自定义页，优先依次流转这些自定义页。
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

    /// 执行向后页面跳转；成功返回时返回 `true`。
    pub fn go_back(&mut self) -> bool {
        if !self.can_go_back() {
            return false;
        }

        // 若当前处于自定义页，先退回前一个同锚点自定义页，否则退回锚点内置页。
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

    /// 在维护页选择目标动作（Upgrade / Repair / Modify / Uninstall）。
    pub fn select_maintenance_action(&mut self, action: InstallAction) {
        if self.available_maintenance_actions().contains(&action) {
            self.action = action;
        }
    }

    /// 设置用户是否已接受许可协议。
    pub fn set_license_accepted(&mut self, accepted: bool) {
        self.license_accepted = accepted;
    }

    /// 切换安装作用域并更新对应的默认安装目录（受 `ScopePolicy` 与 `allow_scope_change` 约束）。
    ///
    /// 若用户此前手动修改过安装目录且与新作用域默认目录不同，则保留自定义目录并记录待确认冲突（BG-15）。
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

    /// 设置目标安装目录（当允许修改目录或目录为空时生效）。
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

    /// 用户确认在切换作用域后继续保留自定义安装目录（BG-15）。
    pub fn keep_custom_dir(&mut self) {
        self.pending_scope_conflict = None;
    }

    /// 用户选择改为使用新作用域对应的默认安装目录（BG-15）。
    pub fn use_scope_default_dir(&mut self) {
        if let Some((_scope, default_dir)) = self.pending_scope_conflict.take() {
            self.install_dir = default_dir;
            self.install_dir_customized = false;
            self.path_validation = None;
        }
    }

    /// 返回切换作用域时保留自定义目录后产生的待确认冲突（BG-15）。
    #[must_use]
    pub const fn pending_scope_conflict(&self) -> Option<&(InstallScope, PathBuf)> {
        self.pending_scope_conflict.as_ref()
    }

    /// 返回用户是否手动修改过安装目录（BG-15）。
    #[must_use]
    pub const fn is_install_dir_customized(&self) -> bool {
        self.install_dir_customized
    }

    /// 切换指定可选组件的勾选状态，并自动联动必选组件与依赖图。
    ///
    /// - 勾选组件时，自动勾选其全部传递依赖（`depends_on`）；
    /// - 取消勾选组件时，若该组件为必选组件或被其他已选必选组件依赖则保持选中，
    ///   否则自动取消勾选所有依赖它的非必选组件。
    ///
    /// 返回状态是否发生变更。
    /// 判断指定组件是否被必选策略或必选父组件锁定（锁定组件在 UI 中置灰且不可取消勾选）。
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
            // 计算依赖该组件的所有反向依赖闭包，若其中包含必选组件则禁止取消勾选。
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

    /// 设置是否创建开始菜单快捷方式（全必选锁定时拦截取消操作并维持 `true`）。
    pub fn set_create_start_menu_shortcuts(&mut self, enabled: bool) {
        if !enabled && self.is_start_menu_shortcut_locked() {
            self.create_start_menu_shortcuts = true;
            return;
        }
        self.create_start_menu_shortcuts = enabled;
    }

    /// 设置是否创建桌面快捷方式（全必选锁定时拦截取消操作并维持 `true`）。
    pub fn set_create_desktop_shortcuts(&mut self, enabled: bool) {
        if !enabled && self.is_desktop_shortcut_locked() {
            self.create_desktop_shortcuts = true;
            return;
        }
        self.create_desktop_shortcuts = enabled;
    }

    /// 设置是否写入 PATH 环境变量。
    pub fn set_add_to_path(&mut self, enabled: bool) {
        self.add_to_path = enabled;
    }

    /// 设置完成后是否启动主应用。
    pub fn set_launch_after_finish(&mut self, enabled: bool) {
        self.launch_after_finish = enabled;
    }

    /// 标记当前安装正在取消。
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

    /// 构造 UAC 提权重启时透传给子进程的完整命令行参数列表（保证与 `RuntimeCliArgs` 无损对齐）。
    #[must_use]
    pub fn build_elevation_args(&self) -> Vec<String> {
        // 附带 `--silent` 续装标志，确保提权子进程直接按向导已选参数续装而非重新弹出欢迎页。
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

    /// 根据当前向导配置构造可直接提交给 `InstallEngine::execute` 的 `InstallRequest`。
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

    /// 消费一条来自安装引擎的进度事件并更新进度条、遥测指标与最近日志（BG-05）。
    pub fn apply_progress(&mut self, event: InstallProgress) {
        let _ = self.apply_progress_batch(std::iter::once(event));
    }

    /// 批量消费连续的进度事件，单次获取 `ConsoleBuffer` 可写引用以消除高频回调下的重复深拷贝。
    ///
    /// 当批次中发生阶段切换或进度首次达到 100% 时返回 `true`，提示 UI 层立即触发重绘而非等待节流窗口。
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

        // 每批次仅触发至多一次 Arc::make_mut，避免上一帧渲染树持有 Arc 时逐条事件深拷贝整份日志缓冲。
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

    /// 标记安装成功并跳转到 `Complete` 页。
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

    /// 标记安装失败或取消并跳转到 `Error` 页。
    pub fn finish_error(&mut self, message: impl Into<String>, rolled_back: bool) {
        self.finish_error_with_processes(message, rolled_back, Vec::new());
    }

    /// 记录执行失败状态及可选的阻塞运行中进程列表并切换至错误页。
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

    /// 返回阻塞本次操作的运行中进程名列表。
    #[must_use]
    pub fn blocking_processes(&self) -> &[String] {
        &self.blocking_processes
    }

    /// 在错误页开启自动关闭阻塞进程开关并直接重新进入执行页。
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

    /// 从错误页点击 Retry（BG-11）：
    /// - `Repair` / `Uninstall` 失败时直接重新进入 `Installing` 重试；
    /// - 其余场景返回 `Options` 配置页以便调整参数后重试。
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

    /// 返回当前步骤在可见流程中的 1-based 序号。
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

    /// 返回当前向导流程的总步骤数。
    #[must_use]
    pub fn total_steps(&self) -> usize {
        self.planned_steps().len()
    }

    /// 推导当前向导退出时对应的默认退出码。
    #[must_use]
    pub const fn suggested_exit_code(&self) -> ExitCode {
        match self.page {
            WizardPage::Complete => ExitCode::Success,
            WizardPage::Error => ExitCode::GeneralError,
            _ => ExitCode::Cancelled,
        }
    }

    /// 计算当前动作与清单配置对应的有序步骤列表。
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

    /// 重置执行页的进度、阶段与日志缓冲。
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

    /// 按指定流与日志级别追加一条日志，同步写入共享 `ConsoleBuffer` 与完整日志列表（BG-06）。
    fn push_log_with(&mut self, stream: LogStream, level: LogLevel, line: String) {
        Arc::make_mut(&mut self.console_buffer).push_line(stream, level, &line);
        self.recent_logs.push(line);
    }

    /// 判断当前是否处于降级安装场景（BG-04）。
    #[must_use]
    pub const fn is_downgrade(&self) -> bool {
        self.existing_state.is_downgrade()
    }

    /// 返回降级确认复选框当前状态（BG-04）。
    #[must_use]
    pub const fn downgrade_confirmed(&self) -> bool {
        self.downgrade_confirmed
    }

    /// 设置降级确认复选框状态（BG-04）。
    pub fn set_downgrade_confirmed(&mut self, confirmed: bool) {
        self.downgrade_confirmed = confirmed;
    }

    /// 判断当前清单是否声明了需要写入 PATH 的目录（BG-14）。
    #[must_use]
    pub fn has_path_entries(&self) -> bool {
        !self.manifest.path_entries.is_empty()
    }

    /// 返回当前是否包含前置环境校验阻塞错误（BG-03）。
    #[must_use]
    pub fn preflight_has_blocking_errors(&self) -> bool {
        self.path_validation
            .as_ref()
            .is_some_and(PathValidationReport::has_errors)
    }

    /// 返回最近一次前置环境校验报告（BG-03）。
    #[must_use]
    pub const fn path_validation(&self) -> Option<&PathValidationReport> {
        self.path_validation.as_ref()
    }

    /// 显式写入前置环境校验报告（BG-03）。
    pub fn set_path_validation(&mut self, report: PathValidationReport) {
        self.path_validation = Some(report);
    }

    /// 调用 `InstallEngine::validate_install_dir` 执行前置路径/权限/空间/进程校验（BG-03）。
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

    /// 使用默认系统适配器执行前置环境校验（BG-03）。
    pub fn revalidate_install_dir_with_default(&mut self) -> &PathValidationReport {
        let sys = unbound_installer_win::default_system_adapter();
        self.revalidate_install_dir(sys.as_ref())
    }

    /// 切换是否开启“自动关闭运行中进程”选项（BG-03 一键修复）。
    pub fn set_close_running_processes(&mut self, enabled: bool) {
        self.close_running_processes = enabled;
    }

    /// 返回当前是否已开启自动关闭运行中进程。
    #[must_use]
    pub const fn close_running_processes(&self) -> bool {
        self.close_running_processes
    }

    /// 恢复安装选项页全部配置为清单默认值（BG-10）。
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

    /// BG-05：返回累计已处理字节数。
    #[must_use]
    pub const fn bytes_processed(&self) -> u64 {
        self.bytes_processed
    }

    /// BG-05：返回总字节数。
    #[must_use]
    pub const fn total_bytes(&self) -> u64 {
        self.total_bytes
    }

    /// BG-05：返回平滑速率（B/s）。
    #[must_use]
    pub const fn bytes_per_second(&self) -> Option<u64> {
        self.bytes_per_second
    }

    /// BG-05：返回预估剩余秒数。
    #[must_use]
    pub const fn eta_seconds(&self) -> Option<u64> {
        self.eta_seconds
    }

    /// BG-05：返回已耗时（毫秒）。
    #[must_use]
    pub const fn elapsed_ms(&self) -> u64 {
        self.elapsed_ms
    }

    /// BG-05：返回当前阶段子进度（0..=100）。
    #[must_use]
    pub const fn stage_percent(&self) -> Option<u8> {
        self.stage_percent
    }

    /// BG-05：大文件/阶段长时间无字节推进时返回 `true`，提示用户仍在解压。
    #[must_use]
    pub const fn is_stalled(&self) -> bool {
        self.total_bytes > 0
            && self.bytes_processed < self.total_bytes
            && self.elapsed_ms.saturating_sub(self.last_byte_progress_ms) >= STALL_HINT_THRESHOLD_MS
    }

    /// BG-06：返回日志总条数（直接来自 `ConsoleBuffer` 单一源）。
    #[must_use]
    pub fn log_count(&self) -> usize {
        self.console_buffer.len()
    }

    /// BG-06：返回日志筛选是否仅显示警告与错误。
    #[must_use]
    pub const fn log_filter_warn_error(&self) -> bool {
        self.log_filter_warn_error
    }

    /// BG-06：设置日志筛选模式。
    pub fn set_log_filter_warn_error(&mut self, only_warn_error: bool) {
        self.log_filter_warn_error = only_warn_error;
    }

    /// BG-06：返回与当前筛选开关一致的 `ConsoleFilter`（UI 渲染与导出单一真源）。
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

    /// BG-06：按当前筛选条件导出纯文本日志（用于复制与保存 `.log`）。
    #[must_use]
    pub fn export_logs_text(&self) -> String {
        self.console_buffer
            .export_plain_text(self.console_filter(), "")
    }

    /// BG-08：高危卸载二次确认对话框是否打开。
    #[must_use]
    pub const fn wipe_data_dialog_open(&self) -> bool {
        self.wipe_data_dialog_open
    }

    /// BG-08：设置高危卸载二次确认对话框开关。
    pub fn set_wipe_data_dialog_open(&mut self, open: bool) {
        self.wipe_data_dialog_open = open;
        if !open {
            self.wipe_data_confirmed = false;
        }
    }

    /// BG-08：高危卸载确认框勾选状态。
    #[must_use]
    pub const fn wipe_data_confirmed(&self) -> bool {
        self.wipe_data_confirmed
    }

    /// BG-08：设置高危卸载确认框勾选状态。
    pub fn set_wipe_data_confirmed(&mut self, confirmed: bool) {
        self.wipe_data_confirmed = confirmed;
    }

    /// BG-09：取消与回滚确认对话框是否打开。
    #[must_use]
    pub const fn cancel_dialog_open(&self) -> bool {
        self.cancel_dialog_open
    }

    /// BG-09：设置取消与回滚确认对话框开关。
    pub fn set_cancel_dialog_open(&mut self, open: bool) {
        self.cancel_dialog_open = open;
    }

    /// Variant B：底部详情/日志折叠抽屉是否展开。
    #[must_use]
    pub const fn drawer_open(&self) -> bool {
        self.drawer_open
    }

    /// Variant B：切换底部详情/日志折叠抽屉展开状态。
    pub fn toggle_drawer(&mut self) {
        self.drawer_open = !self.drawer_open;
    }

    /// Variant B：设置底部详情/日志折叠抽屉展开状态。
    pub fn set_drawer_open(&mut self, open: bool) {
        self.drawer_open = open;
    }

    /// 返回当前是否存在严重度为 `Warning` 的前置环境校验项（BG-03）。
    #[must_use]
    pub fn has_preflight_warnings(&self) -> bool {
        self.path_validation.as_ref().is_some_and(|r| {
            r.issues
                .iter()
                .any(|i| i.severity == PathValidationSeverity::Warning)
        })
    }

    /// 补齐全部锁定组件（含必选组件、必选祖先子孙及必选依赖）以及已选组件的传递依赖。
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

    /// 强制维持全必选快捷方式（`optional = false`）的勾选状态。
    fn enforce_shortcut_invariants(&mut self) {
        if self.is_start_menu_shortcut_locked() {
            self.create_start_menu_shortcuts = true;
        }
        if self.is_desktop_shortcut_locked() {
            self.create_desktop_shortcuts = true;
        }
    }

    /// 收集所有直接或间接依赖指定组件 ID 的组件集合。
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

/// 将字节数格式化为人类可读的英文容量字符串（如 `24.5 MB`）。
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

    /// 构造测试用清单，可选附带内联许可协议与多层组件依赖。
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

    /// 构造既有安装收据样本。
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

        // Welcome -> License。
        assert!(vm.go_next());
        assert_eq!(vm.page(), WizardPage::License);
        assert_eq!(vm.step_index(), 2);
        assert!(!vm.can_go_next());

        // 勾选许可协议后允许继续 -> Options。
        vm.set_license_accepted(true);
        assert!(vm.can_go_next());
        assert!(vm.go_next());
        assert_eq!(vm.page(), WizardPage::Options);
        assert_eq!(vm.step_index(), 3);

        // 配置作用域、目录与附加选项。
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

        // Options -> Installing。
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

        // 返回时应直接回到 Welcome。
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

        // 必选组件不可取消。
        assert!(!vm.toggle_component("core"));
        assert!(vm.is_component_selected("core"));

        // 勾选 shell-ext 自动联动勾选其依赖 cli。
        assert!(vm.toggle_component("shell-ext"));
        assert!(vm.is_component_selected("shell-ext"));
        assert!(vm.is_component_selected("cli"));
        assert_eq!(vm.estimated_size_bytes(), (20 + 5 + 2) * 1024 * 1024);

        // 取消勾选 cli 自动联动取消依赖它的 shell-ext。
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

        // 1. Upgrade（有许可协议时走 License -> Options -> Installing）。
        let mut vm = WizardViewModel::new(sample_manifest(true), state.clone(), "/fallback");
        assert!(vm.requires_maintenance());
        assert_eq!(vm.action(), InstallAction::Upgrade);
        assert_eq!(vm.install_dir(), Path::new("/opt/unbound-demo"));
        assert!(vm.go_next());
        assert_eq!(vm.page(), WizardPage::Maintenance);
        assert!(vm.go_next());
        assert_eq!(vm.page(), WizardPage::License);

        // 2. Repair 直接进入 Installing。
        let mut vm_repair = WizardViewModel::new(sample_manifest(true), state.clone(), "/fallback");
        assert!(vm_repair.go_next());
        vm_repair.select_maintenance_action(InstallAction::Repair);
        assert!(vm_repair.go_next());
        assert_eq!(vm_repair.page(), WizardPage::Installing);

        // 3. Modify 跳过 License 直接进入 Options，返回时回到 Maintenance。
        let mut vm_modify = WizardViewModel::new(sample_manifest(true), state.clone(), "/fallback");
        assert!(vm_modify.go_next());
        vm_modify.select_maintenance_action(InstallAction::Modify);
        assert!(vm_modify.go_next());
        assert_eq!(vm_modify.page(), WizardPage::Options);
        assert!(vm_modify.go_back());
        assert_eq!(vm_modify.page(), WizardPage::Maintenance);

        // 4. Uninstall 进入 UninstallConfirm 再进入 Installing，完成后不默认勾选启动应用。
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
        assert!(vm.go_next()); // Options
        assert!(vm.go_next()); // Installing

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

        // 点击 Retry 返回 Options 页。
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

        // 所有节点默认展开。
        assert!(vm.is_component_expanded("core"));
        assert!(vm.is_component_expanded("sdk"));
        assert!(vm.is_component_expanded("cli"));

        // 子节点存在性判断覆盖多级父节点、叶子节点与未知 ID。
        assert!(vm.has_child_components("core"));
        assert!(vm.has_child_components("sdk"));
        assert!(!vm.has_child_components("sdk-docs"));
        assert!(!vm.has_child_components("cli"));
        assert!(!vm.has_child_components("nonexistent"));

        // 逐节点折叠与展开互不干扰。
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
        // 场景 1：混合必选与可选组件。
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

        // 场景 2：全必选（含必选父节点锁定的子组件）时全锁定且 toggle_all_components 无副作用。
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

        // 场景 3：纯可选且默认未选中时 are_any_components_selected 为 false，可正常全选与清空。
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

        // 场景 4：空组件清单不应被视作全锁定或有选中。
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

        // 构造后必选祖先下的非必选子/孙组件即使 default_selected 为 false 也应被锁定并默认选中。
        assert!(!vm.are_all_components_locked());
        assert!(!vm.are_all_components_selected());
        for locked_id in ["core", "core-runtime", "core-runtime-symbols"] {
            assert!(vm.is_component_locked(locked_id));
            assert!(vm.is_component_selected(locked_id));
        }
        assert!(!vm.is_component_locked("optional-cli"));
        assert!(!vm.is_component_selected("optional-cli"));

        // 反复在全选与取消全选之间切换：可选兄弟组件正常切换，必选祖先锁定的子/孙组件始终保持选中且锁定。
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

    /// 供视图模型单测使用的内存文件系统与平台根目录替身适配器。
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

        // 1) 磁盘上桌面与开始菜单快捷方式均存在：Upgrade 继承 true/true。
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

        // 2) 用户手动删除了桌面图标（磁盘缺失）：Upgrade/Modify 严禁复活桌面快捷方式。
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

        // 3) 旧收据 offered 已包含 Desktop 但 shortcuts 无桌面路径（上次主动取消）：继承 false。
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

        // 4) 历史旧收据（shortcut_locations_offered 为空且无桌面路径）：GUI Interactive 模式默认勾选可控。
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
        // 用户可在 GUI 中主动取消勾选。
        vm_legacy.set_create_desktop_shortcuts(false);
        assert!(!vm_legacy.create_desktop_shortcuts());
    }

    #[test]
    fn required_shortcuts_lock_checkbox_and_mixed_only_controls_optional() {
        use unbound_installer_core::ShortcutLocation;

        let mut manifest = sample_manifest(false);
        manifest.shortcuts = vec![
            // 开始菜单：必选 + 可选混合（可选绑定在 cli 组件上）。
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
            // 桌面：全部为必选（optional = false）。
            make_shortcut("Demo", ShortcutLocation::Desktop, false, false, None),
        ];

        let mut vm = WizardViewModel::new(manifest, ExistingInstallState::NotInstalled, "C:/Demo");
        // 先勾选可选组件 cli，使开始菜单同时激活必选 core 与可选 cli 条目（Mixed）。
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

        // 尝试取消全必选桌面快捷方式应被拦截。
        vm.set_create_desktop_shortcuts(false);
        assert!(vm.create_desktop_shortcuts());

        // 混合开始菜单允许取消勾选（仅控制可选条目）。
        vm.set_create_start_menu_shortcuts(false);
        assert!(!vm.create_start_menu_shortcuts());
        let req = vm.build_install_request();
        assert!(!req.create_start_menu_shortcuts);
        assert!(req.create_desktop_shortcuts);

        // 取消勾选 cli 可选组件后，开始菜单仅剩必选核心条目，应自动升级为 AllRequired 并拉回 true。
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

        // 卸载场景：透传 --uninstall / --keep-cache / --remove-data。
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
        assert!(vm.go_next()); // License
        assert!(!vm.can_go_next());
        assert_eq!(
            vm.disabled_reason(&s).as_deref(),
            Some(s.disabled_reason_license)
        );

        vm.set_license_accepted(true);
        assert!(vm.can_go_next());
        assert!(vm.disabled_reason(&s).is_none());

        assert!(vm.go_next()); // Options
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
        assert!(vm.go_next()); // Options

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
        assert!(vm.go_next()); // Options
        assert!(vm.go_next()); // Installing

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
        assert!(vm.go_next()); // Options
        assert!(vm.go_next()); // Installing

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

        // BG-08 & BG-09 dialog state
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

        // BG-14: empty path_entries defaults add_to_path to false
        assert!(!vm.has_path_entries());
        assert!(!vm.add_to_path());

        // BG-15: scope switch preserves customized dir and offers explicit choice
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

        // BG-10: reset_options_to_default restores default dir & selection
        let probe = MemoryShortcutProbe::new([], Vec::new(), Vec::new());
        vm.set_install_dir("E:/Temp/Demo");
        vm.reset_options_to_default(&probe);
        assert_eq!(vm.install_dir(), Path::new("C:/Default"));
        assert!(!vm.is_install_dir_customized());

        // BG-13: retry_uninstall_scan transitions Failed -> Idle
        vm.mark_uninstall_scan_failed();
        assert_eq!(vm.uninstall_scan_state(), UninstallScanState::Failed);
        vm.retry_uninstall_scan();
        assert_eq!(vm.uninstall_scan_state(), UninstallScanState::Idle);

        // BG-11: Repair failure Retry directly re-enters Installing
        let mut repair_vm = WizardViewModel::new(
            sample_manifest(false),
            ExistingInstallState::SameVersion {
                version: Version::new(1, 0, 0),
                receipt: Box::new(sample_receipt("1.0.0")),
            },
            "C:/Demo",
        );
        assert!(repair_vm.go_next()); // Maintenance
        repair_vm.select_maintenance_action(InstallAction::Repair);
        assert!(repair_vm.go_next()); // Installing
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

        // 模拟上一帧 TerminalView 持有 Arc<ConsoleBuffer> 引用。
        let prev_frame_buf = Arc::clone(vm.console_buffer());
        assert_eq!(Arc::strong_count(vm.console_buffer()), 2);

        // 首批包含阶段切换，应返回 urgent = true，且仅发生一次写时复制后整批原地写入。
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

        // 同阶段中段批次（未切阶段、未达 100%）应返回 urgent = false。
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

        // 到达 100% 或切入新阶段应返回 urgent = true。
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
