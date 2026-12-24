---
id: 2026-12-24-split-engine-hub
kind: breaking
crates:
  - unbound-launcher
summary: 拆出面向引擎生态的完整桌面启动器至 unbound-ui/unbound-engine-hub，并恢复 unbound-installer 纯通用安装器与薄启动器定位
verification:
  - cargo test --workspace
  - windows-e2e
---

# 2026-12-24 拆出 Unbound Engine Hub 独立仓库并恢复通用安装器定位

## 变更背景

PR #202 曾将面向引擎演示游戏的完整桌面启动器（含侧边栏导航、框架设置页、系统托盘、`packaging/launcher-installer.toml` 及 `Unbound Survivor` 默认目录）直接合入 `unbound-installer`。由于 `unbound-installer` 的定位是通用安装器与通用薄启动器工具链，引擎生态启动器已正式独立迁移至 [`unbound-ui/unbound-engine-hub`](https://github.com/unbound-ui/unbound-engine-hub)。

## 迁移内容

- 回退 PR #202 对 `crates/unbound-launcher` 的游戏启动器定制逻辑，恢复通用薄启动器与 `unbound-installer` 纯工具链定位。
- 移除 `packaging/launcher-installer.toml` 及 `.github/workflows/release.yml` 中耦合的 `unbound-launcher-setup-windows-x64.exe` 构建步骤；独立安装包构建已迁至 `unbound-ui/unbound-engine-hub`。
