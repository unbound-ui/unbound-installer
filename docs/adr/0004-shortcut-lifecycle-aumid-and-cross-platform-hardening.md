# ADR-0004: 桌面快捷方式生产级加固、AUMID 契约与跨平台生命周期治理

- **状态**：已采纳（Accepted）
- **日期**：2026-12-14
- **关联议题**：`#77`（Spec）、`#78`、`#79`、`#80`、`#81`
- **前序决策**：[ADR-0001: 安装器框架架构](0001-installer-architecture.md)、[ADR-0002: 双轨可扩展 SDK 架构与自定义 Stub 体系](0002-extensible-sdk-and-custom-stub.md)、[ADR-0003: 存储资产分类模型、轻量零残留卸载与去重体积预算引擎](0003-storage-taxonomy-clean-uninstall-and-size-budget.md)

## 1. 背景与问题

在 ADR-0003 落地双快捷方式独立控制后，针对 `unbound-installer` 全链路及 4 个下游桌面应用仓的生产审计暴露出 14 项系统性缺口（`GAP-01`–`GAP-14`）：

1. **升级“复活”用户已删除图标与 `optional = false` 契约失效**：`Upgrade` / `Repair` / `Modify` 未结合 `InstallReceipt` 与磁盘实存推导快捷方式默认状态，用户主动删除或上次取消的桌面图标会在升级后被再次塞回桌面；`ShortcutSpec::optional = false` 在引擎与向导中未强制生效；CLI 同时传入正反快捷方式标志时静默覆盖而非报错。
2. **Windows 原生 `.lnk` 能力、事务回滚与容错不足**：未经 `IPropertyStore` 写入 `System.AppUserModel.ID`（AUMID），导致 Win10/Win11 Toast 通知与任务栏图标分组异常；缺少图标索引、工作目录覆盖、`app.icon` 回退与名称非法字符/保留设备名校验；覆盖已有 `.lnk` 前未做 `BackedUpFile` 备份，失败回滚无法复原旧属性；创建/删除后未调用 `SHChangeNotify` 刷新图标缓存；删除未清除只读属性且无抗 OneDrive/杀软短暂占用重试；GUI 触发 UAC 提权重启时 `elevation_args` 硬编码为空丢失向导状态；开始菜单空子目录回收依赖英文路径硬编码。
3. **Linux 桌面快捷方式在非英文与现代桌面环境下不可用**：硬编码 `$HOME/Desktop` 导致中文/日文桌面完全不可见；缺少 GNOME/Ubuntu `metadata::trusted` 信任标记导致双击拒绝启动；纯非 ASCII 名称碰撞为 `application.desktop`；`Exec=` 缺少 Freedesktop 字段码与特殊字符转义；`PerMachine` 仅写 `/etc/skel/Desktop` 对当前用户不可见；缺少 `Categories=`、`StartupWMClass=`、`Terminal=` 与作用域级 `update-desktop-database` 刷新。
4. **向导多语言溢出与真机断言盲区**：选项页开始菜单、桌面与 PATH 复选框单行横排，多语言长文案易水平溢出；Windows 真机 E2E 仅用 `Test-Path` 断言文件存在，未真实解析 `.lnk` 内部属性与 AUMID。

## 2. 决策

### 2.1 快捷方式升级“磁盘实存不复活”与 `shortcut_locations_offered` 分层过渡契约

- 在保持 `InstallReceipt` 为 `schema_version = 2` 向后兼容的前提下，新增可选字段 `shortcut_locations_offered: Vec<ShortcutLocation>`（`#[serde(default, skip_serializing_if = "Vec::is_empty")]`），记录安装期清单曾提供过的快捷方式位置；`shortcuts` 记录全部实际落盘路径（含跨平台多落盘副本）。
- 由 `unbound-installer-core` 提供单一真源函数 `resolve_shortcut_defaults`，供静默运行时与图形向导 `WizardViewModel` 共用：
  1. 若某位置所有条目均为 `optional = false`，强制返回 `true`；
  2. 在 `Upgrade` / `Repair` / `Modify` 且未显式传入 CLI 开关时：旧收据曾记录该位置路径且磁盘上仍有文件存在则继承 `true`；旧收据曾记录该位置路径但磁盘上已全部不存在则判定用户主动删除，**默认不复活**（返回 `false`）；
  3. 旧收据 `shortcut_locations_offered` 已包含该位置但 `shortcuts` 中无对应路径（上次安装主动取消），继承 `false`；
  4. 历史旧收据缺失 `shortcut_locations_offered` 且无该位置路径（首次升级到含 `desktop` 的新版清单）时，采取分层过渡策略：**交互式 GUI** 默认勾选（用户可见且可主动取消），**静默模式（`--silent`）** 保守返回 `false`（不向老用户桌面突袭新增图标，除非显式传 `--desktop-shortcut`）。

### 2.2 `optional = false` 强制语义与 CLI 互斥校验

- `InstallEngine` 对所属组件激活且 `optional == false` 的快捷方式无视 `create_desktop_shortcuts` / `create_start_menu_shortcuts` 开关强制创建；`InstallerManifest` 提供 `ShortcutRequirement`（`None` / `OptionalOnly` / `Mixed` / `AllRequired`）供 `WizardViewModel` 与 UI 落实“全必选强制勾选且禁用锁定，必选+可选混合时复选框仅控制可选条目”。
- CLI 解析层对互斥开关组合（`--desktop-shortcut` 与 `--no-desktop-shortcut`，`--start-menu-shortcut` 与 `--no-start-menu-shortcut`）立即返回 `InstallerError::InvalidArguments`，严禁静默覆盖；保留 `--no-shortcuts` 搭配单侧显式覆盖的合法组合。

### 2.3 `ShortcutSpec` Schema v2 向后兼容演进与 Windows AUMID 契约

- 保持 `InstallerManifest` `schema_version = 2` 不升 v3，在 `ShortcutSpec` 中增量补充带 `#[serde(default)]` 的可选字段：`app_user_model_id`、`icon_index`（默认 `0`）、`working_dir`（支持模板变量展开，缺省回退 `install_dir`）以及 Linux 元数据 `categories`、`startup_wm_class`、`terminal`（默认 `false`）。
- `manifest.validate()` 强化 `ShortcutSpec.name` 安全校验：拦截空串、前后空白、尾点、路径穿越（`..`）、路径分隔符与非法文件名字符（`/ \ : * ? " < > |` 与控制字符）以及 Windows 保留设备名（`CON`/`PRN`/`AUX`/`NUL`/`COM1..9`/`LPT1..9`）；同步校验显式 `app_user_model_id`（无空白/控制字符且 `<= 128` 字符）与 `working_dir` 模板变量。
- 图标缺省时自动回退 `manifest.app.icon`；Windows AUMID 缺省时经 `derive_default_aumid(&manifest.app.id)` 合规派生，由 Windows 原生实现通过 `IPropertyStore` 写入 `PKEY_AppUserModel_ID` 并调用 `Commit()`，让所有下游应用零配置获得 Toast 通知与任务栏图标分组能力。

### 2.4 Windows 事务覆盖回滚、Shell 缓存刷新、OneDrive 抗锁与 UAC 策略

- **覆盖前 `BackedUpFile` 事务备份**：`Upgrade` / `Repair` / `Modify` 覆写或差量删除已有快捷方式前，先将旧文件复制至 `.unbound-backup` 并登记 `JournalEntry::BackedUpFile`，确保后续任意阶段失败或取消时 LIFO 回滚精确复原原 `.lnk` 属性。
- **Shell 缓存刷新与抗锁重试**：Windows 侧在创建/更新/删除 `.lnk` 后触发 `SHChangeNotify`（条目级与父目录级）刷新图标缓存；删除前清除只读属性并对创建与删除引入短退避重试抵抗 OneDrive 同步与杀软短暂占用，极端锁定回退重启删除机制。
- **UAC 提权透传与 `PerMachine` 归属**：修复 `WizardViewModel` 触发 `relaunch_elevated` 时硬编码空参数缺陷，完整透传 `scope`、`install_dir`、`selected_components`、双快捷方式开关、`add_to_path` 与续装标志；`PerMachine` 坚持写入 `FOLDERID_PublicDesktop` 与 `FOLDERID_CommonPrograms`；检测到异账号提权下的 `PerUser` 安装时通过 `SystemAdapter::check_cross_account_elevation_warning` 记录明确诊断告警，不引入跨会话令牌伪造。

### 2.5 平台化安全目录回收（废除英文路径硬编码）

- 以带默认实现的最小增量扩展 `SystemAdapter`：`create_shortcuts`（多落盘路径返回）、`start_menu_roots`、`desktop_roots`、`refresh_shortcut_cache`、`check_cross_account_elevation_warning`。
- 废除核心引擎中 `"/start menu/programs/"` 与 `"/start_menu/"` 英文路径子串硬编码，改由 `SystemAdapter::start_menu_roots(scope)` 做规范化严格后代前缀判定；差量删除与卸载回收空父目录统一通过 `is_safe_cleanup_path` 与 `is_shared_namespace_path` 双重守卫。

### 2.6 Linux 三级 XDG 解析、`PerMachine` 投放与 Freedesktop 规范加固

- 桌面目录按 `xdg-user-dir DESKTOP` → `$XDG_CONFIG_HOME/user-dirs.dirs`（展开 `$HOME`）→ `$HOME/Desktop` 三级顺序解析。
- `.desktop` 文件名基于 `manifest.app.id` 确定性生成（同位置多条目追加确定性后缀），杜绝非 ASCII 应用名碰撞。
- `PerMachine` 开始菜单写入 `/usr/share/applications/`；桌面快捷方式写入 `/etc/skel/Desktop/`，并在识别到有效非 root 发起用户（`SUDO_USER` / `PKEXEC_UID`）时额外投放至该用户 XDG 桌面、修正属主并全部登记至 `InstallReceipt.shortcuts`，严禁遍历 `/home/*`。
- 桌面 `.desktop` 落盘后以 best-effort 方式执行 `gio set <path> metadata::trusted true`；`Exec=` 按 Freedesktop Desktop Entry Spec 转义 `%` 及特殊字符、`Name`/`Comment` 清洗换行符；凡快捷方式发生变更（安装/升级/卸载）均通过 `refresh_shortcut_cache` 按作用域刷新 `update-desktop-database`。

### 2.7 向导布局与真机 E2E 门禁

- `WizardPage::Options` 将开始菜单、桌面与 PATH 三个复选框改为 Spacious 档位 8px 间距垂直堆叠列，消除 6 语种长文案水平溢出风险。
- `scripts/e2e-windows.ps1` 真实读取并断言 `.lnk` 的 `TargetPath`、`WorkingDirectory`、`Arguments`、`IconLocation`（含索引）、`Description` 与 `System.AppUserModel.ID`，覆盖只读清理、非 ASCII 名称、`PerMachine` 公用桌面与升级回滚场景。

## 3. 备选方案与权衡

- **备选 A：升级/修复仅按 `receipt.shortcuts` 路径重建、不检查磁盘实存**
  - 放弃原因：用户手动删除桌面图标后升级会再次塞回桌面，构成典型流氓体验。
- **备选 B：存量旧收据升级到含 `desktop` 的新版时，静默升级也自动创建桌面图标**
  - 放弃原因：违背静默更新最小惊扰原则；分层策略（GUI 默认勾选可控 + 静默保守不突袭）兼顾发现性与克制。
- **备选 C：`PerMachine` 下通过跨会话令牌模拟写入原发起用户个人桌面**
  - 放弃原因：违背 Windows MSI/Inno 公用桌面行业标准，使同机其他用户看不到图标且大幅增加安全与维护风险。
- **备选 D：仅显式配置 `app_user_model_id` 时才写入 `PKEY_AppUserModel_ID`**
  - 放弃原因：迫使全部下游仓重复填写样板配置；默认由 `manifest.app.id` 合规派生实现下游零配置收益。
- **备选 E：升级 `InstallerManifest` 至 `schema_version = 3` 或恢复 v1 兼容**
  - 放弃原因：新增字段全为可选且带默认值，v2 完全向后兼容；同时 ADR-0003 已明确 `v0.2.0` 废除 v1。
- **备选 F：Linux `PerMachine` 遍历 `/home/*` 批量写入所有用户桌面**
  - 放弃原因：存在 NFS/加密家目录、权限归属失控与卸载追踪困难等高危副作用。

## 4. 影响与迁移

- **完全向后兼容 Schema v2**：既有 v2 `installer.toml` 与历史安装收据无需修改即可反序列化；新增快捷方式字段与 `shortcut_locations_offered` 均平滑生效。
- **下游 `v0.2.0` 级联推广**：本仓完成全套加固与 E2E 门禁并发布 `v0.2.0` Release 后，下游 4 个桌面应用仓可按统一校验和升级至 `v0.2.0` 并声明 `location = "desktop"`，自动获得 AUMID、不复活升级与跨平台生产级体验。
