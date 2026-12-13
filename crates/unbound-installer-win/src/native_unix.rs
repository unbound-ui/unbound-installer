//! 非 Windows 平台的本地文件系统系统适配器（`NativeSystemAdapter`）。
//!
//! 文件系统与外部命令直接操作真实本地环境，Windows 专属系统状态（注册表、ARP、PATH、
//! 快捷方式与文件关联）持久化在本地状态目录的 JSON 文件中，用于 Linux/macOS 端到端静默测试。

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{Read, Write};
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
            state_lock: Mutex::new(()),
        }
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
        self.elevated_override.unwrap_or_else(detect_unix_root)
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
        if self.desktop_integration {
            return create_xdg_desktop_entry(req);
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
        if self.desktop_integration {
            sync_unix_bin_symlinks(dir, scope, true)?;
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
            sync_unix_bin_symlinks(dir, scope, false)?;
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

    fn broadcast_environment_change(&self) -> Result<()> {
        if self.desktop_integration {
            refresh_xdg_desktop_database();
        }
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
        use std::process::Stdio;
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

/// 将快捷方式名称规范化为安全的文件名片段（用于 `.desktop` 文件名）。
fn sanitize_desktop_slug(name: &str) -> String {
    let mut slug = String::with_capacity(name.len());
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || ch == '.' {
            slug.push(ch.to_ascii_lowercase());
        } else if ch.is_whitespace() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let trimmed = slug.trim_matches('-');
    if trimmed.is_empty() {
        "application".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// 生成标准 Freedesktop `.desktop` 文件内容。
fn render_desktop_entry(req: &ShortcutRequest) -> String {
    let mut exec = format!("\"{}\"", req.target.display());
    if let Some(args) = &req.arguments
        && !args.trim().is_empty()
    {
        exec.push(' ');
        exec.push_str(args.trim());
    }

    let mut content = format!(
        "[Desktop Entry]\nVersion=1.0\nType=Application\nName={}\nExec={exec}\nPath={}\nTerminal=false\nStartupNotify=true\n",
        req.name,
        req.working_dir.display()
    );
    if let Some(desc) = &req.description
        && !desc.trim().is_empty()
    {
        content.push_str(&format!("Comment={}\n", desc.trim()));
    }
    if let Some(icon) = &req.icon {
        content.push_str(&format!("Icon={}\n", icon.display()));
    }
    content
}

/// 在真实 Linux 环境下创建 XDG `.desktop` 启动器条目。
fn create_xdg_desktop_entry(req: &ShortcutRequest) -> Result<PathBuf> {
    let (dir, mode) = match (req.location, req.scope) {
        (ShortcutLocation::Desktop, InstallScope::PerUser) => {
            let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_owned());
            (PathBuf::from(home).join("Desktop"), 0o755u32)
        }
        (ShortcutLocation::Desktop, InstallScope::PerMachine) => {
            (PathBuf::from("/etc/skel/Desktop"), 0o755u32)
        }
        (
            ShortcutLocation::StartMenu | ShortcutLocation::StartMenuProgramFolder,
            InstallScope::PerUser,
        ) => {
            let data_home = std::env::var("XDG_DATA_HOME")
                .ok()
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_owned());
                    PathBuf::from(home).join(".local").join("share")
                });
            (data_home.join("applications"), 0o644u32)
        }
        (
            ShortcutLocation::StartMenu | ShortcutLocation::StartMenuProgramFolder,
            InstallScope::PerMachine,
        ) => (PathBuf::from("/usr/share/applications"), 0o644u32),
    };

    fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{}.desktop", sanitize_desktop_slug(&req.name)));
    fs::write(&path, render_desktop_entry(req))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(mode))?;
    }

    Ok(path)
}

/// 解析当前作用域对应的用户/系统可执行软链目录（`~/.local/bin` 或 `/usr/local/bin`）。
fn resolve_unix_bin_dir(scope: InstallScope) -> PathBuf {
    match scope {
        InstallScope::PerUser => {
            let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_owned());
            PathBuf::from(home).join(".local").join("bin")
        }
        InstallScope::PerMachine => PathBuf::from("/usr/local/bin"),
    }
}

/// 在 `~/.local/bin` 或 `/usr/local/bin` 中为安装目录下的可执行文件同步创建或清理软链接。
fn sync_unix_bin_symlinks(dir: &Path, scope: InstallScope, create: bool) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let bin_dir = resolve_unix_bin_dir(scope);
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

/// 尝试静默调用 `update-desktop-database` 刷新 Linux 桌面启动器缓存。
fn refresh_xdg_desktop_database() {
    let data_home = std::env::var("XDG_DATA_HOME")
        .ok()
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_owned());
            PathBuf::from(home).join(".local").join("share")
        });
    let apps_dir = data_home.join("applications");
    if apps_dir.is_dir() {
        let _ = Command::new("update-desktop-database")
            .arg(&apps_dir)
            .output();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_desktop_entry_contains_standard_xdg_fields() {
        let req = ShortcutRequest {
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
            program_folder: None,
        };
        let content = render_desktop_entry(&req);
        assert!(content.contains("[Desktop Entry]"));
        assert!(content.contains("Name=Dunting"));
        assert!(content.contains("Exec=\"/home/user/.local/share/com.dunting.app/dunting\" %F"));
        assert!(content.contains("Icon=/home/user/.local/share/com.dunting.app/icons/dunting.png"));
        assert_eq!(sanitize_desktop_slug("Dunting App!"), "dunting-app");
    }
}
