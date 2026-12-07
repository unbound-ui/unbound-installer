//! 安装收据（InstallReceipt）的持久化模型与读写逻辑。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{InstallerError, Result};
use crate::manifest::{CURRENT_SCHEMA_VERSION, InstallScope, RegistryHive};
use crate::traits::SystemAdapter;

/// 安装目录下持久化收据的标准文件名。
pub const RECEIPT_FILENAME: &str = ".unbound-installer-receipt.json";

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

/// 收据中记录的已注册文件关联信息。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReceiptFileAssociation {
    /// 文件扩展名（例如 `.myapp`）。
    pub extension: String,
    /// Windows ProgID 标识符。
    pub prog_id: String,
}

/// 持久化于安装目录的本地安装状态收据，用于升级探测、修复、修改与精准卸载。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallReceipt {
    /// 收据模式版本号。
    #[serde(default = "default_receipt_schema")]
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
    #[serde(default)]
    pub installed_components: Vec<String>,
    /// 已安装的文件路径列表。
    #[serde(default)]
    pub installed_files: Vec<PathBuf>,
    /// 已创建的快捷方式路径列表。
    #[serde(default)]
    pub shortcuts: Vec<PathBuf>,
    /// 已添加到 PATH 的目录列表。
    #[serde(default)]
    pub path_entries: Vec<PathBuf>,
    /// 已注册的文件关联列表。
    #[serde(default)]
    pub file_associations: Vec<ReceiptFileAssociation>,
    /// 已写入的注册表条目列表。
    #[serde(default)]
    pub registry_entries: Vec<ReceiptRegistryEntry>,
    /// 是否已在 ARP 中注册卸载入口。
    #[serde(default)]
    pub arp_registered: bool,
    /// 自包含卸载器副本路径。
    #[serde(default)]
    pub uninstaller_path: Option<PathBuf>,
    /// 安装时展开并持久化的用户数据目录路径列表（卸载时默认保留）。
    #[serde(default)]
    pub data_dirs: Vec<PathBuf>,
    /// 安装时展开并持久化的缓存目录路径列表（卸载时默认清理）。
    #[serde(default)]
    pub cache_dirs: Vec<PathBuf>,
}

impl InstallReceipt {
    /// 计算指定安装目录对应的收据文件完整路径。
    #[must_use]
    pub fn receipt_path(install_dir: &Path) -> PathBuf {
        install_dir.join(RECEIPT_FILENAME)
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

/// 返回默认收据模式版本号。
fn default_receipt_schema() -> u32 {
    CURRENT_SCHEMA_VERSION
}
