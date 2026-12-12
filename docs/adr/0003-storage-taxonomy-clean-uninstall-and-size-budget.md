# ADR-0003: 存储资产分类模型、轻量零残留卸载与去重体积预算引擎

- **状态**：已采纳（Accepted）
- **日期**：2026-12-12
- **关联议题**：`#63`（Spec）、`#64`、`#65`、`#66`、`#67`（源于主地图 `#56` 与热机原型 `#62`）
- **前序决策**：[ADR-0001: 安装器框架架构](0001-installer-architecture.md)、[ADR-0002: 双轨可扩展 SDK 架构与自定义 Stub 体系](0002-extensible-sdk-and-custom-stub.md)

## 1. 背景与问题

在 `unbound-installer` 接入多个下游桌面应用后，实机审计与 `windows-2025` 热机原型实测暴露出四类结构性缺陷：

1. **存储路径分类过粗且对运行期自定义目录不可见**：`schema_version = 1` 清单仅提供扁平的 `data_dirs` / `cache_dirs` 字符串数组，日志、崩溃转储、更新暂存、运行态锁文件被迫混入用户数据或完全漏删；缺少跨应用共享目录（如 `%LOCALAPPDATA%\unbound-ui\instances\`）的定向通配符清理与整目录删除拦截；用户在应用内修改自定义数据盘或缓存盘后卸载器完全不可见。
2. **卸载器整包复制、自删除脆弱且静默卸载无法同步归零**：安装期将包含完整 `UPKG` 载荷的二进制整包复制为 `uninstall.exe`（体积膨胀近 4 倍）；自删除依赖 `cmd.exe /C` 字符串拼接且双重静默吞错，遇到括号 `(x86)`、`&`、`%`、中文路径或运行期未登记文件即残留；静默卸载退出瞬间目录尚未删净，且无载荷回退模式下主程序名硬编码导致进程检测与钩子失效。
3. **全链路体积统计失真与界面卡顿**：`UpkgPacker` 打包期未回填组件未压缩字节数导致安装页与磁盘预检显示 `0 B`；ARP `EstimatedSize` 与卸载确认页存在嵌套目录（`cache ⊂ data ⊂ app`、`data ⊂ cache`）重复计费；单条目 `PermissionDenied` 即导致整份体积报告退化为 `Unknown`；主线程同步扫盘会阻塞大媒体库卸载窗口启动。
4. **桌面与开始菜单快捷方式无法独立控制**：清单模板与请求/向导均只有一个 `create_shortcuts` 总开关，无法按需分别勾选桌面与开始菜单快捷方式，Upgrade/Modify 取消勾选时也不会差量移除旧快捷方式。

## 2. 决策

### 2.1 Manifest Schema v2 与 8 类存储资产契约

- 将 `InstallerManifest` 升级至 `schema_version = 2`，废除旧版扁平 `data_dirs` / `cache_dirs` 字段，引入强类型 `[[storage_paths]]`（`StoragePathSpec`）与可选 `install.storage_pointer_file`、`install.install_dir_cleanup_globs`。
- 定义 8 类标准 `StorageCategory`：`user_data`、`config`、`cache`、`logs`、`crash_dumps`、`updates`、`runtime`、`temp`，以及 4 种 `CleanupPolicy`（`remove_by_default`、`keep_by_default`、`always_remove`、`never_remove`）；省略 `cleanup_policy` 时按分类自动推导安全默认值（`user_data`/`config` 默认保留，其余 6 类可再生资产默认清理）。
- **两档用户认知负荷对齐**：GUI 卸载确认页保持两档勾选（可再生资产默认勾选、用户数据与配置默认保留），静默 CLI 提供 `--remove-data`、`--keep-cache` 与 `--remove-categories <list>` 与之严格对齐。
- **跨应用共享目录硬保护与安全根守卫**：在静态校验（`manifest.validate()`）与运行时展开/清理双层实施统一安全根路径黑名单校验（禁删盘符根、系统程序目录、用户配置根、桌面与用户主目录等），并硬性禁止对跨应用共享命名空间目录（如 `%APPDATA%\unbound-ui`、`%LOCALAPPDATA%\unbound-ui\instances`）执行无定向 `match_glob` 的整目录删除。
- **变量展开守卫**：补齐 `{publisher}` 内置占位符；静态校验拦截未知或拼写错误的 `%VAR%`，运行时跳过并告警残余未展开占位符，杜绝静默漏删。
- **运行期 `StoragePointerFile` 发现契约**：下游应用在用户修改自定义数据/缓存路径时原子写入同构 JSON 指针文件，卸载器在体积统计与清理时自动读取合并并统一通过安全根与共享目录守卫校验。

### 2.2 纯 Stub 轻量卸载、完整收据快照与双模式可靠自删

- **纯 Stub 截断与完整快照**：安装期依据 `UPKG` Footer 的 `payload_offset` 截断内嵌载荷，仅写入纯 Stub 二进制作为 `uninstall.exe`；`InstallReceipt` 持久化 `manifest_snapshot`（真实 `executable`、`publisher`、`running_processes`、`hooks`、`storage_paths`、`storage_pointer_file`、`install_dir_cleanup_globs`），彻底废除硬编码 `"app.exe"` 回退。
- **所有权追踪与安全清理边界**：
  - `InstallReceipt` 记录 `owns_install_dir: bool`（新建或安装前为空则为 `true`）与 `created_registry_keys`（本次安装实际新建的注册表子键）。
  - 卸载先删已登记文件与匹配 `install_dir_cleanup_globs` 的更新器产物；`owns_install_dir == true` 且通过安全根守卫时递归清空安装目录，否则保守清理并记录 `warnings`。
  - 卸载删除注册表值后按由深到浅逆序回收变空的 `created_registry_keys`，受系统公共键停止边界（`Software`、`Software\Classes`、`Software\Classes\*`、`Software\RegisteredApplications` 等）保护；ARP 注销同步检查另一作用域的同目录历史残留项；开始菜单快捷方式删除后自动回收变空的应用子目录。
- **零 `std::fs` 旁路与双模式自删**：核心引擎文件系统操作 100% 经由 `SystemAdapter`（Windows 删除前清除只读属性，严禁静默吞错）。GUI 卸载从安装目录启动时通过 `%TEMP%` 副本（`UninstallRelay`）接力自删；`--silent` 静默卸载先在原进程内同步完成全部业务卸载并掌握准确退出码，收尾前强制调用 `SetCurrentDirectoryW(%TEMP%)` 释放目录句柄，优先同卷 `MoveFileExW` 重命名移出自身后当场同步 `RemoveDirectoryW` 删净安装目录（对移出孤儿执行 best-effort `MOVEFILE_DELAY_UNTIL_REBOOT` + 轻量 `--cleanup-orphan` 进程即时清理；跨卷 `ERROR_NOT_SAME_DEVICE` 优先尝试同卷兄弟临时文件，不可写时回退 `%TEMP%` 接力）。
- **存量 v1 收据一次性只读兼容**：`InstallReceipt` 反序列化层兼容旧版 `schema_version = 1` 收据，自动将旧 `data_dirs` / `cache_dirs` 映射至 `storage_paths` 并保守将 `owns_install_dir` 置为 `false`，首次 Upgrade 原地覆写为 v2 收据。

### 2.3 双快捷方式独立控制

- `ShortcutSpec` 新增 `default_enabled`（默认 `true`）与 `optional`（默认 `true`）；拆分为独立的开始菜单与桌面快捷方式开关贯穿 `InstallRequest`、`WizardViewModel`、GUI 与 CLI。
- Upgrade / Modify 对比目标集合与既有收据求差集，差量删除取消或因作用域切换失效的旧快捷方式并纳入 `TransactionJournal` 支持 LIFO 回滚。

### 2.4 打包期体积回填、单一 `PathOwnershipBudget` 去重引擎与异步扫盘

- `UpkgPacker` 打包期按组件 `payload_prefix` 实算源文件未压缩真实字节数，当 `ComponentSpec::size_bytes == 0` 时强制自动回填至内嵌清单；安装磁盘空间预检额外计入纯 Stub 精确字节数。
- 新增单一最长前缀归属去重引擎 `PathOwnershipBudget`（Windows 大小写不敏感、跳过 symlink/junction 防循环），确保每个物理文件仅归属距离最近的单个声明桶，统一服务 ARP `EstimatedSize` 与卸载确认页分项体积（`owns_install_dir == false` 时仅统计明确会被删除的文件集合）。
- 扩展 `SystemAdapter::scan_size_report` 返回 `SizeScanReport { bytes, skipped_entries, warnings }`，单条目 `PermissionDenied` / `NotFound` 仅跳过并计数而不导致整份退化；卸载 GUI 窗口立即弹出后由后台线程异步计算并回填体积。

## 3. 备选方案与权衡

- **备选 A：保持 `schema_version = 1` 平铺新增 `log_dirs`/`crash_dirs`/`temp_dirs`**
  - 放弃原因：无法表达 `prune_empty_parent`、`match_glob` 与跨应用共享目录保护语义，难以治理多应用共享目录。
- **备选 B：委托 L2 `Custom Stub` 清理用户自定义路径**
  - 放弃原因：迫使下游应用放弃零代码 L1 `Default Stub`，显著抬高维护成本；标准 JSON `StoragePointerFile` 即可零代码复用。
- **备选 C：静默卸载也立即退出交给异步接力进程删除**
  - 放弃原因：导致包管理器与 CI 在进程退出瞬间误判安装目录残留并丢失真实失败退出码；热机实证确认 `SetCurrentDirectoryW` + 同卷 `MoveFileExW` + 同步 `RemoveDirectoryW` 可在 ~20ms 内实现 `T=0ms` 归零与退出码零失真透传。
- **备选 D：局部修补旧版 `dir_size_bytes_excluding` 而非引入 `PathOwnershipBudget`**
  - 放弃原因：无法统一覆盖任意双向嵌套（`cache ⊂ data`、`data ⊂ cache`、`data ⊂ app`）、glob 定向匹配、`owns_install_dir` 口径对齐与局部 `PermissionDenied` 容错。

## 4. 影响与迁移

- **破坏性变更（`v0.2.0`）**：`InstallerManifest` 升级至 `schema_version = 2`，下游应用 `installer.toml` 需将 `data_dirs`/`cache_dirs` 迁移至 `[[storage_paths]]`。
- **存量终端用户平滑兼容**：已安装的 v1 收据可零迁移只读加载并安全卸载/升级，首次 Upgrade 自动升级为 v2 收据。
- **下游发版拓扑**：本仓合入全部变更并发布 `v0.2.0` 后，下游应用仓并行更新工具链校验和与 Schema v2 清单；本轮保持 `unbound-installer-ui` 依赖锁定不升级，控制变更半径。
