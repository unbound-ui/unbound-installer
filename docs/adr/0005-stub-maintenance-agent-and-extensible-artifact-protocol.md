# ADR-0005: 纯 Stub 安装维护代理、收据增量产物快照与可扩展产物维护协议

- **状态**：已采纳（Accepted）
- **日期**：2026-12-17
- **关联议题**：`#100`（Spec）、`#101`、`#102`、`#103`、`#104`
- **前序决策**：[ADR-0001: 安装器框架架构](0001-installer-architecture.md)、[ADR-0002: 双轨可扩展 SDK 架构与自定义 Stub 体系](0002-extensible-sdk-and-custom-stub.md)、[ADR-0003: 存储资产分类模型、轻量零残留卸载与去重体积预算引擎](0003-storage-taxonomy-clean-uninstall-and-size-budget.md)、[ADR-0004: 桌面快捷方式生产级加固、AUMID 契约与跨平台生命周期治理](0004-shortcut-lifecycle-aumid-and-cross-platform-hardening.md)

## 1. 背景与问题

在 ADR-0003 与 ADR-0004 落地之后，通过 `unbound-installer` 安装的桌面应用在日常使用中仍存在系统集成产物（桌面快捷方式、开始菜单快捷方式、PATH 环境变量、文件扩展名关联）安装后无法自助维护的缺口：

1. **应用内更新与安装包升级均不重建已删可选产物**：下游消费仓的应用内更新仅同步安装收据的版本、文件清单与 ARP `DisplayVersion`，不触碰或修复快捷方式；新版 `UPKG` 升级同样严格遵守 ADR-0004 的“已删可选快捷方式不复活”契约。用户一旦误删桌面图标或希望安装后再开启/关闭系统集成，缺少安全入口。
2. **留存在安装目录的纯 Stub 仅支持卸载**：无内嵌 `UPKG` 载荷的 `uninstall.exe`（纯 Stub）此前仅允许进入 `InstallAction::Uninstall` 分支，无法在不重新下载完整安装包的前提下独立执行局部安装产物的查询、切换与修复。
3. **收据快照缺少原始产物声明与跨仓解耦协议**：`ReceiptManifestSnapshot` 尚未持久化安装期清单声明的快捷方式、PATH 与文件关联规格；同时下游界面框架（如 `unbound-ui` 设置中心）需要管理安装产物，但严禁引入任何 `unbound-installer` Rust crate 依赖（否则与 `unbound-installer-ui -> unbound-ui` 形成跨仓循环依赖，并将产物种类在编译期锁死）。

## 2. 决策

### 2.1 纯 Stub 升级为安装维护代理（`MaintenanceStub`）

- 将安装目录内留存的无载荷纯 Stub（`uninstall.exe` / `uninstall`）升级为向后兼容的**安装维护代理**，作为操作系统集成副作用与安装收据变更的唯一真相源（SSOT）。
- 在 100% 保留既有扁平参数（`--uninstall`、`--silent`、`--dir`、`--remove-data`、`--keep-cache` 等）及双击默认进入卸载向导语义的前提下，在 `RuntimeCliArgs` 中新增 `artifacts` 子命令族（`ArtifactsSubcommand::Query` / `ArtifactsSubcommand::Apply`）：
  - `uninstall.exe artifacts query --json [--dir <install_dir>]`
  - `uninstall.exe artifacts apply [--dir <install_dir>] [--plan-file <path>] [--result-file <path>]`
- 运行时分发逻辑命中 `artifacts` 子命令时，无载荷纯 Stub 直接进入无头维护分支，不要求内嵌 `UPKG` 载荷；除 `Uninstall` 与 `artifacts query/apply` 外，无载荷纯 Stub 继续拒绝需要载荷的安装/升级/修复动作。
- 若目标安装目录不存在 `.unbound-installer-receipt.json`（例如便携版、开发态或旧收据无产物声明快照），`artifacts query --json` 平稳降级返回空 `artifacts` 列表，不崩溃。

### 2.2 收据 Schema v2 向后兼容增量产物快照（`ReceiptArtifactSnapshot`）

- 严格保持 `InstallReceipt::schema_version = 2` 不变，严禁破坏性升至 v3。
- 在 `ReceiptManifestSnapshot` 中通过 `#[serde(default, skip_serializing_if = "Option::is_none")]` 增量持久化产物声明快照：
  - `icon: Option<String>`（维护期重建快捷方式时的 `app.icon` 回退）
  - `artifacts_protocol_version: Option<u32>`（当前为 `ARTIFACTS_PROTOCOL_VERSION = 1`）
  - `shortcuts: Option<Vec<ShortcutSpec>>`
  - `path_entries: Option<Vec<PathEntrySpec>>`
  - `file_associations: Option<Vec<FileAssociationSpec>>`
- `InstallEngine` 在安装、升级、修复、修改写回收据阶段自动固化上述快照；读取存量 v1/v2 收据及外部更新器（如 `unbound-updater` 的 `sync_installer_metadata`）执行元数据同步时 100% 无损透传。

### 2.3 可扩展 `ArtifactProvider` 注册表与原始注册表隔离

- 在 `unbound-installer-core` 定义 `ArtifactProvider` trait（`Send + Sync`）与 `ArtifactRegistry`，所有产物投影、实时状态探测与变更编排均通过注册表统一分发，严禁在引擎或 CLI 中以硬编码 `if/else` 堆砌产物分支。
- 首批内置 4 类一等 `ArtifactProvider`：
  1. `DesktopShortcutProvider`（`shortcut.desktop`）
  2. `StartMenuShortcutProvider`（`shortcut.start_menu`）
  3. `PathEntryProvider`（`integration.path`）
  4. `FileAssociationProvider`（`integration.file_associations`）
- **动态按需投影与原始注册表隔离**：每个 Provider 仅在收据清单快照实际声明且对应组件已安装时才投影 `ArtifactDescriptor`；清单中的底层 `registry_entries` **严禁**自动 1-to-1 投影为维护开关，防止业务底层注册表项泄露给终端用户或与应用自有设置冲突。

### 2.4 版本化无头维护 JSON 协议（`InstallArtifactsProtocol`，`protocol_version = 1`）

跨仓通信严格遵循版本化 JSON 协议，下游界面框架仅需标准 `std::process::Command` 与 JSON 编解码即可对接：

- **查询响应（`ArtifactsQueryResponse`）**：
  ```json
  {
    "protocol_version": 1,
    "app_id": "com.example.app",
    "scope": "per_user",
    "elevation_required": false,
    "elevation_supported": true,
    "artifacts": [
      {
        "id": "shortcut.desktop",
        "category": "shortcuts",
        "kind": "toggle",
        "state": "present",
        "mandatory": false,
        "requires_elevation": false,
        "builtin_i18n_key": "artifact.shortcut.desktop",
        "label": { "en": "Desktop shortcut", "zh-CN": "桌面快捷方式" },
        "description": { "en": "Create a shortcut on the desktop", "zh-CN": "在桌面创建应用快捷方式" }
      }
    ]
  }
  ```
  其中 `category` 取值 `shortcuts | system_integration | maintenance`，`kind` 取值 `toggle | action`，`state` 取值 `present | missing | drifted | unavailable`。已知 `builtin_i18n_key` 供下游界面框架映射原生多语种翻译；未来新增扩展产物自动回退协议内嵌的 `label` / `description` 多语种映射。
- **批量变更计划（`ArtifactsApplyPlan`）**：
  ```json
  {
    "protocol_version": 1,
    "operations": [
      { "id": "shortcut.desktop", "action": "enable" }
    ]
  }
  ```
  其中 `action` 取值 `enable | disable | repair`。支持从 `--plan-file <path>` 或标准输入读取。
- **批量执行结果（`ArtifactsApplyResult`）**：
  ```json
  {
    "protocol_version": 1,
    "status": "ok",
    "results": [
      {
        "id": "shortcut.desktop",
        "outcome": "applied",
        "new_state": "present",
        "error": null
      }
    ],
    "snapshot": { "...latest ArtifactsQueryResponse..." }
  }
  ```
  其中 `status` 取值 `ok | partial | elevation_cancelled | failed`，`outcome` 取值 `applied | unchanged | failed`。结果输出至标准输出；指定 `--result-file <path>` 时同时以原子临时文件替换方式写回结果文件。
- **标准化退出码映射**：`ok` 返回 `ExitCode::Success (0)`，`elevation_cancelled` 返回 `ExitCode::Cancelled (7)`，无交互式提权能力的平台遇到 `PerMachine` 非提权写入返回 `ExitCode::ElevationRequired (3)`，部分/全部失败返回 `ExitCode::GeneralError (1)`，协议版本不匹配或参数/安全校验失败返回 `ExitCode::InvalidArguments (2)`。

### 2.5 事务同步、ADR-0004 不复活一致性与必选产物保护

- `ArtifactRegistry::apply` 为每条操作独立创建 `TransactionJournal` 与候选 `InstallReceipt` 副本：单条失败立即 LIFO 回滚该条局部副作用并记录 `failed`，不影响其他独立操作；批量完成后统一原子写回 `.unbound-installer-receipt.json`，若收据持久化失败则按 LIFO 逆序回滚全部已提交操作，确保磁盘状态与收据强一致。
- 复用既有 COM `IShellLinkW` + `PKEY_AppUserModel_ID`（AUMID）写入、Linux 三级 XDG 桌面与 `gio trusted`、环境变更广播（`broadcast_environment_change`）与快捷方式缓存刷新（`refresh_shortcut_cache`）。
- **ADR-0004 不复活一致性**：通过维护代理禁用可选快捷方式时，同步从 `receipt.shortcuts` 移除对应路径并确保 `receipt.shortcut_locations_offered` 保留该位置，保证后续 `InstallAction::Upgrade` 绝不复活已关闭的可选快捷方式，且最终 `Uninstall` 按最新收据精准回收。
- **必选产物保护**：当产物声明 `mandatory = true`（即对应规格均为 `optional = false`）时，`ArtifactRegistry` 强制拒绝 `disable` 动作，仅允许在 `missing` / `drifted` 状态下执行 `repair`。

### 2.6 Windows 同步无窗提权与临时文件防重解析点契约

- 在 `SystemAdapter` 新增维护探测与同步提权原语：`probe_shortcut`、`is_in_path`、`probe_file_association`、`supports_interactive_elevation`、`run_elevated_and_wait` 与 `is_symlink_or_reparse_point`。
- **Windows 同步无窗提权**：`unbound-installer-win` 通过 `ShellExecuteExW`（`lpVerb = "runas"`、`SEE_MASK_NOCLOSEPROCESS`、`SW_HIDE`）+ `WaitForSingleObject` + `GetExitCodeProcess` 实现 `run_elevated_and_wait`，精确识别 `ERROR_CANCELLED (1223)` 并映射为 `InstallerError::ElevationCancelled`。非提权纯 Stub 执行 `PerMachine` 变更时自动触发单次 UAC 自提权，并将提权子进程写回的结果文件透传给调用方；若用户取消 UAC，则同步写出 `status = "elevation_cancelled"` 并返回 `ExitCode::Cancelled`。
- **Linux `PerMachine` 如实声明**：`NativeSystemAdapter` 返回 `supports_interactive_elevation() == false`；非 root 执行 `PerMachine` 变更时返回 `ExitCode::ElevationRequired`，供上层 UI 降级为只读与终端提示。
- **防符号链接/重解析点安全契约**：纯 Stub 读取 `--plan-file`、创建临时会话目录及原子写入 `--result-file`（含目标文件与其父目录、写入前二次复检）前，必须通过 `is_symlink_or_reparse_point` 拒绝任何符号链接与 Windows 重解析点（Reparse Point），防止提权上下文被诱导覆盖任意受保护文件；非提权发起侧负责自建随机临时子目录的生命周期与清理。

### 2.7 跨平台集成与 Windows 真机 E2E 门禁

- 跨平台集成测试（`tests/e2e_installer.rs`）通过 `FsBackedMockAdapter` 与 `MockSystemAdapter` 覆盖：真实 `UPKG` 安装 → 删除桌面快捷方式 → 纯 Stub `artifacts query --json` 识别 `missing` 且不泄露 `registry_entries` → `artifacts apply` 重建与禁用 → 升级 v2 不复活验证 → 纯收据卸载全清理，以及 `PerMachine` 自提权、UAC 取消与重解析点拦截。
- Windows 真机 E2E（`scripts/e2e-windows.ps1`）新增纯 Stub 维护闭环回归：真实安装 → 手动删除桌面 `.lnk` → `uninstall.exe artifacts query --json` 校验 `missing` → `uninstall.exe artifacts apply --plan-file/--result-file` 重建并经 COM `IShellLinkW`/`IPropertyStore` 核验全属性、AUMID 与 `.unbound-installer-receipt.json` 一致 → 禁用桌面快捷方式并核验删除与 `shortcuts`/`shortcut_locations_offered` 同步更新 → 无参升级验证不复活。

## 3. 硬约束与不变量

1. **跨仓协议解耦不变量**：下游界面框架严禁依赖任何 `unbound-installer*` Rust crate，跨仓仅通过版本化 CLI + JSON 协议通信。
2. **收据 Schema v2 兼容不变量**：`InstallReceipt::schema_version` 维持为 `2`，新增产物快照字段全部向后兼容可缺省反序列化，确保旧版收据与外部更新器元数据同步无损透传。
3. **ADR-0004 语义一致不变量**：维护禁用可选快捷方式必须同步更新 `shortcuts` 与 `shortcut_locations_offered`，确保后续 `Upgrade` 不复活；`mandatory = true` 产物不可禁用。
4. **原始注册表隔离不变量**：`registry_entries` 严禁自动 1-to-1 投影为维护开关。
5. **提权临时文件安全不变量**：读写 `--plan-file` / `--result-file` 前必须拒绝符号链接与重解析点，禁止在提权上下文跟随不可信链接。
6. **既有 CLI 与纯 Stub 兼容不变量**：既有扁平标志与双击卸载行为零破坏；无载荷纯 Stub 仅放行 `Uninstall` 与 `artifacts query/apply`。

## 4. 备选方案与已否决方案

| 已否决方案 | 否决原因 |
| :--- | :--- |
| 抽离共享 Rust 执行库供下游界面框架与安装器共同依赖 | 会导致下游桌面应用体积膨胀、引入 Win32 COM/Shell 依赖并形成跨仓耦合；更关键的是编译期锁死产物枚举，无法支持未来安装器新增产物而下游无需改动。 |
| 收据破坏性升级为 `schema_version = 3` 并用强类型枚举穷举所有产物 | 破坏存量 `v0.2.x` 工具链与外部更新器兼容性，且每新增一类产物都需同步改动全部下游。 |
| 在核心引擎或 CLI 中用硬编码 `if/else` 堆砌 4 类产物 | 扩展性差，无法平滑支撑后续新增内置产物或 Custom Stub SDK 扩展。 |
| 复用既有即发即忘的 `relaunch_elevated`（`ShellExecuteW`） | 无法同步等待提权子进程退出、易闪现控制台窗口，且无法准确区分 `ERROR_CANCELLED (1223)` 与业务失败。 |
| 将原始 `registry_entries` 1-to-1 自动暴露为维护开关 | 会把下游应用数十条底层右键菜单或业务注册表项直接泄露给用户，并与应用自有设置页产生状态冲突。 |

## 5. 影响与迁移

- **100% 向后兼容**：存量 `v0.1.0`/`v0.2.x` 安装收据与 `installer.toml` 无需修改即可继续加载；旧版收据不含产物声明快照时，维护代理平稳降级为空产物列表而不报错。
- **下游 Phase 2 承接**：本 ADR 落地并随 `unbound-installer` 发版后，`unbound-ui` 等下游界面框架可直接通过纯 `std` 桥接层调用安装目录内的 `uninstall.exe artifacts query/apply`，零循环依赖地向所有已安装应用提供原生系统集成设置页。
