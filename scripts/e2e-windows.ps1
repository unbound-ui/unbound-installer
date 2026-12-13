#Requires -Version 7.0
<#
.SYNOPSIS
    unbound-installer Windows real-machine E2E regression suite.
#>
[CmdletBinding()]
param(
    [string]$CliExe = '',
    [string]$StubExe = ''
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

# 解析默认构建产物路径（优先 release，其次 target triple release，最后 debug）。
function Resolve-BinaryPath {
    param(
        [string]$ExplicitPath,
        [string]$FileName
    )
    if (-not [string]::IsNullOrWhiteSpace($ExplicitPath)) {
        if (-not (Test-Path -LiteralPath $ExplicitPath)) {
            throw "Specified binary not found: $ExplicitPath"
        }
        return (Resolve-Path -LiteralPath $ExplicitPath).Path
    }

    $repoRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
    $candidates = @(
        (Join-Path $repoRoot "target\release\$FileName"),
        (Join-Path $repoRoot "target\x86_64-pc-windows-msvc\release\$FileName"),
        (Join-Path $repoRoot "target\debug\$FileName"),
        (Join-Path $repoRoot "target\x86_64-pc-windows-msvc\debug\$FileName")
    )
    foreach ($candidate in $candidates) {
        if (Test-Path -LiteralPath $candidate) {
            return (Resolve-Path -LiteralPath $candidate).Path
        }
    }
    throw "Could not locate $FileName. Pass -CliExe / -StubExe or build the workspace first."
}

# 严格使用 ProcessStartInfo.ArgumentList 传参，避免特殊字符被二次解析。
function Invoke-ProcessExact {
    param(
        [Parameter(Mandatory = $true)]
        [string]$FilePath,
        [string[]]$Arguments = @(),
        [string]$WorkingDirectory = ''
    )

    $psi = [System.Diagnostics.ProcessStartInfo]::new()
    $psi.FileName = $FilePath
    $psi.UseShellExecute = $false
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.CreateNoWindow = $true
    if (-not [string]::IsNullOrWhiteSpace($WorkingDirectory)) {
        $psi.WorkingDirectory = $WorkingDirectory
    }
    foreach ($item in $Arguments) {
        [void]$psi.ArgumentList.Add($item)
    }

    $proc = [System.Diagnostics.Process]::new()
    $proc.StartInfo = $psi
    [void]$proc.Start()
    $stdoutTask = $proc.StandardOutput.ReadToEndAsync()
    $stderrTask = $proc.StandardError.ReadToEndAsync()
    $proc.WaitForExit()
    $stdout = $stdoutTask.GetAwaiter().GetResult()
    $stderr = $stderrTask.GetAwaiter().GetResult()
    $exitCode = $proc.ExitCode
    $proc.Dispose()

    return [PSCustomObject]@{
        ExitCode = $exitCode
        StdOut   = $stdout
        StdErr   = $stderr
    }
}

# 断言条件为真，失败时抛出包含诊断信息的异常。
function Assert-True {
    param(
        [bool]$Condition,
        [string]$Message
    )
    if (-not $Condition) {
        throw "ASSERTION FAILED: $Message"
    }
}

# 断言外部进程退出码符合预期。
function Assert-ExitCode {
    param(
        [pscustomobject]$Result,
        [int]$Expected,
        [string]$Label
    )
    if ($Result.ExitCode -ne $Expected) {
        throw "ASSERTION FAILED [$Label]: expected exit code $Expected, got $($Result.ExitCode).`nSTDOUT:`n$($Result.StdOut)`nSTDERR:`n$($Result.StdErr)"
    }
}

# 写入指定字节大小的伪随机不可压缩文件，确保安装包与纯 Stub 体积差异显著。
function Write-DeterministicBlob {
    param(
        [string]$Path,
        [int]$SizeBytes,
        [int]$Seed = 20261214
    )
    $parent = Split-Path -Path $Path -Parent
    if (-not [string]::IsNullOrWhiteSpace($parent) -and -not (Test-Path -LiteralPath $parent)) {
        [void](New-Item -ItemType Directory -Path $parent -Force)
    }
    $buffer = [byte[]]::new($SizeBytes)
    $rng = [System.Random]::new($Seed)
    $rng.NextBytes($buffer)
    [System.IO.File]::WriteAllBytes($Path, $buffer)
}

# 将字符串转义为 TOML 基本字符串安全字面量。
function ConvertTo-TomlString {
    param([string]$Value)
    return $Value.Replace('\', '\\').Replace('"', '\"')
}

# 清理测试期间可能写入的 PendingFileRenameOperations 项（仅限本次 runId）。
function Remove-TestPendingFileRenameEntries {
    param([string]$RunToken)
    $smKey = 'HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager'
    try {
        $prop = Get-ItemProperty -Path $smKey -Name 'PendingFileRenameOperations' -ErrorAction SilentlyContinue
        if ($null -eq $prop -or $null -eq $prop.PendingFileRenameOperations) {
            return
        }
        $existing = [string[]]$prop.PendingFileRenameOperations
        $filtered = [System.Collections.Generic.List[string]]::new()
        $changed = $false
        for ($i = 0; $i -lt $existing.Length; $i += 2) {
            $src = $existing[$i]
            $dst = if (($i + 1) -lt $existing.Length) { $existing[$i + 1] } else { '' }
            if ($src -like "*$RunToken*") {
                $changed = $true
                continue
            }
            $filtered.Add($src)
            if (($i + 1) -lt $existing.Length) {
                $filtered.Add($dst)
            }
        }
        if ($changed) {
            if ($filtered.Count -eq 0) {
                Remove-ItemProperty -Path $smKey -Name 'PendingFileRenameOperations' -ErrorAction SilentlyContinue
            } else {
                Set-ItemProperty -Path $smKey -Name 'PendingFileRenameOperations' -Value ([string[]]$filtered.ToArray()) -ErrorAction SilentlyContinue
            }
            Write-Host "[cleanup] Restored PendingFileRenameOperations entries for $RunToken"
        }
    } catch {
        # 非管理员无权访问 HKLM Session Manager 时静默跳过。
    }
}

$stopwatch = [System.Diagnostics.Stopwatch]::StartNew()
$resolvedCli = Resolve-BinaryPath -ExplicitPath $CliExe -FileName 'unbound-installer-cli.exe'
$resolvedStub = Resolve-BinaryPath -ExplicitPath $StubExe -FileName 'unbound-installer.exe'

$runId = [Guid]::NewGuid().ToString('N').Substring(0, 8)
$appId = "com.unbound-installer.e2e.$runId"
$appName = "Unbound E2E $runId"
$tempRoot = Join-Path ([System.IO.Path]::GetTempPath()) "e2e-$runId"
$payloadDir = Join-Path $tempRoot 'payload'
$manifestPath = Join-Path $tempRoot 'installer.toml'
$setupExe = Join-Path $tempRoot 'e2e-setup.exe'

# 构造包含空格、(x86)、&、100% 与中文字符的极端安装路径。
$cjkSuffix = ([char]0x4E2D).ToString() + ([char]0x6587).ToString()
$installDir = Join-Path $tempRoot "App (x86) & 100% $cjkSuffix Dir"
$installDirT0 = Join-Path $tempRoot "Fresh (x86) & 100% $cjkSuffix Dir"
$extLogsDir = Join-Path $tempRoot 'ext-logs'
$extConfigDir = Join-Path $tempRoot 'ext-config'
$ptrFile = Join-Path $tempRoot 'storage-pointer.json'
$ptrCacheDir = Join-Path $tempRoot 'ptr-cache'
$ptrDataDir = Join-Path $tempRoot 'ptr-data'
$lockLogPath = Join-Path $tempRoot 'locked-uninstall.log'

$desktopDir = [Environment]::GetFolderPath('Desktop')
$startMenuProgramsDir = [Environment]::GetFolderPath('Programs')
$desktopShortcut = Join-Path $desktopDir "$appName.lnk"
$startMenuFolder = Join-Path $startMenuProgramsDir $appName
$startMenuShortcut = Join-Path $startMenuFolder "$appName.lnk"

$arpKeyPath = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\$appId"
$customRegRoot = "HKCU:\Software\UnboundE2E_$runId"
$customRegLeaf = "$customRegRoot\Level1\Level2"
$lockedStream = $null

Write-Host "=== Unbound Installer Windows E2E ($runId) ==="
Write-Host "CLI  : $resolvedCli"
Write-Host "Stub : $resolvedStub"
Write-Host "Root : $tempRoot"

try {
    [void](New-Item -ItemType Directory -Path $payloadDir -Force)

    # 1. 准备载荷（4 MiB 不可压缩数据 + 512 KiB 主程序），使打包后体积明显大于纯 Stub。
    Write-DeterministicBlob -Path (Join-Path $payloadDir 'e2e-app.exe') -SizeBytes (512 * 1024) -Seed 101
    Write-DeterministicBlob -Path (Join-Path $payloadDir 'assets\blob.bin') -SizeBytes (4 * 1024 * 1024) -Seed 202

    # 2. 生成 Schema v2 清单：覆盖 size_bytes=0 回填、嵌套目录去重、双快捷方式、多级注册表、指针文件与更新器通配符。
    $tomlContent = @"
schema_version = 2

[app]
id = "$(ConvertTo-TomlString $appId)"
name = "$(ConvertTo-TomlString $appName)"
version = "1.2.3"
publisher = "Unbound E2E Suite"
description = "Windows real-machine E2E fixture"
executable = "e2e-app.exe"

[install]
scope = "per_user"
default_scope = "per_user"
allow_dir_change = true
allow_scope_change = false
register_uninstaller = true
storage_pointer_file = "$(ConvertTo-TomlString $ptrFile)"
install_dir_cleanup_globs = ["*.old", "*.bak", "*.new"]

[[components]]
id = "core"
name = "Core Application"
description = "Primary application payload"
required = true
default_selected = true
size_bytes = 0
payload_prefix = ""

[[storage_paths]]
path = "{install_dir}\\data"
category = "user_data"
cleanup_policy = "keep_by_default"

[[storage_paths]]
path = "{install_dir}\\data\\cache"
category = "cache"
cleanup_policy = "remove_by_default"

[[storage_paths]]
path = "$(ConvertTo-TomlString $extLogsDir)"
category = "logs"
cleanup_policy = "remove_by_default"
prune_empty_parent = true

[[storage_paths]]
path = "$(ConvertTo-TomlString $extConfigDir)"
category = "config"
cleanup_policy = "keep_by_default"
prune_empty_parent = true

[[shortcuts]]
name = "$(ConvertTo-TomlString $appName)"
target = "e2e-app.exe"
location = "start_menu_program_folder"
component = "core"
default_enabled = true
optional = true

[[shortcuts]]
name = "$(ConvertTo-TomlString $appName)"
target = "e2e-app.exe"
location = "desktop"
component = "core"
default_enabled = true
optional = true

[[registry_entries]]
hive = "current_user"
subkey = "Software\\UnboundE2E_$runId\\Level1\\Level2"
value_name = "InstallTag"
component = "core"
[registry_entries.value]
type = "string"
data = "$runId"
"@
    [System.IO.File]::WriteAllText($manifestPath, $tomlContent, [System.Text.UTF8Encoding]::new($false))

    # --- 阶段 A：打包、校验与 size_bytes 自动回填断言 ---
    Write-Host "[Step 1] Validate, pack, inspect, and verify UPKG..."
    Assert-ExitCode (Invoke-ProcessExact -FilePath $resolvedCli -Arguments @('validate', $manifestPath)) 0 'cli validate'
    Assert-ExitCode (Invoke-ProcessExact -FilePath $resolvedCli -Arguments @('pack', '--manifest', $manifestPath, '--source', $payloadDir, '--stub', $resolvedStub, '--output', $setupExe, '--level', '1')) 0 'cli pack'
    Assert-ExitCode (Invoke-ProcessExact -FilePath $resolvedCli -Arguments @('verify', $setupExe)) 0 'cli verify'

    $inspectRes = Invoke-ProcessExact -FilePath $resolvedCli -Arguments @('inspect', $setupExe, '--json')
    Assert-ExitCode $inspectRes 0 'cli inspect'
    $inspectJson = $inspectRes.StdOut | ConvertFrom-Json
    $backfilledSize = [int64]$inspectJson.manifest.components[0].size_bytes
    Assert-True ($backfilledSize -ge (4608 * 1024)) "Expected component size_bytes auto-backfilled >= 4608 KiB, got $backfilledSize"
    Write-Host "  OK: component size_bytes auto-backfilled to $backfilledSize bytes"

    # --- 阶段 B：特殊字符路径安装 + 纯 Stub uninstall.exe + ARP 去重体积 + 双快捷方式 + 多级注册表 ---
    Write-Host "[Step 2] Silent install to special-character path..."
    $installRes = Invoke-ProcessExact -FilePath $setupExe -Arguments @('--silent', '--scope', 'user', '--dir', $installDir)
    Assert-ExitCode $installRes 0 'silent install'

    $installedExe = Join-Path $installDir 'e2e-app.exe'
    $installedUninstaller = Join-Path $installDir 'uninstall.exe'
    Assert-True (Test-Path -LiteralPath $installedExe) "Installed executable missing: $installedExe"
    Assert-True (Test-Path -LiteralPath $installedUninstaller) "Installed uninstaller missing: $installedUninstaller"

    # 验证 uninstall.exe 为纯 Stub（大小与 StubExe 完全一致且显著小于安装包）。
    $stubSize = (Get-Item -LiteralPath $resolvedStub).Length
    $setupSize = (Get-Item -LiteralPath $setupExe).Length
    $uninstallerSize = (Get-Item -LiteralPath $installedUninstaller).Length
    Assert-True ($uninstallerSize -eq $stubSize) "Expected pure stub uninstall.exe ($stubSize bytes), got $uninstallerSize bytes"
    Assert-True (($setupSize - $uninstallerSize) -gt (2 * 1024 * 1024)) "Expected setup.exe ($setupSize) to exceed pure stub ($uninstallerSize) by > 2 MiB"
    Write-Host "  OK: pure stub uninstall.exe verified ($uninstallerSize bytes vs setup $setupSize bytes)"

    # 验证 ARP 注册表项与 EstimatedSize 去重体积（嵌套 data/cache 不得重复计费）。
    Assert-True (Test-Path -LiteralPath $arpKeyPath) "ARP registry key missing: $arpKeyPath"
    $arpProps = Get-ItemProperty -LiteralPath $arpKeyPath
    $estimatedKb = [int64]$arpProps.EstimatedSize
    $actualInstallBytes = (Get-ChildItem -LiteralPath $installDir -Recurse -File | Measure-Object -Property Length -Sum).Sum
    $actualInstallKb = [math]::Ceiling($actualInstallBytes / 1024.0)
    Assert-True ($estimatedKb -gt 0) "ARP EstimatedSize must be > 0, got $estimatedKb"
    Assert-True ([math]::Abs($estimatedKb - $actualInstallKb) -le 64) "ARP EstimatedSize ($estimatedKb KiB) drifted from deduplicated install size ($actualInstallKb KiB)"
    Write-Host "  OK: ARP EstimatedSize=$estimatedKb KiB (actual=$actualInstallKb KiB)"

    # 验证自定义多级注册表与双快捷方式均已创建。
    Assert-True (Test-Path -LiteralPath $customRegLeaf) "Custom registry key missing: $customRegLeaf"
    Assert-True ((Get-ItemProperty -LiteralPath $customRegLeaf).InstallTag -eq $runId) 'Custom registry value mismatch'
    Assert-True (Test-Path -LiteralPath $desktopShortcut) "Desktop shortcut missing: $desktopShortcut"
    Assert-True (Test-Path -LiteralPath $startMenuShortcut) "Start Menu shortcut missing: $startMenuShortcut"
    Write-Host '  OK: dual shortcuts & multi-level registry verified'

    # --- 阶段 C：双快捷方式 Upgrade 差量删除与开始菜单空子目录回收 ---
    Write-Host "[Step 3] Upgrade shortcut diff deletion & Start Menu folder pruning..."
    # 关闭桌面快捷方式、保留开始菜单快捷方式。
    $upg1 = Invoke-ProcessExact -FilePath $setupExe -Arguments @('--silent', '--upgrade', '--scope', 'user', '--dir', $installDir, '--no-desktop-shortcut', '--start-menu-shortcut')
    Assert-ExitCode $upg1 0 'upgrade remove desktop shortcut'
    Assert-True (-not (Test-Path -LiteralPath $desktopShortcut)) 'Desktop shortcut should be removed on upgrade'
    Assert-True (Test-Path -LiteralPath $startMenuShortcut) 'Start Menu shortcut should be preserved on upgrade'

    # 恢复桌面快捷方式、关闭开始菜单快捷方式，并验证开始菜单应用子目录被自动回收。
    $upg2 = Invoke-ProcessExact -FilePath $setupExe -Arguments @('--silent', '--upgrade', '--scope', 'user', '--dir', $installDir, '--desktop-shortcut', '--no-start-menu-shortcut')
    Assert-ExitCode $upg2 0 'upgrade remove start menu shortcut'
    Assert-True (Test-Path -LiteralPath $desktopShortcut) 'Desktop shortcut should be recreated on upgrade'
    Assert-True (-not (Test-Path -LiteralPath $startMenuShortcut)) 'Start Menu shortcut should be removed on upgrade'
    Assert-True (-not (Test-Path -LiteralPath $startMenuFolder)) 'Empty Start Menu program folder should be pruned'

    # 恢复双快捷方式，供后续卸载全量清理验证。
    $upg3 = Invoke-ProcessExact -FilePath $setupExe -Arguments @('--silent', '--upgrade', '--scope', 'user', '--dir', $installDir, '--desktop-shortcut', '--start-menu-shortcut')
    Assert-ExitCode $upg3 0 'upgrade restore both shortcuts'
    Assert-True (Test-Path -LiteralPath $desktopShortcut) 'Desktop shortcut should exist after restore'
    Assert-True (Test-Path -LiteralPath $startMenuShortcut) 'Start Menu shortcut should exist after restore'
    Write-Host '  OK: dual shortcut upgrade diff & folder pruning verified'

    # 辅助函数：向指定安装目录及外部存储写入运行期脏文件、更新器通配符备份、嵌套存储资产与指针文件。
    $seedRuntimeAssets = {
        param([string]$TargetInstallDir)
        Write-DeterministicBlob -Path (Join-Path $TargetInstallDir 'data\user.db') -SizeBytes (128 * 1024) -Seed 301
        Write-DeterministicBlob -Path (Join-Path $TargetInstallDir 'data\cache\thumb.cache') -SizeBytes (64 * 1024) -Seed 302
        [System.IO.File]::WriteAllText((Join-Path $TargetInstallDir 'e2e-app.exe.old'), 'old-backup')
        [System.IO.File]::WriteAllText((Join-Path $TargetInstallDir 'e2e-app.exe.bak'), 'bak-backup')
        [System.IO.File]::WriteAllText((Join-Path $TargetInstallDir 'e2e-app.exe.new'), 'new-staging')
        [System.IO.File]::WriteAllText((Join-Path $TargetInstallDir 'runtime-dirty.tmp'), 'dirty-file')

        [void](New-Item -ItemType Directory -Path $extLogsDir -Force)
        [System.IO.File]::WriteAllText((Join-Path $extLogsDir 'app.log'), 'log-data')
        [void](New-Item -ItemType Directory -Path $extConfigDir -Force)
        [System.IO.File]::WriteAllText((Join-Path $extConfigDir 'settings.toml'), 'theme = "dark"')

        [void](New-Item -ItemType Directory -Path $ptrCacheDir -Force)
        [System.IO.File]::WriteAllText((Join-Path $ptrCacheDir 'ptr.cache'), 'pointer-cache')
        [void](New-Item -ItemType Directory -Path $ptrDataDir -Force)
        [System.IO.File]::WriteAllText((Join-Path $ptrDataDir 'custom.db'), 'pointer-user-data')

        $pointerObj = @{
            schema_version = 1
            entries        = @(
                @{
                    path               = $ptrCacheDir
                    category           = 'cache'
                    cleanup_policy     = 'remove_by_default'
                    prune_empty_parent = $true
                },
                @{
                    path               = $ptrDataDir
                    category           = 'user_data'
                    cleanup_policy     = 'keep_by_default'
                    prune_empty_parent = $true
                }
            )
        }
        $pointerJson = $pointerObj | ConvertTo-Json -Depth 5
        [System.IO.File]::WriteAllText($ptrFile, $pointerJson, [System.Text.UTF8Encoding]::new($false))
    }

    # --- 阶段 D：卸载 --keep-cache 验证（保留可再生与用户数据，清理程序/更新器残留/脏文件/快捷方式/多级注册表） ---
    Write-Host "[Step 4] Uninstall with --keep-cache + pointer file + registry boundary..."
    & $seedRuntimeAssets -TargetInstallDir $installDir

    # 校验包含嵌套 data/cache 时的升级去重体积（data ⊂ app、cache ⊂ data 均不重复计费）。
    $upgDedup = Invoke-ProcessExact -FilePath $setupExe -Arguments @('--silent', '--upgrade', '--scope', 'user', '--dir', $installDir)
    Assert-ExitCode $upgDedup 0 'upgrade dedup size check'
    $arpAfterSeed = (Get-ItemProperty -LiteralPath $arpKeyPath).EstimatedSize
    $actualWithNestedBytes = (Get-ChildItem -LiteralPath $installDir -Recurse -File | Measure-Object -Property Length -Sum).Sum
    $actualWithNestedKb = [math]::Ceiling($actualWithNestedBytes / 1024.0)
    Assert-True ([math]::Abs([int64]$arpAfterSeed - $actualWithNestedKb) -le 96) "Nested ARP EstimatedSize ($arpAfterSeed KiB) should match deduplicated size ($actualWithNestedKb KiB)"

    $uninstKeep = Invoke-ProcessExact -FilePath $installedUninstaller -Arguments @('--silent', '--keep-cache')
    Assert-ExitCode $uninstKeep 0 'uninstall --keep-cache'

    Assert-True (-not (Test-Path -LiteralPath $installedUninstaller)) 'uninstall.exe should be deleted at T=0ms'
    Assert-True (-not (Test-Path -LiteralPath $installedExe)) 'e2e-app.exe should be deleted'
    Assert-True (-not (Test-Path -LiteralPath (Join-Path $installDir 'e2e-app.exe.old'))) 'updater *.old glob should be deleted'
    Assert-True (-not (Test-Path -LiteralPath (Join-Path $installDir 'e2e-app.exe.bak'))) 'updater *.bak glob should be deleted'
    Assert-True (-not (Test-Path -LiteralPath (Join-Path $installDir 'e2e-app.exe.new'))) 'updater *.new glob should be deleted'
    Assert-True (-not (Test-Path -LiteralPath (Join-Path $installDir 'runtime-dirty.tmp'))) 'runtime dirty file should be deleted when owns_install_dir=true'
    Assert-True (-not (Test-Path -LiteralPath $desktopShortcut)) 'Desktop shortcut should be deleted on uninstall'
    Assert-True (-not (Test-Path -LiteralPath $startMenuShortcut)) 'Start Menu shortcut should be deleted on uninstall'
    Assert-True (-not (Test-Path -LiteralPath $startMenuFolder)) 'Start Menu folder should be deleted on uninstall'
    Assert-True (-not (Test-Path -LiteralPath $arpKeyPath)) 'ARP key should be deleted on uninstall'
    Assert-True (-not (Test-Path -LiteralPath $customRegRoot)) 'Multi-level custom registry tree should be recursively cleaned'
    Assert-True (Test-Path -LiteralPath 'HKCU:\Software') 'Public HKCU:\Software key must remain intact'

    # 验证 --keep-cache 保留了所有数据与缓存目录。
    Assert-True (Test-Path -LiteralPath (Join-Path $installDir 'data\user.db')) 'user_data should be kept under --keep-cache'
    Assert-True (Test-Path -LiteralPath (Join-Path $installDir 'data\cache\thumb.cache')) 'nested cache should be kept under --keep-cache'
    Assert-True (Test-Path -LiteralPath (Join-Path $extLogsDir 'app.log')) 'ext-logs should be kept under --keep-cache'
    Assert-True (Test-Path -LiteralPath (Join-Path $extConfigDir 'settings.toml')) 'ext-config should be kept under --keep-cache'
    Assert-True (Test-Path -LiteralPath (Join-Path $ptrCacheDir 'ptr.cache')) 'pointer cache should be kept under --keep-cache'
    Assert-True (Test-Path -LiteralPath (Join-Path $ptrDataDir 'custom.db')) 'pointer user_data should be kept under --keep-cache'
    Write-Host '  OK: --keep-cache & custom registry pruning verified'

    # --- 阶段 E：卸载 --remove-categories cache,logs 精准清理验证 ---
    Write-Host "[Step 5] Re-install and uninstall with --remove-categories cache,logs..."
    Assert-ExitCode (Invoke-ProcessExact -FilePath $setupExe -Arguments @('--silent', '--scope', 'user', '--dir', $installDir)) 0 'reinstall for remove-categories'
    & $seedRuntimeAssets -TargetInstallDir $installDir

    $uninstCats = Invoke-ProcessExact -FilePath $installedUninstaller -Arguments @('--silent', '--remove-categories', 'cache,logs')
    Assert-ExitCode $uninstCats 0 'uninstall --remove-categories cache,logs'

    Assert-True (-not (Test-Path -LiteralPath $extLogsDir)) 'logs dir should be removed by --remove-categories cache,logs'
    Assert-True (-not (Test-Path -LiteralPath $ptrCacheDir)) 'pointer cache dir should be removed by --remove-categories cache,logs'
    Assert-True (-not (Test-Path -LiteralPath (Join-Path $installDir 'data\cache'))) 'nested cache dir should be removed by --remove-categories cache,logs'
    Assert-True (Test-Path -LiteralPath (Join-Path $installDir 'data\user.db')) 'user_data should be preserved by --remove-categories cache,logs'
    Assert-True (Test-Path -LiteralPath (Join-Path $extConfigDir 'settings.toml')) 'config should be preserved by --remove-categories cache,logs'
    Assert-True (Test-Path -LiteralPath (Join-Path $ptrDataDir 'custom.db')) 'pointer user_data should be preserved by --remove-categories cache,logs'
    Write-Host '  OK: --remove-categories precision cleanup verified'

    # --- 阶段 F：全新独占目录安装 + 卸载 --remove-data 零残留与 T=0ms 安装目录 100% 消失验证 ---
    Write-Host "[Step 6] Fresh install and uninstall with --remove-data (T=0ms zero-leftover)..."
    Assert-ExitCode (Invoke-ProcessExact -FilePath $setupExe -Arguments @('--silent', '--scope', 'user', '--dir', $installDirT0)) 0 'fresh install for remove-data'
    & $seedRuntimeAssets -TargetInstallDir $installDirT0

    $t0Uninstaller = Join-Path $installDirT0 'uninstall.exe'
    $uninstAll = Invoke-ProcessExact -FilePath $t0Uninstaller -Arguments @('--silent', '--remove-data')
    # 关键硬断言：进程退出瞬间（T=0ms，零 Sleep）安装目录与 uninstall.exe 必须 100% 消失。
    $installDirExistsAtT0 = Test-Path -LiteralPath $installDirT0
    $uninstallerExistsAtT0 = Test-Path -LiteralPath $t0Uninstaller
    Assert-ExitCode $uninstAll 0 'uninstall --remove-data'
    Assert-True (-not $uninstallerExistsAtT0) 'uninstall.exe still existed at T=0ms after process exit'
    Assert-True (-not $installDirExistsAtT0) "Install directory still existed at T=0ms after process exit: $installDirT0"
    Assert-True (-not (Test-Path -LiteralPath $extLogsDir)) 'ext-logs should be removed under --remove-data'
    Assert-True (-not (Test-Path -LiteralPath $extConfigDir)) 'ext-config should be removed under --remove-data'
    Assert-True (-not (Test-Path -LiteralPath $ptrCacheDir)) 'ptr-cache should be removed under --remove-data'
    Assert-True (-not (Test-Path -LiteralPath $ptrDataDir)) 'ptr-data should be removed under --remove-data'
    Write-Host '  OK: T=0ms install dir & --remove-data 100% zero-leftover verified'

    # --- 阶段 G：外部文件锁兜底告警验证 ---
    Write-Host "[Step 7] External file lock graceful fallback warning..."
    Assert-ExitCode (Invoke-ProcessExact -FilePath $setupExe -Arguments @('--silent', '--scope', 'user', '--dir', $installDirT0)) 0 'reinstall for lock test'
    $t0Exe = Join-Path $installDirT0 'e2e-app.exe'
    $lockedStream = [System.IO.File]::Open($t0Exe, [System.IO.FileMode]::Open, [System.IO.FileAccess]::ReadWrite, [System.IO.FileShare]::None)
    $uninstLocked = Invoke-ProcessExact -FilePath $t0Uninstaller -Arguments @('--silent', '--remove-data', '--log', $lockLogPath)
    $lockedStream.Dispose()
    $lockedStream = $null

    Assert-ExitCode $uninstLocked 0 'uninstall with external file lock'
    Assert-True (Test-Path -LiteralPath $lockLogPath) "Lock uninstall log missing: $lockLogPath"
    $lockLogText = [System.IO.File]::ReadAllText($lockLogPath)
    Assert-True ($lockLogText -match 'locked by another process|could not be removed immediately') "Expected lock fallback warning in log, got:`n$lockLogText"
    # 未锁定的兄弟资产（如 assets\blob.bin）应已被尽量删净。
    Assert-True (-not (Test-Path -LiteralPath (Join-Path $installDirT0 'assets\blob.bin'))) 'Unlocked sibling payload file should still be removed'
    Write-Host '  OK: external file lock fallback warning verified'

    $stopwatch.Stop()
    Write-Host "=== ALL WINDOWS E2E CHECKS PASSED in $([math]::Round($stopwatch.Elapsed.TotalSeconds, 2))s ==="
}
finally {
    if ($null -ne $lockedStream) {
        try { $lockedStream.Dispose() } catch {}
    }
    Remove-TestPendingFileRenameEntries -RunToken $runId
    foreach ($path in @($desktopShortcut, $startMenuFolder, $tempRoot)) {
        if (-not [string]::IsNullOrWhiteSpace($path) -and (Test-Path -LiteralPath $path)) {
            Remove-Item -LiteralPath $path -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
    foreach ($regPath in @($arpKeyPath, $customRegRoot)) {
        if (Test-Path -LiteralPath $regPath) {
            Remove-Item -LiteralPath $regPath -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
    Write-Host "[cleanup] Zero-leftover teardown complete for $runId"
}
