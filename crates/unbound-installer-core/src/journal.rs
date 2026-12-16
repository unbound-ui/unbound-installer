//! 事务日志（TransactionJournal）与严格 LIFO 逆序回滚实现。

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::manifest::{InstallScope, RegistryHive, RegistryValue};
use crate::step::{CustomStep, StepContext};
use crate::traits::{ArpEntry, FileAssociationRequest, ShortcutRequest, SystemAdapter};

/// 单条可逆系统变更记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JournalEntry {
    /// 本次事务新建的文件（回滚时删除）。
    CreatedFile(PathBuf),
    /// 覆盖前备份的旧文件（回滚时从备份还原并清理备份）。
    BackedUpFile {
        /// 原始目标路径。
        original: PathBuf,
        /// 备份文件路径。
        backup: PathBuf,
    },
    /// 本次事务新建的目录（回滚时尝试删除空目录）。
    CreatedDir(PathBuf),
    /// 本次事务创建的快捷方式（回滚时删除）。
    CreatedShortcut(PathBuf),
    /// 注册表值变更（回滚时恢复旧值，或原不存在时删除该值）。
    RegistryValueChanged {
        /// 注册表根键。
        hive: RegistryHive,
        /// 安装作用域。
        scope: InstallScope,
        /// 注册表子键路径。
        subkey: String,
        /// 注册表值名称。
        value_name: String,
        /// 变更前的旧值；None 表示此前不存在。
        previous: Option<RegistryValue>,
    },
    /// 本次事务新增的 PATH 目录条目（回滚时移除）。
    AddedToPath {
        /// 加入 PATH 的目录。
        dir: PathBuf,
        /// 安装作用域。
        scope: InstallScope,
    },
    /// 本次事务注册的文件关联（回滚时注销）。
    RegisteredFileAssociation {
        /// 文件扩展名。
        extension: String,
        /// ProgID 标识符。
        prog_id: String,
        /// 安装作用域。
        scope: InstallScope,
    },
    /// 本次事务注册的 ARP 卸载入口（回滚时注销）。
    RegisteredArp {
        /// 应用唯一标识符。
        app_id: String,
        /// 安装作用域。
        scope: InstallScope,
    },
    /// 本次事务覆写的既有 ARP 卸载入口（回滚时恢复旧版 ARP 元数据而非注销）。
    ReplacedArp(Box<ArpEntry>),
    /// 本次事务移除的快捷方式（回滚时按原请求重建）。
    RemovedShortcut(Box<ShortcutRequest>),
    /// 本次事务移除的 PATH 目录条目（回滚时重新加入）。
    RemovedFromPath {
        /// 被移除的目录。
        dir: PathBuf,
        /// 安装作用域。
        scope: InstallScope,
    },
    /// 本次事务注销的文件关联（回滚时重新注册）。
    UnregisteredFileAssociation(Box<FileAssociationRequest>),
    /// 本次事务已执行的原生自定义步骤（回滚时按 LIFO 逆序调用对应 `CustomStep::rollback`）。
    CustomStepExecuted {
        /// 自定义步骤唯一标识符。
        step_id: String,
    },
}

/// 线程安全的事务变更日志，用于在失败或取消时按 LIFO 逆序恢复系统状态。
#[derive(Debug, Default)]
pub struct TransactionJournal {
    entries: Mutex<Vec<JournalEntry>>,
}

impl TransactionJournal {
    /// 创建一个空的事务日志。
    #[must_use]
    pub fn new() -> Self {
        Self {
            entries: Mutex::new(Vec::new()),
        }
    }

    /// 追加一条可逆变更记录。
    pub fn record(&self, entry: JournalEntry) {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.push(entry);
    }

    /// 返回当前已记录的变更条数。
    #[must_use]
    pub fn len(&self) -> usize {
        let guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.len()
    }

    /// 判断事务日志是否为空。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 获取当前所有日志条目的快照副本（按记录顺序）。
    #[must_use]
    pub fn entries(&self) -> Vec<JournalEntry> {
        let guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.clone()
    }

    /// 按严格 LIFO 逆序执行回滚，并返回单项回滚失败时的英文诊断信息列表。
    pub fn rollback(&self, sys: &dyn SystemAdapter) -> Vec<String> {
        self.rollback_with_steps(sys, &[], None)
    }

    /// 按严格 LIFO 逆序执行回滚（同时支持逆序回滚已执行的原生自定义步骤），
    /// 并返回单项回滚失败时的英文诊断信息列表。
    pub fn rollback_with_steps(
        &self,
        sys: &dyn SystemAdapter,
        custom_steps: &[Arc<dyn CustomStep>],
        step_ctx: Option<&StepContext<'_>>,
    ) -> Vec<String> {
        let snapshot = self.entries();
        let mut diagnostics = Vec::new();

        for entry in snapshot.into_iter().rev() {
            match entry {
                JournalEntry::CreatedFile(path) => {
                    if sys.path_exists(&path)
                        && let Err(err) = sys.remove_file(&path)
                    {
                        diagnostics.push(format!(
                            "failed to remove created file '{}': {err}",
                            path.display()
                        ));
                    }
                }
                JournalEntry::BackedUpFile { original, backup } => {
                    if sys.path_exists(&backup) {
                        if let Some(parent) = original.parent()
                            && !sys.path_exists(parent)
                            && let Err(err) = sys.create_dir_all(parent)
                        {
                            diagnostics.push(format!(
                                "failed to recreate parent directory '{}': {err}",
                                parent.display()
                            ));
                        }
                        if let Err(err) = sys.copy_file(&backup, &original) {
                            diagnostics.push(format!(
                                "failed to restore backup '{}' to '{}': {err}",
                                backup.display(),
                                original.display()
                            ));
                        } else if let Err(err) = sys.remove_file(&backup) {
                            diagnostics.push(format!(
                                "failed to remove backup file '{}': {err}",
                                backup.display()
                            ));
                        }
                    }
                }
                JournalEntry::CreatedDir(path) => {
                    if sys.is_dir(&path)
                        && let Err(err) = sys.remove_dir(&path)
                    {
                        diagnostics.push(format!(
                            "failed to remove created directory '{}': {err}",
                            path.display()
                        ));
                    }
                }
                JournalEntry::CreatedShortcut(path) => {
                    if sys.path_exists(&path)
                        && let Err(err) = sys.remove_shortcut(&path)
                    {
                        diagnostics.push(format!(
                            "failed to remove shortcut '{}': {err}",
                            path.display()
                        ));
                    }
                }
                JournalEntry::RegistryValueChanged {
                    hive,
                    scope,
                    subkey,
                    value_name,
                    previous,
                } => {
                    let op_res = match previous {
                        Some(old_value) => {
                            sys.write_registry(hive, scope, &subkey, &value_name, &old_value)
                        }
                        None => sys.delete_registry_value(hive, scope, &subkey, &value_name),
                    };
                    if let Err(err) = op_res {
                        diagnostics.push(format!(
                            "failed to rollback registry value '{subkey}\\{value_name}': {err}"
                        ));
                    }
                }
                JournalEntry::AddedToPath { dir, scope } => {
                    if let Err(err) = sys.remove_from_path(&dir, scope) {
                        diagnostics.push(format!(
                            "failed to remove '{}' from PATH: {err}",
                            dir.display()
                        ));
                    }
                }
                JournalEntry::RegisteredFileAssociation {
                    extension,
                    prog_id,
                    scope,
                } => {
                    if let Err(err) = sys.unregister_file_association(&extension, &prog_id, scope) {
                        diagnostics.push(format!(
                            "failed to unregister file association '{extension}' ({prog_id}): {err}"
                        ));
                    }
                }
                JournalEntry::RegisteredArp { app_id, scope } => {
                    if let Err(err) = sys.unregister_arp(&app_id, scope) {
                        diagnostics.push(format!("failed to unregister ARP for '{app_id}': {err}"));
                    }
                }
                JournalEntry::ReplacedArp(previous) => {
                    if let Err(err) = sys.register_arp(&previous) {
                        diagnostics.push(format!(
                            "failed to restore previous ARP for '{}': {err}",
                            previous.app_id
                        ));
                    }
                }
                JournalEntry::RemovedShortcut(req) => {
                    if let Err(err) = sys.create_shortcuts(&req) {
                        diagnostics.push(format!(
                            "failed to restore removed shortcut '{}': {err}",
                            req.name
                        ));
                    }
                }
                JournalEntry::RemovedFromPath { dir, scope } => {
                    if let Err(err) = sys.add_to_path(&dir, scope) {
                        diagnostics.push(format!(
                            "failed to restore '{}' to PATH: {err}",
                            dir.display()
                        ));
                    }
                }
                JournalEntry::UnregisteredFileAssociation(req) => {
                    if let Err(err) = sys.register_file_association(&req) {
                        diagnostics.push(format!(
                            "failed to restore file association '{}' ({}): {err}",
                            req.extension, req.prog_id
                        ));
                    }
                }
                JournalEntry::CustomStepExecuted { step_id } => {
                    if let Some(ctx) = step_ctx
                        && let Some(step) = custom_steps.iter().find(|s| s.id() == step_id)
                        && let Err(err) = step.rollback(ctx)
                    {
                        diagnostics
                            .push(format!("failed to rollback custom step '{step_id}': {err}"));
                    }
                }
            }
        }

        diagnostics
    }

    /// 事务提交成功后清理所有临时备份文件。
    pub fn cleanup_backups(&self, sys: &dyn SystemAdapter) {
        for entry in self.entries() {
            if let JournalEntry::BackedUpFile { backup, .. } = entry
                && sys.path_exists(&backup)
            {
                let _ = sys.remove_file(&backup);
            }
        }
    }
}
