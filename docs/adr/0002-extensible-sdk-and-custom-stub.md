# ADR-0002: 双轨可扩展 SDK 架构与自定义 Stub 体系

- **状态**：已采纳（Accepted）
- **日期**：2026-12-07
- **关联议题**：`#21`（Spec）、`#22`、`#23`、`#24`
- **前序决策**：[ADR-0001: 安装器框架架构](0001-installer-architecture.md)

## 1. 背景与问题

在 ADR-0001 落地后，`unbound-installer` 已具备零代码声明式自包含安装器（`UPKG` 载荷 + 预编译默认 Stub + `unbound-ui` Win11 Fluent 向导）的能力。随着业务方对安装流程个性化需求增长，单一“纯 TOML 静态配置 + 固定默认向导”模式暴露出以下边界限制：

1. **定制层次缺失**：当宿主项目需要替换欢迎页品牌视觉、插入自定义配置步骤（如许可证激活、环境检测、数据库配置），或希望完全自绘安装界面时，缺乏清晰的渐进式扩展接缝，只能直接 fork 整个仓库。
2. **原生事务步骤不可插拔**：外部钩子命令（`hooks`）仅支持进程级调用，无法参与 `TransactionJournal` 的细粒度 LIFO 逆序回滚，也无法共享 `SystemAdapter` 与 `ProgressSink` 抽象。
3. **无头静默裁剪受限**：部分自动化或纯命令行分发场景仅需静默安装能力，无需引入 `unbound-installer-ui` / `unbound-app` 图形栈依赖。

## 2. 决策：双轨制 + 三层渐进式 SDK 架构

我们决定采用**双轨并行（Default Stub + Custom Stub）**与**三层渐进式扩展模型（L1 / L2 / L3）**，在不破坏零代码体验的前提下，将根 crate `unbound-installer` 升级为统一 SDK 门面：

### 2.1 双轨打包模型

- **默认轨（Default Stub，L1）**：保持现有 `unbound-installer-cli pack --stub <default-stub> ...` 零代码流水线。适用于 80% 仅需调整品牌图标、主题色、组件树、快捷方式与卸载清理策略的标准应用。
- **自定义轨（Custom Stub，L2 / L3）**：业务方新建小型 Rust 二进制 crate，依赖 `unbound-installer` SDK，通过 `InstallerRuntime::builder()` 注册自定义步骤、向导扩展或完全自定义 GUI 入口，编译出专属 Stub 后仍由 `unbound-installer-cli pack --stub <custom-stub> ...` 注入 `UPKG` 载荷与 PE 图标，复用全部打包、静默 CLI、收据持久化、ARP 注册与卸载直达能力。

### 2.2 三层渐进式扩展接缝

| 层级 | 目标场景 | 核心扩展点 | 复用范围 |
| :--- | :--- | :--- | :--- |
| **L1 声明式** | 零代码标准安装器 | `installer.toml` + `Default Stub` | 全部核心引擎、打包器与内置 Fluent 向导 |
| **L2 向导与事务扩展** | 局部替换内置页、插入自定义向导页、挂载原生 Rust 安装步骤 | `WizardExtension` + `CustomStep` | 复用内置标题栏、多语言切换、路径选择器、组件树、进度页与事务回滚 |
| **L3 完全自定义 GUI** | 宿主完全掌控窗口布局与交互 | `InstallerRuntime::builder().with_gui_runner(...)` | 复用载荷解析、既有安装路径探测、卸载直达、静默 CLI、日志与事务引擎 |

### 2.3 核心 API 契约

1. **事务步骤扩展（`unbound-installer-core`）**：
   - 定义 `CustomStepPhase`（`PreExtract`、`PostExtract`、`PostRegister`、`PreUninstall`、`PostUninstall`）与 `StepContext<'a>`（提供 `manifest`、`action`、`scope`、`install_dir`、`sys`、`progress`、`cancel`）。
   - 定义 `CustomStep: Send + Sync` trait，包含 `id()`、`phase()`、`execute(&self, ctx: &StepContext<'_>) -> Result<()>` 与 `rollback(&self, ctx: &StepContext<'_>) -> Result<()>`。
   - 在 `TransactionJournal` 中新增 `JournalEntry::CustomStepExecuted { step_id }`，失败或取消时严格按 LIFO 逆序调用已执行自定义步骤的 `rollback()`。
   - 增强既有安装探测：当未显式指定 `--dir` 时，引擎优先通过 `SystemAdapter::find_installed_location` 查询系统 ARP 注册表 `InstallLocation`（优先当前作用域，回退另一作用域）以自动定位自定义安装路径。

2. **向导界面扩展（`unbound-installer-ui`）**：
   - 定义 `CustomPageSpec` 与 `WizardExtension: Send + Sync` trait，允许宿主按 `WizardPage` 覆写内置页面渲染、声明插入自定义步骤页、处理自定义控件事件并参与导航守卫（`can_go_next`）。
   - 保持 `Default Stub` 零开销：`GuiLaunchConfig::extension` 默认为 `None`。

3. **统一运行时门面与可选 GUI 特性（根 crate `unbound-installer`）**：
   - 根 `Cargo.toml` 引入 `[features] default = ["gui"]`，`gui = ["dep:unbound-installer-ui"]`；关闭默认特性即可编译纯无头静默运行时。
   - 提供 `InstallerRuntime` 与 `InstallerRuntimeBuilder`（支持 `.with_custom_step(...)`、`.with_wizard_extension(...)`、`.with_gui_runner(...)`、`.run_from_env()`、`.run_with_adapter(...)`）。
   - 默认二进制入口 `src/main.rs` 精简为调用 `InstallerRuntime::default().run_from_env()`。

## 3. 备选方案与权衡

- **备选 A：动态插件 DLL / WASM 脚本扩展**
  - 放弃原因：增加跨平台 ABI 维护成本、破坏单文件自包含安装器极简交付特性，且脚本沙箱难以无缝复用 `unbound-ui` 强类型声明式组件树。
- **备选 B：将向导拆分到独立外部模板仓库要求业务方自行 fork**
  - 放弃原因：上游修复（如标题栏融合、图标资产缓存、语言菜单、启动画面、ARP 路径探测）难以平滑升级。

## 4. 影响与迁移

- **向后兼容**：既有 `run_from_env()`、`run_with_adapter()`、`prepare_gui_launch_config()` 等函数继续保留为 `InstallerRuntime` 的便捷转发入口，现有调用方零破坏性变更。
- **维护成本**：需在 CI 中同时验证默认全特性（`--all-targets`）与无 GUI 裁剪模式（`--no-default-features`），保证特性隔离长期有效。
