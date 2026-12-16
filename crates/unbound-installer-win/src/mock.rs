//! 全平台可编程内存态系统适配器（`MockSystemAdapter`）与故障注入支持。
//!
//! 专为跨平台单元测试与事务引擎 LIFO 回滚验证设计，不产生任何真实操作系统副作用。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use unbound_installer_core::{
    ArpEntry, CommandOutput, FileAssociationRequest, InstallScope, InstallerError, ProbeStatus,
    RegistryHive, RegistryValue, Result, ShortcutLocation, ShortcutRequest, SizeScanReport,
    SystemAdapter,
};

/// 默认模拟可用磁盘空间（10 GiB）。
const DEFAULT_DISK_SPACE_BYTES: u64 = 10 * 1024 * 1024 * 1024;

/// 默认模拟当前安装程序可执行文件路径。
const DEFAULT_CURRENT_EXE: &str = "C:/Temp/unbound-setup.exe";

/// 外部钩子命令处理回调类型别名。
pub type CommandHandler =
    Arc<dyn Fn(&str, &[String], Option<&Path>) -> Result<CommandOutput> + Send + Sync>;

/// 同步提权执行（`run_elevated_and_wait`）回调类型别名。
pub type ElevatedRunHandler = Arc<dyn Fn(&[String]) -> Result<u32> + Send + Sync>;

/// 单次已执行外部命令的审计记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutedCommand {
    /// 被执行的程序路径或名称。
    pub program: String,
    /// 传入的命令行参数列表。
    pub args: Vec<String>,
    /// 执行时的工作目录。
    pub working_dir: Option<PathBuf>,
}

/// 内存注册表复合键（已将 `AutoScope` 解析为具体根键）。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct RegistryKey {
    hive: u8,
    subkey: String,
    value_name: String,
}

impl RegistryKey {
    /// 按根键、作用域、子键与值名构造规范化内存注册表键。
    fn new(hive: RegistryHive, scope: InstallScope, subkey: &str, value_name: &str) -> Self {
        let resolved = hive.resolve(scope);
        let hive_id = match resolved {
            RegistryHive::CurrentUser => 0,
            RegistryHive::LocalMachine => 1,
            RegistryHive::AutoScope => 0,
        };
        Self {
            hive: hive_id,
            subkey: normalize_registry_subkey(subkey),
            value_name: value_name.to_owned(),
        }
    }
}

/// 可编程故障注入配置，用于精准触发各阶段失败以验证 `InstallEngine` 的 LIFO 回滚。
///
/// 每次命中的注入点在返回错误后会自动消费（disarm），避免阻断随后的事务回滚清理流程。
#[derive(Debug, Clone, Default)]
pub struct FaultInjection {
    /// 当写入文件的路径包含指定子串时触发失败。
    pub fail_on_write_path: Option<String>,
    /// 在第 N 次文件写入（从 1 开始计数）时触发失败。
    pub fail_on_nth_write: Option<usize>,
    /// 创建快捷方式时触发失败；`Some(None)` 匹配任意快捷方式，`Some(Some(name))` 仅匹配指定名称。
    pub fail_on_shortcut: Option<Option<String>>,
    /// 添加 PATH 条目时触发失败。
    pub fail_on_path_add: bool,
    /// 注册文件关联时触发失败。
    pub fail_on_file_association: bool,
    /// 注册 ARP 卸载入口时触发失败。
    pub fail_on_arp: bool,
    /// 写入注册表时触发失败；`Some(None)` 匹配任意子键，`Some(Some(substr))` 仅匹配包含该子串的子键。
    pub fail_on_registry: Option<Option<String>>,
    /// 调用提权重启时触发失败。
    pub fail_on_relaunch: bool,
    /// 调用同步提权等待时模拟用户取消 UAC（返回 `InstallerError::ElevationCancelled`）。
    pub fail_on_elevated_run_cancelled: bool,
    /// 启动目标应用程序时触发失败。
    pub fail_on_launch_application: bool,
    /// 广播环境变量变更时触发失败。
    pub fail_on_broadcast: bool,
    /// 按操作名称（如 `"write_file"`、`"register_arp"`）触发失败并附自定义错误信息。
    pub fail_on_operation: HashMap<String, String>,
}

/// `MockSystemAdapter` 内部互斥保护状态。
struct MockState {
    env_vars: HashMap<String, String>,
    files: BTreeMap<PathBuf, Vec<u8>>,
    dirs: BTreeSet<PathBuf>,
    permission_denied_paths: BTreeSet<PathBuf>,
    locked_paths: BTreeSet<PathBuf>,
    symlinks: BTreeSet<PathBuf>,
    available_disk_space: u64,
    is_elevated: bool,
    interactive_elevation_supported: bool,
    elevated_run_exit_code: u32,
    elevated_run_handler: Option<ElevatedRunHandler>,
    elevated_run_calls: Vec<Vec<String>>,
    current_executable: PathBuf,
    registry: BTreeMap<RegistryKey, RegistryValue>,
    registry_keys: BTreeSet<(u8, String)>,
    reboot_delete_paths: Vec<PathBuf>,
    reboot_delete_access_denied: bool,
    self_delete_calls: Vec<(PathBuf, PathBuf)>,
    launched_applications: Vec<(PathBuf, PathBuf)>,
    spawned_detached: Vec<ExecutedCommand>,
    waited_pids: Vec<u32>,
    orphan_cleanup_calls: Vec<PathBuf>,
    arp_entries: BTreeMap<(u8, String), ArpEntry>,
    shortcuts: BTreeMap<PathBuf, ShortcutRequest>,
    shortcut_cache_refreshes: Vec<InstallScope>,
    cross_account_elevation_warning: Option<String>,
    path_entries: HashMap<InstallScope, Vec<PathBuf>>,
    file_associations: BTreeMap<(u8, String), FileAssociationRequest>,
    broadcast_count: usize,
    running_processes: Vec<String>,
    command_results: HashMap<String, CommandOutput>,
    command_handler: Option<CommandHandler>,
    executed_commands: Vec<ExecutedCommand>,
    executable_versions: BTreeMap<PathBuf, String>,
    cli_version_probes: BTreeMap<PathBuf, String>,
    relaunch_calls: Vec<Vec<String>>,
    faults: FaultInjection,
    write_counter: usize,
}

impl MockState {
    /// 构建带 Windows 常用默认环境变量与初始状态的内存环境。
    fn new() -> Self {
        let mut env_vars = HashMap::new();
        env_vars.insert(
            "LOCALAPPDATA".to_owned(),
            "C:/Users/TestUser/AppData/Local".to_owned(),
        );
        env_vars.insert(
            "APPDATA".to_owned(),
            "C:/Users/TestUser/AppData/Roaming".to_owned(),
        );
        env_vars.insert("PROGRAMFILES".to_owned(), "C:/Program Files".to_owned());
        env_vars.insert(
            "PROGRAMFILES(X86)".to_owned(),
            "C:/Program Files (x86)".to_owned(),
        );
        env_vars.insert("USERPROFILE".to_owned(), "C:/Users/TestUser".to_owned());
        env_vars.insert("PUBLIC".to_owned(), "C:/Users/Public".to_owned());
        env_vars.insert("PROGRAMDATA".to_owned(), "C:/ProgramData".to_owned());
        env_vars.insert("TEMP".to_owned(), "C:/Temp".to_owned());
        env_vars.insert("TMP".to_owned(), "C:/Temp".to_owned());

        let current_exe = normalize_path(Path::new(DEFAULT_CURRENT_EXE));
        let mut files = BTreeMap::new();
        let mut dirs = BTreeSet::new();
        for ancestor in collect_ancestor_dirs(&current_exe) {
            dirs.insert(ancestor);
        }
        files.insert(current_exe.clone(), b"UNBOUND_SETUP_STUB".to_vec());

        let mut path_entries = HashMap::new();
        path_entries.insert(InstallScope::PerUser, Vec::new());
        path_entries.insert(InstallScope::PerMachine, Vec::new());

        Self {
            env_vars,
            files,
            dirs,
            permission_denied_paths: BTreeSet::new(),
            locked_paths: BTreeSet::new(),
            symlinks: BTreeSet::new(),
            available_disk_space: DEFAULT_DISK_SPACE_BYTES,
            is_elevated: false,
            interactive_elevation_supported: true,
            elevated_run_exit_code: 0,
            elevated_run_handler: None,
            elevated_run_calls: Vec::new(),
            current_executable: current_exe,
            registry: BTreeMap::new(),
            registry_keys: BTreeSet::new(),
            reboot_delete_paths: Vec::new(),
            reboot_delete_access_denied: false,
            self_delete_calls: Vec::new(),
            launched_applications: Vec::new(),
            spawned_detached: Vec::new(),
            waited_pids: Vec::new(),
            orphan_cleanup_calls: Vec::new(),
            arp_entries: BTreeMap::new(),
            shortcuts: BTreeMap::new(),
            shortcut_cache_refreshes: Vec::new(),
            cross_account_elevation_warning: None,
            path_entries,
            file_associations: BTreeMap::new(),
            broadcast_count: 0,
            running_processes: Vec::new(),
            command_results: HashMap::new(),
            command_handler: None,
            executed_commands: Vec::new(),
            executable_versions: BTreeMap::new(),
            cli_version_probes: BTreeMap::new(),
            relaunch_calls: Vec::new(),
            faults: FaultInjection::default(),
            write_counter: 0,
        }
    }

    /// 检查并消费通用操作名故障注入点。
    fn check_operation_fault(&mut self, operation: &str) -> Result<()> {
        if let Some(detail) = self.faults.fail_on_operation.remove(operation) {
            return Err(InstallerError::System {
                operation: operation.to_owned(),
                detail,
            });
        }
        Ok(())
    }

    /// 确保目标路径的所有祖先目录均已在内存目录集合中登记。
    fn ensure_parent_dirs(&mut self, norm_path: &Path) {
        for ancestor in collect_ancestor_dirs(norm_path) {
            self.dirs.insert(ancestor);
        }
    }
}

/// 线程安全的全平台内存模拟系统适配器，完整实现 [`SystemAdapter`]。
pub struct MockSystemAdapter {
    state: Mutex<MockState>,
}

impl Default for MockSystemAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl MockSystemAdapter {
    /// 创建一个预置常用 Windows 环境变量的内存态系统适配器。
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: Mutex::new(MockState::new()),
        }
    }

    /// 获取内部互斥锁（容忍毒锁以保证测试断言不二次 panic）。
    fn lock(&self) -> std::sync::MutexGuard<'_, MockState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// 设置或覆盖内存环境变量。
    pub fn set_env_var(&self, name: impl Into<String>, value: impl Into<String>) {
        self.lock().env_vars.insert(name.into(), value.into());
    }

    /// 配置模拟的磁盘可用空间（字节）。
    pub fn set_available_disk_space(&self, bytes: u64) {
        self.lock().available_disk_space = bytes;
    }

    /// 配置模拟的管理员提权状态。
    pub fn set_elevated(&self, elevated: bool) {
        self.lock().is_elevated = elevated;
    }

    /// 配置当前模拟运行中的进程名列表。
    pub fn set_running_processes(&self, names: Vec<String>) {
        self.lock().running_processes = names;
    }

    /// 配置当前安装程序可执行文件路径并写入内存占位文件。
    pub fn set_current_executable(&self, path: impl AsRef<Path>, content: Vec<u8>) {
        let mut state = self.lock();
        let norm = normalize_path(path.as_ref());
        state.ensure_parent_dirs(&norm);
        state.files.insert(norm.clone(), content);
        state.current_executable = norm;
    }

    /// 预置内存文件（不计入故障注入的写入计数器）。
    /// 标记指定路径在扫描体积或列举目录时模拟 `PermissionDenied`（链式构造）。
    #[must_use]
    pub fn with_permission_denied(self, path: impl AsRef<Path>) -> Self {
        self.add_permission_denied(path);
        self
    }

    /// 标记指定路径在扫描体积或列举目录时模拟 `PermissionDenied`。
    pub fn add_permission_denied(&self, path: impl AsRef<Path>) {
        let mut state = self.lock();
        let norm = normalize_path(path.as_ref());
        state.ensure_parent_dirs(&norm);
        state.dirs.insert(norm.clone());
        state.permission_denied_paths.insert(norm);
    }

    /// 标记指定路径为符号链接或目录联接，体积扫描时自动跳过以防循环（链式构造）。
    #[must_use]
    pub fn with_symlink(self, path: impl AsRef<Path>) -> Self {
        self.add_symlink(path);
        self
    }

    /// 标记指定路径为符号链接或目录联接，体积扫描时自动跳过以防循环。
    pub fn add_symlink(&self, path: impl AsRef<Path>) {
        let mut state = self.lock();
        let norm = normalize_path(path.as_ref());
        state.ensure_parent_dirs(&norm);
        state.symlinks.insert(norm);
    }

    pub fn seed_file(&self, path: impl AsRef<Path>, content: impl Into<Vec<u8>>) {
        let mut state = self.lock();
        let norm = normalize_path(path.as_ref());
        state.ensure_parent_dirs(&norm);
        state.files.insert(norm, content.into());
    }

    /// 预置指定可执行文件路径的 PE 版本元数据（模拟 Windows `VS_VERSION_INFO` 读取结果）。
    pub fn set_executable_version(&self, path: impl Into<PathBuf>, version: impl Into<String>) {
        let norm = normalize_path(&path.into());
        self.lock().executable_versions.insert(norm, version.into());
    }

    /// 预置指定可执行文件路径执行 CLI 版本探测时的标准输出（模拟 `exe --version`）。
    pub fn set_cli_version_probe(&self, path: impl Into<PathBuf>, stdout: impl Into<String>) {
        let norm = normalize_path(&path.into());
        self.lock().cli_version_probes.insert(norm, stdout.into());
    }

    /// 预置指定外部命令的返回结果。
    pub fn set_command_output(&self, program: impl Into<String>, output: CommandOutput) {
        self.lock().command_results.insert(program.into(), output);
    }

    /// 注册自定义外部命令执行回调。
    pub fn set_command_handler(&self, handler: CommandHandler) {
        self.lock().command_handler = Some(handler);
    }

    /// 整体替换当前的故障注入配置。
    pub fn set_fault_injection(&self, faults: FaultInjection) {
        self.lock().faults = faults;
    }

    /// 清除所有待触发的故障注入点并重置写入计数器。
    pub fn clear_faults(&self) {
        let mut state = self.lock();
        state.faults = FaultInjection::default();
        state.write_counter = 0;
    }

    /// 便捷配置：在写入包含指定子串的路径时注入失败。
    pub fn inject_fail_on_write_path(&self, pattern: impl Into<String>) {
        self.lock().faults.fail_on_write_path = Some(pattern.into());
    }

    /// 便捷配置：在第 N 次写入文件时注入失败（从 1 开始计数）。
    pub fn inject_fail_on_nth_write(&self, nth: usize) {
        self.lock().faults.fail_on_nth_write = Some(nth);
    }

    /// 便捷配置：创建快捷方式时注入失败（`None` 表示任意快捷方式）。
    pub fn inject_fail_on_shortcut(&self, shortcut_name: Option<String>) {
        self.lock().faults.fail_on_shortcut = Some(shortcut_name);
    }

    /// 便捷配置：添加 PATH 条目时注入失败。
    pub fn inject_fail_on_path_add(&self) {
        self.lock().faults.fail_on_path_add = true;
    }

    /// 便捷配置：注册文件关联时注入失败。
    pub fn inject_fail_on_file_association(&self) {
        self.lock().faults.fail_on_file_association = true;
    }

    /// 便捷配置：注册 ARP 卸载项时注入失败。
    pub fn inject_fail_on_arp(&self) {
        self.lock().faults.fail_on_arp = true;
    }

    /// 便捷配置：写入注册表时注入失败（`None` 表示任意子键）。
    pub fn inject_fail_on_registry(&self, subkey_pattern: Option<String>) {
        self.lock().faults.fail_on_registry = Some(subkey_pattern);
    }

    /// 便捷配置：启动目标应用程序时注入失败。
    pub fn inject_fail_on_launch_application(&self) {
        self.lock().faults.fail_on_launch_application = true;
    }

    /// 便捷配置：按操作名注入自定义失败。
    pub fn inject_fail_on_operation(
        &self,
        operation: impl Into<String>,
        detail: impl Into<String>,
    ) {
        self.lock()
            .faults
            .fail_on_operation
            .insert(operation.into(), detail.into());
    }

    /// 返回当前内存文件系统的全部文件快照（键为规范化路径）。
    #[must_use]
    pub fn files(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        self.lock().files.clone()
    }

    /// 返回当前内存文件系统的全部目录快照。
    #[must_use]
    pub fn dirs(&self) -> Vec<PathBuf> {
        self.lock().dirs.iter().cloned().collect()
    }

    /// 返回当前已注册的全部 ARP 卸载条目列表。
    #[must_use]
    pub fn arp_entries(&self) -> Vec<ArpEntry> {
        self.lock().arp_entries.values().cloned().collect()
    }

    /// 按作用域与 `app_id` 查询单个 ARP 条目。
    #[must_use]
    pub fn arp_entry(&self, scope: InstallScope, app_id: &str) -> Option<ArpEntry> {
        self.lock()
            .arp_entries
            .get(&(scope_id(scope), app_id.to_owned()))
            .cloned()
    }

    /// 返回当前已创建的全部快捷方式记录（键为快捷方式文件路径）。
    #[must_use]
    pub fn shortcuts(&self) -> BTreeMap<PathBuf, ShortcutRequest> {
        self.lock().shortcuts.clone()
    }

    /// 返回指定作用域下的 PATH 条目列表。
    #[must_use]
    pub fn path_entries(&self, scope: InstallScope) -> Vec<PathBuf> {
        self.lock()
            .path_entries
            .get(&scope)
            .cloned()
            .unwrap_or_default()
    }

    /// 返回当前已注册的全部文件扩展名关联列表。
    #[must_use]
    pub fn file_associations(&self) -> Vec<FileAssociationRequest> {
        self.lock().file_associations.values().cloned().collect()
    }

    /// 读取当前内存注册表中指定位置的键值快照。
    #[must_use]
    pub fn registry_value(
        &self,
        hive: RegistryHive,
        scope: InstallScope,
        subkey: &str,
        value_name: &str,
    ) -> Option<RegistryValue> {
        let key = RegistryKey::new(hive, scope, subkey, value_name);
        self.lock().registry.get(&key).cloned()
    }

    /// 返回当前内存注册表中的总条目数。
    #[must_use]
    pub fn registry_len(&self) -> usize {
        self.lock().registry.len()
    }

    /// 返回环境变量变更广播的累计调用次数。
    #[must_use]
    pub fn broadcast_count(&self) -> usize {
        self.lock().broadcast_count
    }

    /// 返回按调用顺序记录的全部外部钩子命令列表。
    #[must_use]
    pub fn executed_commands(&self) -> Vec<ExecutedCommand> {
        self.lock().executed_commands.clone()
    }

    /// 返回按调用顺序记录的全部提权重启参数列表。
    #[must_use]
    pub fn relaunch_calls(&self) -> Vec<Vec<String>> {
        self.lock().relaunch_calls.clone()
    }

    /// 标记指定路径模拟被外部进程锁定（删除时返回 PermissionDenied）。
    pub fn add_locked_path(&self, path: impl AsRef<Path>) {
        let mut state = self.lock();
        let norm = normalize_path(path.as_ref());
        state.locked_paths.insert(norm);
    }

    /// 配置 `schedule_delete_on_reboot` 是否模拟非管理员 `ERROR_ACCESS_DENIED` 返回 `Ok(false)`。
    pub fn set_reboot_delete_access_denied(&self, denied: bool) {
        self.lock().reboot_delete_access_denied = denied;
    }

    /// 预置已存在的注册表子键（不含任何值，用于测试安装前已存在的父键不被误记为新建键）。
    pub fn seed_registry_key(&self, hive: RegistryHive, scope: InstallScope, subkey: &str) {
        let mut state = self.lock();
        let hive_id = resolve_mock_hive_id(hive, scope);
        for level in collect_mock_registry_chain(subkey) {
            state.registry_keys.insert((hive_id, level));
        }
    }

    /// 查询当前内存注册表中指定子键是否存在。
    #[must_use]
    pub fn has_registry_key(&self, hive: RegistryHive, scope: InstallScope, subkey: &str) -> bool {
        let state = self.lock();
        let hive_id = resolve_mock_hive_id(hive, scope);
        let norm = normalize_registry_subkey(subkey).to_ascii_lowercase();
        state.registry_keys.contains(&(hive_id, norm))
    }

    /// 返回所有登记为下次重启删除的路径列表。
    #[must_use]
    pub fn reboot_delete_paths(&self) -> Vec<PathBuf> {
        self.lock().reboot_delete_paths.clone()
    }

    /// 返回所有 `schedule_self_delete` 调用记录 `(exe_path, install_dir)`。
    #[must_use]
    pub fn self_delete_calls(&self) -> Vec<(PathBuf, PathBuf)> {
        self.lock().self_delete_calls.clone()
    }

    /// 返回按调用顺序记录的全部 `launch_application` 调用 `(exe_path, working_dir)`。
    #[must_use]
    pub fn launched_applications(&self) -> Vec<(PathBuf, PathBuf)> {
        self.lock().launched_applications.clone()
    }

    /// 返回所有通过 `spawn_detached` 拉起的后台进程记录。
    #[must_use]
    pub fn spawned_detached(&self) -> Vec<ExecutedCommand> {
        self.lock().spawned_detached.clone()
    }

    /// 返回所有通过 `wait_for_process_exit` 等待过的 PID 列表。
    #[must_use]
    pub fn waited_pids(&self) -> Vec<u32> {
        self.lock().waited_pids.clone()
    }

    /// 返回所有通过 `schedule_orphan_self_cleanup` 登记自清理的路径列表。
    #[must_use]
    pub fn orphan_cleanup_calls(&self) -> Vec<PathBuf> {
        self.lock().orphan_cleanup_calls.clone()
    }

    /// 配置模拟的异账号 UAC 提权 `PerUser` 诊断告警。
    pub fn set_cross_account_elevation_warning(&self, warning: Option<String>) {
        self.lock().cross_account_elevation_warning = warning;
    }

    /// 返回按调用顺序记录的全部快捷方式缓存刷新作用域列表。
    #[must_use]
    pub fn shortcut_cache_refreshes(&self) -> Vec<InstallScope> {
        self.lock().shortcut_cache_refreshes.clone()
    }

    /// 配置是否支持交互式弹窗提权（链式构造，默认 `true`）。
    #[must_use]
    pub fn with_interactive_elevation_supported(self, supported: bool) -> Self {
        self.lock().interactive_elevation_supported = supported;
        self
    }

    /// 动态设置是否支持交互式弹窗提权。
    pub fn set_interactive_elevation_supported(&self, supported: bool) {
        self.lock().interactive_elevation_supported = supported;
    }

    /// 配置默认 `run_elevated_and_wait` 返回的提权子进程退出码。
    pub fn set_elevated_run_exit_code(&self, exit_code: u32) {
        self.lock().elevated_run_exit_code = exit_code;
    }

    /// 注入一次性的 UAC 取消错误，使下一次 `run_elevated_and_wait` 返回 `ElevationCancelled`。
    pub fn inject_elevation_cancelled(&self) {
        self.lock().faults.fail_on_elevated_run_cancelled = true;
    }

    /// 配置自定义 `run_elevated_and_wait` 回调处理器（用于模拟提权子进程副作用）。
    pub fn set_elevated_run_handler(&self, handler: ElevatedRunHandler) {
        self.lock().elevated_run_handler = Some(handler);
    }

    /// 返回按调用顺序记录的全部 `run_elevated_and_wait` 参数列表。
    #[must_use]
    pub fn elevated_run_calls(&self) -> Vec<Vec<String>> {
        self.lock().elevated_run_calls.clone()
    }
}

impl SystemAdapter for MockSystemAdapter {
    fn env_var(&self, name: &str) -> Option<String> {
        let state = self.lock();
        if let Some(val) = state.env_vars.get(name) {
            return Some(val.clone());
        }
        // Windows 环境变量名大小写不敏感，做回退匹配。
        state
            .env_vars
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.clone())
    }

    fn available_disk_space(&self, _path: &Path) -> Result<u64> {
        let mut state = self.lock();
        state.check_operation_fault("available_disk_space")?;
        Ok(state.available_disk_space)
    }

    fn is_elevated(&self) -> bool {
        self.lock().is_elevated
    }

    fn relaunch_elevated(&self, args: &[String]) -> Result<()> {
        let mut state = self.lock();
        state.check_operation_fault("relaunch_elevated")?;
        if state.faults.fail_on_relaunch {
            state.faults.fail_on_relaunch = false;
            return Err(InstallerError::System {
                operation: "relaunch_elevated".to_owned(),
                detail: "injected relaunch_elevated failure".to_owned(),
            });
        }
        state.relaunch_calls.push(args.to_vec());
        Ok(())
    }

    fn supports_interactive_elevation(&self) -> bool {
        self.lock().interactive_elevation_supported
    }

    fn run_elevated_and_wait(&self, args: &[String]) -> Result<u32> {
        let (handler, exit_code) = {
            let mut state = self.lock();
            state.check_operation_fault("run_elevated_and_wait")?;
            if !state.interactive_elevation_supported {
                return Err(InstallerError::System {
                    operation: "run_elevated_and_wait".to_owned(),
                    detail: "interactive elevation is not supported on this platform".to_owned(),
                });
            }
            state.elevated_run_calls.push(args.to_vec());
            if state.faults.fail_on_elevated_run_cancelled {
                state.faults.fail_on_elevated_run_cancelled = false;
                return Err(InstallerError::ElevationCancelled);
            }
            (
                state.elevated_run_handler.clone(),
                state.elevated_run_exit_code,
            )
        };
        if let Some(callback) = handler {
            callback(args)
        } else {
            Ok(exit_code)
        }
    }

    fn is_symlink_or_reparse_point(&self, path: &Path) -> Result<bool> {
        let mut state = self.lock();
        state.check_operation_fault("is_symlink_or_reparse_point")?;
        let norm = normalize_path(path);
        Ok(state.symlinks.contains(&norm))
    }

    fn create_dir_all(&self, path: &Path) -> Result<()> {
        let mut state = self.lock();
        state.check_operation_fault("create_dir_all")?;
        let norm = normalize_path(path);
        for ancestor in collect_ancestor_dirs(&norm) {
            state.dirs.insert(ancestor);
        }
        state.dirs.insert(norm);
        Ok(())
    }

    fn remove_dir(&self, path: &Path) -> Result<()> {
        let mut state = self.lock();
        state.check_operation_fault("remove_dir")?;
        let norm = normalize_path(path);
        if !state.dirs.contains(&norm) {
            return Err(InstallerError::Io(io::Error::new(
                io::ErrorKind::NotFound,
                format!("directory not found: {}", norm.display()),
            )));
        }
        let has_children = state
            .files
            .keys()
            .any(|p| p != &norm && path_is_strict_descendant(p, &norm))
            || state
                .dirs
                .iter()
                .any(|d| d != &norm && path_is_strict_descendant(d, &norm));
        if has_children {
            return Err(InstallerError::Io(io::Error::new(
                io::ErrorKind::DirectoryNotEmpty,
                format!("directory is not empty: {}", norm.display()),
            )));
        }
        state.dirs.remove(&norm);
        Ok(())
    }

    fn remove_dir_all(&self, path: &Path) -> Result<()> {
        let mut state = self.lock();
        state.check_operation_fault("remove_dir_all")?;
        let norm = normalize_path(path);
        if state
            .locked_paths
            .iter()
            .any(|locked| locked == &norm || path_is_strict_descendant(locked, &norm))
        {
            return Err(InstallerError::Io(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("directory contains locked entry: {}", norm.display()),
            )));
        }
        state
            .files
            .retain(|p, _| p != &norm && !path_is_strict_descendant(p, &norm));
        state
            .dirs
            .retain(|d| d != &norm && !path_is_strict_descendant(d, &norm));
        Ok(())
    }

    fn path_exists(&self, path: &Path) -> bool {
        let state = self.lock();
        let norm = normalize_path(path);
        state.files.contains_key(&norm) || state.dirs.contains(&norm)
    }

    fn is_dir(&self, path: &Path) -> bool {
        let state = self.lock();
        let norm = normalize_path(path);
        state.dirs.contains(&norm)
    }

    fn read_file(&self, path: &Path) -> Result<Vec<u8>> {
        let mut state = self.lock();
        state.check_operation_fault("read_file")?;
        let norm = normalize_path(path);
        state.files.get(&norm).cloned().ok_or_else(|| {
            InstallerError::Io(io::Error::new(
                io::ErrorKind::NotFound,
                format!("file not found: {}", norm.display()),
            ))
        })
    }

    fn write_file(&self, path: &Path, content: &[u8]) -> Result<()> {
        let mut state = self.lock();
        state.check_operation_fault("write_file")?;
        let norm = normalize_path(path);
        state.write_counter += 1;

        if let Some(nth) = state.faults.fail_on_nth_write
            && state.write_counter == nth
        {
            state.faults.fail_on_nth_write = None;
            return Err(InstallerError::System {
                operation: "write_file".to_owned(),
                detail: format!("injected failure on write #{nth} for {}", norm.display()),
            });
        }

        if let Some(pattern) = state.faults.fail_on_write_path.clone() {
            let norm_str = norm.to_string_lossy();
            let norm_pattern = pattern.replace('\\', "/");
            if norm_str.contains(&norm_pattern) {
                state.faults.fail_on_write_path = None;
                return Err(InstallerError::System {
                    operation: "write_file".to_owned(),
                    detail: format!("injected write failure matching '{pattern}'"),
                });
            }
        }

        state.ensure_parent_dirs(&norm);
        state.files.insert(norm, content.to_vec());
        Ok(())
    }

    fn copy_file(&self, from: &Path, to: &Path) -> Result<()> {
        let mut state = self.lock();
        state.check_operation_fault("copy_file")?;
        let norm_from = normalize_path(from);
        let norm_to = normalize_path(to);
        let bytes = state.files.get(&norm_from).cloned().ok_or_else(|| {
            InstallerError::Io(io::Error::new(
                io::ErrorKind::NotFound,
                format!("source file not found: {}", norm_from.display()),
            ))
        })?;
        state.ensure_parent_dirs(&norm_to);
        state.files.insert(norm_to, bytes);
        Ok(())
    }

    fn rename_file(&self, from: &Path, to: &Path) -> Result<()> {
        let mut state = self.lock();
        state.check_operation_fault("rename_file")?;
        let norm_from = normalize_path(from);
        let norm_to = normalize_path(to);
        if state.permission_denied_paths.contains(&norm_from)
            || state.permission_denied_paths.contains(&norm_to)
            || state.locked_paths.contains(&norm_from)
            || state.locked_paths.contains(&norm_to)
        {
            return Err(InstallerError::Io(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "permission denied renaming {} -> {}",
                    norm_from.display(),
                    norm_to.display()
                ),
            )));
        }
        let Some(bytes) = state.files.remove(&norm_from) else {
            return Err(InstallerError::Io(io::Error::new(
                io::ErrorKind::NotFound,
                format!("file not found: {}", norm_from.display()),
            )));
        };
        state.ensure_parent_dirs(&norm_to);
        state.files.insert(norm_to, bytes);
        Ok(())
    }

    fn remove_file(&self, path: &Path) -> Result<()> {
        let mut state = self.lock();
        state.check_operation_fault("remove_file")?;
        let norm = normalize_path(path);
        if state.locked_paths.contains(&norm) {
            return Err(InstallerError::Io(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("file is locked by another process: {}", norm.display()),
            )));
        }
        if state.files.remove(&norm).is_none() {
            return Err(InstallerError::Io(io::Error::new(
                io::ErrorKind::NotFound,
                format!("file not found: {}", norm.display()),
            )));
        }
        Ok(())
    }

    fn current_executable(&self) -> Result<PathBuf> {
        let mut state = self.lock();
        state.check_operation_fault("current_executable")?;
        Ok(state.current_executable.clone())
    }

    fn list_dir_entries(&self, dir: &Path) -> Result<Vec<PathBuf>> {
        let mut state = self.lock();
        state.check_operation_fault("list_dir_entries")?;
        let norm = normalize_path(dir);
        if state.permission_denied_paths.contains(&norm) {
            return Err(InstallerError::Io(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("permission denied listing directory: {}", norm.display()),
            )));
        }
        if !state.dirs.contains(&norm) {
            return Ok(Vec::new());
        }
        let mut children = BTreeSet::new();
        for file_path in state.files.keys() {
            if file_path.parent() == Some(norm.as_path()) {
                children.insert(file_path.clone());
            }
        }
        for sub_dir in &state.dirs {
            if sub_dir.parent() == Some(norm.as_path()) {
                children.insert(sub_dir.clone());
            }
        }
        for link in &state.symlinks {
            if link.parent() == Some(norm.as_path()) {
                children.insert(link.clone());
            }
        }
        Ok(children.into_iter().collect())
    }

    fn scan_size_report(&self, path: &Path, exclude: &[PathBuf]) -> SizeScanReport {
        let state = self.lock();
        let norm = normalize_path(path);
        let norm_excludes: Vec<PathBuf> = exclude.iter().map(|p| normalize_path(p)).collect();
        let mut report = SizeScanReport::default();

        if norm_excludes
            .iter()
            .any(|ex| unbound_installer_core::traits::path_is_within(&norm, ex))
        {
            return report;
        }
        if state
            .symlinks
            .iter()
            .any(|link| unbound_installer_core::traits::path_is_within(&norm, link))
        {
            return report;
        }

        // 记录命中当前扫描范围且未被排除的权限拒绝路径。
        for denied in &state.permission_denied_paths {
            if unbound_installer_core::traits::path_is_within(denied, &norm)
                && !norm_excludes
                    .iter()
                    .any(|ex| unbound_installer_core::traits::path_is_within(denied, ex))
                && !state
                    .symlinks
                    .iter()
                    .any(|link| unbound_installer_core::traits::path_is_within(denied, link))
            {
                report.skipped_entries += 1;
                report.warnings.push(format!(
                    "skipped '{}' due to simulated permission denied",
                    denied.display()
                ));
            }
        }

        for (file_path, data) in &state.files {
            if !unbound_installer_core::traits::path_is_within(file_path, &norm) {
                continue;
            }
            if norm_excludes
                .iter()
                .any(|ex| unbound_installer_core::traits::path_is_within(file_path, ex))
            {
                continue;
            }
            if state
                .symlinks
                .iter()
                .any(|link| unbound_installer_core::traits::path_is_within(file_path, link))
            {
                continue;
            }
            if state
                .permission_denied_paths
                .iter()
                .any(|denied| unbound_installer_core::traits::path_is_within(file_path, denied))
            {
                continue;
            }
            report.bytes = report.bytes.saturating_add(data.len() as u64);
        }

        report
    }

    fn dir_size_bytes(&self, path: &Path) -> Result<u64> {
        {
            let mut state = self.lock();
            state.check_operation_fault("dir_size_bytes")?;
        }
        Ok(self.scan_size_report(path, &[]).bytes)
    }

    fn read_registry(
        &self,
        hive: RegistryHive,
        scope: InstallScope,
        subkey: &str,
        value_name: &str,
    ) -> Result<Option<RegistryValue>> {
        let mut state = self.lock();
        state.check_operation_fault("read_registry")?;
        let key = RegistryKey::new(hive, scope, subkey, value_name);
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
        let mut state = self.lock();
        state.check_operation_fault("write_registry")?;

        if let Some(filter) = state.faults.fail_on_registry.clone() {
            let matched = match filter {
                None => true,
                Some(ref pat) => {
                    normalize_registry_subkey(subkey).contains(&normalize_registry_subkey(pat))
                }
            };
            if matched {
                state.faults.fail_on_registry = None;
                return Err(InstallerError::System {
                    operation: "write_registry".to_owned(),
                    detail: format!("injected registry failure on '{subkey}\\{value_name}'"),
                });
            }
        }

        let hive_id = resolve_mock_hive_id(hive, scope);
        for level in collect_mock_registry_chain(subkey) {
            state.registry_keys.insert((hive_id, level));
        }
        let key = RegistryKey::new(hive, scope, subkey, value_name);
        state.registry.insert(key, value.clone());
        Ok(())
    }

    fn delete_registry_value(
        &self,
        hive: RegistryHive,
        scope: InstallScope,
        subkey: &str,
        value_name: &str,
    ) -> Result<()> {
        let mut state = self.lock();
        state.check_operation_fault("delete_registry_value")?;
        let key = RegistryKey::new(hive, scope, subkey, value_name);
        state.registry.remove(&key);
        Ok(())
    }

    fn delete_registry_key(
        &self,
        hive: RegistryHive,
        scope: InstallScope,
        subkey: &str,
    ) -> Result<()> {
        let mut state = self.lock();
        state.check_operation_fault("delete_registry_key")?;
        let resolved = hive.resolve(scope);
        let hive_id = match resolved {
            RegistryHive::CurrentUser | RegistryHive::AutoScope => 0,
            RegistryHive::LocalMachine => 1,
        };
        let norm_subkey = normalize_registry_subkey(subkey);
        let prefix = format!("{norm_subkey}\\");
        let norm_lower = norm_subkey.to_ascii_lowercase();
        let prefix_lower = format!("{norm_lower}\\");
        state.registry.retain(|k, _| {
            !(k.hive == hive_id && (k.subkey == norm_subkey || k.subkey.starts_with(&prefix)))
        });
        state.registry_keys.retain(|(h, k)| {
            !(*h == hive_id && (k == &norm_lower || k.starts_with(&prefix_lower)))
        });
        Ok(())
    }

    fn registry_key_exists(
        &self,
        hive: RegistryHive,
        scope: InstallScope,
        subkey: &str,
    ) -> Result<bool> {
        let mut state = self.lock();
        state.check_operation_fault("registry_key_exists")?;
        let hive_id = resolve_mock_hive_id(hive, scope);
        let norm = normalize_registry_subkey(subkey).to_ascii_lowercase();
        Ok(state.registry_keys.contains(&(hive_id, norm)))
    }

    fn delete_registry_key_if_empty(
        &self,
        hive: RegistryHive,
        scope: InstallScope,
        subkey: &str,
    ) -> Result<bool> {
        let mut state = self.lock();
        state.check_operation_fault("delete_registry_key_if_empty")?;
        let hive_id = resolve_mock_hive_id(hive, scope);
        let norm = normalize_registry_subkey(subkey).to_ascii_lowercase();
        let child_prefix = format!("{norm}\\");
        let has_values = state
            .registry
            .keys()
            .any(|k| k.hive == hive_id && k.subkey.to_ascii_lowercase() == norm);
        let has_subkeys = state
            .registry_keys
            .iter()
            .any(|(h, k)| *h == hive_id && k.starts_with(&child_prefix));
        if has_values || has_subkeys {
            return Ok(false);
        }
        Ok(state.registry_keys.remove(&(hive_id, norm)))
    }

    fn register_arp(&self, entry: &ArpEntry) -> Result<()> {
        let mut state = self.lock();
        state.check_operation_fault("register_arp")?;
        if state.faults.fail_on_arp {
            state.faults.fail_on_arp = false;
            return Err(InstallerError::System {
                operation: "register_arp".to_owned(),
                detail: format!("injected ARP failure for '{}'", entry.app_id),
            });
        }
        state
            .arp_entries
            .insert((scope_id(entry.scope), entry.app_id.clone()), entry.clone());
        Ok(())
    }

    fn unregister_arp(&self, app_id: &str, scope: InstallScope) -> Result<()> {
        let mut state = self.lock();
        state.check_operation_fault("unregister_arp")?;
        state
            .arp_entries
            .remove(&(scope_id(scope), app_id.to_owned()));
        Ok(())
    }

    fn find_installed_location(
        &self,
        app_id: &str,
        scope: InstallScope,
    ) -> Result<Option<PathBuf>> {
        let state = self.lock();
        if let Some(entry) = state.arp_entries.get(&(scope_id(scope), app_id.to_owned()))
            && !entry.install_location.as_os_str().is_empty()
        {
            return Ok(Some(entry.install_location.clone()));
        }
        drop(state);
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

    fn find_installed_version(&self, app_id: &str, scope: InstallScope) -> Result<Option<String>> {
        let state = self.lock();
        if let Some(entry) = state.arp_entries.get(&(scope_id(scope), app_id.to_owned()))
            && !entry.display_version.trim().is_empty()
        {
            return Ok(Some(entry.display_version.clone()));
        }
        drop(state);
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

    fn read_executable_version(&self, exe_path: &Path) -> Result<Option<String>> {
        let norm = normalize_path(exe_path);
        Ok(self.lock().executable_versions.get(&norm).cloned())
    }

    fn probe_executable_cli_version(
        &self,
        exe_path: &Path,
        _args: &[String],
        _timeout_ms: u64,
    ) -> Result<Option<String>> {
        let norm = normalize_path(exe_path);
        Ok(self.lock().cli_version_probes.get(&norm).cloned())
    }

    fn create_shortcut(&self, req: &ShortcutRequest) -> Result<PathBuf> {
        let mut state = self.lock();
        state.check_operation_fault("create_shortcut")?;

        if let Some(filter) = state.faults.fail_on_shortcut.clone() {
            let matched = match filter {
                None => true,
                Some(ref name) => name == &req.name,
            };
            if matched {
                state.faults.fail_on_shortcut = None;
                return Err(InstallerError::System {
                    operation: "create_shortcut".to_owned(),
                    detail: format!("injected shortcut failure for '{}'", req.name),
                });
            }
        }

        let base_dir = resolve_mock_shortcut_dir(&state.env_vars, req);
        let shortcut_path = normalize_path(&base_dir.join(format!("{}.lnk", req.name)));
        state.ensure_parent_dirs(&shortcut_path);
        // 写入包含核心属性的可验证字节内容，支持覆盖前 BackedUpFile 事务回滚断言。
        let encoded = format!(
            "target={};args={};wd={};desc={};icon={:?}#{};aumid={}",
            req.target.display(),
            req.arguments.as_deref().unwrap_or(""),
            req.working_dir.display(),
            req.description.as_deref().unwrap_or(""),
            req.icon,
            req.icon_index,
            req.app_user_model_id.as_deref().unwrap_or(""),
        );
        state
            .files
            .insert(shortcut_path.clone(), encoded.into_bytes());
        state.shortcuts.insert(shortcut_path.clone(), req.clone());
        Ok(shortcut_path)
    }

    fn start_menu_roots(&self, scope: InstallScope) -> Vec<PathBuf> {
        let state = self.lock();
        let root = match scope {
            InstallScope::PerUser => {
                let appdata = state
                    .env_vars
                    .get("APPDATA")
                    .map_or("C:/Users/TestUser/AppData/Roaming", String::as_str);
                PathBuf::from(format!("{appdata}/Microsoft/Windows/Start Menu/Programs"))
            }
            InstallScope::PerMachine => {
                let program_data = state
                    .env_vars
                    .get("PROGRAMDATA")
                    .map_or("C:/ProgramData", String::as_str);
                PathBuf::from(format!(
                    "{program_data}/Microsoft/Windows/Start Menu/Programs"
                ))
            }
        };
        vec![normalize_path(&root)]
    }

    fn desktop_roots(&self, scope: InstallScope) -> Vec<PathBuf> {
        let state = self.lock();
        let root = match scope {
            InstallScope::PerUser => {
                let profile = state
                    .env_vars
                    .get("USERPROFILE")
                    .map_or("C:/Users/TestUser", String::as_str);
                PathBuf::from(format!("{profile}/Desktop"))
            }
            InstallScope::PerMachine => {
                let public_dir = state
                    .env_vars
                    .get("PUBLIC")
                    .map_or("C:/Users/Public", String::as_str);
                PathBuf::from(format!("{public_dir}/Desktop"))
            }
        };
        vec![normalize_path(&root)]
    }

    fn refresh_shortcut_cache(&self, scope: InstallScope) -> Result<()> {
        let mut state = self.lock();
        state.check_operation_fault("refresh_shortcut_cache")?;
        state.shortcut_cache_refreshes.push(scope);
        Ok(())
    }

    fn check_cross_account_elevation_warning(&self, scope: InstallScope) -> Option<String> {
        if scope != InstallScope::PerUser {
            return None;
        }
        self.lock().cross_account_elevation_warning.clone()
    }

    fn remove_shortcut(&self, path: &Path) -> Result<()> {
        let mut state = self.lock();
        state.check_operation_fault("remove_shortcut")?;
        let norm = normalize_path(path);
        if state.locked_paths.contains(&norm) {
            if state.reboot_delete_access_denied {
                return Err(InstallerError::Io(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("shortcut is locked by another process: {}", norm.display()),
                )));
            }
            state.reboot_delete_paths.push(norm);
            return Ok(());
        }
        state.shortcuts.remove(&norm);
        state.files.remove(&norm);
        Ok(())
    }

    fn expected_shortcut_paths(&self, req: &ShortcutRequest) -> Vec<PathBuf> {
        let state = self.lock();
        let base_dir = resolve_mock_shortcut_dir(&state.env_vars, req);
        vec![normalize_path(&base_dir.join(format!("{}.lnk", req.name)))]
    }

    fn probe_shortcut(&self, req: &ShortcutRequest) -> Result<ProbeStatus> {
        let mut state = self.lock();
        state.check_operation_fault("probe_shortcut")?;
        let base_dir = resolve_mock_shortcut_dir(&state.env_vars, req);
        let shortcut_path = normalize_path(&base_dir.join(format!("{}.lnk", req.name)));
        if state.symlinks.contains(&shortcut_path) {
            return Ok(ProbeStatus::Drifted);
        }
        if !state.files.contains_key(&shortcut_path) {
            return Ok(ProbeStatus::Missing);
        }
        let Some(existing) = state.shortcuts.get(&shortcut_path) else {
            return Ok(ProbeStatus::Drifted);
        };
        let target_matches = normalize_path(&existing.target)
            .to_string_lossy()
            .eq_ignore_ascii_case(&normalize_path(&req.target).to_string_lossy());
        let args_matches = existing.arguments.as_deref().unwrap_or("").trim()
            == req.arguments.as_deref().unwrap_or("").trim();
        if target_matches && args_matches {
            Ok(ProbeStatus::Present)
        } else {
            Ok(ProbeStatus::Drifted)
        }
    }

    fn add_to_path(&self, dir: &Path, scope: InstallScope) -> Result<bool> {
        let mut state = self.lock();
        state.check_operation_fault("add_to_path")?;
        if state.faults.fail_on_path_add {
            state.faults.fail_on_path_add = false;
            return Err(InstallerError::System {
                operation: "add_to_path".to_owned(),
                detail: format!("injected PATH add failure for '{}'", dir.display()),
            });
        }
        let norm = normalize_path(dir);
        let entries = state.path_entries.entry(scope).or_default();
        if entries.iter().any(|existing| {
            existing
                .to_string_lossy()
                .eq_ignore_ascii_case(&norm.to_string_lossy())
        }) {
            return Ok(false);
        }
        entries.push(norm);
        Ok(true)
    }

    fn remove_from_path(&self, dir: &Path, scope: InstallScope) -> Result<bool> {
        let mut state = self.lock();
        state.check_operation_fault("remove_from_path")?;
        let norm = normalize_path(dir);
        let entries = state.path_entries.entry(scope).or_default();
        let before = entries.len();
        entries.retain(|existing| {
            !existing
                .to_string_lossy()
                .eq_ignore_ascii_case(&norm.to_string_lossy())
        });
        Ok(entries.len() < before)
    }

    fn is_in_path(&self, dir: &Path, scope: InstallScope) -> Result<bool> {
        let mut state = self.lock();
        state.check_operation_fault("is_in_path")?;
        let norm = normalize_path(dir);
        let Some(entries) = state.path_entries.get(&scope) else {
            return Ok(false);
        };
        Ok(entries.iter().any(|existing| {
            existing
                .to_string_lossy()
                .eq_ignore_ascii_case(&norm.to_string_lossy())
        }))
    }

    fn broadcast_environment_change(&self) -> Result<()> {
        let mut state = self.lock();
        state.check_operation_fault("broadcast_environment_change")?;
        if state.faults.fail_on_broadcast {
            state.faults.fail_on_broadcast = false;
            return Err(InstallerError::System {
                operation: "broadcast_environment_change".to_owned(),
                detail: "injected broadcast failure".to_owned(),
            });
        }
        state.broadcast_count += 1;
        Ok(())
    }

    fn register_file_association(&self, req: &FileAssociationRequest) -> Result<()> {
        let mut state = self.lock();
        state.check_operation_fault("register_file_association")?;
        if state.faults.fail_on_file_association {
            state.faults.fail_on_file_association = false;
            return Err(InstallerError::System {
                operation: "register_file_association".to_owned(),
                detail: format!("injected file association failure for '{}'", req.extension),
            });
        }
        state.file_associations.insert(
            (scope_id(req.scope), req.extension.to_ascii_lowercase()),
            req.clone(),
        );
        Ok(())
    }

    fn unregister_file_association(
        &self,
        extension: &str,
        prog_id: &str,
        scope: InstallScope,
    ) -> Result<()> {
        let mut state = self.lock();
        state.check_operation_fault("unregister_file_association")?;
        let key = (scope_id(scope), extension.to_ascii_lowercase());
        if let Some(existing) = state.file_associations.get(&key)
            && existing.prog_id == prog_id
        {
            state.file_associations.remove(&key);
        }
        Ok(())
    }

    fn probe_file_association(&self, req: &FileAssociationRequest) -> Result<ProbeStatus> {
        let mut state = self.lock();
        state.check_operation_fault("probe_file_association")?;
        let key = (scope_id(req.scope), req.extension.to_ascii_lowercase());
        match state.file_associations.get(&key) {
            None => Ok(ProbeStatus::Missing),
            Some(existing) => {
                if existing.prog_id.eq_ignore_ascii_case(&req.prog_id)
                    && existing
                        .command
                        .trim()
                        .eq_ignore_ascii_case(req.command.trim())
                {
                    Ok(ProbeStatus::Present)
                } else {
                    Ok(ProbeStatus::Drifted)
                }
            }
        }
    }

    fn find_running_processes(&self, names: &[String]) -> Result<Vec<String>> {
        let mut state = self.lock();
        state.check_operation_fault("find_running_processes")?;
        let mut matched = Vec::new();
        for target in names {
            if state
                .running_processes
                .iter()
                .any(|running| running.eq_ignore_ascii_case(target))
                && !matched
                    .iter()
                    .any(|item: &String| item.eq_ignore_ascii_case(target))
            {
                matched.push(target.clone());
            }
        }
        Ok(matched)
    }

    fn terminate_processes(&self, names: &[String]) -> Result<Vec<String>> {
        let mut state = self.lock();
        let mut removed = Vec::new();
        state.running_processes.retain(|proc_name| {
            if names.iter().any(|t| proc_name.eq_ignore_ascii_case(t)) {
                removed.push(proc_name.clone());
                false
            } else {
                true
            }
        });
        Ok(removed)
    }

    fn schedule_self_delete(&self, exe_path: &Path, install_dir: &Path) -> Result<()> {
        let mut state = self.lock();
        state.check_operation_fault("schedule_self_delete")?;
        state
            .self_delete_calls
            .push((normalize_path(exe_path), normalize_path(install_dir)));
        Ok(())
    }

    fn schedule_delete_on_reboot(&self, path: &Path) -> Result<bool> {
        let mut state = self.lock();
        state.check_operation_fault("schedule_delete_on_reboot")?;
        if state.reboot_delete_access_denied {
            return Ok(false);
        }
        state.reboot_delete_paths.push(normalize_path(path));
        Ok(true)
    }

    fn wait_for_process_exit(&self, pid: u32, _timeout_ms: u32) -> Result<()> {
        let mut state = self.lock();
        state.check_operation_fault("wait_for_process_exit")?;
        state.waited_pids.push(pid);
        Ok(())
    }

    fn spawn_detached(&self, program: &Path, args: &[String], working_dir: &Path) -> Result<()> {
        let mut state = self.lock();
        state.check_operation_fault("spawn_detached")?;
        state.spawned_detached.push(ExecutedCommand {
            program: normalize_path(program).to_string_lossy().into_owned(),
            args: args.to_vec(),
            working_dir: Some(normalize_path(working_dir)),
        });
        Ok(())
    }

    fn launch_application(&self, exe_path: &Path, working_dir: &Path) -> Result<()> {
        let mut state = self.lock();
        state.check_operation_fault("launch_application")?;
        if state.faults.fail_on_launch_application {
            state.faults.fail_on_launch_application = false;
            return Err(InstallerError::System {
                operation: "launch_application".to_owned(),
                detail: format!(
                    "injected launch_application failure for '{}'",
                    exe_path.display()
                ),
            });
        }
        state
            .launched_applications
            .push((normalize_path(exe_path), normalize_path(working_dir)));
        Ok(())
    }

    fn schedule_orphan_self_cleanup(&self, exe_path: &Path) -> Result<()> {
        let mut state = self.lock();
        state.check_operation_fault("schedule_orphan_self_cleanup")?;
        state.orphan_cleanup_calls.push(normalize_path(exe_path));
        Ok(())
    }

    fn dir_size_bytes_excluding(&self, path: &Path, exclude: &[PathBuf]) -> Result<u64> {
        Ok(self.scan_size_report(path, exclude).bytes)
    }

    fn run_command(
        &self,
        program: &str,
        args: &[String],
        working_dir: Option<&Path>,
    ) -> Result<CommandOutput> {
        let handler = {
            let mut state = self.lock();
            state.check_operation_fault("run_command")?;
            state.executed_commands.push(ExecutedCommand {
                program: program.to_owned(),
                args: args.to_vec(),
                working_dir: working_dir.map(normalize_path),
            });
            state.command_handler.clone()
        };

        if let Some(cb) = handler {
            return cb(program, args, working_dir);
        }

        let state = self.lock();
        if let Some(preset) = state.command_results.get(program) {
            return Ok(preset.clone());
        }

        Ok(CommandOutput {
            exit_code: Some(0),
            stdout: String::new(),
            stderr: String::new(),
        })
    }
}

/// 将路径统一规范化为正斜杠分隔形式，消除跨平台测试中 Windows/Unix 分隔符混用差异。
pub(crate) fn normalize_path(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy().replace('\\', "/");
    let is_unix_root = raw.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for segment in raw.split('/') {
        if segment.is_empty() || segment == "." {
            continue;
        }
        parts.push(segment);
    }
    if parts.is_empty() {
        return if is_unix_root {
            PathBuf::from("/")
        } else {
            PathBuf::new()
        };
    }
    let joined = parts.join("/");
    if is_unix_root {
        PathBuf::from(format!("/{joined}"))
    } else {
        PathBuf::from(joined)
    }
}

/// 规范化注册表子键路径（统一使用反斜杠并去除首尾多余反斜杠）。
fn normalize_registry_subkey(subkey: &str) -> String {
    subkey.replace('/', "\\").trim_matches('\\').to_owned()
}

/// 收集指定规范化路径的全部祖先目录（不含自身）。
fn collect_ancestor_dirs(norm_path: &Path) -> Vec<PathBuf> {
    let mut ancestors = Vec::new();
    let mut cursor = norm_path.parent();
    while let Some(parent) = cursor {
        if parent.as_os_str().is_empty() {
            break;
        }
        ancestors.push(parent.to_path_buf());
        cursor = parent.parent();
    }
    ancestors
}

/// 判断规范化路径 `candidate` 是否为 `dir` 的严格后代路径。
fn path_is_strict_descendant(candidate: &Path, dir: &Path) -> bool {
    candidate.starts_with(dir) && candidate != dir
}

/// 根据快捷方式位置与安装作用域计算内存模拟的快捷方式存放目录。
fn resolve_mock_shortcut_dir(env_vars: &HashMap<String, String>, req: &ShortcutRequest) -> PathBuf {
    let user_profile = env_vars
        .get("USERPROFILE")
        .map_or("C:/Users/TestUser", String::as_str);
    let appdata = env_vars
        .get("APPDATA")
        .map_or("C:/Users/TestUser/AppData/Roaming", String::as_str);
    let public_dir = env_vars
        .get("PUBLIC")
        .map_or("C:/Users/Public", String::as_str);
    let program_data = env_vars
        .get("PROGRAMDATA")
        .map_or("C:/ProgramData", String::as_str);

    match (req.location, req.scope) {
        (ShortcutLocation::Desktop, InstallScope::PerUser) => {
            PathBuf::from(format!("{user_profile}/Desktop"))
        }
        (ShortcutLocation::Desktop, InstallScope::PerMachine) => {
            PathBuf::from(format!("{public_dir}/Desktop"))
        }
        (ShortcutLocation::StartMenu, InstallScope::PerUser) => {
            PathBuf::from(format!("{appdata}/Microsoft/Windows/Start Menu/Programs"))
        }
        (ShortcutLocation::StartMenu, InstallScope::PerMachine) => PathBuf::from(format!(
            "{program_data}/Microsoft/Windows/Start Menu/Programs"
        )),
        (ShortcutLocation::StartMenuProgramFolder, InstallScope::PerUser) => {
            let folder = req.program_folder.as_deref().unwrap_or("Applications");
            PathBuf::from(format!(
                "{appdata}/Microsoft/Windows/Start Menu/Programs/{folder}"
            ))
        }
        (ShortcutLocation::StartMenuProgramFolder, InstallScope::PerMachine) => {
            let folder = req.program_folder.as_deref().unwrap_or("Applications");
            PathBuf::from(format!(
                "{program_data}/Microsoft/Windows/Start Menu/Programs/{folder}"
            ))
        }
    }
}

/// 将安装作用域映射为有序数值键，供 BTreeMap 稳定排序存储。
fn scope_id(scope: InstallScope) -> u8 {
    match scope {
        InstallScope::PerUser => 0,
        InstallScope::PerMachine => 1,
    }
}

/// 解析模拟注册表根键编号（0=HKCU，1=HKLM）。
fn resolve_mock_hive_id(hive: RegistryHive, scope: InstallScope) -> u8 {
    match hive.resolve(scope) {
        RegistryHive::CurrentUser | RegistryHive::AutoScope => 0,
        RegistryHive::LocalMachine => 1,
    }
}

/// 将注册表子键拆分为由浅到深的小写祖先键集合。
fn collect_mock_registry_chain(subkey: &str) -> Vec<String> {
    let mut chain = Vec::new();
    let mut current = String::new();
    for segment in normalize_registry_subkey(subkey)
        .split('\\')
        .filter(|s| !s.is_empty())
    {
        if !current.is_empty() {
            current.push('\\');
        }
        current.push_str(&segment.to_ascii_lowercase());
        chain.push(current.clone());
    }
    chain
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use unbound_installer_core::{InstallerError, SystemAdapter};

    use super::MockSystemAdapter;

    #[test]
    fn mock_launch_application_records_paths_and_supports_fault_injection() {
        let mock = MockSystemAdapter::new();
        let exe = PathBuf::from(r"C:\Apps\Demo\bin\demo.exe");
        let work_dir = PathBuf::from(r"C:\Apps\Demo");

        mock.launch_application(&exe, &work_dir)
            .expect("launch_application should succeed");
        assert_eq!(
            mock.launched_applications(),
            vec![(
                PathBuf::from("C:/Apps/Demo/bin/demo.exe"),
                PathBuf::from("C:/Apps/Demo"),
            )]
        );

        mock.inject_fail_on_launch_application();
        let err = mock
            .launch_application(&exe, &work_dir)
            .expect_err("injected fault should fail launch_application");
        assert!(matches!(
            err,
            InstallerError::System { ref operation, .. } if operation == "launch_application"
        ));
        assert_eq!(mock.launched_applications().len(), 1);
    }

    #[test]
    fn mock_probe_primitives_symlink_and_elevated_run_work() {
        use std::sync::Arc;
        use unbound_installer_core::{
            FileAssociationRequest, InstallScope, ProbeStatus, ShortcutLocation, ShortcutRequest,
        };

        let mock = MockSystemAdapter::new();

        // 交互式提权默认支持，可记录参数、模拟 UAC 取消与自定义退出码。
        assert!(mock.supports_interactive_elevation());
        mock.set_elevated_run_exit_code(7);
        assert_eq!(
            mock.run_elevated_and_wait(&["--maintain".to_owned()])
                .expect("run_elevated_and_wait should return configured code"),
            7
        );
        assert_eq!(
            mock.elevated_run_calls(),
            vec![vec!["--maintain".to_owned()]]
        );

        mock.inject_elevation_cancelled();
        let cancel_err = mock
            .run_elevated_and_wait(&["--maintain".to_owned()])
            .expect_err("injected cancel should return ElevationCancelled");
        assert!(matches!(cancel_err, InstallerError::ElevationCancelled));

        mock.set_elevated_run_handler(Arc::new(|args| Ok(u32::try_from(args.len()).unwrap_or(0))));
        assert_eq!(
            mock.run_elevated_and_wait(&["--a".to_owned(), "--b".to_owned()])
                .expect("handler should run"),
            2
        );

        mock.set_interactive_elevation_supported(false);
        assert!(!mock.supports_interactive_elevation());
        assert!(matches!(
            mock.run_elevated_and_wait(&[]),
            Err(InstallerError::System { ref operation, .. }) if operation == "run_elevated_and_wait"
        ));

        // 符号链接 / 重解析点检查。
        let link_path = PathBuf::from(r"C:\Apps\Demo\link");
        assert!(
            !mock
                .is_symlink_or_reparse_point(&link_path)
                .expect("not symlink")
        );
        mock.add_symlink(&link_path);
        assert!(
            mock.is_symlink_or_reparse_point(&link_path)
                .expect("is symlink")
        );

        // PATH 探测。
        let bin_dir = PathBuf::from(r"C:\Apps\Demo\bin");
        assert!(
            !mock
                .is_in_path(&bin_dir, InstallScope::PerUser)
                .expect("missing")
        );
        mock.add_to_path(&bin_dir, InstallScope::PerUser)
            .expect("add");
        assert!(
            mock.is_in_path(&bin_dir, InstallScope::PerUser)
                .expect("present")
        );
        assert!(
            !mock
                .is_in_path(&bin_dir, InstallScope::PerMachine)
                .expect("other scope")
        );

        // 文件关联探测。
        let mut assoc = FileAssociationRequest {
            extension: ".ubmock".to_owned(),
            prog_id: "Unbound.Mock.v1".to_owned(),
            description: Some("Mock File".to_owned()),
            command: r#""C:\Apps\Demo\app.exe" "%1""#.to_owned(),
            icon: None,
            scope: InstallScope::PerUser,
        };
        assert_eq!(
            mock.probe_file_association(&assoc).expect("missing"),
            ProbeStatus::Missing
        );
        mock.register_file_association(&assoc).expect("register");
        assert_eq!(
            mock.probe_file_association(&assoc).expect("present"),
            ProbeStatus::Present
        );
        assoc.prog_id = "Unbound.Mock.v2".to_owned();
        assert_eq!(
            mock.probe_file_association(&assoc).expect("drifted"),
            ProbeStatus::Drifted
        );

        // 快捷方式探测：Missing -> Present -> Drifted -> Missing。
        let mut sc = ShortcutRequest {
            app_id: "com.unbound.mock".to_owned(),
            name: "MockApp".to_owned(),
            target: PathBuf::from(r"C:\Apps\Demo\app.exe"),
            arguments: Some("--run".to_owned()),
            working_dir: PathBuf::from(r"C:\Apps\Demo"),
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
            mock.probe_shortcut(&sc).expect("missing"),
            ProbeStatus::Missing
        );
        let created = mock.create_shortcut(&sc).expect("create");
        assert_eq!(
            mock.probe_shortcut(&sc).expect("present"),
            ProbeStatus::Present
        );
        sc.arguments = Some("--other".to_owned());
        assert_eq!(
            mock.probe_shortcut(&sc).expect("drifted"),
            ProbeStatus::Drifted
        );
        mock.remove_shortcut(&created).expect("remove");
        assert_eq!(
            mock.probe_shortcut(&sc).expect("removed"),
            ProbeStatus::Missing
        );
    }
}
