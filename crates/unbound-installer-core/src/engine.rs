//! 核心事务安装引擎（InstallEngine），支持安装、升级、修复、修改、卸载与自动 LIFO 回滚。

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

/// 升级或修改期间存放覆盖备份文件的内部子目录名。
const BACKUP_DIR_NAME: &str = ".unbound-backup";

/// Windows 平台自包含卸载器副本的默认文件名。
const UNINSTALLER_FILENAME_WINDOWS: &str = "uninstall.exe";

/// 类 Unix 平台自包含卸载器副本的默认文件名。
const UNINSTALLER_FILENAME_UNIX: &str = "uninstall";

/// 根据清单主程序扩展名确定自包含卸载器副本文件名。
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

/// 安装引擎支持的生命周期动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InstallAction {
    /// 全新安装。
    Install,
    /// 从旧版本升级至当前版本。
    Upgrade,
    /// 修复当前已安装的组件与系统注册项。
    Repair,
    /// 修改已安装的组件集合（增删可选组件）。
    Modify,
    /// 卸载应用并清理所有已记录的系统副作用。
    Uninstall,
}

/// 快捷方式默认开关推导上下文（区分图形向导交互模式与静默模式）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShortcutResolveMode {
    /// 交互式图形向导：存量旧收据首次新增某快捷方式位置时默认勾选（用户可见且可取消）。
    Interactive,
    /// 静默模式：存量旧收据首次新增某快捷方式位置时保守默认不创建，避免突袭新增图标。
    Silent,
}

/// 统一推导出的双快捷方式默认启用状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedShortcutDefaults {
    /// 开始菜单快捷方式默认是否启用。
    pub start_menu: bool,
    /// 桌面快捷方式默认是否启用。
    pub desktop: bool,
}

/// 统一推导快捷方式默认启用状态（供静默运行时与图形向导 `WizardViewModel` 共用）。
///
/// 在 `Upgrade` / `Repair` / `Modify` 场景下严格落实“磁盘实存不复活”原则：
/// 1. 若目标位置全部条目为 `optional = false`，强制返回 `true`；
/// 2. 若旧收据曾记录该位置路径：磁盘上仍有任一文件存在则继承 `true`，全部缺失则判定用户主动删除并返回 `false`（不复活）；
/// 3. 若旧收据 `shortcut_locations_offered` 已包含该位置但无对应路径，判定上次主动取消并返回 `false`；
/// 4. 若旧收据未曾提供过该位置（含历史 v1/旧 v2 收据）：`Interactive` 按清单默认值（通常 `true`），`Silent` 保守返回 `false`。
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

/// 针对单个快捷方式类别（桌面或开始菜单）执行不复活继承与历史旧收据过渡判定。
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

/// 借助平台根目录将收据中记录的快捷方式路径分类为桌面（`Some(true)`）或开始菜单（`Some(false)`）。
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

    // 兜底：若历史收据来自非当前环境变量对应的路径，按路径段做保守识别。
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

/// 探测目标目录已有安装状态的结果枚举。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExistingInstallState {
    /// 目标目录尚未安装任何版本。
    NotInstalled,
    /// 检测到旧版本，可进行升级。
    UpgradeAvailable {
        /// 当前已安装版本。
        current: Version,
        /// 清单目标版本。
        target: Version,
        /// 已有安装收据。
        receipt: Box<InstallReceipt>,
    },
    /// 检测到完全相同的版本。
    SameVersion {
        /// 当前已安装版本。
        version: Version,
        /// 已有安装收据。
        receipt: Box<InstallReceipt>,
    },
    /// 检测到更高版本（降级风险）。
    DowngradeDetected {
        /// 当前已安装版本。
        current: Version,
        /// 清单目标版本。
        target: Version,
        /// 已有安装收据。
        receipt: Box<InstallReceipt>,
    },
}

impl ExistingInstallState {
    /// 若本机已检测到安装记录，返回对应的持久化安装收据引用。
    #[must_use]
    pub fn receipt(&self) -> Option<&InstallReceipt> {
        match self {
            Self::NotInstalled => None,
            Self::UpgradeAvailable { receipt, .. }
            | Self::SameVersion { receipt, .. }
            | Self::DowngradeDetected { receipt, .. } => Some(receipt),
        }
    }

    /// 判断探测结果是否为降级风险状态。
    #[must_use]
    pub const fn is_downgrade(&self) -> bool {
        matches!(self, Self::DowngradeDetected { .. })
    }
}

/// 前置安装目录校验结果严重级别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PathValidationSeverity {
    /// 阻断性错误，必须修复后才能继续。
    Error,
    /// 非阻断性告警，允许用户在知情下继续。
    Warning,
}

/// 稳定的前置安装目录校验问题枚举码（供 UI 层 100% i18n 映射，核心层不包含面向用户的文案）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PathValidationCode {
    /// 路径为空或仅包含空白字符。
    Empty,
    /// 路径不是绝对路径。
    Relative,
    /// 路径包含当前平台非法字符或控制字符。
    InvalidChars,
    /// 路径长度超过允许上限。
    TooLong,
    /// 目标路径已存在且为普通文件而非目录。
    IsFile,
    /// 目标路径指向受保护的系统根目录或敏感系统目录。
    SystemProtected,
    /// 目标路径（或最近已存在祖先目录）不可写。
    NotWritable,
    /// 目标作用域需要管理员权限，当前进程尚未提权。
    ElevationRequired,
    /// 目标卷可用磁盘空间不足。
    InsufficientDiskSpace,
    /// 检测到与目标应用冲突的进程正在运行。
    ProcessRunning,
    /// 无法查询目标卷可用磁盘空间。
    DiskSpaceCheckUnavailable,
    /// 无法探测目标路径可写性。
    WritabilityCheckUnavailable,
    /// 无法查询冲突运行中进程。
    ProcessCheckUnavailable,
}

/// 单条结构化前置校验诊断项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathValidationIssue {
    /// 稳定诊断枚举码。
    pub code: PathValidationCode,
    /// 严重级别（错误或告警）。
    pub severity: PathValidationSeverity,
    /// 所需字节数（仅用于磁盘空间不足场景）。
    pub required_bytes: Option<u64>,
    /// 可用字节数（仅用于磁盘空间不足场景）。
    pub available_bytes: Option<u64>,
    /// 冲突进程名列表（仅用于进程占用场景）。
    pub conflicting_processes: Vec<String>,
}

impl PathValidationIssue {
    /// 构造一条通用错误诊断项。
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

    /// 构造一条通用告警诊断项。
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

/// 前置安装目录校验报告。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PathValidationReport {
    /// 结构化诊断项列表（保留检测顺序）。
    pub issues: Vec<PathValidationIssue>,
    /// 检测到的目标卷可用磁盘空间（字节）；未检测或查询失败时为 `None`。
    pub available_disk_bytes: Option<u64>,
    /// 参与校验的所需磁盘空间（字节）。
    pub required_disk_bytes: u64,
    /// 检测到的冲突运行中进程名列表。
    pub running_processes: Vec<String>,
}

impl PathValidationReport {
    /// 无任何阻断性错误时返回 `true`。
    #[must_use]
    pub fn is_valid(&self) -> bool {
        !self.has_errors()
    }

    /// 是否存在任意阻断性错误。
    #[must_use]
    pub fn has_errors(&self) -> bool {
        self.issues
            .iter()
            .any(|issue| issue.severity == PathValidationSeverity::Error)
    }

    /// 是否存在任意非阻断性告警。
    #[must_use]
    pub fn has_warnings(&self) -> bool {
        self.issues
            .iter()
            .any(|issue| issue.severity == PathValidationSeverity::Warning)
    }

    /// 返回第一条阻断性错误（若存在）。
    #[must_use]
    pub fn first_error(&self) -> Option<&PathValidationIssue> {
        self.errors().next()
    }

    /// 遍历全部阻断性错误。
    pub fn errors(&self) -> impl Iterator<Item = &PathValidationIssue> {
        self.issues
            .iter()
            .filter(|issue| issue.severity == PathValidationSeverity::Error)
    }

    /// 遍历全部非阻断性告警。
    pub fn warnings(&self) -> impl Iterator<Item = &PathValidationIssue> {
        self.issues
            .iter()
            .filter(|issue| issue.severity == PathValidationSeverity::Warning)
    }
}

/// 前置安装目录校验选项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathValidationOptions {
    /// 安装作用域（用于判断是否需要管理员提权）。
    pub scope: InstallScope,
    /// 预计所需最小可用磁盘空间（字节）。
    pub required_disk_bytes: u64,
    /// 最大允许路径长度（字符数，默认 `240` 为 Windows `MAX_PATH` 预留子路径余量）。
    pub max_path_len: usize,
    /// 是否执行管理员权限检查。
    pub check_elevation: bool,
    /// 是否执行目录可写性探测。
    pub check_writable: bool,
    /// 是否执行磁盘空间检查。
    pub check_disk_space: bool,
    /// 是否拦截受保护的系统目录。
    pub check_system_protected: bool,
    /// 需要检测占用的目标进程名列表；为空时跳过进程检查。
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

/// 单次引擎执行请求的完整参数集合。
#[derive(Debug, Clone)]
pub struct InstallRequest {
    /// 已解析的安装清单。
    pub manifest: InstallerManifest,
    /// 要执行的生命周期动作。
    pub action: InstallAction,
    /// 目标安装作用域。
    pub scope: InstallScope,
    /// 可选的安装目录覆盖路径；为空时使用清单默认模板展开结果。
    pub install_dir: Option<PathBuf>,
    /// 用户请求的组件 ID 列表；为空时自动选取默认勾选与必选组件。
    pub selected_components: Vec<String>,
    /// 是否创建清单中声明的开始菜单快捷方式（含应用子文件夹）。
    pub create_start_menu_shortcuts: bool,
    /// 是否创建清单中声明的桌面快捷方式。
    pub create_desktop_shortcuts: bool,
    /// 是否将清单中的 PATH 条目写入环境变量。
    pub add_to_path: bool,
    /// 当需要提权时是否允许自动调用 `relaunch_elevated`。
    pub allow_elevation: bool,
    /// 是否允许降级安装。
    pub allow_downgrade: bool,
    /// 演练模式：仅执行校验与计划计算，不产生任何系统副作用。
    pub dry_run: bool,
    /// 强制模式：忽略运行中进程冲突与同版本拦截。
    pub force: bool,
    /// 触发提权重启时透传给新进程的命令行参数。
    pub elevation_args: Vec<String>,
    /// 卸载时是否一并清理可再生资产目录（默认 `true`）。
    pub remove_cache: bool,
    /// 卸载时是否一并清理用户数据与配置目录（默认 `false`）。
    pub remove_data: bool,
    /// 卸载时显式指定要清理的存储分类列表；为 `Some` 时按显式分类集合过滤。
    pub remove_categories: Option<Vec<StorageCategory>>,
    /// 检测到目标应用进程仍在运行时，是否自动终止这些进程后再继续。
    pub close_running_processes: bool,
}

impl InstallRequest {
    /// 使用清单默认值构造一个标准安装请求。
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

    /// 显式设置是否允许降级安装（默认为 `false`）。
    #[must_use]
    pub const fn with_allow_downgrade(mut self, allow: bool) -> Self {
        self.allow_downgrade = allow;
        self
    }
}

/// 卸载前的分类磁盘体积明细（应用本体 / 可再生资产 / 用户数据与配置 / 8 类明细及局部跳过计数）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UninstallSizeBreakdown {
    /// 应用安装目录实际占用字节数（与勾选后实际删除口径严格一致）。
    pub app_bytes: u64,
    /// 可再生资产（缓存/日志/崩溃转储/更新暂存/运行态/临时文件）合计实际占用字节数。
    pub cache_bytes: u64,
    /// 用户数据与配置合计实际占用字节数。
    pub data_bytes: u64,
    /// 应用安装根目录路径。
    pub app_dir: PathBuf,
    /// 已解析的可再生资产目录路径列表。
    pub cache_dirs: Vec<PathBuf>,
    /// 已解析的用户数据与配置目录路径列表。
    pub data_dirs: Vec<PathBuf>,
    /// 按 8 类 `StorageCategory` 细分的去重占用字节数。
    pub category_bytes: BTreeMap<StorageCategory, u64>,
    /// 扫描过程中因权限拒绝或条目消失而跳过的条目数（局部容错，不退化为未知）。
    pub skipped_entries: u64,
    /// 扫描与指针文件加载过程中产生的非致命诊断警告。
    pub warnings: Vec<String>,
}

impl UninstallSizeBreakdown {
    /// 按勾选的缓存与用户数据清理选项计算预计释放总字节数。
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

/// 引擎执行成功后的结构化结果摘要。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallOutcome {
    /// 实际执行的动作。
    pub action: InstallAction,
    /// 最终生效的安装目录。
    pub install_dir: PathBuf,
    /// 最终生效的安装作用域。
    pub scope: InstallScope,
    /// 是否处于演练模式。
    pub dry_run: bool,
    /// 最终安装或保留的组件 ID 列表。
    pub installed_components: Vec<String>,
    /// 本次写入或保留的文件路径列表。
    pub installed_files: Vec<PathBuf>,
    /// 本次移除的文件路径列表。
    pub removed_files: Vec<PathBuf>,
    /// 生成的新安装收据（卸载或 dry_run 时为 None）。
    pub receipt: Option<InstallReceipt>,
    /// 非致命告警信息（如 ignore_failure 钩子失败或清理空目录提示）。
    pub warnings: Vec<String>,
}

/// 事务式安装引擎，通过 SystemAdapter 与 PayloadSource 实现全流程跨平台可控执行。
pub struct InstallEngine<'a> {
    sys: &'a dyn SystemAdapter,
    custom_steps: Vec<Arc<dyn CustomStep>>,
}

impl<'a> InstallEngine<'a> {
    /// 使用指定的系统适配器构造安装引擎。
    #[must_use]
    pub fn new(sys: &'a dyn SystemAdapter) -> Self {
        Self {
            sys,
            custom_steps: Vec::new(),
        }
    }

    /// 注册单个原生 Rust 自定义事务步骤（按注册顺序在对应阶段执行，失败时按 LIFO 逆序回滚）。
    #[must_use]
    pub fn with_custom_step(mut self, step: Arc<dyn CustomStep>) -> Self {
        self.custom_steps.push(step);
        self
    }

    /// 批量追加原生 Rust 自定义事务步骤。
    #[must_use]
    pub fn with_custom_steps(mut self, steps: Vec<Arc<dyn CustomStep>>) -> Self {
        self.custom_steps.extend(steps);
        self
    }

    /// 展开清单声明的默认安装目录模板（不查询系统既有安装记录）。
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

    /// 查询指定作用域下本机已存在的安装目录（优先查询 ARP `InstallLocation`，其次检查默认模板目录）。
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

    /// 计算最终生效的安装目录（优先采用 `dir_override`，其次自动命中本机 ARP 既有自定义路径，否则展开清单默认模板）。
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

    /// 探测本机是否存在既有安装收据（未指定 `dir_override` 时自动检索 ARP 记录与另一作用域），并与清单 SemVer 版本进行比对。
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

    /// 按“实装二进制 PE 版本资源 -> 显式声明的 CLI 探测 -> Windows ARP DisplayVersion -> 收据回退”
    /// 优先级解析本机真实已安装版本，避免自更新后因收据陈旧产生误报。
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

    /// 读取目标安装目录的收据并经 `PathOwnershipBudget` 去重统计应用本体与 8 类存储路径的实际磁盘占用。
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

        // 合并静态收据存储路径与运行期指针文件声明的自定义路径。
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

    /// 解析最终组件集合：自动补齐 `required` 组件与全部传递依赖 `depends_on`，并按清单声明顺序返回。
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

        // 必选组件始终自动纳入。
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

        // BFS 展开所有传递依赖（全程零 String 克隆）。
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

        // 保持清单中声明的稳定顺序返回。
        let ordered = manifest
            .components
            .iter()
            .filter(|c| selected.contains(c.id.as_str()))
            .map(|c| c.id.clone())
            .collect();

        Ok(ordered)
    }

    /// 执行安装、升级、修复、修改或卸载事务；任何失败或取消都会自动触发 LIFO 回滚。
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

    /// 执行安装、升级、修复与修改流程的内部入口。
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

        // 1. 校验作用域策略与 UAC 权限。
        validate_scope_policy(manifest.install.scope, request.scope)?;
        self.check_elevation(
            request.scope,
            request.allow_elevation,
            &request.elevation_args,
        )?;

        // 2. 计算目标目录、执行强制安装路径安全边界校验并探测已有安装状态。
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

        // 3. 检查冲突运行中进程。
        self.check_running_processes(
            manifest,
            request.force,
            request.close_running_processes,
            progress,
        )?;

        // 4. 解析组件集合与磁盘空间预检。
        let resolved_components =
            self.resolve_components(manifest, &request.selected_components)?;
        let selected_set: HashSet<&str> = resolved_components.iter().map(String::as_str).collect();
        let components_size: u64 = manifest
            .components
            .iter()
            .filter(|c| selected_set.contains(c.id.as_str()))
            .map(|c| c.size_bytes)
            .fold(0u64, u64::saturating_add);
        // 若需注册自包含卸载器，则将纯 Stub 二进制体积计入安装磁盘空间预检。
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

        // 5. 校验载荷完整性。
        progress.on_progress(InstallProgress::new(
            InstallStage::VerifyingPayload,
            15,
            "Verifying payload integrity",
            None,
        ));
        cancel.check()?;
        payload.verify_integrity()?;

        // 演练模式到此结束，不产生任何系统副作用。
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

        // 6. 开启事务日志并执行所有可回滚步骤。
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

    /// 执行安装事务体内的全部步骤，任何错误由上层统一触发回滚。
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

        // 阶段 1：Pre-install hooks。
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

        // 在创建目录前判定本次安装是否独占安装目录（升级继承既有标记；全新安装时新建或空目录为 true）。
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

        // 确保安装根目录存在。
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

        // 阶段 2：备份旧版本已记录文件与旧收据。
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

            // Modify 或 Upgrade 时，清理旧收据中此前存在的文件以便新版本重新写入。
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

        // 阶段 3：按组件解压载荷并逐文件登记到事务日志，同时上报字节级进度遥测。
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

            // 解压前预扫描将要创建的子目录与待覆写的既有文件，确保回滚可完整清理或还原。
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

        // 从 removed_files 中排除已被新版本重新写入的文件。
        let installed_set: HashSet<&PathBuf> = installed_files.iter().collect();
        removed_files.retain(|path| !installed_set.contains(path));

        // 在 Upgrade / Repair / Modify 模式下保留旧版本已存在的系统集成项，防止回滚时误删。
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

        // 阶段 4：按桌面与开始菜单双独立开关及必选契约创建快捷方式，并在 Upgrade/Repair/Modify 前先做覆盖备份。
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

            // 在 Upgrade / Repair / Modify 覆写或差量删除既有快捷方式前先备份旧文件，确保失败时 LIFO 完整复原。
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

            // Upgrade / Modify 差量删除被取消或因作用域切换失效的旧快捷方式，并受平台根目录与双重安全守卫保护。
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

        // 阶段 5：更新 PATH 环境变量。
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

        // 阶段 6：注册文件关联。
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

        // 阶段 7：写入自定义注册表条目并记录本次实际新建的子键链。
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

        // 展开清单声明的强类型存储路径与可选运行期指针文件路径，供 ARP 去重体积统计与收据持久化使用。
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

        // 阶段 8：复制自包含卸载器并注册 ARP 卸载入口。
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

            // 通过 PathOwnershipBudget 去重计算安装目录（排除临时备份目录）+ 全部存储路径与指针路径的总占用字节。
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

        // 阶段 9：持久化安装收据。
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

        // 阶段 10：Post-install hooks 与系统变更广播。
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

    /// 执行卸载流程：读取安装收据与完整清单快照，依次清理快捷方式与空开始菜单子目录、
    /// PATH、文件关联、注册表值与变空子键、主/跨作用域 ARP、已安装文件、通配符残留、
    /// 8 类存储路径与运行期指针路径、`owns_install_dir` 安全清空及无吞错自删。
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

        // 若收据内嵌完整清单快照，补齐进程检测与卸载钩子，确保纯 Stub 无载荷卸载行为与完整包一致。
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

        // Pre-uninstall hooks。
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

        // 1. 删除快捷方式，并回收变空的开始菜单应用子目录。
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

        // 2. 移除 PATH 条目。
        let mut env_changed = false;
        for dir in &receipt.path_entries {
            if self.sys.remove_from_path(dir, receipt.scope)? {
                env_changed = true;
            }
        }

        // 3. 注销文件关联。
        for assoc in &receipt.file_associations {
            self.sys.unregister_file_association(
                &assoc.extension,
                &assoc.prog_id,
                receipt.scope,
            )?;
            env_changed = true;
        }

        // 4. 删除自定义注册表值，并按由深到浅逆序删除变空的 created_registry_keys（受系统公共键边界保护）。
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

        // 5. 注销主作用域 ARP 入口，并清理另一作用域同安装目录的历史残留 ARP 条目。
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

        // 6. 合并静态收据存储路径与运行期指针文件发现的自定义路径，并识别需要保留的嵌套目录。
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

        // 7. 删除已安装业务文件与收据文件（严格限制在安装目录边界内；遇外部锁降级重启删除并上报 warnings）。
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

        // 8. 清理匹配 install_dir_cleanup_globs 的安装目录更新器/运行期残留。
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

        // 9. 按两档开关与策略安全清理 8 类存储路径及运行期指针路径。
        remove_storage_paths(
            self.sys,
            &merged_storage,
            request.remove_cache,
            request.remove_data,
            request.remove_categories.as_deref(),
            cancel,
            &mut warnings,
        )?;

        // 10. 尝试删除自包含卸载器副本（严格限制在安装目录内）；若当前进程即该卸载器则延迟至收尾执行同卷重命名自删。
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

        // 11. 按 owns_install_dir 策略安全清理安装目录内剩余文件与空目录（零吞错）。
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
            // 非独占安装目录：仅按由深到浅保守清理已安装文件的空父目录，并上报非空残留告警。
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

        // 若安装目录自身已空且无待保留目录/自删程序，同步删除安装根目录。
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

        // Post-uninstall hooks。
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

        // 12. 收尾阶段执行同卷重命名自删与同步删空目录（绝不静默吞错）。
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

    /// 执行挂载在指定阶段的原生自定义步骤，并在存在事务日志时登记以支持 LIFO 逆序回滚。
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

    /// 对候选安装目录执行前置结构化校验（格式、受保护目录、文件冲突、权限、可写性、磁盘空间与进程占用）。
    ///
    /// 返回的诊断项仅携带稳定的 `PathValidationCode` 枚举码及必要数值/进程名上下文，
    /// 不包含面向用户的硬编码文案，供 UI 层 100% i18n 映射与渲染去重修复动作。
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

    /// 检查全机作用域所需的管理员权限，并在允许时触发提权重启。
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

    /// 收集需要检测冲突的目标进程名列表（自动包含主可执行文件及清单 `running_processes` 声明）。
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

    /// 检查目标应用及清单声明的冲突进程是否正在运行；若允许自动关闭则先优雅终止并复检。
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

    /// 依次执行一组外部生命周期钩子命令。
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

    /// 强制执行安装目标目录安全边界校验（供静默 CLI、程序化调用与 GUI 共享最后一道防线）。
    ///
    /// 拦截空路径、非法字符/控制字符、Win32 设备命名空间（`\\.\` / `//./`）、相对路径、受保护系统根目录，
    /// 以及安装目标自身或非系统级既有祖先目录为符号链接/Windows Reparse Point (Junction) 的劫持路径。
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

        // 校验安装目标自身及既有非系统祖先目录均非符号链接或 Windows Junction，阻断目录劫持。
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

/// 判断安装目标祖先目录是否应纳入符号链接/Junction 检查（跳过系统根与 macOS/Unix 已知临时符号链接根）。
fn should_check_install_ancestor(path: &Path) -> bool {
    let norm = normalize_path_ci(path);
    if norm.is_empty() || norm == "/" {
        return false;
    }
    let bytes = norm.as_bytes();
    if bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return false;
    }
    // macOS 上 `/tmp` -> `/private/tmp`、`/var` -> `/private/var` 为系统自带软链，跳过这些已知系统根。
    !matches!(
        norm.as_str(),
        "/tmp" | "/var" | "/private" | "/private/tmp" | "/private/var"
    )
}

/// 将路径按 Windows `CommandLineToArgvW` 规则安全包裹在双引号中，剥离控制字符并转义闭合引号前与内部引号前的反斜杠。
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

/// 零分配判断规范化路径 `candidate` 是否等于 `prefix` 或位于 `prefix/` 之下。
fn path_eq_or_under(candidate: &str, prefix: &str) -> bool {
    candidate
        .strip_prefix(prefix)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// 校验请求作用域是否满足清单的作用域策略。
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

/// 判断候选路径是否为受保护的系统根目录或敏感系统目录（精确拦截根目录与容器目录，但允许其合法子目录）。
#[must_use]
pub fn is_protected_system_path(path: &Path, sys: &dyn SystemAdapter) -> bool {
    let norm = crate::traits::normalize_lexical_path(path, true);
    let trimmed = norm.as_str();

    // POSIX 根目录与敏感系统路径。
    if trimmed == "/" || trimmed.is_empty() {
        return true;
    }
    // 拦截 Win32 设备命名空间（`\\.\...` / `\\?\...` 规范化后为 `//./...` / `//?/...`）及裸 UNC 共享根（`//server`、`//server/share`）。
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

    // Windows 盘符根目录（如 `C:\` / `C:/`）。
    let bytes = trimmed.as_bytes();
    if bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return true;
    }

    // 动态读取 SystemRoot / WINDIR 环境变量保护对应子树。
    for env_key in ["SYSTEMROOT", "WINDIR"] {
        if let Some(val) = sys.env_var(env_key) {
            let env_norm = crate::traits::normalize_lexical_path_str(&val, true);
            if !env_norm.is_empty() && path_eq_or_under(trimmed, &env_norm) {
                return true;
            }
        }
    }

    // Windows 常见系统根目录与容器目录（禁止直接安装到容器根，允许其应用子目录）。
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

/// 判断可选组件引用在当前选中组件集合中是否生效。
fn component_is_active(component: &Option<String>, selected: &HashSet<&str>) -> bool {
    match component {
        Some(id) => selected.contains(id.as_str()),
        None => true,
    }
}

/// 跨平台比较两条路径是否等价（词法消解 `.` / `..`、统一分隔符并忽略 ASCII 大小写）。
pub(crate) fn paths_equivalent_case_insensitive(lhs: &Path, rhs: &Path) -> bool {
    crate::traits::normalize_lexical_path(lhs, true)
        == crate::traits::normalize_lexical_path(rhs, true)
}

/// 判断单条存储路径在当前卸载勾选状态或显式分类过滤下是否应当被清理。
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

/// 收集当前卸载勾选状态下需要保留的存储目录路径（用于嵌套保留与安装目录清空保护）。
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

/// 合并请求清单与收据内嵌的完整卸载快照，确保无载荷纯 Stub 卸载时进程检测、钩子与通配符规则不丢失。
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

/// 将注册表子键路径按从浅到深拆分为各级祖先链（不含空段）。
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

/// 规范化注册表子键字符串用于大小写不敏感去重比较。
fn normalize_registry_subkey_key(subkey: &str) -> String {
    subkey
        .trim()
        .replace('/', "\\")
        .trim_matches('\\')
        .to_ascii_lowercase()
}

/// 判断路径在 Unix 或 Windows 语义下是否为绝对路径（兼容 Unix `/...`、Windows 盘符 `C:\...`/`C:/...` 与 UNC `\\...`/`//...`）。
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

/// 规范化路径用于跨平台大小写不敏感前缀比对（词法消解 `.` / `..`、统一 `/` 分隔符并转小写）。
fn normalize_path_ci(path: &Path) -> String {
    crate::traits::normalize_lexical_path(path, true)
}

/// 判断 `candidate` 是否为 `root` 的严格后代路径（不含 `root` 自身，大小写不敏感）。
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

/// 借助 `SystemAdapter::start_menu_roots` 判断目录是否为开始菜单根目录下的应用专属子目录（废除英文路径硬编码）。
pub(crate) fn is_start_menu_app_subfolder(
    dir: &Path,
    scope: InstallScope,
    sys: &dyn SystemAdapter,
) -> bool {
    sys.start_menu_roots(scope)
        .iter()
        .any(|root| path_is_strict_descendant_ci(dir, root))
}

/// 判断错误是否源于外部进程占用/共享违例/只读拒绝访问等文件锁场景。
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

/// 删除单个文件；遇外部进程占用时降级登记 `MOVEFILE_DELAY_UNTIL_REBOOT` 并将告警写入 `warnings`。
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

/// 经由 SystemAdapter 递归删除目录；遇外部锁时尽量删除其余条目并对被锁项登记重启删除兜底。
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
            // 整树删除遇到文件锁时降级为逐项清理，确保未锁定的兄弟文件被最大程度删净。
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

/// 按策略安全清理强类型存储路径列表（100% 经由 SystemAdapter，支持嵌套保留、glob 定向删除与空父目录回收）。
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

        // 若配置了 match_glob，仅定向删除匹配通配符的直接子项（保护跨应用共享目录）。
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

        // 整目录删除必须通过跨应用共享目录与安全根路径守卫。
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

        // 若声明了 prune_empty_parent 且父目录通过安全根守卫，则尝试回收变空的直接父目录。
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

/// 经由 SystemAdapter 递归删除目录中不属于 `preserve` 子树及其祖先链的条目（零 std::fs 旁路）。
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

/// 从 PE 版本字符串、ARP `DisplayVersion` 或 CLI `--version` 输出中宽松提取首个合法 SemVer 版本号。
///
/// 支持 `0.1.30`、`v0.1.30`、`dunting 0.1.30`、`0.1.30.0`（四段 Windows 版本号）及预发布/构建元数据；
/// 自动忽略未初始化的 `0.0.0.0` 占位值。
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
    // 兼容 Windows 四段版本号（如 `0.1.30.0`），过滤未初始化的 `0.0.0.0`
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
