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
  <strong>한국어</strong> ·
  <a href="./README.es.md">Español</a> ·
  <a href="./README.de.md">Deutsch</a> ·
  <a href="./README.fr.md">Français</a>
</p>

Rust와 [Unbound-UI](https://github.com/unbound-ui/unbound-ui)를 기반으로 구축된 Windows 11용 현대적·선언형·듀얼 모드 독립 실행형 데스크톱 애플리케이션 설치 프레임워크입니다.

## 주요 특징

- **듀얼 모드 단일 파일 런타임**: 동일한 설치 실행 파일이 기본적으로 Windows 11 Fluent 그래픽 마법사를 실행하며, `--silent` / `-S` 옵션을 전달하면 즉시 헤드리스 무인(Silent) CLI로 전환되어 엔터프라이즈 배포와 자동화 CI 파이프라인에 매끄럽게 통합됩니다.
- **Windows 11 Fluent 네이티브 경험**: Mica 배경 재질, 최대화 버튼 없는 둥근 제목 표시줄, OS 설정을 자동 추적하는 라이트/다크 테마 및 강조 색상, 네이티브 폴더 선택기, 스레드 간 실시간 진행률 및 로그 스트리밍을 지원합니다.
- **트랜잭션 안전 설치 엔진**: 신규 설치, 업그레이드, 복구, 구성 요소 변경 및 깔끔한 제거까지 전체 수명 주기를 지원합니다. LIFO 트랜잭션 저널(`TransactionJournal`)을 기반으로 어느 단계에서 실패하거나 취소되더라도 파일, 레지스트리, 바로 가기, `PATH`, ARP 등록 항목을 자동으로 롤백합니다.
- **UPKG 자동 압축 해제 아카이브 프로토콜**: `[Stub 실행 파일][UTF-8 TOML 매니페스트][Zstd+Tar 페이로드][72바이트 고정 길이 트레일러]` 구조를 사용하여 O(1) 무압축 해제 메타데이터 조회, 전체 스트리밍 SHA-256 무결성 검증, 경로 순회(Path Traversal) 및 심볼릭 링크 방어, 압축 해제 할당량 제한을 제공합니다.
- **크로스 플랫폼 테스트 가능 아키텍처**: `SystemAdapter`, `PayloadSource`, `ProgressSink`, `CancellationToken`의 4가지 핵심 추상화 인터페이스를 통해 Linux와 Windows 모두에서 오프라인 종단 간(E2E) 테스트와 헤드리스 UI 상호작용 테스트를 실행할 수 있습니다.

## 6-Crate Workspace 아키텍처

| Crate | 역할 및 책임 |
| --- | --- |
| `unbound-installer-core` | OS 독립적 코어 라이브러리: 선언형 매니페스트(`InstallerManifest`), 변수 확장, 트랜잭션 엔진(`InstallEngine`), LIFO 롤백 저널, 영구 설치 영수증(`InstallReceipt`), 런타임 CLI 파서. |
| `unbound-installer-pack` | `UPKG` 단일 파일 자동 압축 해제 패커(`UpkgPacker`), 무압축 해제 리더(`UpkgReader`), 안전한 압축 해제 가드, `PayloadSource` 구현체. |
| `unbound-installer-win` | Windows 네이티브 Win32/COM 시스템 통합 계층(`WindowsSystemAdapter`), 비-Windows 로컬 파일 시스템 어댑터(`NativeSystemAdapter`), 장애 주입을 지원하는 인메모리 시뮬레이터(`MockSystemAdapter`). |
| `unbound-installer-ui` | Unbound-UI 기반 Windows 11 Fluent 그래픽 설치 마법사(`InstallerApp`) 및 헤드리스 마법사 상태 머신(`WizardViewModel`). |
| `unbound-installer-cli` | 개발자 및 CI용 패키징 CLI 도구(`init` / `validate` / `pack` / `inspect` / `verify`). |
| `unbound-installer` (루트) | 통합 SDK 재수출 및 듀얼 모드 독립 실행형 런타임 Stub 진입점(`runtime` 모듈 및 바이너리 실행 파일). |

## 선언형 매니페스트 예시 (`installer.toml`)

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

## 개발자 패키징 CLI 명령어 개요

`unbound-installer-cli`는 매니페스트 스캐폴딩부터 서명 패키징, 검사 및 무결성 검증까지 전체 툴체인을 제공합니다:

```bash
# 표준 스타터 installer.toml 생성
unbound-installer-cli init --output installer.toml --app-id com.example.myapp --name "My App" --version 1.0.0

# 매니페스트 파싱 및 의미적 유효성 검사 실행
unbound-installer-cli validate installer.toml

# 단일 파일 자동 압축 해제 설치 프로그램 패키징 (선택 옵션: --stub, --level 1..=22, --sign-hook)
unbound-installer-cli pack \
  --manifest installer.toml \
  --source ./dist \
  --stub ./target/release/unbound-installer.exe \
  --output ./myapp-setup.exe \
  --level 9

# 압축 해제 없이 설치 패키지 메타데이터 및 구성 요소 목록 조회 (--json 지원)
unbound-installer-cli inspect ./myapp-setup.exe --json

# 전체 스트리밍 SHA-256 무결성 검증 실행
unbound-installer-cli verify ./myapp-setup.exe
```

## 무인 설치 CLI 매개변수 및 종료 코드

### 런타임 명령줄 매개변수

| 매개변수 | 설명 |
| --- | --- |
| `-S, --silent` | 그래픽 마법사 창을 띄우지 않고 헤드리스 무인 모드로 실행 |
| `--dir <PATH>` | 대상 설치 디렉터리 재정의 |
| `--scope <user\|machine>` | 설치 범위 지정 (현재 사용자 또는 전체 머신) |
| `--components <A,B>` | 설치할 구성 요소 ID 목록을 명시적으로 지정 (쉼표로 구분) |
| `--upgrade` / `--repair` / `--modify` / `--uninstall` | 수명 주기 작업을 명시적으로 지정 (상호 배타적) |
| `--no-shortcuts` | 바로 가기 생성 건너뛰기 |
| `--no-path` | `PATH` 환경 변수 수정 건너뛰기 |
| `--dry-run` | 시스템 부작용 없이 사전 점검 및 무결성 검증만 실행 |
| `--force` | 강제 실행 (실행 중인 프로세스 또는 동일 버전 차단 무시) |
| `--log <FILE>` | 설치 진행 상황과 결과를 지정된 로그 파일에 추가 기록 |
| `--package <FILE>` | 외부 `UPKG` 패키지 파일 사용 (내장 페이로드 재정의) |
| `-h, --help` / `-V, --version` | 도움말 또는 버전 번호를 출력하고 종료 |

### 표준화 프로세스 종료 코드

| 종료 코드 | 열거형 이름 | 의미 |
| --- | --- | --- |
| `0` | `Success` | 작업 성공 |
| `1` | `GeneralError` | 미분류 일반 오류 (매니페스트, I/O, 훅 또는 시스템 호출 실패) |
| `2` | `InvalidArguments` | 잘못된 명령줄 인수 또는 페이로드 누락 |
| `3` | `ElevationRequired` | 관리자(UAC) 권한 승격 필요 |
| `4` | `ProcessRunning` | 충돌하는 프로세스가 실행 중임 |
| `5` | `InsufficientDiskSpace` | 대상 볼륨의 여유 디스크 공간 부족 |
| `6` | `IntegrityError` | 페이로드 SHA-256 무결성 검증 실패 |
| `7` | `Cancelled` | 사용자 또는 외부 취소 신호로 작업 중단 |
| `8` | `AlreadyInstalled` | 동일 버전이 이미 설치되어 있으며 `--force`가 지정되지 않음 |

## 사전 빌드 릴리스 아티팩트 및 다운스트림 통합

본 저장소는 수동 트리거 방식의 `.github/workflows/release.yml`을 통해 Windows(`x86_64-pc-windows-msvc`)에서 사전 빌드 도구와 Default Stub을 빌드·배포합니다. 다운스트림 데스크톱 앱 패키징 스크립트는 고정된 버전을 직접 내려받아 다운스트림 CI에서 Stub을 매번 컴파일하는 시간을 없앨 수 있습니다.

### 릴리스 아티팩트 명명 규칙

각 GitHub Release에는 다음 파일이 포함됩니다:

| 파일 이름 | 설명 |
| --- | --- |
| `unbound-installer-cli.exe` | 사전 빌드된 Windows x64 패키징 CLI (`init` / `validate` / `pack` / `inspect` / `verify`) |
| `unbound-installer.exe` | 사전 빌드된 Windows x64 Default Stub (Win11 Fluent 마법사 및 `--silent` 런타임 내장) |
| `unbound-installer-windows-x64.zip` | `unbound-installer-cli.exe`와 `unbound-installer.exe`를 함께 담은 압축 파일 |
| `SHA256SUMS.txt` | 표준 GNU `sha256sum` 형식의 체크섬 목록 (`<64자리 소문자 SHA256>  <파일명>`, 전체 릴리스 아티팩트 포함) |

### 다운스트림 다운로드 및 SHA-256 검증 예시 (PowerShell)

다운스트림 패키징 스크립트에서는 특정 버전 태그(예: `v0.1.0`)를 고정하고 다운로드 후 `SHA256SUMS.txt`와 엄격하게 대조한 뒤 패키징하며, 오프라인 소스 빌드를 폴백 경로로 유지하는 것을 권장합니다:

```powershell
$Tag = "v0.1.0"
$BaseUrl = "https://github.com/unbound-ui/unbound-installer/releases/download/$Tag"
$OutDir = ".\tools\unbound-installer\$Tag"
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

# 1. 체크섬 목록 및 사전 빌드 바이너리 다운로드
foreach ($file in @("SHA256SUMS.txt", "unbound-installer-cli.exe", "unbound-installer.exe")) {
    Invoke-WebRequest -Uri "$BaseUrl/$file" -OutFile (Join-Path $OutDir $file)
}

# 2. SHA256SUMS.txt 기준으로 각 파일의 무결성 검증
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

# 3. 사전 빌드 CLI와 Default Stub으로 앱 설치 프로그램 패키징
& (Join-Path $OutDir "unbound-installer-cli.exe") pack `
    --manifest .\installer.toml `
    --source .\dist `
    --stub (Join-Path $OutDir "unbound-installer.exe") `
    --output .\myapp-setup.exe
```

### 메인테이너 수동 릴리스 명령어

저장소의 `justfile`은 통합 릴리스 규칙에 맞춘 로컬 트리거 명령어를 제공합니다(내부적으로 `gh workflow run release.yml`을 호출하며 `tag_name`, `prerelease`, `draft`, `dry_run` 매개변수를 지원합니다):

```bash
# 드라이런 빌드 및 패키징: CLI + Default Stub 전체 빌드, 스모크 검증 및 Workflow Artifact 업로드 (Tag/Release 미생성)
just release-dry [VERSION] [REF]

# Draft Release 생성 (수동 아티팩트 검토 후 공개)
just release-draft [VERSION] [REF]

# 정식 릴리스 (Tag 및 GitHub Release 자동 생성 또는 재사용; tag에 '-' 포함 시 자동으로 prerelease 표시)
just release [VERSION] [REF]
```

## 로컬 빌드 및 검증

본 저장소는 Rust Edition 2024와 선언형 테스트 파티션(`core`, `cli`, `ui`)을 사용합니다:

```bash
# 코드 포맷 검사
cargo fmt --all -- --check

# 워크스페이스 전체 Clippy 정적 분석 (경고 0개)
cargo clippy --workspace --all-targets --all-features -- -D warnings

# 워크스페이스 전체 테스트 실행
cargo nextest run --workspace

# 저장소 거버넌스 게이트 실행 (언어 가드 및 ADR 검사)
pengj-templates-cli gate check
pengj-templates-cli gate check-adr
pengj-templates-cli check-lang --dir .
```

## 문서 및 기여 가이드

- [기여 가이드](../../CONTRIBUTING.md) — 개발 환경 준비, 로컬 진단 및 기여 절차.
- [도메인 용어집](../../GLOSSARY.md) — 핵심 용어, 수명 주기 정의 및 UPKG 아키텍처 개념.
- [아키텍처 결정 기록 (ADR)](../adr) — 과거 아키텍처 결정 및 설계 배경.

## 라이선스

본 프로젝트는 다음 두 라이선스 중 하나를 선택하여 사용할 수 있는 듀얼 라이선스로 배포됩니다:

- [MIT License](../../LICENSE-MIT)
- [Apache License, Version 2.0](../../LICENSE-APACHE)
