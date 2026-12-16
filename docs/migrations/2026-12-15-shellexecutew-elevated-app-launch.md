---
id: 2026-12-15-shellexecutew-elevated-app-launch
kind: new-system
crates:
  - unbound-installer-core
  - unbound-installer-win
  - unbound-installer-ui
  - unbound-installer
adrs: []
summary: 新增 SystemAdapter::launch_application 并在 Windows 侧改用 ShellExecuteW 启动完成页目标应用，原生支持 requireAdministrator 提权程序（v0.2.1）。
verification:
  - 验证安装完成页勾选“立即启动”时，普通程序与声明 requireAdministrator 清单的提权程序均可正常拉起（不再触发 ERROR_ELEVATION_REQUIRED / os error 740）。
  - 若下游实现了自定义 SystemAdapter，确认默认实现可平滑编译并按需覆写 launch_application。
---

## 变更摘要

对应 `v0.2.1` 发布（PR `#88`）：

- 在 `unbound-installer-core` 的 `SystemAdapter` trait 中新增带默认实现的 `launch_application(&self, exe_path: &Path, working_dir: &Path) -> Result<()>`。
- Windows 原生实现 `WindowsSystemAdapter` 改由 `ShellExecuteW`（`"open"` 动词、`SW_SHOWNORMAL`）拉起安装完成页的目标可执行文件，替代此前直接使用 `std::process::Command`（底层 `CreateProcessW`）的方式，修复当目标程序嵌入 `requireAdministrator` 清单时因 `ERROR_ELEVATION_REQUIRED (740)` 导致完成页启动失败的问题。
- Unix 原生实现 `NativeSystemAdapter` 继续通过子进程在指定 `working_dir` 下异步拉起目标程序；运行时 `src/runtime.rs` 与 `unbound-installer-ui` 完成页统一经由 `SystemAdapter::launch_application` 触发启动。

## 迁移步骤

1. **Release-Pin 消费方**：
   - 将安装器预构建二进制版本升级至 `>= v0.2.1` 即可自动获得完成页 `ShellExecuteW` 启动修复，无需修改 `installer.toml` 或应用侧代码。
2. **Custom Stub / SDK 消费方**：
   - `SystemAdapter::launch_application` 提供默认空实现，既有实现零破坏；如需自定义测试桩或启动行为，可覆写 `launch_application`。

## 验证要点

- 在 Windows 非提权安装场景下，使用声明 `requireAdministrator` 的目标程序执行安装并在完成页点击启动，确认触发正常 UAC 提示并成功拉起应用。
- 验证常规非提权目标程序完成页启动工作目录与进程脱离行为正常。
