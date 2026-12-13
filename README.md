# unbound-installer

<p align="center">
  <a href="LICENSE-MIT"><img src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg" alt="License: MIT OR Apache-2.0"></a>
  <a href="https://www.rust-lang.org/"><img src="https://img.shields.io/badge/rust-edition%202024-orange.svg" alt="Rust Edition 2024"></a>
  <a href="https://github.com/unbound-ui/unbound-installer/releases"><img src="https://img.shields.io/github/v/release/unbound-ui/unbound-installer?include_prereleases" alt="GitHub Release"></a>
  <a href="https://github.com/unbound-ui/unbound-installer/actions/workflows/gate.yml"><img src="https://github.com/unbound-ui/unbound-installer/actions/workflows/gate.yml/badge.svg" alt="Gate"></a>
  <a href="https://github.com/unbound-ui/unbound-installer"><img src="https://img.shields.io/badge/platform-Windows%2011-0078D4.svg" alt="Platform: Windows 11"></a>
</p>

<p align="center">
  <strong>English</strong> ·
  <a href="docs/i18n/README.zh-CN.md">简体中文</a> ·
  <a href="docs/i18n/README.zh-TW.md">繁體中文</a> ·
  <a href="docs/i18n/README.ja.md">日本語</a> ·
  <a href="docs/i18n/README.ko.md">한국어</a> ·
  <a href="docs/i18n/README.es.md">Español</a> ·
  <a href="docs/i18n/README.de.md">Deutsch</a> ·
  <a href="docs/i18n/README.fr.md">Français</a>
</p>

A modern, declarative, dual-mode self-contained desktop application installer framework for Windows 11, built with Rust and [Unbound-UI](https://github.com/unbound-ui/unbound-ui).

## Highlights

- **Dual-Mode Single-File Runtime**: The same installer executable launches a native Windows 11 Fluent graphical wizard by default, and switches instantly to a headless silent CLI when passed `--silent` / `-S`—seamlessly supporting enterprise deployment and automated CI pipelines.
- **Native Windows 11 Fluent Experience**: Supports Mica backdrop materials, rounded borderless title bars without maximize buttons, automatic light/dark theme and accent color synchronization with the OS, native folder pickers, and cross-thread real-time progress and log streaming.
- **Transactional Safe Installation Engine**: Full lifecycle support for fresh install, upgrade, repair, component modification, and clean uninstall. Backed by a LIFO transaction journal (`TransactionJournal`), any failure or cancellation automatically rolls back files, registry keys, shortcuts, `PATH` entries, and Add/Remove Programs (ARP) registrations.
- **UPKG Self-Extracting Archive Protocol**: Uses a `[Stub Executable][UTF-8 TOML Manifest][Zstd+Tar Payload][72-byte Fixed Trailer]` binary layout, enabling O(1) zero-extraction metadata inspection, full streaming SHA-256 integrity verification, path-traversal and symlink protection, and extraction quota enforcement.
- **Cross-Platform Testable Architecture**: Powered by four core abstraction seams (`SystemAdapter`, `PayloadSource`, `ProgressSink`, and `CancellationToken`), enabling offline end-to-end tests and headless UI interaction tests on both Linux and Windows.

## 6-Crate Workspace Architecture

| Crate | Responsibility |
| --- | --- |
| `unbound-installer-core` | OS-independent core library: declarative manifest (`InstallerManifest`), variable expansion, transaction engine (`InstallEngine`), LIFO rollback journal, persistent install receipt (`InstallReceipt`), and runtime CLI parser. |
| `unbound-installer-pack` | `UPKG` single-file self-extracting packer (`UpkgPacker`), zero-extraction reader (`UpkgReader`), safe extraction guards, and `PayloadSource` implementation. |
| `unbound-installer-win` | Native Windows Win32/COM system integration (`WindowsSystemAdapter`), non-Windows local filesystem adapter (`NativeSystemAdapter`), and fault-injectable in-memory simulator (`MockSystemAdapter`). |
| `unbound-installer-ui` | Windows 11 Fluent graphical setup wizard built on Unbound-UI (`InstallerApp`) and headless wizard state machine (`WizardViewModel`). |
| `unbound-installer-cli` | Developer and CI packaging CLI (`init` / `validate` / `pack` / `inspect` / `verify`). |
| `unbound-installer` (root) | Unified SDK re-exports and the dual-mode self-contained runtime stub entry point (`runtime` module and binary executable). |

## Declarative Manifest Example (`installer.toml`)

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

## Developer Packaging CLI Overview

`unbound-installer-cli` provides a complete toolchain from manifest scaffolding to signed packaging, inspection, and integrity verification:

```bash
# Generate a standard starter installer.toml
unbound-installer-cli init --output installer.toml --app-id com.example.myapp --name "My App" --version 1.0.0

# Parse and run semantic validation
unbound-installer-cli validate installer.toml

# Pack into a single-file self-extracting installer (optional --stub, --level 1..=22, and --sign-hook)
unbound-installer-cli pack \
  --manifest installer.toml \
  --source ./dist \
  --stub ./target/release/unbound-installer.exe \
  --output ./myapp-setup.exe \
  --level 9

# Inspect installer metadata and components with zero extraction (supports --json)
unbound-installer-cli inspect ./myapp-setup.exe --json

# Run full streaming SHA-256 integrity verification
unbound-installer-cli verify ./myapp-setup.exe
```

## Silent Install CLI Flags & Exit Codes

### Runtime Command-Line Arguments

| Argument | Description |
| --- | --- |
| `-S, --silent` | Run in headless silent mode without launching the GUI wizard |
| `--dir <PATH>` | Override the target installation directory |
| `--scope <user\|machine>` | Specify installation scope (current user or machine-wide) |
| `--components <A,B>` | Explicitly specify component IDs to install (comma-separated) |
| `--upgrade` / `--repair` / `--modify` / `--uninstall` | Explicitly specify the lifecycle action (mutually exclusive) |
| `--no-shortcuts` | Skip creating shortcuts |
| `--no-path` | Skip modifying the `PATH` environment variable |
| `--dry-run` | Run preflight checks and integrity verification only, with no system side effects |
| `--force` | Force execution (bypass running-process or same-version checks) |
| `--log <FILE>` | Append installation progress and results to the specified log file |
| `--package <FILE>` | Use an external `UPKG` package file (overrides embedded payload) |
| `-h, --help` / `-V, --version` | Print help information or version number and exit |

### Standardized Process Exit Codes

| Exit Code | Enum Variant | Meaning |
| --- | --- | --- |
| `0` | `Success` | Operation completed successfully |
| `1` | `GeneralError` | Uncategorized general error (manifest, I/O, hook, or system call failure) |
| `2` | `InvalidArguments` | Invalid command-line arguments or missing payload |
| `3` | `ElevationRequired` | Administrator (UAC) elevation is required |
| `4` | `ProcessRunning` | Conflicting process detected as currently running |
| `5` | `InsufficientDiskSpace` | Insufficient free disk space on the target volume |
| `6` | `IntegrityError` | Payload SHA-256 integrity verification failed |
| `7` | `Cancelled` | Operation interrupted by user or external cancellation signal |
| `8` | `AlreadyInstalled` | The same version is already installed and `--force` was not specified |

## Precompiled Release Artifacts & Downstream Integration

This repository builds and publishes precompiled tools and the Default Stub on Windows (`x86_64-pc-windows-msvc`) via the manually triggered `.github/workflows/release.yml` workflow. Downstream desktop application packaging scripts can download pinned versions directly, eliminating the overhead of recompiling the stub in downstream CI pipelines.

### Release Artifact Naming Convention

Each GitHub Release includes the following files:

| File Name | Description |
| --- | --- |
| `unbound-installer-cli.exe` | Precompiled Windows x64 packaging CLI (`init` / `validate` / `pack` / `inspect` / `verify`) |
| `unbound-installer.exe` | Precompiled Windows x64 Default Stub (includes the Win11 Fluent wizard and `--silent` runtime) |
| `unbound-installer-windows-x64.zip` | Convenience archive containing both `unbound-installer-cli.exe` and `unbound-installer.exe` |
| `SHA256SUMS.txt` | Standard GNU `sha256sum` checksum manifest (`<64-char lowercase SHA256>  <filename>`) covering all release artifacts |

### Downstream Fetch & SHA-256 Verification Example (PowerShell)

Downstream packaging scripts should pin a specific release tag (e.g., `v0.1.0`), verify downloads strictly against `SHA256SUMS.txt` before packing, and keep an offline source build as a fallback path:

```powershell
$Tag = "v0.1.0"
$BaseUrl = "https://github.com/unbound-ui/unbound-installer/releases/download/$Tag"
$OutDir = ".\tools\unbound-installer\$Tag"
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

# 1. Download checksum manifest and precompiled binaries
foreach ($file in @("SHA256SUMS.txt", "unbound-installer-cli.exe", "unbound-installer.exe")) {
    Invoke-WebRequest -Uri "$BaseUrl/$file" -OutFile (Join-Path $OutDir $file)
}

# 2. Verify integrity of each file against SHA256SUMS.txt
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

# 3. Pack the application installer using the precompiled CLI and Default Stub
& (Join-Path $OutDir "unbound-installer-cli.exe") pack `
    --manifest .\installer.toml `
    --source .\dist `
    --stub (Join-Path $OutDir "unbound-installer.exe") `
    --output .\myapp-setup.exe
```

### Maintainer Manual Release Commands

The repository `justfile` provides local trigger commands aligned with the unified release workflow (invoking `gh workflow run release.yml` with `tag_name`, `prerelease`, `draft`, and `dry_run` inputs):

```bash
# Dry-run build & packaging: compile CLI + Default Stub, run smoke verification, and upload Workflow Artifacts without creating a Tag or Release
just release-dry [VERSION] [REF]

# Create a Draft Release for manual artifact review before publishing
just release-draft [VERSION] [REF]

# Publish an official release (creates or reuses Tag and GitHub Release; tags containing '-' are automatically marked as prerelease)
just release [VERSION] [REF]
```

## Local Build & Verification

This repository uses Rust Edition 2024 and declarative test partitions (`core`, `cli`, `ui`):

```bash
# Check code formatting
cargo fmt --all -- --check

# Run workspace-wide Clippy static analysis (zero warnings)
cargo clippy --workspace --all-targets --all-features -- -D warnings

# Run workspace-wide tests
cargo nextest run --workspace

# Run repository governance gates (language guard and ADR checks)
pengj-templates-cli gate check
pengj-templates-cli gate check-adr
pengj-templates-cli check-lang --dir .
```

## Documentation & Contributing

- [Contributing Guide](CONTRIBUTING.md) — Environment setup, local diagnostics, and contribution workflow.
- [Domain Glossary](GLOSSARY.md) — Core terminology, lifecycle definitions, and UPKG architecture terms.
- [Architecture Decision Records (ADRs)](docs/adr) — Historical architecture decisions and design rationale.

## License

Dual-licensed under either of the following, at your option:

- [MIT License](LICENSE-MIT)
- [Apache License, Version 2.0](LICENSE-APACHE)
