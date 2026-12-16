---
id: 2026-12-17-stub-maintenance-agent-and-artifact-protocol
kind: new-system
crates:
  - unbound-installer-core
  - unbound-installer-win
  - unbound-installer-ui
  - unbound-installer
adrs:
  - ADR-0005
summary: 纯 Stub 升级为安装维护代理，新增版本化 artifacts query/apply JSON 协议（v1）、收据 Schema v2 产物快照、可扩展 ArtifactProvider 注册表与 Windows 同步无窗提权。
verification:
  - 运行 uninstall.exe artifacts query --json [--dir <install_dir>]，确认返回 protocol_version = 1 的合法 JSON 且不泄露原始 registry_entries。
  - 运行 uninstall.exe artifacts apply --plan-file <plan.json> --result-file <result.json>，确认支持启用/禁用/修复四类内置产物并同步更新 .unbound-installer-receipt.json。
  - 验证维护代理禁用可选快捷方式后，后续无参升级仍严格遵守 ADR-0004 不复活契约。
---

## 变更摘要

对应 ADR-0005（PR `#105`，当前位于 `main`，待新版本 Release 发版后供 `release-pin` 下游消费）：

1. **纯 Stub 升级为安装维护代理（`MaintenanceStub`）**：
   - 安装目录留存的无载荷纯 Stub（`uninstall.exe` / `uninstall`）在 100% 保留既有卸载参数与双击行为的前提下，新增无头维护子命令：
     - `uninstall.exe artifacts query --json [--dir <install_dir>]`
     - `uninstall.exe artifacts apply [--dir <install_dir>] [--plan-file <path>] [--result-file <path>]`
   - 若目录缺少 `.unbound-installer-receipt.json`（如便携版/开发态）或旧收据不含产物快照，`artifacts query --json` 平稳降级返回空 `artifacts` 列表。
2. **收据 Schema v2 增量产物快照（向后兼容）**：
   - 保持 `InstallReceipt::schema_version = 2` 不变，在 `ReceiptManifestSnapshot` 新增可选字段 `icon`、`artifacts_protocol_version`（当前 `1`）、`shortcuts`、`path_entries`、`file_associations`；存量 v1/v2 收据与外部更新器元数据同步无损透传。
3. **可扩展 `ArtifactProvider` 注册表与 4 类内置产物**：
   - 在 `unbound-installer-core` 新增 `ArtifactProvider` trait 与 `ArtifactRegistry`，首批内置 `shortcut.desktop`、`shortcut.start_menu`、`integration.path`、`integration.file_associations` 四类 Provider，按收据快照与已安装组件动态投影；底层 `registry_entries` 严禁 1-to-1 自动暴露为维护开关。
   - `mandatory = true` 产物禁止 `disable`，仅允许在 `missing` / `drifted` 状态执行 `repair`；通过维护代理禁用可选快捷方式时会同步维护 `receipt.shortcuts` 与 `receipt.shortcut_locations_offered`，保证与 ADR-0004 不复活契约完全一致。
4. **版本化跨仓 JSON 协议与标准化退出码**：
   - 定义 `ArtifactsQueryResponse`、`ArtifactsApplyPlan`、`ArtifactsApplyResult`（`protocol_version = 1`），下游界面框架仅凭 `std::process::Command` + JSON 编解码即可零 Rust crate 依赖地接入原生系统集成设置页。
   - 标准化退出码：`0`（`ok`）、`1`（部分/全部失败）、`2`（协议版本不匹配或参数/安全校验失败）、`3`（无交互式提权能力的平台遇到 `PerMachine` 非提权写入）、`7`（用户取消 UAC 提权）。
5. **Windows 同步无窗提权与防重解析点契约**：
   - `SystemAdapter` 新增带默认实现的 `probe_shortcut`、`is_in_path`、`probe_file_association`、`supports_interactive_elevation`、`run_elevated_and_wait` 与 `is_symlink_or_reparse_point`。
   - Windows 侧通过 `ShellExecuteExW`（`runas` + `SEE_MASK_NOCLOSEPROCESS` + `SW_HIDE`）同步等待提权结果并识别 `ERROR_CANCELLED (1223)`；读写 `--plan-file` / `--result-file` 及临时目录前严格拒绝符号链接与重解析点。

## 迁移步骤

1. **下游界面框架 / 应用设置页接入方**：
   - 严禁引入任何 `unbound-installer*` Rust crate 依赖；通过定位安装目录中的 `uninstall.exe`（或 `uninstall`）并调用 `artifacts query --json` / `artifacts apply` 对接即可。
   - 展示文案时，对已知 `builtin_i18n_key` 优先映射框架原生多语言词条，未知扩展产物自动回退协议内嵌的 `label` / `description` 映射。
   - 调用 `artifacts apply` 进行 `PerMachine` 变更时，优先由非提权发起侧在安全临时子目录写入 `--plan-file` 并接收 `--result-file`，按退出码与 `status`（`ok | partial | elevation_cancelled | failed`）更新 UI 状态。
2. **Release-Pin 消费方**：
   - 待本仓发布包含 ADR-0005 的新 Release tag（如 `v0.3.0` 或 `v0.2.4`）后，升级打包工作流中的安装器版本锁定，即可让新安装与升级后的目标目录自动获得带产物快照的收据与维护代理版纯 Stub。
3. **Custom Stub / SDK 消费方**：
   - `SystemAdapter` 新增维护探测与提权方法均带默认实现，既有实现零编译破坏；可通过 `ArtifactRegistry` 注册额外自定义 `ArtifactProvider`。

## 验证要点

- 执行完整安装后手动删除桌面快捷方式，调用 `uninstall.exe artifacts query --json` 确认 `shortcut.desktop` 状态为 `missing`。
- 调用 `uninstall.exe artifacts apply` 执行 `enable` 与 `disable`，核验磁盘快捷方式、AUMID、`.unbound-installer-receipt.json` 及后续无参升级不复活行为均符合预期。
- 在 Windows `PerMachine` 非提权上下文下验证 `artifacts apply` 触发单次 UAC 自提权、取消 UAC 返回退出码 `7`（`elevation_cancelled`），以及符号链接/重解析点路径被拒绝并返回退出码 `2`。
