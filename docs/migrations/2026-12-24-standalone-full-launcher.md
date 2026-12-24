---
id: 2026-12-24-standalone-full-launcher
kind: new-system
crates:
  - unbound-launcher
  - unbound-installer-ui
adrs: []
summary: 将 unbound-launcher 升级为基于 unbound-ui 的独立完整游戏启动器，集成标准侧边栏导航、框架内置设置系统、系统托盘后台轮询通知与独立安装分发，支持在线下载/更新/卸载隔离游戏目录。
verification:
  - 运行 cargo test --workspace 确认配置兼容、在线首装/更新/卸载隔离与框架设置持久化单测全部通过。
  - 运行 unbound-installer-cli validate packaging/launcher-installer.toml 与 pack/verify 闭环，确认独立启动器安装包仅包含启动器与外部更新器、不含游戏本体。
  - 运行 unbound-launcher --check-only / --apply-headless --no-launch 验证既有 E2E 自动化参数向后兼容。
---

## 变更摘要

1. **独立完整游戏启动器（`unbound-launcher`）**：
   - 升级为基于 `unbound-ui`（`f0a130e`）的 Mica 无边框独立窗口（`960x640`），接入标准侧边栏导航组件 `NavigationViewDesc`（左侧游戏库、底部 `Updates` 项与内置底部 `Settings` 入口）。
   - 游戏文件与启动器本体彻底物理隔离：独立模式下默认将游戏在线下载并安装至 `%LOCALAPPDATA%\Unbound\Games\<app_id>`，同时写入 `.unbound-game-receipt.json`；保留单游戏 `[app]` 传统配置布局 100% 向后兼容。
   - 新增声明式多游戏 `[[games]]` 支持与零配置默认内置 `Unbound Survivor`（`unbound-ui/unbound-engine`）及启动器自更新轨道（`unbound-ui/unbound-installer`）。
   - 新增在线首装、增量更新、校验修复（`Verify & Repair`）、打开安装目录、隔离卸载（防误删启动器目录）与更新日志（`release_notes`）展示。
2. **继承 `unbound-ui` 框架内置设置系统（`settings.rs`）**：
   - 通过 `SettingsRegistry::with_standard_desktop_preset`、`SettingsSystemBuilder`、`SettingsController` 与 `FileSettingsPersistence` 持久化至 `%LOCALAPPDATA%\Unbound\Launcher\settings.json`。
   - 默认启用全部开箱即用框架模块（通用外观/主题/强调色/后景材质/缩放/字体/动效/帧节流、语言、存储、网络、弹窗与窗口关闭行为、更新、安装产物信息），修改即实时生效。
3. **系统托盘与后台定时更新通知（`tray.rs`）**：
   - 集成 `ManagedTrayHost`，生成多 DPI（16x16 / 32x32）圆角徽章图标与动态右键菜单（显示/隐藏、更新并游玩、检查更新、设置、退出）。
   - 默认每 15 分钟后台轮询游戏与启动器更新；发现新版本时按版本号去重发送托盘气泡通知，若游戏子进程正在运行则自动推迟至游戏退出后补发；支持按框架关闭行为设置最小化到托盘或彻底退出，并支持 `--minimized` 参数。
4. **独立启动器安装包分发（`packaging/launcher-installer.toml` & `release.yml`）**：
   - 新增 `packaging/launcher-installer.toml`（Per-User 安装至 `%LOCALAPPDATA%\Unbound\Launcher`，仅打包 `unbound-launcher.exe` 与 `unbound-updater-helper.exe`，不捆绑任何游戏文件）。
   - 发版流水线新增构建、校验并上传 `unbound-launcher-setup-windows-x64.exe` 至 GitHub Release。

## 迁移步骤

1. **最终玩家**：
   - 下载并安装一次 `unbound-launcher-setup-windows-x64.exe`；首次打开启动器后点击 `Install Game` 即可在线拉取最新游戏，后续通过托盘通知一键增量更新。
2. **游戏仓库（如 `unbound-ui/unbound-engine`）**：
   - 无需再打包游戏 `setup.exe` 安装包，仅需持续发布 `update-manifest-windows-x64.json`（可选携带 `--release-notes`）、增量补丁与便携压缩包即可被启动器自动发现与更新。

## 验证要点

- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿。
- Windows 发版流水线产出 `unbound-launcher-setup-windows-x64.exe`、`unbound-launcher.exe`、`unbound-updater-helper.exe`、`update-manifest-launcher-windows-x64.json` 并通过 `SHA256SUMS.txt` 校验。
