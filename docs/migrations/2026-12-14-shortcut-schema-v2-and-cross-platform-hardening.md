---
id: 2026-12-14-shortcut-schema-v2-and-cross-platform-hardening
kind: new-system
crates:
  - unbound-installer-core
  - unbound-installer-win
  - unbound-installer-ui
  - unbound-installer
adrs:
  - ADR-0004
summary: 落地快捷方式 Schema v2 扩展、升级不复活继承、Windows COM AUMID 与事务回滚、以及 Linux 三级 XDG 与信任标记加固（v0.2.0）。
verification:
  - 确认现有 v2 installer.toml 与历史安装收据可无损反序列化并通过 manifest.validate() 校验。
  - 若下游消费 release-pin 升级至 >= v0.2.0，按需在 installer.toml 中补充 location = "desktop"、app_user_model_id、categories 与 startup_wm_class 字段。
  - 验证卸载/升级流程中用户主动删除的可选桌面快捷方式不会被复活，且 Windows .lnk 正确写入 System.AppUserModel.ID。
---

## 变更摘要

对应 `v0.2.0` 发布与 ADR-0004，面向下游应用与自定义 Stub 消费方完成以下跨平台快捷方式能力升级与行为加固：

1. **Schema v2 向后兼容扩展（`ShortcutSpec`）**：
   - 保持 `InstallerManifest` 为 `schema_version = 2`，在 `ShortcutSpec` 新增带默认值的可选字段：`app_user_model_id`、`icon_index`（默认 `0`）、`working_dir`（支持模板变量，缺省回退 `install_dir`），以及 Linux 元数据 `categories`、`startup_wm_class`、`terminal`（默认 `false`）。
   - `manifest.validate()` 新增 `ShortcutSpec.name` 安全校验（拦截空串、路径穿越、非法字符及 Windows 保留设备名）与 `app_user_model_id` 合法性校验。
2. **升级“磁盘实存不复活”继承与 `optional = false` 强制语义**：
   - `InstallReceipt`（保持 `schema_version = 2`）新增可选字段 `shortcut_locations_offered: Vec<ShortcutLocation>`，由 `resolve_shortcut_defaults` 统一推导升级/修复/修改时的快捷方式默认值：用户主动删除或上次安装取消的可选快捷方式在后续升级中不再复活；历史旧收据首次升级到含 `desktop` 清单时，GUI 默认勾选且可控，静默模式保守默认不突袭创建。
   - `optional = false` 的快捷方式在引擎与图形向导中均强制生效；CLI 同时传入互斥快捷方式参数（如 `--desktop-shortcut` 与 `--no-desktop-shortcut`）时返回 `InstallerError::InvalidArguments`。
3. **Windows COM AUMID、事务备份回滚与 UAC 透传**：
   - 创建 `.lnk` 时通过 `IPropertyStore` 写入 `System.AppUserModel.ID`（未配置 `app_user_model_id` 时由 `derive_default_aumid(&manifest.app.id)` 自动派生）；图标缺省时回退 `manifest.app.icon`。
   - 覆盖或删除已有快捷方式前通过 `JournalEntry::BackedUpFile` 备份以支持 LIFO 回滚；变更后调用 `SHChangeNotify` 刷新图标缓存，删除前清除只读属性并引入短退避抗锁重试。
   - 修复图形向导触发 `relaunch_elevated` 时未透传安装选项参数的缺陷。
4. **Linux 三级 XDG 解析、`PerMachine` 投放与信任标记**：
   - 桌面目录按 `xdg-user-dir DESKTOP` → `$XDG_CONFIG_HOME/user-dirs.dirs` → `$HOME/Desktop` 三级解析；`.desktop` 文件名基于 `manifest.app.id` 确定性生成，`Exec=` 按 Freedesktop 规范转义，桌面条目以 best-effort 写入 `gio set <path> metadata::trusted true` 并刷新 `update-desktop-database`。
5. **自定义 `SystemAdapter` 扩展点（向后兼容）**：
   - `SystemAdapter` 新增带默认实现的方法：`create_shortcuts`、`start_menu_roots`、`desktop_roots`、`refresh_shortcut_cache`、`check_cross_account_elevation_warning`。

## 迁移步骤

1. **Release-Pin 消费方（打包工作流 / `installer.toml`）**：
   - 既有 v2 `installer.toml` 无需修改即可平滑升级至 `v0.2.0+`。
   - 如需启用桌面快捷方式或补充平台元数据，可在 `[[shortcuts]]` 中按需追加：
     ```toml
     [[shortcuts]]
     name = "My App"
     target = "my-app.exe"
     location = "desktop"
     optional = true
     # 可选：不填则由 app.id 自动派生合规 AUMID
     app_user_model_id = "com.example.myapp"
     categories = ["Utility"]
     startup_wm_class = "my-app"
     ```
   - 核对自动化调用脚本，确保不同时传递互斥的 `--desktop-shortcut` / `--no-desktop-shortcut` 或 `--start-menu-shortcut` / `--no-start-menu-shortcut` 参数。
2. **Custom Stub / SDK 消费方**：
   - 既有自定义 `SystemAdapter` 实现因新增方法均带默认实现不会破坏编译；若需自定义非标准桌面/开始菜单根目录回收逻辑，可按需覆写 `start_menu_roots` 与 `desktop_roots`。

## 验证要点

- 升级打包版本后，使用新版安装包执行一次覆盖升级，确认用户已手动删除的可选桌面图标不会重新生成。
- 在 Windows 环境检查生成的 `.lnk` 具备正确的 `TargetPath`、`WorkingDirectory`、`IconLocation` 与 `System.AppUserModel.ID`。
- 在非英文 locale 的 Linux 桌面环境验证 `.desktop` 落盘至真实 XDG 桌面目录并可双击启动。
