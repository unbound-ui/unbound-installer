use std::path::{Path, PathBuf};

use serde::{Deserialize, Deserializer, Serialize};

use crate::error::{InstallerError, Result};
use crate::manifest::{
    CURRENT_SCHEMA_VERSION, FileAssociationSpec, HooksSpec, InstallScope, PathEntrySpec,
    RegistryHive, ShortcutLocation, ShortcutSpec,
};
use crate::storage::{CleanupPolicy, ResolvedStoragePath, StorageCategory};
use crate::traits::SystemAdapter;

pub const RECEIPT_FILENAME: &str = ".unbound-installer-receipt.json";

pub const ARTIFACTS_PROTOCOL_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReceiptRegistryEntry {
    pub hive: RegistryHive,
    pub subkey: String,
    pub value_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ReceiptCreatedRegistryKey {
    pub hive: RegistryHive,
    pub subkey: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReceiptFileAssociation {
    pub extension: String,
    pub prog_id: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReceiptManifestSnapshot {
    pub publisher: String,
    pub executable: String,
    #[serde(default)]
    pub running_processes: Vec<String>,
    #[serde(default)]
    pub hooks: HooksSpec,
    #[serde(default)]
    pub storage_paths: Vec<ResolvedStoragePath>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_pointer_file: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub install_dir_cleanup_globs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifacts_protocol_version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shortcuts: Option<Vec<ShortcutSpec>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_entries: Option<Vec<PathEntrySpec>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_associations: Option<Vec<FileAssociationSpec>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InstallReceipt {
    pub schema_version: u32,
    pub app_id: String,
    pub app_name: String,
    pub version: String,
    pub scope: InstallScope,
    pub install_dir: PathBuf,
    pub installed_components: Vec<String>,
    pub installed_files: Vec<PathBuf>,
    pub shortcuts: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shortcut_locations_offered: Vec<ShortcutLocation>,
    pub path_entries: Vec<PathBuf>,
    pub file_associations: Vec<ReceiptFileAssociation>,
    pub registry_entries: Vec<ReceiptRegistryEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub created_registry_keys: Vec<ReceiptCreatedRegistryKey>,
    pub arp_registered: bool,
    pub uninstaller_path: Option<PathBuf>,
    pub owns_install_dir: bool,
    #[serde(default)]
    pub storage_paths: Vec<ResolvedStoragePath>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_pointer_file: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub install_dir_cleanup_globs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_snapshot: Option<ReceiptManifestSnapshot>,
}

#[derive(Deserialize)]
struct InstallReceiptWire {
    #[serde(default = "default_legacy_schema")]
    schema_version: u32,
    app_id: String,
    app_name: String,
    version: String,
    scope: InstallScope,
    install_dir: PathBuf,
    #[serde(default)]
    installed_components: Vec<String>,
    #[serde(default)]
    installed_files: Vec<PathBuf>,
    #[serde(default)]
    shortcuts: Vec<PathBuf>,
    #[serde(default)]
    shortcut_locations_offered: Vec<ShortcutLocation>,
    #[serde(default)]
    path_entries: Vec<PathBuf>,
    #[serde(default)]
    file_associations: Vec<ReceiptFileAssociation>,
    #[serde(default)]
    registry_entries: Vec<ReceiptRegistryEntry>,
    #[serde(default)]
    created_registry_keys: Vec<ReceiptCreatedRegistryKey>,
    #[serde(default)]
    arp_registered: bool,
    #[serde(default)]
    uninstaller_path: Option<PathBuf>,
    #[serde(default)]
    owns_install_dir: Option<bool>,
    #[serde(default)]
    storage_paths: Vec<ResolvedStoragePath>,
    #[serde(default)]
    storage_pointer_file: Option<PathBuf>,
    #[serde(default)]
    install_dir_cleanup_globs: Vec<String>,
    #[serde(default)]
    manifest_snapshot: Option<ReceiptManifestSnapshot>,
    #[serde(default)]
    data_dirs: Vec<PathBuf>,
    #[serde(default)]
    cache_dirs: Vec<PathBuf>,
}

impl<'de> Deserialize<'de> for InstallReceipt {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let wire = InstallReceiptWire::deserialize(deserializer)?;
        let mut storage_paths = wire.storage_paths;

        if storage_paths.is_empty() && (!wire.data_dirs.is_empty() || !wire.cache_dirs.is_empty()) {
            for dir in wire.data_dirs {
                storage_paths.push(ResolvedStoragePath {
                    path: dir,
                    category: StorageCategory::UserData,
                    cleanup_policy: CleanupPolicy::KeepByDefault,
                    prune_empty_parent: false,
                    match_glob: None,
                });
            }
            for dir in wire.cache_dirs {
                storage_paths.push(ResolvedStoragePath {
                    path: dir,
                    category: StorageCategory::Cache,
                    cleanup_policy: CleanupPolicy::RemoveByDefault,
                    prune_empty_parent: false,
                    match_glob: None,
                });
            }
        }

        let owns_install_dir = if wire.schema_version < CURRENT_SCHEMA_VERSION {
            false
        } else {
            wire.owns_install_dir.unwrap_or(false)
        };

        Ok(Self {
            schema_version: wire.schema_version,
            app_id: wire.app_id,
            app_name: wire.app_name,
            version: wire.version,
            scope: wire.scope,
            install_dir: wire.install_dir,
            installed_components: wire.installed_components,
            installed_files: wire.installed_files,
            shortcuts: wire.shortcuts,
            shortcut_locations_offered: wire.shortcut_locations_offered,
            path_entries: wire.path_entries,
            file_associations: wire.file_associations,
            registry_entries: wire.registry_entries,
            created_registry_keys: wire.created_registry_keys,
            arp_registered: wire.arp_registered,
            uninstaller_path: wire.uninstaller_path,
            owns_install_dir,
            storage_paths,
            storage_pointer_file: wire.storage_pointer_file,
            install_dir_cleanup_globs: wire.install_dir_cleanup_globs,
            manifest_snapshot: wire.manifest_snapshot,
        })
    }
}

impl InstallReceipt {
    #[must_use]
    pub fn receipt_path(install_dir: &Path) -> PathBuf {
        install_dir.join(RECEIPT_FILENAME)
    }

    #[must_use]
    pub fn regenerable_dirs(&self) -> Vec<PathBuf> {
        self.storage_paths
            .iter()
            .filter(|entry| entry.category.is_regenerable())
            .map(|entry| entry.path.clone())
            .collect()
    }

    #[must_use]
    pub fn user_data_dirs(&self) -> Vec<PathBuf> {
        self.storage_paths
            .iter()
            .filter(|entry| entry.category.is_user_data_tier())
            .map(|entry| entry.path.clone())
            .collect()
    }

    pub fn load_from_adapter(sys: &dyn SystemAdapter, install_dir: &Path) -> Result<Option<Self>> {
        let path = Self::receipt_path(install_dir);
        if !sys.path_exists(&path) {
            return Ok(None);
        }
        let bytes = sys.read_file(&path)?;
        let receipt = serde_json::from_slice(&bytes).map_err(|err| {
            InstallerError::ReceiptError(format!(
                "failed to deserialize receipt at {}: {err}",
                path.display()
            ))
        })?;
        Ok(Some(receipt))
    }

    pub fn save_to_adapter(&self, sys: &dyn SystemAdapter) -> Result<PathBuf> {
        let path = Self::receipt_path(&self.install_dir);
        let bytes = serde_json::to_vec_pretty(self).map_err(|err| {
            InstallerError::ReceiptError(format!("failed to serialize receipt: {err}"))
        })?;
        sys.write_file(&path, &bytes)?;
        Ok(path)
    }
}

fn default_legacy_schema() -> u32 {
    1
}
