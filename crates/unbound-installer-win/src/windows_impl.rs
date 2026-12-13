//! Windows 平台原生系统集成适配器（`WindowsSystemAdapter`）。
//!
//! 通过官方 `windows` crate 直接调用 Win32 注册表、UAC、Shell 快捷方式（COM `IShellLinkW`）、
//! PATH 广播、文件关联通知与 ToolHelp 进程快照 API。

use std::ffi::c_void;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use unbound_installer_core::{
    ArpEntry, CommandOutput, FileAssociationRequest, InstallScope, InstallerError, RegistryHive,
    RegistryValue, Result, ShortcutLocation, ShortcutRequest, SystemAdapter, is_safe_cleanup_path,
};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_NOT_SAME_DEVICE,
    ERROR_PATH_NOT_FOUND, ERROR_SUCCESS, GetLastError, HANDLE, LPARAM, RPC_E_CHANGED_MODE,
    WIN32_ERROR, WPARAM,
};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, DELETE, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_DISPOSITION_INFO, FILE_FLAGS_AND_ATTRIBUTES, FILE_RENAME_INFO, FILE_SHARE_READ,
    FileDispositionInfo, FileRenameInfo, GetDiskFreeSpaceExW, GetFileAttributesW,
    INVALID_FILE_ATTRIBUTES, MOVEFILE_DELAY_UNTIL_REBOOT, MOVEFILE_REPLACE_EXISTING, MoveFileExW,
    OPEN_EXISTING, RemoveDirectoryW, SYNCHRONIZE, SetFileAttributesW, SetFileInformationByHandle,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize, IPersistFile,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Environment::SetCurrentDirectoryW;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE, KEY_WRITE, REG_DWORD,
    REG_EXPAND_SZ, REG_OPTION_NON_VOLATILE, REG_SZ, REG_VALUE_TYPE, RegCloseKey, RegCreateKeyExW,
    RegDeleteKeyW, RegDeleteTreeW, RegDeleteValueW, RegOpenKeyExW, RegQueryInfoKeyW,
    RegQueryValueExW, RegSetValueExW,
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
        clear_readonly_attribute(path);
        fs::remove_dir(path)?;
        Ok(())
    }

    fn remove_dir_all(&self, path: &Path) -> Result<()> {
        if !path.exists() {
            return Ok(());
        }
        remove_dir_all_clearing_readonly(path)?;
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
        Ok(())
    }

    fn remove_file(&self, path: &Path) -> Result<()> {
        clear_readonly_attribute(path);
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

    fn registry_key_exists(
        &self,
        hive: RegistryHive,
        scope: InstallScope,
        subkey: &str,
    ) -> Result<bool> {
        let root = resolve_hkey(hive, scope);
        let subkey_wide = to_wide_null(subkey);
        let mut raw_key = HKEY::default();

        // SAFETY: `subkey_wide` 以 NUL 结尾，`raw_key` 为有效输出槽位。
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
            return Ok(false);
        }
        check_win32("registry_key_exists", open_err)?;
        let _key = OwnedHkey(raw_key);
        Ok(true)
    }

    fn delete_registry_key_if_empty(
        &self,
        hive: RegistryHive,
        scope: InstallScope,
        subkey: &str,
    ) -> Result<bool> {
        let root = resolve_hkey(hive, scope);
        let subkey_wide = to_wide_null(subkey);
        let mut raw_key = HKEY::default();

        // SAFETY: `subkey_wide` 以 NUL 结尾，`raw_key` 为有效输出槽位。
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
            return Ok(false);
        }
        check_win32("delete_registry_key_if_empty", open_err)?;

        let mut subkey_count: u32 = 0;
        let mut value_count: u32 = 0;
        {
            let key = OwnedHkey(raw_key);
            // SAFETY: `key.0` 为有效键句柄，仅查询子键数与值数。
            let query_err = unsafe {
                RegQueryInfoKeyW(
                    key.0,
                    None,
                    None,
                    None,
                    Some(&mut subkey_count),
                    None,
                    None,
                    Some(&mut value_count),
                    None,
                    None,
                    None,
                    None,
                )
            };
            check_win32("delete_registry_key_if_empty", query_err)?;
        }

        if subkey_count > 0 || value_count > 0 {
            return Ok(false);
        }

        // SAFETY: 已释放查询句柄且确认子键为空，非递归调用 RegDeleteKeyW 删除空键。
        let del_err = unsafe { RegDeleteKeyW(root, PCWSTR(subkey_wide.as_ptr())) };
        if is_not_found(del_err) {
            return Ok(false);
        }
        check_win32("delete_registry_key_if_empty", del_err)?;
        Ok(true)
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
        let temp_dir = std::env::temp_dir();
        let pid = std::process::id();

        // 硬性前置步骤：必须先将当前进程工作目录切离安装目录至 %TEMP%，
        // 否则即使自身 EXE 已移出，RemoveDirectoryW 仍会返回 ERROR_SHARING_VIOLATION (32)。
        let temp_wide = path_to_wide_null(&temp_dir);
        // SAFETY: `temp_wide` 为以 NUL 结尾的有效 UTF-16 路径指针。
        unsafe { SetCurrentDirectoryW(PCWSTR(temp_wide.as_ptr())) }
            .ok()
            .map_err(|err| {
                sys_err(
                    "schedule_self_delete",
                    format!(
                        "SetCurrentDirectoryW('{}') failed: {err}",
                        temp_dir.display()
                    ),
                )
            })?;

        let exe_wide = path_to_wide_null(exe_path);
        let temp_orphan = temp_dir.join(format!("unbound-orphan-{pid}.exe"));
        let temp_orphan_wide = path_to_wide_null(&temp_orphan);

        // 优先尝试不带 MOVEFILE_COPY_ALLOWED 的同卷重命名，将运行中的自身直接移出安装目录。
        // SAFETY: 源与目标均为以 NUL 结尾的有效 UTF-16 路径。
        let move_res = unsafe {
            MoveFileExW(
                PCWSTR(exe_wide.as_ptr()),
                PCWSTR(temp_orphan_wide.as_ptr()),
                MOVEFILE_REPLACE_EXISTING,
            )
        };

        if move_res.is_ok() {
            sync_remove_empty_dir(install_dir)?;
            let _ = self.schedule_orphan_self_cleanup(&temp_orphan);
            return Ok(());
        }

        // SAFETY: 紧随 MoveFileExW 失败后读取当前线程 Win32 错误码。
        let move_err = unsafe { GetLastError() };
        if move_err == ERROR_NOT_SAME_DEVICE {
            // 跨卷场景优先尝试同卷非受保护父目录下的兄弟临时名，保持退出瞬间安装目录同步归零。
            if let Some(parent) = install_dir.parent()
                && is_safe_cleanup_path(parent, self)
            {
                let sibling_orphan = parent.join(format!(".unbound-orphan-{pid}.exe"));
                let sibling_wide = path_to_wide_null(&sibling_orphan);
                // SAFETY: 源与目标均为以 NUL 结尾的有效 UTF-16 路径。
                let sibling_res = unsafe {
                    MoveFileExW(
                        PCWSTR(exe_wide.as_ptr()),
                        PCWSTR(sibling_wide.as_ptr()),
                        MOVEFILE_REPLACE_EXISTING,
                    )
                };
                if sibling_res.is_ok() {
                    sync_remove_empty_dir(install_dir)?;
                    let _ = self.schedule_orphan_self_cleanup(&sibling_orphan);
                    return Ok(());
                }
            }

            // 父目录受保护或不可写时，平滑回退至 %TEMP% 轻量孤儿清理接力进程（零 cmd.exe）。
            let cleanup_exe = temp_dir.join(format!("unbound-cleanup-{pid}.exe"));
            self.copy_file(exe_path, &cleanup_exe)?;
            let cleanup_args = vec![
                "--cleanup-orphan".to_owned(),
                pid.to_string(),
                exe_path.to_string_lossy().into_owned(),
                "--cleanup-dir".to_owned(),
                install_dir.to_string_lossy().into_owned(),
            ];
            self.spawn_detached(&cleanup_exe, &cleanup_args, &temp_dir)?;
            let _ = self.schedule_delete_on_reboot(exe_path);
            let _ = self.schedule_delete_on_reboot(install_dir);
            return Ok(());
        }

        Err(sys_err(
            "schedule_self_delete",
            format!(
                "MoveFileExW('{}' -> '{}') failed with Win32 error {}: {}",
                exe_path.display(),
                temp_orphan.display(),
                move_err.0,
                windows::core::Error::from(move_err)
            ),
        ))
    }

    fn schedule_delete_on_reboot(&self, path: &Path) -> Result<bool> {
        let wide = path_to_wide_null(path);
        // SAFETY: `wide` 以 NUL 结尾，目标为 None 表示在下次重启时删除。
        let res = unsafe {
            MoveFileExW(
                PCWSTR(wide.as_ptr()),
                PCWSTR::null(),
                MOVEFILE_DELAY_UNTIL_REBOOT,
            )
        };
        match res {
            Ok(()) => Ok(true),
            Err(_) => {
                // SAFETY: 紧随失败调用读取线程错误码。
                let code = unsafe { GetLastError() };
                // Per-User 非管理员场景下写 PendingFileRenameOperations 返回 ERROR_ACCESS_DENIED (5)，按 best-effort 返回 Ok(false)。
                if code == ERROR_ACCESS_DENIED {
                    Ok(false)
                } else {
                    Err(sys_err(
                        "schedule_delete_on_reboot",
                        format!(
                            "MoveFileExW(DELAY_UNTIL_REBOOT) failed for '{}' with Win32 error {}",
                            path.display(),
                            code.0
                        ),
                    ))
                }
            }
        }
    }

    fn wait_for_process_exit(&self, pid: u32, timeout_ms: u32) -> Result<()> {
        // SAFETY: 仅申请 SYNCHRONIZE 权限以等待目标进程退出；若进程已退出 OpenProcess 失败直接返回。
        let Ok(raw_handle) = (unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) }) else {
            return Ok(());
        };
        let handle = OwnedHandle(raw_handle);
        // SAFETY: `handle.0` 为有效进程同步句柄。
        let _ = unsafe { WaitForSingleObject(handle.0, timeout_ms) };
        Ok(())
    }

    fn spawn_detached(&self, program: &Path, args: &[String], working_dir: &Path) -> Result<()> {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        Command::new(program)
            .args(args)
            .current_dir(working_dir)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|err| {
                sys_err(
                    "spawn_detached",
                    format!("failed to spawn '{}': {err}", program.display()),
                )
            })?;
        Ok(())
    }

    fn schedule_orphan_self_cleanup(&self, exe_path: &Path) -> Result<()> {
        // 先尝试 NTFS ADS 重命名 + FileDispositionInfo 自删（无需管理员权限，进程退出瞬间归零）。
        if try_ntfs_self_delete_via_ads(exe_path) {
            return Ok(());
        }
        // 回退 best-effort 重启删除（非管理员遇 ERROR_ACCESS_DENIED 返回 Ok(false) 不报错）。
        let _ = self.schedule_delete_on_reboot(exe_path)?;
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

    fn read_executable_version(&self, exe_path: &Path) -> Result<Option<String>> {
        Ok(read_pe_version_info(exe_path))
    }

    fn probe_executable_cli_version(
        &self,
        exe_path: &Path,
        args: &[String],
        timeout_ms: u64,
    ) -> Result<Option<String>> {
        Ok(probe_cli_version_with_timeout(exe_path, args, timeout_ms))
    }
}

/// 无进程执行地读取 Windows PE 文件内嵌 `VS_VERSION_INFO` 版本字符串（优先 `ProductVersion` -> `FileVersion` -> `VS_FIXEDFILEINFO`）。
fn read_pe_version_info(exe_path: &Path) -> Option<String> {
    use core::ffi::c_void;

    #[repr(C)]
    struct VsFixedFileInfo {
        signature: u32,
        struc_version: u32,
        file_version_ms: u32,
        file_version_ls: u32,
        product_version_ms: u32,
        product_version_ls: u32,
        file_flags_mask: u32,
        file_flags: u32,
        file_os: u32,
        file_type: u32,
        file_subtype: u32,
        file_date_ms: u32,
        file_date_ls: u32,
    }

    #[link(name = "version")]
    unsafe extern "system" {
        fn GetFileVersionInfoSizeW(lptstr_filename: *const u16, lpdw_handle: *mut u32) -> u32;
        fn GetFileVersionInfoW(
            lptstr_filename: *const u16,
            dw_handle: u32,
            dw_len: u32,
            lp_data: *mut c_void,
        ) -> i32;
        fn VerQueryValueW(
            p_block: *const c_void,
            lp_sub_block: *const u16,
            lplp_buffer: *mut *const c_void,
            pu_len: *mut u32,
        ) -> i32;
    }

    let wide_path: Vec<u16> = exe_path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    // 安全说明：调用标准 Win32 version.dll 只读 API 解析 PE 资源块，所有指针均指向已分配缓冲区且严格校验返回长度。
    unsafe {
        let mut handle: u32 = 0;
        let size = GetFileVersionInfoSizeW(wide_path.as_ptr(), &mut handle);
        if size == 0 {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        if GetFileVersionInfoW(
            wide_path.as_ptr(),
            0,
            size,
            buf.as_mut_ptr().cast::<c_void>(),
        ) == 0
        {
            return None;
        }

        // 读取语言/代码页翻译表；若缺失则回退至常见英文 Unicode（040904B0）
        let mut lang_pairs: Vec<(u16, u16)> = Vec::new();
        let trans_query: Vec<u16> = "\\VarFileInfo\\Translation\0".encode_utf16().collect();
        let mut trans_ptr: *const c_void = core::ptr::null();
        let mut trans_bytes: u32 = 0;
        if VerQueryValueW(
            buf.as_ptr().cast::<c_void>(),
            trans_query.as_ptr(),
            &mut trans_ptr,
            &mut trans_bytes,
        ) != 0
            && !trans_ptr.is_null()
            && trans_bytes >= 4
        {
            let count = (trans_bytes as usize) / 4;
            let raw = core::slice::from_raw_parts(trans_ptr.cast::<u16>(), count * 2);
            for chunk in raw.chunks_exact(2) {
                lang_pairs.push((chunk[0], chunk[1]));
            }
        }
        if !lang_pairs.contains(&(0x0409, 0x04B0)) {
            lang_pairs.push((0x0409, 0x04B0));
        }

        for &(lang, cp) in &lang_pairs {
            for field in ["ProductVersion", "FileVersion"] {
                let sub_block = format!("\\StringFileInfo\\{lang:04x}{cp:04x}\\{field}\0");
                let sub_wide: Vec<u16> = sub_block.encode_utf16().collect();
                let mut val_ptr: *const c_void = core::ptr::null();
                let mut val_len: u32 = 0;
                if VerQueryValueW(
                    buf.as_ptr().cast::<c_void>(),
                    sub_wide.as_ptr(),
                    &mut val_ptr,
                    &mut val_len,
                ) != 0
                    && !val_ptr.is_null()
                    && val_len > 0
                {
                    let slice = core::slice::from_raw_parts(
                        val_ptr.cast::<u16>(),
                        val_len as usize,
                    );
                    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
                    let text = String::from_utf16_lossy(&slice[..end]).trim().to_owned();
                    if !text.is_empty() {
                        return Some(text);
                    }
                }
            }
        }

        // 回退读取根块 VS_FIXEDFILEINFO
        let root_query: Vec<u16> = "\\\0".encode_utf16().collect();
        let mut info_ptr: *const c_void = core::ptr::null();
        let mut info_len: u32 = 0;
        if VerQueryValueW(
            buf.as_ptr().cast::<c_void>(),
            root_query.as_ptr(),
            &mut info_ptr,
            &mut info_len,
        ) != 0
            && !info_ptr.is_null()
            && (info_len as usize) >= core::mem::size_of::<VsFixedFileInfo>()
        {
            let fixed = core::ptr::read_unaligned(info_ptr.cast::<VsFixedFileInfo>());
            if fixed.signature == 0xFEEF_04BD {
                let (ms, ls) = if fixed.product_version_ms != 0 || fixed.product_version_ls != 0 {
                    (fixed.product_version_ms, fixed.product_version_ls)
                } else {
                    (fixed.file_version_ms, fixed.file_version_ls)
                };
                let major = (ms >> 16) & 0xFFFF;
                let minor = ms & 0xFFFF;
                let patch = (ls >> 16) & 0xFFFF;
                let build = ls & 0xFFFF;
                if major != 0 || minor != 0 || patch != 0 || build != 0 {
                    return Some(format!("{major}.{minor}.{patch}"));
                }
            }
        }
    }

    None
}

/// 在无控制台窗口与严格超时保护下执行已安装程序探测 CLI 版本输出。
fn probe_cli_version_with_timeout(
    exe_path: &Path,
    args: &[String],
    timeout_ms: u64,
) -> Option<String> {
    use std::io::Read as _;
    use std::os::windows::process::CommandExt as _;
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    const CREATE_NO_WINDOW_FLAG: u32 = 0x0800_0000;

    let mut child = Command::new(exe_path)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW_FLAG)
        .spawn()
        .ok()?;

    let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(100));
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return None;
                }
                let mut buf = Vec::new();
                if let Some(mut stdout) = child.stdout.take() {
                    let _ = stdout.take(4096).read_to_end(&mut buf);
                }
                let text = String::from_utf8_lossy(&buf).trim().to_owned();
                return if text.is_empty() { None } else { Some(text) };
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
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

/// 清除 Windows 文件或目录的只读属性（`FILE_ATTRIBUTE_READONLY`），防止卸载删除被只读标记阻断。
fn clear_readonly_attribute(path: &Path) {
    let wide = path_to_wide_null(path);
    // SAFETY: `wide` 为以 NUL 结尾的有效 UTF-16 路径指针。
    let attrs = unsafe { GetFileAttributesW(PCWSTR(wide.as_ptr())) };
    if attrs == INVALID_FILE_ATTRIBUTES {
        return;
    }
    if (attrs & FILE_ATTRIBUTE_READONLY.0) != 0 {
        let cleared = attrs & !FILE_ATTRIBUTE_READONLY.0;
        // SAFETY: 仅清除只读位，其余文件属性保持不变。
        let _ = unsafe {
            SetFileAttributesW(PCWSTR(wide.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(cleared))
        };
    }
}

/// 递归清除只读属性并删除目录树（遇重解析点/符号链接仅移除链接本身，不递归进入目标目录）。
fn remove_dir_all_clearing_readonly(path: &Path) -> std::io::Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    };
    clear_readonly_attribute(path);
    let is_reparse = (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0;
    if meta.file_type().is_symlink() || is_reparse {
        if meta.file_type().is_dir() {
            return fs::remove_dir(path);
        }
        return fs::remove_file(path);
    }
    if !meta.file_type().is_dir() {
        return fs::remove_file(path);
    }

    for entry_res in fs::read_dir(path)? {
        let entry = entry_res?;
        let child = entry.path();
        remove_dir_all_clearing_readonly(&child)?;
    }
    clear_readonly_attribute(path);
    fs::remove_dir(path)
}

/// 同步删除已清空的安装目录（清除只读属性后直接调用 `RemoveDirectoryW`）。
fn sync_remove_empty_dir(dir: &Path) -> Result<()> {
    if !dir.exists() {
        return Ok(());
    }
    clear_readonly_attribute(dir);
    let dir_wide = path_to_wide_null(dir);
    // SAFETY: `dir_wide` 为以 NUL 结尾的有效 UTF-16 目录路径。
    unsafe { RemoveDirectoryW(PCWSTR(dir_wide.as_ptr())) }.map_err(|err| {
        sys_err(
            "schedule_self_delete",
            format!("RemoveDirectoryW('{}') failed: {err}", dir.display()),
        )
    })
}

/// 在 NTFS 卷上通过重命名主数据流至备用数据流（ADS）并标记 `FileDispositionInfo` 实现运行中 EXE 退出瞬间自删。
///
/// 该技术无需管理员权限、不依赖 `cmd.exe` 且不依赖重启；非 NTFS 卷（如 FAT32/exFAT）不支持时返回 `false`。
fn try_ntfs_self_delete_via_ads(exe_path: &Path) -> bool {
    let wide = path_to_wide_null(exe_path);

    // 1. 以 DELETE 权限打开自身并将默认数据流重命名为备用数据流 `:unbound_del`。
    // SAFETY: `wide` 为有效 UTF-16 路径指针，句柄由 OwnedHandle 管理关闭。
    let Ok(raw_h1) = (unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            (DELETE | SYNCHRONIZE).0,
            FILE_SHARE_READ,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    }) else {
        return false;
    };
    {
        let h1 = OwnedHandle(raw_h1);
        let stream_name: Vec<u16> = ":unbound_del".encode_utf16().collect();
        let name_bytes_len = stream_name.len() * size_of::<u16>();
        let header_size = size_of::<FILE_RENAME_INFO>();
        let total_size = header_size + name_bytes_len;
        let mut buf = vec![0u8; total_size];

        // SAFETY: `buf` 大小覆盖完整 FILE_RENAME_INFO 结构体与柔性 UTF-16 流名尾部。
        unsafe {
            let info = buf.as_mut_ptr().cast::<FILE_RENAME_INFO>();
            (*info).FileNameLength = u32::try_from(name_bytes_len).unwrap_or(0);
            let dst = std::ptr::addr_of_mut!((*info).FileName).cast::<u16>();
            std::ptr::copy_nonoverlapping(stream_name.as_ptr(), dst, stream_name.len());

            if SetFileInformationByHandle(
                h1.0,
                FileRenameInfo,
                buf.as_ptr().cast::<c_void>(),
                u32::try_from(total_size).unwrap_or(0),
            )
            .is_err()
            {
                return false;
            }
        }
    }

    // 2. 重新打开文件并设置 FileDispositionInfo { DeleteFile: true }，进程退出释放镜像后立即 unlink。
    // SAFETY: `wide` 为有效 UTF-16 路径指针，句柄由 OwnedHandle 管理关闭。
    let Ok(raw_h2) = (unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            (DELETE | SYNCHRONIZE).0,
            FILE_SHARE_READ,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    }) else {
        return false;
    };
    let h2 = OwnedHandle(raw_h2);
    let disp = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: `disp` 指向有效栈上 FILE_DISPOSITION_INFO 结构体，长度匹配。
    unsafe {
        SetFileInformationByHandle(
            h2.0,
            FileDispositionInfo,
            (&disp as *const FILE_DISPOSITION_INFO).cast::<c_void>(),
            u32::try_from(size_of::<FILE_DISPOSITION_INFO>()).unwrap_or(0),
        )
        .is_ok()
    }
}
