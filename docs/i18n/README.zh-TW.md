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
  <a href="./README.zh-CN.md">简体中文</a> ·
  <strong>繁體中文</strong> ·
  <a href="./README.ja.md">日本語</a> ·
  <a href="./README.ko.md">한국어</a> ·
  <a href="./README.es.md">Español</a> ·
  <a href="./README.de.md">Deutsch</a> ·
  <a href="./README.fr.md">Français</a>
</p>

專為 Windows 11 打造的現代化、宣告式、雙模式自包含桌面應用程式安裝框架，基於 Rust 與 [Unbound-UI](https://github.com/unbound-ui/unbound-ui) 建置。

## 特色亮點

- **雙模式單檔執行時期**：同一個安裝包執行檔預設啟動 Win11 Fluent 圖形化安裝精靈，傳入 `--silent` / `-S` 即可切換為無頭靜默 CLI，無縫相容企業部署與自動化 CI 流程。
- **Win11 Fluent 原生體驗**：支援 Mica 背景材質、圓角無最大化按鈕標題列、淺色／深色主題與輔色自動跟隨系統、原生資料夾選擇器，以及跨執行緒即時進度與日誌串流。
- **交易級安全安裝引擎**：完整支援全新安裝、版本升級、損毀修復、元件修改與精準解除安裝；基於 LIFO 交易日誌（`TransactionJournal`），任何階段發生失敗或取消皆自動回滾檔案、登錄檔、捷徑、`PATH` 與 ARP 登錄項目。
- **UPKG 自解壓縮封裝協定**：採用 `[Stub 執行檔][UTF-8 TOML 清單][Zstd+Tar 載荷][72 位元組定長尾綴]` 結構，支援 O(1) 零解壓縮讀取中繼資料、全量串流 SHA-256 完整性驗證、路徑遍歷與符號連結防護及解壓縮配額限制。
- **跨平台可測試架構**：透過 `SystemAdapter`、`PayloadSource`、`ProgressSink`、`CancellationToken` 四大抽象介面，在 Linux 與 Windows 上皆可離線執行端對端測試與無頭 UI 互動測試。

## 6-Crate Workspace 架構

| Crate | 職責定位 |
| --- | --- |
| `unbound-installer-core` | 零作業系統相依的核心程式庫：宣告式清單（`InstallerManifest`）、變數展開、交易引擎（`InstallEngine`）、LIFO 回滾日誌、持久化安裝憑證（`InstallReceipt`）與執行時期 CLI 解析。 |
| `unbound-installer-pack` | `UPKG` 單檔自解壓縮封裝器（`UpkgPacker`）、零解壓縮讀取器（`UpkgReader`）、安全解壓縮防護與 `PayloadSource` 實作。 |
| `unbound-installer-win` | Windows 原生 Win32/COM 系統整合層（`WindowsSystemAdapter`）、非 Windows 本機檔案系統配接器（`NativeSystemAdapter`）與支援故障注入的記憶體模擬器（`MockSystemAdapter`）。 |
| `unbound-installer-ui` | 基於 Unbound-UI 的 Win11 Fluent 圖形化安裝精靈（`InstallerApp`）與無頭精靈狀態機（`WizardViewModel`）。 |
| `unbound-installer-cli` | 面向開發者與 CI 的封裝命令列工具（`init` / `validate` / `pack` / `inspect` / `verify`）。 |
| `unbound-installer`（根套件） | 統一 SDK 匯出與雙模式自包含執行時期 Stub 進入點（`runtime` 模組與二進位執行檔）。 |

## 宣告式清單範例（`installer.toml`）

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

## 開發者封裝 CLI 指令一覽

`unbound-installer-cli` 提供從清單鷹架建立到簽章封裝、檢視與完整性驗證的完整工具鏈：

```bash
# 產生標準的入門 installer.toml
unbound-installer-cli init --output installer.toml --app-id com.example.myapp --name "My App" --version 1.0.0

# 解析並執行語意驗證
unbound-installer-cli validate installer.toml

# 封裝為單檔自解壓縮安裝程式（可選 --stub、--level 1..=22 與 --sign-hook）
unbound-installer-cli pack \
  --manifest installer.toml \
  --source ./dist \
  --stub ./target/release/unbound-installer.exe \
  --output ./myapp-setup.exe \
  --level 9

# 零解壓縮讀取安裝包中繼資料與元件清單（支援 --json）
unbound-installer-cli inspect ./myapp-setup.exe --json

# 全量串流驗證 SHA-256 完整性
unbound-installer-cli verify ./myapp-setup.exe
```

## 靜默安裝 CLI 參數與結束代碼

### 執行時期命令列參數

| 參數 | 說明 |
| --- | --- |
| `-S, --silent` | 以無頭靜默模式執行（不啟動圖形化精靈視窗） |
| `--dir <PATH>` | 覆寫目標安裝目錄 |
| `--scope <user\|machine>` | 指定安裝範圍（目前使用者或全機安裝） |
| `--components <A,B>` | 明確指定要安裝的元件 ID 清單（以逗號分隔） |
| `--upgrade` / `--repair` / `--modify` / `--uninstall` | 明確指定生命週期操作（彼此互斥） |
| `--no-shortcuts` | 略過建立捷徑 |
| `--no-path` | 略過修改 `PATH` 環境變數 |
| `--dry-run` | 僅執行前置檢查與完整性驗證，不產生系統副作用 |
| `--force` | 強制執行（忽略執行中處理程序或同版本攔截） |
| `--log <FILE>` | 將安裝進度與結果附加寫入指定的日誌檔 |
| `--package <FILE>` | 使用外部 `UPKG` 安裝包檔案（覆寫內嵌載荷） |
| `-h, --help` / `-V, --version` | 輸出說明資訊或版本號碼並結束 |

### 標準化處理程序結束代碼

| 結束代碼 | 列舉名稱 | 含義 |
| --- | --- | --- |
| `0` | `Success` | 執行成功 |
| `1` | `GeneralError` | 未分類一般錯誤（清單、I/O、掛鉤或系統呼叫失敗） |
| `2` | `InvalidArguments` | 命令列參數無效或缺少載荷 |
| `3` | `ElevationRequired` | 需要系統管理員（UAC）權限 |
| `4` | `ProcessRunning` | 偵測到衝突的處理程序正在執行 |
| `5` | `InsufficientDiskSpace` | 目標磁碟區可用空間不足 |
| `6` | `IntegrityError` | 載荷 SHA-256 完整性驗證失敗 |
| `7` | `Cancelled` | 操作被使用者或外部取消訊號中斷 |
| `8` | `AlreadyInstalled` | 相同版本已安裝且未指定 `--force` |

## 預編譯發佈產物與下游整合

本儲存庫透過純手動觸發的 `.github/workflows/release.yml` 在 Windows (`x86_64-pc-windows-msvc`) 上建置並發佈預編譯工具與 Default Stub，供下游桌面應用程式封裝腳本依鎖定版本直接下載，省去下游 CI 重複編譯 Stub 的耗時。

### 發佈產物命名慣例

每次 GitHub Release 皆包含以下檔案：

| 檔案名稱 | 說明 |
| --- | --- |
| `unbound-installer-cli.exe` | 預編譯 Windows x64 封裝命令列工具（`init` / `validate` / `pack` / `inspect` / `verify`） |
| `unbound-installer.exe` | 預編譯 Windows x64 Default Stub（內建 Win11 Fluent 精靈與 `--silent` 靜默執行時期） |
| `unbound-installer-windows-x64.zip` | 同時包含 `unbound-installer-cli.exe` 與 `unbound-installer.exe` 的便利壓縮檔 |
| `SHA256SUMS.txt` | 標準 GNU `sha256sum` 格式校驗清單（`<64位小寫SHA256>  <檔名>`，涵蓋全部發佈產物） |

### 下游下載與 SHA-256 驗證範例（PowerShell）

建議下游封裝腳本鎖定特定版本標籤（例如 `v0.1.0`），下載後嚴格比對 `SHA256SUMS.txt` 再執行封裝，並保留離線原始碼建置作為備援路徑：

```powershell
$Tag = "v0.1.0"
$BaseUrl = "https://github.com/unbound-ui/unbound-installer/releases/download/$Tag"
$OutDir = ".\tools\unbound-installer\$Tag"
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

# 1. 下載校驗清單與預編譯二進位檔
foreach ($file in @("SHA256SUMS.txt", "unbound-installer-cli.exe", "unbound-installer.exe")) {
    Invoke-WebRequest -Uri "$BaseUrl/$file" -OutFile (Join-Path $OutDir $file)
}

# 2. 依 SHA256SUMS.txt 逐檔驗證完整性
$expected = @{}
foreach ($line in Get-Content (Join-Path $OutDir "SHA256SUMS.txt")) {
    if ($line -match '^([0-9a-f]{64})\s+\*?(.+)$') {
        $expected[$Matches[2].Trim()] = $Matches[1].ToLowerInvariant()
    }
}
foreach ($bin in @("unbound-installer-cli.exe", "unbound-installer.exe")) {
    $actual = (Get-FileHash -Algorithm SHA256 (Join-Path $OutDir $bin)).Hash.ToLowerInvariant()
    if ($actual -ne $expected[$bin]) {
        throw "SHA-256 驗證失敗: $bin (expected=$($expected[$bin]), actual=$actual)"
    }
}

# 3. 使用預編譯 CLI 與 Default Stub 封裝應用程式安裝檔
& (Join-Path $OutDir "unbound-installer-cli.exe") pack `
    --manifest .\installer.toml `
    --source .\dist `
    --stub (Join-Path $OutDir "unbound-installer.exe") `
    --output .\myapp-setup.exe
```

### 維護者手動發佈指令

儲存庫 `justfile` 提供與統一發佈規範對齊的本機觸發入口（底層呼叫 `gh workflow run release.yml`，支援 `tag_name`、`prerelease`、`draft`、`dry_run` 參數）：

```bash
# 演練建置與封裝：完整編譯 CLI + Default Stub、執行冒煙測試並上傳 Workflow Artifact，不建立 Tag 或 Release
just release-dry [VERSION] [REF]

# 建立 Draft Release（草稿發佈，供人工覆核產物後再公開）
just release-draft [VERSION] [REF]

# 正式發佈（自動建立或沿用 Tag 與 GitHub Release；tag 含 '-' 時自動標記為 prerelease）
just release [VERSION] [REF]
```

## 本機建置與驗證

儲存庫採用 Rust Edition 2024 與宣告式測試分區（`core`、`cli`、`ui`）：

```bash
# 程式碼格式檢查
cargo fmt --all -- --check

# 全工作區 Clippy 靜態分析（零警告）
cargo clippy --workspace --all-targets --all-features -- -D warnings

# 執行全工作區測試
cargo nextest run --workspace

# 執行儲存庫治理門禁（語言守衛與 ADR 檢查）
pengj-templates-cli gate check
pengj-templates-cli gate check-adr
pengj-templates-cli check-lang --dir .
```

## 文件與貢獻指南

- [貢獻指南](../../CONTRIBUTING.md) — 環境準備、本機診斷與貢獻流程。
- [領域詞彙表](../../GLOSSARY.md) — 核心術語、生命週期定義與 UPKG 架構概念。
- [架構決策記錄（ADR）](../adr) — 歷史架構決策與設計考量。

## 授權條款

本專案採用雙重開源授權條款，您可任選其一遵循：

- [MIT 授權條款](../../LICENSE-MIT)
- [Apache 2.0 授權條款](../../LICENSE-APACHE)
