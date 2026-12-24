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
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use unbound_installer_core::{
    ArpEntry, CommandOutput, FileAssociationRequest, InstallScope, InstallerError, ProbeStatus,
    RegistryHive, RegistryValue, Result, ShortcutLocation, ShortcutRequest, SystemAdapter,
    derive_default_aumid, is_safe_cleanup_path,
};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_CANCELLED, ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA,
    ERROR_NOT_SAME_DEVICE, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS, GetLastError, HANDLE, LPARAM,
    RPC_E_CHANGED_MODE, WAIT_OBJECT_0, WIN32_ERROR, WPARAM,
};
use windows::Win32::Security::{
    EqualSid, GetTokenInformation, TOKEN_ELEVATION, TOKEN_LINKED_TOKEN, TOKEN_QUERY, TOKEN_USER,
    TokenElevation, TokenLinkedToken, TokenUser,
};
use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ID;
use windows::Win32::Storage::FileSystem::{
    CreateFileW, DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_READONLY,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO, FILE_FLAGS_AND_ATTRIBUTES,
    FILE_RENAME_INFO, FILE_SHARE_READ, FileDispositionInfo, FileRenameInfo, GetDiskFreeSpaceExW,
    GetFileAttributesW, INVALID_FILE_ATTRIBUTES, MOVEFILE_DELAY_UNTIL_REBOOT,
    MOVEFILE_REPLACE_EXISTING, MoveFileExW, OPEN_EXISTING, RemoveDirectoryW, SYNCHRONIZE,
    SetFileAttributesW, SetFileInformationByHandle,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize, IPersistFile, STGM,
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
use windows::Win32::System::RemoteDesktop::{
    WTS_CURRENT_SERVER_HANDLE, WTS_CURRENT_SESSION, WTSFreeMemory, WTSQuerySessionInformationW,
    WTSUserName,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetExitCodeProcess, INFINITE, OpenProcess, OpenProcessToken,
    PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::{
    FOLDERID_CommonPrograms, FOLDERID_CommonStartMenu, FOLDERID_Desktop, FOLDERID_Programs,
    FOLDERID_PublicDesktop, FOLDERID_StartMenu, IShellLinkW, KF_FLAG_DEFAULT,
    SEE_MASK_NOCLOSEPROCESS, SHCNE_ASSOCCHANGED, SHCNE_CREATE, SHCNE_DELETE, SHCNE_ID,
    SHCNE_UPDATEDIR, SHCNE_UPDATEITEM, SHCNF_FLUSHNOWAIT, SHCNF_IDLIST, SHCNF_PATHW,
    SHChangeNotify, SHELLEXECUTEINFOW, SHGetKnownFolderPath, ShellExecuteExW, ShellExecuteW,
    ShellLink,
};
use windows::Win32::UI::WindowsAndMessaging::{
    HWND_BROADCAST, SMTO_ABORTIFHUNG, SW_HIDE, SW_SHOWNORMAL, SendMessageTimeoutW, WM_SETTINGCHANGE,
};
use windows::core::{HRESULT, Interface, PCWSTR, PWSTR, w};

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

/// 快捷方式写入/删除遇 OneDrive 同步锁或杀软短暂占用时的指数退避重试间隔（毫秒）。
const SHORTCUT_IO_RETRY_DELAYS_MS: &[u64] = &[50, 100, 200, 400, 800];

/// 快捷方式原子写入临时文件的进程内单调递增序号。
static SHORTCUT_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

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

    fn supports_interactive_elevation(&self) -> bool {
        true
    }

    fn run_elevated_and_wait(&self, args: &[String]) -> Result<u32> {
        let _com = ComGuard::initialize()?;
        let exe = self.current_executable()?;
        let exe_wide = path_to_wide_null(&exe);
        let params = crate::format_windows_command_args(args);
        let params_wide = to_wide_null(&params);

        let mut sei = SHELLEXECUTEINFOW {
            cbSize: u32::try_from(size_of::<SHELLEXECUTEINFOW>()).unwrap_or(0),
            fMask: SEE_MASK_NOCLOSEPROCESS,
            lpVerb: w!("runas"),
            lpFile: PCWSTR(exe_wide.as_ptr()),
            lpParameters: PCWSTR(params_wide.as_ptr()),
            nShow: SW_HIDE.0,
            ..Default::default()
        };

        // SAFETY: `sei` 已正确初始化 `cbSize`，所有 PCWSTR 参数均以 NUL 结尾且在调用期间存活。
        if let Err(err) = unsafe { ShellExecuteExW(&mut sei) } {
            // SAFETY: 仅在 ShellExecuteExW 失败后立即读取当前线程的 Win32 错误码。
            let last_err = unsafe { GetLastError() };
            if WIN32_ERROR::from_error(&err) == Some(ERROR_CANCELLED) || last_err == ERROR_CANCELLED
            {
                return Err(InstallerError::ElevationCancelled);
            }
            return Err(sys_err(
                "run_elevated_and_wait",
                format!("ShellExecuteExW('runas') failed: {err}"),
            ));
        }

        if sei.hProcess.is_invalid() {
            return Err(sys_err(
                "run_elevated_and_wait",
                "ShellExecuteExW('runas') succeeded without returning a process handle",
            ));
        }
        let process = OwnedHandle(sei.hProcess);

        // SAFETY: `process.0` 为 ShellExecuteExW 返回的有效提权子进程句柄。
        let wait_res = unsafe { WaitForSingleObject(process.0, INFINITE) };
        if wait_res != WAIT_OBJECT_0 {
            return Err(sys_err(
                "run_elevated_and_wait",
                format!(
                    "WaitForSingleObject returned unexpected status 0x{:08x}",
                    wait_res.0
                ),
            ));
        }

        let mut exit_code: u32 = 0;
        // SAFETY: `process.0` 为已退出的有效进程句柄，`exit_code` 为有效可写输出指针。
        unsafe { GetExitCodeProcess(process.0, &mut exit_code) }.map_err(|err| {
            sys_err(
                "run_elevated_and_wait",
                format!("GetExitCodeProcess failed: {err}"),
            )
        })?;
        Ok(exit_code)
    }

    fn is_symlink_or_reparse_point(&self, path: &Path) -> Result<bool> {
        match fs::symlink_metadata(path) {
            Ok(meta) => Ok(meta.file_type().is_symlink()
                || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(err.into()),
        }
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
        // 直接基于 symlink_metadata 判定，避免 Path::exists() 跟随链接导致悬空符号链接或失效 Junction 被静默跳过。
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
        let existed_before = fs::symlink_metadata(&lnk_path).is_ok();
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
                    .SetIconLocation(PCWSTR(icon_wide.as_ptr()), req.icon_index)
                    .map_err(|err| {
                        sys_err("create_shortcut", format!("SetIconLocation failed: {err}"))
                    })?;
            }
        }

        // 在保存前经 IPropertyStore 写入 System.AppUserModel.ID，支持 Win10/11 Toast 通知与任务栏分组。
        if let Some(aumid) = resolve_effective_aumid(req) {
            let property_store: IPropertyStore = shell_link.cast().map_err(|err| {
                sys_err(
                    "create_shortcut",
                    format!("QueryInterface(IPropertyStore) failed: {err}"),
                )
            })?;
            let prop_value = PROPVARIANT::from(aumid.as_str());
            // SAFETY: `PKEY_AppUserModel_ID` 与 `prop_value` 在调用期间有效，`PROPVARIANT` 离开作用域自动释放。
            unsafe {
                property_store
                    .SetValue(&PKEY_AppUserModel_ID, &prop_value)
                    .map_err(|err| {
                        sys_err(
                            "create_shortcut",
                            format!("IPropertyStore::SetValue(PKEY_AppUserModel_ID) failed: {err}"),
                        )
                    })?;
                property_store.Commit().map_err(|err| {
                    sys_err(
                        "create_shortcut",
                        format!("IPropertyStore::Commit failed: {err}"),
                    )
                })?;
            }
        }

        let persist_file: IPersistFile = shell_link.cast().map_err(|err| {
            sys_err(
                "create_shortcut",
                format!("QueryInterface(IPersistFile) failed: {err}"),
            )
        })?;

        // 校验目标路径不是普通目录，并在落盘前移除已有符号链接/重解析点，避免覆写时跟随链接。
        if let Ok(meta) = fs::symlink_metadata(&lnk_path) {
            if is_reparse_or_symlink(&meta) {
                remove_reparse_point_no_follow(&lnk_path, &meta)?;
            } else if meta.file_type().is_dir() {
                return Err(sys_err(
                    "create_shortcut",
                    format!(
                        "refusing to overwrite directory '{}' with a shortcut",
                        lnk_path.display()
                    ),
                ));
            }
        }

        // 先将 `.lnk` 写入同目录唯一临时文件，再经 MoveFileExW 原子替换目标文件，兼具崩溃安全与防符号链接跟随。
        let seq = SHORTCUT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_lnk_path = dir.join(format!(".unbound-lnk-{}-{seq}.tmp.lnk", std::process::id()));
        let tmp_lnk_wide = path_to_wide_null(&tmp_lnk_path);

        let mut last_save_err = None;
        for attempt in 0..=SHORTCUT_IO_RETRY_DELAYS_MS.len() {
            // SAFETY: `tmp_lnk_wide` 为以 NUL 结尾的同目录唯一临时文件路径。
            match unsafe { persist_file.Save(PCWSTR(tmp_lnk_wide.as_ptr()), true) } {
                Ok(()) => {
                    last_save_err = None;
                    break;
                }
                Err(err) => {
                    let retryable = is_retryable_hresult(err.code());
                    last_save_err = Some(err);
                    if retryable && let Some(&delay_ms) = SHORTCUT_IO_RETRY_DELAYS_MS.get(attempt) {
                        thread::sleep(Duration::from_millis(delay_ms));
                        continue;
                    }
                    break;
                }
            }
        }
        if let Some(err) = last_save_err {
            let _ = fs::remove_file(&tmp_lnk_path);
            return Err(sys_err(
                "create_shortcut",
                format!(
                    "IPersistFile::Save failed for '{}': {err}",
                    lnk_path.display()
                ),
            ));
        }

        // 释放 COM 持久化句柄后再原子移动，确保 Windows 上无共享锁残留。
        drop(persist_file);
        drop(shell_link);

        let mut last_move_err: Option<windows::core::Error> = None;
        for attempt in 0..=SHORTCUT_IO_RETRY_DELAYS_MS.len() {
            if let Ok(meta) = fs::symlink_metadata(&lnk_path) {
                if is_reparse_or_symlink(&meta) {
                    let _ = remove_reparse_point_no_follow(&lnk_path, &meta);
                } else {
                    clear_readonly_attribute(&lnk_path);
                }
            }
            // SAFETY: `tmp_lnk_wide` 与 `lnk_wide` 均为以 NUL 结尾的有效同卷 UTF-16 路径。
            let move_res = unsafe {
                MoveFileExW(
                    PCWSTR(tmp_lnk_wide.as_ptr()),
                    PCWSTR(lnk_wide.as_ptr()),
                    MOVEFILE_REPLACE_EXISTING,
                )
            };
            match move_res {
                Ok(()) => {
                    last_move_err = None;
                    break;
                }
                Err(err) => {
                    let retryable = is_retryable_hresult(err.code());
                    last_move_err = Some(err);
                    if retryable && let Some(&delay_ms) = SHORTCUT_IO_RETRY_DELAYS_MS.get(attempt) {
                        thread::sleep(Duration::from_millis(delay_ms));
                        continue;
                    }
                    break;
                }
            }
        }
        if let Some(err) = last_move_err {
            let _ = fs::remove_file(&tmp_lnk_path);
            return Err(sys_err(
                "create_shortcut",
                format!(
                    "MoveFileExW atomic replace failed for '{}': {err}",
                    lnk_path.display()
                ),
            ));
        }

        let change_event = if existed_before {
            SHCNE_UPDATEITEM
        } else {
            SHCNE_CREATE
        };
        notify_shortcut_shell_change(&lnk_path, change_event);

        Ok(lnk_path)
    }

    fn remove_shortcut(&self, path: &Path) -> Result<()> {
        let initial_meta = match fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(err.into()),
        };
        let remove_as_dir_reparse = is_reparse_or_symlink(&initial_meta)
            && ((initial_meta.file_attributes() & FILE_ATTRIBUTE_DIRECTORY.0) != 0
                || initial_meta.file_type().is_dir());

        let mut last_err = None;
        for attempt in 0..=SHORTCUT_IO_RETRY_DELAYS_MS.len() {
            clear_readonly_attribute(path);
            let remove_res = if remove_as_dir_reparse {
                fs::remove_dir(path)
            } else {
                fs::remove_file(path)
            };
            match remove_res {
                Ok(()) => {
                    notify_shortcut_shell_change(path, SHCNE_DELETE);
                    return Ok(());
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    notify_shortcut_shell_change(path, SHCNE_DELETE);
                    return Ok(());
                }
                Err(err) => {
                    let retryable = is_retryable_io_error(&err);
                    last_err = Some(err);
                    if retryable && let Some(&delay_ms) = SHORTCUT_IO_RETRY_DELAYS_MS.get(attempt) {
                        thread::sleep(Duration::from_millis(delay_ms));
                        continue;
                    }
                    break;
                }
            }
        }

        if let Some(err) = last_err {
            if is_retryable_io_error(&err) && self.schedule_delete_on_reboot(path).unwrap_or(false)
            {
                notify_shortcut_shell_change(path, SHCNE_DELETE);
                return Ok(());
            }
            return Err(err.into());
        }
        Ok(())
    }

    fn expected_shortcut_paths(&self, req: &ShortcutRequest) -> Vec<PathBuf> {
        let Ok(mut dir) = resolve_known_folder(req.location, req.scope) else {
            return Vec::new();
        };
        if req.location == ShortcutLocation::StartMenuProgramFolder
            && let Some(folder) = &req.program_folder
        {
            dir.push(folder);
        }
        vec![dir.join(format!("{}.lnk", req.name))]
    }

    fn probe_shortcut(&self, req: &ShortcutRequest) -> Result<ProbeStatus> {
        let mut dir = resolve_known_folder(req.location, req.scope)?;
        if req.location == ShortcutLocation::StartMenuProgramFolder
            && let Some(folder) = &req.program_folder
        {
            dir.push(folder);
        }
        let lnk_path = dir.join(format!("{}.lnk", req.name));

        let meta = match fs::symlink_metadata(&lnk_path) {
            Ok(m) => m,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(ProbeStatus::Missing);
            }
            Err(err) => return Err(err.into()),
        };
        if meta.file_type().is_symlink()
            || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0
            || !meta.file_type().is_file()
        {
            return Ok(ProbeStatus::Drifted);
        }

        let _com = ComGuard::initialize()?;
        // SAFETY: 当前线程已完成 COM 初始化，CLSID_ShellLink 为系统内置进程内组件。
        let shell_link: IShellLinkW =
            unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }.map_err(|err| {
                sys_err(
                    "probe_shortcut",
                    format!("CoCreateInstance(ShellLink) failed: {err}"),
                )
            })?;
        let persist_file: IPersistFile = shell_link.cast().map_err(|err| {
            sys_err(
                "probe_shortcut",
                format!("QueryInterface(IPersistFile) failed: {err}"),
            )
        })?;
        let lnk_wide = path_to_wide_null(&lnk_path);
        // SAFETY: `lnk_wide` 为以 NUL 结尾的有效 UTF-16 路径，`STGM(0)` 表示只读加载。
        if unsafe { persist_file.Load(PCWSTR(lnk_wide.as_ptr()), STGM(0)) }.is_err() {
            return Ok(ProbeStatus::Drifted);
        }

        const SLGP_RAWPATH_FLAG: u32 = 0x4;
        let mut target_buf = [0u16; 1024];
        let mut args_buf = [0u16; 1024];
        // SAFETY: 传入有效可写 UTF-16 缓冲区与空 WIN32_FIND_DATAW 指针读取原始目标路径与启动参数。
        let read_ok = unsafe {
            shell_link
                .GetPath(&mut target_buf, std::ptr::null_mut(), SLGP_RAWPATH_FLAG)
                .is_ok()
                && shell_link.GetArguments(&mut args_buf).is_ok()
        };
        if !read_ok {
            return Ok(ProbeStatus::Drifted);
        }

        let actual_target = decode_wide_null_buf(&target_buf);
        let actual_args = decode_wide_null_buf(&args_buf);
        let expected_target = req.target.to_string_lossy();
        let expected_args = req.arguments.as_deref().unwrap_or("");

        let target_matches = normalize_windows_target_path(&actual_target)
            .eq_ignore_ascii_case(&normalize_windows_target_path(&expected_target));
        let args_matches = actual_args.trim() == expected_args.trim();

        let aumid_matches = match resolve_effective_aumid(req) {
            Some(expected_aumid) => {
                let Ok(prop_store) = shell_link.cast::<IPropertyStore>() else {
                    return Ok(ProbeStatus::Drifted);
                };
                // SAFETY: 当前线程已完成 COM 初始化，`PKEY_AppUserModel_ID` 为有效标准属性键。
                match unsafe { prop_store.GetValue(&PKEY_AppUserModel_ID) } {
                    Ok(prop) => prop.to_string().trim() == expected_aumid.as_str(),
                    Err(_) => false,
                }
            }
            None => true,
        };

        if target_matches && args_matches && aumid_matches {
            Ok(ProbeStatus::Present)
        } else {
            Ok(ProbeStatus::Drifted)
        }
    }

    fn start_menu_roots(&self, scope: InstallScope) -> Vec<PathBuf> {
        if let Ok(programs_dir) =
            resolve_known_folder(ShortcutLocation::StartMenuProgramFolder, scope)
        {
            return vec![programs_dir];
        }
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
            }
        }
        roots
    }

    fn desktop_roots(&self, scope: InstallScope) -> Vec<PathBuf> {
        if let Ok(desktop_dir) = resolve_known_folder(ShortcutLocation::Desktop, scope) {
            return vec![desktop_dir];
        }
        let mut roots = Vec::new();
        match scope {
            InstallScope::PerUser => {
                if let Some(profile) = self.env_var("USERPROFILE")
                    && !profile.trim().is_empty()
                {
                    roots.push(PathBuf::from(profile).join("Desktop"));
                }
            }
            InstallScope::PerMachine => {
                if let Some(public_dir) = self.env_var("PUBLIC")
                    && !public_dir.trim().is_empty()
                {
                    roots.push(PathBuf::from(public_dir).join("Desktop"));
                }
            }
        }
        roots
    }

    fn refresh_shortcut_cache(&self, scope: InstallScope) -> Result<()> {
        for dir in self
            .desktop_roots(scope)
            .into_iter()
            .chain(self.start_menu_roots(scope))
        {
            if dir.exists() {
                notify_shell_dir_updated(&dir);
            }
        }
        Ok(())
    }

    fn check_cross_account_elevation_warning(&self, scope: InstallScope) -> Option<String> {
        if scope != InstallScope::PerUser || !self.is_elevated() {
            return None;
        }
        if is_cross_account_elevated() {
            return Some(
                "Per-user installation is running elevated under a different Windows account than the interactive user; shortcuts will be written to the elevated account's profile rather than the original user's desktop."
                    .to_owned(),
            );
        }
        None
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

    fn is_in_path(&self, dir: &Path, scope: InstallScope) -> Result<bool> {
        let (hive, subkey) = path_registry_location(scope);
        let existing_raw = match self.read_registry(hive, scope, subkey, "Path")? {
            Some(RegistryValue::String(s) | RegistryValue::ExpandString(s)) => s,
            _ => return Ok(false),
        };
        let target_norm = normalize_path_segment(&dir.to_string_lossy());
        Ok(existing_raw
            .split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .any(|item| normalize_path_segment(item).eq_ignore_ascii_case(&target_norm)))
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

    fn probe_file_association(&self, req: &FileAssociationRequest) -> Result<ProbeStatus> {
        let hive = RegistryHive::AutoScope;
        let scope = req.scope;
        let ext_subkey = format!(r"{CLASSES_SUBKEY_ROOT}\{}", req.extension);
        let cmd_subkey = format!(r"{CLASSES_SUBKEY_ROOT}\{}\shell\open\command", req.prog_id);

        let ext_val = match self.read_registry(hive, scope, &ext_subkey, "")? {
            Some(RegistryValue::String(s) | RegistryValue::ExpandString(s)) => Some(s),
            _ => None,
        };
        let cmd_val = match self.read_registry(hive, scope, &cmd_subkey, "")? {
            Some(RegistryValue::String(s) | RegistryValue::ExpandString(s)) => Some(s),
            _ => None,
        };

        if ext_val.is_none() && cmd_val.is_none() {
            return Ok(ProbeStatus::Missing);
        }

        let prog_matches = ext_val
            .as_deref()
            .is_some_and(|val| val.trim().eq_ignore_ascii_case(req.prog_id.trim()));
        let cmd_matches = cmd_val
            .as_deref()
            .is_some_and(|val| val.trim().eq_ignore_ascii_case(req.command.trim()));

        if prog_matches && cmd_matches {
            Ok(ProbeStatus::Present)
        } else {
            Ok(ProbeStatus::Drifted)
        }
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

    fn launch_application(&self, exe_path: &Path, working_dir: &Path) -> Result<()> {
        let exe_wide = path_to_wide_null(exe_path);
        let dir_wide = path_to_wide_null(working_dir);

        // SAFETY: 所有 PCWSTR 参数均以 NUL 结尾且在 ShellExecuteW 调用期间保持存活。
        let instance = unsafe {
            ShellExecuteW(
                None,
                w!("open"),
                PCWSTR(exe_wide.as_ptr()),
                PCWSTR::null(),
                PCWSTR(dir_wide.as_ptr()),
                SW_SHOWNORMAL,
            )
        };

        // Win32 约定：ShellExecuteW 返回值大于 32 表示成功启动目标进程；
        // 使用 "open" 动词可对 requireAdministrator 应用由 Shell 自动触发 UAC 提权并隔离 stdio 句柄。
        let code = instance.0 as isize;
        if code <= 32 {
            return Err(sys_err(
                "launch_application",
                format!(
                    "ShellExecuteW('open') failed for '{}' with code {code}",
                    exe_path.display()
                ),
            ));
        }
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
            for &[lang, cp] in raw.as_chunks::<2>().0 {
                lang_pairs.push((lang, cp));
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
                    let slice =
                        core::slice::from_raw_parts(val_ptr.cast::<u16>(), val_len as usize);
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
                if let Some(stdout) = child.stdout.take() {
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

/// 规范化 Windows 快捷方式目标路径，消除 8.3 短路径（如 `RUNNER~1`）与 `\\?\` 前缀差异。
fn normalize_windows_target_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let resolved = match fs::canonicalize(trimmed) {
        Ok(p) => p.to_string_lossy().into_owned(),
        Err(_) => trimmed.to_owned(),
    };
    let stripped = if let Some(unc) = resolved.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else if let Some(dos) = resolved.strip_prefix(r"\\?\") {
        dos.to_owned()
    } else {
        resolved
    };
    normalize_path_segment(&stripped)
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

/// 判断 `symlink_metadata` 对应的路径条目是否为符号链接或 NTFS 重解析点（含 Junction）。
fn is_reparse_or_symlink(meta: &fs::Metadata) -> bool {
    meta.file_type().is_symlink() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0
}

/// 仅解除符号链接或 NTFS 重解析点本身而不跟随目标（Windows 目录符号链接/Junction 必须用 `remove_dir`）。
fn remove_reparse_point_no_follow(path: &Path, meta: &fs::Metadata) -> std::io::Result<()> {
    clear_readonly_attribute(path);
    if (meta.file_attributes() & FILE_ATTRIBUTE_DIRECTORY.0) != 0 || meta.file_type().is_dir() {
        fs::remove_dir(path)
    } else {
        fs::remove_file(path)
    }
}

/// 递归清除只读属性并删除目录树（遇重解析点/符号链接仅移除链接本身，不递归进入目标目录）。
fn remove_dir_all_clearing_readonly(path: &Path) -> std::io::Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    };
    if is_reparse_or_symlink(&meta) {
        return remove_reparse_point_no_follow(path, &meta);
    }
    clear_readonly_attribute(path);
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

/// 解析快捷方式生效的 Windows `System.AppUserModel.ID`（显式配置优先，缺省由 `app_id` 合规派生）。
fn resolve_effective_aumid(req: &ShortcutRequest) -> Option<String> {
    if let Some(explicit) = req
        .app_user_model_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(explicit.to_owned());
    }
    let trimmed_id = req.app_id.trim();
    if trimmed_id.is_empty() {
        None
    } else {
        Some(derive_default_aumid(trimmed_id))
    }
}

/// 通知 Windows Shell 刷新指定快捷方式条目及其父目录的图标与展示缓存。
fn notify_shortcut_shell_change(path: &Path, event: SHCNE_ID) {
    let path_wide = path_to_wide_null(path);
    // SAFETY: `path_wide` 以 NUL 结尾，符合 `SHCNF_PATHW` 指针约定。
    unsafe {
        SHChangeNotify(
            event,
            SHCNF_PATHW | SHCNF_FLUSHNOWAIT,
            Some(path_wide.as_ptr().cast::<c_void>()),
            None,
        );
    }
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        notify_shell_dir_updated(parent);
    }
}

/// 通知 Windows Shell 刷新指定目录的视图与图标缓存。
fn notify_shell_dir_updated(dir: &Path) {
    let dir_wide = path_to_wide_null(dir);
    // SAFETY: `dir_wide` 以 NUL 结尾，符合 `SHCNF_PATHW` 指针约定。
    unsafe {
        SHChangeNotify(
            SHCNE_UPDATEDIR,
            SHCNF_PATHW | SHCNF_FLUSHNOWAIT,
            Some(dir_wide.as_ptr().cast::<c_void>()),
            None,
        );
    }
}

/// 判断 COM `HRESULT` 是否源于瞬时文件锁定、共享违例或访问拒绝（适合短退避重试）。
fn is_retryable_hresult(hr: HRESULT) -> bool {
    const E_ACCESS_DENIED_U32: u32 = 0x8007_0005;
    const E_SHARING_VIOLATION_U32: u32 = 0x8007_0020;
    const E_LOCK_VIOLATION_U32: u32 = 0x8007_0021;
    const STG_E_ACCESS_DENIED_U32: u32 = 0x8003_0005;
    const STG_E_SHARE_VIOLATION_U32: u32 = 0x8003_0020;
    const STG_E_LOCK_VIOLATION_U32: u32 = 0x8003_0021;

    matches!(
        hr.0 as u32,
        E_ACCESS_DENIED_U32
            | E_SHARING_VIOLATION_U32
            | E_LOCK_VIOLATION_U32
            | STG_E_ACCESS_DENIED_U32
            | STG_E_SHARE_VIOLATION_U32
            | STG_E_LOCK_VIOLATION_U32
    )
}

/// 判断标准库 IO 错误是否源于 Windows 共享违例、文件锁或拒绝访问（适合短退避重试）。
fn is_retryable_io_error(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::WouldBlock
    ) || matches!(err.raw_os_error(), Some(5 | 32 | 33))
}

/// 检测当前已提权进程是否运行在与交互式登录会话不同的 Windows 账号下（Over-the-Shoulder UAC 提权）。
fn is_cross_account_elevated() -> bool {
    let mut raw_token = HANDLE::default();
    // SAFETY: `GetCurrentProcess` 返回伪句柄无需关闭，`raw_token` 为有效输出槽位。
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw_token) }.is_err() {
        return false;
    }
    let token = OwnedHandle(raw_token);

    // 优先通过 TokenLinkedToken 比较提权令牌与关联非提权令牌的 SID（精准零误报）。
    let mut linked = TOKEN_LINKED_TOKEN::default();
    let mut ret_len: u32 = 0;
    let linked_size = u32::try_from(size_of::<TOKEN_LINKED_TOKEN>()).unwrap_or(0);
    // SAFETY: `token.0` 为有效令牌句柄，`linked` 缓冲区长度精确匹配。
    let has_linked = unsafe {
        GetTokenInformation(
            token.0,
            TokenLinkedToken,
            Some((&mut linked as *mut TOKEN_LINKED_TOKEN).cast::<c_void>()),
            linked_size,
            &mut ret_len,
        )
    }
    .is_ok()
        && !linked.LinkedToken.is_invalid();

    if has_linked {
        let linked_handle = OwnedHandle(linked.LinkedToken);
        if let (Some(cur_buf), Some(linked_buf)) = (
            query_token_user_buffer(token.0),
            query_token_user_buffer(linked_handle.0),
        ) {
            // SAFETY: 两个缓冲区均由 GetTokenInformation(TokenUser) 成功填充，头部为有效 TOKEN_USER。
            let cur_sid = unsafe { (*cur_buf.as_ptr().cast::<TOKEN_USER>()).User.Sid };
            let linked_sid = unsafe { (*linked_buf.as_ptr().cast::<TOKEN_USER>()).User.Sid };
            // SAFETY: 两个 PSID 均指向对应缓冲区内的有效 SID 结构。
            return unsafe { EqualSid(cur_sid, linked_sid) }.is_err();
        }
    }

    // 回退检查：无 linked token 时（如独立管理员凭据 runas），比对交互会话用户名与当前进程 USERNAME。
    if let (Some(session_user), Ok(process_user)) = (
        query_interactive_session_username(),
        std::env::var("USERNAME"),
    ) {
        let su = session_user.trim();
        let pu = process_user.trim();
        if !su.is_empty() && !pu.is_empty() && !su.eq_ignore_ascii_case(pu) {
            return true;
        }
    }

    false
}

/// 查询指定访问令牌的 `TOKEN_USER` 原始缓冲区（保证内部 `PSID` 指针在缓冲区存活期间有效）。
fn query_token_user_buffer(token: HANDLE) -> Option<Vec<u8>> {
    let mut needed: u32 = 0;
    // SAFETY: 首次调用仅查询所需缓冲区字节数。
    let _ = unsafe { GetTokenInformation(token, TokenUser, None, 0, &mut needed) };
    if needed == 0 {
        return None;
    }
    let mut buf = vec![0u8; usize::try_from(needed).ok()?];
    // SAFETY: `buf` 长度与 `needed` 精确匹配。
    unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr().cast::<c_void>()),
            needed,
            &mut needed,
        )
    }
    .ok()?;
    Some(buf)
}

/// 查询当前 WTS 交互会话的登录用户名。
fn query_interactive_session_username() -> Option<String> {
    let mut raw_ptr = PWSTR::null();
    let mut bytes_returned: u32 = 0;
    // SAFETY: 查询当前会话用户名，成功返回的缓冲区通过 WTSFreeMemory 释放。
    unsafe {
        WTSQuerySessionInformationW(
            Some(WTS_CURRENT_SERVER_HANDLE),
            WTS_CURRENT_SESSION,
            WTSUserName,
            &mut raw_ptr,
            &mut bytes_returned,
        )
    }
    .ok()?;

    if raw_ptr.is_null() {
        return None;
    }

    // SAFETY: `raw_ptr` 为 WTSQuerySessionInformationW 返回的以 NUL 结尾的 UTF-16 字符串。
    let name = unsafe { raw_ptr.to_string() }.ok();
    // SAFETY: 释放 WTS 分配的会话信息缓冲区。
    unsafe { WTSFreeMemory(raw_ptr.0.cast::<c_void>()) };
    name
}

/// 将以 NUL 结尾的 UTF-16 缓冲区解码为 `String`。
fn decode_wide_null_buf(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use unbound_installer_core::{InstallScope, ShortcutLocation, ShortcutRequest, SystemAdapter};
    use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ID;
    use windows::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_READONLY, FILE_FLAGS_AND_ATTRIBUTES, GetFileAttributesW,
        INVALID_FILE_ATTRIBUTES, SetFileAttributesW,
    };
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile, STGM};
    use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    use windows::core::{Interface, PCWSTR};

    use super::{ComGuard, WindowsSystemAdapter, clear_readonly_attribute, path_to_wide_null};

    /// 退出作用域时兜底清理测试快捷方式文件的 RAII 守卫。
    struct TempShortcutGuard(PathBuf);

    impl Drop for TempShortcutGuard {
        fn drop(&mut self) {
            if self.0.exists() {
                clear_readonly_attribute(&self.0);
                let _ = fs::remove_file(&self.0);
            }
        }
    }

    /// 通过 Win32 COM 读取 `.lnk` 的图标索引、工作目录、参数与 `PKEY_AppUserModel_ID`。
    fn inspect_lnk_via_com(lnk_path: &Path) -> (String, String, String, i32, String) {
        let _com = ComGuard::initialize().expect("COM initialize should succeed");
        // SAFETY: 当前线程已完成 COM 初始化，CLSID_ShellLink 为系统内置进程内组件。
        let shell_link: IShellLinkW =
            unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }
                .expect("CoCreateInstance(ShellLink) should succeed");
        let persist_file: IPersistFile = shell_link
            .cast()
            .expect("QueryInterface(IPersistFile) should succeed");
        let lnk_wide = path_to_wide_null(lnk_path);
        // SAFETY: `lnk_wide` 为有效 UTF-16 NUL 结尾路径，STGM(0) 表示只读打开。
        unsafe { persist_file.Load(PCWSTR(lnk_wide.as_ptr()), STGM(0)) }
            .expect("IPersistFile::Load should succeed");

        let mut work_buf = [0u16; 1024];
        let mut args_buf = [0u16; 1024];
        let mut icon_buf = [0u16; 1024];
        let mut icon_index: i32 = -1;
        // SAFETY: 传入有效可写缓冲区及精确长度。
        unsafe {
            shell_link
                .GetWorkingDirectory(&mut work_buf)
                .expect("GetWorkingDirectory should succeed");
            shell_link
                .GetArguments(&mut args_buf)
                .expect("GetArguments should succeed");
            shell_link
                .GetIconLocation(&mut icon_buf, &mut icon_index)
                .expect("GetIconLocation should succeed");
        }

        let decode = |buf: &[u16]| -> String {
            let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            String::from_utf16_lossy(&buf[..end])
        };

        let prop_store: IPropertyStore = shell_link
            .cast()
            .expect("QueryInterface(IPropertyStore) should succeed");
        // SAFETY: 读取标准 PKEY_AppUserModel_ID 属性。
        let prop = unsafe { prop_store.GetValue(&PKEY_AppUserModel_ID) }
            .expect("IPropertyStore::GetValue(PKEY_AppUserModel_ID) should succeed");
        let aumid = prop.to_string();

        (
            decode(&work_buf),
            decode(&args_buf),
            decode(&icon_buf),
            icon_index,
            aumid,
        )
    }

    #[test]
    fn windows_shortcut_writes_aumid_icon_index_working_dir_and_removes_readonly() {
        let adapter = WindowsSystemAdapter::new();
        let temp_dir = tempfile::tempdir().expect("tempdir should succeed");
        let target_exe = temp_dir.path().join("demo.exe");
        let work_dir = temp_dir.path().join("work");
        fs::create_dir_all(&work_dir).expect("create work dir should succeed");
        fs::write(&target_exe, b"MZ_STUB").expect("write target exe should succeed");

        let unique_name = format!("UnboundShortcutTest-{}", std::process::id());
        let req = ShortcutRequest {
            app_id: "com.unbound.wintest".to_owned(),
            name: unique_name,
            target: target_exe.clone(),
            arguments: Some("--mode=test".to_owned()),
            working_dir: work_dir.clone(),
            description: Some("Win32 COM Shortcut Test".to_owned()),
            icon: Some(target_exe.clone()),
            icon_index: 2,
            app_user_model_id: Some("Unbound.WinTest.Explicit".to_owned()),
            categories: Vec::new(),
            startup_wm_class: None,
            terminal: false,
            location: ShortcutLocation::Desktop,
            scope: InstallScope::PerUser,
            program_folder: None,
        };

        let lnk_path = adapter
            .create_shortcut(&req)
            .expect("create_shortcut should succeed");
        let _guard = TempShortcutGuard(lnk_path.clone());
        assert!(lnk_path.exists());

        let (read_wd, read_args, read_icon, read_idx, read_aumid) = inspect_lnk_via_com(&lnk_path);
        assert!(
            read_wd.eq_ignore_ascii_case(&work_dir.to_string_lossy()),
            "working_dir mismatch: got '{read_wd}', expected '{}'",
            work_dir.display()
        );
        assert_eq!(read_args, "--mode=test");
        assert!(
            read_icon.eq_ignore_ascii_case(&target_exe.to_string_lossy()),
            "icon path mismatch: got '{read_icon}', expected '{}'",
            target_exe.display()
        );
        assert_eq!(read_idx, 2);
        assert_eq!(read_aumid, "Unbound.WinTest.Explicit");

        // 设为只读属性后，验证 remove_shortcut 自动清除只读位并成功删除。
        let lnk_wide = path_to_wide_null(&lnk_path);
        // SAFETY: `lnk_wide` 为有效 UTF-16 路径。
        let attrs = unsafe { GetFileAttributesW(PCWSTR(lnk_wide.as_ptr())) };
        assert_ne!(attrs, INVALID_FILE_ATTRIBUTES);
        // SAFETY: 附加 FILE_ATTRIBUTE_READONLY 标志模拟只读 `.lnk`。
        unsafe {
            SetFileAttributesW(
                PCWSTR(lnk_wide.as_ptr()),
                FILE_FLAGS_AND_ATTRIBUTES(attrs | FILE_ATTRIBUTE_READONLY.0),
            )
            .expect("SetFileAttributesW(READONLY) should succeed");
        }

        adapter
            .remove_shortcut(&lnk_path)
            .expect("remove_shortcut should clear readonly and delete");
        assert!(!lnk_path.exists());
    }

    #[test]
    fn windows_known_folder_roots_return_non_empty_paths() {
        let adapter = WindowsSystemAdapter::new();
        assert!(!adapter.start_menu_roots(InstallScope::PerUser).is_empty());
        assert!(
            !adapter
                .start_menu_roots(InstallScope::PerMachine)
                .is_empty()
        );
        assert!(!adapter.desktop_roots(InstallScope::PerUser).is_empty());
        assert!(!adapter.desktop_roots(InstallScope::PerMachine).is_empty());
        adapter
            .refresh_shortcut_cache(InstallScope::PerUser)
            .expect("refresh_shortcut_cache should succeed");
    }

    #[test]
    fn windows_launch_application_passes_working_dir_and_reports_missing_exe_error() {
        use std::time::{Duration, Instant};

        use unbound_installer_core::InstallerError;

        let adapter = WindowsSystemAdapter::new();
        let temp_dir = tempfile::tempdir().expect("tempdir should succeed");
        let work_dir = temp_dir.path().join("work_dir");
        fs::create_dir_all(&work_dir).expect("create work dir should succeed");

        let marker = temp_dir.path().join("cwd_marker.txt");
        let script = temp_dir.path().join("probe.cmd");
        fs::write(
            &script,
            format!(
                "@echo off\r\necho %CD%>\"{}\"\r\nexit /b 0\r\n",
                marker.display()
            ),
        )
        .expect("write probe script should succeed");

        adapter
            .launch_application(&script, &work_dir)
            .expect("ShellExecuteW('open') should launch probe script");

        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline && !marker.exists() {
            std::thread::sleep(Duration::from_millis(50));
        }
        let recorded = fs::read_to_string(&marker).expect("probe script should write cwd marker");
        assert!(
            recorded
                .trim()
                .eq_ignore_ascii_case(&work_dir.to_string_lossy()),
            "working_dir mismatch: got '{}', expected '{}'",
            recorded.trim(),
            work_dir.display()
        );

        let missing = temp_dir.path().join("nonexistent_app.exe");
        let err = adapter
            .launch_application(&missing, &work_dir)
            .expect_err("missing executable should return InstallerError::System");
        assert!(matches!(
            err,
            InstallerError::System { ref operation, ref detail }
                if operation == "launch_application"
                    && detail.contains("ShellExecuteW('open') failed")
        ));
    }

    #[test]
    fn windows_probe_shortcut_and_elevation_capability_behave_as_expected() {
        use unbound_installer_core::ProbeStatus;

        let adapter = WindowsSystemAdapter::new();
        assert!(adapter.supports_interactive_elevation());

        let temp_dir = tempfile::tempdir().expect("tempdir should succeed");
        let target_exe = temp_dir.path().join("probe_demo.exe");
        let other_exe = temp_dir.path().join("other_demo.exe");
        fs::write(&target_exe, b"MZ_STUB").expect("write target exe should succeed");
        fs::write(&other_exe, b"MZ_STUB").expect("write other exe should succeed");

        assert!(
            !adapter
                .is_symlink_or_reparse_point(&target_exe)
                .expect("regular file should not be reparse point")
        );
        assert!(
            !adapter
                .is_symlink_or_reparse_point(&temp_dir.path().join("missing.exe"))
                .expect("missing path should return false")
        );

        let unique_name = format!("UnboundProbeTest-{}", std::process::id());
        let mut req = ShortcutRequest {
            app_id: "com.unbound.winprobe".to_owned(),
            name: unique_name,
            target: target_exe.clone(),
            arguments: Some("--probe".to_owned()),
            working_dir: temp_dir.path().to_path_buf(),
            description: None,
            icon: None,
            icon_index: 0,
            app_user_model_id: None,
            categories: Vec::new(),
            startup_wm_class: None,
            terminal: false,
            location: ShortcutLocation::Desktop,
            scope: InstallScope::PerUser,
            program_folder: None,
        };

        assert_eq!(
            adapter.probe_shortcut(&req).expect("probe missing"),
            ProbeStatus::Missing
        );

        let lnk_path = adapter.create_shortcut(&req).expect("create_shortcut");
        let _guard = TempShortcutGuard(lnk_path);

        assert_eq!(
            adapter.probe_shortcut(&req).expect("probe present"),
            ProbeStatus::Present
        );

        // 目标或参数变化后应探测为 Drifted。
        req.target = other_exe;
        assert_eq!(
            adapter.probe_shortcut(&req).expect("probe drifted"),
            ProbeStatus::Drifted
        );
    }

    /// 创建无需管理员权限的 NTFS 目录 Junction（用于验证重解析点边界行为）。
    fn create_test_junction(link: &Path, target: &Path) {
        let link_win = link.to_string_lossy().replace('/', "\\");
        let target_win = target.to_string_lossy().replace('/', "\\");
        let output = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J", &link_win, &target_win])
            .output()
            .expect("cmd mklink /J should execute");
        assert!(
            output.status.success(),
            "cmd mklink /J should succeed for '{}' -> '{}': stdout={}, stderr={}",
            link_win,
            target_win,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }

    #[test]
    fn windows_remove_dir_all_unlinks_junction_and_dangling_junction_without_following() {
        let adapter = WindowsSystemAdapter::new();
        let temp_dir = tempfile::tempdir().expect("tempdir should succeed");

        // 1. 指向外部目录的顶层 Junction：应仅解除 Junction 本身，绝不删除外部目录内容。
        let external_dir = temp_dir.path().join("external_keep");
        fs::create_dir_all(&external_dir).expect("create external_dir");
        let sentinel = external_dir.join("sentinel.txt");
        fs::write(&sentinel, b"KEEP_WIN").expect("write sentinel");

        let top_junction = temp_dir.path().join("top_junction");
        create_test_junction(&top_junction, &external_dir);
        assert!(
            adapter
                .is_symlink_or_reparse_point(&top_junction)
                .expect("junction should be detected as reparse point")
        );
        adapter
            .remove_dir_all(&top_junction)
            .expect("remove_dir_all should unlink top-level junction");
        assert!(fs::symlink_metadata(&top_junction).is_err());
        assert_eq!(
            fs::read(&sentinel).expect("sentinel must survive"),
            b"KEEP_WIN"
        );

        // 2. 悬空 Junction（目标已被删）：不应因 Path::exists() == false 而被静默跳过。
        let transient_target = temp_dir.path().join("transient_target");
        fs::create_dir_all(&transient_target).expect("create transient_target");
        let dangling_junction = temp_dir.path().join("dangling_junction");
        create_test_junction(&dangling_junction, &transient_target);
        fs::remove_dir(&transient_target).expect("remove transient_target");
        assert!(!dangling_junction.exists());
        assert!(fs::symlink_metadata(&dangling_junction).is_ok());

        adapter
            .remove_dir_all(&dangling_junction)
            .expect("remove_dir_all should unlink dangling junction");
        assert!(fs::symlink_metadata(&dangling_junction).is_err());

        // 3. 嵌套在目录树内的 Junction（含悬空嵌套 Junction）：仅解除 Junction 本身，绝不递归外部目标。
        let tree = temp_dir.path().join("install_tree");
        let sub_dir = tree.join("sub");
        fs::create_dir_all(&sub_dir).expect("create tree");
        create_test_junction(&sub_dir.join("nested_junction"), &external_dir);
        let nested_transient_target = temp_dir.path().join("nested_transient_target");
        fs::create_dir_all(&nested_transient_target).expect("create nested_transient_target");
        let nested_dangling = sub_dir.join("nested_dangling_junction");
        create_test_junction(&nested_dangling, &nested_transient_target);
        fs::remove_dir(&nested_transient_target).expect("remove nested_transient_target");
        assert!(!nested_dangling.exists());
        assert!(fs::symlink_metadata(&nested_dangling).is_ok());
        adapter
            .remove_dir_all(&tree)
            .expect("remove_dir_all should remove tree with nested junction");
        assert!(fs::symlink_metadata(&tree).is_err());
        assert_eq!(
            fs::read(&sentinel).expect("sentinel must survive nested junction removal"),
            b"KEEP_WIN"
        );
    }

    #[test]
    fn windows_create_and_remove_shortcut_replace_reparse_point_without_following() {
        use unbound_installer_core::ProbeStatus;

        let adapter = WindowsSystemAdapter::new();
        let temp_dir = tempfile::tempdir().expect("tempdir should succeed");
        let target_exe = temp_dir.path().join("reparse_demo.exe");
        fs::write(&target_exe, b"MZ_STUB").expect("write target exe");
        let external_dir = temp_dir.path().join("external_target");
        fs::create_dir_all(&external_dir).expect("create external_dir");
        let sentinel = external_dir.join("guard.txt");
        fs::write(&sentinel, b"UNTOUCHED").expect("write sentinel");

        let unique_name = format!("UnboundReparseTest-{}", std::process::id());
        let req = ShortcutRequest {
            app_id: "com.unbound.winreparse".to_owned(),
            name: unique_name,
            target: target_exe,
            arguments: None,
            working_dir: temp_dir.path().to_path_buf(),
            description: None,
            icon: None,
            icon_index: 0,
            app_user_model_id: None,
            categories: Vec::new(),
            startup_wm_class: None,
            terminal: false,
            location: ShortcutLocation::Desktop,
            scope: InstallScope::PerUser,
            program_folder: None,
        };

        let lnk_path = adapter.expected_shortcut_paths(&req)[0].clone();
        create_test_junction(&lnk_path, &external_dir);
        let _guard = TempShortcutGuard(lnk_path.clone());

        assert_eq!(
            adapter
                .probe_shortcut(&req)
                .expect("probe junction shortcut"),
            ProbeStatus::Drifted
        );

        let created = adapter
            .create_shortcut(&req)
            .expect("create_shortcut should safely replace reparse point");
        assert_eq!(created, lnk_path);
        assert!(
            !adapter
                .is_symlink_or_reparse_point(&lnk_path)
                .expect("replaced shortcut must be a regular file")
        );
        assert_eq!(
            adapter
                .probe_shortcut(&req)
                .expect("probe repaired shortcut"),
            ProbeStatus::Present
        );
        assert_eq!(
            fs::read(&sentinel).expect("external target must remain untouched"),
            b"UNTOUCHED"
        );
    }
}
