//! 安装收据（InstallReceipt）的持久化模型、完整卸载快照与 v1 旧版收据只读兼容。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Deserializer, Serialize};

use crate::error::{InstallerError, Result};
use crate::manifest::{
    CURRENT_SCHEMA_VERSION, FileAssociationSpec, HooksSpec, InstallScope, PathEntrySpec,
    RegistryHive, ShortcutLocation, ShortcutSpec,
};
use crate::storage::{CleanupPolicy, ResolvedStoragePath, StorageCategory};
use crate::traits::SystemAdapter;

/// 安装目录下持久化收据的标准文件名。
pub const RECEIPT_FILENAME: &str = ".unbound-installer-receipt.json";

/// 收据产物声明快照的协议版本号（与 `InstallReceipt::schema_version = 2` 保持增量兼容）。
pub const ARTIFACTS_PROTOCOL_VERSION: u32 = 1;

/// 收据中记录的已写入注册表条目定位信息。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReceiptRegistryEntry {
    /// 实际写入的注册表根键（已解析 AutoScope）。
    pub hive: RegistryHive,
    /// 注册表子键路径。
    pub subkey: String,
    /// 注册表值名称。
    pub value_name: String,
}

/// 收据中记录的本次安装实际新建的注册表子键路径（卸载时按由深到浅逆序回收空键）。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ReceiptCreatedRegistryKey {
    /// 实际写入的注册表根键（已解析 AutoScope）。
    pub hive: RegistryHive,
    /// 新建的注册表子键路径。
    pub subkey: String,
}

/// 收据中记录的已注册文件关联信息。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReceiptFileAssociation {
    /// 文件扩展名（例如 `.myapp`）。
    pub extension: String,
    /// Windows ProgID 标识符。
    pub prog_id: String,
}

/// 持久化于安装收据中的完整维护与卸载清单快照（供无载荷纯 Stub 还原进程检测、钩子、清理规则与产物声明）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReceiptManifestSnapshot {
    /// 发布者名称。
    pub publisher: String,
    /// 主可执行文件相对于安装目录的路径。
    pub executable: String,
    /// 卸载前需要检查或终止的运行中进程名列表。
    #[serde(default)]
    pub running_processes: Vec<String>,
    /// 安装/卸载生命周期钩子。
    #[serde(default)]
    pub hooks: HooksSpec,
    /// 安装期展开并固化的强类型存储路径列表。
    #[serde(default)]
    pub storage_paths: Vec<ResolvedStoragePath>,
    /// 安装期展开的可选运行期存储指针文件路径。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_pointer_file: Option<PathBuf>,
    /// 安装目录内允许额外清理的文件通配符列表。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub install_dir_cleanup_globs: Vec<String>,
    /// 应用图标相对路径（用于维护模式重建快捷方式时的图标回退）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// 产物声明协议版本号（当前为 `ARTIFACTS_PROTOCOL_VERSION`；旧版 v2 收据缺失时为 `None`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifacts_protocol_version: Option<u32>,
    /// 安装期清单声明的快捷方式规格快照（供纯 Stub 维护模式探测与按需重放）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shortcuts: Option<Vec<ShortcutSpec>>,
    /// 安装期清单声明的 PATH 环境变量条目快照（供纯 Stub 维护模式探测与按需重放）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_entries: Option<Vec<PathEntrySpec>>,
    /// 安装期清单声明的文件扩展名关联快照（供纯 Stub 维护模式探测与按需重放）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_associations: Option<Vec<FileAssociationSpec>>,
}

/// 持久化于安装目录的本地安装状态收据，用于升级探测、修复、修改与精准卸载。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InstallReceipt {
    /// 收据模式版本号（当前为 2；读取层只读兼容旧版 1）。
    pub schema_version: u32,
    /// 应用唯一标识符。
    pub app_id: String,
    /// 应用展示名称。
    pub app_name: String,
    /// 已安装的应用版本号（SemVer）。
    pub version: String,
    /// 安装作用域。
    pub scope: InstallScope,
    /// 安装根目录。
    pub install_dir: PathBuf,
    /// 已安装的组件 ID 列表。
    pub installed_components: Vec<String>,
    /// 已安装的文件路径列表。
    pub installed_files: Vec<PathBuf>,
    /// 已创建的快捷方式路径列表（含跨平台多落盘副本）。
    pub shortcuts: Vec<PathBuf>,
    /// 安装期清单曾提供过的快捷方式位置集合（用于升级/修复/修改区分主动取消与历史旧收据）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shortcut_locations_offered: Vec<ShortcutLocation>,
    /// 已添加到 PATH 的目录列表。
    pub path_entries: Vec<PathBuf>,
    /// 已注册的文件关联列表。
    pub file_associations: Vec<ReceiptFileAssociation>,
    /// 已写入的注册表条目列表。
    pub registry_entries: Vec<ReceiptRegistryEntry>,
    /// 本次安装实际新建的注册表子键列表（供卸载回收变空子键）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub created_registry_keys: Vec<ReceiptCreatedRegistryKey>,
    /// 是否已在 ARP 中注册卸载入口。
    pub arp_registered: bool,
    /// 自包含卸载器副本路径。
    pub uninstaller_path: Option<PathBuf>,
    /// 本安装是否独占安装目录（新建或安装前为空则为 `true`；旧版 v1 收据读取时保守默认 `false`）。
    pub owns_install_dir: bool,
    /// 已展开的强类型存储路径分类列表。
    #[serde(default)]
    pub storage_paths: Vec<ResolvedStoragePath>,
    /// 已展开的可选运行期存储指针文件路径。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_pointer_file: Option<PathBuf>,
    /// 安装目录内允许额外清理的通配符列表（如 `*.old`、`*.bak`）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub install_dir_cleanup_globs: Vec<String>,
    /// 卸载所需的完整清单快照（真实主程序名、发布者、运行进程、钩子与存储规则）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_snapshot: Option<ReceiptManifestSnapshot>,
}

/// 用于同时反序列化新版 v2 收据与旧版 v1 收据（含历史 `data_dirs`/`cache_dirs` 字段）的内部传输结构。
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
    /// 旧版 v1 收据遗留的用户数据目录列表（仅用于一次性只读反序列化兼容）。
    #[serde(default)]
    data_dirs: Vec<PathBuf>,
    /// 旧版 v1 收据遗留的缓存目录列表（仅用于一次性只读反序列化兼容）。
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

        // 一次性只读兼容旧版 v1 收据：将历史 data_dirs / cache_dirs 转换为强类型 ResolvedStoragePath。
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

        // 旧版 v1 收据保守将 owns_install_dir 置为 false，防止误删非独占目录。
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
    /// 计算指定安装目录对应的收据文件完整路径。
    #[must_use]
    pub fn receipt_path(install_dir: &Path) -> PathBuf {
        install_dir.join(RECEIPT_FILENAME)
    }

    /// 返回当前收据中属于可再生资产档的路径列表（`cache`/`logs`/`crash_dumps`/`updates`/`runtime`/`temp`）。
    #[must_use]
    pub fn regenerable_dirs(&self) -> Vec<PathBuf> {
        self.storage_paths
            .iter()
            .filter(|entry| entry.category.is_regenerable())
            .map(|entry| entry.path.clone())
            .collect()
    }

    /// 返回当前收据中属于用户数据与配置档的路径列表（`user_data`/`config`）。
    #[must_use]
    pub fn user_data_dirs(&self) -> Vec<PathBuf> {
        self.storage_paths
            .iter()
            .filter(|entry| entry.category.is_user_data_tier())
            .map(|entry| entry.path.clone())
            .collect()
    }

    /// 通过 SystemAdapter 从指定安装目录读取收据；若收据不存在则返回 `Ok(None)`。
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

    /// 通过 SystemAdapter 将收据持久化写入安装目录。
    pub fn save_to_adapter(&self, sys: &dyn SystemAdapter) -> Result<PathBuf> {
        let path = Self::receipt_path(&self.install_dir);
        let bytes = serde_json::to_vec_pretty(self).map_err(|err| {
            InstallerError::ReceiptError(format!("failed to serialize receipt: {err}"))
        })?;
        sys.write_file(&path, &bytes)?;
        Ok(path)
    }
}

/// 缺少 `schema_version` 的历史收据按 v1 处理。
fn default_legacy_schema() -> u32 {
    1
}
