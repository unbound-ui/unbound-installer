//! 非 Windows 平台的本地文件系统系统适配器（`NativeSystemAdapter`）。
//!
//! 文件系统与外部命令直接操作真实本地环境，Windows 专属系统状态（注册表、ARP、PATH、
//! 快捷方式与文件关联）持久化在本地状态目录的 JSON 文件中，用于 Linux/macOS 端到端静默测试。

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use unbound_installer_core::{
    ArpEntry, CommandOutput, FileAssociationRequest, InstallScope, InstallerError, ProbeStatus,
    RegistryHive, RegistryValue, Result, ShortcutLocation, ShortcutRequest, SystemAdapter,
};

/// 非 Windows 平台默认回报的可用磁盘空间（100 GiB）。
const DEFAULT_UNIX_DISK_SPACE_BYTES: u64 = 100 * 1024 * 1024 * 1024;

/// 本地状态持久化文件名。
const STATE_FILENAME: &str = "state.json";

/// 原子写入临时文件的进程内单调递增序号（避免并发或同毫秒冲突）。
static ATOMIC_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// 可序列化的 ARP 条目持久化结构。
#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredArpEntry {
    app_id: String,
    display_name: String,
    display_version: String,
    publisher: String,
    install_location: PathBuf,
    uninstall_string: String,
    quiet_uninstall_string: Option<String>,
    display_icon: Option<PathBuf>,
    url_info_about: Option<String>,
    help_link: Option<String>,
    estimated_size_kb: u64,
    scope: InstallScope,
}

impl From<&ArpEntry> for StoredArpEntry {
    fn from(entry: &ArpEntry) -> Self {
        Self {
            app_id: entry.app_id.clone(),
            display_name: entry.display_name.clone(),
            display_version: entry.display_version.clone(),
            publisher: entry.publisher.clone(),
            install_location: entry.install_location.clone(),
            uninstall_string: entry.uninstall_string.clone(),
            quiet_uninstall_string: entry.quiet_uninstall_string.clone(),
            display_icon: entry.display_icon.clone(),
            url_info_about: entry.url_info_about.clone(),
            help_link: entry.help_link.clone(),
            estimated_size_kb: entry.estimated_size_kb,
            scope: entry.scope,
        }
    }
}

/// 可序列化的文件关联持久化结构。
#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredFileAssociation {
    extension: String,
    prog_id: String,
    description: Option<String>,
    command: String,
    icon: Option<PathBuf>,
    scope: InstallScope,
}

impl From<&FileAssociationRequest> for StoredFileAssociation {
    fn from(req: &FileAssociationRequest) -> Self {
        Self {
            extension: req.extension.clone(),
            prog_id: req.prog_id.clone(),
            description: req.description.clone(),
            command: req.command.clone(),
            icon: req.icon.clone(),
            scope: req.scope,
        }
    }
}

/// 本地 JSON 持久化的系统集成状态快照。
#[derive(Debug, Default, Serialize, Deserialize)]
struct LocalSystemState {
    registry: BTreeMap<String, RegistryValue>,
    #[serde(default)]
    registry_keys: BTreeSet<String>,
    arp_entries: BTreeMap<String, StoredArpEntry>,
    path_user: Vec<PathBuf>,
    path_machine: Vec<PathBuf>,
    file_associations: BTreeMap<String, StoredFileAssociation>,
    broadcast_count: usize,
}

/// 非 Windows 平台真实文件系统适配器，支持 Linux 原生 XDG 桌面集成与隔离态端到端测试。
pub struct NativeSystemAdapter {
    state_dir: PathBuf,
    desktop_integration: bool,
    elevated_override: Option<bool>,
    available_disk_space: u64,
    env_overrides: BTreeMap<String, Option<String>>,
    system_applications_dir: PathBuf,
    skel_desktop_dir: PathBuf,
    passwd_file: PathBuf,
    state_lock: Mutex<()>,
}

impl Default for NativeSystemAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl NativeSystemAdapter {
    /// 使用用户默认状态目录构造本地适配器，并启用真实 Linux XDG 桌面与 PATH 软链集成。
    #[must_use]
    pub fn new() -> Self {
        let state_dir = resolve_default_state_dir();
        Self {
            state_dir,
            desktop_integration: true,
            elevated_override: None,
            available_disk_space: DEFAULT_UNIX_DISK_SPACE_BYTES,
            env_overrides: BTreeMap::new(),
            system_applications_dir: PathBuf::from("/usr/share/applications"),
            skel_desktop_dir: PathBuf::from("/etc/skel/Desktop"),
            passwd_file: PathBuf::from("/etc/passwd"),
            state_lock: Mutex::new(()),
        }
    }

    /// 使用指定的状态目录构造隔离态本地适配器（禁用宿主桌面写入，专供自动化测试使用）。
    #[must_use]
    pub fn with_state_dir(state_dir: PathBuf) -> Self {
        Self {
            state_dir,
            desktop_integration: false,
            elevated_override: Some(false),
            available_disk_space: DEFAULT_UNIX_DISK_SPACE_BYTES,
            env_overrides: BTreeMap::new(),
            system_applications_dir: PathBuf::from("/usr/share/applications"),
            skel_desktop_dir: PathBuf::from("/etc/skel/Desktop"),
            passwd_file: PathBuf::from("/etc/passwd"),
            state_lock: Mutex::new(()),
        }
    }

    /// 配置是否启用真实 Linux XDG 桌面集成（测试辅助）。
    #[cfg(test)]
    #[must_use]
    fn with_desktop_integration(mut self, enabled: bool) -> Self {
        self.desktop_integration = enabled;
        self
    }

    /// 注入或屏蔽单个环境变量（测试辅助，避免修改进程全局环境）。
    #[cfg(test)]
    #[must_use]
    fn with_env_override(mut self, name: impl Into<String>, value: Option<String>) -> Self {
        self.env_overrides.insert(name.into(), value);
        self
    }

    /// 覆写系统级应用目录、模板桌面目录与 passwd 文件路径（测试辅助）。
    #[cfg(test)]
    #[must_use]
    fn with_system_paths(
        mut self,
        system_applications_dir: PathBuf,
        skel_desktop_dir: PathBuf,
        passwd_file: PathBuf,
    ) -> Self {
        self.system_applications_dir = system_applications_dir;
        self.skel_desktop_dir = skel_desktop_dir;
        self.passwd_file = passwd_file;
        self
    }

    /// 配置模拟的管理员提权状态（链式构造）。
    #[must_use]
    pub fn with_elevated(mut self, elevated: bool) -> Self {
        self.elevated_override = Some(elevated);
        self
    }

    /// 配置回报的可用磁盘空间字节数（链式构造）。
    #[must_use]
    pub fn with_available_disk_space(mut self, bytes: u64) -> Self {
        self.available_disk_space = bytes;
        self
    }

    /// 返回当前适配器使用的本地状态目录路径。
    #[must_use]
    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    /// 读取本地持久化状态文件；不存在时返回默认空状态，拒绝跟随符号链接。
    fn load_state(&self) -> Result<LocalSystemState> {
        let state_path = self.state_dir.join(STATE_FILENAME);
        let meta = match fs::symlink_metadata(&state_path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(LocalSystemState::default());
            }
            Err(err) => return Err(err.into()),
        };
        if meta.file_type().is_symlink() {
            return Err(InstallerError::System {
                operation: "load_local_state".to_owned(),
                detail: format!(
                    "refusing to read symlinked state file '{}'",
                    state_path.display()
                ),
            });
        }
        if !meta.file_type().is_file() {
            return Err(InstallerError::System {
                operation: "load_local_state".to_owned(),
                detail: format!(
                    "state path '{}' is not a regular file",
                    state_path.display()
                ),
            });
        }
        let bytes = fs::read(&state_path)?;
        serde_json::from_slice(&bytes).map_err(|err| InstallerError::System {
            operation: "load_local_state".to_owned(),
            detail: format!("failed to parse {}: {err}", state_path.display()),
        })
    }

    /// 将本地系统集成状态通过临时文件落盘并原子重命名写入状态目录（拒绝覆写符号链接）。
    fn save_state(&self, state: &LocalSystemState) -> Result<()> {
        let state_path = self.state_dir.join(STATE_FILENAME);
        let bytes = serde_json::to_vec_pretty(state).map_err(|err| InstallerError::System {
            operation: "save_local_state".to_owned(),
            detail: format!("failed to serialize local state: {err}"),
        })?;
        write_file_atomic_no_follow(&state_path, &bytes, None, true, "save_local_state")
    }

    /// 在互斥锁保护下读写并回存本地状态。
    fn with_state_mut<T>(&self, f: impl FnOnce(&mut LocalSystemState) -> Result<T>) -> Result<T> {
        let _guard = self
            .state_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut state = self.load_state()?;
        let output = f(&mut state)?;
        self.save_state(&state)?;
        Ok(output)
    }
}

impl SystemAdapter for NativeSystemAdapter {
    fn env_var(&self, name: &str) -> Option<String> {
        if let Some(override_val) = self.env_overrides.get(name) {
            return override_val.clone();
        }
        std::env::var(name).ok()
    }

    fn available_disk_space(&self, _path: &Path) -> Result<u64> {
        Ok(self.available_disk_space)
    }

    fn is_elevated(&self) -> bool {
        self.elevated_override.unwrap_or_else(detect_unix_root)
    }

    fn relaunch_elevated(&self, _args: &[String]) -> Result<()> {
        Err(InstallerError::System {
            operation: "relaunch_elevated".to_owned(),
            detail: "UAC elevation relaunch is only supported on Windows".to_owned(),
        })
    }

    fn supports_interactive_elevation(&self) -> bool {
        false
    }

    fn run_elevated_and_wait(&self, _args: &[String]) -> Result<u32> {
        Err(InstallerError::System {
            operation: "run_elevated_and_wait".to_owned(),
            detail: "interactive elevation is not supported on non-Windows platforms".to_owned(),
        })
    }

    fn is_symlink_or_reparse_point(&self, path: &Path) -> Result<bool> {
        match fs::symlink_metadata(path) {
            Ok(meta) => Ok(meta.file_type().is_symlink()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(err.into()),
        }
    }

    fn create_dir_all(&self, path: &Path) -> Result<()> {
        fs::create_dir_all(path)?;
        Ok(())
    }

    fn remove_dir(&self, path: &Path) -> Result<()> {
        fs::remove_dir(path)?;
        Ok(())
    }

    fn remove_dir_all(&self, path: &Path) -> Result<()> {
        remove_path_tree_no_follow(path)?;
        Ok(())
    }

    fn path_exists(&self, path: &Path) -> bool {
        path.exists()
    }

    fn is_dir(&self, path: &Path) -> bool {
        path.is_dir()
    }

    fn read_file(&self, path: &Path) -> Result<Vec<u8>> {
        Ok(fs::read(path)?)
    }

    fn write_file(&self, path: &Path, content: &[u8]) -> Result<()> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, content)?;
        Ok(())
    }

    fn copy_file(&self, from: &Path, to: &Path) -> Result<()> {
        if let Some(parent) = to.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let _ = fs::copy(from, to)?;
        Ok(())
    }

    fn rename_file(&self, from: &Path, to: &Path) -> Result<()> {
        if let Some(parent) = to.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        fs::rename(from, to)?;
        Ok(())
    }

    fn copy_file_prefix(&self, from: &Path, to: &Path, max_bytes: u64) -> Result<()> {
        if let Some(parent) = to.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let src_perms = fs::metadata(from).ok().map(|m| m.permissions());
        let mut reader = File::open(from)?.take(max_bytes);
        let mut writer = File::create(to)?;
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            writer.write_all(&buf[..n])?;
        }
        writer.flush()?;
        drop(writer);
        if let Some(perms) = src_perms {
            fs::set_permissions(to, perms)?;
        }
        Ok(())
    }

    fn remove_file(&self, path: &Path) -> Result<()> {
        fs::remove_file(path)?;
        Ok(())
    }

    fn current_executable(&self) -> Result<PathBuf> {
        Ok(std::env::current_exe()?)
    }

    fn read_registry(
        &self,
        hive: RegistryHive,
        scope: InstallScope,
        subkey: &str,
        value_name: &str,
    ) -> Result<Option<RegistryValue>> {
        let _guard = self
            .state_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let state = self.load_state()?;
        let key = format_registry_key(hive, scope, subkey, value_name);
        Ok(state.registry.get(&key).cloned())
    }

    fn write_registry(
        &self,
        hive: RegistryHive,
        scope: InstallScope,
        subkey: &str,
        value_name: &str,
        value: &RegistryValue,
    ) -> Result<()> {
        let key = format_registry_key(hive, scope, subkey, value_name);
        let prefix = format_registry_subkey_prefix(hive, scope, subkey);
        let chain = collect_unix_registry_key_chain(&prefix);
        self.with_state_mut(|state| {
            for ancestor in chain {
                state.registry_keys.insert(ancestor);
            }
            state.registry.insert(key, value.clone());
            Ok(())
        })
    }

    fn delete_registry_value(
        &self,
        hive: RegistryHive,
        scope: InstallScope,
        subkey: &str,
        value_name: &str,
    ) -> Result<()> {
        let key = format_registry_key(hive, scope, subkey, value_name);
        self.with_state_mut(|state| {
            state.registry.remove(&key);
            Ok(())
        })
    }

    fn delete_registry_key(
        &self,
        hive: RegistryHive,
        scope: InstallScope,
        subkey: &str,
    ) -> Result<()> {
        let prefix = format_registry_subkey_prefix(hive, scope, subkey);
        let child_prefix = format!("{prefix}\\");
        let value_prefix = format!("{prefix}::");
        self.with_state_mut(|state| {
            state
                .registry
                .retain(|k, _| !(k.starts_with(&value_prefix) || k.starts_with(&child_prefix)));
            state
                .registry_keys
                .retain(|k| !(k == &prefix || k.starts_with(&child_prefix)));
            Ok(())
        })
    }

    fn registry_key_exists(
        &self,
        hive: RegistryHive,
        scope: InstallScope,
        subkey: &str,
    ) -> Result<bool> {
        let _guard = self
            .state_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let state = self.load_state()?;
        let prefix = format_registry_subkey_prefix(hive, scope, subkey);
        let value_prefix = format!("{prefix}::");
        let child_prefix = format!("{prefix}\\");
        Ok(state.registry_keys.contains(&prefix)
            || state
                .registry
                .keys()
                .any(|k| k.starts_with(&value_prefix) || k.starts_with(&child_prefix)))
    }

    fn delete_registry_key_if_empty(
        &self,
        hive: RegistryHive,
        scope: InstallScope,
        subkey: &str,
    ) -> Result<bool> {
        let prefix = format_registry_subkey_prefix(hive, scope, subkey);
        let child_prefix = format!("{prefix}\\");
        let value_prefix = format!("{prefix}::");
        self.with_state_mut(|state| {
            let has_values = state.registry.keys().any(|k| k.starts_with(&value_prefix));
            let has_subkeys = state
                .registry_keys
                .iter()
                .any(|k| k.starts_with(&child_prefix))
                || state.registry.keys().any(|k| k.starts_with(&child_prefix));
            if has_values || has_subkeys {
                return Ok(false);
            }
            Ok(state.registry_keys.remove(&prefix))
        })
    }

    fn register_arp(&self, entry: &ArpEntry) -> Result<()> {
        let key = format_scope_key(entry.scope, &entry.app_id);
        let stored = StoredArpEntry::from(entry);
        self.with_state_mut(|state| {
            state.arp_entries.insert(key, stored);
            Ok(())
        })
    }

    fn unregister_arp(&self, app_id: &str, scope: InstallScope) -> Result<()> {
        let key = format_scope_key(scope, app_id);
        self.with_state_mut(|state| {
            state.arp_entries.remove(&key);
            Ok(())
        })
    }

    fn create_shortcut(&self, req: &ShortcutRequest) -> Result<PathBuf> {
        let paths = self.create_shortcuts(req)?;
        paths
            .into_iter()
            .next()
            .ok_or_else(|| InstallerError::System {
                operation: "create_shortcut".to_owned(),
                detail: "no shortcut file was created".to_owned(),
            })
    }

    fn create_shortcuts(&self, req: &ShortcutRequest) -> Result<Vec<PathBuf>> {
        if self.desktop_integration {
            return self.create_xdg_desktop_entries(req);
        }

        let scope_dir = match req.scope {
            InstallScope::PerUser => "user",
            InstallScope::PerMachine => "machine",
        };
        let mut dir = self.state_dir.join("shortcuts").join(scope_dir);
        match req.location {
            ShortcutLocation::Desktop => dir.push("desktop"),
            ShortcutLocation::StartMenu => dir.push("start_menu"),
            ShortcutLocation::StartMenuProgramFolder => {
                dir.push("start_menu");
                if let Some(folder) = &req.program_folder {
                    dir.push(folder);
                }
            }
        }
        let shortcut_path = dir.join(format!("{}.lnk", req.name));
        let descriptor = format!(
            "target={}\nworking_dir={}\narguments={}\n",
            req.target.display(),
            req.working_dir.display(),
            req.arguments.as_deref().unwrap_or("")
        );
        write_file_atomic_no_follow(
            &shortcut_path,
            descriptor.as_bytes(),
            None,
            false,
            "create_shortcuts",
        )?;
        Ok(vec![shortcut_path])
    }

    fn remove_shortcut(&self, path: &Path) -> Result<()> {
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err.into()),
        }
    }

    fn expected_shortcut_paths(&self, req: &ShortcutRequest) -> Vec<PathBuf> {
        if self.desktop_integration {
            let filename = build_desktop_filename(req);
            let mut expected_paths = Vec::new();
            match (req.location, req.scope) {
                (ShortcutLocation::Desktop, InstallScope::PerUser) => {
                    expected_paths.push(self.resolve_current_user_desktop_dir().join(&filename));
                }
                (ShortcutLocation::Desktop, InstallScope::PerMachine) => {
                    let skel_path = self.skel_desktop_dir.join(&filename);
                    expected_paths.push(skel_path.clone());
                    if let Some(invoker) = self.resolve_invoking_non_root_user() {
                        let user_path = self
                            .resolve_xdg_desktop_dir_for_user(&invoker.home, None)
                            .join(&filename);
                        if user_path != skel_path {
                            expected_paths.push(user_path);
                        }
                    }
                }
                (
                    ShortcutLocation::StartMenu | ShortcutLocation::StartMenuProgramFolder,
                    InstallScope::PerUser,
                ) => {
                    expected_paths.push(self.resolve_user_applications_dir().join(&filename));
                }
                (
                    ShortcutLocation::StartMenu | ShortcutLocation::StartMenuProgramFolder,
                    InstallScope::PerMachine,
                ) => {
                    expected_paths.push(self.system_applications_dir.join(&filename));
                }
            }
            return expected_paths;
        }

        let scope_dir = match req.scope {
            InstallScope::PerUser => "user",
            InstallScope::PerMachine => "machine",
        };
        let mut dir = self.state_dir.join("shortcuts").join(scope_dir);
        match req.location {
            ShortcutLocation::Desktop => dir.push("desktop"),
            ShortcutLocation::StartMenu => dir.push("start_menu"),
            ShortcutLocation::StartMenuProgramFolder => {
                dir.push("start_menu");
                if let Some(folder) = &req.program_folder {
                    dir.push(folder);
                }
            }
        }
        vec![dir.join(format!("{}.lnk", req.name))]
    }

    fn probe_shortcut(&self, req: &ShortcutRequest) -> Result<ProbeStatus> {
        let expected_paths = self.expected_shortcut_paths(req);
        if self.desktop_integration {
            let expected_exec = format!(
                "Exec={}",
                format_desktop_exec(&req.target, req.arguments.as_deref())
            );
            let mut found_any = false;
            let mut all_present_and_match = true;

            for path in &expected_paths {
                let meta = match fs::symlink_metadata(path) {
                    Ok(m) => m,
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                        all_present_and_match = false;
                        continue;
                    }
                    Err(err) => return Err(err.into()),
                };
                found_any = true;
                if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                    all_present_and_match = false;
                    continue;
                }
                let Ok(content) = fs::read_to_string(path) else {
                    all_present_and_match = false;
                    continue;
                };
                let exec_matches = content.lines().any(|line| line.trim() == expected_exec);
                if !exec_matches {
                    all_present_and_match = false;
                }
            }

            if !found_any {
                return Ok(ProbeStatus::Missing);
            }
            return Ok(if all_present_and_match {
                ProbeStatus::Present
            } else {
                ProbeStatus::Drifted
            });
        }

        let Some(shortcut_path) = expected_paths.into_iter().next() else {
            return Ok(ProbeStatus::Missing);
        };
        let meta = match fs::symlink_metadata(&shortcut_path) {
            Ok(m) => m,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(ProbeStatus::Missing);
            }
            Err(err) => return Err(err.into()),
        };
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            return Ok(ProbeStatus::Drifted);
        }
        let Ok(content) = fs::read_to_string(&shortcut_path) else {
            return Ok(ProbeStatus::Drifted);
        };
        let expected_target = format!("target={}", req.target.display());
        let expected_args = format!("arguments={}", req.arguments.as_deref().unwrap_or(""));
        let target_ok = content.lines().any(|line| line == expected_target);
        let args_ok = content.lines().any(|line| line == expected_args);
        if target_ok && args_ok {
            Ok(ProbeStatus::Present)
        } else {
            Ok(ProbeStatus::Drifted)
        }
    }

    fn start_menu_roots(&self, scope: InstallScope) -> Vec<PathBuf> {
        if !self.desktop_integration {
            let scope_dir = match scope {
                InstallScope::PerUser => "user",
                InstallScope::PerMachine => "machine",
            };
            return vec![
                self.state_dir
                    .join("shortcuts")
                    .join(scope_dir)
                    .join("start_menu"),
            ];
        }
        match scope {
            InstallScope::PerUser => vec![self.resolve_user_applications_dir()],
            InstallScope::PerMachine => vec![self.system_applications_dir.clone()],
        }
    }

    fn desktop_roots(&self, scope: InstallScope) -> Vec<PathBuf> {
        if !self.desktop_integration {
            let scope_dir = match scope {
                InstallScope::PerUser => "user",
                InstallScope::PerMachine => "machine",
            };
            return vec![
                self.state_dir
                    .join("shortcuts")
                    .join(scope_dir)
                    .join("desktop"),
            ];
        }
        let mut roots = Vec::new();
        match scope {
            InstallScope::PerUser => {
                let desktop = self.resolve_current_user_desktop_dir();
                push_unique_path(&mut roots, desktop);
                if let Some(home) = self.resolve_home_dir() {
                    push_unique_path(&mut roots, home.join("Desktop"));
                }
            }
            InstallScope::PerMachine => {
                push_unique_path(&mut roots, self.skel_desktop_dir.clone());
                if let Some(invoker) = self.resolve_invoking_non_root_user() {
                    let user_desktop = self.resolve_xdg_desktop_dir_for_user(&invoker.home, None);
                    push_unique_path(&mut roots, user_desktop);
                    push_unique_path(&mut roots, invoker.home.join("Desktop"));
                }
            }
        }
        roots
    }

    fn refresh_shortcut_cache(&self, scope: InstallScope) -> Result<()> {
        if self.desktop_integration {
            self.refresh_xdg_desktop_database(scope);
        }
        Ok(())
    }

    fn add_to_path(&self, dir: &Path, scope: InstallScope) -> Result<bool> {
        if self.desktop_integration {
            let home_override = self.env_var("HOME");
            sync_unix_bin_symlinks(dir, scope, home_override.as_deref(), true)?;
        }
        let dir_buf = dir.to_path_buf();
        self.with_state_mut(|state| {
            let list = match scope {
                InstallScope::PerUser => &mut state.path_user,
                InstallScope::PerMachine => &mut state.path_machine,
            };
            if list.iter().any(|existing| existing == &dir_buf) {
                return Ok(false);
            }
            list.push(dir_buf);
            Ok(true)
        })
    }

    fn remove_from_path(&self, dir: &Path, scope: InstallScope) -> Result<bool> {
        if self.desktop_integration {
            let home_override = self.env_var("HOME");
            sync_unix_bin_symlinks(dir, scope, home_override.as_deref(), false)?;
        }
        self.with_state_mut(|state| {
            let list = match scope {
                InstallScope::PerUser => &mut state.path_user,
                InstallScope::PerMachine => &mut state.path_machine,
            };
            let before = list.len();
            list.retain(|existing| existing != dir);
            Ok(list.len() < before)
        })
    }

    fn is_in_path(&self, dir: &Path, scope: InstallScope) -> Result<bool> {
        let _guard = self
            .state_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let state = self.load_state()?;
        let list = match scope {
            InstallScope::PerUser => &state.path_user,
            InstallScope::PerMachine => &state.path_machine,
        };
        Ok(list.iter().any(|existing| existing == dir))
    }

    fn broadcast_environment_change(&self) -> Result<()> {
        self.with_state_mut(|state| {
            state.broadcast_count += 1;
            Ok(())
        })
    }

    fn register_file_association(&self, req: &FileAssociationRequest) -> Result<()> {
        let key = format_scope_key(req.scope, &req.extension.to_ascii_lowercase());
        let stored = StoredFileAssociation::from(req);
        self.with_state_mut(|state| {
            state.file_associations.insert(key, stored);
            Ok(())
        })
    }

    fn unregister_file_association(
        &self,
        extension: &str,
        prog_id: &str,
        scope: InstallScope,
    ) -> Result<()> {
        let key = format_scope_key(scope, &extension.to_ascii_lowercase());
        self.with_state_mut(|state| {
            if let Some(existing) = state.file_associations.get(&key)
                && existing.prog_id == prog_id
            {
                state.file_associations.remove(&key);
            }
            Ok(())
        })
    }

    fn probe_file_association(&self, req: &FileAssociationRequest) -> Result<ProbeStatus> {
        let key = format_scope_key(req.scope, &req.extension.to_ascii_lowercase());
        let _guard = self
            .state_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let state = self.load_state()?;
        match state.file_associations.get(&key) {
            None => Ok(ProbeStatus::Missing),
            Some(existing) => {
                if existing.prog_id == req.prog_id && existing.command.trim() == req.command.trim()
                {
                    Ok(ProbeStatus::Present)
                } else {
                    Ok(ProbeStatus::Drifted)
                }
            }
        }
    }

    fn find_running_processes(&self, names: &[String]) -> Result<Vec<String>> {
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let self_pid = std::process::id();
        let mut matched = Vec::new();
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return Ok(matched);
        };
        for entry in entries.flatten() {
            let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
                continue;
            };
            if pid == self_pid {
                continue;
            }
            let Ok(comm) = std::fs::read_to_string(entry.path().join("comm")) else {
                continue;
            };
            let proc_name = comm.trim();
            for target in names {
                if proc_name.eq_ignore_ascii_case(target)
                    && !matched
                        .iter()
                        .any(|item: &String| item.eq_ignore_ascii_case(target))
                {
                    matched.push(target.clone());
                }
            }
        }
        Ok(matched)
    }

    fn terminate_processes(&self, names: &[String]) -> Result<Vec<String>> {
        let mut terminated = Vec::new();
        let self_pid = std::process::id();
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return Ok(terminated);
        };
        let mut pids = Vec::new();
        for entry in entries.flatten() {
            let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
                continue;
            };
            if pid == self_pid {
                continue;
            }
            let Ok(comm) = std::fs::read_to_string(entry.path().join("comm")) else {
                continue;
            };
            let proc_name = comm.trim();
            if let Some(target) = names.iter().find(|t| proc_name.eq_ignore_ascii_case(t)) {
                pids.push(pid);
                if !terminated
                    .iter()
                    .any(|item: &String| item.eq_ignore_ascii_case(target))
                {
                    terminated.push(target.clone());
                }
            }
        }
        for pid in pids {
            let _ = Command::new("kill")
                .args(["-TERM", &pid.to_string()])
                .status();
        }
        if !terminated.is_empty() {
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
        Ok(terminated)
    }

    fn schedule_self_delete(&self, exe_path: &Path, install_dir: &Path) -> Result<()> {
        if exe_path.exists() {
            fs::remove_file(exe_path)?;
        }
        if install_dir.is_dir() {
            let _ = fs::remove_dir(install_dir);
        }
        Ok(())
    }

    fn spawn_detached(&self, program: &Path, args: &[String], working_dir: &Path) -> Result<()> {
        Command::new(program)
            .args(args)
            .current_dir(working_dir)
            .spawn()
            .map_err(|err| InstallerError::System {
                operation: "spawn_detached".to_owned(),
                detail: format!("failed to spawn '{}': {err}", program.display()),
            })?;
        Ok(())
    }

    fn launch_application(&self, exe_path: &Path, working_dir: &Path) -> Result<()> {
        Command::new(exe_path)
            .current_dir(working_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| InstallerError::System {
                operation: "launch_application".to_owned(),
                detail: format!("failed to launch '{}': {err}", exe_path.display()),
            })?;
        Ok(())
    }

    fn schedule_orphan_self_cleanup(&self, exe_path: &Path) -> Result<()> {
        if exe_path.exists() {
            fs::remove_file(exe_path)?;
        }
        Ok(())
    }

    fn run_command(
        &self,
        program: &str,
        args: &[String],
        working_dir: Option<&Path>,
    ) -> Result<CommandOutput> {
        let mut cmd = Command::new(program);
        cmd.args(args);
        if let Some(dir) = working_dir {
            cmd.current_dir(dir);
        }
        let output = cmd.output()?;
        Ok(CommandOutput {
            exit_code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }

    fn probe_executable_cli_version(
        &self,
        exe_path: &Path,
        args: &[String],
        timeout_ms: u64,
    ) -> Result<Option<String>> {
        use std::io::Read as _;
        use std::time::{Duration, Instant};

        let Ok(mut child) = Command::new(exe_path)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        else {
            return Ok(None);
        };

        let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(100));
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    if !status.success() {
                        return Ok(None);
                    }
                    let mut buf = Vec::new();
                    if let Some(stdout) = child.stdout.take() {
                        let _ = stdout.take(4096).read_to_end(&mut buf);
                    }
                    let text = String::from_utf8_lossy(&buf).trim().to_owned();
                    return Ok(if text.is_empty() { None } else { Some(text) });
                }
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Ok(None);
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Ok(None);
                }
            }
        }
    }
}

/// 解析非 Windows 平台的默认状态存储目录。
fn resolve_default_state_dir() -> PathBuf {
    if let Ok(xdg_state) = std::env::var("XDG_STATE_HOME")
        && !xdg_state.is_empty()
    {
        return PathBuf::from(xdg_state).join("unbound-installer");
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
    {
        return PathBuf::from(home)
            .join(".local")
            .join("state")
            .join("unbound-installer");
    }
    std::env::temp_dir().join("unbound-installer-state")
}

/// 构造作用域与标识符的复合存储键。
fn format_scope_key(scope: InstallScope, id: &str) -> String {
    let prefix = match scope {
        InstallScope::PerUser => "user",
        InstallScope::PerMachine => "machine",
    };
    format!("{prefix}::{id}")
}

/// 构造注册表子键前缀键。
fn format_registry_subkey_prefix(hive: RegistryHive, scope: InstallScope, subkey: &str) -> String {
    let hive_label = match hive.resolve(scope) {
        RegistryHive::CurrentUser | RegistryHive::AutoScope => "HKCU",
        RegistryHive::LocalMachine => "HKLM",
    };
    let normalized = subkey.replace('/', "\\").trim_matches('\\').to_owned();
    format!("{hive_label}\\{normalized}")
}

/// 将 Unix 模拟注册表子键前缀拆分为所有祖先键（不含根键本身）。
fn collect_unix_registry_key_chain(prefix: &str) -> Vec<String> {
    let mut parts = prefix.split('\\');
    let Some(hive) = parts.next() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut cur = hive.to_owned();
    for seg in parts {
        if seg.is_empty() {
            continue;
        }
        cur.push('\\');
        cur.push_str(seg);
        out.push(cur.clone());
    }
    out
}

/// 构造注册表键值的扁平存储键。
fn format_registry_key(
    hive: RegistryHive,
    scope: InstallScope,
    subkey: &str,
    value_name: &str,
) -> String {
    let prefix = format_registry_subkey_prefix(hive, scope, subkey);
    format!("{prefix}::{value_name}")
}

/// 检测当前 Unix 进程是否以 root（effective UID = 0）运行。
fn detect_unix_root() -> bool {
    if let Ok(status) = fs::read_to_string("/proc/self/status") {
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("Uid:") {
                let mut parts = rest.split_whitespace();
                let _real = parts.next();
                if let Some(effective) = parts.next() {
                    return effective == "0";
                }
            }
        }
    }
    false
}

/// `PerMachine` 提权安装时解析出的非 root 发起用户信息（来自 `SUDO_USER` / `PKEXEC_UID`）。
#[derive(Debug, Clone, PartialEq, Eq)]
struct InvokingUser {
    username: String,
    uid: u32,
    gid: u32,
    home: PathBuf,
}

impl NativeSystemAdapter {
    /// 读取当前适配器的 `HOME` 目录。
    fn resolve_home_dir(&self) -> Option<PathBuf> {
        self.env_var("HOME")
            .filter(|v| !v.trim().is_empty())
            .map(PathBuf::from)
    }

    /// 解析当前用户的 XDG 应用菜单目录（`$XDG_DATA_HOME/applications` 或 `$HOME/.local/share/applications`）。
    fn resolve_user_applications_dir(&self) -> PathBuf {
        let data_home = self
            .env_var("XDG_DATA_HOME")
            .filter(|v| !v.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                let home = self
                    .resolve_home_dir()
                    .unwrap_or_else(|| PathBuf::from("/tmp"));
                home.join(".local").join("share")
            });
        data_home.join("applications")
    }

    /// 在当前有效 `PATH` 中查找可执行命令的绝对路径。
    fn resolve_program_in_path(&self, program: &str) -> Option<PathBuf> {
        let path_env = self.env_var("PATH")?;
        for dir in std::env::split_paths(&path_env) {
            if dir.as_os_str().is_empty() {
                continue;
            }
            let candidate = dir.join(program);
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
        None
    }

    /// 按三级顺序解析当前用户的 XDG 桌面目录。
    fn resolve_current_user_desktop_dir(&self) -> PathBuf {
        let home = self
            .resolve_home_dir()
            .unwrap_or_else(|| PathBuf::from("/tmp"));
        let xdg_config_home = self
            .env_var("XDG_CONFIG_HOME")
            .filter(|v| !v.trim().is_empty())
            .map(PathBuf::from);
        self.resolve_xdg_desktop_dir_for_user(&home, xdg_config_home.as_deref())
    }

    /// 为指定用户按三级顺序解析 XDG 桌面目录：
    /// 1. `xdg-user-dir DESKTOP`
    /// 2. 解析 `<config_home>/user-dirs.dirs` 并展开 `$HOME`
    /// 3. 回退 `<home>/Desktop`
    fn resolve_xdg_desktop_dir_for_user(
        &self,
        home: &Path,
        xdg_config_home: Option<&Path>,
    ) -> PathBuf {
        // 第 1 级：优先调用 `xdg-user-dir DESKTOP`。
        if let Some(xdg_bin) = self.resolve_program_in_path("xdg-user-dir") {
            let mut cmd = Command::new(xdg_bin);
            cmd.arg("DESKTOP").env("HOME", home);
            if let Some(cfg_home) = xdg_config_home {
                cmd.env("XDG_CONFIG_HOME", cfg_home);
            } else {
                cmd.env_remove("XDG_CONFIG_HOME");
            }
            if let Ok(output) = cmd.output()
                && output.status.success()
            {
                let text = String::from_utf8_lossy(&output.stdout);
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    let candidate = PathBuf::from(trimmed);
                    if candidate.is_absolute() && candidate != home {
                        return candidate;
                    }
                }
            }
        }

        // 第 2 级：解析 `$XDG_CONFIG_HOME/user-dirs.dirs`（缺省 `$HOME/.config/user-dirs.dirs`）。
        let config_home = xdg_config_home
            .map(Path::to_path_buf)
            .unwrap_or_else(|| home.join(".config"));
        let user_dirs_file = config_home.join("user-dirs.dirs");
        if let Some(parsed) = parse_xdg_desktop_dir_from_file(&user_dirs_file, home) {
            return parsed;
        }

        // 第 3 级：回退 `$HOME/Desktop`。
        home.join("Desktop")
    }

    /// 解析 `PerMachine` 提权安装时的有效非 root 发起用户（`SUDO_USER` 优先，其次 `PKEXEC_UID`）；严禁扫描 `/home/*`。
    fn resolve_invoking_non_root_user(&self) -> Option<InvokingUser> {
        let passwd_content = fs::read_to_string(&self.passwd_file).ok()?;

        if let Some(sudo_user) = self.env_var("SUDO_USER") {
            let trimmed = sudo_user.trim();
            if !trimmed.is_empty()
                && trimmed != "root"
                && let Some(user) = lookup_passwd_by_name(&passwd_content, trimmed)
                && user.uid != 0
                && user.home.is_absolute()
            {
                return Some(user);
            }
        }

        if let Some(pkexec_uid) = self.env_var("PKEXEC_UID")
            && let Ok(uid) = pkexec_uid.trim().parse::<u32>()
            && uid != 0
            && let Some(user) = lookup_passwd_by_uid(&passwd_content, uid)
            && user.username != "root"
            && user.home.is_absolute()
        {
            return Some(user);
        }

        None
    }

    /// 在真实 Linux 环境下创建 XDG `.desktop` 启动器条目并返回所有实际落盘路径。
    fn create_xdg_desktop_entries(&self, req: &ShortcutRequest) -> Result<Vec<PathBuf>> {
        let filename = build_desktop_filename(req);
        let content = render_desktop_entry(req);

        match (req.location, req.scope) {
            (ShortcutLocation::Desktop, InstallScope::PerUser) => {
                let dir = self.resolve_current_user_desktop_dir();
                let path = write_desktop_entry_file(&dir, &filename, &content, 0o755)?;
                self.mark_desktop_file_trusted(&path, None);
                Ok(vec![path])
            }
            (ShortcutLocation::Desktop, InstallScope::PerMachine) => {
                let mut created = Vec::new();
                let skel_path =
                    write_desktop_entry_file(&self.skel_desktop_dir, &filename, &content, 0o755)?;
                created.push(skel_path.clone());

                if let Some(invoker) = self.resolve_invoking_non_root_user() {
                    let user_desktop = self.resolve_xdg_desktop_dir_for_user(&invoker.home, None);
                    let user_path = user_desktop.join(&filename);
                    if user_path != skel_path {
                        let dir_existed = user_desktop.exists();
                        let written =
                            write_desktop_entry_file(&user_desktop, &filename, &content, 0o755)?;
                        if !dir_existed {
                            chown_for_invoking_user(&user_desktop, &invoker);
                        }
                        chown_for_invoking_user(&written, &invoker);
                        self.mark_desktop_file_trusted(&written, Some(&invoker));
                        created.push(written);
                    }
                }
                Ok(created)
            }
            (
                ShortcutLocation::StartMenu | ShortcutLocation::StartMenuProgramFolder,
                InstallScope::PerUser,
            ) => {
                let dir = self.resolve_user_applications_dir();
                let path = write_desktop_entry_file(&dir, &filename, &content, 0o644)?;
                Ok(vec![path])
            }
            (
                ShortcutLocation::StartMenu | ShortcutLocation::StartMenuProgramFolder,
                InstallScope::PerMachine,
            ) => {
                let path = write_desktop_entry_file(
                    &self.system_applications_dir,
                    &filename,
                    &content,
                    0o644,
                )?;
                Ok(vec![path])
            }
        }
    }

    /// 以 best-effort 方式调用 `gio set <path> metadata::trusted true` 为桌面 `.desktop` 添加 GNOME 信任标记。
    fn mark_desktop_file_trusted(&self, path: &Path, invoker: Option<&InvokingUser>) {
        let Some(gio_bin) = self.resolve_program_in_path("gio") else {
            return;
        };
        let mut cmd = Command::new(gio_bin);
        cmd.arg("set")
            .arg(path)
            .arg("metadata::trusted")
            .arg("true");
        if let Some(user) = invoker
            && self.env_var("XDG_RUNTIME_DIR").is_none()
        {
            let runtime_dir = PathBuf::from(format!("/run/user/{}", user.uid));
            if runtime_dir.is_dir() {
                cmd.env("XDG_RUNTIME_DIR", runtime_dir);
            }
        }
        match cmd.output() {
            Ok(output) if output.status.success() => {}
            Ok(output) => {
                let stderr = String::from_utf8_lossy(&output.stderr);
                eprintln!(
                    "[unbound-installer] warning: gio metadata::trusted exited with {:?} for '{}': {}",
                    output.status.code(),
                    path.display(),
                    stderr.trim()
                );
            }
            Err(err) => {
                eprintln!(
                    "[unbound-installer] warning: failed to execute gio metadata::trusted for '{}': {err}",
                    path.display()
                );
            }
        }
    }

    /// 按安装作用域静默调用 `update-desktop-database` 刷新 Linux 桌面启动器缓存。
    fn refresh_xdg_desktop_database(&self, scope: InstallScope) {
        let apps_dir = match scope {
            InstallScope::PerUser => self.resolve_user_applications_dir(),
            InstallScope::PerMachine => self.system_applications_dir.clone(),
        };
        if !apps_dir.is_dir() {
            return;
        }
        let Some(bin) = self.resolve_program_in_path("update-desktop-database") else {
            return;
        };
        let _ = Command::new(bin).arg(&apps_dir).output();
    }
}

/// 向路径列表追加不重复路径。
fn push_unique_path(list: &mut Vec<PathBuf>, path: PathBuf) {
    if !list.iter().any(|existing| existing == &path) {
        list.push(path);
    }
}

/// 检查路径是否为可执行普通文件。
fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// 通过同目录独占临时文件（`create_new`）+ `sync_all` + `rename` 原子写入文件，绝不跟随目标符号链接。
///
/// - `reject_existing_symlink = true`：若目标已是符号链接则直接拒绝并返回错误（适用于内部状态持久化文件）；
/// - `reject_existing_symlink = false`：由 `rename` 原子替换符号链接条目本身而不触碰其指向目标（适用于快捷方式修复覆写）。
fn write_file_atomic_no_follow(
    path: &Path,
    content: &[u8],
    mode: Option<u32>,
    reject_existing_symlink: bool,
    operation: &str,
) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| InstallerError::System {
            operation: operation.to_owned(),
            detail: format!("target path '{}' has no parent directory", path.display()),
        })?;
    fs::create_dir_all(parent)?;

    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() && reject_existing_symlink {
                return Err(InstallerError::System {
                    operation: operation.to_owned(),
                    detail: format!("refusing to overwrite symlinked file '{}'", path.display()),
                });
            }
            if !meta.file_type().is_symlink() && meta.file_type().is_dir() {
                return Err(InstallerError::System {
                    operation: operation.to_owned(),
                    detail: format!(
                        "refusing to overwrite directory '{}' with a file",
                        path.display()
                    ),
                });
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(err.into()),
    }

    let file_name = path
        .file_name()
        .map_or_else(|| "file".to_owned(), |n| n.to_string_lossy().into_owned());
    let pid = std::process::id();

    let (tmp_path, mut tmp_file) = loop {
        let seq = ATOMIC_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".{file_name}.{pid}.{seq}.tmp"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => break (candidate, file),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err.into()),
        }
    };

    let write_res: std::io::Result<()> = (|| {
        tmp_file.write_all(content)?;
        #[cfg(unix)]
        if let Some(perm_mode) = mode {
            use std::os::unix::fs::PermissionsExt;
            tmp_file.set_permissions(fs::Permissions::from_mode(perm_mode))?;
        }
        #[cfg(not(unix))]
        let _ = mode;
        tmp_file.sync_all()?;
        Ok(())
    })();

    drop(tmp_file);
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err.into());
    }

    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err.into());
    }
    Ok(())
}

/// 递归删除文件或目录树（基于 `symlink_metadata`，遇符号链接含悬空链接与目录链接仅解除链接本身，绝不跟随进入外部目标）。
fn remove_path_tree_no_follow(path: &Path) -> std::io::Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return fs::remove_file(path);
    }
    for entry_res in fs::read_dir(path)? {
        let entry = entry_res?;
        remove_path_tree_no_follow(&entry.path())?;
    }
    fs::remove_dir(path)
}

/// 原子写入 `.desktop` 文件并在句柄上设置目标 Unix 权限位（绝不跟随已有符号链接）。
fn write_desktop_entry_file(
    dir: &Path,
    filename: &str,
    content: &str,
    mode: u32,
) -> Result<PathBuf> {
    let path = dir.join(filename);
    write_file_atomic_no_follow(
        &path,
        content.as_bytes(),
        Some(mode),
        false,
        "create_shortcuts",
    )?;
    Ok(path)
}

/// 将文件或目录属主修正为发起用户（使用 `lchown` 不跟随符号链接；best-effort，非 root 权限不足时仅记录警告）。
fn chown_for_invoking_user(path: &Path, user: &InvokingUser) {
    #[cfg(unix)]
    {
        if let Err(err) = std::os::unix::fs::lchown(path, Some(user.uid), Some(user.gid)) {
            eprintln!(
                "[unbound-installer] warning: failed to chown '{}' to {}:{} ({}): {err}",
                path.display(),
                user.uid,
                user.gid,
                user.username
            );
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (path, user);
    }
}

/// 从 `user-dirs.dirs` 文件中解析 `XDG_DESKTOP_DIR` 并展开 `$HOME`。
fn parse_xdg_desktop_dir_from_file(path: &Path, home: &Path) -> Option<PathBuf> {
    let content = fs::read_to_string(path).ok()?;
    parse_xdg_desktop_dir_content(&content, home)
}

/// 解析 `user-dirs.dirs` 文本中的最后一条有效 `XDG_DESKTOP_DIR=` 定义。
fn parse_xdg_desktop_dir_content(content: &str, home: &Path) -> Option<PathBuf> {
    let mut resolved = None;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some(rest) = trimmed.strip_prefix("XDG_DESKTOP_DIR") else {
            continue;
        };
        let Some(rhs) = rest.trim_start().strip_prefix('=') else {
            continue;
        };
        let raw_val = unquote_xdg_value(rhs.trim());
        if raw_val.is_empty() {
            continue;
        }
        let candidate = expand_xdg_home(&raw_val, home);
        if candidate.is_absolute() && candidate != home {
            resolved = Some(candidate);
        }
    }
    resolved
}

/// 去除 `user-dirs.dirs` 值外层引号并反转义双引号内的 `\"` / `\\`。
fn unquote_xdg_value(raw: &str) -> String {
    if raw.len() >= 2 && raw.starts_with('"') && raw.ends_with('"') {
        let inner = &raw[1..raw.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\'
                && let Some(next) = chars.next()
            {
                match next {
                    '"' | '\\' | '$' | '`' => out.push(next),
                    other => {
                        out.push('\\');
                        out.push(other);
                    }
                }
            } else {
                out.push(ch);
            }
        }
        return out;
    }
    if raw.len() >= 2 && raw.starts_with('\'') && raw.ends_with('\'') {
        return raw[1..raw.len() - 1].to_owned();
    }
    raw.to_owned()
}

/// 展开 `XDG_DESKTOP_DIR` 中的 `$HOME` / `${HOME}` 前缀。
fn expand_xdg_home(raw: &str, home: &Path) -> PathBuf {
    if raw == "$HOME" || raw == "${HOME}" {
        return home.to_path_buf();
    }
    if let Some(rest) = raw
        .strip_prefix("$HOME/")
        .or_else(|| raw.strip_prefix("${HOME}/"))
    {
        let trimmed = rest.trim_start_matches('/');
        if trimmed.is_empty() {
            return home.to_path_buf();
        }
        return home.join(trimmed);
    }
    PathBuf::from(raw)
}

/// 按用户名从 `/etc/passwd` 文本中查找记录。
fn lookup_passwd_by_name(passwd_content: &str, username: &str) -> Option<InvokingUser> {
    passwd_content
        .lines()
        .filter_map(parse_passwd_line)
        .find(|user| user.username == username)
}

/// 按 UID 从 `/etc/passwd` 文本中查找记录。
fn lookup_passwd_by_uid(passwd_content: &str, uid: u32) -> Option<InvokingUser> {
    passwd_content
        .lines()
        .filter_map(parse_passwd_line)
        .find(|user| user.uid == uid)
}

/// 解析单行 `/etc/passwd` 记录（`name:passwd:uid:gid:gecos:home:shell`）。
fn parse_passwd_line(line: &str) -> Option<InvokingUser> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let mut fields = trimmed.split(':');
    let username = fields.next()?.trim();
    let _passwd = fields.next()?;
    let uid = fields.next()?.trim().parse::<u32>().ok()?;
    let gid = fields.next()?.trim().parse::<u32>().ok()?;
    let _gecos = fields.next()?;
    let home = fields.next()?.trim();
    if username.is_empty() || home.is_empty() {
        return None;
    }
    Some(InvokingUser {
        username: username.to_owned(),
        uid,
        gid,
        home: PathBuf::from(home),
    })
}

/// 提取字符串中的 ASCII 安全文件名片段；纯非 ASCII 时返回 `None`。
fn sanitize_ascii_slug_opt(value: &str) -> Option<String> {
    let mut slug = String::with_capacity(value.len());
    for ch in value.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || ch == '.' {
            slug.push(ch.to_ascii_lowercase());
        } else if ch.is_whitespace() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    while slug.contains("..") {
        slug = slug.replace("..", ".");
    }
    let trimmed = slug.trim_matches(['-', '.']);
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

/// 将 `manifest.app.id` 规范化为合法的 `.desktop` 文件名前缀。
fn sanitize_desktop_id(app_id: &str) -> String {
    sanitize_ascii_slug_opt(app_id).unwrap_or_else(|| "application".to_owned())
}

/// 计算 64 位 FNV-1a 确定性哈希（用于同位置多条目无碰撞后缀）。
fn fnv1a_64(input: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in input.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// 基于 `manifest.app.id` 确定性生成 `.desktop` 文件名；同位置多条目或非主快捷方式追加确定性后缀，彻底消除非 ASCII 碰撞。
fn build_desktop_filename(req: &ShortcutRequest) -> String {
    let base_id = sanitize_desktop_id(&req.app_id);
    let is_primary = req
        .program_folder
        .as_deref()
        .is_some_and(|folder| folder.trim() == req.name.trim());
    if is_primary {
        return format!("{base_id}.desktop");
    }

    let discriminant = format!(
        "{}\0{}\0{}",
        req.name.trim(),
        req.target.to_string_lossy(),
        req.arguments.as_deref().unwrap_or("").trim()
    );
    let hash32 = (fnv1a_64(&discriminant) & 0xffff_ffff) as u32;
    if let Some(name_slug) = sanitize_ascii_slug_opt(&req.name)
        && name_slug != base_id
    {
        format!("{base_id}-{name_slug}-{hash32:08x}.desktop")
    } else {
        format!("{base_id}-{hash32:08x}.desktop")
    }
}

/// 清洗 `.desktop` 单行字段中的换行与控制字符，防止条目注入。
fn sanitize_desktop_single_line(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut prev_newline = false;
    for ch in value.chars() {
        if ch == '\r' || ch == '\n' {
            if !prev_newline && !out.is_empty() && !out.ends_with(' ') {
                out.push(' ');
            }
            prev_newline = true;
        } else if ch.is_control() {
            continue;
        } else {
            out.push(ch);
            prev_newline = false;
        }
    }
    out.trim().to_owned()
}

/// 按 Freedesktop Desktop Entry Spec 对 `Exec=` 双引号内字符串执行转义（`%` → `%%` 及 `\`、`"`、`$`、`` ` ``）。
fn escape_exec_quoted(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\r' | '\n' => {}
            '%' => out.push_str("%%"),
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '$' => out.push_str("\\$"),
            '`' => out.push_str("\\`"),
            _ => out.push(ch),
        }
    }
    out
}

/// 判断独立参数令牌是否为标准 Freedesktop `Exec=` 字段码。
fn is_freedesktop_field_code(token: &str) -> bool {
    matches!(token, "%f" | "%F" | "%u" | "%U" | "%i" | "%c" | "%k")
}

/// 判断 `Exec=` 参数令牌是否包含需要双引号包裹的 Freedesktop 保留字符。
fn exec_token_needs_quoting(token: &str) -> bool {
    token.is_empty()
        || token.chars().any(|ch| {
            matches!(
                ch,
                ' ' | '\t'
                    | '"'
                    | '\''
                    | '\\'
                    | '>'
                    | '<'
                    | '~'
                    | '|'
                    | '&'
                    | ';'
                    | '$'
                    | '*'
                    | '?'
                    | '#'
                    | '('
                    | ')'
                    | '`'
            )
        })
}

/// 将 `ShortcutRequest.arguments` 拆分为参数令牌（保留字面反斜杠，剥离换行符）。
fn split_exec_arguments(raw: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut chars = raw.chars().peekable();
    while let Some(&ch) = chars.peek() {
        if ch.is_whitespace() {
            chars.next();
            continue;
        }
        if ch == '"' || ch == '\'' {
            let quote = ch;
            chars.next();
            let mut token = String::new();
            while let Some(c) = chars.next() {
                if c == quote {
                    break;
                }
                if c == '\r' || c == '\n' {
                    continue;
                }
                if quote == '"' && c == '\\' && chars.peek() == Some(&'"') {
                    chars.next();
                    token.push('"');
                } else {
                    token.push(c);
                }
            }
            tokens.push(token);
        } else {
            let mut token = String::new();
            while let Some(&c) = chars.peek() {
                if c.is_whitespace() {
                    break;
                }
                chars.next();
                if c != '\r' && c != '\n' {
                    token.push(c);
                }
            }
            if !token.is_empty() {
                tokens.push(token);
            }
        }
    }
    tokens
}

/// 格式化并转义 `Exec=` 命令行（目标路径强制引号包裹转义，参数逐令牌规范转义）。
fn format_desktop_exec(target: &Path, arguments: Option<&str>) -> String {
    let target_str = target.to_string_lossy();
    let mut exec = format!("\"{}\"", escape_exec_quoted(&target_str));
    if let Some(raw_args) = arguments {
        for token in split_exec_arguments(raw_args) {
            exec.push(' ');
            if is_freedesktop_field_code(&token) {
                exec.push_str(&token);
            } else if exec_token_needs_quoting(&token) {
                exec.push('"');
                exec.push_str(&escape_exec_quoted(&token));
                exec.push('"');
            } else {
                exec.push_str(&token.replace('%', "%%"));
            }
        }
    }
    exec
}

/// 生成标准 Freedesktop `.desktop` 文件内容。
fn render_desktop_entry(req: &ShortcutRequest) -> String {
    let name = sanitize_desktop_single_line(&req.name);
    let exec = format_desktop_exec(&req.target, req.arguments.as_deref());
    let working_dir = sanitize_desktop_single_line(&req.working_dir.to_string_lossy());
    let terminal = if req.terminal { "true" } else { "false" };

    let mut content = format!(
        "[Desktop Entry]\nVersion=1.0\nType=Application\nName={name}\nExec={exec}\nPath={working_dir}\nTerminal={terminal}\nStartupNotify=true\n",
    );
    if let Some(desc) = &req.description {
        let sanitized = sanitize_desktop_single_line(desc);
        if !sanitized.is_empty() {
            content.push_str(&format!("Comment={sanitized}\n"));
        }
    }
    if let Some(icon) = &req.icon {
        let sanitized = sanitize_desktop_single_line(&icon.to_string_lossy());
        if !sanitized.is_empty() {
            content.push_str(&format!("Icon={sanitized}\n"));
        }
    }
    let categories: Vec<String> = req
        .categories
        .iter()
        .map(|cat| sanitize_desktop_single_line(cat).replace(';', ""))
        .filter(|cat| !cat.is_empty())
        .collect();
    if !categories.is_empty() {
        content.push_str(&format!("Categories={};\n", categories.join(";")));
    }
    if let Some(wm_class) = &req.startup_wm_class {
        let sanitized = sanitize_desktop_single_line(wm_class);
        if !sanitized.is_empty() {
            content.push_str(&format!("StartupWMClass={sanitized}\n"));
        }
    }
    content
}

/// 解析当前作用域对应的用户/系统可执行软链目录（`~/.local/bin` 或 `/usr/local/bin`）。
fn resolve_unix_bin_dir(scope: InstallScope, home_override: Option<&str>) -> PathBuf {
    match scope {
        InstallScope::PerUser => {
            let home = home_override
                .filter(|h| !h.trim().is_empty())
                .map(str::to_owned)
                .or_else(|| std::env::var("HOME").ok())
                .unwrap_or_else(|| "/tmp".to_owned());
            PathBuf::from(home).join(".local").join("bin")
        }
        InstallScope::PerMachine => PathBuf::from("/usr/local/bin"),
    }
}

/// 在 `~/.local/bin` 或 `/usr/local/bin` 中为安装目录下的可执行文件同步创建或清理软链接。
fn sync_unix_bin_symlinks(
    dir: &Path,
    scope: InstallScope,
    home_override: Option<&str>,
    create: bool,
) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let bin_dir = resolve_unix_bin_dir(scope, home_override);
        if create {
            if !dir.is_dir() {
                return Ok(());
            }
            fs::create_dir_all(&bin_dir)?;
            for entry in fs::read_dir(dir)? {
                let entry = entry?;
                let path = entry.path();
                let Ok(meta) = fs::symlink_metadata(&path) else {
                    continue;
                };
                if !meta.file_type().is_file() {
                    continue;
                }
                if meta.permissions().mode() & 0o111 == 0 {
                    continue;
                }
                let Some(file_name) = path.file_name() else {
                    continue;
                };
                if file_name == "uninstall" || file_name == "uninstall.exe" {
                    continue;
                }
                let link_path = bin_dir.join(file_name);
                if let Ok(link_meta) = fs::symlink_metadata(&link_path) {
                    if link_meta.file_type().is_symlink() {
                        let _ = fs::remove_file(&link_path);
                    } else {
                        continue;
                    }
                }
                symlink(&path, &link_path)?;
            }
        } else if bin_dir.is_dir() {
            for entry in fs::read_dir(&bin_dir)? {
                let entry = entry?;
                let link_path = entry.path();
                let Ok(meta) = fs::symlink_metadata(&link_path) else {
                    continue;
                };
                if meta.file_type().is_symlink()
                    && let Ok(target) = fs::read_link(&link_path)
                    && target.starts_with(dir)
                {
                    let _ = fs::remove_file(&link_path);
                }
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (dir, scope, create);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn sample_shortcut_request() -> ShortcutRequest {
        ShortcutRequest {
            app_id: "com.dunting.app".to_owned(),
            name: "Dunting".to_owned(),
            target: PathBuf::from("/home/user/.local/share/com.dunting.app/dunting"),
            arguments: Some("%F".to_owned()),
            working_dir: PathBuf::from("/home/user/.local/share/com.dunting.app"),
            description: Some("Pure-Rust media workbench".to_owned()),
            icon: Some(PathBuf::from(
                "/home/user/.local/share/com.dunting.app/icons/dunting.png",
            )),
            icon_index: 0,
            app_user_model_id: None,
            categories: Vec::new(),
            startup_wm_class: None,
            terminal: false,
            location: ShortcutLocation::StartMenu,
            scope: InstallScope::PerUser,
            program_folder: Some("Dunting".to_owned()),
        }
    }

    #[cfg(unix)]
    fn write_executable_script(dir: &Path, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;

        fs::create_dir_all(dir).expect("create fake bin dir");
        let path = dir.join(name);
        fs::write(&path, body).expect("write fake script");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod fake script");
        path
    }

    #[test]
    fn render_desktop_entry_contains_standard_xdg_fields() {
        let req = sample_shortcut_request();
        let content = render_desktop_entry(&req);
        assert!(content.contains("[Desktop Entry]"));
        assert!(content.contains("Name=Dunting\n"));
        assert!(content.contains("Exec=\"/home/user/.local/share/com.dunting.app/dunting\" %F\n"));
        assert!(content.contains("Terminal=false\n"));
        assert!(
            content.contains("Icon=/home/user/.local/share/com.dunting.app/icons/dunting.png\n")
        );
        assert_eq!(sanitize_desktop_id("Dunting App!"), "dunting-app");
    }

    #[test]
    fn render_desktop_entry_escapes_exec_special_chars_and_outputs_metadata() {
        let mut req = sample_shortcut_request();
        req.name = "Dunting\r\nWorkbench\n".to_owned();
        req.target = PathBuf::from("/opt/100% App/bin/my\"$app`\\run");
        req.arguments =
            Some("--ratio 100% --msg \"hello $USER `id` \\path\" --raw a\"b %U".to_owned());
        req.description = Some("Line1\r\nLine2\nLine3".to_owned());
        req.categories = vec!["AudioVideo".to_owned(), "Utility;Extra".to_owned()];
        req.startup_wm_class = Some("dunting-main\n".to_owned());
        req.terminal = true;

        let content = render_desktop_entry(&req);
        assert!(content.contains("Name=Dunting Workbench\n"));
        assert!(content.contains("Comment=Line1 Line2 Line3\n"));
        assert!(content.contains("Terminal=true\n"));
        assert!(content.contains("Categories=AudioVideo;UtilityExtra;\n"));
        assert!(content.contains("StartupWMClass=dunting-main\n"));
        assert!(content.contains(
            "Exec=\"/opt/100%% App/bin/my\\\"\\$app\\`\\\\run\" --ratio 100%% --msg \"hello \\$USER \\`id\\` \\\\path\" --raw \"a\\\"b\" %U\n"
        ));
    }

    #[test]
    fn deterministic_desktop_filename_avoids_non_ascii_and_multi_entry_collisions() {
        let mut primary = sample_shortcut_request();
        primary.app_id = "com.example.zh".to_owned();
        primary.name = "中文应用".to_owned(); // lang-ok: test localized desktop/app name
        primary.program_folder = Some("中文应用".to_owned()); // lang-ok: test localized desktop/app name

        let mut secondary_a = primary.clone();
        secondary_a.name = "中文配置工具".to_owned(); // lang-ok: test localized desktop/app name

        let mut secondary_b = primary.clone();
        secondary_b.name = "中文日志查看器".to_owned(); // lang-ok: test localized desktop/app name

        let mut other_app = primary.clone();
        other_app.app_id = "com.other.zh".to_owned();

        let primary_file = build_desktop_filename(&primary);
        let secondary_a_file = build_desktop_filename(&secondary_a);
        let secondary_b_file = build_desktop_filename(&secondary_b);
        let other_app_file = build_desktop_filename(&other_app);

        assert_eq!(primary_file, "com.example.zh.desktop");
        assert_eq!(other_app_file, "com.other.zh.desktop");
        assert!(secondary_a_file.starts_with("com.example.zh-"));
        assert!(secondary_a_file.ends_with(".desktop"));
        assert!(secondary_b_file.starts_with("com.example.zh-"));
        assert_ne!(primary_file, secondary_a_file);
        assert_ne!(secondary_a_file, secondary_b_file);
        assert_eq!(secondary_a_file, build_desktop_filename(&secondary_a));
    }

    #[cfg(unix)]
    #[test]
    fn xdg_desktop_dir_three_level_resolution_with_real_tempdir() {
        let tmp = TempDir::new().expect("create tempdir");
        let home = tmp.path().join("home");
        let cfg = home.join(".config");
        let bin_dir = tmp.path().join("bin");
        fs::create_dir_all(&cfg).expect("create config dir");

        // 第 1 级：xdg-user-dir DESKTOP 返回日文桌面目录。
        let jp_desktop = home.join("デスクトップ"); // lang-ok: test localized desktop/app name
        write_executable_script(
            &bin_dir,
            "xdg-user-dir",
            &format!("#!/bin/sh\necho \"{}\"\n", jp_desktop.display()),
        );
        let adapter_l1 = NativeSystemAdapter::with_state_dir(tmp.path().join("state1"))
            .with_desktop_integration(true)
            .with_env_override("HOME", Some(home.to_string_lossy().into_owned()))
            .with_env_override("XDG_CONFIG_HOME", Some(cfg.to_string_lossy().into_owned()))
            .with_env_override("PATH", Some(bin_dir.to_string_lossy().into_owned()));

        let mut req = sample_shortcut_request();
        req.location = ShortcutLocation::Desktop;
        req.scope = InstallScope::PerUser;
        let created_l1 = adapter_l1
            .create_shortcuts(&req)
            .expect("create desktop shortcut via level 1");
        assert_eq!(created_l1, vec![jp_desktop.join("com.dunting.app.desktop")]);
        assert!(created_l1[0].is_file());
        assert!(
            adapter_l1
                .desktop_roots(InstallScope::PerUser)
                .contains(&jp_desktop)
        );

        // 第 2 级：无 xdg-user-dir 时解析 user-dirs.dirs 中的中文桌面目录。
        let zh_desktop = home.join("桌面"); // lang-ok: test localized desktop/app name
        fs::write(
            cfg.join("user-dirs.dirs"),
            "# comment\nXDG_DESKTOP_DIR=\"$HOME/桌面\"\n", // lang-ok: test localized desktop/app name
        )
        .expect("write user-dirs.dirs");
        let adapter_l2 = NativeSystemAdapter::with_state_dir(tmp.path().join("state2"))
            .with_desktop_integration(true)
            .with_env_override("HOME", Some(home.to_string_lossy().into_owned()))
            .with_env_override("XDG_CONFIG_HOME", Some(cfg.to_string_lossy().into_owned()))
            .with_env_override("PATH", Some(String::new()));

        let created_l2 = adapter_l2
            .create_shortcuts(&req)
            .expect("create desktop shortcut via level 2");
        assert_eq!(created_l2, vec![zh_desktop.join("com.dunting.app.desktop")]);
        assert!(created_l2[0].is_file());
        assert!(
            adapter_l2
                .desktop_roots(InstallScope::PerUser)
                .contains(&zh_desktop)
        );

        // 第 3 级：既无 xdg-user-dir 也无 user-dirs.dirs 时回退 $HOME/Desktop。
        let home_l3 = tmp.path().join("home_fallback");
        let adapter_l3 = NativeSystemAdapter::with_state_dir(tmp.path().join("state3"))
            .with_desktop_integration(true)
            .with_env_override("HOME", Some(home_l3.to_string_lossy().into_owned()))
            .with_env_override("XDG_CONFIG_HOME", None)
            .with_env_override("PATH", Some(String::new()));

        let created_l3 = adapter_l3
            .create_shortcuts(&req)
            .expect("create desktop shortcut via level 3");
        assert_eq!(
            created_l3,
            vec![home_l3.join("Desktop").join("com.dunting.app.desktop")]
        );
        assert!(created_l3[0].is_file());
    }

    #[cfg(unix)]
    #[test]
    fn per_machine_desktop_writes_skel_and_invoking_user_without_touching_other_users() {
        let tmp = TempDir::new().expect("create tempdir");
        let sys_apps = tmp.path().join("usr_share_applications");
        let skel_desktop = tmp.path().join("etc_skel_Desktop");
        let alice_home = tmp.path().join("home").join("alice");
        let bob_home = tmp.path().join("home").join("bob");
        let bob_desktop = bob_home.join("Desktop");
        fs::create_dir_all(alice_home.join(".config")).expect("create alice config");
        fs::create_dir_all(&bob_desktop).expect("create bob desktop");
        fs::write(
            alice_home.join(".config").join("user-dirs.dirs"),
            "XDG_DESKTOP_DIR=\"$HOME/桌面\"\n", // lang-ok: test localized desktop/app name
        )
        .expect("write alice user-dirs");

        let passwd_file = tmp.path().join("passwd");
        fs::write(
            &passwd_file,
            format!(
                "root:x:0:0:root:/root:/bin/sh\nalice:x:1000:1000:Alice:{}:/bin/bash\nbob:x:1001:1001:Bob:{}:/bin/bash\n",
                alice_home.display(),
                bob_home.display()
            ),
        )
        .expect("write fake passwd");

        let mut req = sample_shortcut_request();
        req.location = ShortcutLocation::Desktop;
        req.scope = InstallScope::PerMachine;

        // SUDO_USER=alice 应写入 skel 与 alice 桌面，不污染 bob 桌面。
        let adapter_sudo = NativeSystemAdapter::with_state_dir(tmp.path().join("state_sudo"))
            .with_desktop_integration(true)
            .with_system_paths(sys_apps.clone(), skel_desktop.clone(), passwd_file.clone())
            .with_env_override("SUDO_USER", Some("alice".to_owned()))
            .with_env_override("PKEXEC_UID", None)
            .with_env_override("PATH", Some(String::new()));

        let created_sudo = adapter_sudo
            .create_shortcuts(&req)
            .expect("create PerMachine desktop shortcuts with SUDO_USER");
        let expected_skel = skel_desktop.join("com.dunting.app.desktop");
        let expected_alice = alice_home.join("桌面").join("com.dunting.app.desktop"); // lang-ok: test localized desktop/app name
        assert_eq!(
            created_sudo,
            vec![expected_skel.clone(), expected_alice.clone()]
        );
        assert!(expected_skel.is_file());
        assert!(expected_alice.is_file());
        assert!(
            fs::read_dir(&bob_desktop)
                .expect("read bob desktop")
                .next()
                .is_none(),
            "other user home directories must never be modified"
        );

        // 卸载清理全部登记路径。
        for p in &created_sudo {
            adapter_sudo.remove_shortcut(p).expect("remove shortcut");
            assert!(!p.exists());
        }

        // PKEXEC_UID=1000 同样应识别 alice。
        let adapter_pkexec = NativeSystemAdapter::with_state_dir(tmp.path().join("state_pkexec"))
            .with_desktop_integration(true)
            .with_system_paths(sys_apps.clone(), skel_desktop.clone(), passwd_file.clone())
            .with_env_override("SUDO_USER", None)
            .with_env_override("PKEXEC_UID", Some("1000".to_owned()))
            .with_env_override("PATH", Some(String::new()));
        let created_pkexec = adapter_pkexec
            .create_shortcuts(&req)
            .expect("create PerMachine desktop shortcuts with PKEXEC_UID");
        assert_eq!(created_pkexec, vec![expected_skel.clone(), expected_alice]);

        // SUDO_USER=root / PKEXEC_UID=0 时仅写 skel 模板目录。
        let adapter_root = NativeSystemAdapter::with_state_dir(tmp.path().join("state_root"))
            .with_desktop_integration(true)
            .with_system_paths(sys_apps, skel_desktop, passwd_file)
            .with_env_override("SUDO_USER", Some("root".to_owned()))
            .with_env_override("PKEXEC_UID", Some("0".to_owned()))
            .with_env_override("PATH", Some(String::new()));
        let created_root = adapter_root
            .create_shortcuts(&req)
            .expect("create PerMachine desktop shortcut for root");
        assert_eq!(created_root, vec![expected_skel]);
    }

    #[cfg(unix)]
    #[test]
    fn desktop_shortcut_invokes_gio_trusted_and_tolerates_missing_gio() {
        let tmp = TempDir::new().expect("create tempdir");
        let home = tmp.path().join("home");
        let bin_dir = tmp.path().join("bin");
        let gio_log = tmp.path().join("gio.log");
        write_executable_script(
            &bin_dir,
            "gio",
            &format!("#!/bin/sh\necho \"$@\" >> \"{}\"\n", gio_log.display()),
        );

        let adapter = NativeSystemAdapter::with_state_dir(tmp.path().join("state"))
            .with_desktop_integration(true)
            .with_env_override("HOME", Some(home.to_string_lossy().into_owned()))
            .with_env_override("XDG_CONFIG_HOME", None)
            .with_env_override("PATH", Some(bin_dir.to_string_lossy().into_owned()));

        let mut req = sample_shortcut_request();
        req.location = ShortcutLocation::Desktop;
        req.scope = InstallScope::PerUser;
        let created = adapter
            .create_shortcuts(&req)
            .expect("create desktop shortcut with fake gio");
        let logged = fs::read_to_string(&gio_log).expect("read gio log");
        assert!(logged.contains(&format!(
            "set {} metadata::trusted true",
            created[0].display()
        )));

        // 无 gio 时同样应成功不阻断安装。
        let adapter_no_gio = NativeSystemAdapter::with_state_dir(tmp.path().join("state_no_gio"))
            .with_desktop_integration(true)
            .with_env_override("HOME", Some(home.to_string_lossy().into_owned()))
            .with_env_override("XDG_CONFIG_HOME", None)
            .with_env_override("PATH", Some(String::new()));
        let created_no_gio = adapter_no_gio
            .create_shortcuts(&req)
            .expect("create desktop shortcut without gio");
        assert!(created_no_gio[0].is_file());
    }

    #[cfg(unix)]
    #[test]
    fn start_menu_roots_and_scope_level_update_desktop_database_refresh() {
        let tmp = TempDir::new().expect("create tempdir");
        let home = tmp.path().join("home");
        let data_home = tmp.path().join("xdg_data");
        let sys_apps = tmp.path().join("usr_share_applications");
        let skel_desktop = tmp.path().join("etc_skel_Desktop");
        let passwd_file = tmp.path().join("passwd");
        let bin_dir = tmp.path().join("bin");
        let db_log = tmp.path().join("update_db.log");

        write_executable_script(
            &bin_dir,
            "update-desktop-database",
            &format!("#!/bin/sh\necho \"$@\" >> \"{}\"\n", db_log.display()),
        );

        let adapter = NativeSystemAdapter::with_state_dir(tmp.path().join("state"))
            .with_desktop_integration(true)
            .with_system_paths(sys_apps.clone(), skel_desktop, passwd_file)
            .with_env_override("HOME", Some(home.to_string_lossy().into_owned()))
            .with_env_override(
                "XDG_DATA_HOME",
                Some(data_home.to_string_lossy().into_owned()),
            )
            .with_env_override("PATH", Some(bin_dir.to_string_lossy().into_owned()));

        let expected_user_apps = data_home.join("applications");
        assert_eq!(
            adapter.start_menu_roots(InstallScope::PerUser),
            vec![expected_user_apps.clone()]
        );
        assert_eq!(
            adapter.start_menu_roots(InstallScope::PerMachine),
            vec![sys_apps.clone()]
        );

        // PerUser 安装 + 刷新 + 卸载 + 刷新。
        let mut user_req = sample_shortcut_request();
        user_req.location = ShortcutLocation::StartMenu;
        user_req.scope = InstallScope::PerUser;
        let user_paths = adapter
            .create_shortcuts(&user_req)
            .expect("create PerUser start menu shortcut");
        assert_eq!(
            user_paths,
            vec![expected_user_apps.join("com.dunting.app.desktop")]
        );
        adapter
            .refresh_shortcut_cache(InstallScope::PerUser)
            .expect("refresh user desktop db on install");
        adapter
            .remove_shortcut(&user_paths[0])
            .expect("remove user start menu shortcut");
        adapter
            .refresh_shortcut_cache(InstallScope::PerUser)
            .expect("refresh user desktop db on uninstall");

        // PerMachine 安装 + 刷新。
        let mut machine_req = sample_shortcut_request();
        machine_req.location = ShortcutLocation::StartMenuProgramFolder;
        machine_req.scope = InstallScope::PerMachine;
        let machine_paths = adapter
            .create_shortcuts(&machine_req)
            .expect("create PerMachine start menu shortcut");
        assert_eq!(
            machine_paths,
            vec![sys_apps.join("com.dunting.app.desktop")]
        );
        adapter
            .refresh_shortcut_cache(InstallScope::PerMachine)
            .expect("refresh machine desktop db");

        let logged_lines: Vec<String> = fs::read_to_string(&db_log)
            .expect("read update-desktop-database log")
            .lines()
            .map(ToOwned::to_owned)
            .collect();
        assert_eq!(
            logged_lines,
            vec![
                expected_user_apps.to_string_lossy().into_owned(),
                expected_user_apps.to_string_lossy().into_owned(),
                sys_apps.to_string_lossy().into_owned(),
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn unix_launch_application_sets_working_dir_and_reports_spawn_error() {
        use std::time::{Duration, Instant};

        let tmp = TempDir::new().expect("create tempdir");
        let work_dir = tmp.path().join("work_dir");
        fs::create_dir_all(&work_dir).expect("create work dir");

        let marker = tmp.path().join("cwd_marker.txt");
        let bin_dir = tmp.path().join("bin");
        let script = write_executable_script(
            &bin_dir,
            "launch_probe.sh",
            &format!("#!/bin/sh\npwd > \"{}\"\n", marker.display()),
        );

        let adapter = NativeSystemAdapter::with_state_dir(tmp.path().join("state"));
        adapter
            .launch_application(&script, &work_dir)
            .expect("launch_application should spawn executable script");

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && !marker.exists() {
            std::thread::sleep(Duration::from_millis(25));
        }
        let recorded = fs::read_to_string(&marker).expect("script should write cwd marker");
        let recorded_path = fs::canonicalize(recorded.trim()).expect("canonicalize recorded cwd");
        let expected_path = fs::canonicalize(&work_dir).expect("canonicalize expected cwd");
        assert_eq!(recorded_path, expected_path);

        let missing = tmp.path().join("nonexistent_binary");
        let err = adapter
            .launch_application(&missing, &work_dir)
            .expect_err("missing binary should return InstallerError::System");
        assert!(matches!(
            err,
            InstallerError::System { ref operation, .. } if operation == "launch_application"
        ));
    }

    #[test]
    fn unix_probe_primitives_and_elevation_unsupported_behave_as_expected() {
        let tmp = TempDir::new().expect("create tempdir");
        let adapter = NativeSystemAdapter::with_state_dir(tmp.path().join("state"));

        // 非 Windows 平台明确声明不支持交互式弹窗提权。
        assert!(!adapter.supports_interactive_elevation());
        let elev_err = adapter
            .run_elevated_and_wait(&["--maintain".to_owned()])
            .expect_err("non-Windows run_elevated_and_wait should return System error");
        assert!(matches!(
            elev_err,
            InstallerError::System { ref operation, .. } if operation == "run_elevated_and_wait"
        ));

        // PATH 探测。
        let bin_dir = tmp.path().join("app_bin");
        assert!(
            !adapter
                .is_in_path(&bin_dir, InstallScope::PerUser)
                .expect("is_in_path")
        );
        adapter
            .add_to_path(&bin_dir, InstallScope::PerUser)
            .expect("add_to_path");
        assert!(
            adapter
                .is_in_path(&bin_dir, InstallScope::PerUser)
                .expect("is_in_path")
        );
        assert!(
            !adapter
                .is_in_path(&bin_dir, InstallScope::PerMachine)
                .expect("scope isolation")
        );

        // 文件关联探测：Missing -> Present -> Drifted。
        let mut assoc = FileAssociationRequest {
            extension: ".ubdemo".to_owned(),
            prog_id: "Unbound.Demo.v1".to_owned(),
            description: Some("Demo File".to_owned()),
            command: r#""/opt/demo/app" "%1""#.to_owned(),
            icon: None,
            scope: InstallScope::PerUser,
        };
        assert_eq!(
            adapter
                .probe_file_association(&assoc)
                .expect("probe missing"),
            ProbeStatus::Missing
        );
        adapter
            .register_file_association(&assoc)
            .expect("register assoc");
        assert_eq!(
            adapter
                .probe_file_association(&assoc)
                .expect("probe present"),
            ProbeStatus::Present
        );
        assoc.command = r#""/opt/demo/app-v2" "%1""#.to_owned();
        assert_eq!(
            adapter
                .probe_file_association(&assoc)
                .expect("probe drifted"),
            ProbeStatus::Drifted
        );

        // 隔离态快捷方式探测：Missing -> Present -> Drifted。
        let mut sc = sample_shortcut_request();
        assert_eq!(
            adapter.probe_shortcut(&sc).expect("probe missing"),
            ProbeStatus::Missing
        );
        adapter.create_shortcut(&sc).expect("create shortcut");
        assert_eq!(
            adapter.probe_shortcut(&sc).expect("probe present"),
            ProbeStatus::Present
        );
        sc.target = PathBuf::from("/opt/other/app");
        assert_eq!(
            adapter.probe_shortcut(&sc).expect("probe drifted"),
            ProbeStatus::Drifted
        );
    }

    #[cfg(unix)]
    #[test]
    fn unix_symlink_detection_and_xdg_shortcut_probe_work() {
        use std::os::unix::fs::symlink;

        let tmp = TempDir::new().expect("create tempdir");
        let real_file = tmp.path().join("real.txt");
        fs::write(&real_file, b"hello").expect("write real file");
        let link_file = tmp.path().join("link.txt");
        symlink(&real_file, &link_file).expect("create symlink");

        let xdg_data = tmp.path().join("xdg_data");
        let adapter = NativeSystemAdapter::with_state_dir(tmp.path().join("state"))
            .with_desktop_integration(true)
            .with_env_override(
                "XDG_DATA_HOME",
                Some(xdg_data.to_string_lossy().into_owned()),
            );

        assert!(
            !adapter
                .is_symlink_or_reparse_point(&real_file)
                .expect("real file")
        );
        assert!(
            adapter
                .is_symlink_or_reparse_point(&link_file)
                .expect("symlink")
        );
        assert!(
            !adapter
                .is_symlink_or_reparse_point(&tmp.path().join("missing"))
                .expect("missing")
        );

        let mut sc = sample_shortcut_request();
        assert_eq!(
            adapter.probe_shortcut(&sc).expect("xdg missing"),
            ProbeStatus::Missing
        );
        adapter.create_shortcuts(&sc).expect("create xdg entry");
        assert_eq!(
            adapter.probe_shortcut(&sc).expect("xdg present"),
            ProbeStatus::Present
        );
        sc.arguments = Some("--changed".to_owned());
        assert_eq!(
            adapter.probe_shortcut(&sc).expect("xdg drifted"),
            ProbeStatus::Drifted
        );
    }

    #[cfg(unix)]
    #[test]
    fn save_state_is_atomic_and_rejects_symlink_state_file() {
        use std::os::unix::fs::symlink;

        let tmp = TempDir::new().expect("create tempdir");
        let state_dir = tmp.path().join("state");
        let adapter = NativeSystemAdapter::with_state_dir(state_dir.clone());

        // 正常持久化应原子落盘且不遗留临时文件。
        adapter
            .write_registry(
                RegistryHive::CurrentUser,
                InstallScope::PerUser,
                r"Software\Unbound\Wave8",
                "AtomicKey",
                &RegistryValue::String("ok".to_owned()),
            )
            .expect("write_registry should persist state atomically");
        assert_eq!(
            adapter
                .read_registry(
                    RegistryHive::CurrentUser,
                    InstallScope::PerUser,
                    r"Software\Unbound\Wave8",
                    "AtomicKey",
                )
                .expect("read_registry should succeed"),
            Some(RegistryValue::String("ok".to_owned()))
        );
        let leftover_tmps: Vec<PathBuf> = fs::read_dir(&state_dir)
            .expect("read state dir")
            .filter_map(|e| e.ok().map(|entry| entry.path()))
            .filter(|p| p.extension().is_some_and(|ext| ext == "tmp"))
            .collect();
        assert!(
            leftover_tmps.is_empty(),
            "atomic save_state must not leak temporary files: {leftover_tmps:?}"
        );

        // 若 state.json 被替换为指向外部敏感文件的符号链接，读写均须拒绝且不得触碰外部目标。
        let victim = tmp.path().join("victim.txt");
        fs::write(&victim, b"DO_NOT_TOUCH").expect("write victim");
        let symlink_state_dir = tmp.path().join("symlink_state");
        fs::create_dir_all(&symlink_state_dir).expect("create symlink_state_dir");
        symlink(&victim, symlink_state_dir.join(STATE_FILENAME)).expect("plant state symlink");

        let hostile_adapter = NativeSystemAdapter::with_state_dir(symlink_state_dir);
        let read_err = hostile_adapter
            .read_registry(
                RegistryHive::CurrentUser,
                InstallScope::PerUser,
                r"Software\Unbound\Wave8",
                "AtomicKey",
            )
            .expect_err("load_state must reject symlinked state.json");
        assert!(matches!(
            read_err,
            InstallerError::System { ref operation, .. } if operation == "load_local_state"
        ));

        let write_err = hostile_adapter
            .write_registry(
                RegistryHive::CurrentUser,
                InstallScope::PerUser,
                r"Software\Unbound\Wave8",
                "AtomicKey",
                &RegistryValue::String("mutated".to_owned()),
            )
            .expect_err("save_state must reject symlinked state.json");
        assert!(matches!(
            write_err,
            InstallerError::System { ref operation, .. } if operation == "load_local_state" || operation == "save_local_state"
        ));
        assert_eq!(
            fs::read(&victim).expect("victim should remain readable"),
            b"DO_NOT_TOUCH"
        );
    }

    #[cfg(unix)]
    #[test]
    fn remove_dir_all_unlinks_dangling_and_directory_symlinks_without_following() {
        use std::os::unix::fs::symlink;

        let tmp = TempDir::new().expect("create tempdir");
        let adapter = NativeSystemAdapter::with_state_dir(tmp.path().join("state"));

        // 1. 悬空符号链接应被清理而非因 Path::exists() == false 被静默跳过。
        let dangling = tmp.path().join("dangling_link");
        symlink(tmp.path().join("nonexistent_target"), &dangling).expect("create dangling symlink");
        assert!(fs::symlink_metadata(&dangling).is_ok());
        adapter
            .remove_dir_all(&dangling)
            .expect("remove_dir_all should unlink dangling symlink");
        assert!(fs::symlink_metadata(&dangling).is_err());

        // 2. 顶层目录符号链接应仅解除链接本身，绝不删除目标目录内文件。
        let external_dir = tmp.path().join("external_keep");
        fs::create_dir_all(&external_dir).expect("create external_dir");
        let sentinel = external_dir.join("sentinel.txt");
        fs::write(&sentinel, b"KEEP_ME").expect("write sentinel");

        let top_dir_link = tmp.path().join("top_dir_link");
        symlink(&external_dir, &top_dir_link).expect("create top dir symlink");
        adapter
            .remove_dir_all(&top_dir_link)
            .expect("remove_dir_all should unlink top-level dir symlink");
        assert!(fs::symlink_metadata(&top_dir_link).is_err());
        assert_eq!(
            fs::read(&sentinel).expect("sentinel must survive"),
            b"KEEP_ME"
        );

        // 3. 目录树内部嵌套的目录符号链接同样仅解除链接本身，绝不递归外部目标。
        let tree = tmp.path().join("install_tree");
        fs::create_dir_all(tree.join("sub")).expect("create tree");
        fs::write(tree.join("sub/normal.txt"), b"bye").expect("write normal file");
        symlink(&external_dir, tree.join("sub/nested_link")).expect("create nested dir symlink");

        adapter
            .remove_dir_all(&tree)
            .expect("remove_dir_all should remove tree safely");
        assert!(fs::symlink_metadata(&tree).is_err());
        assert_eq!(
            fs::read(&sentinel).expect("sentinel must survive nested symlink removal"),
            b"KEEP_ME"
        );
    }

    #[cfg(unix)]
    #[test]
    fn create_shortcuts_replaces_symlink_desktop_and_isolated_lnk_without_following() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let tmp = TempDir::new().expect("create tempdir");
        let victim = tmp.path().join("victim_secret.txt");
        fs::write(&victim, b"ORIGINAL_SECRET").expect("write victim");
        fs::set_permissions(&victim, fs::Permissions::from_mode(0o600)).expect("chmod victim 0600");

        // 1. XDG 桌面集成模式：.desktop 被替换为符号链接时，probe 报 Drifted，覆写后替换为普通文件且绝不触碰目标内容或权限。
        let home = tmp.path().join("home");
        let desktop_dir = home.join("Desktop");
        fs::create_dir_all(&desktop_dir).expect("create desktop dir");

        let xdg_adapter = NativeSystemAdapter::with_state_dir(tmp.path().join("state_xdg"))
            .with_desktop_integration(true)
            .with_env_override("HOME", Some(home.to_string_lossy().into_owned()))
            .with_env_override("XDG_CONFIG_HOME", None)
            .with_env_override("PATH", Some(String::new()));

        let mut desktop_req = sample_shortcut_request();
        desktop_req.location = ShortcutLocation::Desktop;
        desktop_req.scope = InstallScope::PerUser;

        let expected_desktop = xdg_adapter.expected_shortcut_paths(&desktop_req)[0].clone();
        symlink(&victim, &expected_desktop).expect("plant symlink at .desktop");

        assert_eq!(
            xdg_adapter
                .probe_shortcut(&desktop_req)
                .expect("probe symlinked .desktop"),
            ProbeStatus::Drifted
        );
        let created = xdg_adapter
            .create_shortcuts(&desktop_req)
            .expect("overwrite symlinked .desktop safely");
        assert_eq!(created, vec![expected_desktop.clone()]);

        let desktop_meta = fs::symlink_metadata(&expected_desktop).expect("stat replaced .desktop");
        assert!(
            !desktop_meta.file_type().is_symlink() && desktop_meta.file_type().is_file(),
            ".desktop must be replaced with a regular file"
        );
        assert_eq!(desktop_meta.permissions().mode() & 0o777, 0o755);
        assert_eq!(
            xdg_adapter
                .probe_shortcut(&desktop_req)
                .expect("probe repaired .desktop"),
            ProbeStatus::Present
        );

        // 外部目标文件内容与 0600 权限均完全未被改动。
        assert_eq!(fs::read(&victim).expect("read victim"), b"ORIGINAL_SECRET");
        assert_eq!(
            fs::symlink_metadata(&victim)
                .expect("stat victim")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );

        // 2. 隔离态模式：.lnk 被替换为符号链接时，同样原子替换为普通文件且绝不触碰目标。
        let iso_adapter = NativeSystemAdapter::with_state_dir(tmp.path().join("state_iso"));
        let iso_req = sample_shortcut_request();
        let expected_lnk = iso_adapter.expected_shortcut_paths(&iso_req)[0].clone();
        fs::create_dir_all(expected_lnk.parent().expect("lnk parent")).expect("create lnk dir");
        symlink(&victim, &expected_lnk).expect("plant symlink at isolated .lnk");

        assert_eq!(
            iso_adapter
                .probe_shortcut(&iso_req)
                .expect("probe symlinked .lnk"),
            ProbeStatus::Drifted
        );
        iso_adapter
            .create_shortcuts(&iso_req)
            .expect("overwrite symlinked isolated .lnk safely");
        let lnk_meta = fs::symlink_metadata(&expected_lnk).expect("stat replaced .lnk");
        assert!(!lnk_meta.file_type().is_symlink() && lnk_meta.file_type().is_file());
        assert_eq!(
            iso_adapter
                .probe_shortcut(&iso_req)
                .expect("probe repaired .lnk"),
            ProbeStatus::Present
        );
        assert_eq!(
            fs::read(&victim).expect("read victim after iso"),
            b"ORIGINAL_SECRET"
        );
    }
}
