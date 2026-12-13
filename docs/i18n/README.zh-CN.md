# unbound-installer

<p align="center">
  <a href="../../LICENSE-MIT"><img src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg" alt="License: MIT OR Apache-2.0"></a>
  <a href="https://www.rust-lang.org/"><img src="https://img.shields.io/badge/rust-edition%202024-orange.svg" alt="Rust Edition 2024"></a>
  <a href="https://github.com/unbound-ui/unbound-installer/releases"><img src="https://img.shields.io/github/v/release/unbound-ui/unbound-installer?include_prereleases" alt="GitHub Release"></a>
  <a href="https://github.com/unbound-ui/unbound-installer/actions/workflows/gate.yml"><img src="https://github.com/unbound-ui/unbound-installer/actions/workflows/gate.yml/badge.svg" alt="Gate"></a>
  <a href="https://github.com/unbound-ui/unbound-installer"><img src="https://img.shields.io/badge/platform-Windows%2011-0078D4.svg" alt="Platform: Windows 11"></a>
</p>

<p align="center">
  <a href="../../README.md">English</a> ·
  <strong>简体中文</strong> ·
  <a href="./README.zh-TW.md">繁體中文</a> ·
  <a href="./README.ja.md">日本語</a> ·
  <a href="./README.ko.md">한국어</a> ·
  <a href="./README.es.md">Español</a> ·
  <a href="./README.de.md">Deutsch</a> ·
  <a href="./README.fr.md">Français</a>
</p>

面向 Windows 11 的现代化、声明式、双模式自包含桌面应用安装框架，基于 Rust 与 [Unbound-UI](https://github.com/unbound-ui/unbound-ui) 构建。

## 特性亮点

- **双模式单文件运行时**：同一个安装包可执行文件默认启动 Win11 Fluent 图形安装向导，传入 `--silent` / `-S` 即刻切换为无头静默 CLI，无缝适配企业部署与自动化 CI。
- **Win11 Fluent 原生体验**：支持 Mica 背景材质、圆角无最大化标题栏、深浅色主题与强调色自动跟随系统、原生文件夹选择器以及跨线程实时进度与日志流。
- **事务级安全安装引擎**：全流程支持全新安装、版本升级、损坏修复、组件修改与精准卸载；基于 LIFO 事务日志（`TransactionJournal`），任何阶段失败或取消均自动回滚文件、注册表、快捷方式、PATH 与 ARP 注册项。
- **UPKG 自解压归档协议**：采用 `[Stub 可执行文件][UTF-8 TOML 清单][Zstd+Tar 载荷][72 字节定长尾缀]` 布局，支持 O(1) 零解压元数据读取、全量流式 SHA-256 完整性校验、路径穿越与符号链接防护及解压配额限制。
- **跨平台可测试架构**：通过 `SystemAdapter`、`PayloadSource`、`ProgressSink`、`CancellationToken` 四大抽象接缝，在 Linux 与 Windows 上均可离线运行全链路端到端测试与无头 UI 交互测试。

## 6-Crate Workspace 架构

| Crate | 职责定位 |
| --- | --- |
| `unbound-installer-core` | 零操作系统依赖的核心库：声明式清单（`InstallerManifest`）、变量展开、事务引擎（`InstallEngine`）、LIFO 回滚日志、持久化收据（`InstallReceipt`）与运行时 CLI 解析。 |
| `unbound-installer-pack` | `UPKG` 单文件自解压打包器（`UpkgPacker`）、零解压读取器（`UpkgReader`）、安全解压防护与 `PayloadSource` 实现。 |
| `unbound-installer-win` | Windows 原生 Win32/COM 系统集成层（`WindowsSystemAdapter`）、非 Windows 本地文件系统适配器（`NativeSystemAdapter`）与支持故障注入的内存模拟器（`MockSystemAdapter`）。 |
| `unbound-installer-ui` | 基于 Unbound-UI 的 Win11 Fluent 图形安装向导（`InstallerApp`）与无头向导状态机（`WizardViewModel`）。 |
| `unbound-installer-cli` | 面向开发者与 CI 的打包命令行工具（`init` / `validate` / `pack` / `inspect` / `verify`）。 |
| `unbound-installer`（根包） | 统一 SDK 导出与双模式自包含运行时 Stub 入口（`runtime` 模块与二进制可执行文件）。 |

## 声明式清单示例（`installer.toml`）

```toml
schema_version = 1

[app]
id = "com.example.myapp"
name = "My Application"
version = "1.0.0"
publisher = "Example Publisher"
description = "Modern desktop application"
executable = "bin/myapp.exe"

[install]
scope = "user_choice"
default_scope = "per_user"
allow_dir_change = true
allow_scope_change = true
min_disk_space_bytes = 10485760
register_uninstaller = true

[[components]]
id = "core"
name = "Core Application"
description = "Required application binaries"
required = true
default_selected = true
payload_prefix = "core"

[[components]]
id = "cli"
name = "CLI Tools"
description = "Optional command-line helper"
required = false
default_selected = true
depends_on = ["core"]
payload_prefix = "cli"

[[shortcuts]]
name = "My Application"
target = "bin/myapp.exe"
location = "start_menu_program_folder"
component = "core"

[[path_entries]]
relative_dir = "bin"
component = "cli"

[theme]
mode = "system"
use_mica = true
```

## 开发者打包 CLI 命令一览

`unbound-installer-cli` 提供从清单脚手架到签名打包、检视与完整性校验的完整工具链：

```bash
# 生成规范的 starter installer.toml
unbound-installer-cli init --output installer.toml --app-id com.example.myapp --name "My App" --version 1.0.0

# 解析并执行语义校验
unbound-installer-cli validate installer.toml

# 打包为单文件自解压安装程序（可选 --stub、--level 1..=22 与 --sign-hook）
unbound-installer-cli pack \
  --manifest installer.toml \
  --source ./dist \
  --stub ./target/release/unbound-installer.exe \
  --output ./myapp-setup.exe \
  --level 9

# 零解压读取安装包元数据与组件列表（支持 --json）
unbound-installer-cli inspect ./myapp-setup.exe --json

# 全量流式校验 SHA-256 完整性
unbound-installer-cli verify ./myapp-setup.exe
```

## 静默安装 CLI 参数与退出码

### 运行时命令行参数

| 参数 | 说明 |
| --- | --- |
| `-S, --silent` | 以无头静默模式运行（不启动图形向导窗口） |
| `--dir <PATH>` | 覆盖目标安装目录 |
| `--scope <user\|machine>` | 指定安装作用域（当前用户或全机安装） |
| `--components <A,B>` | 显式指定要安装的组件 ID 列表（逗号分隔） |
| `--upgrade` / `--repair` / `--modify` / `--uninstall` | 显式指定生命周期操作（互斥） |
| `--no-shortcuts` | 跳过创建快捷方式 |
| `--no-path` | 跳过修改 `PATH` 环境变量 |
| `--dry-run` | 仅执行前置检查与完整性校验，不产生系统副作用 |
| `--force` | 强制执行（忽略运行中进程或同版本拦截） |
| `--log <FILE>` | 将安装进度与结果追加写入指定日志文件 |
| `--package <FILE>` | 使用外部 `UPKG` 安装包文件（覆盖内嵌载荷） |
| `-h, --help` / `-V, --version` | 输出帮助信息或版本号并退出 |

### 标准化进程退出码

| 退出码 | 枚举名 | 含义 |
| --- | --- | --- |
| `0` | `Success` | 执行成功 |
| `1` | `GeneralError` | 未分类通用错误（清单、I/O、钩子或系统调用失败） |
| `2` | `InvalidArguments` | 命令行参数无效或缺少载荷 |
| `3` | `ElevationRequired` | 需要管理员（UAC）权限 |
| `4` | `ProcessRunning` | 检测到冲突进程正在运行 |
| `5` | `InsufficientDiskSpace` | 目标卷可用磁盘空间不足 |
| `6` | `IntegrityError` | 载荷 SHA-256 完整性校验失败 |
| `7` | `Cancelled` | 用户或外部取消信号中断操作 |
| `8` | `AlreadyInstalled` | 相同版本已安装且未指定 `--force` |

## 预编译发布产物与下游集成

本仓库通过纯手动触发的 `.github/workflows/release.yml` 在 Windows (`x86_64-pc-windows-msvc`) 上构建并发布预编译工具与 Default Stub，供下游桌面应用打包脚本按锁定版本直接拉取，消除下游 CI 重复编译 Stub 的耗时。

### 发布产物命名约定

每次 GitHub Release 包含以下文件：

| 文件名 | 说明 |
| --- | --- |
| `unbound-installer-cli.exe` | 预编译 Windows x64 打包命令行工具（`init` / `validate` / `pack` / `inspect` / `verify`） |
| `unbound-installer.exe` | 预编译 Windows x64 Default Stub（内置 Win11 Fluent 向导与 `--silent` 静默运行时） |
| `unbound-installer-windows-x64.zip` | 同时包含 `unbound-installer-cli.exe` 与 `unbound-installer.exe` 的便捷压缩包 |
| `SHA256SUMS.txt` | 标准 GNU `sha256sum` 格式校验清单（`<64位小写SHA256>  <文件名>`，覆盖全部发布产物） |

### 下游拉取与 SHA-256 校验示例（PowerShell）

推荐下游打包脚本锁定具体版本标签（如 `v0.1.0`），下载后严格比对 `SHA256SUMS.txt` 再执行打包，并保留离线源码构建作为回退路径：

```powershell
$Tag = "v0.1.0"
$BaseUrl = "https://github.com/unbound-ui/unbound-installer/releases/download/$Tag"
$OutDir = ".\tools\unbound-installer\$Tag"
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

# 1. 下载校验清单与预编译二进制
foreach ($file in @("SHA256SUMS.txt", "unbound-installer-cli.exe", "unbound-installer.exe")) {
    Invoke-WebRequest -Uri "$BaseUrl/$file" -OutFile (Join-Path $OutDir $file)
}

# 2. 按 SHA256SUMS.txt 逐文件校验完整性
$expected = @{}
foreach ($line in Get-Content (Join-Path $OutDir "SHA256SUMS.txt")) {
    if ($line -match '^([0-9a-f]{64})\s+\*?(.+)$') {
        $expected[$Matches[2].Trim()] = $Matches[1].ToLowerInvariant()
    }
}
foreach ($bin in @("unbound-installer-cli.exe", "unbound-installer.exe")) {
    $actual = (Get-FileHash -Algorithm SHA256 (Join-Path $OutDir $bin)).Hash.ToLowerInvariant()
    if ($actual -ne $expected[$bin]) {
        throw "SHA-256 校验失败: $bin (expected=$($expected[$bin]), actual=$actual)"
    }
}

# 3. 使用预编译 CLI 与 Default Stub 打包应用安装程序
& (Join-Path $OutDir "unbound-installer-cli.exe") pack `
    --manifest .\installer.toml `
    --source .\dist `
    --stub (Join-Path $OutDir "unbound-installer.exe") `
    --output .\myapp-setup.exe
```

### 维护者手动发版入口

仓库 `justfile` 提供与统一发版规范对齐的本地触发入口（底层调用 `gh workflow run release.yml`，支持 `tag_name`、`prerelease`、`draft`、`dry_run` 参数）：

```bash
# 演练构建与打包：完整编译 CLI + Default Stub、执行冒烟校验并上传 Workflow Artifact，不创建 Tag 或 Release
just release-dry [VERSION] [REF]

# 创建 Draft Release（草稿发布，供人工复核产物后再公开）
just release-draft [VERSION] [REF]

# 正式发布（自动创建或复用 Tag 与 GitHub Release；tag 含 '-' 时自动标记为 prerelease）
just release [VERSION] [REF]
```

## 本地构建与验证

仓库采用 Rust Edition 2024 与声明式测试分区（`core`、`cli`、`ui`）：

```bash
# 代码格式检查
cargo fmt --all -- --check

# 全工作区 Clippy 静态检查（零告警）
cargo clippy --workspace --all-targets --all-features -- -D warnings

# 运行全工作区测试
cargo nextest run --workspace

# 运行仓库治理门禁（语言守卫与 ADR 检查）
pengj-templates-cli gate check
pengj-templates-cli gate check-adr
pengj-templates-cli check-lang --dir .
```

## 文档与贡献指南

- [贡献指南](../../CONTRIBUTING.md) — 环境准备、本地体检与贡献流程。
- [领域词汇表](../../GLOSSARY.md) — 核心术语、生命周期定义与 UPKG 架构概念。
- [架构决策记录（ADR）](../adr) — 历史架构决策与设计考量。

## 许可协议

本项目采用双重开源许可协议，您可任选其一遵循：

- [MIT 许可协议](../../LICENSE-MIT)
- [Apache 2.0 许可协议](../../LICENSE-APACHE)
