//! 存储路径分类模型（Schema v2）、运行期指针文件契约与安全清理守卫。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize};

use crate::error::{InstallerError, Result};
use crate::traits::SystemAdapter;
use crate::vars::{VarContext, expand_path, find_all_unexpanded_placeholders};

/// 运行期存储指针文件当前的模式版本号。
pub const STORAGE_POINTER_SCHEMA_VERSION: u32 = 1;

/// 标准 8 类应用存储资产分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageCategory {
    /// 用户创建的业务数据、数据库与媒体索引（默认保留）。
    UserData,
    /// 用户偏好设置与配置文件（默认保留）。
    Config,
    /// 可重建的磁盘缓存（默认清理）。
    Cache,
    /// 应用运行日志（默认清理）。
    Logs,
    /// 崩溃转储与诊断报告（默认清理）。
    CrashDumps,
    /// 自动更新暂存包与升级缓存（默认清理）。
    Updates,
    /// 运行态锁文件、哨兵文件与单实例状态（默认清理）。
    Runtime,
    /// 临时工作文件（默认清理）。
    Temp,
}

impl StorageCategory {
    /// 全部 8 个标准分类的固定列表。
    pub const ALL: [Self; 8] = [
        Self::UserData,
        Self::Config,
        Self::Cache,
        Self::Logs,
        Self::CrashDumps,
        Self::Updates,
        Self::Runtime,
        Self::Temp,
    ];

    /// 判断当前分类是否属于可再生资产档（卸载默认勾选清理）。
    #[must_use]
    pub const fn is_regenerable(self) -> bool {
        matches!(
            self,
            Self::Cache
                | Self::Logs
                | Self::CrashDumps
                | Self::Updates
                | Self::Runtime
                | Self::Temp
        )
    }

    /// 判断当前分类是否属于用户数据与配置档（卸载默认保留）。
    #[must_use]
    pub const fn is_user_data_tier(self) -> bool {
        matches!(self, Self::UserData | Self::Config)
    }

    /// 返回当前分类对应的默认卸载清理策略。
    #[must_use]
    pub const fn default_cleanup_policy(self) -> CleanupPolicy {
        if self.is_regenerable() {
            CleanupPolicy::RemoveByDefault
        } else {
            CleanupPolicy::KeepByDefault
        }
    }

    /// 返回当前分类的稳定 snake_case 标识符。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UserData => "user_data",
            Self::Config => "config",
            Self::Cache => "cache",
            Self::Logs => "logs",
            Self::CrashDumps => "crash_dumps",
            Self::Updates => "updates",
            Self::Runtime => "runtime",
            Self::Temp => "temp",
        }
    }
}

impl FromStr for StorageCategory {
    type Err = InstallerError;

    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "user_data" => Ok(Self::UserData),
            "config" => Ok(Self::Config),
            "cache" => Ok(Self::Cache),
            "logs" => Ok(Self::Logs),
            "crash_dumps" => Ok(Self::CrashDumps),
            "updates" => Ok(Self::Updates),
            "runtime" => Ok(Self::Runtime),
            "temp" => Ok(Self::Temp),
            other => Err(InstallerError::InvalidArguments(format!(
                "unknown storage category '{other}'"
            ))),
        }
    }
}

/// 单个存储路径条目的卸载清理策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CleanupPolicy {
    /// 卸载时默认勾选清理（通常用于可再生资产）。
    RemoveByDefault,
    /// 卸载时默认保留，仅在用户显式勾选或传参时清理（通常用于用户数据与配置）。
    KeepByDefault,
    /// 卸载时始终清理（不可跳过，例如应用专属锁或暂存标记）。
    AlwaysRemove,
    /// 仅参与展示或保护，卸载永不删除。
    NeverRemove,
}

/// 清单与指针文件中声明的强类型存储路径规格。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StoragePathSpec {
    /// 路径模板（支持 `%LOCALAPPDATA%` / `%APPDATA%` / `%TEMP%` / `$HOME` / `{install_dir}` / `{app_id}` / `{app_name}` / `{publisher}`）。
    pub path: String,
    /// 资产分类。
    pub category: StorageCategory,
    /// 卸载清理策略（反序列化省略时按 `category` 自动推导安全默认值）。
    pub cleanup_policy: CleanupPolicy,
    /// 清理完成后是否回收变空的父目录（受安全根路径守卫约束）。
    #[serde(default)]
    pub prune_empty_parent: bool,
    /// 可选子项文件名通配符（例如 `dunting-*.json`）；跨应用共享目录必须指定。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub match_glob: Option<String>,
}

/// 供 `StoragePathSpec` 反序列化时按 `category` 推导默认 `cleanup_policy` 的辅助中间结构。
#[derive(Deserialize)]
struct StoragePathSpecRaw {
    path: String,
    category: StorageCategory,
    #[serde(default)]
    cleanup_policy: Option<CleanupPolicy>,
    #[serde(default)]
    prune_empty_parent: bool,
    #[serde(default)]
    match_glob: Option<String>,
}

impl<'de> Deserialize<'de> for StoragePathSpec {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = StoragePathSpecRaw::deserialize(deserializer)?;
        let cleanup_policy = raw
            .cleanup_policy
            .unwrap_or_else(|| raw.category.default_cleanup_policy());
        Ok(Self {
            path: raw.path,
            category: raw.category,
            cleanup_policy,
            prune_empty_parent: raw.prune_empty_parent,
            match_glob: raw.match_glob,
        })
    }
}

/// 路径变量展开后的存储路径条目，持久化在 `InstallReceipt` 中供体积统计与卸载清理使用。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedStoragePath {
    /// 已展开的绝对或规范路径。
    pub path: PathBuf,
    /// 资产分类。
    pub category: StorageCategory,
    /// 生效的清理策略。
    pub cleanup_policy: CleanupPolicy,
    /// 清理后是否尝试回收变空父目录。
    #[serde(default)]
    pub prune_empty_parent: bool,
    /// 可选子项文件名通配符。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub match_glob: Option<String>,
}

/// 下游应用运行期原子写入的自定义存储路径指针文件契约（JSON）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoragePointerFile {
    /// 指针文件模式版本号（当前为 1）。
    #[serde(default = "default_pointer_schema_version")]
    pub schema_version: u32,
    /// 应用运行期声明的自定义存储路径列表（与 `StoragePathSpec` 同构）。
    #[serde(default)]
    pub entries: Vec<StoragePathSpec>,
}

impl Default for StoragePointerFile {
    fn default() -> Self {
        Self {
            schema_version: STORAGE_POINTER_SCHEMA_VERSION,
            entries: Vec::new(),
        }
    }
}

/// 运行期指针文件加载结果（包含合法条目与非致命告警）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LoadedStoragePointers {
    /// 通过安全守卫并展开后的有效存储路径列表。
    pub paths: Vec<ResolvedStoragePath>,
    /// 加载或校验过程中跳过的异常告警。
    pub warnings: Vec<String>,
}

/// 校验静态清单中的单条 `StoragePathSpec`（含空路径、通配符格式、受保护根路径与跨应用共享目录拦截）。
pub fn validate_storage_path_spec(spec: &StoragePathSpec) -> Result<()> {
    let trimmed = spec.path.trim();
    if trimmed.is_empty() {
        return Err(InstallerError::ManifestValidation(
            "storage_paths entry path must not be empty".to_owned(),
        ));
    }
    if trimmed.contains('\0') {
        return Err(InstallerError::ManifestValidation(format!(
            "storage_paths entry '{}' contains null byte",
            spec.path
        )));
    }
    if trimmed.split(['/', '\\']).any(|seg| seg == "..") {
        return Err(InstallerError::ManifestValidation(format!(
            "storage_paths entry '{}' must not contain parent traversal '..'",
            spec.path
        )));
    }

    if let Some(glob) = &spec.match_glob {
        validate_match_glob(glob)?;
    }

    // 校验静态模板不得直接指向受保护的系统根或用户配置根目录（除非使用安全 match_glob）。
    let has_scoped_glob = spec.match_glob.as_deref().is_some_and(is_scoped_match_glob);

    if is_shared_namespace_template(trimmed) && !has_scoped_glob {
        return Err(InstallerError::ManifestValidation(format!(
            "storage_paths entry '{}' targets a cross-app shared directory and must specify a scoped match_glob",
            spec.path
        )));
    }

    if is_protected_root_template(trimmed) && !has_scoped_glob {
        return Err(InstallerError::ManifestValidation(format!(
            "storage_paths entry '{}' targets a protected root directory",
            spec.path
        )));
    }

    Ok(())
}

/// 校验单个文件名通配符的合法性（禁止空串、路径分隔符与目录穿越）。
pub fn validate_match_glob(glob: &str) -> Result<()> {
    let trimmed = glob.trim();
    if trimmed.is_empty() {
        return Err(InstallerError::ManifestValidation(
            "match_glob must not be empty".to_owned(),
        ));
    }
    if trimmed.contains('/') || trimmed.contains('\\') || trimmed.contains("..") {
        return Err(InstallerError::ManifestValidation(format!(
            "match_glob '{glob}' must be a filename pattern without path separators or '..'"
        )));
    }
    Ok(())
}

/// 判断通配符是否为定向受限模式（拒绝路径分隔符、`..` 以及仅由 `*`/`?`/`.` 构成的宽泛通配符）。
#[must_use]
pub fn is_scoped_match_glob(glob: &str) -> bool {
    let trimmed = glob.trim();
    if trimmed.is_empty()
        || trimmed.contains('\0')
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
    {
        return false;
    }
    trimmed.chars().any(|ch| !matches!(ch, '*' | '?' | '.'))
}

/// 判断展开后的路径是否允许作为整目录删除或空父目录回收目标。
#[must_use]
pub fn is_safe_cleanup_path(path: &Path, sys: &dyn SystemAdapter) -> bool {
    if path.to_string_lossy().contains('\0') {
        return false;
    }
    let norm = normalize_for_guard(path);
    if norm.is_empty() || is_protected_root_normalized(&norm) {
        return false;
    }

    // 与当前运行环境中的系统/用户根目录做精确比对。
    const ENV_ROOTS: [&str; 12] = [
        "LOCALAPPDATA",
        "APPDATA",
        "PROGRAMFILES",
        "PROGRAMFILES(X86)",
        "PROGRAMDATA",
        "USERPROFILE",
        "TEMP",
        "TMP",
        "PUBLIC",
        "SYSTEMDRIVE",
        "SYSTEMROOT",
        "HOME",
    ];
    for var in ENV_ROOTS {
        if let Some(val) = sys.env_var(var) {
            let env_norm = normalize_for_guard(Path::new(&val));
            if env_norm.is_empty() {
                continue;
            }
            if norm == env_norm {
                return false;
            }
            // 保护用户主目录下的顶级公共目录（Desktop / Documents / Downloads / AppData）。
            if matches!(var, "USERPROFILE" | "HOME") {
                for sub in [
                    "desktop",
                    "documents",
                    "downloads",
                    "appdata",
                    "appdata/local",
                    "appdata/roaming",
                    ".config",
                    ".local",
                    ".local/share",
                    ".cache",
                ] {
                    if norm == format!("{env_norm}/{sub}") {
                        return false;
                    }
                }
            }
            // 保护 %LOCALAPPDATA%\Programs 与开始菜单根目录。
            if var == "LOCALAPPDATA" && norm == format!("{env_norm}/programs") {
                return false;
            }
            if var == "APPDATA"
                && (matches_env_subpath(&norm, &env_norm, "/microsoft/windows/start menu")
                    || matches_env_subpath(
                        &norm,
                        &env_norm,
                        "/microsoft/windows/start menu/programs",
                    ))
            {
                return false;
            }
            if var == "PROGRAMDATA"
                && (matches_env_subpath(&norm, &env_norm, "/microsoft/windows/start menu")
                    || matches_env_subpath(
                        &norm,
                        &env_norm,
                        "/microsoft/windows/start menu/programs",
                    ))
            {
                return false;
            }
            if var == "PUBLIC" && matches_env_subpath(&norm, &env_norm, "/desktop") {
                return false;
            }
        }
    }

    true
}

/// 判断展开后的路径是否指向跨应用共享命名空间目录（如 `.../unbound-ui` 或 `.../unbound-ui/instances`）。
#[must_use]
pub fn is_shared_namespace_path(path: &Path) -> bool {
    let norm = normalize_for_guard(path);
    is_shared_namespace_normalized(&norm)
}

/// 展开清单中的 `storage_paths`，返回通过安全守卫的 `ResolvedStoragePath` 列表与诊断警告。
pub fn resolve_storage_paths(
    specs: &[StoragePathSpec],
    var_ctx: &VarContext,
    sys: &dyn SystemAdapter,
) -> (Vec<ResolvedStoragePath>, Vec<String>) {
    let mut resolved = Vec::new();
    let mut warnings = Vec::new();
    let mut seen: HashSet<(String, Option<String>)> = HashSet::new();

    for spec in specs {
        let trimmed = spec.path.trim();
        if trimmed.is_empty() {
            continue;
        }
        let expanded = expand_path(trimmed, var_ctx, sys);
        let expanded_str = expanded.to_string_lossy();
        let unexpanded = find_all_unexpanded_placeholders(&expanded_str);
        if !unexpanded.is_empty() {
            warnings.push(format!(
                "skipped storage path '{}' due to unexpanded environment variable(s): {}",
                spec.path,
                unexpanded.join(", ")
            ));
            continue;
        }

        let has_scoped_glob = spec.match_glob.as_deref().is_some_and(is_scoped_match_glob);
        if is_shared_namespace_path(&expanded) && !has_scoped_glob {
            warnings.push(format!(
                "blocked unsafe whole-directory rule for shared directory '{}'",
                expanded.display()
            ));
            continue;
        }
        if !is_safe_cleanup_path(&expanded, sys) && !has_scoped_glob {
            warnings.push(format!(
                "blocked unsafe storage path targeting protected root '{}'",
                expanded.display()
            ));
            continue;
        }

        let dedup_key = (
            normalize_for_guard(&expanded),
            spec.match_glob.as_ref().map(|g| g.to_ascii_lowercase()),
        );
        if seen.insert(dedup_key) {
            resolved.push(ResolvedStoragePath {
                path: expanded,
                category: spec.category,
                cleanup_policy: spec.cleanup_policy,
                prune_empty_parent: spec.prune_empty_parent,
                match_glob: spec.match_glob.clone(),
            });
        }
    }

    (resolved, warnings)
}

/// 从 `SystemAdapter` 读取并校验运行期存储指针文件；文件不存在时安静返回空结果。
pub fn load_storage_pointer_file(
    sys: &dyn SystemAdapter,
    pointer_path: &Path,
    var_ctx: &VarContext,
) -> LoadedStoragePointers {
    if pointer_path.as_os_str().is_empty() || !sys.path_exists(pointer_path) {
        return LoadedStoragePointers::default();
    }

    let bytes = match sys.read_file(pointer_path) {
        Ok(b) => b,
        Err(err) => {
            return LoadedStoragePointers {
                paths: Vec::new(),
                warnings: vec![format!(
                    "failed to read storage pointer file '{}': {err}",
                    pointer_path.display()
                )],
            };
        }
    };

    let parsed: StoragePointerFile = match serde_json::from_slice(&bytes) {
        Ok(p) => p,
        Err(err) => {
            return LoadedStoragePointers {
                paths: Vec::new(),
                warnings: vec![format!(
                    "failed to parse storage pointer file '{}': {err}",
                    pointer_path.display()
                )],
            };
        }
    };

    if parsed.schema_version != STORAGE_POINTER_SCHEMA_VERSION {
        return LoadedStoragePointers {
            paths: Vec::new(),
            warnings: vec![format!(
                "ignored storage pointer file '{}' with unsupported schema_version {}",
                pointer_path.display(),
                parsed.schema_version
            )],
        };
    }

    let mut valid_specs = Vec::new();
    let mut warnings = Vec::new();
    for entry in parsed.entries {
        if let Err(err) = validate_storage_path_spec(&entry) {
            warnings.push(format!(
                "ignored unsafe entry '{}' in storage pointer file '{}': {err}",
                entry.path,
                pointer_path.display()
            ));
            continue;
        }
        valid_specs.push(entry);
    }

    let (paths, resolve_warnings) = resolve_storage_paths(&valid_specs, var_ctx, sys);
    warnings.extend(resolve_warnings);

    LoadedStoragePointers { paths, warnings }
}

/// 合并静态收据存储路径与运行期指针文件发现的存储路径（按规范化路径 + glob 去重）。
#[must_use]
pub fn merge_storage_paths(
    static_paths: &[ResolvedStoragePath],
    pointer_paths: &[ResolvedStoragePath],
) -> Vec<ResolvedStoragePath> {
    let mut merged = Vec::with_capacity(static_paths.len() + pointer_paths.len());
    let mut seen: HashSet<(String, Option<String>)> = HashSet::new();

    for entry in static_paths.iter().chain(pointer_paths.iter()) {
        let key = (
            normalize_for_guard(&entry.path),
            entry.match_glob.as_ref().map(|g| g.to_ascii_lowercase()),
        );
        if seen.insert(key) {
            merged.push(entry.clone());
        }
    }

    merged
}

/// 判断文件名是否匹配简单通配符模式（支持 `*` 与 `?`，忽略 ASCII 大小写差异）。
#[must_use]
pub fn glob_matches(pattern: &str, name: &str) -> bool {
    // 绝大多数文件名与通配符为纯 ASCII，走零堆分配字节双指针快路径。
    if pattern.is_ascii() && name.is_ascii() {
        let p = pattern.as_bytes();
        let s = name.as_bytes();
        let (mut pi, mut si) = (0usize, 0usize);
        let (mut star_idx, mut match_idx) = (None, 0usize);

        while si < s.len() {
            if pi < p.len() && (p[pi] == b'?' || p[pi].eq_ignore_ascii_case(&s[si])) {
                pi += 1;
                si += 1;
            } else if pi < p.len() && p[pi] == b'*' {
                star_idx = Some(pi);
                match_idx = si;
                pi += 1;
            } else if let Some(star) = star_idx {
                pi = star + 1;
                match_idx += 1;
                si = match_idx;
            } else {
                return false;
            }
        }

        while pi < p.len() && p[pi] == b'*' {
            pi += 1;
        }

        return pi == p.len();
    }

    let p: Vec<char> = pattern.to_ascii_lowercase().chars().collect();
    let s: Vec<char> = name.to_ascii_lowercase().chars().collect();
    let (mut pi, mut si) = (0usize, 0usize);
    let (mut star_idx, mut match_idx) = (None, 0usize);

    while si < s.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == s[si]) {
            pi += 1;
            si += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_idx = Some(pi);
            match_idx = si;
            pi += 1;
        } else if let Some(star) = star_idx {
            pi = star + 1;
            match_idx += 1;
            si = match_idx;
        } else {
            return false;
        }
    }

    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }

    pi == p.len()
}

/// 零分配判断 `norm` 是否严格等于 `env_norm + suffix`（`suffix` 必须以 `/` 开头）。
fn matches_env_subpath(norm: &str, env_norm: &str, suffix: &str) -> bool {
    norm.strip_prefix(env_norm)
        .is_some_and(|rest| rest == suffix)
}

/// 将路径统一词法规范化为小写正斜杠形式（消解 `.`/`..` 与冗余斜杠），用于安全根与共享目录匹配。
fn normalize_for_guard(path: &Path) -> String {
    crate::traits::normalize_lexical_path(path, true)
}

/// 静态检测模板字符串是否直接指向受保护的系统/用户根目录。
fn is_protected_root_template(template: &str) -> bool {
    let norm = crate::traits::normalize_lexical_path_str(template, true);
    if norm.is_empty() || is_protected_root_normalized(&norm) {
        return true;
    }

    matches!(
        norm.as_str(),
        "%localappdata%"
            | "%appdata%"
            | "%programfiles%"
            | "%programfiles(x86)%"
            | "%programdata%"
            | "%userprofile%"
            | "%temp%"
            | "%tmp%"
            | "%public%"
            | "%systemdrive%"
            | "%systemroot%"
            | "%windir%"
            | "%localappdata%/programs"
            | "%userprofile%/desktop"
            | "%userprofile%/documents"
            | "%userprofile%/downloads"
            | "$home"
            | "${home}"
            | "$xdg_config_home"
            | "${xdg_config_home}"
            | "$xdg_data_home"
            | "${xdg_data_home}"
            | "$xdg_cache_home"
            | "${xdg_cache_home}"
            | "$home/.config"
            | "$home/.local"
            | "$home/.local/share"
            | "$home/.cache"
    )
}

/// 判断已规范化的路径字符串是否命中系统级受保护根目录。
fn is_protected_root_normalized(norm: &str) -> bool {
    if norm == "/" {
        return true;
    }
    // 拦截 Win32 设备命名空间（`\\.\...` / `\\?\...` 规范化后为 `//./...` / `//?/...`）及裸 UNC 共享根（`//server`、`//server/share`）。
    if let Some(unc_rest) = norm.strip_prefix("//") {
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
    // Windows 盘符根（例如 `c:`）。
    let bytes = norm.as_bytes();
    if bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return true;
    }

    // 常见 Windows / Unix 顶级系统与用户公共目录。
    let without_drive = if bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        &norm[2..]
    } else {
        norm
    };

    matches!(
        without_drive,
        "" | "/"
            | "/windows"
            | "/program files"
            | "/program files (x86)"
            | "/programdata"
            | "/users"
            | "/home"
            | "/root"
            | "/etc"
            | "/usr"
            | "/var"
            | "/bin"
            | "/sbin"
            | "/lib"
            | "/opt"
            | "/tmp"
            | "/system"
            | "/applications"
    )
}

/// 静态检测模板是否指向跨应用共享命名空间目录。
fn is_shared_namespace_template(template: &str) -> bool {
    let norm = crate::traits::normalize_lexical_path_str(template, true);
    is_shared_namespace_normalized(&norm)
}

/// 判断规范化路径是否指向 `unbound-ui` 生态跨应用共享目录。
fn is_shared_namespace_normalized(norm: &str) -> bool {
    norm == "unbound-ui"
        || norm.ends_with("/unbound-ui")
        || norm == "unbound-ui/instances"
        || norm.ends_with("/unbound-ui/instances")
}

/// 判断注册表子键是否命中系统公共键停止边界（卸载回收空子键时绝不允许删除）。
#[must_use]
pub fn is_protected_registry_key(subkey: &str) -> bool {
    let norm = subkey
        .trim()
        .replace('/', "\\")
        .trim_matches('\\')
        .to_ascii_lowercase();
    if norm.is_empty() {
        return true;
    }

    matches!(
        norm.as_str(),
        "software"
            | "software\\classes"
            | "software\\classes\\*"
            | "software\\classes\\directory"
            | "software\\classes\\folder"
            | "software\\classes\\allfilesystemobjects"
            | "software\\classes\\applications"
            | "software\\classes\\systemfileassociations"
            | "software\\microsoft"
            | "software\\microsoft\\windows"
            | "software\\microsoft\\windows\\currentversion"
            | "software\\microsoft\\windows\\currentversion\\uninstall"
            | "software\\microsoft\\windows\\currentversion\\run"
            | "software\\microsoft\\windows\\currentversion\\explorer"
            | "software\\registeredapplications"
            | "software\\policies"
            | "software\\wow6432node"
            | "software\\wow6432node\\microsoft"
            | "software\\wow6432node\\microsoft\\windows"
            | "software\\wow6432node\\microsoft\\windows\\currentversion"
            | "software\\wow6432node\\microsoft\\windows\\currentversion\\uninstall"
            | "system"
            | "system\\currentcontrolset"
            | "system\\currentcontrolset\\control"
            | "system\\currentcontrolset\\control\\session manager"
            | "system\\currentcontrolset\\control\\session manager\\environment"
            | "environment"
            | "control panel"
    )
}

/// 返回运行期存储指针文件的默认模式版本号。
fn default_pointer_schema_version() -> u32 {
    STORAGE_POINTER_SCHEMA_VERSION
}
