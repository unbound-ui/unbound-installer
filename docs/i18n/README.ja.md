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
  <a href="./README.zh-TW.md">繁體中文</a> ·
  <strong>日本語</strong> ·
  <a href="./README.ko.md">한국어</a> ·
  <a href="./README.es.md">Español</a> ·
  <a href="./README.de.md">Deutsch</a> ·
  <a href="./README.fr.md">Français</a>
</p>

Rust と [Unbound-UI](https://github.com/unbound-ui/unbound-ui) で構築された、Windows 11 向けのモダンな宣言型・デュアルモード自己完結型デスクトップアプリインストーラーフレームワークです。

## 主な特長

- **デュアルモード単一ファイルランタイム**：同一のインストーラー実行ファイルが、デフォルトでは Windows 11 Fluent グラフィカルウィザードを起動し、`--silent` / `-S` を渡すと即座にヘッドレスのサイレント CLI へ切り替わります。エンタープライズ展開や自動化された CI パイプラインにシームレスに適合します。
- **Windows 11 Fluent ネイティブ体験**：Mica マテリアル背景、最大化ボタンのない角丸タイトルバー、OS に自動追従するライト／ダークテーマとアクセントカラー、ネイティブフォルダ選択ダイアログ、スレッド間のリアルタイム進捗・ログストリーミングをサポートします。
- **トランザクション安全インストールエンジン**：新規インストール、アップグレード、修復、コンポーネント変更、クリーンなアンインストールの全ライフサイクルをサポート。LIFO トランザクションジャーナル（`TransactionJournal`）により、どの段階で失敗またはキャンセルされても、ファイル・レジストリ・ショートカット・`PATH`・ARP 登録を自動ロールバックします。
- **UPKG 自己解凍アーカイブプロトコル**：`[Stub 実行ファイル][UTF-8 TOML マニフェスト][Zstd+Tar ペイロード][72 バイト固定長トレイラー]` 構造を採用し、O(1) のゼロ展開メタデータ読み取り、全量ストリーミング SHA-256 整合性検証、パストラバーサルおよびシンボリックリンク防御、展開クォータ制限を実現します。
- **クロスプラットフォームでテスト可能な設計**：`SystemAdapter`、`PayloadSource`、`ProgressSink`、`CancellationToken` の 4 つの抽象化境界により、Linux と Windows の両方でオフラインの E2E テストとヘッドレス UI インタラクションテストを実行できます。

## 6-Crate Workspace アーキテクチャ

| Crate | 責務 |
| --- | --- |
| `unbound-installer-core` | OS 非依存のコアライブラリ：宣言型マニフェスト（`InstallerManifest`）、変数展開、トランザクションエンジン（`InstallEngine`）、LIFO ロールバックジャーナル、永続化レシート（`InstallReceipt`）、ランタイム CLI パーサー。 |
| `unbound-installer-pack` | `UPKG` 単一ファイル自己解凍パッカー（`UpkgPacker`）、ゼロ展開リーダー（`UpkgReader`）、安全な展開ガード、`PayloadSource` 実装。 |
| `unbound-installer-win` | Windows ネイティブ Win32/COM システム統合層（`WindowsSystemAdapter`）、非 Windows ローカルファイルシステムアダプター（`NativeSystemAdapter`）、障害注入対応のインメモリシミュレーター（`MockSystemAdapter`）。 |
| `unbound-installer-ui` | Unbound-UI ベースの Windows 11 Fluent グラフィカルインストールウィザード（`InstallerApp`）およびヘッドレスウィザード状態機械（`WizardViewModel`）。 |
| `unbound-installer-cli` | 開発者および CI 向けパッケージング CLI ツール（`init` / `validate` / `pack` / `inspect` / `verify`）。 |
| `unbound-installer`（ルート） | 統合 SDK 再エクスポートおよびデュアルモード自己完結型ランタイム Stub エントリポイント（`runtime` モジュールおよびバイナリ実行ファイル）。 |

## 宣言型マニフェスト例（`installer.toml`）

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

## 開発者向けパッケージング CLI コマンド一覧

`unbound-installer-cli` は、マニフェストのひな形生成から署名付きパッケージング、検査、整合性検証までの一連のツールチェーンを提供します：

```bash
# 標準的なスターター installer.toml を生成
unbound-installer-cli init --output installer.toml --app-id com.example.myapp --name "My App" --version 1.0.0

# マニフェストを解析してセマンティック検証を実行
unbound-installer-cli validate installer.toml

# 単一ファイル自己解凍インストーラーにパッケージ化（オプションで --stub、--level 1..=22、--sign-hook を指定可能）
unbound-installer-cli pack \
  --manifest installer.toml \
  --source ./dist \
  --stub ./target/release/unbound-installer.exe \
  --output ./myapp-setup.exe \
  --level 9

# ゼロ展開でインストーラーのメタデータとコンポーネント一覧を読み取り（--json 対応）
unbound-installer-cli inspect ./myapp-setup.exe --json

# 全量ストリーミングで SHA-256 整合性検証を実行
unbound-installer-cli verify ./myapp-setup.exe
```

## サイレントインストール CLI 引数と終了コード

### ランタイムコマンドライン引数

| 引数 | 説明 |
| --- | --- |
| `-S, --silent` | ヘッドレスのサイレントモードで実行（GUI ウィザードを起動しない） |
| `--dir <PATH>` | インストール先ディレクトリを上書き指定 |
| `--scope <user\|machine>` | インストールスコープを指定（現在のユーザーまたはマシン全体） |
| `--components <A,B>` | インストールするコンポーネント ID リストを明示指定（カンマ区切り） |
| `--upgrade` / `--repair` / `--modify` / `--uninstall` | ライフサイクル操作を明示指定（相互排他） |
| `--no-shortcuts` | ショートカットの作成をスキップ |
| `--no-path` | `PATH` 環境変数の変更をスキップ |
| `--dry-run` | 事前チェックと整合性検証のみを実行し、システムへの副作用を発生させない |
| `--force` | 強制実行（実行中プロセスまたは同一バージョンによるブロックを無視） |
| `--log <FILE>` | インストール進捗と結果を指定したログファイルへ追記 |
| `--package <FILE>` | 外部 `UPKG` パッケージファイルを使用（埋め込みペイロードを上書き） |
| `-h, --help` / `-V, --version` | ヘルプ情報またはバージョン番号を出力して終了 |

### 標準化プロセス終了コード

| 終了コード | 列挙子名 | 意味 |
| --- | --- | --- |
| `0` | `Success` | 正常終了 |
| `1` | `GeneralError` | 未分類の一般エラー（マニフェスト、I/O、フック、またはシステムコール失敗） |
| `2` | `InvalidArguments` | コマンドライン引数が無効、またはペイロードが欠落 |
| `3` | `ElevationRequired` | 管理者（UAC）権限の昇格が必要 |
| `4` | `ProcessRunning` | 競合するプロセスが実行中であることを検出 |
| `5` | `InsufficientDiskSpace` | 対象ボリュームの空きディスク容量が不足 |
| `6` | `IntegrityError` | ペイロードの SHA-256 整合性検証に失敗 |
| `7` | `Cancelled` | ユーザーまたは外部キャンセルシグナルによる中断 |
| `8` | `AlreadyInstalled` | 同一バージョンが既にインストールされており `--force` が未指定 |

## プリビルド配布物と下流プロジェクト連携

本リポジトリは手動トリガーの `.github/workflows/release.yml` により Windows (`x86_64-pc-windows-msvc`) 上でプリビルドツールおよび Default Stub をビルド・公開します。下流のデスクトップアプリパッケージングスクリプトはバージョンを固定して直接取得でき、下流 CI で Stub を毎回コンパイルする時間を削減できます。

### リリース成果物の命名規約

各 GitHub Release には以下のファイルが含まれます：

| ファイル名 | 説明 |
| --- | --- |
| `unbound-installer-cli.exe` | プリビルド済み Windows x64 パッケージング CLI（`init` / `validate` / `pack` / `inspect` / `verify`） |
| `unbound-installer.exe` | プリビルド済み Windows x64 Default Stub（Win11 Fluent ウィザードおよび `--silent` ランタイム内蔵） |
| `unbound-installer-windows-x64.zip` | `unbound-installer-cli.exe` と `unbound-installer.exe` をまとめたアーカイブ |
| `SHA256SUMS.txt` | 標準 GNU `sha256sum` 形式のチェックサム一覧（`<64桁小文字SHA256>  <ファイル名>`、全成果物を網羅） |

### 下流での取得と SHA-256 検証例（PowerShell）

下流パッケージングスクリプトでは特定のバージョンタグ（例：`v0.1.0`）を固定し、ダウンロード後に `SHA256SUMS.txt` と厳密に照合してからパッケージングを実行すること、およびオフラインのソースビルドをフォールバック経路として保持することを推奨します：

```powershell
$Tag = "v0.1.0"
$BaseUrl = "https://github.com/unbound-ui/unbound-installer/releases/download/$Tag"
$OutDir = ".\tools\unbound-installer\$Tag"
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

# 1. チェックサム一覧とプリビルドバイナリをダウンロード
foreach ($file in @("SHA256SUMS.txt", "unbound-installer-cli.exe", "unbound-installer.exe")) {
    Invoke-WebRequest -Uri "$BaseUrl/$file" -OutFile (Join-Path $OutDir $file)
}

# 2. SHA256SUMS.txt に基づいて各ファイルの整合性を検証
$expected = @{}
foreach ($line in Get-Content (Join-Path $OutDir "SHA256SUMS.txt")) {
    if ($line -match '^([0-9a-f]{64})\s+\*?(.+)$') {
        $expected[$Matches[2].Trim()] = $Matches[1].ToLowerInvariant()
    }
}
foreach ($bin in @("unbound-installer-cli.exe", "unbound-installer.exe")) {
    $actual = (Get-FileHash -Algorithm SHA256 (Join-Path $OutDir $bin)).Hash.ToLowerInvariant()
    if ($actual -ne $expected[$bin]) {
        throw "SHA-256 verification failed: $bin (expected=$($expected[$bin]), actual=$actual)"
    }
}

# 3. プリビルド CLI と Default Stub でアプリインストーラーをパッケージ化
& (Join-Path $OutDir "unbound-installer-cli.exe") pack `
    --manifest .\installer.toml `
    --source .\dist `
    --stub (Join-Path $OutDir "unbound-installer.exe") `
    --output .\myapp-setup.exe
```

### メンテナー向け手動リリースコマンド

リポジトリの `justfile` には、統一リリース規約に沿ったローカルトリガーコマンドが用意されています（内部で `gh workflow run release.yml` を呼び出し、`tag_name`、`prerelease`、`draft`、`dry_run` 引数をサポートします）：

```bash
# ドライランビルド＆パッケージング：CLI + Default Stub を完全ビルドし、スモーク検証と Workflow Artifact アップロードのみ実施（Tag / Release は作成しない）
just release-dry [VERSION] [REF]

# Draft Release を作成（人手による成果物確認後に公開）
just release-draft [VERSION] [REF]

# 正式リリース（Tag と GitHub Release を自動作成または再利用；tag に '-' を含む場合は自動的に prerelease 指定）
just release [VERSION] [REF]
```

## ローカルビルドと検証

本リポジトリは Rust Edition 2024 と宣言型テストパーティション（`core`、`cli`、`ui`）を採用しています：

```bash
# コードフォーマットチェック
cargo fmt --all -- --check

# ワークスペース全体の Clippy 静的解析（警告ゼロ）
cargo clippy --workspace --all-targets --all-features -- -D warnings

# ワークスペース全体のテスト実行
cargo nextest run --workspace

# リポジトリガバナンスゲート実行（言語ガードおよび ADR チェック）
pengj-templates-cli gate check
pengj-templates-cli gate check-adr
pengj-templates-cli check-lang --dir .
```

## ドキュメントとコントリビューション

- [コントリビューションガイド](../../CONTRIBUTING.md) — 環境構築、ローカル診断、コントリビューション手順。
- [ドメイン用語集](../../GLOSSARY.md) — 主要用語、ライフサイクル定義、UPKG アーキテクチャ用語。
- [アーキテクチャ決定記録（ADR）](../adr) — 過去のアーキテクチャ決定と設計背景。

## ライセンス

本プロジェクトはデュアルライセンスを採用しており、以下のいずれかを選択して利用できます：

- [MIT License](../../LICENSE-MIT)
- [Apache License, Version 2.0](../../LICENSE-APACHE)
