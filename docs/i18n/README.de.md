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
  <a href="./README.ja.md">日本語</a> ·
  <a href="./README.ko.md">한국어</a> ·
  <a href="./README.es.md">Español</a> ·
  <strong>Deutsch</strong> ·
  <a href="./README.fr.md">Français</a>
</p>

Ein modernes, deklaratives, duales und eigenständiges Desktop-Installer-Framework für Windows 11, entwickelt mit Rust und [Unbound-UI](https://github.com/unbound-ui/unbound-ui).

## Highlights

- **Dual-Mode-Einzeldatei-Laufzeit**: Dieselbe ausführbare Installer-Datei startet standardmäßig einen nativen Windows-11-Fluent-Assistenten und wechselt bei Übergabe von `--silent` / `-S` sofort in eine Headless-Silent-CLI – ideal für Unternehmens-Deployments und automatisierte CI-Pipelines.
- **Natives Windows-11-Fluent-Erlebnis**: Unterstützt Mica-Hintergrundmaterialien, abgerundete Titelleisten ohne Maximieren-Schaltfläche, automatische Anpassung an Hell-/Dunkel-Design und Akzentfarbe des Systems, native Ordnerauswahl sowie threadübergreifendes Echtzeit-Fortschritts- und Log-Streaming.
- **Transaktionssichere Installations-Engine**: Vollständige Lebenszyklus-Unterstützung für Neuinstallation, Upgrade, Reparatur, Komponentenänderung und saubere Deinstallation. Dank LIFO-Transaktionsjournal (`TransactionJournal`) werden bei Fehlern oder Abbruch Dateien, Registry-Einträge, Verknüpfungen, `PATH`-Einträge und ARP-Registrierungen automatisch zurückgerollt.
- **Selbstentpackendes UPKG-Archivprotokoll**: Verwendet das Binärlayout `[Stub-Executable][UTF-8-TOML-Manifest][Zstd+Tar-Payload][72-Byte-Festlängen-Trailer]` für O(1)-Metadatenauslesung ohne Entpacken, vollständige Streaming-SHA-256-Integritätsprüfung, Schutz vor Path-Traversal und Symlinks sowie Entpackungsquoten.
- **Plattformübergreifend testbare Architektur**: Durch vier zentrale Abstraktionsschnittstellen (`SystemAdapter`, `PayloadSource`, `ProgressSink`, `CancellationToken`) lassen sich Offline-Ende-zu-Ende-Tests und Headless-UI-Interaktionstests sowohl unter Linux als auch unter Windows ausführen.

## 6-Crate-Workspace-Architektur

| Crate | Verantwortungsbereich |
| --- | --- |
| `unbound-installer-core` | Betriebssystemunabhängige Kernbibliothek: deklaratives Manifest (`InstallerManifest`), Variablenexpansion, Transaktions-Engine (`InstallEngine`), LIFO-Rollback-Journal, persistente Installationsquittung (`InstallReceipt`) und Laufzeit-CLI-Parser. |
| `unbound-installer-pack` | Selbstentpackender `UPKG`-Einzeldatei-Packer (`UpkgPacker`), Zero-Extraction-Reader (`UpkgReader`), Sicherheitsprüfungen beim Entpacken und `PayloadSource`-Implementierung. |
| `unbound-installer-win` | Native Windows-Win32/COM-Systemintegration (`WindowsSystemAdapter`), lokaler Dateisystem-Adapter für Nicht-Windows-Plattformen (`NativeSystemAdapter`) und In-Memory-Simulator mit Fehlerinjektion (`MockSystemAdapter`). |
| `unbound-installer-ui` | Auf Unbound-UI basierender grafischer Windows-11-Fluent-Installationsassistent (`InstallerApp`) und Headless-Zustandsautomat (`WizardViewModel`). |
| `unbound-installer-cli` | Paketierungs-CLI für Entwickler und CI (`init` / `validate` / `pack` / `inspect` / `verify`). |
| `unbound-installer` (Root) | Einheitliche SDK-Re-Exporte sowie Dual-Mode-Runtime-Stub-Einstiegspunkt (`runtime`-Modul und ausführbare Binärdatei). |

## Beispiel für ein deklaratives Manifest (`installer.toml`)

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

## Übersicht der Entwickler-CLI-Befehle

`unbound-installer-cli` bietet eine vollständige Toolchain vom Erstellen einer Manifest-Vorlage über signiertes Paketieren bis zur Inspektion und Integritätsprüfung:

```bash
# Standardmäßige Starter-Datei installer.toml generieren
unbound-installer-cli init --output installer.toml --app-id com.example.myapp --name "My App" --version 1.0.0

# Manifest parsen und semantisch validieren
unbound-installer-cli validate installer.toml

# Als selbstentpackende Einzeldatei paketieren (optional: --stub, --level 1..=22 und --sign-hook)
unbound-installer-cli pack \
  --manifest installer.toml \
  --source ./dist \
  --stub ./target/release/unbound-installer.exe \
  --output ./myapp-setup.exe \
  --level 9

# Metadaten und Komponentenliste ohne Entpacken auslesen (unterstützt --json)
unbound-installer-cli inspect ./myapp-setup.exe --json

# Vollständige Streaming-SHA-256-Integritätsprüfung ausführen
unbound-installer-cli verify ./myapp-setup.exe
```

## Silent-Install-CLI-Parameter & Exit-Codes

### Laufzeit-Kommandozeilenargumente

| Parameter | Beschreibung |
| --- | --- |
| `-S, --silent` | Im Headless-Silent-Modus ausführen (ohne grafischen Assistenten) |
| `--dir <PATH>` | Ziel-Installationsverzeichnis überschreiben |
| `--scope <user\|machine>` | Installationsbereich festlegen (aktueller Benutzer oder gesamtes System) |
| `--components <A,B>` | Zu installierende Komponenten-IDs explizit angeben (kommagetrennt) |
| `--upgrade` / `--repair` / `--modify` / `--uninstall` | Lebenszyklus-Aktion explizit angeben (schließen sich gegenseitig aus) |
| `--no-shortcuts` | Erstellung von Verknüpfungen überspringen |
| `--no-path` | Änderung der `PATH`-Umgebungsvariable überspringen |
| `--dry-run` | Nur Vorabprüfungen und Integritätsprüfung ohne Systemänderungen ausführen |
| `--force` | Ausführung erzwingen (Prüfungen auf laufende Prozesse oder gleiche Version ignorieren) |
| `--log <FILE>` | Installationsfortschritt und -ergebnis an die angegebene Protokolldatei anhängen |
| `--package <FILE>` | Externe `UPKG`-Paketdatei verwenden (überschreibt eingebettete Payload) |
| `-h, --help` / `-V, --version` | Hilfe oder Versionsnummer ausgeben und beenden |

### Standardisierte Prozess-Exit-Codes

| Exit-Code | Enum-Variante | Bedeutung |
| --- | --- | --- |
| `0` | `Success` | Erfolgreich abgeschlossen |
| `1` | `GeneralError` | Nicht klassifizierter allgemeiner Fehler (Manifest, I/O, Hook oder Systemaufruf) |
| `2` | `InvalidArguments` | Ungültige Kommandozeilenargumente oder fehlende Payload |
| `3` | `ElevationRequired` | Administratorrechte (UAC) erforderlich |
| `4` | `ProcessRunning` | Konfliktierender laufender Prozess erkannt |
| `5` | `InsufficientDiskSpace` | Nicht genügend freier Speicherplatz auf dem Zielvolume |
| `6` | `IntegrityError` | SHA-256-Integritätsprüfung der Payload fehlgeschlagen |
| `7` | `Cancelled` | Vorgang durch Benutzer oder externes Abbruchsignal unterbrochen |
| `8` | `AlreadyInstalled` | Gleiche Version bereits installiert und `--force` nicht angegeben |

## Vorkompilierte Release-Artefakte & Downstream-Integration

Dieses Repository erstellt und veröffentlicht vorkompilierte Werkzeuge sowie den Default Stub für Windows (`x86_64-pc-windows-msvc`) über den manuell ausgelösten Workflow `.github/workflows/release.yml`. Nachgelagerte Paketierungsskripte können gepinnte Versionen direkt herunterladen und vermeiden so das wiederholte Kompilieren des Stubs in nachgelagerten CI-Pipelines.

### Namenskonvention der Release-Artefakte

Jedes GitHub Release enthält die folgenden Dateien:

| Dateiname | Beschreibung |
| --- | --- |
| `unbound-installer-cli.exe` | Vorkompilierte Windows-x64-Paketierungs-CLI (`init` / `validate` / `pack` / `inspect` / `verify`) |
| `unbound-installer.exe` | Vorkompilierter Windows-x64-Default-Stub (inkl. Win11-Fluent-Assistent und `--silent`-Laufzeit) |
| `unbound-installer-windows-x64.zip` | Komfortarchiv mit sowohl `unbound-installer-cli.exe` als auch `unbound-installer.exe` |
| `SHA256SUMS.txt` | Prüfsummendatei im GNU-`sha256sum`-Format (`<64-stelliger Kleinbuchstaben-SHA256>  <Dateiname>`) für alle Artefakte |

### Downstream-Download & SHA-256-Prüfung (PowerShell-Beispiel)

Nachgelagerte Skripte sollten ein festes Release-Tag (z. B. `v0.1.0`) pinnen, die heruntergeladenen Dateien strikt gegen `SHA256SUMS.txt` prüfen und einen Offline-Quellcode-Build als Fallback bereithalten:

```powershell
$Tag = "v0.1.0"
$BaseUrl = "https://github.com/unbound-ui/unbound-installer/releases/download/$Tag"
$OutDir = ".\tools\unbound-installer\$Tag"
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

# 1. Prüfsummendatei und vorkompilierte Binärdateien herunterladen
foreach ($file in @("SHA256SUMS.txt", "unbound-installer-cli.exe", "unbound-installer.exe")) {
    Invoke-WebRequest -Uri "$BaseUrl/$file" -OutFile (Join-Path $OutDir $file)
}

# 2. Integrität jeder Datei anhand von SHA256SUMS.txt prüfen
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

# 3. Anwendungs-Installer mit vorkompilierter CLI und Default Stub paketieren
& (Join-Path $OutDir "unbound-installer-cli.exe") pack `
    --manifest .\installer.toml `
    --source .\dist `
    --stub (Join-Path $OutDir "unbound-installer.exe") `
    --output .\myapp-setup.exe
```

### Manuelle Release-Befehle für Maintainer

Das `justfile` des Repositories stellt lokale Auslösebefehle bereit, die auf den einheitlichen Release-Workflow abgestimmt sind (ruft `gh workflow run release.yml` mit den Parametern `tag_name`, `prerelease`, `draft` und `dry_run` auf):

```bash
# Probelauf für Build & Paketierung: CLI + Default Stub kompilieren, Smoke-Tests ausführen und Workflow-Artefakte hochladen, ohne Tag oder Release anzulegen
just release-dry [VERSION] [REF]

# Draft Release erstellen (zur manuellen Prüfung der Artefakte vor der Veröffentlichung)
just release-draft [VERSION] [REF]

# Offizielles Release veröffentlichen (erstellt oder nutzt Tag und GitHub Release; Tags mit '-' werden automatisch als prerelease markiert)
just release [VERSION] [REF]
```

## Lokaler Build & Verifizierung

Dieses Repository verwendet Rust Edition 2024 und deklarative Testpartitionen (`core`, `cli`, `ui`):

```bash
# Codeformatierung prüfen
cargo fmt --all -- --check

# Workspace-weite Clippy-Analyse (null Warnungen)
cargo clippy --workspace --all-targets --all-features -- -D warnings

# Workspace-weite Tests ausführen
cargo nextest run --workspace

# Repository-Governance-Gates ausführen (Sprachprüfung und ADR-Prüfung)
pengj-templates-cli gate check
pengj-templates-cli gate check-adr
pengj-templates-cli check-lang --dir .
```

## Dokumentation & Mitwirken

- [Beitragsleitfaden](../../CONTRIBUTING.md) — Umgebungseinrichtung, lokale Diagnose und Beitragsprozess.
- [Domänenglossar](../../GLOSSARY.md) — Kernbegriffe, Lebenszyklus-Definitionen und UPKG-Architekturkonzepte.
- [Architecture Decision Records (ADRs)](../adr) — Historische Architekturentscheidungen und Entwurfsbegründungen.

## Lizenz

Dual-lizenziert nach Ihrer Wahl unter einer der folgenden Lizenzen:

- [MIT-Lizenz](../../LICENSE-MIT)
- [Apache-Lizenz, Version 2.0](../../LICENSE-APACHE)
