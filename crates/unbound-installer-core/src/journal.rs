use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::manifest::{InstallScope, RegistryHive, RegistryValue};
use crate::step::{CustomStep, StepContext};
use crate::traits::{ArpEntry, FileAssociationRequest, ShortcutRequest, SystemAdapter};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JournalEntry {
    CreatedFile(PathBuf),
    BackedUpFile {
        original: PathBuf,
        backup: PathBuf,
    },
    CreatedDir(PathBuf),
    CreatedShortcut(PathBuf),
    RegistryValueChanged {
        hive: RegistryHive,
        scope: InstallScope,
        subkey: String,
        value_name: String,
        previous: Option<RegistryValue>,
    },
    AddedToPath {
        dir: PathBuf,
        scope: InstallScope,
    },
    RegisteredFileAssociation {
        extension: String,
        prog_id: String,
        scope: InstallScope,
    },
    RegisteredArp {
        app_id: String,
        scope: InstallScope,
    },
    ReplacedArp(Box<ArpEntry>),
    RemovedShortcut(Box<ShortcutRequest>),
    RemovedFromPath {
        dir: PathBuf,
        scope: InstallScope,
    },
    UnregisteredFileAssociation(Box<FileAssociationRequest>),
    CustomStepExecuted {
        step_id: String,
    },
}

#[derive(Debug, Default)]
pub struct TransactionJournal {
    entries: Mutex<Vec<JournalEntry>>,
}

impl TransactionJournal {
    #[must_use]
    pub fn new() -> Self {
        Self {
            entries: Mutex::new(Vec::new()),
        }
    }

    pub fn record(&self, entry: JournalEntry) {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.push(entry);
    }

    #[must_use]
    pub fn len(&self) -> usize {
        let guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[must_use]
    pub fn entries(&self) -> Vec<JournalEntry> {
        let guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.clone()
    }

    pub fn rollback(&self, sys: &dyn SystemAdapter) -> Vec<String> {
        self.rollback_with_steps(sys, &[], None)
    }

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
