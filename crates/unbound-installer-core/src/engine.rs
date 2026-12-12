//! 核心事务安装引擎（InstallEngine），支持安装、升级、修复、修改、卸载与自动 LIFO 回滚。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use semver::Version;

use crate::budget::{OwnershipBucket, PathOwnershipBudget};
use crate::error::{InstallerError, Result};
use crate::journal::{JournalEntry, TransactionJournal};
use crate::manifest::{ComponentSpec, HookCommand, InstallScope, InstallerManifest, ScopePolicy};
use crate::receipt::{
    InstallReceipt, ReceiptFileAssociation, ReceiptManifestSnapshot, ReceiptRegistryEntry,
};
use crate::step::{CustomStep, CustomStepPhase, StepContext};
use crate::storage::{
    CleanupPolicy, ResolvedStoragePath, StorageCategory, glob_matches, is_safe_cleanup_path,
    is_scoped_match_glob, is_shared_namespace_path, load_storage_pointer_file, merge_storage_paths,
    resolve_storage_paths,
};
use crate::traits::{
    ArpEntry, CancellationToken, FileAssociationRequest, InstallProgress, InstallStage,
    PayloadSource, ProgressSink, ShortcutRequest, SystemAdapter,
};
use crate::vars::{VarContext, expand_path, expand_template, find_unexpanded_env_vars};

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
    /// 是否创建清单中声明的快捷方式。
    pub create_shortcuts: bool,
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
    /// 卸载时是否一并清理缓存目录（默认 `true`）。
    pub remove_cache: bool,
    /// 卸载时是否一并清理用户数据目录（默认 `false`）。
    pub remove_data: bool,
    /// 检测到目标应用进程仍在运行时，是否自动终止这些进程后再继续。
    pub close_running_processes: bool,
}

impl InstallRequest {
    /// 使用清单默认值构造一个标准安装请求。
    #[must_use]
    pub fn for_manifest(manifest: InstallerManifest, action: InstallAction) -> Self {
        let scope = manifest.install.default_scope;
        Self {
            manifest,
            action,
            scope,
            install_dir: None,
            selected_components: Vec::new(),
            create_shortcuts: true,
            add_to_path: true,
            allow_elevation: false,
            allow_downgrade: false,
            dry_run: false,
            force: false,
            elevation_args: Vec::new(),
            remove_cache: true,
            remove_data: false,
            close_running_processes: false,
        }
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
        let Some(receipt) = receipt else {
            return Ok(ExistingInstallState::NotInstalled);
        };

        let current_version = Version::parse(&receipt.version).map_err(|err| {
            InstallerError::ReceiptError(format!(
                "invalid semver version '{}' in existing receipt: {err}",
                receipt.version
            ))
        })?;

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

        let mut selected: HashSet<String> = HashSet::new();
        let mut queue: Vec<String> = Vec::new();

        // 必选组件始终自动纳入。
        for comp in &manifest.components {
            if comp.required && selected.insert(comp.id.clone()) {
                queue.push(comp.id.clone());
            }
        }

        if requested.is_empty() {
            for comp in &manifest.components {
                if comp.default_selected && selected.insert(comp.id.clone()) {
                    queue.push(comp.id.clone());
                }
            }
        } else {
            for id in requested {
                if !comp_map.contains_key(id.as_str()) {
                    return Err(InstallerError::ComponentNotFound(id.clone()));
                }
                if selected.insert(id.clone()) {
                    queue.push(id.clone());
                }
            }
        }

        // BFS 展开所有传递依赖。
        let mut cursor = 0;
        while cursor < queue.len() {
            let current_id = queue[cursor].clone();
            cursor += 1;
            if let Some(spec) = comp_map.get(current_id.as_str()) {
                for dep in &spec.depends_on {
                    if !comp_map.contains_key(dep.as_str()) {
                        return Err(InstallerError::ComponentNotFound(dep.clone()));
                    }
                    if selected.insert(dep.clone()) {
                        queue.push(dep.clone());
                    }
                }
            }
        }

        // 保持清单中声明的稳定顺序返回。
        let ordered = manifest
            .components
            .iter()
            .filter(|c| selected.contains(&c.id))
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

        // 2. 计算目标目录并探测已有安装状态。
        let install_dir =
            self.resolve_install_dir(manifest, request.scope, request.install_dir.as_deref());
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
            Ok(outcome) => {
                journal.cleanup_backups(self.sys);
                if self.sys.is_dir(&backup_root) {
                    let _ = self.sys.remove_dir_all(&backup_root);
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
                if self.sys.is_dir(&backup_root) {
                    let _ = self.sys.remove_dir_all(&backup_root);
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

        // 阶段 3：按组件解压载荷并逐文件登记到事务日志。
        progress.on_progress(InstallProgress::new(
            InstallStage::Extracting,
            35,
            "Extracting component files",
            None,
        ));
        let mut installed_files: Vec<PathBuf> = Vec::new();
        let mut recorded_created_dirs: HashSet<PathBuf> = HashSet::new();
        let total_components = resolved_components.len().max(1);

        for (idx, comp_id) in resolved_components.iter().enumerate() {
            cancel.check()?;
            let Some(spec) = manifest.components.iter().find(|c| c.id == *comp_id) else {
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

            let base_percent = 35u8.saturating_add(((idx * 35) / total_components) as u8);
            let mut on_file = |file_path: &Path, _bytes: u64| -> Result<()> {
                let owned = file_path.to_path_buf();
                if !backed_up_originals.contains(&owned) {
                    journal.record(JournalEntry::CreatedFile(owned.clone()));
                }
                cancel.check()?;
                progress.on_progress(InstallProgress::new(
                    InstallStage::Extracting,
                    base_percent,
                    format!("Extracted component {comp_id}"),
                    Some(owned.display().to_string()),
                ));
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
                if !installed_files.contains(&path) {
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

        // 阶段 4：创建快捷方式。
        let mut created_shortcuts: Vec<PathBuf> = Vec::new();
        if request.create_shortcuts {
            progress.on_progress(InstallProgress::new(
                InstallStage::CreatingShortcuts,
                75,
                "Creating shortcuts",
                None,
            ));
            for spec in &manifest.shortcuts {
                cancel.check()?;
                if !component_is_active(&spec.component, &selected_set) {
                    continue;
                }
                let target_path = install_dir.join(&spec.target);
                let icon_path = spec.icon.as_ref().map(|rel| install_dir.join(rel));
                let arguments = spec
                    .arguments
                    .as_ref()
                    .map(|args| expand_template(args, &var_ctx, self.sys));
                let req = ShortcutRequest {
                    name: spec.name.clone(),
                    target: target_path,
                    arguments,
                    working_dir: install_dir.to_path_buf(),
                    description: spec.description.clone(),
                    icon: icon_path,
                    location: spec.location,
                    scope: request.scope,
                    program_folder: Some(manifest.app.name.clone()),
                };
                let shortcut_path = self.sys.create_shortcut(&req)?;
                if !(preserve_existing_integrations && existing_shortcuts.contains(&shortcut_path))
                {
                    journal.record(JournalEntry::CreatedShortcut(shortcut_path.clone()));
                }
                created_shortcuts.push(shortcut_path);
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
                let command = format!("\"{}\" {expanded_args}", exe_path.display());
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

        // 阶段 7：写入自定义注册表条目。
        let mut written_registry: Vec<ReceiptRegistryEntry> = Vec::new();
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
                let unexpanded = find_unexpanded_env_vars(&expanded.to_string_lossy());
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
                self.sys.copy_file(&current_exe, &target_uninstaller)?;
            }

            // 通过 PathOwnershipBudget 去重计算安装目录（排除临时备份目录）+ 全部存储路径与指针路径的总占用字节。
            let declared_bytes: u64 = manifest
                .components
                .iter()
                .filter(|c| selected_set.contains(c.id.as_str()))
                .map(|c| c.size_bytes)
                .fold(0u64, u64::saturating_add);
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
                "\"{}\" --uninstall --dir \"{}\"",
                target_uninstaller.display(),
                install_dir.display()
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
                    "\"{}\" --uninstall --dir \"{}\"",
                    old_uninstaller.display(),
                    old_receipt.install_dir.display()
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
            path_entries: added_path_entries,
            file_associations: registered_assocs,
            registry_entries: written_registry,
            created_registry_keys: Vec::new(),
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

    /// 执行卸载流程：读取安装收据，依次清理快捷方式、PATH、文件关联、注册表、ARP、文件与空目录。
    fn execute_uninstall(
        &self,
        request: &InstallRequest,
        progress: &dyn ProgressSink,
        cancel: &CancellationToken,
    ) -> Result<InstallOutcome> {
        let manifest = &request.manifest;
        progress.on_progress(InstallProgress::new(
            InstallStage::Preflight,
            5,
            "Preparing uninstallation",
            None,
        ));
        cancel.check()?;

        let install_dir =
            self.resolve_install_dir(manifest, request.scope, request.install_dir.as_deref());
        let Some(receipt) = InstallReceipt::load_from_adapter(self.sys, &install_dir)? else {
            return Err(InstallerError::NotInstalled(install_dir));
        };

        self.check_elevation(
            receipt.scope,
            request.allow_elevation,
            &request.elevation_args,
        )?;
        self.check_running_processes(
            manifest,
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

        let var_ctx = VarContext::from_manifest(manifest, Some(install_dir.clone()));
        let mut warnings = Vec::new();
        let mut removed_files = Vec::new();

        // Pre-uninstall hooks。
        if !manifest.hooks.pre_uninstall.is_empty() {
            progress.on_progress(InstallProgress::new(
                InstallStage::RunningPreHooks,
                15,
                "Running pre-uninstall hooks",
                None,
            ));
            self.run_hooks(
                &manifest.hooks.pre_uninstall,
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

        // 1. 删除快捷方式。
        for shortcut in &receipt.shortcuts {
            if self.sys.path_exists(shortcut) {
                self.sys.remove_shortcut(shortcut)?;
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

        // 4. 删除自定义注册表值。
        for reg in &receipt.registry_entries {
            self.sys.delete_registry_value(
                reg.hive,
                receipt.scope,
                &reg.subkey,
                &reg.value_name,
            )?;
        }

        // 5. 注销 ARP 入口。
        if receipt.arp_registered {
            self.sys.unregister_arp(&receipt.app_id, receipt.scope)?;
        }

        // 6. 删除已安装业务文件与收据文件。
        for file_path in &receipt.installed_files {
            cancel.check()?;
            if self.sys.path_exists(file_path) {
                self.sys.remove_file(file_path)?;
                removed_files.push(file_path.clone());
            }
        }
        let receipt_path = InstallReceipt::receipt_path(&install_dir);
        if self.sys.path_exists(&receipt_path) {
            self.sys.remove_file(&receipt_path)?;
        }

        // 7. 合并静态收据存储路径与运行期指针文件发现的自定义路径，按两档开关与策略安全清理。
        let merged_storage = if let Some(ptr_path) = &receipt.storage_pointer_file {
            let loaded = load_storage_pointer_file(self.sys, ptr_path, &var_ctx);
            warnings.extend(loaded.warnings);
            merge_storage_paths(&receipt.storage_paths, &loaded.paths)
        } else {
            receipt.storage_paths.clone()
        };
        remove_storage_paths(
            self.sys,
            &merged_storage,
            request.remove_cache,
            request.remove_data,
            cancel,
            &mut warnings,
        )?;

        // 8. 尝试删除自包含卸载器副本；若当前进程即该卸载器导致文件被锁则安排退出后延迟自删。
        let mut deferred_self_uninstaller: Option<PathBuf> = None;
        if let Some(uninstaller) = &receipt.uninstaller_path
            && self.sys.path_exists(uninstaller)
        {
            match self.sys.remove_file(uninstaller) {
                Ok(()) => removed_files.push(uninstaller.clone()),
                Err(err) => {
                    let is_self_exe =
                        self.sys.current_executable().ok().is_some_and(|cur| {
                            paths_equivalent_case_insensitive(uninstaller, &cur)
                        });
                    if is_self_exe {
                        deferred_self_uninstaller = Some(uninstaller.clone());
                        warnings.push(format!(
                            "deferred removal of running uninstaller '{}': {err}",
                            uninstaller.display()
                        ));
                    } else {
                        return Err(err);
                    }
                }
            }
        }

        // 9. 沿全部祖先目录（含 runtime/ 等中间空目录直至安装根目录）按由深到浅顺序清理空目录。
        let mut candidate_dirs: Vec<PathBuf> = Vec::new();
        for file_path in &receipt.installed_files {
            let mut cur = file_path.parent();
            while let Some(dir) = cur {
                if !dir.starts_with(&install_dir) {
                    break;
                }
                candidate_dirs.push(dir.to_path_buf());
                if dir == install_dir {
                    break;
                }
                cur = dir.parent();
            }
        }
        candidate_dirs.push(install_dir.clone());
        candidate_dirs.sort_by(|a, b| {
            b.components()
                .count()
                .cmp(&a.components().count())
                .then_with(|| a.cmp(b))
        });
        candidate_dirs.dedup();
        for dir in candidate_dirs {
            if dir.starts_with(&install_dir) && self.sys.is_dir(&dir) {
                let _ = self.sys.remove_dir(&dir);
            }
        }

        if let Some(uninstaller_exe) = deferred_self_uninstaller {
            let _ = self
                .sys
                .schedule_self_delete(&uninstaller_exe, &install_dir);
        }

        if env_changed {
            self.sys.broadcast_environment_change()?;
        }

        // Post-uninstall hooks。
        if !manifest.hooks.post_uninstall.is_empty() {
            progress.on_progress(InstallProgress::new(
                InstallStage::RunningPostHooks,
                90,
                "Running post-uninstall hooks",
                None,
            ));
            self.run_hooks(
                &manifest.hooks.post_uninstall,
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
            let _ = self.sys.terminate_processes(&running)?;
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

/// 判断可选组件引用在当前选中组件集合中是否生效。
fn component_is_active(component: &Option<String>, selected: &HashSet<&str>) -> bool {
    match component {
        Some(id) => selected.contains(id.as_str()),
        None => true,
    }
}

/// 跨平台比较两条路径是否等价（统一分隔符、去除尾部斜杠并忽略 ASCII 大小写）。
fn paths_equivalent_case_insensitive(lhs: &Path, rhs: &Path) -> bool {
    let normalize = |p: &Path| {
        p.to_string_lossy()
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_ascii_lowercase()
    };
    normalize(lhs) == normalize(rhs)
}

/// 判断单条存储路径在当前卸载勾选状态下是否应当被清理。
fn should_remove_storage_entry(
    entry: &ResolvedStoragePath,
    remove_cache: bool,
    remove_data: bool,
) -> bool {
    match entry.cleanup_policy {
        CleanupPolicy::AlwaysRemove => true,
        CleanupPolicy::NeverRemove => false,
        CleanupPolicy::RemoveByDefault => remove_cache,
        CleanupPolicy::KeepByDefault => remove_data,
    }
}

/// 按策略安全清理强类型存储路径列表（100% 经由 SystemAdapter，支持嵌套保留、glob 定向删除与空父目录回收）。
fn remove_storage_paths(
    sys: &dyn SystemAdapter,
    entries: &[ResolvedStoragePath],
    remove_cache: bool,
    remove_data: bool,
    cancel: &CancellationToken,
    warnings: &mut Vec<String>,
) -> Result<()> {
    let mut to_remove: Vec<&ResolvedStoragePath> = Vec::new();
    let mut to_preserve: Vec<PathBuf> = Vec::new();

    for entry in entries {
        if should_remove_storage_entry(entry, remove_cache, remove_data) {
            to_remove.push(entry);
        } else if entry.match_glob.is_none() && !entry.path.as_os_str().is_empty() {
            to_preserve.push(entry.path.clone());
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
                            let res = if sys.is_dir(&child) {
                                sys.remove_dir_all(&child)
                            } else {
                                sys.remove_file(&child)
                            };
                            if let Err(err) = res {
                                warnings.push(format!(
                                    "failed to remove matched entry '{}': {err}",
                                    child.display()
                                ));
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
                sys.remove_dir_all(&entry.path)?;
            } else {
                sys.remove_file(&entry.path)?;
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
            if let Err(err) = sys.remove_dir_all(&path) {
                warnings.push(format!(
                    "failed to remove directory '{}': {err}",
                    path.display()
                ));
            }
        } else if let Err(err) = sys.remove_file(&path) {
            warnings.push(format!("failed to remove file '{}': {err}", path.display()));
        }
    }
    Ok(())
}
