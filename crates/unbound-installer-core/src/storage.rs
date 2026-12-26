use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize};

use crate::error::{InstallerError, Result};
use crate::traits::SystemAdapter;
use crate::vars::{VarContext, expand_path, find_all_unexpanded_placeholders};

pub const STORAGE_POINTER_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageCategory {
    UserData,
    Config,
    Cache,
    Logs,
    CrashDumps,
    Updates,
    Runtime,
    Temp,
}

impl StorageCategory {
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

    #[must_use]
    pub const fn is_user_data_tier(self) -> bool {
        matches!(self, Self::UserData | Self::Config)
    }

    #[must_use]
    pub const fn default_cleanup_policy(self) -> CleanupPolicy {
        if self.is_regenerable() {
            CleanupPolicy::RemoveByDefault
        } else {
            CleanupPolicy::KeepByDefault
        }
    }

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CleanupPolicy {
    RemoveByDefault,
    KeepByDefault,
    AlwaysRemove,
    NeverRemove,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StoragePathSpec {
    pub path: String,
    pub category: StorageCategory,
    pub cleanup_policy: CleanupPolicy,
    #[serde(default)]
    pub prune_empty_parent: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub match_glob: Option<String>,
}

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedStoragePath {
    pub path: PathBuf,
    pub category: StorageCategory,
    pub cleanup_policy: CleanupPolicy,
    #[serde(default)]
    pub prune_empty_parent: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub match_glob: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoragePointerFile {
    #[serde(default = "default_pointer_schema_version")]
    pub schema_version: u32,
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

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LoadedStoragePointers {
    pub paths: Vec<ResolvedStoragePath>,
    pub warnings: Vec<String>,
}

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

#[must_use]
pub fn is_safe_cleanup_path(path: &Path, sys: &dyn SystemAdapter) -> bool {
    if path.to_string_lossy().contains('\0') {
        return false;
    }
    let norm = normalize_for_guard(path);
    if norm.is_empty() || is_protected_root_normalized(&norm) {
        return false;
    }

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

#[must_use]
pub fn is_shared_namespace_path(path: &Path) -> bool {
    let norm = normalize_for_guard(path);
    is_shared_namespace_normalized(&norm)
}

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

#[must_use]
pub fn glob_matches(pattern: &str, name: &str) -> bool {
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

fn matches_env_subpath(norm: &str, env_norm: &str, suffix: &str) -> bool {
    norm.strip_prefix(env_norm)
        .is_some_and(|rest| rest == suffix)
}

fn normalize_for_guard(path: &Path) -> String {
    crate::traits::normalize_lexical_path(path, true)
}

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

fn is_protected_root_normalized(norm: &str) -> bool {
    if norm == "/" {
        return true;
    }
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
    let bytes = norm.as_bytes();
    if bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return true;
    }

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

fn is_shared_namespace_template(template: &str) -> bool {
    let norm = crate::traits::normalize_lexical_path_str(template, true);
    is_shared_namespace_normalized(&norm)
}

fn is_shared_namespace_normalized(norm: &str) -> bool {
    norm == "unbound-ui"
        || norm.ends_with("/unbound-ui")
        || norm == "unbound-ui/instances"
        || norm.ends_with("/unbound-ui/instances")
}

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

fn default_pointer_schema_version() -> u32 {
    STORAGE_POINTER_SCHEMA_VERSION
}
