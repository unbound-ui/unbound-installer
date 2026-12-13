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
  <a href="./README.de.md">Deutsch</a> ·
  <strong>Français</strong>
</p>

Un framework moderne, déclaratif, bimode et autonome pour créer des programmes d'installation d'applications de bureau sur Windows 11, conçu avec Rust et [Unbound-UI](https://github.com/unbound-ui/unbound-ui).

## Points forts

- **Exécutable unique bimode** : Le même fichier exécutable lance par défaut un assistant graphique natif Windows 11 Fluent et bascule instantanément vers une interface CLI silencieuse sans affichage avec `--silent` / `-S`, s'intégrant parfaitement aux déploiements d'entreprise et aux pipelines CI automatisés.
- **Expérience native Windows 11 Fluent** : Prise en charge des matériaux d'arrière-plan Mica, des barres de titre arrondies sans bouton d'agrandissement, de la synchronisation automatique avec le thème clair/sombre et la couleur d'accentuation du système, du sélecteur natif de dossiers et du streaming en temps réel de la progression et des journaux inter-threads.
- **Moteur d'installation transactionnel sécurisé** : Gestion complète du cycle de vie pour l'installation initiale, la mise à niveau, la réparation, la modification des composants et la désinstallation propre. Appuyé par un journal transactionnel LIFO (`TransactionJournal`), tout échec ou annulation restaure automatiquement les fichiers, clés de registre, raccourcis, entrées `PATH` et inscriptions ARP.
- **Protocole d'archive auto-extractible UPKG** : Reposant sur la structure binaire `[Exécutable Stub][Manifeste TOML UTF-8][Charge utile Zstd+Tar][Pied de page fixe de 72 octets]`, il permet la lecture O(1) des métadonnées sans extraction, la vérification intégrale SHA-256 en flux, la protection contre la traversée de chemins et les liens symboliques, ainsi que des quotas d'extraction.
- **Architecture testable multiplateforme** : Grâce à quatre abstractions fondamentales (`SystemAdapter`, `PayloadSource`, `ProgressSink` et `CancellationToken`), les tests de bout en bout hors ligne et les tests d'interaction UI sans affichage s'exécutent aussi bien sous Linux que sous Windows.

## Architecture Workspace à 6 Crates

| Crate | Responsabilité |
| --- | --- |
| `unbound-installer-core` | Bibliothèque cœur indépendante de l'OS : manifeste déclaratif (`InstallerManifest`), expansion de variables, moteur transactionnel (`InstallEngine`), journal de restauration LIFO, reçu d'installation persistant (`InstallReceipt`) et analyseur CLI d'exécution. |
| `unbound-installer-pack` | Empaqueteur auto-extractible monofichier `UPKG` (`UpkgPacker`), lecteur sans extraction (`UpkgReader`), protections d'extraction sécurisée et implémentation de `PayloadSource`. |
| `unbound-installer-win` | Couche d'intégration système Windows native Win32/COM (`WindowsSystemAdapter`), adaptateur de système de fichiers local non-Windows (`NativeSystemAdapter`) et simulateur en mémoire avec injection de pannes (`MockSystemAdapter`). |
| `unbound-installer-ui` | Assistant d'installation graphique Windows 11 Fluent basé sur Unbound-UI (`InstallerApp`) et machine à états sans interface (`WizardViewModel`). |
| `unbound-installer-cli` | Outil CLI d'empaquetage pour les développeurs et la CI (`init` / `validate` / `pack` / `inspect` / `verify`). |
| `unbound-installer` (racine) | Réexportations unifiées du SDK et point d'entrée du Stub d'exécution autonome bimode (module `runtime` et exécutable binaire). |

## Exemple de manifeste déclaratif (`installer.toml`)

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

## Aperçu des commandes CLI d'empaquetage développeur

`unbound-installer-cli` fournit une chaîne d'outils complète, de la génération du manifeste jusqu'à l'empaquetage signé, l'inspection et la vérification d'intégrité :

```bash
# Générer un fichier installer.toml de démarrage standard
unbound-installer-cli init --output installer.toml --app-id com.example.myapp --name "My App" --version 1.0.0

# Analyser et exécuter la validation sémantique
unbound-installer-cli validate installer.toml

# Empaqueter en un programme d'installation auto-extractible monofichier (--stub, --level 1..=22 et --sign-hook optionnels)
unbound-installer-cli pack \
  --manifest installer.toml \
  --source ./dist \
  --stub ./target/release/unbound-installer.exe \
  --output ./myapp-setup.exe \
  --level 9

# Inspecter les métadonnées et composants sans extraction (prend en charge --json)
unbound-installer-cli inspect ./myapp-setup.exe --json

# Exécuter une vérification complète d'intégrité SHA-256 en flux
unbound-installer-cli verify ./myapp-setup.exe
```

## Paramètres CLI d'installation silencieuse et codes de sortie

### Arguments en ligne de commande à l'exécution

| Argument | Description |
| --- | --- |
| `-S, --silent` | Exécuter en mode silencieux sans affichage (sans lancer l'assistant graphique) |
| `--dir <PATH>` | Remplacer le répertoire d'installation cible |
| `--scope <user\|machine>` | Spécifier la portée d'installation (utilisateur courant ou toute la machine) |
| `--components <A,B>` | Spécifier explicitement les identifiants de composants à installer (séparés par des virgules) |
| `--upgrade` / `--repair` / `--modify` / `--uninstall` | Spécifier explicitement l'action du cycle de vie (mutuellement exclusives) |
| `--no-shortcuts` | Ignorer la création des raccourcis |
| `--no-path` | Ignorer la modification de la variable d'environnement `PATH` |
| `--dry-run` | Exécuter uniquement les contrôles préalables et la vérification d'intégrité sans effets secondaires système |
| `--force` | Forcer l'exécution (ignorer les blocages liés aux processus actifs ou à une version identique) |
| `--log <FILE>` | Ajouter la progression et le résultat de l'installation au fichier journal indiqué |
| `--package <FILE>` | Utiliser un fichier de paquet `UPKG` externe (remplace la charge utile intégrée) |
| `-h, --help` / `-V, --version` | Afficher l'aide ou le numéro de version et quitter |

### Codes de sortie standardisés du processus

| Code de sortie | Variante Enum | Signification |
| --- | --- | --- |
| `0` | `Success` | Exécution réussie |
| `1` | `GeneralError` | Erreur générale non classée (échec de manifeste, E/S, hook ou appel système) |
| `2` | `InvalidArguments` | Arguments de ligne de commande invalides ou charge utile manquante |
| `3` | `ElevationRequired` | Élévation de privilèges administrateur (UAC) requise |
| `4` | `ProcessRunning` | Processus en conflit actuellement en cours d'exécution |
| `5` | `InsufficientDiskSpace` | Espace disque libre insuffisant sur le volume cible |
| `6` | `IntegrityError` | Échec de la vérification d'intégrité SHA-256 de la charge utile |
| `7` | `Cancelled` | Opération interrompue par l'utilisateur ou par un signal d'annulation externe |
| `8` | `AlreadyInstalled` | La même version est déjà installée et `--force` n'a pas été spécifié |

## Artefacts précompilés de publication et intégration en aval

Ce dépôt compile et publie les outils précompilés ainsi que le Default Stub sur Windows (`x86_64-pc-windows-msvc`) via le workflow déclenché manuellement `.github/workflows/release.yml`. Les scripts d'empaquetage des applications en aval peuvent télécharger directement des versions épinglées, évitant ainsi de recompiler le Stub dans les pipelines CI en aval.

### Convention de nommage des artefacts de publication

Chaque GitHub Release inclut les fichiers suivants :

| Nom du fichier | Description |
| --- | --- |
| `unbound-installer-cli.exe` | CLI d'empaquetage précompilée pour Windows x64 (`init` / `validate` / `pack` / `inspect` / `verify`) |
| `unbound-installer.exe` | Default Stub précompilé pour Windows x64 (inclut l'assistant Win11 Fluent et le runtime `--silent`) |
| `unbound-installer-windows-x64.zip` | Archive pratique regroupant `unbound-installer-cli.exe` et `unbound-installer.exe` |
| `SHA256SUMS.txt` | Manifeste de sommes de contrôle au format GNU `sha256sum` (`<SHA256 minuscule sur 64 caractères>  <nom_fichier>`) couvrant tous les artefacts |

### Exemple de téléchargement et de vérification SHA-256 en aval (PowerShell)

Il est recommandé d'épingler une balise de version précise (par ex. `v0.1.0`), de vérifier strictement les téléchargements par rapport à `SHA256SUMS.txt` avant l'empaquetage et de conserver une compilation locale depuis les sources en secours :

```powershell
$Tag = "v0.1.0"
$BaseUrl = "https://github.com/unbound-ui/unbound-installer/releases/download/$Tag"
$OutDir = ".\tools\unbound-installer\$Tag"
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

# 1. Télécharger le manifeste de sommes de contrôle et les binaires précompilés
foreach ($file in @("SHA256SUMS.txt", "unbound-installer-cli.exe", "unbound-installer.exe")) {
    Invoke-WebRequest -Uri "$BaseUrl/$file" -OutFile (Join-Path $OutDir $file)
}

# 2. Vérifier l'intégrité de chaque fichier via SHA256SUMS.txt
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

# 3. Empaqueter l'installateur de l'application avec la CLI précompilée et le Default Stub
& (Join-Path $OutDir "unbound-installer-cli.exe") pack `
    --manifest .\installer.toml `
    --source .\dist `
    --stub (Join-Path $OutDir "unbound-installer.exe") `
    --output .\myapp-setup.exe
```

### Commandes manuelles de publication pour les mainteneurs

Le `justfile` du dépôt fournit des points d'entrée locaux alignés sur le workflow de publication unifié (appelant `gh workflow run release.yml` avec les paramètres `tag_name`, `prerelease`, `draft` et `dry_run`) :

```bash
# Compilation et empaquetage à blanc : compile la CLI + le Default Stub, exécute les tests de fumée et téléverse les Workflow Artifacts sans créer de Tag ni de Release
just release-dry [VERSION] [REF]

# Créer une Draft Release pour vérification manuelle des artefacts avant publication
just release-draft [VERSION] [REF]

# Publication officielle (crée ou réutilise le Tag et la GitHub Release ; les tags contenant '-' sont automatiquement marqués comme prerelease)
just release [VERSION] [REF]
```

## Compilation et vérification locales

Ce dépôt utilise Rust Edition 2024 et des partitions de test déclaratives (`core`, `cli`, `ui`) :

```bash
# Vérification du formatage du code
cargo fmt --all -- --check

# Analyse statique Clippy sur l'ensemble du workspace (zéro avertissement)
cargo clippy --workspace --all-targets --all-features -- -D warnings

# Exécution des tests sur l'ensemble du workspace
cargo nextest run --workspace

# Exécution des portes de gouvernance du dépôt (contrôle linguistique et vérification ADR)
pengj-templates-cli gate check
pengj-templates-cli gate check-adr
pengj-templates-cli check-lang --dir .
```

## Documentation et contribution

- [Guide de contribution](../../CONTRIBUTING.md) — Préparation de l'environnement, diagnostics locaux et processus de contribution.
- [Glossaire du domaine](../../GLOSSARY.md) — Terminologie principale, définitions du cycle de vie et concepts d'architecture UPKG.
- [Enregistrements de décisions d'architecture (ADR)](../adr) — Décisions d'architecture historiques et justifications de conception.

## Licence

Ce projet est placé sous double licence ; vous pouvez choisir l'une des options suivantes :

- [Licence MIT](../../LICENSE-MIT)
- [Licence Apache, version 2.0](../../LICENSE-APACHE)
