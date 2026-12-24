//! `launcher.toml` 声明式配置模型与加载校验。

use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use unbound_updater_core::ReleaseChannel;

/// 当前支持的 `launcher.toml` 协议版本。
pub const LAUNCHER_CONFIG_SCHEMA_VERSION: u32 = 1;

/// 默认静默快检超时时间（毫秒）。
pub const DEFAULT_FAST_CHECK_TIMEOUT_MS: u64 = 3_000;

/// 默认外部更新器文件名。
pub const DEFAULT_UPDATER_HELPER: &str = "unbound-updater-helper.exe";

/// 配置加载与校验错误。
#[derive(Debug, Error)]
pub enum ConfigError {
    /// 读取配置文件失败。
    #[error("failed to read launcher config `{path}`: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    /// TOML 语法或字段反序列化失败。
    #[error("failed to parse launcher config `{path}`: {source}")]
    Parse {
        path: PathBuf,
        #[source]
        source: Box<toml::de::Error>,
    },
    /// 语义校验失败。
    #[error("invalid launcher config: {0}")]
    Invalid(String),
}

/// 顶层 `launcher.toml` 配置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LauncherConfig {
    /// 协议版本号（固定为 `1`）。
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    /// 被启动目标应用配置。
    pub app: AppSection,
    /// 游戏主程序更新轨道配置。
    pub game_update: GameUpdateSection,
    /// 薄启动器自身更新轨道配置（可选，默认关闭）。
    #[serde(default)]
    pub launcher_update: LauncherUpdateSection,
    /// 极简更新窗口外观配置。
    #[serde(default)]
    pub ui: UiSection,
}

/// `[app]` 区块：描述目标可执行文件与目录布局。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppSection {
    /// 稳定应用标识（如 `dev.unbound.survivor-demo`，用于隔离本地更新缓存目录）。
    pub id: String,
    /// 面向用户的展示名称（如 `Survivor Demo`）。
    pub name: String,
    /// 相对于安装根目录的目标可执行文件路径（如 `game/survivor-demo.exe`）。
    pub executable: String,
    /// 相对于安装根目录的工作目录（缺省为目标可执行文件所在父目录）。
    #[serde(default)]
    pub working_dir: Option<String>,
    /// 相对于安装根目录的游戏文件子目录（缺省为 `game`）。
    #[serde(default = "default_game_dir")]
    pub game_dir: String,
    /// 便携模式下缺失 `.unbound-installer-receipt.json` 时的兜底当前版本。
    #[serde(default = "default_fallback_version")]
    pub fallback_version: String,
    /// 透传给目标应用的固定命令行参数（可选）。
    #[serde(default)]
    pub args: Vec<String>,
}

/// `[game_update]` 区块：游戏主程序更新源与启动策略。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameUpdateSection {
    /// 是否启用自动更新检查（默认 `true`）。
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// GitHub 仓库标识（`owner/repo`）。
    #[serde(default)]
    pub github_repo: Option<String>,
    /// 发布通道（`stable` / `preview`，默认 `stable`）。
    #[serde(default = "default_channel")]
    pub channel: String,
    /// 平台标识（如 `windows-x64`）。
    #[serde(default = "default_game_platform")]
    pub target_platform: String,
    /// 可选显式清单 URL（用于自定义镜像或本地 E2E 测试）。
    #[serde(default)]
    pub manifest_url_override: Option<String>,
    /// 可选资产基址 URL（与 `manifest_url_override` 配合用于本地/静态服务器）。
    #[serde(default)]
    pub asset_base_url: Option<String>,
    /// 可选 Ed25519 公钥（64 字符十六进制）。
    #[serde(default)]
    pub ed25519_public_key_hex: Option<String>,
    /// 启动时静默快检超时时间（毫秒，默认 `3000`）。
    #[serde(default = "default_fast_check_timeout_ms")]
    pub fast_check_timeout_ms: u64,
    /// 当已是最新版、断网或快检超时时是否直接拉起游戏（不弹更新窗口，默认 `true`）。
    #[serde(default = "default_true")]
    pub auto_launch_when_up_to_date: bool,
}

/// `[launcher_update]` 区块：薄启动器自身更新源（低频独立轨道）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LauncherUpdateSection {
    /// 是否启用启动器自身更新轨道（默认 `false`）。
    #[serde(default)]
    pub enabled: bool,
    /// GitHub 仓库标识（如 `unbound-ui/unbound-installer`）。
    #[serde(default)]
    pub github_repo: Option<String>,
    /// 发布通道（`stable` / `preview`，默认 `stable`）。
    #[serde(default = "default_channel")]
    pub channel: String,
    /// 平台标识（默认 `launcher-windows-x64`）。
    #[serde(default = "default_launcher_platform")]
    pub target_platform: String,
    /// 可选显式清单 URL。
    #[serde(default)]
    pub manifest_url_override: Option<String>,
    /// 可选资产基址 URL。
    #[serde(default)]
    pub asset_base_url: Option<String>,
    /// 可选 Ed25519 公钥（64 字符十六进制）。
    #[serde(default)]
    pub ed25519_public_key_hex: Option<String>,
    /// 相对于安装根目录的外部更新器文件名（默认 `unbound-updater-helper.exe`）。
    #[serde(default = "default_updater_helper")]
    pub updater_helper: String,
}

impl Default for LauncherUpdateSection {
    fn default() -> Self {
        Self {
            enabled: false,
            github_repo: None,
            channel: default_channel(),
            target_platform: default_launcher_platform(),
            manifest_url_override: None,
            asset_base_url: None,
            ed25519_public_key_hex: None,
            updater_helper: default_updater_helper(),
        }
    }
}

/// `[ui]` 区块：更新窗口主题偏好。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiSection {
    /// 主题模式：`system` / `light` / `dark`。
    #[serde(default = "default_theme")]
    pub theme: String,
    /// 可选品牌强调色（`#RRGGBB`）。
    #[serde(default)]
    pub accent_color: Option<String>,
}

impl Default for UiSection {
    fn default() -> Self {
        Self {
            theme: default_theme(),
            accent_color: None,
        }
    }
}

const fn default_schema_version() -> u32 {
    LAUNCHER_CONFIG_SCHEMA_VERSION
}

const fn default_true() -> bool {
    true
}

const fn default_fast_check_timeout_ms() -> u64 {
    DEFAULT_FAST_CHECK_TIMEOUT_MS
}

fn default_game_dir() -> String {
    String::from("game")
}

fn default_fallback_version() -> String {
    String::from("0.0.0")
}

fn default_channel() -> String {
    String::from("stable")
}

fn default_game_platform() -> String {
    String::from("windows-x64")
}

fn default_launcher_platform() -> String {
    String::from("launcher-windows-x64")
}

fn default_updater_helper() -> String {
    String::from(DEFAULT_UPDATER_HELPER)
}

fn default_theme() -> String {
    String::from("system")
}

/// 校验相对路径安全，跨平台禁止绝对路径、盘符/冒号前缀、控制字符或 `..` 目录穿越。
pub(crate) fn validate_safe_relative(field: &str, value: &str) -> Result<(), ConfigError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(ConfigError::Invalid(format!("`{field}` cannot be empty")));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(ConfigError::Invalid(format!(
            "`{field}` contains forbidden control characters"
        )));
    }
    if trimmed.starts_with('/') || trimmed.starts_with('\\') {
        return Err(ConfigError::Invalid(format!(
            "`{field}` must be a relative path, not absolute: `{trimmed}`"
        )));
    }
    let path = Path::new(trimmed);
    if path.is_absolute() {
        return Err(ConfigError::Invalid(format!(
            "`{field}` must be a relative path, not absolute: `{trimmed}`"
        )));
    }
    for comp in path.components() {
        if matches!(
            comp,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        ) {
            return Err(ConfigError::Invalid(format!(
                "`{field}` contains illegal path component: `{trimmed}`"
            )));
        }
    }
    for segment in trimmed.split(['/', '\\']) {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".."
            || segment.bytes().all(|b| b == b'.')
            || segment.ends_with('.')
            || segment.ends_with(' ')
            || segment.contains(':')
        {
            return Err(ConfigError::Invalid(format!(
                "`{field}` contains illegal path segment `{segment}`: `{trimmed}`"
            )));
        }
    }
    Ok(())
}

/// 解析发布通道字符串。
#[must_use]
pub fn parse_release_channel(raw: &str) -> ReleaseChannel {
    match raw.trim().to_ascii_lowercase().as_str() {
        "preview" | "prerelease" | "beta" => ReleaseChannel::Preview,
        _ => ReleaseChannel::Stable,
    }
}

impl LauncherConfig {
    /// 从磁盘文件加载并校验 `launcher.toml`。
    pub fn from_file(path: &Path) -> Result<Self, ConfigError> {
        let raw = fs::read_to_string(path).map_err(|source| ConfigError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let cfg: Self = toml::from_str(&raw).map_err(|source| ConfigError::Parse {
            path: path.to_path_buf(),
            source: Box::new(source),
        })?;
        cfg.validate()?;
        Ok(cfg)
    }

    /// 执行配置语义校验。
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.schema_version != LAUNCHER_CONFIG_SCHEMA_VERSION {
            return Err(ConfigError::Invalid(format!(
                "unsupported schema_version: {} (expected {})",
                self.schema_version, LAUNCHER_CONFIG_SCHEMA_VERSION
            )));
        }
        let app_id = self.app.id.trim();
        if app_id.is_empty() || app_id.bytes().all(|b| b == b'.') {
            return Err(ConfigError::Invalid(
                "`app.id` cannot be empty or dots-only".to_owned(),
            ));
        }
        if self.app.name.trim().is_empty() {
            return Err(ConfigError::Invalid(
                "`app.name` cannot be empty".to_owned(),
            ));
        }
        validate_safe_relative("app.executable", &self.app.executable)?;
        validate_safe_relative("app.game_dir", &self.app.game_dir)?;
        if let Some(ref wd) = self.app.working_dir
            && !wd.trim().is_empty()
        {
            validate_safe_relative("app.working_dir", wd)?;
        }
        // `build_game_update_request` 始终会拼接 `updater_helper`，因此无条件校验其相对路径安全性。
        validate_safe_relative(
            "launcher_update.updater_helper",
            &self.launcher_update.updater_helper,
        )?;
        Ok(())
    }

    /// 计算目标可执行文件绝对路径。
    #[must_use]
    pub fn resolve_executable(&self, install_dir: &Path) -> PathBuf {
        install_dir.join(&self.app.executable)
    }

    /// 计算目标工作目录绝对路径。
    #[must_use]
    pub fn resolve_working_dir(&self, install_dir: &Path) -> PathBuf {
        if let Some(ref wd) = self.app.working_dir
            && !wd.trim().is_empty()
        {
            return install_dir.join(wd);
        }
        self.resolve_executable(install_dir)
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| install_dir.to_path_buf())
    }

    /// 计算游戏安装子目录绝对路径。
    #[must_use]
    pub fn resolve_game_dir(&self, install_dir: &Path) -> PathBuf {
        install_dir.join(&self.app.game_dir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_launcher_toml_and_resolves_paths() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("launcher.toml");
        fs::write(
            &cfg_path,
            r#"
schema_version = 1

[app]
id = "dev.unbound.survivor-demo"
name = "Survivor Demo"
executable = "game/survivor-demo.exe"
working_dir = "game"
game_dir = "game"
fallback_version = "0.1.0"

[game_update]
github_repo = "unbound-ui/unbound-engine"
channel = "stable"
target_platform = "windows-x64"
fast_check_timeout_ms = 2500
auto_launch_when_up_to_date = true

[launcher_update]
enabled = true
github_repo = "unbound-ui/unbound-installer"
target_platform = "launcher-windows-x64"
"#,
        )
        .unwrap();

        let cfg = LauncherConfig::from_file(&cfg_path).unwrap();
        assert_eq!(cfg.app.id, "dev.unbound.survivor-demo");
        assert_eq!(cfg.game_update.fast_check_timeout_ms, 2500);
        assert_eq!(
            cfg.resolve_executable(dir.path()),
            dir.path().join("game/survivor-demo.exe")
        );
        assert_eq!(cfg.resolve_working_dir(dir.path()), dir.path().join("game"));
    }

    #[test]
    fn rejects_parent_traversal_in_executable() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("launcher.toml");
        fs::write(
            &cfg_path,
            r#"
schema_version = 1
[app]
id = "dev.test"
name = "Test"
executable = "../evil.exe"
[game_update]
github_repo = "a/b"
"#,
        )
        .unwrap();

        assert!(LauncherConfig::from_file(&cfg_path).is_err());
    }

    #[test]
    fn rejects_cross_platform_backslash_drive_control_and_dot_id() {
        let cases = [
            (
                "dev.test",
                r"game\..\..\evil.exe",
                "unbound-updater-helper.exe",
            ),
            (
                "dev.test",
                r"C:\Windows\System32\cmd.exe",
                "unbound-updater-helper.exe",
            ),
            (
                "dev.test",
                "game/app.exe:stream",
                "unbound-updater-helper.exe",
            ),
            (
                "dev.test",
                "game/app\u{0007}.exe",
                "unbound-updater-helper.exe",
            ),
            ("dev.test", "game/app.exe", r"..\evil-helper.exe"),
            ("..", "game/app.exe", "unbound-updater-helper.exe"),
        ];
        for (app_id, exe, helper) in cases {
            let dir = tempfile::tempdir().unwrap();
            let cfg_path = dir.path().join("launcher.toml");
            let content = format!(
                "schema_version = 1\n[app]\nid = {app_id:?}\nname = \"Test\"\nexecutable = {exe:?}\n[game_update]\ngithub_repo = \"a/b\"\n[launcher_update]\nenabled = false\nupdater_helper = {helper:?}\n"
            );
            fs::write(&cfg_path, content).unwrap();
            assert!(
                LauncherConfig::from_file(&cfg_path).is_err(),
                "expected config error for app_id={app_id:?}, exe={exe:?}, helper={helper:?}"
            );
        }
    }
}
