# ADR-0001：unbound-installer 架构与分层设计

- **状态**：已采纳
- **日期**：2026-12-07
- **决策者**：unbound-ui 团队

## 背景

`unbound-installer` 旨在为 `unbound-ui` 生态及通用桌面应用提供现代化、声明式、事务安全且具备 Win11 Fluent 视觉体验的原生安装程序框架。传统安装工具（如 NSIS/WiX）存在脚本难以测试、界面陈旧、跨平台研发成本高以及失败后残留难以清理等痛点。因此我们需要在项目初期确立清晰的 Workspace 分层、单文件自解压协议、跨平台测试接缝以及原生 UI 技术选型。

## 决策

### 1. 6-Crate Workspace 分层架构

根 `Cargo.toml` 使用 Cargo Workspace（`resolver = "3"`）划分为 6 个职责单一的成员 crate，确保核心逻辑与平台/UI/打包工具解耦，支持多模块并行开发：

1. `unbound-installer`（根包）：默认入口壳体，串联运行时参数、载荷挂载、平台适配与向导/静默执行。
2. `crates/unbound-installer-core`：纯 Rust 领域核心，零平台 API 依赖。包含声明式 `InstallerManifest`、模板变量展开、四大抽象接缝（`SystemAdapter`、`PayloadSource`、`ProgressSink`、`CancellationToken`）、`TransactionJournal`、`InstallReceipt`、`InstallEngine` 与标准化静默运行时 CLI 解析。
3. `crates/unbound-installer-pack`：打包与解包引擎，负责构建和解析 72B 尾缀 `UPKG` 自解压归档并实现 `PayloadSource`。
4. `crates/unbound-installer-win`：Windows 平台适配层，实现 `SystemAdapter`（Win32 注册表、COM 快捷方式、ARP 注册、UAC 提权、PATH 与 `WM_SETTINGCHANGE` 广播、文件关联、进程枚举等）。
5. `crates/unbound-installer-ui`：基于 `unbound-app` 的 Win11 Fluent 图形安装向导与 `WizardViewModel`。
6. `crates/unbound-installer-cli`：面向开发者和 CI 的打包构建 CLI（如 `pack`、`inspect`、`validate`）。

### 2. 72B 尾缀 `UPKG` 自解压协议

单文件自解压安装包采用 `Stub EXE + Payload Stream + 72B Footer` 布局：

- 运行时无需解析 PE 节表或修改二进制签名以外的资源段，仅需 `seek` 至文件末尾倒数 72 字节即可 O(1) 读取魔数、协议版本、清单偏移/长度、载荷偏移/长度及 SHA-256 摘要。
- 载荷内容默认使用 `tar + zstd` 流式压缩，安装前通过 `PayloadSource::verify_integrity` 校验完整摘要，避免损坏包进入系统变更阶段。

### 3. 基于 `SystemAdapter` 与 `PayloadSource` 的跨平台测试接缝

所有操作系统副作用（文件系统、注册表、快捷方式、PATH、UAC、进程检测、钩子命令）均收敛至 `SystemAdapter`，所有归档读取收敛至 `PayloadSource`。

- 这样 `unbound-installer-core` 的全部事务逻辑（安装、升级、修复、修改、卸载、LIFO 回滚、取消令牌、前置校验）均可在 Linux/macOS/Windows CI 上以纯内存替身毫秒级运行，不依赖真实 Windows 注册表或管理员权限。

### 4. 采用 `unbound-app` 实现 Win11 Fluent UI

图形安装向导选定 `unbound-app`（锁定提交 `8dd356e9ec928c87d1858100e852140270ed8116`）作为 UI 框架，支持 Win11 Mica 材质、浅色/深色/跟随系统主题与自定义强调色（`ThemeSpec`）。

- 依赖隔离：重型图形依赖仅引入 `crates/unbound-installer-ui`，不渗透至 `core`、`pack`、`win` 或 `cli`，避免非 UI 工单和无头 CI 承担图形编译成本。

## 权衡与后果

- **优点**：核心事务引擎与平台/UI 解耦，测试覆盖率高且运行极快；Workspace 边界清晰，多个子模块可并发实现而不产生合并冲突；72B Footer 协议简单稳定，易于跨平台打包（Linux CI 可直接拼接 Windows Stub 与载荷产出 `.exe` 安装包）。
- **代价**：`SystemAdapter` 需要维护较完整的跨平台接口契约；Windows 代码签名需在拼接 `UPKG` 载荷之后进行，或在校验偏移计算时兼容 Authenticode 签名结构（将在 `unbound-installer-pack` 中详细处理）。
