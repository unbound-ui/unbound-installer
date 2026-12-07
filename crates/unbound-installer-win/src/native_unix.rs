//! 非 Windows 平台的本地文件系统系统适配器（`NativeSystemAdapter`）。
//!
//! 文件系统与外部命令直接操作真实本地环境，Windows 专属系统状态（注册表、ARP、PATH、
//! 快捷方式与文件关联）持久化在本地状态目录的 JSON 文件中，用于 Linux/macOS 端到端静默测试。

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use unbound_installer_core::{
    ArpEntry, CommandOutput, FileAssociationRequest, InstallScope, InstallerError, RegistryHive,
    RegistryValue, Result, ShortcutLocation, ShortcutRequest, SystemAdapter,
};

/// 非 Windows 平台默认回报的可用磁盘空间（100 GiB）。
const DEFAULT_UNIX_DISK_SPACE_BYTES: u64 = 100 * 1024 * 1024 * 1024;

/// 本地状态持久化文件名。
const STATE_FILENAME: &str = "state.json";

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
    arp_entries: BTreeMap<String, StoredArpEntry>,
    path_user: Vec<PathBuf>,
    path_machine: Vec<PathBuf>,
    file_associations: BTreeMap<String, StoredFileAssociation>,
    broadcast_count: usize,
}

/// 非 Windows 平台真实文件系统适配器，支持本地端到端安装、升级与卸载流程验证。
pub struct NativeSystemAdapter {
    state_dir: PathBuf,
    elevated: bool,
    available_disk_space: u64,
    state_lock: Mutex<()>,
}

impl Default for NativeSystemAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl NativeSystemAdapter {
    /// 使用用户默认状态目录构造本地适配器。
    #[must_use]
    pub fn new() -> Self {
        let state_dir = resolve_default_state_dir();
        Self::with_state_dir(state_dir)
    }

    /// 使用指定的状态目录构造本地适配器（便于测试隔离）。
    #[must_use]
    pub fn with_state_dir(state_dir: PathBuf) -> Self {
        Self {
            state_dir,
            elevated: false,
            available_disk_space: DEFAULT_UNIX_DISK_SPACE_BYTES,
            state_lock: Mutex::new(()),
        }
    }

    /// 配置模拟的管理员提权状态（链式构造）。
    #[must_use]
    pub fn with_elevated(mut self, elevated: bool) -> Self {
        self.elevated = elevated;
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

    /// 读取本地持久化状态文件；不存在时返回默认空状态。
    fn load_state(&self) -> Result<LocalSystemState> {
        let state_path = self.state_dir.join(STATE_FILENAME);
        if !state_path.exists() {
            return Ok(LocalSystemState::default());
        }
        let bytes = fs::read(&state_path)?;
        serde_json::from_slice(&bytes).map_err(|err| InstallerError::System {
            operation: "load_local_state".to_owned(),
            detail: format!("failed to parse {}: {err}", state_path.display()),
        })
    }

    /// 将本地系统集成状态原子写入状态目录。
    fn save_state(&self, state: &LocalSystemState) -> Result<()> {
        fs::create_dir_all(&self.state_dir)?;
        let state_path = self.state_dir.join(STATE_FILENAME);
        let bytes = serde_json::to_vec_pretty(state).map_err(|err| InstallerError::System {
            operation: "save_local_state".to_owned(),
            detail: format!("failed to serialize local state: {err}"),
        })?;
        fs::write(&state_path, bytes)?;
        Ok(())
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
        std::env::var(name).ok()
    }

    fn available_disk_space(&self, _path: &Path) -> Result<u64> {
        Ok(self.available_disk_space)
    }

    fn is_elevated(&self) -> bool {
        self.elevated
    }

    fn relaunch_elevated(&self, _args: &[String]) -> Result<()> {
        Err(InstallerError::System {
            operation: "relaunch_elevated".to_owned(),
            detail: "UAC elevation relaunch is only supported on Windows".to_owned(),
        })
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
        if path.exists() {
            fs::remove_dir_all(path)?;
        }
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
        self.with_state_mut(|state| {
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
            Ok(())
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
        fs::create_dir_all(&dir)?;
        let shortcut_path = dir.join(format!("{}.lnk", req.name));
        let descriptor = format!(
            "target={}\nworking_dir={}\narguments={}\n",
            req.target.display(),
            req.working_dir.display(),
            req.arguments.as_deref().unwrap_or("")
        );
        fs::write(&shortcut_path, descriptor)?;
        Ok(shortcut_path)
    }

    fn remove_shortcut(&self, path: &Path) -> Result<()> {
        if path.exists() {
            fs::remove_file(path)?;
        }
        Ok(())
    }

    fn add_to_path(&self, dir: &Path, scope: InstallScope) -> Result<bool> {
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

    fn find_running_processes(&self, _names: &[String]) -> Result<Vec<String>> {
        Ok(Vec::new())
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
