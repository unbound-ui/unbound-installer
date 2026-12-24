//! 核心抽象接缝定义：SystemAdapter、PayloadSource、ProgressSink 与 CancellationToken。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::budget::SizeScanReport;
use crate::error::{InstallerError, Result};
use crate::manifest::{
    InstallScope, InstallerManifest, RegistryHive, RegistryValue, ShortcutLocation,
};

/// 注册到 Windows 应用和功能（ARP）的条目信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArpEntry {
    /// 应用唯一标识符（用于注册表子键名）。
    pub app_id: String,
    /// 应用展示名称。
    pub display_name: String,
    /// 应用版本字符串。
    pub display_version: String,
    /// 发布者名称。
    pub publisher: String,
    /// 安装根目录。
    pub install_location: PathBuf,
    /// 交互式卸载命令。
    pub uninstall_string: String,
    /// 静默卸载命令。
    pub quiet_uninstall_string: Option<String>,
    /// 展示图标路径。
    pub display_icon: Option<PathBuf>,
    /// 官方主页 URL。
    pub url_info_about: Option<String>,
    /// 技术支持 URL。
    pub help_link: Option<String>,
    /// 估算安装体积（KB）。
    pub estimated_size_kb: u64,
    /// 安装作用域（决定写入 HKCU 还是 HKLM）。
    pub scope: InstallScope,
}

/// 创建快捷方式的请求参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutRequest {
    /// 所属应用唯一标识符（用于 Linux `.desktop` 确定性命名与 AUMID 派生）。
    pub app_id: String,
    /// 快捷方式名称。
    pub name: String,
    /// 目标可执行文件或文件路径。
    pub target: PathBuf,
    /// 启动参数。
    pub arguments: Option<String>,
    /// 工作目录。
    pub working_dir: PathBuf,
    /// 快捷方式描述。
    pub description: Option<String>,
    /// 可选图标路径。
    pub icon: Option<PathBuf>,
    /// 图标资源索引（Windows `.lnk` 的 `SetIconLocation` 索引，默认 `0`）。
    pub icon_index: i32,
    /// 可选 Windows `System.AppUserModel.ID`（AUMID）。
    pub app_user_model_id: Option<String>,
    /// Linux `.desktop` 菜单分类列表（`Categories=`）。
    pub categories: Vec<String>,
    /// Linux `.desktop` 窗口类匹配名（`StartupWMClass=`）。
    pub startup_wm_class: Option<String>,
    /// Linux `.desktop` 是否在终端中运行（`Terminal=`）。
    pub terminal: bool,
    /// 投放位置。
    pub location: ShortcutLocation,
    /// 安装作用域（决定用户桌面/开始菜单还是公用位置）。
    pub scope: InstallScope,
    /// 当 location 为 StartMenuProgramFolder 时使用的应用子目录名。
    pub program_folder: Option<String>,
}

/// 注册文件扩展名关联的请求参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileAssociationRequest {
    /// 文件扩展名（如 `.myapp`）。
    pub extension: String,
    /// Windows ProgID 标识符。
    pub prog_id: String,
    /// 文件类型描述。
    pub description: Option<String>,
    /// 打开文件的完整命令行。
    pub command: String,
    /// 可选图标路径。
    pub icon: Option<PathBuf>,
    /// 安装作用域。
    pub scope: InstallScope,
}

/// 外部命令执行结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    /// 进程退出码（若被信号终止则为 None）。
    pub exit_code: Option<i32>,
    /// 标准输出文本。
    pub stdout: String,
    /// 标准错误文本。
    pub stderr: String,
}

/// 维护模式对既有系统产物（快捷方式、文件关联等）执行只读状态探测的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProbeStatus {
    /// 产物已存在且关键目标/命令与当前声明一致。
    Present,
    /// 产物不存在或尚未注册。
    Missing,
    /// 产物存在但指向/命令已漂移或元数据无法识别。
    Drifted,
}

/// 操作系统副作用抽象接缝，隔离 Windows 平台实现与跨平台单元测试。
pub trait SystemAdapter: Send + Sync {
    /// 读取指定名称的环境变量。
    fn env_var(&self, name: &str) -> Option<String>;

    /// 查询指定路径所在卷的可用磁盘空间（字节）。
    fn available_disk_space(&self, path: &Path) -> Result<u64>;

    /// 检测当前进程是否具备管理员（提权）身份。
    fn is_elevated(&self) -> bool;

    /// 以提权方式重启当前安装程序并透传命令行参数。
    fn relaunch_elevated(&self, args: &[String]) -> Result<()>;

    /// 查询当前平台是否支持交互式弹窗提权（Windows 为 `true`，Unix 为 `false`）。
    fn supports_interactive_elevation(&self) -> bool {
        false
    }

    /// 以交互式提权且隐藏窗口的方式同步执行当前可执行文件，并等待其退出返回退出码。
    ///
    /// 若用户在 UAC 等提权弹窗中取消操作，应返回 `Err(InstallerError::ElevationCancelled)`。
    fn run_elevated_and_wait(&self, _args: &[String]) -> Result<u32> {
        Err(InstallerError::System {
            operation: "run_elevated_and_wait".to_owned(),
            detail: "interactive elevation is not supported on this platform".to_owned(),
        })
    }

    /// 检查给定路径是否为符号链接或 Windows 重解析点（目录联接 / Junction / Symlink）。
    ///
    /// 路径不存在时返回 `Ok(false)`，用于维护与清理操作前的防重解析点越界校验。
    fn is_symlink_or_reparse_point(&self, path: &Path) -> Result<bool> {
        match std::fs::symlink_metadata(path) {
            Ok(meta) => Ok(metadata_is_symlink_or_reparse_point(&meta)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(err.into()),
        }
    }

    /// 递归创建目录。
    fn create_dir_all(&self, path: &Path) -> Result<()>;

    /// 删除空目录。
    fn remove_dir(&self, path: &Path) -> Result<()>;

    /// 递归删除目录及其内容。
    fn remove_dir_all(&self, path: &Path) -> Result<()>;

    /// 检查路径是否存在。
    fn path_exists(&self, path: &Path) -> bool;

    /// 检查路径是否为目录。
    fn is_dir(&self, path: &Path) -> bool;

    /// 探测目标路径（或最近已存在祖先目录）是否可写；无法写入时返回 `Ok(false)`。
    fn is_path_writable(&self, path: &Path) -> Result<bool> {
        let mut probe = Some(path);
        while let Some(current) = probe {
            if self.path_exists(current) {
                if !self.is_dir(current) {
                    return Ok(false);
                }
                let probe_file =
                    current.join(format!(".unbound-write-probe-{}", std::process::id()));
                return match self.write_file(&probe_file, b"") {
                    Ok(()) => {
                        let _ = self.remove_file(&probe_file);
                        Ok(true)
                    }
                    Err(InstallerError::Io(ref err))
                        if err.kind() == std::io::ErrorKind::PermissionDenied =>
                    {
                        Ok(false)
                    }
                    Err(_) => Ok(false),
                };
            }
            probe = current.parent();
        }
        Ok(false)
    }

    /// 读取完整文件字节内容。
    fn read_file(&self, path: &Path) -> Result<Vec<u8>>;

    /// 写入完整文件字节内容（必要时覆盖已有文件）。
    fn write_file(&self, path: &Path, content: &[u8]) -> Result<()>;

    /// 复制文件。
    fn copy_file(&self, from: &Path, to: &Path) -> Result<()>;

    /// 复制源文件的前 `max_bytes` 字节到目标文件（用于截断 UPKG 载荷仅写入纯 Stub 卸载器）。
    fn copy_file_prefix(&self, from: &Path, to: &Path, max_bytes: u64) -> Result<()> {
        let bytes = self.read_file(from)?;
        let limit = usize::try_from(max_bytes)
            .unwrap_or(bytes.len())
            .min(bytes.len());
        self.write_file(to, &bytes[..limit])
    }

    /// 原子重命名或覆盖移动文件（常用于同目录临时文件原子替换目标文件）。
    fn rename_file(&self, from: &Path, to: &Path) -> Result<()> {
        self.copy_file(from, to)?;
        self.remove_file(from)
    }

    /// 删除单个文件。
    fn remove_file(&self, path: &Path) -> Result<()>;

    /// 返回当前运行的可执行文件路径（用于复制自包含卸载器）。
    fn current_executable(&self) -> Result<PathBuf>;

    /// 列出指定目录下的直接子项路径（不递归）；目录不存在时返回空列表。
    fn list_dir_entries(&self, dir: &Path) -> Result<Vec<PathBuf>> {
        let entries = match std::fs::read_dir(dir) {
            Ok(rd) => rd,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(err.into()),
        };
        let mut out = Vec::new();
        for entry_res in entries {
            let entry = entry_res?;
            out.push(entry.path());
        }
        Ok(out)
    }

    /// 读取注册表值，不存在时返回 `Ok(None)`。
    fn read_registry(
        &self,
        hive: RegistryHive,
        scope: InstallScope,
        subkey: &str,
        value_name: &str,
    ) -> Result<Option<RegistryValue>>;

    /// 写入注册表值。
    fn write_registry(
        &self,
        hive: RegistryHive,
        scope: InstallScope,
        subkey: &str,
        value_name: &str,
        value: &RegistryValue,
    ) -> Result<()>;

    /// 删除指定注册表值。
    fn delete_registry_value(
        &self,
        hive: RegistryHive,
        scope: InstallScope,
        subkey: &str,
        value_name: &str,
    ) -> Result<()>;

    /// 删除指定注册表子键。
    fn delete_registry_key(
        &self,
        hive: RegistryHive,
        scope: InstallScope,
        subkey: &str,
    ) -> Result<()>;

    /// 检查指定注册表子键是否存在（用于安装期记录实际新建的子键链）。
    fn registry_key_exists(
        &self,
        _hive: RegistryHive,
        _scope: InstallScope,
        _subkey: &str,
    ) -> Result<bool> {
        Ok(false)
    }

    /// 仅当指定注册表子键既无值也无子键时删除该键；返回是否实际执行了删除。
    fn delete_registry_key_if_empty(
        &self,
        _hive: RegistryHive,
        _scope: InstallScope,
        _subkey: &str,
    ) -> Result<bool> {
        Ok(false)
    }

    /// 注册 Windows 应用和功能（ARP）卸载入口。
    fn register_arp(&self, entry: &ArpEntry) -> Result<()>;

    /// 注销 Windows 应用和功能（ARP）卸载入口。
    fn unregister_arp(&self, app_id: &str, scope: InstallScope) -> Result<()>;

    /// 创建快捷方式并返回实际生成的快捷方式文件路径。
    fn create_shortcut(&self, req: &ShortcutRequest) -> Result<PathBuf>;

    /// 创建快捷方式并返回全部实际落盘路径（支持 Linux `PerMachine` 模板目录 + 发起用户桌面双落盘）。
    fn create_shortcuts(&self, req: &ShortcutRequest) -> Result<Vec<PathBuf>> {
        Ok(vec![self.create_shortcut(req)?])
    }

    /// 删除快捷方式文件。
    fn remove_shortcut(&self, path: &Path) -> Result<()>;

    /// 只读探测指定快捷方式在当前系统中的落地状态（存在且匹配 / 缺失 / 漂移）。
    fn probe_shortcut(&self, _req: &ShortcutRequest) -> Result<ProbeStatus> {
        Ok(ProbeStatus::Missing)
    }

    /// 返回指定快捷方式请求在当前平台上的预期落盘路径列表（用于收据缺失记录时兜底清理）。
    fn expected_shortcut_paths(&self, _req: &ShortcutRequest) -> Vec<PathBuf> {
        Vec::new()
    }

    /// 返回指定安装作用域下的平台开始菜单程序根目录列表（用于替代英文路径硬编码的空子目录回收与位置识别）。
    fn start_menu_roots(&self, scope: InstallScope) -> Vec<PathBuf> {
        let mut roots = Vec::new();
        match scope {
            InstallScope::PerUser => {
                if let Some(appdata) = self.env_var("APPDATA")
                    && !appdata.trim().is_empty()
                {
                    roots.push(
                        PathBuf::from(appdata)
                            .join("Microsoft")
                            .join("Windows")
                            .join("Start Menu")
                            .join("Programs"),
                    );
                }
                if let Some(xdg_data) = self.env_var("XDG_DATA_HOME")
                    && !xdg_data.trim().is_empty()
                {
                    roots.push(PathBuf::from(xdg_data).join("applications"));
                } else if let Some(home) = self.env_var("HOME")
                    && !home.trim().is_empty()
                {
                    roots.push(
                        PathBuf::from(home)
                            .join(".local")
                            .join("share")
                            .join("applications"),
                    );
                }
            }
            InstallScope::PerMachine => {
                if let Some(program_data) = self.env_var("PROGRAMDATA")
                    && !program_data.trim().is_empty()
                {
                    roots.push(
                        PathBuf::from(program_data)
                            .join("Microsoft")
                            .join("Windows")
                            .join("Start Menu")
                            .join("Programs"),
                    );
                }
                roots.push(PathBuf::from("/usr/share/applications"));
            }
        }
        roots
    }

    /// 返回指定安装作用域下的平台桌面根目录列表（用于从旧收据路径识别桌面快捷方式）。
    fn desktop_roots(&self, scope: InstallScope) -> Vec<PathBuf> {
        let mut roots = Vec::new();
        match scope {
            InstallScope::PerUser => {
                if let Some(profile) = self.env_var("USERPROFILE")
                    && !profile.trim().is_empty()
                {
                    roots.push(PathBuf::from(profile).join("Desktop"));
                }
                if let Some(home) = self.env_var("HOME")
                    && !home.trim().is_empty()
                {
                    roots.push(PathBuf::from(home).join("Desktop"));
                }
            }
            InstallScope::PerMachine => {
                if let Some(public_dir) = self.env_var("PUBLIC")
                    && !public_dir.trim().is_empty()
                {
                    roots.push(PathBuf::from(public_dir).join("Desktop"));
                }
                roots.push(PathBuf::from("/etc/skel/Desktop"));
            }
        }
        roots
    }

    /// 在快捷方式发生创建、更新或删除后刷新平台快捷方式与菜单数据库缓存（如 Linux `update-desktop-database`）。
    fn refresh_shortcut_cache(&self, _scope: InstallScope) -> Result<()> {
        Ok(())
    }

    /// 检测是否处于异账号 UAC 提权状态下的 `PerUser` 安装，若是则返回英文诊断告警（不伪造跨会话令牌）。
    fn check_cross_account_elevation_warning(&self, _scope: InstallScope) -> Option<String> {
        None
    }

    /// 将目录加入用户或系统 PATH，返回是否实际新增了该条目。
    fn add_to_path(&self, dir: &Path, scope: InstallScope) -> Result<bool>;

    /// 将目录从用户或系统 PATH 移除，返回是否实际移除了该条目。
    fn remove_from_path(&self, dir: &Path, scope: InstallScope) -> Result<bool>;

    /// 只读探测指定目录是否已登记在对应作用域的持久化 PATH 中。
    fn is_in_path(&self, _dir: &Path, _scope: InstallScope) -> Result<bool> {
        Ok(false)
    }

    /// 广播环境变量或 Shell 关联变更通知（如 Windows WM_SETTINGCHANGE）。
    fn broadcast_environment_change(&self) -> Result<()>;

    /// 注册文件扩展名关联。
    fn register_file_association(&self, req: &FileAssociationRequest) -> Result<()>;

    /// 注销文件扩展名关联。
    fn unregister_file_association(
        &self,
        extension: &str,
        prog_id: &str,
        scope: InstallScope,
    ) -> Result<()>;

    /// 只读探测指定文件扩展名关联在当前系统中的注册状态（存在且匹配 / 缺失 / 漂移）。
    fn probe_file_association(&self, _req: &FileAssociationRequest) -> Result<ProbeStatus> {
        Ok(ProbeStatus::Missing)
    }

    /// 检查给定进程名列表中当前正在运行的进程并返回命中列表。
    fn find_running_processes(&self, names: &[String]) -> Result<Vec<String>>;

    /// 尝试终止给定进程名列表中正在运行的目标进程（排除当前安装器自身），返回已终止进程名列表。
    fn terminate_processes(&self, names: &[String]) -> Result<Vec<String>> {
        let _ = names;
        Ok(Vec::new())
    }

    /// 当自包含卸载器因自身正在运行而无法当场删除时，安排进程退出后的延迟自删与空根目录清理。
    fn schedule_self_delete(&self, exe_path: &Path, install_dir: &Path) -> Result<()> {
        let _ = (exe_path, install_dir);
        Ok(())
    }

    /// 登记文件或目录在下次系统重启时删除（Windows 下为 `MOVEFILE_DELAY_UNTIL_REBOOT`）。
    ///
    /// 返回 `Ok(true)` 表示登记成功；非管理员权限遇 `ERROR_ACCESS_DENIED` 时返回 `Ok(false)`。
    fn schedule_delete_on_reboot(&self, path: &Path) -> Result<bool> {
        let _ = path;
        Ok(false)
    }

    /// 等待指定 PID 的进程退出（超时单位毫秒）；若进程已不存在则立即返回 `Ok(())`。
    fn wait_for_process_exit(&self, pid: u32, timeout_ms: u32) -> Result<()> {
        let _ = (pid, timeout_ms);
        Ok(())
    }

    /// 脱离当前进程拉起后台子进程（Windows 下不弹控制台窗口，供卸载接力与孤儿清理使用）。
    fn spawn_detached(&self, program: &Path, args: &[String], working_dir: &Path) -> Result<()> {
        let _ = (program, args, working_dir);
        Ok(())
    }

    /// 启动已安装的目标应用程序（Windows 经 Shell `"open"` 动词拉起以支持 `requireAdministrator` 自动 UAC 提权）。
    fn launch_application(&self, exe_path: &Path, working_dir: &Path) -> Result<()> {
        let _ = (exe_path, working_dir);
        Ok(())
    }

    /// 安排当前位于临时目录中的接力/孤儿卸载器进程在自身退出后彻底自删。
    fn schedule_orphan_self_cleanup(&self, exe_path: &Path) -> Result<()> {
        let _ = exe_path;
        Ok(())
    }

    /// 执行外部钩子命令并返回退出码与输出。
    fn run_command(
        &self,
        program: &str,
        args: &[String],
        working_dir: Option<&Path>,
    ) -> Result<CommandOutput>;

    /// 递归扫描指定目录或单个文件的磁盘占用，跳过 `exclude` 子树与符号链接/重解析点。
    ///
    /// 遇单条目 `PermissionDenied` 或 `NotFound` 时仅跳过并记录统计与警告，绝不因局部错误导致整份退化。
    fn scan_size_report(&self, path: &Path, exclude: &[PathBuf]) -> SizeScanReport {
        scan_fs_size_report(path, exclude)
    }

    /// 递归计算指定目录或单个文件的实际磁盘占用字节数；路径不存在时返回 `0`。
    fn dir_size_bytes(&self, path: &Path) -> Result<u64> {
        Ok(self.scan_size_report(path, &[]).bytes)
    }

    /// 递归计算指定目录或单个文件的实际磁盘占用字节数，跳过 `exclude` 中的子树（防止嵌套目录重复计费）。
    fn dir_size_bytes_excluding(&self, path: &Path, exclude: &[PathBuf]) -> Result<u64> {
        Ok(self.scan_size_report(path, exclude).bytes)
    }

    /// 查询操作系统应用注册表（如 Windows ARP）中记录的既有安装根目录。
    fn find_installed_location(
        &self,
        app_id: &str,
        scope: InstallScope,
    ) -> Result<Option<PathBuf>> {
        let subkey = format!("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\{app_id}");
        match self.read_registry(RegistryHive::AutoScope, scope, &subkey, "InstallLocation")? {
            Some(RegistryValue::String(val) | RegistryValue::ExpandString(val)) => {
                let trimmed = val.trim();
                if trimmed.is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(PathBuf::from(trimmed)))
                }
            }
            _ => Ok(None),
        }
    }

    /// 查询操作系统应用注册表（如 Windows ARP）中记录的 `DisplayVersion` 版本字符串。
    fn find_installed_version(&self, app_id: &str, scope: InstallScope) -> Result<Option<String>> {
        let subkey = format!("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\{app_id}");
        match self.read_registry(RegistryHive::AutoScope, scope, &subkey, "DisplayVersion")? {
            Some(RegistryValue::String(val) | RegistryValue::ExpandString(val)) => {
                let trimmed = val.trim();
                if trimmed.is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(trimmed.to_owned()))
                }
            }
            _ => Ok(None),
        }
    }

    /// 无进程执行地读取已安装可执行文件内嵌版本元数据（如 Windows PE `VS_VERSION_INFO`）。
    fn read_executable_version(&self, _exe_path: &Path) -> Result<Option<String>> {
        Ok(None)
    }

    /// 在清单显式声明 `version_probe_args` 时，以受控超时执行已安装可执行文件并捕获版本标准输出。
    fn probe_executable_cli_version(
        &self,
        _exe_path: &Path,
        _args: &[String],
        _timeout_ms: u64,
    ) -> Result<Option<String>> {
        Ok(None)
    }
}

/// 对路径字符串执行跨平台词法规范化：统一 `/` 分隔符、折叠冗余斜杠并消解 `.` 与 `..` 段，
/// 防止利用 `..` 或重复斜杠绕过安全根目录与子树包含判定。
pub(crate) fn normalize_lexical_path_str(raw: &str, lowercase: bool) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let replaced = trimmed.replace('\\', "/");
    let text = if lowercase {
        replaced.to_ascii_lowercase()
    } else {
        replaced
    };

    enum RootKind {
        None,
        Posix,
        DriveRooted(String),
        DriveRelative(String),
        Unc(String),
    }

    let (root, rest) = if let Some(after_unc) = text.strip_prefix("//") {
        // 三个及以上前导斜杠属于 POSIX 根目录（如 `///etc`），双斜杠后接主机名才视为 UNC 路径。
        if after_unc.starts_with('/') {
            (RootKind::Posix, after_unc)
        } else {
            let mut parts = after_unc.split('/').filter(|seg| !seg.is_empty());
            match (parts.next(), parts.next()) {
                (Some(server), Some(share)) => {
                    let prefix = format!("//{server}/{share}");
                    let server_pos = after_unc.find(server).unwrap_or(0);
                    let after_server = &after_unc[server_pos + server.len()..];
                    let trimmed_after_server = after_server.trim_start_matches('/');
                    let tail = trimmed_after_server.strip_prefix(share).unwrap_or("");
                    (RootKind::Unc(prefix), tail)
                }
                (Some(server), None) => (RootKind::Unc(format!("//{server}")), ""),
                _ => (RootKind::Posix, ""),
            }
        }
    } else if text.starts_with('/') {
        (RootKind::Posix, text.as_str())
    } else {
        let bytes = text.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            let drive = text[..2].to_owned();
            let after_drive = &text[2..];
            if after_drive.starts_with('/') {
                (RootKind::DriveRooted(drive), after_drive)
            } else {
                (RootKind::DriveRelative(drive), after_drive)
            }
        } else {
            (RootKind::None, text.as_str())
        }
    };

    let is_rooted = matches!(
        root,
        RootKind::Posix | RootKind::DriveRooted(_) | RootKind::Unc(_)
    );

    let mut stack: Vec<&str> = Vec::new();
    for seg in rest.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            if let Some(last) = stack.last()
                && *last != ".."
            {
                stack.pop();
            } else if !is_rooted {
                stack.push("..");
            }
        } else {
            stack.push(seg);
        }
    }

    match root {
        RootKind::Posix => {
            if stack.is_empty() {
                "/".to_owned()
            } else {
                format!("/{}", stack.join("/"))
            }
        }
        RootKind::DriveRooted(drive) => {
            if stack.is_empty() {
                drive
            } else {
                format!("{drive}/{}", stack.join("/"))
            }
        }
        RootKind::DriveRelative(drive) => {
            if stack.is_empty() {
                drive
            } else {
                format!("{drive}{}", stack.join("/"))
            }
        }
        RootKind::Unc(prefix) => {
            if stack.is_empty() {
                prefix
            } else {
                format!("{prefix}/{}", stack.join("/"))
            }
        }
        RootKind::None => stack.join("/"),
    }
}

/// 对 `Path` 执行跨平台词法规范化。
pub(crate) fn normalize_lexical_path(path: &Path, lowercase: bool) -> String {
    normalize_lexical_path_str(&path.to_string_lossy(), lowercase)
}

/// 判断候选路径是否位于任意排除子树之下（词法消解 `.` / `..` 并在 Windows 下忽略 ASCII 大小写与分隔符差异）。
#[must_use]
pub fn path_is_within(candidate: &Path, root: &Path) -> bool {
    let c = normalize_lexical_path(candidate, cfg!(windows));
    let r = normalize_lexical_path(root, cfg!(windows));
    if r.is_empty() {
        return false;
    }
    if r == "/" {
        return c == "/" || (c.starts_with('/') && !c.starts_with("//"));
    }
    c == r || c.starts_with(&format!("{r}/"))
}

/// 判断元数据是否代表符号链接或 Windows 目录联接（Junction / Reparse Point），用于防递归循环与防越界。
fn metadata_is_symlink_or_reparse_point(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        meta.file_type().is_symlink()
            || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

/// 默认基于本地文件系统的局部容错递归磁盘体积扫描实现（跳过符号链接与排除子树）。
#[must_use]
pub fn scan_fs_size_report(path: &Path, exclude: &[PathBuf]) -> SizeScanReport {
    let mut report = SizeScanReport::default();
    if exclude.iter().any(|ex| path_is_within(path, ex)) {
        return report;
    }

    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return report,
        Err(err) => {
            report.skipped_entries += 1;
            report.warnings.push(format!(
                "skipped '{}' while scanning size: {err}",
                path.display()
            ));
            return report;
        }
    };

    if metadata_is_symlink_or_reparse_point(&meta) {
        return report;
    }
    let file_type = meta.file_type();
    if file_type.is_file() {
        report.bytes = meta.len();
        return report;
    }
    if !file_type.is_dir() {
        return report;
    }

    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if exclude.iter().any(|ex| path_is_within(&dir, ex)) {
            continue;
        }
        let entries = match std::fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => {
                report.skipped_entries += 1;
                report.warnings.push(format!(
                    "skipped directory '{}' while scanning size: {err}",
                    dir.display()
                ));
                continue;
            }
        };
        for entry_res in entries {
            let entry = match entry_res {
                Ok(e) => e,
                Err(err) => {
                    report.skipped_entries += 1;
                    report.warnings.push(format!(
                        "skipped unreadable entry under '{}': {err}",
                        dir.display()
                    ));
                    continue;
                }
            };
            let entry_path = entry.path();
            if exclude.iter().any(|ex| path_is_within(&entry_path, ex)) {
                continue;
            }
            let entry_meta = match std::fs::symlink_metadata(&entry_path) {
                Ok(m) => m,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(err) => {
                    report.skipped_entries += 1;
                    report.warnings.push(format!(
                        "skipped '{}' while reading metadata: {err}",
                        entry_path.display()
                    ));
                    continue;
                }
            };
            if metadata_is_symlink_or_reparse_point(&entry_meta) {
                continue;
            }
            let ft = entry_meta.file_type();
            if ft.is_dir() {
                stack.push(entry_path);
            } else if ft.is_file() {
                report.bytes = report.bytes.saturating_add(entry_meta.len());
            }
        }
    }

    report
}

/// 文件解压进度回调类型别名。
pub type FileExtractCallback<'a> = dyn FnMut(&Path, u64) -> Result<()> + 'a;

/// 安装载荷读取与解包接缝，解耦 UPKG 归档格式与核心事务引擎。
pub trait PayloadSource: Send + Sync {
    /// 读取载荷内嵌的安装清单。
    fn manifest(&self) -> Result<InstallerManifest>;

    /// 校验整个载荷归档的完整性（如 SHA-256 校验和）。
    fn verify_integrity(&self) -> Result<()>;

    /// 按组件与前缀将文件解压到目标目录，并在每个文件写入后触发回调。
    fn extract_component(
        &self,
        component_id: &str,
        payload_prefix: &str,
        dest_dir: &Path,
        cancel: &CancellationToken,
        on_file: &mut FileExtractCallback<'_>,
    ) -> Result<Vec<PathBuf>>;

    /// 预览指定组件将要创建的相对文件路径与相对目录路径列表（从外到内有序）。
    ///
    /// 返回 `(relative_files, relative_dirs)`；默认实现返回空集合，供无需预扫描的测试桩复用。
    fn preview_component_entries(
        &self,
        _component_id: &str,
        _payload_prefix: &str,
    ) -> Result<(Vec<PathBuf>, Vec<PathBuf>)> {
        Ok((Vec::new(), Vec::new()))
    }

    /// 返回纯 Stub 卸载器二进制字节数（用于安装磁盘空间预检）；未知时返回 `None`。
    fn stub_size_bytes(&self) -> Option<u64> {
        None
    }
}

/// 安装引擎生命周期阶段枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InstallStage {
    /// 前置校验（权限、进程、磁盘空间）。
    Preflight,
    /// 载荷完整性校验。
    VerifyingPayload,
    /// 执行前置钩子。
    RunningPreHooks,
    /// 备份旧版本文件。
    BackingUp,
    /// 解压组件文件。
    Extracting,
    /// 创建快捷方式。
    CreatingShortcuts,
    /// 更新 PATH 环境变量。
    UpdatingPath,
    /// 注册文件关联。
    RegisteringFileAssociations,
    /// 写入注册表项。
    WritingRegistry,
    /// 注册卸载器与 ARP 入口。
    RegisteringUninstaller,
    /// 写入安装收据。
    WritingReceipt,
    /// 执行后置钩子。
    RunningPostHooks,
    /// 移除已有安装内容（卸载阶段）。
    Uninstalling,
    /// 出错或取消后的事务回滚阶段。
    RollingBack,
    /// 全部完成。
    Completed,
}

/// 单条安装进度上报事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallProgress {
    /// 当前阶段。
    pub stage: InstallStage,
    /// 总体完成百分比（0..=100）。
    pub percent: u8,
    /// 阶段简短英文消息。
    pub message: String,
    /// 可选附加明细（如当前文件路径）。
    pub detail: Option<String>,
    /// 已处理字节数（未知时为 `0`）。
    pub bytes_processed: u64,
    /// 预计总字节数（未知时为 `0`）。
    pub total_bytes: u64,
    /// 平滑实时处理速率（字节/秒；采样不足时为 `None`）。
    pub bytes_per_second: Option<u64>,
    /// 预计剩余时间（秒；无法估算时为 `None`）。
    pub eta_seconds: Option<u64>,
    /// 本次执行已耗时（毫秒）。
    pub elapsed_ms: u64,
    /// 当前阶段子进度百分比（0..=100；未知时为 `None`）。
    pub stage_percent: Option<u8>,
}

impl InstallProgress {
    /// 构造一条进度事件，百分比自动钳制在 0..=100；遥测字段默认为空或 `0` 以保持向后兼容。
    #[must_use]
    pub fn new(
        stage: InstallStage,
        percent: u8,
        message: impl Into<String>,
        detail: Option<String>,
    ) -> Self {
        Self {
            stage,
            percent: percent.min(100),
            message: message.into(),
            detail,
            bytes_processed: 0,
            total_bytes: 0,
            bytes_per_second: None,
            eta_seconds: None,
            elapsed_ms: 0,
            stage_percent: None,
        }
    }

    /// 设置已处理字节数与总字节数。
    #[must_use]
    pub const fn with_bytes(mut self, processed: u64, total: u64) -> Self {
        self.bytes_processed = processed;
        self.total_bytes = total;
        self
    }

    /// 设置平滑速率（字节/秒）与预计剩余秒数（ETA）。
    #[must_use]
    pub const fn with_rate_and_eta(
        mut self,
        bytes_per_second: Option<u64>,
        eta_seconds: Option<u64>,
    ) -> Self {
        self.bytes_per_second = bytes_per_second;
        self.eta_seconds = eta_seconds;
        self
    }

    /// 设置本次执行已耗时（毫秒）。
    #[must_use]
    pub const fn with_elapsed_ms(mut self, elapsed_ms: u64) -> Self {
        self.elapsed_ms = elapsed_ms;
        self
    }

    /// 设置当前阶段子进度百分比，自动钳制在 0..=100。
    #[must_use]
    pub fn with_stage_percent(mut self, stage_percent: u8) -> Self {
        self.stage_percent = Some(stage_percent.min(100));
        self
    }
}

/// 进度字节计数、整数千分比 EMA 平滑速率、已耗时与 ETA 计算器。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgressTelemetry {
    total_bytes: u64,
    bytes_processed: u64,
    elapsed_ms: u64,
    last_sample_ms: u64,
    last_sample_bytes: u64,
    smoothed_bps: Option<u64>,
    alpha_per_mille: u16,
}

impl ProgressTelemetry {
    /// 默认平滑系数（千分比 `300` 等价于 `0.3`）。
    pub const DEFAULT_ALPHA_PER_MILLE: u16 = 300;

    /// 创建进度遥测计算器，`total_bytes` 为 `0` 表示总大小未知。
    #[must_use]
    pub const fn new(total_bytes: u64) -> Self {
        Self {
            total_bytes,
            bytes_processed: 0,
            elapsed_ms: 0,
            last_sample_ms: 0,
            last_sample_bytes: 0,
            smoothed_bps: None,
            alpha_per_mille: Self::DEFAULT_ALPHA_PER_MILLE,
        }
    }

    /// 自定义 EMA 平滑系数（千分比，自动钳制到 `1..=1000`）。
    #[must_use]
    pub fn with_alpha_per_mille(mut self, alpha_per_mille: u16) -> Self {
        self.alpha_per_mille = alpha_per_mille.clamp(1, 1000);
        self
    }

    /// 更新总字节数（例如在解压开始前拿到更准确的估算值）。
    pub fn set_total_bytes(&mut self, total_bytes: u64) {
        self.total_bytes = total_bytes;
    }

    /// 追加一段已处理字节增量并按当前已耗时刷新速率。
    pub fn record_bytes(&mut self, delta_bytes: u64, elapsed_ms: u64) {
        let next_total = self.bytes_processed.saturating_add(delta_bytes);
        self.record_total_processed(next_total, elapsed_ms);
    }

    /// 以累计已处理字节数与当前已耗时刷新速率（同一毫秒内会累积到下次采样）。
    pub fn record_total_processed(&mut self, total_processed: u64, elapsed_ms: u64) {
        self.bytes_processed = total_processed;
        self.elapsed_ms = self.elapsed_ms.max(elapsed_ms);

        let delta_ms = self.elapsed_ms.saturating_sub(self.last_sample_ms);
        let delta_bytes = self.bytes_processed.saturating_sub(self.last_sample_bytes);
        if delta_ms > 0 && delta_bytes > 0 {
            let instant_bps =
                u64::try_from((u128::from(delta_bytes) * 1000) / u128::from(delta_ms))
                    .unwrap_or(u64::MAX);
            self.smoothed_bps = Some(match self.smoothed_bps {
                Some(prev) => {
                    let alpha = u128::from(self.alpha_per_mille);
                    let inv = 1000u128.saturating_sub(alpha);
                    u64::try_from((u128::from(instant_bps) * alpha + u128::from(prev) * inv) / 1000)
                        .unwrap_or(u64::MAX)
                }
                None => instant_bps,
            });
            self.last_sample_ms = self.elapsed_ms;
            self.last_sample_bytes = self.bytes_processed;
        }
    }

    /// 返回累计已处理字节数。
    #[must_use]
    pub const fn bytes_processed(&self) -> u64 {
        self.bytes_processed
    }

    /// 返回总字节数（未知时为 `0`）。
    #[must_use]
    pub const fn total_bytes(&self) -> u64 {
        self.total_bytes
    }

    /// 返回已耗时（毫秒）。
    #[must_use]
    pub const fn elapsed_ms(&self) -> u64 {
        self.elapsed_ms
    }

    /// 返回平滑实时速率（字节/秒）。
    #[must_use]
    pub const fn bytes_per_second(&self) -> Option<u64> {
        self.smoothed_bps
    }

    /// 返回按平滑速率计算的预计剩余秒数（向上取整）；已完成时返回 `Some(0)`，无法估算时返回 `None`。
    #[must_use]
    pub fn eta_seconds(&self) -> Option<u64> {
        if self.total_bytes == 0 {
            return None;
        }
        if self.bytes_processed >= self.total_bytes {
            return Some(0);
        }
        let bps = self.smoothed_bps?;
        if bps == 0 {
            return None;
        }
        let remaining = self.total_bytes.saturating_sub(self.bytes_processed);
        let eta = (u128::from(remaining) + u128::from(bps) - 1) / u128::from(bps);
        Some(u64::try_from(eta).unwrap_or(u64::MAX))
    }

    /// 返回基于字节比例的阶段子进度百分比（0..=100）；总字节未知时返回 `None`。
    #[must_use]
    pub fn stage_percent(&self) -> Option<u8> {
        if self.total_bytes == 0 {
            return None;
        }
        let clamped = self.bytes_processed.min(self.total_bytes);
        let pct = (u128::from(clamped) * 100) / u128::from(self.total_bytes);
        Some(u8::try_from(pct).unwrap_or(100))
    }

    /// 将当前遥测快照填充进 `InstallProgress`（若事件已自带 `stage_percent` 则保留原值）。
    #[must_use]
    pub fn enrich(&self, mut progress: InstallProgress) -> InstallProgress {
        progress.bytes_processed = self.bytes_processed;
        progress.total_bytes = self.total_bytes;
        progress.bytes_per_second = self.smoothed_bps;
        progress.eta_seconds = self.eta_seconds();
        progress.elapsed_ms = self.elapsed_ms;
        if progress.stage_percent.is_none() {
            progress.stage_percent = self.stage_percent();
        }
        progress
    }
}

/// 进度事件消费接缝。
pub trait ProgressSink: Send + Sync {
    /// 接收一条进度事件。
    fn on_progress(&self, event: InstallProgress);
}

/// 空进度接收器，丢弃所有事件（适用于静默无输出场景）。
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopProgressSink;

impl ProgressSink for NoopProgressSink {
    fn on_progress(&self, _event: InstallProgress) {}
}

/// 基于闭包的进度接收器适配器。
pub struct FnProgressSink<F>
where
    F: Fn(InstallProgress) + Send + Sync,
{
    callback: F,
}

impl<F> FnProgressSink<F>
where
    F: Fn(InstallProgress) + Send + Sync,
{
    /// 使用指定闭包创建进度接收器。
    #[must_use]
    pub fn new(callback: F) -> Self {
        Self { callback }
    }
}

impl<F> ProgressSink for FnProgressSink<F>
where
    F: Fn(InstallProgress) + Send + Sync,
{
    fn on_progress(&self, event: InstallProgress) {
        (self.callback)(event);
    }
}

/// 基于原子布尔值的协作式取消令牌，支持跨线程克隆共享。
#[derive(Debug, Clone, Default)]
pub struct CancellationToken {
    cancelled: Arc<AtomicBool>,
}

impl CancellationToken {
    /// 创建一个未取消的令牌。
    #[must_use]
    pub fn new() -> Self {
        Self {
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }

    /// 触发取消信号。
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    /// 查询当前是否已触发取消。
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    /// 检查取消状态；若已取消则返回 `Err(InstallerError::Cancelled)`。
    pub fn check(&self) -> Result<()> {
        if self.is_cancelled() {
            Err(InstallerError::Cancelled)
        } else {
            Ok(())
        }
    }
}
