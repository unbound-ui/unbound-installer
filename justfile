# justfile — 项目统一任务入口（由 just 层托管）
# 框架区在下方托管块内，由模板更新原位替换；块外的项目专属区归项目所有。
# 重型任务写在项目专属区：Windows 上直接包成 `bque run -- <cmd>`，性能跑分用 `bque bench -- <cmd>`。
# PENGJ_TEMPLATE_START
set minimum-version := "1.56.0"
[unix]
set shell := ["sh", "-uc"]
[windows]
set shell := ["pwsh", "-NoProfile", "-Command"]
[unix]
export PATH := env('XDG_DATA_HOME', env('HOME', '') + '/.local/share') + '/pengj-templates/bin:' + env('HOME', '') + '/.local/bin:' + env('PATH', '')
# 允许项目专属区用同名 recipe 覆盖框架配方（例如 `test` 前需要先产出某个产物），避免去改受管的 import 文件。
set allow-duplicate-recipes := true


import '.pengj-templates/just/gate.just'


import '.pengj-templates/just/worktree.just'

import '.pengj-templates/just/rust-ci.just'

import '.pengj-templates/just/release.just'

import '.pengj-templates/just/rust.just'


# 列出所有可用任务
default:
    @just --list

# 环境自检：工具链、提交钩子与工作区链接（可用 .pengj-templates/scripts/doctor.d/ 扩展）
doctor *ARGS:
    @pengj-templates-cli doctor --dir . {{ARGS}}
# PENGJ_TEMPLATE_END

# ---------------------------------------------------------------------------
# 项目专属区：模板更新只替换上方托管块，本区域归项目所有、完整保留。
# 在这里登记项目自己的 recipe；新增重任务请直接调用 `bque run -- <cmd>` / `bque bench -- <cmd>`（本层不再产出临时包装配方），
# 不要裸跑 cargo / cmake / ninja / pnpm build / tsc 等编译命令。
# 需要特化框架配方时，在这里定义同名 recipe 即可覆盖 import 的版本。
# ---------------------------------------------------------------------------

# 触发正式发布流水线（公开仓直调 .github/workflows/release.yml，自动创建 Tag 与 Release）
[unix]
release VERSION="" REF="":
    #!/usr/bin/env sh
    set -eu
    ver="{{VERSION}}"
    if [ -z "$ver" ]; then
      ver="$(sed -n '/^\[workspace\.package\]/,/^\[/{s/^version *= *"\([^"]*\)"/\1/p;}' Cargo.toml | head -n 1)"
    fi
    if [ -z "$ver" ]; then
      echo "无法从 Cargo.toml 解析版本号，请显式传入 VERSION（例如 just release v0.1.0）" >&2
      exit 1
    fi
    case "$ver" in
      v*) tag="$ver" ;;
      *)  tag="v$ver" ;;
    esac
    ref="{{REF}}"
    if [ -z "$ref" ]; then
      ref="$(git rev-parse --abbrev-ref HEAD)"
    fi
    pre="false"
    case "$tag" in
      *-*) pre="true" ;;
    esac
    gh workflow run release.yml --ref "$ref" -f "tag_name=$tag" -f "prerelease=$pre" -f "draft=false" -f "dry_run=false"

[windows]
release VERSION="" REF="":
    $ver = "{{VERSION}}".Trim()
    if (-not $ver) {
      $inWs = $false
      foreach ($line in Get-Content Cargo.toml) {
        if ($line -match '^\[workspace\.package\]') { $inWs = $true; continue }
        if ($inWs -and $line -match '^\[') { break }
        if ($inWs -and $line -match '^version\s*=\s*"([^"]+)"') { $ver = $Matches[1]; break }
      }
    }
    if (-not $ver) { throw "无法从 Cargo.toml 解析版本号，请显式传入 VERSION（例如 just release v0.1.0）" }
    $tag = if ($ver.StartsWith("v")) { $ver } else { "v$ver" }
    $ref = "{{REF}}".Trim()
    if (-not $ref) { $ref = (git rev-parse --abbrev-ref HEAD).Trim() }
    $pre = if ($tag.Contains("-")) { "true" } else { "false" }
    gh workflow run release.yml --ref $ref -f "tag_name=$tag" -f "prerelease=$pre" -f "draft=false" -f "dry_run=false"

# 触发草稿发布流水线（创建 Draft Release，供人工复核后再公开）
[unix]
release-draft VERSION="" REF="":
    #!/usr/bin/env sh
    set -eu
    ver="{{VERSION}}"
    if [ -z "$ver" ]; then
      ver="$(sed -n '/^\[workspace\.package\]/,/^\[/{s/^version *= *"\([^"]*\)"/\1/p;}' Cargo.toml | head -n 1)"
    fi
    if [ -z "$ver" ]; then
      echo "无法从 Cargo.toml 解析版本号，请显式传入 VERSION（例如 just release-draft v0.1.0）" >&2
      exit 1
    fi
    case "$ver" in
      v*) tag="$ver" ;;
      *)  tag="v$ver" ;;
    esac
    ref="{{REF}}"
    if [ -z "$ref" ]; then
      ref="$(git rev-parse --abbrev-ref HEAD)"
    fi
    pre="false"
    case "$tag" in
      *-*) pre="true" ;;
    esac
    gh workflow run release.yml --ref "$ref" -f "tag_name=$tag" -f "prerelease=$pre" -f "draft=true" -f "dry_run=false"

[windows]
release-draft VERSION="" REF="":
    $ver = "{{VERSION}}".Trim()
    if (-not $ver) {
      $inWs = $false
      foreach ($line in Get-Content Cargo.toml) {
        if ($line -match '^\[workspace\.package\]') { $inWs = $true; continue }
        if ($inWs -and $line -match '^\[') { break }
        if ($inWs -and $line -match '^version\s*=\s*"([^"]+)"') { $ver = $Matches[1]; break }
      }
    }
    if (-not $ver) { throw "无法从 Cargo.toml 解析版本号，请显式传入 VERSION（例如 just release-draft v0.1.0）" }
    $tag = if ($ver.StartsWith("v")) { $ver } else { "v$ver" }
    $ref = "{{REF}}".Trim()
    if (-not $ref) { $ref = (git rev-parse --abbrev-ref HEAD).Trim() }
    $pre = if ($tag.Contains("-")) { "true" } else { "false" }
    gh workflow run release.yml --ref $ref -f "tag_name=$tag" -f "prerelease=$pre" -f "draft=true" -f "dry_run=false"

# 触发发布演练流水线（仅构建、冒烟校验并上传 Workflow Artifact，不创建 Tag 或 Release）
[unix]
release-dry VERSION="" REF="":
    #!/usr/bin/env sh
    set -eu
    ver="{{VERSION}}"
    if [ -z "$ver" ]; then
      ver="$(sed -n '/^\[workspace\.package\]/,/^\[/{s/^version *= *"\([^"]*\)"/\1/p;}' Cargo.toml | head -n 1)"
      ver="${ver:-0.0.0}-dry"
    fi
    case "$ver" in
      v*) tag="$ver" ;;
      *)  tag="v$ver" ;;
    esac
    ref="{{REF}}"
    if [ -z "$ref" ]; then
      ref="$(git rev-parse --abbrev-ref HEAD)"
    fi
    pre="false"
    case "$tag" in
      *-*) pre="true" ;;
    esac
    gh workflow run release.yml --ref "$ref" -f "tag_name=$tag" -f "prerelease=$pre" -f "draft=false" -f "dry_run=true"

[windows]
release-dry VERSION="" REF="":
    $ver = "{{VERSION}}".Trim()
    if (-not $ver) {
      $inWs = $false
      foreach ($line in Get-Content Cargo.toml) {
        if ($line -match '^\[workspace\.package\]') { $inWs = $true; continue }
        if ($inWs -and $line -match '^\[') { break }
        if ($inWs -and $line -match '^version\s*=\s*"([^"]+)"') { $ver = "$($Matches[1])-dry"; break }
      }
      if (-not $ver) { $ver = "0.0.0-dry" }
    }
    $tag = if ($ver.StartsWith("v")) { $ver } else { "v$ver" }
    $ref = "{{REF}}".Trim()
    if (-not $ref) { $ref = (git rev-parse --abbrev-ref HEAD).Trim() }
    $pre = if ($tag.Contains("-")) { "true" } else { "false" }
    gh workflow run release.yml --ref $ref -f "tag_name=$tag" -f "prerelease=$pre" -f "draft=false" -f "dry_run=true"