//! 声明式安装清单（InstallerManifest）的数据模型、序列化与语义校验（Schema v2）。

use std::collections::{HashMap, HashSet};

use semver::Version;
use serde::{Deserialize, Serialize};

use crate::error::{InstallerError, Result};
use crate::storage::{StoragePathSpec, validate_match_glob, validate_storage_path_spec};
use crate::vars::{TemplateScope, preview_default_dirs, validate_template};

/// 当前支持的清单模式版本号（Schema v2）。
pub const CURRENT_SCHEMA_VERSION: u32 = 2;

/// 声明式安装包清单，作为打包器、安装引擎与向导界面的唯一真源。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallerManifest {
    /// 清单模式版本，当前固定为 2。
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    /// 应用基础元数据。
    pub app: AppMetadata,
    /// 安装策略与默认目录配置。
    #[serde(default)]
    pub install: InstallConfig,
    /// 可安装组件列表，至少包含一个组件。
    #[serde(default)]
    pub components: Vec<ComponentSpec>,
    /// 强类型存储路径分类列表（用于去重体积统计与分级卸载清理）。
    #[serde(default)]
    pub storage_paths: Vec<StoragePathSpec>,
    /// 安装后创建的快捷方式列表。
    #[serde(default)]
    pub shortcuts: Vec<ShortcutSpec>,
    /// 需要加入 PATH 环境变量的相对目录列表。
    #[serde(default)]
    pub path_entries: Vec<PathEntrySpec>,
    /// 需要注册的文件扩展名关联列表。
    #[serde(default)]
    pub file_associations: Vec<FileAssociationSpec>,
    /// 需要写入的自定义注册表项列表。
    #[serde(default)]
    pub registry_entries: Vec<RegistryEntrySpec>,
    /// 安装与卸载各阶段的生命周期钩子命令。
    #[serde(default)]
    pub hooks: HooksSpec,
    /// 图形安装向导的视觉主题配置。
    #[serde(default)]
    pub theme: ThemeSpec,
}

/// 应用基础元数据。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppMetadata {
    /// 应用唯一标识符（反向域名或合法 slug）。
    pub id: String,
    /// 应用展示名称。
    pub name: String,
    /// 应用版本号（必须符合 SemVer 规范）。
    pub version: String,
    /// 发布者名称。
    pub publisher: String,
    /// 应用简短描述。
    #[serde(default)]
    pub description: Option<String>,
    /// 官方主页 URL。
    #[serde(default)]
    pub homepage: Option<String>,
    /// 技术支持 URL。
    #[serde(default)]
    pub support_url: Option<String>,
    /// 许可协议文件在载荷中的相对路径。
    #[serde(default)]
    pub license_file: Option<String>,
    /// 内联许可协议纯文本。
    #[serde(default)]
    pub license_text: Option<String>,
    /// 主可执行文件相对于安装目录的路径。
    pub executable: String,
    /// 应用图标相对于安装目录的路径。
    #[serde(default)]
    pub icon: Option<String>,
    /// 可选的命令行版本探测参数（如 `["--version"]`），在二进制缺少 PE 版本资源时用于读取实装版本号。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub version_probe_args: Vec<String>,
}

/// 清单允许的安装作用域策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScopePolicy {
    /// 仅允许当前用户安装（无需 UAC）。
    #[default]
    PerUser,
    /// 仅允许全机安装（需要 UAC 管理员权限）。
    PerMachine,
    /// 允许用户在当前用户与全机安装之间选择。
    UserChoice,
}

/// 实际生效的安装作用域。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallScope {
    /// 当前用户作用域（HKCU / %LOCALAPPDATA%）。
    #[default]
    PerUser,
    /// 全机作用域（HKLM / %PROGRAMFILES%）。
    PerMachine,
}

/// 安装行为与目录配置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallConfig {
    /// 允许的作用域策略。
    #[serde(default)]
    pub scope: ScopePolicy,
    /// 默认选中的安装作用域。
    #[serde(default)]
    pub default_scope: InstallScope,
    /// 当前用户作用域的默认安装目录模板。
    #[serde(default = "default_dir_user")]
    pub default_dir_user: String,
    /// 全机作用域的默认安装目录模板。
    #[serde(default = "default_dir_machine")]
    pub default_dir_machine: String,
    /// 是否允许用户修改安装目录。
    #[serde(default = "default_true")]
    pub allow_dir_change: bool,
    /// 是否允许用户切换安装作用域。
    #[serde(default = "default_true")]
    pub allow_scope_change: bool,
    /// 安装所需的最小磁盘可用空间（字节）。
    #[serde(default)]
    pub min_disk_space_bytes: u64,
    /// 是否在 Windows 应用和功能（ARP）中注册卸载入口。
    #[serde(default = "default_true")]
    pub register_uninstaller: bool,
    /// 安装或卸载前需要检查冲突的进程名列表。
    #[serde(default)]
    pub running_processes: Vec<String>,
    /// 可选的运行期自定义存储路径指针文件模板（JSON，由应用运行期原子写入）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_pointer_file: Option<String>,
    /// 安装目录内卸载时允许额外清理的文件通配符列表（例如 `*.old`、`*.bak`、`*.new`）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub install_dir_cleanup_globs: Vec<String>,
}

impl Default for InstallConfig {
    fn default() -> Self {
        Self {
            scope: ScopePolicy::PerUser,
            default_scope: InstallScope::PerUser,
            default_dir_user: default_dir_user(),
            default_dir_machine: default_dir_machine(),
            allow_dir_change: true,
            allow_scope_change: true,
            min_disk_space_bytes: 0,
            register_uninstaller: true,
            running_processes: Vec::new(),
            storage_pointer_file: None,
            install_dir_cleanup_globs: Vec::new(),
        }
    }
}

/// 单个可安装组件的定义。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComponentSpec {
    /// 组件唯一 ID。
    pub id: String,
    /// 组件展示名称。
    pub name: String,
    /// 组件说明。
    #[serde(default)]
    pub description: Option<String>,
    /// 是否为必选组件。
    #[serde(default)]
    pub required: bool,
    /// 在向导中是否默认勾选。
    #[serde(default = "default_true")]
    pub default_selected: bool,
    /// 组件预计占用空间（字节）；打包期为 0 时由 `UpkgPacker` 自动回填真实未压缩字节数。
    #[serde(default)]
    pub size_bytes: u64,
    /// 所依赖的其他组件 ID 列表。
    #[serde(default)]
    pub depends_on: Vec<String>,
    /// 该组件文件在载荷归档中的路径前缀。
    #[serde(default)]
    pub payload_prefix: String,
    /// 可选的父组件 ID（用于在向导组件树中呈现实体层级并受父组件控制）。
    #[serde(default)]
    pub parent: Option<String>,
}

/// 快捷方式投放位置。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShortcutLocation {
    /// 桌面快捷方式。
    Desktop,
    /// 开始菜单根目录。
    StartMenu,
    /// 开始菜单下的应用专属子文件夹。
    StartMenuProgramFolder,
}

impl ShortcutLocation {
    /// 判断该位置是否属于桌面快捷方式。
    #[must_use]
    pub const fn is_desktop(self) -> bool {
        matches!(self, Self::Desktop)
    }

    /// 判断该位置是否属于开始菜单快捷方式（含根目录与应用子文件夹）。
    #[must_use]
    pub const fn is_start_menu(self) -> bool {
        matches!(self, Self::StartMenu | Self::StartMenuProgramFolder)
    }
}

/// 快捷方式必选与可选组合状态（供向导与引擎判定复选框锁定与强制创建）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShortcutRequirement {
    /// 清单在当前位置未声明任何激活的快捷方式。
    None,
    /// 当前位置所有激活快捷方式均为可选（`optional = true`）。
    OptionalOnly,
    /// 当前位置同时包含必选与可选快捷方式（复选框仅控制可选条目）。
    Mixed,
    /// 当前位置所有激活快捷方式均为必选（`optional = false`，复选框强制勾选且禁用）。
    AllRequired,
}

impl ShortcutRequirement {
    /// 判断当前位置是否存在至少一个快捷方式。
    #[must_use]
    pub const fn has_any(self) -> bool {
        !matches!(self, Self::None)
    }

    /// 判断当前位置是否应锁定复选框为强制勾选且不可取消。
    #[must_use]
    pub const fn is_locked_required(self) -> bool {
        matches!(self, Self::AllRequired)
    }
}

/// 快捷方式声明。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShortcutSpec {
    /// 快捷方式名称（不含 .lnk / .desktop 扩展名）。
    pub name: String,
    /// 目标文件相对于安装目录的路径。
    pub target: String,
    /// 启动命令行参数。
    #[serde(default)]
    pub arguments: Option<String>,
    /// 快捷方式描述文本。
    #[serde(default)]
    pub description: Option<String>,
    /// 图标相对于安装目录的路径；为空时自动回退至 `app.icon`。
    #[serde(default)]
    pub icon: Option<String>,
    /// 图标资源索引（Windows `.lnk` 的 `SetIconLocation` 索引，默认 `0`）。
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub icon_index: i32,
    /// 可选工作目录覆盖（支持模板变量展开；未指定时回退安装根目录）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<String>,
    /// 可选 Windows `System.AppUserModel.ID`（AUMID）；缺省时由 `app.id` 合规派生。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_user_model_id: Option<String>,
    /// Linux `.desktop` 菜单分类列表（`Categories=`）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub categories: Vec<String>,
    /// Linux `.desktop` 窗口类匹配名（`StartupWMClass=`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub startup_wm_class: Option<String>,
    /// Linux `.desktop` 是否在终端中运行（`Terminal=`，默认 `false`）。
    #[serde(default, skip_serializing_if = "is_false")]
    pub terminal: bool,
    /// 投放位置。
    pub location: ShortcutLocation,
    /// 关联的组件 ID；为空时表示始终生效。
    #[serde(default)]
    pub component: Option<String>,
    /// 安装向导中对应位置复选框的默认勾选状态（默认 `true`）。
    #[serde(default = "default_true")]
    pub default_enabled: bool,
    /// 是否允许用户在向导中关闭该快捷方式（默认 `true`）。
    #[serde(default = "default_true")]
    pub optional: bool,
}

/// PATH 环境变量条目声明。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathEntrySpec {
    /// 相对于安装目录的子目录路径（空字符串或 "." 表示安装根目录）。
    pub relative_dir: String,
    /// 关联的组件 ID；为空时表示始终生效。
    #[serde(default)]
    pub component: Option<String>,
}

/// 文件扩展名关联声明。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileAssociationSpec {
    /// 文件扩展名（必须以 `.` 开头，例如 `.myapp`）。
    pub extension: String,
    /// Windows ProgID 标识符。
    pub prog_id: String,
    /// 文件类型展示描述。
    #[serde(default)]
    pub description: Option<String>,
    /// 打开命令参数模板（例如 `"%1"`）。
    #[serde(default)]
    pub command_args: Option<String>,
    /// 关联图标相对于安装目录的路径。
    #[serde(default)]
    pub icon: Option<String>,
    /// 关联的组件 ID；为空时表示始终生效。
    #[serde(default)]
    pub component: Option<String>,
}

/// 注册表根键选择。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RegistryHive {
    /// HKEY_CURRENT_USER。
    CurrentUser,
    /// HKEY_LOCAL_MACHINE。
    LocalMachine,
    /// 跟随本次安装作用域自动选择 HKCU 或 HKLM。
    AutoScope,
}

impl RegistryHive {
    /// 将 `AutoScope` 按当前安装作用域解析为具体的根键。
    #[must_use]
    pub fn resolve(self, scope: InstallScope) -> Self {
        match self {
            Self::AutoScope => match scope {
                InstallScope::PerUser => Self::CurrentUser,
                InstallScope::PerMachine => Self::LocalMachine,
            },
            other => other,
        }
    }
}

/// 支持写入的注册表值类型。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum RegistryValue {
    /// REG_SZ 字符串值。
    String(String),
    /// REG_EXPAND_SZ 可展开环境变量字符串值。
    ExpandString(String),
    /// REG_DWORD 32 位无符号整数值。
    Dword(u32),
}

/// 自定义注册表项声明。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryEntrySpec {
    /// 注册表根键。
    pub hive: RegistryHive,
    /// 子键路径。
    pub subkey: String,
    /// 值名称（空字符串代表默认值）。
    pub value_name: String,
    /// 要写入的值。
    pub value: RegistryValue,
    /// 关联的组件 ID；为空时表示始终生效。
    #[serde(default)]
    pub component: Option<String>,
}

/// 外部生命周期钩子命令定义。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookCommand {
    /// 要执行的程序路径或名称（支持变量展开）。
    pub program: String,
    /// 命令行参数列表（每项支持变量展开）。
    #[serde(default)]
    pub args: Vec<String>,
    /// 可选工作目录（支持变量展开）。
    #[serde(default)]
    pub working_dir: Option<String>,
    /// 命令返回非零退出码时是否忽略失败继续执行。
    #[serde(default)]
    pub ignore_failure: bool,
}

/// 安装与卸载各阶段的钩子集合。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HooksSpec {
    /// 安装开始前执行的钩子。
    #[serde(default)]
    pub pre_install: Vec<HookCommand>,
    /// 安装完成后执行的钩子。
    #[serde(default)]
    pub post_install: Vec<HookCommand>,
    /// 卸载开始前执行的钩子。
    #[serde(default)]
    pub pre_uninstall: Vec<HookCommand>,
    /// 卸载完成后执行的钩子。
    #[serde(default)]
    pub post_uninstall: Vec<HookCommand>,
}

/// 图形界面明暗主题偏好。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemePreference {
    /// 跟随操作系统主题设置。
    #[default]
    System,
    /// 强制浅色主题。
    Light,
    /// 强制深色主题。
    Dark,
}

/// 图形安装向导视觉主题配置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeSpec {
    /// 明暗模式偏好。
    #[serde(default)]
    pub mode: ThemePreference,
    /// 可选强调色（格式为 `#RRGGBB`）。
    #[serde(default)]
    pub accent_color: Option<String>,
    /// 自定义欢迎页主标题。
    #[serde(default)]
    pub welcome_title: Option<String>,
    /// 自定义欢迎页副标题。
    #[serde(default)]
    pub welcome_subtitle: Option<String>,
    /// 是否启用 Win11 Mica 窗口材质。
    #[serde(default = "default_true")]
    pub use_mica: bool,
    /// 打包时内嵌的应用图标 PNG Base64 字节串（供 GUI 启动时零解压直接加载）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_png_base64: Option<String>,
}

impl Default for ThemeSpec {
    fn default() -> Self {
        Self {
            mode: ThemePreference::System,
            accent_color: None,
            welcome_title: None,
            welcome_subtitle: None,
            use_mica: true,
            icon_png_base64: None,
        }
    }
}

impl ThemeSpec {
    /// 将原始 PNG 图标字节编码为标准 Base64 并写入 `icon_png_base64` 字段。
    pub fn set_icon_png_bytes(&mut self, png_bytes: &[u8]) {
        self.icon_png_base64 = Some(encode_base64(png_bytes));
    }

    /// 零解压解码清单内嵌的 PNG 图标字节；未配置图标时返回 `Ok(None)`。
    pub fn icon_png_bytes(&self) -> Result<Option<Vec<u8>>> {
        match &self.icon_png_base64 {
            Some(encoded) => decode_base64(encoded).map(Some),
            None => Ok(None),
        }
    }
}

impl InstallerManifest {
    /// 从 TOML 字符串解析清单并立即执行语义校验。
    pub fn from_toml_str(input: &str) -> Result<Self> {
        let manifest: Self =
            toml::from_str(input).map_err(|err| InstallerError::ManifestParse(err.to_string()))?;
        manifest.validate()?;
        Ok(manifest)
    }

    /// 将清单序列化为格式化的 TOML 字符串。
    pub fn to_toml_string(&self) -> Result<String> {
        toml::to_string_pretty(self).map_err(|err| InstallerError::ManifestParse(err.to_string()))
    }

    /// 解析并返回 SemVer 格式的应用版本号。
    pub fn parsed_version(&self) -> Result<Version> {
        Version::parse(&self.app.version).map_err(|err| {
            InstallerError::ManifestValidation(format!(
                "invalid semver version '{}': {err}",
                self.app.version
            ))
        })
    }

    /// 判断清单是否声明了至少一个开始菜单快捷方式（含应用子文件夹）。
    #[must_use]
    pub fn has_start_menu_shortcuts(&self) -> bool {
        self.shortcuts.iter().any(|s| s.location.is_start_menu())
    }

    /// 判断清单是否声明了至少一个桌面快捷方式。
    #[must_use]
    pub fn has_desktop_shortcuts(&self) -> bool {
        self.shortcuts.iter().any(|s| s.location.is_desktop())
    }

    /// 根据清单条目计算开始菜单快捷方式开关的默认勾选状态。
    #[must_use]
    pub fn default_start_menu_shortcuts_enabled(&self) -> bool {
        self.shortcuts
            .iter()
            .any(|s| s.location.is_start_menu() && (s.default_enabled || !s.optional))
    }

    /// 根据清单条目计算桌面快捷方式开关的默认勾选状态。
    #[must_use]
    pub fn default_desktop_shortcuts_enabled(&self) -> bool {
        self.shortcuts
            .iter()
            .any(|s| s.location.is_desktop() && (s.default_enabled || !s.optional))
    }

    /// 评估开始菜单快捷方式在指定选中组件下的必选/可选状态；`selected_components` 为 `None` 时不过滤组件。
    #[must_use]
    pub fn start_menu_shortcut_requirement(
        &self,
        selected_components: Option<&[String]>,
    ) -> ShortcutRequirement {
        self.shortcut_requirement_for(|loc| loc.is_start_menu(), selected_components)
    }

    /// 评估桌面快捷方式在指定选中组件下的必选/可选状态；`selected_components` 为 `None` 时不过滤组件。
    #[must_use]
    pub fn desktop_shortcut_requirement(
        &self,
        selected_components: Option<&[String]>,
    ) -> ShortcutRequirement {
        self.shortcut_requirement_for(|loc| loc.is_desktop(), selected_components)
    }

    /// 按位置谓词与可选组件集合计算快捷方式的必选/可选组合状态。
    fn shortcut_requirement_for(
        &self,
        location_match: impl Fn(ShortcutLocation) -> bool,
        selected_components: Option<&[String]>,
    ) -> ShortcutRequirement {
        let mut has_required = false;
        let mut has_optional = false;
        for spec in &self.shortcuts {
            if !location_match(spec.location) {
                continue;
            }
            if let (Some(selected), Some(comp_id)) =
                (selected_components, spec.component.as_deref())
                && !selected.iter().any(|id| id == comp_id)
            {
                continue;
            }
            if spec.optional {
                has_optional = true;
            } else {
                has_required = true;
            }
        }
        match (has_required, has_optional) {
            (false, false) => ShortcutRequirement::None,
            (false, true) => ShortcutRequirement::OptionalOnly,
            (true, true) => ShortcutRequirement::Mixed,
            (true, false) => ShortcutRequirement::AllRequired,
        }
    }

    /// 根据安装作用域返回对应的默认目录模板。
    #[must_use]
    pub fn default_dir_for_scope(&self, scope: InstallScope) -> &str {
        match scope {
            InstallScope::PerUser => &self.install.default_dir_user,
            InstallScope::PerMachine => &self.install.default_dir_machine,
        }
    }

    /// 校验清单的模式版本、字段合法性、环境变量模板、存储路径安全守卫、组件依赖图与引用完整性。
    pub fn validate(&self) -> Result<()> {
        if self.schema_version != CURRENT_SCHEMA_VERSION {
            return Err(InstallerError::ManifestValidation(format!(
                "unsupported schema_version {}, expected {CURRENT_SCHEMA_VERSION}",
                self.schema_version
            )));
        }

        validate_identifier(&self.app.id, "app.id")?;

        if self.app.name.trim().is_empty() {
            return Err(InstallerError::ManifestValidation(
                "app.name must not be empty".to_owned(),
            ));
        }
        if self.app.publisher.trim().is_empty() {
            return Err(InstallerError::ManifestValidation(
                "app.publisher must not be empty".to_owned(),
            ));
        }
        if self.app.executable.trim().is_empty() {
            return Err(InstallerError::ManifestValidation(
                "app.executable must not be empty".to_owned(),
            ));
        }
        let _ = self.parsed_version()?;

        match (self.install.scope, self.install.default_scope) {
            (ScopePolicy::PerUser, InstallScope::PerMachine) => {
                return Err(InstallerError::ManifestValidation(
                    "install.default_scope cannot be per_machine when install.scope is per_user"
                        .to_owned(),
                ));
            }
            (ScopePolicy::PerMachine, InstallScope::PerUser) => {
                return Err(InstallerError::ManifestValidation(
                    "install.default_scope cannot be per_user when install.scope is per_machine"
                        .to_owned(),
                ));
            }
            _ => {}
        }

        let _ = preview_default_dirs(self)?;

        if let Some(pointer_file) = &self.install.storage_pointer_file {
            if pointer_file.trim().is_empty() {
                return Err(InstallerError::ManifestValidation(
                    "install.storage_pointer_file must not be empty when specified".to_owned(),
                ));
            }
            validate_template(
                pointer_file,
                "install.storage_pointer_file",
                TemplateScope::PostInstall,
            )?;
        }

        for glob in &self.install.install_dir_cleanup_globs {
            validate_match_glob(glob)?;
        }

        for spec in &self.storage_paths {
            validate_storage_path_spec(spec)?;
            validate_template(&spec.path, "storage_paths.path", TemplateScope::PostInstall)?;
        }

        if self.components.is_empty() {
            return Err(InstallerError::ManifestValidation(
                "manifest must define at least one component".to_owned(),
            ));
        }

        let mut component_map: HashMap<&str, &ComponentSpec> =
            HashMap::with_capacity(self.components.len());
        for comp in &self.components {
            validate_identifier(&comp.id, "component.id")?;
            if comp.name.trim().is_empty() {
                return Err(InstallerError::ManifestValidation(format!(
                    "component '{}' must have a non-empty name",
                    comp.id
                )));
            }
            if component_map.insert(comp.id.as_str(), comp).is_some() {
                return Err(InstallerError::ManifestValidation(format!(
                    "duplicate component id '{}'",
                    comp.id
                )));
            }
        }

        // 校验组件父级与依赖存在且不存在循环依赖。
        for comp in &self.components {
            if let Some(parent_id) = &comp.parent {
                if parent_id == &comp.id {
                    return Err(InstallerError::ManifestValidation(format!(
                        "component '{}' cannot be its own parent",
                        comp.id
                    )));
                }
                if !component_map.contains_key(parent_id.as_str()) {
                    return Err(InstallerError::ManifestValidation(format!(
                        "component '{}' references unknown parent component '{parent_id}'",
                        comp.id
                    )));
                }
            }
            for dep in &comp.depends_on {
                if !component_map.contains_key(dep.as_str()) {
                    return Err(InstallerError::ManifestValidation(format!(
                        "component '{}' depends on unknown component '{dep}'",
                        comp.id
                    )));
                }
            }
        }
        detect_component_cycles(&self.components, &component_map)?;

        // 校验各扩展条目引用的组件 ID 与字段格式。
        for shortcut in &self.shortcuts {
            validate_shortcut_name(&shortcut.name)?;
            if shortcut.target.trim().is_empty() {
                return Err(InstallerError::ManifestValidation(
                    "shortcut target must not be empty".to_owned(),
                ));
            }
            if let Some(arguments) = &shortcut.arguments {
                validate_template(arguments, "shortcuts.arguments", TemplateScope::PostInstall)?;
            }
            if let Some(working_dir) = &shortcut.working_dir {
                if working_dir.trim().is_empty() {
                    return Err(InstallerError::ManifestValidation(
                        "shortcut working_dir must not be empty when specified".to_owned(),
                    ));
                }
                validate_template(
                    working_dir,
                    "shortcuts.working_dir",
                    TemplateScope::PostInstall,
                )?;
            }
            if let Some(aumid) = &shortcut.app_user_model_id {
                validate_aumid(aumid)?;
            }
            validate_optional_component(&shortcut.component, &component_map, "shortcut")?;
        }

        for entry in &self.path_entries {
            validate_optional_component(&entry.component, &component_map, "path_entry")?;
        }

        for assoc in &self.file_associations {
            if !assoc.extension.starts_with('.') || assoc.extension.len() < 2 {
                return Err(InstallerError::ManifestValidation(format!(
                    "file association extension '{}' must start with '.' and have at least one character after it",
                    assoc.extension
                )));
            }
            if assoc.prog_id.trim().is_empty() {
                return Err(InstallerError::ManifestValidation(format!(
                    "file association '{}' must specify a non-empty prog_id",
                    assoc.extension
                )));
            }
            validate_optional_component(&assoc.component, &component_map, "file_association")?;
        }

        for reg in &self.registry_entries {
            if reg.subkey.trim().is_empty() {
                return Err(InstallerError::ManifestValidation(
                    "registry entry subkey must not be empty".to_owned(),
                ));
            }
            validate_template(
                &reg.subkey,
                "registry_entries.subkey",
                TemplateScope::PostInstall,
            )?;
            match &reg.value {
                RegistryValue::String(v) | RegistryValue::ExpandString(v) => {
                    validate_template(v, "registry_entries.value", TemplateScope::PostInstall)?;
                }
                RegistryValue::Dword(_) => {}
            }
            validate_optional_component(&reg.component, &component_map, "registry_entry")?;
        }

        for (phase_name, hooks) in [
            ("hooks.pre_install", &self.hooks.pre_install),
            ("hooks.post_install", &self.hooks.post_install),
            ("hooks.pre_uninstall", &self.hooks.pre_uninstall),
            ("hooks.post_uninstall", &self.hooks.post_uninstall),
        ] {
            for hook in hooks {
                validate_template(
                    &hook.program,
                    &format!("{phase_name}.program"),
                    TemplateScope::PostInstall,
                )?;
                for arg in &hook.args {
                    validate_template(
                        arg,
                        &format!("{phase_name}.args"),
                        TemplateScope::PostInstall,
                    )?;
                }
                if let Some(dir) = &hook.working_dir {
                    validate_template(
                        dir,
                        &format!("{phase_name}.working_dir"),
                        TemplateScope::PostInstall,
                    )?;
                }
            }
        }

        if let Some(color) = &self.theme.accent_color {
            validate_hex_color(color)?;
        }
        let _ = self.theme.icon_png_bytes()?;

        Ok(())
    }
}

/// 校验标识符（反向域名或合法 slug）格式是否合规。
fn validate_identifier(value: &str, field_name: &str) -> Result<()> {
    if value.is_empty() {
        return Err(InstallerError::ManifestValidation(format!(
            "{field_name} must not be empty"
        )));
    }
    if value.starts_with('.') || value.ends_with('.') || value.contains("..") {
        return Err(InstallerError::ManifestValidation(format!(
            "{field_name} '{value}' must not start/end with '.' or contain '..'"
        )));
    }
    let valid_chars = value
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_'));
    if !valid_chars {
        return Err(InstallerError::ManifestValidation(format!(
            "{field_name} '{value}' contains invalid characters (allowed: ASCII alphanumeric, '.', '-', '_')"
        )));
    }
    Ok(())
}

/// 校验可选组件引用是否存在于组件集合中。
fn validate_optional_component(
    component: &Option<String>,
    component_map: &HashMap<&str, &ComponentSpec>,
    context: &str,
) -> Result<()> {
    if let Some(comp_id) = component
        && !component_map.contains_key(comp_id.as_str())
    {
        return Err(InstallerError::ManifestValidation(format!(
            "{context} references unknown component '{comp_id}'"
        )));
    }
    Ok(())
}

/// 使用三色 DFS 检测组件依赖图中的环路。
fn detect_component_cycles<'a>(
    components: &'a [ComponentSpec],
    component_map: &HashMap<&'a str, &'a ComponentSpec>,
) -> Result<()> {
    /// DFS 访问状态。
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum VisitState {
        Visiting,
        Visited,
    }

    fn dfs<'a>(
        id: &'a str,
        component_map: &HashMap<&'a str, &'a ComponentSpec>,
        states: &mut HashMap<&'a str, VisitState>,
        stack: &mut Vec<&'a str>,
    ) -> Result<()> {
        states.insert(id, VisitState::Visiting);
        stack.push(id);

        if let Some(spec) = component_map.get(id) {
            for dep in &spec.depends_on {
                let dep_key = dep.as_str();
                match states.get(dep_key).copied() {
                    Some(VisitState::Visiting) => {
                        let cycle_start =
                            stack.iter().position(|item| *item == dep_key).unwrap_or(0);
                        let mut cycle_nodes: Vec<&str> = stack[cycle_start..].to_vec();
                        cycle_nodes.push(dep_key);
                        return Err(InstallerError::ManifestValidation(format!(
                            "cyclic component dependency detected: {}",
                            cycle_nodes.join(" -> ")
                        )));
                    }
                    Some(VisitState::Visited) => {}
                    None => dfs(dep_key, component_map, states, stack)?,
                }
            }
        }

        stack.pop();
        states.insert(id, VisitState::Visited);
        Ok(())
    }

    let mut states: HashMap<&str, VisitState> = HashMap::with_capacity(components.len());
    let mut stack: Vec<&str> = Vec::new();
    let mut seen: HashSet<&str> = HashSet::with_capacity(components.len());

    for comp in components {
        let id = comp.id.as_str();
        if seen.insert(id) && !states.contains_key(id) {
            dfs(id, component_map, &mut states, &mut stack)?;
        }
    }
    Ok(())
}

/// 校验 `#RRGGBB` 十六进制颜色字符串格式。
fn validate_hex_color(color: &str) -> Result<()> {
    let bytes = color.as_bytes();
    let is_valid =
        bytes.len() == 7 && bytes[0] == b'#' && bytes[1..].iter().all(u8::is_ascii_hexdigit);
    if !is_valid {
        return Err(InstallerError::ManifestValidation(format!(
            "theme.accent_color '{color}' must be in #RRGGBB format"
        )));
    }
    Ok(())
}

/// 提供默认模式版本号 2。
fn default_schema_version() -> u32 {
    CURRENT_SCHEMA_VERSION
}

/// Windows 保留设备名列表（不区分大小写，禁止作为快捷方式名称或主干名）。
const WINDOWS_RESERVED_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Win32 `System.AppUserModel.ID` 允许的最大字符长度。
const MAX_AUMID_LEN: usize = 128;

/// 校验快捷方式名称安全性：拦截空串、前后空白/尾点、路径穿越、非法文件名字符与 Windows 保留设备名。
pub fn validate_shortcut_name(name: &str) -> Result<()> {
    if name.trim().is_empty() {
        return Err(InstallerError::ManifestValidation(
            "shortcut name must not be empty".to_owned(),
        ));
    }
    if name != name.trim() {
        return Err(InstallerError::ManifestValidation(format!(
            "shortcut name '{name}' must not have leading or trailing whitespace"
        )));
    }
    if name.ends_with('.') {
        return Err(InstallerError::ManifestValidation(format!(
            "shortcut name '{name}' must not end with a trailing dot"
        )));
    }
    if name == "." || name.contains("..") {
        return Err(InstallerError::ManifestValidation(format!(
            "shortcut name '{name}' must not contain path traversal segments"
        )));
    }
    if name.chars().any(|ch| {
        ch.is_control() || matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
    }) {
        return Err(InstallerError::ManifestValidation(format!(
            "shortcut name '{name}' contains invalid path or filename characters"
        )));
    }
    let stem = name.split('.').next().unwrap_or(name);
    if WINDOWS_RESERVED_NAMES
        .iter()
        .any(|reserved| stem.eq_ignore_ascii_case(reserved))
    {
        return Err(InstallerError::ManifestValidation(format!(
            "shortcut name '{name}' uses a reserved Windows device name"
        )));
    }
    Ok(())
}

/// 校验显式配置的 Windows `System.AppUserModel.ID`（无空白/控制字符且不超过 128 字符）。
pub fn validate_aumid(aumid: &str) -> Result<()> {
    if aumid.trim().is_empty() {
        return Err(InstallerError::ManifestValidation(
            "shortcut app_user_model_id must not be empty when specified".to_owned(),
        ));
    }
    if aumid.chars().count() > MAX_AUMID_LEN {
        return Err(InstallerError::ManifestValidation(format!(
            "shortcut app_user_model_id '{aumid}' exceeds {MAX_AUMID_LEN} characters"
        )));
    }
    if aumid
        .chars()
        .any(|ch| ch.is_whitespace() || ch.is_control() || matches!(ch, '/' | '\\'))
    {
        return Err(InstallerError::ManifestValidation(format!(
            "shortcut app_user_model_id '{aumid}' must not contain whitespace, control characters, or path separators"
        )));
    }
    Ok(())
}

/// 由 `manifest.app.id` 合规派生默认 Windows `System.AppUserModel.ID`（满足 <=128 字符、无空白与非法字符规范）。
#[must_use]
pub fn derive_default_aumid(app_id: &str) -> String {
    let mut out = String::with_capacity(app_id.len().min(MAX_AUMID_LEN));
    for ch in app_id.chars() {
        let mapped = if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
            ch
        } else {
            '_'
        };
        if out.len() < MAX_AUMID_LEN {
            out.push(mapped);
        } else {
            break;
        }
    }
    let trimmed = out.trim_matches('.');
    if trimmed.is_empty() {
        "UnboundInstaller.App".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// 判断 `i32` 是否为零（用于 `serde(skip_serializing_if)`）。
#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if requires &T signature"
)]
fn is_zero_i32(value: &i32) -> bool {
    *value == 0
}

/// 判断 `bool` 是否为 `false`（用于 `serde(skip_serializing_if)`）。
#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if requires &T signature"
)]
fn is_false(value: &bool) -> bool {
    !*value
}

/// 提供默认布尔值 true。
fn default_true() -> bool {
    true
}

/// 提供用户级默认安装目录模板。
fn default_dir_user() -> String {
    r"%LOCALAPPDATA%\Programs\{app_id}".to_owned()
}

/// 提供全机级默认安装目录模板。
fn default_dir_machine() -> String {
    r"%PROGRAMFILES%\{app_name}".to_owned()
}

/// 标准 RFC 4648 Base64 编码表。
const BASE64_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// 将任意字节切片编码为标准无换行 Base64 字符串（零外部依赖）。
fn encode_base64(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(BASE64_ALPHABET[((triple >> 18) & 0x3F) as usize] as char);
        out.push(BASE64_ALPHABET[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(BASE64_ALPHABET[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(BASE64_ALPHABET[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// 将标准 Base64 字符串（忽略 ASCII 空白）解码为原始字节向量。
fn decode_base64(input: &str) -> Result<Vec<u8>> {
    let clean: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if !clean.len().is_multiple_of(4) {
        return Err(InstallerError::ManifestValidation(
            "theme.icon_png_base64 has invalid base64 length".to_owned(),
        ));
    }

    let mut out = Vec::with_capacity((clean.len() / 4) * 3);
    for (chunk_idx, chunk) in clean.as_chunks::<4>().0.iter().enumerate() {
        let is_last = (chunk_idx + 1) * 4 == clean.len();
        let v0 = decode_base64_char(chunk[0])?;
        let v1 = decode_base64_char(chunk[1])?;
        let pad2 = chunk[2] == b'=';
        let pad3 = chunk[3] == b'=';

        if (pad2 && !pad3) || ((pad2 || pad3) && !is_last) {
            return Err(InstallerError::ManifestValidation(
                "theme.icon_png_base64 has malformed base64 padding".to_owned(),
            ));
        }

        let v2 = if pad2 {
            0
        } else {
            decode_base64_char(chunk[2])?
        };
        let v3 = if pad3 {
            0
        } else {
            decode_base64_char(chunk[3])?
        };

        out.push((v0 << 2) | (v1 >> 4));
        if !pad2 {
            out.push((v1 << 4) | (v2 >> 2));
        }
        if !pad3 {
            out.push((v2 << 6) | v3);
        }
    }

    Ok(out)
}

/// 将单个标准 Base64 字符映射为 6-bit 数值。
fn decode_base64_char(byte: u8) -> Result<u8> {
    match byte {
        b'A'..=b'Z' => Ok(byte - b'A'),
        b'a'..=b'z' => Ok(byte - b'a' + 26),
        b'0'..=b'9' => Ok(byte - b'0' + 52),
        b'+' => Ok(62),
        b'/' => Ok(63),
        _ => Err(InstallerError::ManifestValidation(format!(
            "theme.icon_png_base64 contains invalid byte 0x{byte:02x}"
        ))),
    }
}
