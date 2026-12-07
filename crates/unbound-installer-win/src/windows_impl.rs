//! Windows 平台原生系统集成适配器（`WindowsSystemAdapter`）。
//!
//! 通过官方 `windows` crate 直接调用 Win32 注册表、UAC、Shell 快捷方式（COM `IShellLinkW`）、
//! PATH 广播、文件关联通知与 ToolHelp 进程快照 API。

use std::ffi::c_void;
use std::fs;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use unbound_installer_core::{
    ArpEntry, CommandOutput, FileAssociationRequest, InstallScope, InstallerError, RegistryHive,
    RegistryValue, Result, ShortcutLocation, ShortcutRequest, SystemAdapter,
};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS,
    HANDLE, LPARAM, RPC_E_CHANGED_MODE, WIN32_ERROR, WPARAM,
};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize, IPersistFile,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE, KEY_WRITE, REG_DWORD,
    REG_EXPAND_SZ, REG_OPTION_NON_VOLATILE, REG_SZ, REG_VALUE_TYPE, RegCloseKey, RegCreateKeyExW,
    RegDeleteKeyW, RegDeleteTreeW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
    RegSetValueExW,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    TerminateProcess, WaitForSingleObject,
};
use windows::Win32::UI::Shell::{
    FOLDERID_CommonPrograms, FOLDERID_CommonStartMenu, FOLDERID_Desktop, FOLDERID_Programs,
    FOLDERID_PublicDesktop, FOLDERID_StartMenu, IShellLinkW, KF_FLAG_DEFAULT, SHCNE_ASSOCCHANGED,
    SHCNF_IDLIST, SHChangeNotify, SHGetKnownFolderPath, ShellExecuteW, ShellLink,
};
use windows::Win32::UI::WindowsAndMessaging::{
    HWND_BROADCAST, SMTO_ABORTIFHUNG, SW_SHOWNORMAL, SendMessageTimeoutW, WM_SETTINGCHANGE,
};
use windows::core::{Interface, PCWSTR, w};

/// 用户级环境变量注册表子键路径。
const USER_ENV_SUBKEY: &str = "Environment";

/// 系统级环境变量注册表子键路径。
const MACHINE_ENV_SUBKEY: &str = r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment";

/// ARP 卸载入口注册表根子键路径。
const ARP_UNINSTALL_ROOT: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";

/// Windows 文件关联注册表根子键路径。
const CLASSES_SUBKEY_ROOT: &str = r"Software\Classes";

/// `SendMessageTimeoutW` 广播环境变量变更时的单窗口超时时间（毫秒）。
const BROADCAST_TIMEOUT_MS: u32 = 5_000;

/// 注册表读取遇 `ERROR_MORE_DATA`（并发写入扩容）时的最大重试次数。
const MAX_REGISTRY_READ_RETRIES: usize = 8;

/// Windows 平台原生 [`SystemAdapter`] 实现，直接集成真实 Win32 API。
#[derive(Debug, Default, Clone, Copy)]
pub struct WindowsSystemAdapter;

impl WindowsSystemAdapter {
    /// 构造一个新的 Windows 原生系统适配器实例。
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

/// Win32 `HANDLE` 的 RAII 守卫，离开作用域时自动关闭句柄。
struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` 是本结构体独占持有的有效 Win32 内核句柄，且仅在 Drop 中关闭一次。
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

/// Win32 注册表 `HKEY` 的 RAII 守卫，离开作用域时自动关闭键句柄。
struct OwnedHkey(HKEY);

impl Drop for OwnedHkey {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` 是通过 RegOpenKeyExW/RegCreateKeyExW 打开并由本结构体独占持有的有效句柄。
            let _ = unsafe { RegCloseKey(self.0) };
        }
    }
}

/// 当前线程 COM 套间初始化守卫，确保配对调用 `CoUninitialize`。
struct ComGuard {
    should_uninitialize: bool,
}

impl ComGuard {
    /// 以 STA 模式初始化当前线程 COM；若线程已用其他模型初始化则安全复用且不反初始化。
    fn initialize() -> Result<Self> {
        // SAFETY: 传入空保留指针与标准 STA 标志，满足 CoInitializeEx 调用契约。
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if hr.is_ok() {
            Ok(Self {
                should_uninitialize: true,
            })
        } else if hr == RPC_E_CHANGED_MODE {
            Ok(Self {
                should_uninitialize: false,
            })
        } else {
            Err(sys_err(
                "com_initialize",
                format!("CoInitializeEx failed: {}", windows::core::Error::from(hr)),
            ))
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninitialize {
            // SAFETY: 仅在当前守卫成功执行 CoInitializeEx 时配对调用一次 CoUninitialize。
            unsafe { CoUninitialize() };
        }
    }
}

impl SystemAdapter for WindowsSystemAdapter {
    fn env_var(&self, name: &str) -> Option<String> {
        std::env::var(name).ok()
    }

    fn available_disk_space(&self, path: &Path) -> Result<u64> {
        let probe = find_existing_ancestor(path);
        let wide = path_to_wide_null(&probe);
        let mut free_bytes: u64 = 0;

        // SAFETY: `wide` 是以 NUL 结尾的有效 UTF-16 路径指针，`free_bytes` 指向有效可写内存。
        unsafe { GetDiskFreeSpaceExW(PCWSTR(wide.as_ptr()), Some(&mut free_bytes), None, None) }
            .map_err(|err| {
                sys_err(
                    "available_disk_space",
                    format!(
                        "GetDiskFreeSpaceExW failed for '{}': {err}",
                        probe.display()
                    ),
                )
            })?;

        Ok(free_bytes)
    }

    fn is_elevated(&self) -> bool {
        let mut raw_token = HANDLE::default();
        // SAFETY: `GetCurrentProcess` 返回伪句柄无需关闭，`raw_token` 为有效输出指针。
        let open_res =
            unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw_token) };
        if open_res.is_err() {
            return false;
        }
        let token = OwnedHandle(raw_token);

        let mut elevation = TOKEN_ELEVATION::default();
        let mut return_len: u32 = 0;
        let expected_size = u32::try_from(size_of::<TOKEN_ELEVATION>()).unwrap_or(0);

        // SAFETY: `token.0` 为有效访问令牌，`elevation` 缓冲区长度与 `expected_size` 精确匹配。
        let query_res = unsafe {
            GetTokenInformation(
                token.0,
                TokenElevation,
                Some((&mut elevation as *mut TOKEN_ELEVATION).cast::<c_void>()),
                expected_size,
                &mut return_len,
            )
        };

        query_res.is_ok() && elevation.TokenIsElevated != 0
    }

    fn relaunch_elevated(&self, args: &[String]) -> Result<()> {
        let exe = self.current_executable()?;
        let exe_wide = path_to_wide_null(&exe);
        let params = crate::format_windows_command_args(args);
        let params_wide = to_wide_null(&params);

        // SAFETY: 所有 PCWSTR 参数均以 NUL 结尾且在 ShellExecuteW 调用期间保持存活。
        let instance = unsafe {
            ShellExecuteW(
                None,
                w!("runas"),
                PCWSTR(exe_wide.as_ptr()),
                PCWSTR(params_wide.as_ptr()),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };

        // Win32 约定：ShellExecuteW 返回值大于 32 表示成功启动提权进程。
        let code = instance.0 as isize;
        if code <= 32 {
            return Err(sys_err(
                "relaunch_elevated",
                format!("ShellExecuteW('runas') failed with code {code}"),
            ));
        }
        Ok(())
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
        let root = resolve_hkey(hive, scope);
        let subkey_wide = to_wide_null(subkey);
        let mut raw_key = HKEY::default();

        // SAFETY: `subkey_wide` 以 NUL 结尾，`raw_key` 指向有效可写 HKEY 槽位。
        let open_err = unsafe {
            RegOpenKeyExW(
                root,
                PCWSTR(subkey_wide.as_ptr()),
                Some(0),
                KEY_READ,
                &mut raw_key,
            )
        };
        if is_not_found(open_err) {
            return Ok(None);
        }
        check_win32("read_registry", open_err)?;
        let key = OwnedHkey(raw_key);

        let value_wide = to_wide_null(value_name);
        let mut reg_type = REG_VALUE_TYPE(0);
        let mut byte_len: u32 = 0;

        // SAFETY: 首次查询仅获取值类型与所需缓冲区字节数，不写入数据指针。
        let size_err = unsafe {
            RegQueryValueExW(
                key.0,
                PCWSTR(value_wide.as_ptr()),
                None,
                Some(&mut reg_type),
                None,
                Some(&mut byte_len),
            )
        };
        if is_not_found(size_err) {
            return Ok(None);
        }
        check_win32("read_registry", size_err)?;

        let mut buffer = Vec::new();
        let mut completed = false;
        for _ in 0..MAX_REGISTRY_READ_RETRIES {
            buffer.resize(usize::try_from(byte_len).unwrap_or(0), 0);
            // SAFETY: `buffer` 容量已按最新 `byte_len` 精确分配，满足 RegQueryValueExW 写入契约。
            let read_err = unsafe {
                RegQueryValueExW(
                    key.0,
                    PCWSTR(value_wide.as_ptr()),
                    None,
                    Some(&mut reg_type),
                    Some(buffer.as_mut_ptr()),
                    Some(&mut byte_len),
                )
            };
            if read_err == ERROR_MORE_DATA {
                continue;
            }
            if is_not_found(read_err) {
                return Ok(None);
            }
            check_win32("read_registry", read_err)?;
            completed = true;
            break;
        }
        if !completed {
            check_win32("read_registry", ERROR_MORE_DATA)?;
        }
        buffer.truncate(usize::try_from(byte_len).unwrap_or(buffer.len()));

        let parsed = match reg_type {
            REG_SZ => RegistryValue::String(decode_utf16_bytes(&buffer)),
            REG_EXPAND_SZ => RegistryValue::ExpandString(decode_utf16_bytes(&buffer)),
            REG_DWORD => {
                if buffer.len() < 4 {
                    return Err(sys_err(
                        "read_registry",
                        format!("invalid REG_DWORD byte length: {}", buffer.len()),
                    ));
                }
                let raw = u32::from_le_bytes([buffer[0], buffer[1], buffer[2], buffer[3]]);
                RegistryValue::Dword(raw)
            }
            other => {
                return Err(sys_err(
                    "read_registry",
                    format!("unsupported registry value type {}", other.0),
                ));
            }
        };

        Ok(Some(parsed))
    }

    fn write_registry(
        &self,
        hive: RegistryHive,
        scope: InstallScope,
        subkey: &str,
        value_name: &str,
        value: &RegistryValue,
    ) -> Result<()> {
        let root = resolve_hkey(hive, scope);
        let subkey_wide = to_wide_null(subkey);
        let mut raw_key = HKEY::default();

        // SAFETY: `subkey_wide` 以 NUL 结尾，`raw_key` 为有效输出指针。
        let create_err = unsafe {
            RegCreateKeyExW(
                root,
                PCWSTR(subkey_wide.as_ptr()),
                Some(0),
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                None,
                &mut raw_key,
                None,
            )
        };
        check_win32("write_registry", create_err)?;
        let key = OwnedHkey(raw_key);

        let value_wide = to_wide_null(value_name);
        let (reg_type, bytes): (REG_VALUE_TYPE, Vec<u8>) = match value {
            RegistryValue::String(s) => (REG_SZ, encode_utf16_bytes(s)),
            RegistryValue::ExpandString(s) => (REG_EXPAND_SZ, encode_utf16_bytes(s)),
            RegistryValue::Dword(v) => (REG_DWORD, v.to_le_bytes().to_vec()),
        };

        // SAFETY: `key.0` 为有效可写键，`value_wide` 以 NUL 结尾，`bytes` 切片在调用期间有效。
        let set_err = unsafe {
            RegSetValueExW(
                key.0,
                PCWSTR(value_wide.as_ptr()),
                Some(0),
                reg_type,
                Some(&bytes),
            )
        };
        check_win32("write_registry", set_err)
    }

    fn delete_registry_value(
        &self,
        hive: RegistryHive,
        scope: InstallScope,
        subkey: &str,
        value_name: &str,
    ) -> Result<()> {
        let root = resolve_hkey(hive, scope);
        let subkey_wide = to_wide_null(subkey);
        let mut raw_key = HKEY::default();

        // SAFETY: `subkey_wide` 以 NUL 结尾，`raw_key` 为有效输出指针。
        let open_err = unsafe {
            RegOpenKeyExW(
                root,
                PCWSTR(subkey_wide.as_ptr()),
                Some(0),
                KEY_SET_VALUE,
                &mut raw_key,
            )
        };
        if is_not_found(open_err) {
            return Ok(());
        }
        check_win32("delete_registry_value", open_err)?;
        let key = OwnedHkey(raw_key);

        let value_wide = to_wide_null(value_name);
        // SAFETY: `key.0` 为有效键句柄，`value_wide` 以 NUL 结尾。
        let del_err = unsafe { RegDeleteValueW(key.0, PCWSTR(value_wide.as_ptr())) };
        if is_not_found(del_err) {
            return Ok(());
        }
        check_win32("delete_registry_value", del_err)
    }

    fn delete_registry_key(
        &self,
        hive: RegistryHive,
        scope: InstallScope,
        subkey: &str,
    ) -> Result<()> {
        let root = resolve_hkey(hive, scope);
        let subkey_wide = to_wide_null(subkey);

        // SAFETY: `root` 为预定义有效根键，`subkey_wide` 以 NUL 结尾。
        let del_err = unsafe { RegDeleteTreeW(root, PCWSTR(subkey_wide.as_ptr())) };
        if is_not_found(del_err) {
            return Ok(());
        }
        check_win32("delete_registry_key", del_err)
    }

    fn register_arp(&self, entry: &ArpEntry) -> Result<()> {
        let subkey = format!(r"{ARP_UNINSTALL_ROOT}\{}", entry.app_id);
        let hive = RegistryHive::AutoScope;
        let scope = entry.scope;

        self.write_registry(
            hive,
            scope,
            &subkey,
            "DisplayName",
            &RegistryValue::String(entry.display_name.clone()),
        )?;
        self.write_registry(
            hive,
            scope,
            &subkey,
            "DisplayVersion",
            &RegistryValue::String(entry.display_version.clone()),
        )?;
        self.write_registry(
            hive,
            scope,
            &subkey,
            "Publisher",
            &RegistryValue::String(entry.publisher.clone()),
        )?;
        self.write_registry(
            hive,
            scope,
            &subkey,
            "InstallLocation",
            &RegistryValue::String(entry.install_location.to_string_lossy().into_owned()),
        )?;
        self.write_registry(
            hive,
            scope,
            &subkey,
            "UninstallString",
            &RegistryValue::String(entry.uninstall_string.clone()),
        )?;

        if let Some(quiet) = &entry.quiet_uninstall_string {
            self.write_registry(
                hive,
                scope,
                &subkey,
                "QuietUninstallString",
                &RegistryValue::String(quiet.clone()),
            )?;
        }
        if let Some(icon) = &entry.display_icon {
            self.write_registry(
                hive,
                scope,
                &subkey,
                "DisplayIcon",
                &RegistryValue::String(icon.to_string_lossy().into_owned()),
            )?;
        }
        if let Some(url) = &entry.url_info_about {
            self.write_registry(
                hive,
                scope,
                &subkey,
                "URLInfoAbout",
                &RegistryValue::String(url.clone()),
            )?;
        }
        if let Some(help) = &entry.help_link {
            self.write_registry(
                hive,
                scope,
                &subkey,
                "HelpLink",
                &RegistryValue::String(help.clone()),
            )?;
        }

        let estimated_kb = u32::try_from(entry.estimated_size_kb).unwrap_or(u32::MAX);
        self.write_registry(
            hive,
            scope,
            &subkey,
            "EstimatedSize",
            &RegistryValue::Dword(estimated_kb),
        )?;
        self.write_registry(hive, scope, &subkey, "NoModify", &RegistryValue::Dword(1))?;
        self.write_registry(hive, scope, &subkey, "NoRepair", &RegistryValue::Dword(1))?;

        Ok(())
    }

    fn unregister_arp(&self, app_id: &str, scope: InstallScope) -> Result<()> {
        let subkey = format!(r"{ARP_UNINSTALL_ROOT}\{app_id}");
        self.delete_registry_key(RegistryHive::AutoScope, scope, &subkey)
    }

    fn create_shortcut(&self, req: &ShortcutRequest) -> Result<PathBuf> {
        let _com = ComGuard::initialize()?;

        let mut dir = resolve_known_folder(req.location, req.scope)?;
        if req.location == ShortcutLocation::StartMenuProgramFolder
            && let Some(folder) = &req.program_folder
        {
            dir.push(folder);
        }
        fs::create_dir_all(&dir)?;

        let lnk_path = dir.join(format!("{}.lnk", req.name));
        let target_wide = path_to_wide_null(&req.target);
        let working_dir_wide = path_to_wide_null(&req.working_dir);
        let lnk_wide = path_to_wide_null(&lnk_path);

        // SAFETY: 当前线程已完成 COM 初始化，CLSID_ShellLink 为系统内置进程内组件。
        let shell_link: IShellLinkW =
            unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }.map_err(|err| {
                sys_err(
                    "create_shortcut",
                    format!("CoCreateInstance(ShellLink) failed: {err}"),
                )
            })?;

        // SAFETY: 所有传给 IShellLinkW 的 PCWSTR 均以 NUL 结尾且在调用期间保持存活。
        unsafe {
            shell_link
                .SetPath(PCWSTR(target_wide.as_ptr()))
                .map_err(|err| sys_err("create_shortcut", format!("SetPath failed: {err}")))?;
            shell_link
                .SetWorkingDirectory(PCWSTR(working_dir_wide.as_ptr()))
                .map_err(|err| {
                    sys_err(
                        "create_shortcut",
                        format!("SetWorkingDirectory failed: {err}"),
                    )
                })?;

            if let Some(args) = &req.arguments {
                let args_wide = to_wide_null(args);
                shell_link
                    .SetArguments(PCWSTR(args_wide.as_ptr()))
                    .map_err(|err| {
                        sys_err("create_shortcut", format!("SetArguments failed: {err}"))
                    })?;
            }
            if let Some(desc) = &req.description {
                let desc_wide = to_wide_null(desc);
                shell_link
                    .SetDescription(PCWSTR(desc_wide.as_ptr()))
                    .map_err(|err| {
                        sys_err("create_shortcut", format!("SetDescription failed: {err}"))
                    })?;
            }
            if let Some(icon) = &req.icon {
                let icon_wide = path_to_wide_null(icon);
                shell_link
                    .SetIconLocation(PCWSTR(icon_wide.as_ptr()), 0)
                    .map_err(|err| {
                        sys_err("create_shortcut", format!("SetIconLocation failed: {err}"))
                    })?;
            }
        }

        let persist_file: IPersistFile = shell_link.cast().map_err(|err| {
            sys_err(
                "create_shortcut",
                format!("QueryInterface(IPersistFile) failed: {err}"),
            )
        })?;

        // SAFETY: `lnk_wide` 为以 NUL 结尾的有效目标文件路径。
        unsafe { persist_file.Save(PCWSTR(lnk_wide.as_ptr()), true) }.map_err(|err| {
            sys_err(
                "create_shortcut",
                format!(
                    "IPersistFile::Save failed for '{}': {err}",
                    lnk_path.display()
                ),
            )
        })?;

        Ok(lnk_path)
    }

    fn remove_shortcut(&self, path: &Path) -> Result<()> {
        if path.exists() {
            fs::remove_file(path)?;
        }
        Ok(())
    }

    fn add_to_path(&self, dir: &Path, scope: InstallScope) -> Result<bool> {
        let (hive, subkey) = path_registry_location(scope);
        let existing_raw = match self.read_registry(hive, scope, subkey, "Path")? {
            Some(RegistryValue::String(s) | RegistryValue::ExpandString(s)) => s,
            _ => String::new(),
        };

        let target = dir.to_string_lossy().into_owned();
        let target_norm = normalize_path_segment(&target);
        let mut entries: Vec<String> = existing_raw
            .split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .collect();

        if entries
            .iter()
            .any(|item| normalize_path_segment(item).eq_ignore_ascii_case(&target_norm))
        {
            return Ok(false);
        }

        entries.push(target);
        let updated = entries.join(";");
        self.write_registry(
            hive,
            scope,
            subkey,
            "Path",
            &RegistryValue::ExpandString(updated),
        )?;
        Ok(true)
    }

    fn remove_from_path(&self, dir: &Path, scope: InstallScope) -> Result<bool> {
        let (hive, subkey) = path_registry_location(scope);
        let existing_raw = match self.read_registry(hive, scope, subkey, "Path")? {
            Some(RegistryValue::String(s) | RegistryValue::ExpandString(s)) => s,
            _ => return Ok(false),
        };

        let target_norm = normalize_path_segment(&dir.to_string_lossy());
        let entries: Vec<String> = existing_raw
            .split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .collect();
        let original_len = entries.len();
        let filtered: Vec<String> = entries
            .into_iter()
            .filter(|item| !normalize_path_segment(item).eq_ignore_ascii_case(&target_norm))
            .collect();

        if filtered.len() == original_len {
            return Ok(false);
        }

        let updated = filtered.join(";");
        self.write_registry(
            hive,
            scope,
            subkey,
            "Path",
            &RegistryValue::ExpandString(updated),
        )?;
        Ok(true)
    }

    fn broadcast_environment_change(&self) -> Result<()> {
        let env_wide = to_wide_null("Environment");
        // SAFETY: `env_wide` 是以 NUL 结尾的 UTF-16 常量字符串指针，在同步超时调用期间持续有效。
        let _ = unsafe {
            SendMessageTimeoutW(
                HWND_BROADCAST,
                WM_SETTINGCHANGE,
                WPARAM(0),
                LPARAM(env_wide.as_ptr() as isize),
                SMTO_ABORTIFHUNG,
                BROADCAST_TIMEOUT_MS,
                None,
            )
        };
        Ok(())
    }

    fn register_file_association(&self, req: &FileAssociationRequest) -> Result<()> {
        let hive = RegistryHive::AutoScope;
        let scope = req.scope;
        let ext_subkey = format!(r"{CLASSES_SUBKEY_ROOT}\{}", req.extension);
        let prog_subkey = format!(r"{CLASSES_SUBKEY_ROOT}\{}", req.prog_id);
        let cmd_subkey = format!(r"{prog_subkey}\shell\open\command");

        self.write_registry(
            hive,
            scope,
            &ext_subkey,
            "",
            &RegistryValue::String(req.prog_id.clone()),
        )?;

        if let Some(desc) = &req.description {
            self.write_registry(
                hive,
                scope,
                &prog_subkey,
                "",
                &RegistryValue::String(desc.clone()),
            )?;
        }

        if let Some(icon) = &req.icon {
            let icon_subkey = format!(r"{prog_subkey}\DefaultIcon");
            self.write_registry(
                hive,
                scope,
                &icon_subkey,
                "",
                &RegistryValue::String(icon.to_string_lossy().into_owned()),
            )?;
        }

        self.write_registry(
            hive,
            scope,
            &cmd_subkey,
            "",
            &RegistryValue::String(req.command.clone()),
        )?;

        // SAFETY: 传入标准 SHCNE_ASSOCCHANGED 与空项目指针以通知资源管理器刷新文件关联。
        unsafe {
            SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None);
        }
        Ok(())
    }

    fn unregister_file_association(
        &self,
        extension: &str,
        prog_id: &str,
        scope: InstallScope,
    ) -> Result<()> {
        let hive = RegistryHive::AutoScope;
        let ext_subkey = format!(r"{CLASSES_SUBKEY_ROOT}\{extension}");
        let prog_subkey = format!(r"{CLASSES_SUBKEY_ROOT}\{prog_id}");

        if let Some(RegistryValue::String(current_prog_id)) =
            self.read_registry(hive, scope, &ext_subkey, "")?
            && current_prog_id == prog_id
        {
            // 仅删除扩展名主键的默认值并尝试删除空主键，避免误删其他程序的 OpenWithProgids 子键。
            self.delete_registry_value(hive, scope, &ext_subkey, "")?;
            let root = resolve_hkey(hive, scope);
            let ext_wide = to_wide_null(&ext_subkey);
            // SAFETY: `root` 为预定义有效根键，`ext_wide` 以 NUL 结尾；主键非空时忽略删除错误。
            let _ = unsafe { RegDeleteKeyW(root, PCWSTR(ext_wide.as_ptr())) };
        }

        self.delete_registry_key(hive, scope, &prog_subkey)?;

        // SAFETY: 通知 Shell 刷新已注销的文件关联缓存。
        unsafe {
            SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None);
        }
        Ok(())
    }

    fn find_running_processes(&self, names: &[String]) -> Result<Vec<String>> {
        if names.is_empty() {
            return Ok(Vec::new());
        }

        // SAFETY: 传入标准快照标志 TH32CS_SNAPPROCESS 与进程 ID 0 获取全系统进程列表。
        let raw_snapshot =
            unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }.map_err(|err| {
                sys_err(
                    "find_running_processes",
                    format!("CreateToolhelp32Snapshot failed: {err}"),
                )
            })?;
        let snapshot = OwnedHandle(raw_snapshot);

        let mut entry = PROCESSENTRY32W {
            dwSize: u32::try_from(size_of::<PROCESSENTRY32W>()).unwrap_or(0),
            ..Default::default()
        };

        let mut matched: Vec<String> = Vec::new();

        // SAFETY: `snapshot.0` 为有效快照句柄，`entry.dwSize` 已设置为结构体精确字节大小。
        let mut has_entry = unsafe { Process32FirstW(snapshot.0, &mut entry) }.is_ok();
        while has_entry {
            let nul_pos = entry
                .szExeFile
                .iter()
                .position(|&ch| ch == 0)
                .unwrap_or(entry.szExeFile.len());
            let exe_name = String::from_utf16_lossy(&entry.szExeFile[..nul_pos]);

            for target in names {
                if exe_name.eq_ignore_ascii_case(target)
                    && !matched.iter().any(|item| item.eq_ignore_ascii_case(target))
                {
                    matched.push(target.clone());
                }
            }

            // SAFETY: 沿用同一有效快照句柄与已初始化的 PROCESSENTRY32W 遍历下一条进程记录。
            has_entry = unsafe { Process32NextW(snapshot.0, &mut entry) }.is_ok();
        }

        Ok(matched)
    }

    fn terminate_processes(&self, names: &[String]) -> Result<Vec<String>> {
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let self_pid = std::process::id();

        // SAFETY: 使用标准快照标志枚举当前系统进程并按名终止目标进程（跳过自身 PID）。
        let raw_snapshot =
            unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }.map_err(|err| {
                sys_err(
                    "terminate_processes",
                    format!("CreateToolhelp32Snapshot failed: {err}"),
                )
            })?;
        let snapshot = OwnedHandle(raw_snapshot);

        let mut entry = PROCESSENTRY32W {
            dwSize: u32::try_from(size_of::<PROCESSENTRY32W>()).unwrap_or(0),
            ..Default::default()
        };
        let mut terminated: Vec<String> = Vec::new();
        let mut has_entry = unsafe { Process32FirstW(snapshot.0, &mut entry) }.is_ok();
        while has_entry {
            if entry.th32ProcessID != self_pid {
                let nul_pos = entry
                    .szExeFile
                    .iter()
                    .position(|&ch| ch == 0)
                    .unwrap_or(entry.szExeFile.len());
                let exe_name = String::from_utf16_lossy(&entry.szExeFile[..nul_pos]);
                if let Some(target) = names.iter().find(|t| exe_name.eq_ignore_ascii_case(t)) {
                    // SAFETY: 对非当前进程的命中 PID 申请终止与等待句柄并优雅等待文件锁释放。
                    if let Ok(proc_raw) = unsafe {
                        OpenProcess(
                            PROCESS_TERMINATE | PROCESS_SYNCHRONIZE,
                            false,
                            entry.th32ProcessID,
                        )
                    } {
                        let proc_handle = OwnedHandle(proc_raw);
                        if unsafe { TerminateProcess(proc_handle.0, 0) }.is_ok() {
                            let _ = unsafe { WaitForSingleObject(proc_handle.0, 5_000) };
                            if !terminated
                                .iter()
                                .any(|item| item.eq_ignore_ascii_case(target))
                            {
                                terminated.push(target.clone());
                            }
                        }
                    }
                }
            }
            // SAFETY: 沿用同一快照句柄继续遍历下一条进程。
            has_entry = unsafe { Process32NextW(snapshot.0, &mut entry) }.is_ok();
        }
        Ok(terminated)
    }

    fn schedule_self_delete(&self, exe_path: &Path, install_dir: &Path) -> Result<()> {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let exe_str = exe_path.display().to_string().replace('"', "");
        let dir_str = install_dir.display().to_string().replace('"', "");
        // 使用重试循环等待当前卸载进程（含 GUI 完成页停留期间）真正退出后立即删除自身与空安装目录，最长等待约 10 分钟。
        let raw = format!(
            r#"/C "for /L %i in (1,1,600) do (del /F /Q "{exe_str}" >NUL 2>&1 & if not exist "{exe_str}" (rmdir "{dir_str}" >NUL 2>&1 & exit /b 0) & ping 127.0.0.1 -n 2 >NUL)""#
        );
        let _ = Command::new("cmd.exe")
            .raw_arg(&raw)
            .current_dir(std::env::temp_dir())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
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
}

/// 构造系统适配器错误。
fn sys_err(operation: &str, detail: impl Into<String>) -> InstallerError {
    InstallerError::System {
        operation: operation.to_owned(),
        detail: detail.into(),
    }
}

/// 检查 Win32 错误码，非 `ERROR_SUCCESS` 时转换为 `InstallerError::System`。
fn check_win32(operation: &str, code: WIN32_ERROR) -> Result<()> {
    if code == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(sys_err(
            operation,
            format!(
                "Win32 error {}: {}",
                code.0,
                windows::core::Error::from(code)
            ),
        ))
    }
}

/// 判断 Win32 错误码是否表示注册表键或值不存在。
fn is_not_found(code: WIN32_ERROR) -> bool {
    code == ERROR_FILE_NOT_FOUND || code == ERROR_PATH_NOT_FOUND
}

/// 将核心层 `RegistryHive` 与安装作用域解析为 Win32 `HKEY`。
fn resolve_hkey(hive: RegistryHive, scope: InstallScope) -> HKEY {
    match hive.resolve(scope) {
        RegistryHive::CurrentUser | RegistryHive::AutoScope => HKEY_CURRENT_USER,
        RegistryHive::LocalMachine => HKEY_LOCAL_MACHINE,
    }
}

/// 返回指定作用域下 PATH 环境变量所在的注册表根键与子键路径。
fn path_registry_location(scope: InstallScope) -> (RegistryHive, &'static str) {
    match scope {
        InstallScope::PerUser => (RegistryHive::CurrentUser, USER_ENV_SUBKEY),
        InstallScope::PerMachine => (RegistryHive::LocalMachine, MACHINE_ENV_SUBKEY),
    }
}

/// 向上查找路径自身或最近的已存在祖先目录，用于 `GetDiskFreeSpaceExW` 查询。
fn find_existing_ancestor(path: &Path) -> PathBuf {
    let mut cursor = Some(path);
    while let Some(candidate) = cursor {
        if candidate.exists() {
            return candidate.to_path_buf();
        }
        cursor = candidate.parent();
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from(r"C:\"))
}

/// 解析指定快捷方式位置与安装作用域对应的 Windows 已知文件夹路径。
fn resolve_known_folder(location: ShortcutLocation, scope: InstallScope) -> Result<PathBuf> {
    let folder_id = match (location, scope) {
        (ShortcutLocation::Desktop, InstallScope::PerUser) => &FOLDERID_Desktop,
        (ShortcutLocation::Desktop, InstallScope::PerMachine) => &FOLDERID_PublicDesktop,
        (ShortcutLocation::StartMenu, InstallScope::PerUser) => &FOLDERID_StartMenu,
        (ShortcutLocation::StartMenu, InstallScope::PerMachine) => &FOLDERID_CommonStartMenu,
        (ShortcutLocation::StartMenuProgramFolder, InstallScope::PerUser) => &FOLDERID_Programs,
        (ShortcutLocation::StartMenuProgramFolder, InstallScope::PerMachine) => {
            &FOLDERID_CommonPrograms
        }
    };

    // SAFETY: `folder_id` 指向系统预定义 KNOWNFOLDERID 常量，返回的 PWSTR 在下方使用 CoTaskMemFree 释放。
    let raw_pwstr =
        unsafe { SHGetKnownFolderPath(folder_id, KF_FLAG_DEFAULT, None) }.map_err(|err| {
            sys_err(
                "resolve_known_folder",
                format!("SHGetKnownFolderPath failed: {err}"),
            )
        })?;

    // SAFETY: `raw_pwstr` 是 SHGetKnownFolderPath 成功返回的以 NUL 结尾的 UTF-16 缓冲区。
    let resolved = unsafe { raw_pwstr.to_string() }.map_err(|err| {
        // SAFETY: 发生解码错误前仍需释放 COM 分配的内存避免泄漏。
        unsafe { CoTaskMemFree(Some(raw_pwstr.0.cast::<c_void>())) };
        sys_err(
            "resolve_known_folder",
            format!("failed to decode known folder path: {err}"),
        )
    })?;

    // SAFETY: 释放由 SHGetKnownFolderPath 分配的 COM 任务内存。
    unsafe { CoTaskMemFree(Some(raw_pwstr.0.cast::<c_void>())) };

    Ok(PathBuf::from(resolved))
}

/// 将 UTF-8 字符串编码为以 NUL 结尾的 UTF-16 宽字符向量。
fn to_wide_null(input: &str) -> Vec<u16> {
    input.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 将文件路径编码为以 NUL 结尾的 UTF-16 宽字符向量。
fn path_to_wide_null(path: &Path) -> Vec<u16> {
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// 将字符串编码为带 NUL 终止符的 UTF-16LE 字节流（用于 `REG_SZ` / `REG_EXPAND_SZ`）。
fn encode_utf16_bytes(input: &str) -> Vec<u8> {
    let wide = to_wide_null(input);
    let mut bytes = Vec::with_capacity(wide.len() * 2);
    for unit in wide {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes
}

/// 将 `REG_SZ` / `REG_EXPAND_SZ` 的 UTF-16LE 字节流解码为 Rust 字符串并去除尾部 NUL。
fn decode_utf16_bytes(bytes: &[u8]) -> String {
    let mut units = Vec::with_capacity(bytes.len() / 2);
    for &chunk in bytes.as_chunks::<2>().0 {
        units.push(u16::from_le_bytes(chunk));
    }
    while units.last() == Some(&0) {
        units.pop();
    }
    String::from_utf16_lossy(&units)
}

/// 规范化 PATH 目录片段以进行大小写不敏感去重比对。
fn normalize_path_segment(segment: &str) -> String {
    segment
        .trim()
        .trim_end_matches(['\\', '/'])
        .replace('/', "\\")
}
