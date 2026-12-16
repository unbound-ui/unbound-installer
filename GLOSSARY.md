# unbound-installer 术语表

记录本仓库核心领域术语与不变量定义。

## 核心术语

- **InstallerManifest**：声明式安装包清单（TOML 格式，当前 `schema_version = 2`），唯一真源（SSOT）地描述应用元数据、安装作用域策略、可选组件及其依赖图、强类型存储路径分类（`[[storage_paths]]`）、运行期指针文件（`storage_pointer_file`）、安装目录清理通配符（`install_dir_cleanup_globs`）、带独立默认态、必选/可选契约（`optional`）、Windows AUMID（`app_user_model_id`）、图标索引（`icon_index`）、工作目录覆盖（`working_dir`）、Linux 桌面元数据（`categories`/`startup_wm_class`/`terminal`）与名称安全校验的快捷方式、PATH 条目、文件关联、注册表项、生命周期钩子与 UI 主题配置。
- **StoragePathSpec / StorageCategory**：Schema v2 引入的强类型存储路径声明与 8 类标准资产分类（`user_data`、`config`、`cache`、`logs`、`crash_dumps`、`updates`、`runtime`、`temp`）。每条声明包含路径模板、分类、清理策略（`CleanupPolicy`）、空父目录回收开关（`prune_empty_parent`）与可选定向文件名通配符（`match_glob`）；跨应用共享目录禁止无 `match_glob` 整目录删除。
- **StoragePointerFile**：由下游应用在运行期原子写入的轻量 JSON 指针文件（与 `StoragePathSpec` 同构），用于在用户更改自定义数据盘或缓存目录后，使卸载器在体积统计与卸载清理阶段自动发现并合并这些动态路径（统一受安全根与共享目录守卫约束）。
- **PathOwnershipBudget**：单一最长前缀归属去重体积引擎。基于规范化路径（Windows 大小写不敏感、跳过符号链接与目录联接防循环）为应用本体与 8 类存储路径构建互斥归属分配表，并配合局部容错的 `SizeScanReport` 统一服务 ARP `EstimatedSize` 与卸载确认页分项体积，确保任意嵌套场景零重复计费且单条目权限拒绝不退化为未知。
- **UninstallRelay**：卸载自删除接力机制。GUI 卸载从安装目录内启动时将纯 Stub 副本复制到 `%TEMP%` 并拉起接力进程，待原进程退出后同步删净安装目录；`--silent` 静默卸载则先在原进程内同步完成全部业务卸载，再切换工作目录并同卷重命名移出自身以实现进程退出瞬间目录归零与退出码透传（跨卷时平滑回退至接力模式）。
- **UPKG**：`unbound-installer` 定义的 72 字节尾缀自解压归档协议（Unbound Package）。打包器将压缩后的载荷（如 `tar.zst`）、清单元数据和完整性校验和追加到可独立运行的 `Stub` 可执行文件尾部，末尾固定写入 72B Footer 供运行时 O(1) 定位并校验。
- **Stub**：自解压安装包的前置原生可执行壳体（Windows/Linux GUI+CLI 双模式二进制）。启动时先探测自身尾部是否存在合法的 `UPKG` Footer；若存在则挂载内嵌载荷进入安装向导或静默安装流程，也可通过 `--package <FILE>` 显式加载外部包。按构建来源区分为 **Default Stub** 与 **Custom Stub**。
- **Default Stub**：本仓库开箱即用的内置默认安装壳体，面向无需编写 Rust 代码的常规项目，通过声明式 `InstallerManifest`（TOML）与 `unbound-installer-cli pack` 直接生成单文件安装包。
- **Custom Stub**：外部宿主项目引入本框架 SDK 自行编译生成的专属定制安装壳体，可覆写内置页面、插入自定义向导步骤或完全接管 UI 与自定义安装事务，最终仍经 `unbound-installer-cli pack --stub <custom-stub>` 打包为标准 `UPKG` 单文件安装包。
- **InstallerRuntime**：面向外部宿主与内置壳体复用的顶层运行时门面（SDK 入口），统一封装载荷定位、既有安装路径（含 ARP 注册表）探测、双击卸载器识别、静默 CLI 分发、日志落盘与 GUI 后台线程调度。
- **CustomStep**：外部宿主注入 `InstallEngine` 的原生 Rust 可回滚事务步骤抽象（`execute` / `rollback`），在安装或卸载生命周期内与内置文件/注册表变更共享同一份 `TransactionJournal`，失败时按严格 LIFO 逆序回滚。
- **PayloadSource**：载荷读取与解包抽象接缝（`Send + Sync` trait）。向安装引擎提供清单读取、完整性校验（SHA-256）、纯 Stub 体积查询以及按组件前缀流式解压的能力，使核心引擎与底层压缩格式（`UPKG`、目录载荷或测试内存载荷）彻底解耦。
- **SystemAdapter**：操作系统副作用抽象接缝（`Send + Sync` trait）。封装环境变量、磁盘空间、局部容错体积扫描、目录列举、UAC 权限与提权、文件系统读写、Windows 注册表、ARP（应用和功能）注册、快捷方式、PATH 修改、环境变更广播、文件关联、运行进程检测与外部命令执行；生产环境由 `unbound-installer-win` 实现，跨平台单元测试由内存替身实现。
- **TransactionJournal**：事务日志。按时间顺序记录安装/升级/修复/修改过程中的每一项可逆副作用（新建文件、覆盖前备份、新建目录、快捷方式、注册表旧值、PATH 变更、文件关联与 ARP 注册）；当任意步骤失败或触发取消时，按严格 LIFO 逆序执行回滚并收集诊断信息。
- **InstallReceipt**：安装收据（持久化于 `<install_dir>/.unbound-installer-receipt.json`，当前 `schema_version = 2`）。记录已安装应用的版本、作用域、安装目录、目录独占标记（`owns_install_dir`）、组件列表、已安装文件清单、全部实际落盘快捷方式路径（`shortcuts`）、安装期曾提供的快捷方式位置集合（`shortcut_locations_offered`，作为升级/修复/修改“磁盘实存不复活”与历史旧收据分层过渡的状态依据）、PATH 条目、文件关联、注册表条目与新建子键（`created_registry_keys`）、展开后的强类型存储路径、指针文件路径、自包含卸载器路径及完整卸载清单快照（`manifest_snapshot`），并保留旧版 v1 收据一次性只读兼容，作为升级探测、修复、修改与精准卸载的唯一本地状态依据。
- **InstallAction**：安装引擎支持的核心生命周期动作枚举，包括 `Install`（全新安装）、`Upgrade`（版本升级）、`Repair`（修复覆盖）、`Modify`（组件增删）与 `Uninstall`（卸载清理）。
- **ProgressSink**：进度事件接收接缝（`Send + Sync` trait）。接收核心引擎在各安装阶段（`InstallStage`）发出的百分比、状态消息与明细事件，供 GUI 进度条、CLI 终端输出或测试断言消费。
- **CancellationToken**：基于 `Arc<AtomicBool>` 的协作式取消令牌。可在 UI 取消按钮、信号处理或超时控制中置位，由安装引擎与 `PayloadSource` 在关键检查点轮询并触发事务回滚。
- **WizardViewModel**：图形安装向导的展示层状态模型（归属 `unbound-installer-ui`）。将 `InstallerManifest`、`ExistingInstallState`、组件勾选树、基于既有收据与磁盘实存推导的双快捷方式默认态及必选锁定（`optional = false`）、目标路径校验、UAC 提权参数完整透传与 `ProgressSink` 映射为面向 `unbound-app` Win11 Fluent UI 的可绑定视图状态，隔离业务逻辑与界面渲染。
- **ArtifactProvider**：可扩展安装产物维护提供者抽象（`Send + Sync` trait，归属 `unbound-installer-core`）。封装一类安装产物的清单声明动态投影（`query`）与事务化维护执行（`apply`），由 `ArtifactRegistry` 统一注册编排；首批内置 `DesktopShortcutProvider`、`StartMenuShortcutProvider`、`PathEntryProvider` 与 `FileAssociationProvider` 四类一等提供者，严禁将原始 `registry_entries` 自动 1-to-1 投影为维护开关。
- **ArtifactDescriptor**：维护协议中单类安装产物的声明式状态描述符，包含稳定唯一标识符（`id`）、功能分类（`category`：`shortcuts`/`system_integration`/`maintenance`）、交互形态（`kind`：`toggle`/`action`）、实时探测状态（`state`：`present`/`missing`/`drifted`/`unavailable`）、必选保护标记（`mandatory`）、提权需求标记（`requires_elevation`）、内置多语言键（`builtin_i18n_key`）及多语种兜底标题/说明（`label`/`description`）。
- **MaintenanceStub**：升级后的无载荷纯 Stub 安装维护代理（留存于安装目录的 `uninstall.exe` / `uninstall`）。在 100% 兼容既有卸载与双击语义的前提下，支持无载荷直入 `artifacts query --json` 与 `artifacts apply` 无头维护子命令，充当安装产物变更、Windows 同步无窗自提权（`ShellExecuteExW` + 防重解析点临时文件校验）与收据原子同步的唯一真相源。
- **InstallArtifactsProtocol**：面向下游界面框架解耦通信的版本化无头 JSON 维护协议（当前 `protocol_version = 1`）。定义 `ArtifactsQueryResponse`（实时探测快照）、`ArtifactsApplyPlan`（批量 `enable`/`disable`/`repair` 计划）与 `ArtifactsApplyResult`（逐项回执、整体状态 `ok`/`partial`/`elevation_cancelled`/`failed` 与最新快照），支持标准输入输出与 `--plan-file`/`--result-file` 双通道，彻底消除跨仓 Rust crate 循环依赖。
- **ReceiptArtifactSnapshot**：`InstallReceipt` Schema v2 的向后兼容增量产物声明快照（持久化于 `ReceiptManifestSnapshot` 的可选字段 `artifacts_protocol_version`、`icon`、`shortcuts`、`path_entries`、`file_associations`）。在安装与升级写收据阶段同步固化原始产物规格，使无载荷纯 Stub 脱离 `UPKG` 载荷即可按清单声明精准探测与重建产物，同时对存量收据与外部更新器保持 100% 无损透传。
