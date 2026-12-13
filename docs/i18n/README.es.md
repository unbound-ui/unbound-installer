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
  <strong>Español</strong> ·
  <a href="./README.de.md">Deutsch</a> ·
  <a href="./README.fr.md">Français</a>
</p>

Un framework moderno, declarativo, de modo dual y autocontenido para instaladores de aplicaciones de escritorio en Windows 11, construido con Rust y [Unbound-UI](https://github.com/unbound-ui/unbound-ui).

## Aspectos destacados

- **Runtime de archivo único en modo dual**: El mismo ejecutable del instalador inicia por defecto un asistente gráfico nativo de Windows 11 Fluent y cambia al instante a una CLI silenciosa sin interfaz al pasar `--silent` / `-S`, integrándose sin fricción en despliegues empresariales y pipelines de CI automatizados.
- **Experiencia nativa Windows 11 Fluent**: Compatible con materiales de fondo Mica, barras de título redondeadas sin botón de maximizar, sincronización automática con el tema claro/oscuro y el color de énfasis del sistema, selector nativo de carpetas y transmisión de progreso y registros en tiempo real entre hilos.
- **Motor de instalación transaccional seguro**: Soporte completo de ciclo de vida para instalación limpia, actualización, reparación, modificación de componentes y desinstalación precisa. Respaldado por un registro transaccional LIFO (`TransactionJournal`), cualquier fallo o cancelación revierte automáticamente archivos, claves del registro, accesos directos, entradas de `PATH` y registros de Agregar o quitar programas (ARP).
- **Protocolo de archivo autoextraíble UPKG**: Utiliza la estructura binaria `[Ejecutable Stub][Manifiesto TOML UTF-8][Carga útil Zstd+Tar][Tráiler fijo de 72 bytes]`, permitiendo lectura de metadatos en O(1) sin descompresión, verificación de integridad SHA-256 en flujo completo, protección contra directory traversal y enlaces simbólicos, y cuotas de extracción.
- **Arquitectura comprobable multiplataforma**: Gracias a cuatro abstracciones principales (`SystemAdapter`, `PayloadSource`, `ProgressSink` y `CancellationToken`), es posible ejecutar pruebas de extremo a extremo sin conexión y pruebas de interacción de UI sin cabeza tanto en Linux como en Windows.

## Arquitectura Workspace de 6 Crates

| Crate | Responsabilidad |
| --- | --- |
| `unbound-installer-core` | Biblioteca núcleo independiente del SO: manifiesto declarativo (`InstallerManifest`), expansión de variables, motor transaccional (`InstallEngine`), registro de reversión LIFO, recibo persistente (`InstallReceipt`) y analizador CLI en tiempo de ejecución. |
| `unbound-installer-pack` | Empaquetador autoextraíble de archivo único `UPKG` (`UpkgPacker`), lector sin extracción (`UpkgReader`), protecciones de extracción segura e implementación de `PayloadSource`. |
| `unbound-installer-win` | Capa de integración nativa Win32/COM para Windows (`WindowsSystemAdapter`), adaptador de sistema de archivos local para plataformas no Windows (`NativeSystemAdapter`) y simulador en memoria con inyección de fallos (`MockSystemAdapter`). |
| `unbound-installer-ui` | Asistente gráfico Windows 11 Fluent construido sobre Unbound-UI (`InstallerApp`) y máquina de estados sin cabeza del asistente (`WizardViewModel`). |
| `unbound-installer-cli` | Herramienta CLI de empaquetado para desarrolladores y CI (`init` / `validate` / `pack` / `inspect` / `verify`). |
| `unbound-installer` (raíz) | Reexportaciones unificadas del SDK y punto de entrada del Stub de ejecución autocontenido en modo dual (módulo `runtime` y ejecutable binario). |

## Ejemplo de manifiesto declarativo (`installer.toml`)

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

## Resumen de comandos CLI de empaquetado para desarrolladores

`unbound-installer-cli` ofrece una cadena completa de herramientas desde la generación inicial del manifiesto hasta el empaquetado con firma, inspección y verificación de integridad:

```bash
# Generar un installer.toml inicial estándar
unbound-installer-cli init --output installer.toml --app-id com.example.myapp --name "My App" --version 1.0.0

# Analizar y ejecutar validación semántica
unbound-installer-cli validate installer.toml

# Empaquetar en un instalador autoextraíble de archivo único (--stub, --level 1..=22 y --sign-hook opcionales)
unbound-installer-cli pack \
  --manifest installer.toml \
  --source ./dist \
  --stub ./target/release/unbound-installer.exe \
  --output ./myapp-setup.exe \
  --level 9

# Inspeccionar metadatos y componentes del instalador sin extracción (admite --json)
unbound-installer-cli inspect ./myapp-setup.exe --json

# Ejecutar verificación completa de integridad SHA-256 en flujo
unbound-installer-cli verify ./myapp-setup.exe
```

## Parámetros CLI de instalación silenciosa y códigos de salida

### Argumentos de línea de comandos en tiempo de ejecución

| Argumento | Descripción |
| --- | --- |
| `-S, --silent` | Ejecutar en modo silencioso sin cabeza (sin iniciar el asistente gráfico) |
| `--dir <PATH>` | Sobrescribir el directorio de instalación de destino |
| `--scope <user\|machine>` | Especificar el ámbito de instalación (usuario actual o todo el equipo) |
| `--components <A,B>` | Especificar explícitamente los ID de componentes a instalar (separados por comas) |
| `--upgrade` / `--repair` / `--modify` / `--uninstall` | Especificar explícitamente la operación del ciclo de vida (mutuamente excluyentes) |
| `--no-shortcuts` | Omitir la creación de accesos directos |
| `--no-path` | Omitir la modificación de la variable de entorno `PATH` |
| `--dry-run` | Ejecutar únicamente comprobaciones previas y verificación de integridad sin efectos en el sistema |
| `--force` | Forzar la ejecución (ignorar bloqueos por procesos en ejecución o misma versión) |
| `--log <FILE>` | Añadir el progreso y resultado de la instalación al archivo de registro especificado |
| `--package <FILE>` | Usar un archivo de paquete `UPKG` externo (anula la carga útil incrustada) |
| `-h, --help` / `-V, --version` | Mostrar información de ayuda o versión y salir |

### Códigos de salida estandarizados del proceso

| Código de salida | Variante Enum | Significado |
| --- | --- | --- |
| `0` | `Success` | Operación completada correctamente |
| `1` | `GeneralError` | Error general sin clasificar (fallo de manifiesto, E/S, hook o llamada al sistema) |
| `2` | `InvalidArguments` | Argumentos de línea de comandos no válidos o carga útil ausente |
| `3` | `ElevationRequired` | Se requiere elevación de privilegios de administrador (UAC) |
| `4` | `ProcessRunning` | Se detectó un proceso conflictivo en ejecución |
| `5` | `InsufficientDiskSpace` | Espacio libre insuficiente en el volumen de destino |
| `6` | `IntegrityError` | Falló la verificación de integridad SHA-256 de la carga útil |
| `7` | `Cancelled` | Operación interrumpida por el usuario o por una señal externa de cancelación |
| `8` | `AlreadyInstalled` | La misma versión ya está instalada y no se especificó `--force` |

## Artefactos precompilados de lanzamiento e integración aguas abajo

Este repositorio compila y publica herramientas precompiladas y el Default Stub en Windows (`x86_64-pc-windows-msvc`) mediante el flujo de trabajo manual `.github/workflows/release.yml`. Los scripts de empaquetado de aplicaciones aguas abajo pueden descargar versiones fijadas directamente, eliminando el tiempo de recompilar el Stub en cada pipeline de CI.

### Convención de nombres de los artefactos de lanzamiento

Cada GitHub Release incluye los siguientes archivos:

| Nombre de archivo | Descripción |
| --- | --- |
| `unbound-installer-cli.exe` | CLI de empaquetado precompilada para Windows x64 (`init` / `validate` / `pack` / `inspect` / `verify`) |
| `unbound-installer.exe` | Default Stub precompilado para Windows x64 (incluye el asistente Win11 Fluent y el runtime `--silent`) |
| `unbound-installer-windows-x64.zip` | Archivo comprimido de conveniencia que contiene tanto `unbound-installer-cli.exe` como `unbound-installer.exe` |
| `SHA256SUMS.txt` | Manifiesto de sumas de verificación en formato GNU `sha256sum` (`<SHA256 minúscula de 64 caracteres>  <nombre_archivo>`) para todos los artefactos |

### Ejemplo de descarga y verificación SHA-256 aguas abajo (PowerShell)

Se recomienda fijar una etiqueta de versión específica (por ejemplo, `v0.1.0`), verificar estrictamente cada archivo frente a `SHA256SUMS.txt` antes de empaquetar y mantener la compilación local desde código fuente como ruta de respaldo:

```powershell
$Tag = "v0.1.0"
$BaseUrl = "https://github.com/unbound-ui/unbound-installer/releases/download/$Tag"
$OutDir = ".\tools\unbound-installer\$Tag"
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

# 1. Descargar el manifiesto de sumas de verificación y los binarios precompilados
foreach ($file in @("SHA256SUMS.txt", "unbound-installer-cli.exe", "unbound-installer.exe")) {
    Invoke-WebRequest -Uri "$BaseUrl/$file" -OutFile (Join-Path $OutDir $file)
}

# 2. Verificar la integridad de cada archivo con SHA256SUMS.txt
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

# 3. Empaquetar el instalador de la aplicación con la CLI precompilada y el Default Stub
& (Join-Path $OutDir "unbound-installer-cli.exe") pack `
    --manifest .\installer.toml `
    --source .\dist `
    --stub (Join-Path $OutDir "unbound-installer.exe") `
    --output .\myapp-setup.exe
```

### Comandos manuales de lanzamiento para mantenedores

El archivo `justfile` del repositorio ofrece comandos locales alineados con el flujo unificado de publicación (invocan `gh workflow run release.yml` con los parámetros `tag_name`, `prerelease`, `draft` y `dry_run`):

```bash
# Compilación y empaquetado de prueba: compila CLI + Default Stub, ejecuta pruebas de humo y sube Workflow Artifacts sin crear Tag ni Release
just release-dry [VERSION] [REF]

# Crear un Draft Release para revisión manual de artefactos antes de publicar
just release-draft [VERSION] [REF]

# Publicación oficial (crea o reutiliza Tag y GitHub Release; los tags con '-' se marcan automáticamente como prerelease)
just release [VERSION] [REF]
```

## Compilación y verificación local

Este repositorio utiliza Rust Edition 2024 y particiones de prueba declarativas (`core`, `cli`, `ui`):

```bash
# Comprobación de formato de código
cargo fmt --all -- --check

# Análisis estático Clippy en todo el workspace (cero advertencias)
cargo clippy --workspace --all-targets --all-features -- -D warnings

# Ejecutar pruebas en todo el workspace
cargo nextest run --workspace

# Ejecutar puertas de gobernanza del repositorio (control de idioma y comprobación de ADR)
pengj-templates-cli gate check
pengj-templates-cli gate check-adr
pengj-templates-cli check-lang --dir .
```

## Documentación y contribución

- [Guía de contribución](../../CONTRIBUTING.md) — Preparación del entorno, diagnósticos locales y flujo de contribución.
- [Glosario de dominio](../../GLOSSARY.md) — Terminología principal, definiciones del ciclo de vida y conceptos de arquitectura UPKG.
- [Registros de decisiones de arquitectura (ADR)](../adr) — Decisiones históricas de arquitectura y justificación de diseño.

## Licencia

Distribuido bajo licencia dual; puede elegir cualquiera de las siguientes opciones:

- [Licencia MIT](../../LICENSE-MIT)
- [Licencia Apache, versión 2.0](../../LICENSE-APACHE)
