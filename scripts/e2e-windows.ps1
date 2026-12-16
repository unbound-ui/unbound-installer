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

# 加载原生 Unicode Win32 COM IShellLinkW + IPropertyStore 解析器，完整读取 `.lnk` 全部属性与 System.AppUserModel.ID（全面支持非 ASCII 路径与文件名）。
if (-not ('UnboundE2E.ShellLinkInspector' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using System.Text;

namespace UnboundE2E
{
    public sealed class ShortcutInfo
    {
        public string TargetPath { get; set; }
        public string WorkingDirectory { get; set; }
        public string Arguments { get; set; }
        public string IconPath { get; set; }
        public int IconIndex { get; set; }
        public string Description { get; set; }
        public string AppUserModelId { get; set; }
    }

    public static class ShellLinkInspector
    {
        [StructLayout(LayoutKind.Sequential, Pack = 4)]
        private struct PROPERTYKEY
        {
            public Guid fmtid;
            public uint pid;
        }

        [StructLayout(LayoutKind.Explicit)]
        private struct PROPVARIANT
        {
            [FieldOffset(0)] public ushort vt;
            [FieldOffset(8)] public IntPtr ptrVal;
            [FieldOffset(16)] public ulong pad;
        }

        [ComImport]
        [Guid("00021401-0000-0000-C000-000000000046")]
        private class ShellLinkCoClass { }

        [ComImport]
        [InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
        [Guid("000214F9-0000-0000-C000-000000000046")]
        private interface IShellLinkW
        {
            void GetPath([Out, MarshalAs(UnmanagedType.LPWStr)] StringBuilder pszFile, int cchMaxPath, IntPtr pfd, uint fFlags);
            void GetIDList(out IntPtr ppidl);
            void SetIDList(IntPtr pidl);
            void GetDescription([Out, MarshalAs(UnmanagedType.LPWStr)] StringBuilder pszName, int cchMaxName);
            void SetDescription([MarshalAs(UnmanagedType.LPWStr)] string pszName);
            void GetWorkingDirectory([Out, MarshalAs(UnmanagedType.LPWStr)] StringBuilder pszDir, int cchMaxPath);
            void SetWorkingDirectory([MarshalAs(UnmanagedType.LPWStr)] string pszDir);
            void GetArguments([Out, MarshalAs(UnmanagedType.LPWStr)] StringBuilder pszArgs, int cchMaxPath);
            void SetArguments([MarshalAs(UnmanagedType.LPWStr)] string pszArgs);
            void GetHotkey(out ushort pwHotkey);
            void SetHotkey(ushort wHotkey);
            void GetShowCmd(out int piShowCmd);
            void SetShowCmd(int iShowCmd);
            void GetIconLocation([Out, MarshalAs(UnmanagedType.LPWStr)] StringBuilder pszIconPath, int cchIconPath, out int piIcon);
            void SetIconLocation([MarshalAs(UnmanagedType.LPWStr)] string pszIconPath, int iIcon);
            void SetRelativePath([MarshalAs(UnmanagedType.LPWStr)] string pszPathRel, uint dwReserved);
            void Resolve(IntPtr hwnd, uint fFlags);
            void SetPath([MarshalAs(UnmanagedType.LPWStr)] string pszFile);
        }

        [ComImport]
        [InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
        [Guid("0000010b-0000-0000-C000-000000000046")]
        private interface IPersistFile
        {
            void GetClassID(out Guid pClassID);
            [PreserveSig] int IsDirty();
            void Load([MarshalAs(UnmanagedType.LPWStr)] string pszFileName, uint dwMode);
            void Save([MarshalAs(UnmanagedType.LPWStr)] string pszFileName, [MarshalAs(UnmanagedType.Bool)] bool fRemember);
            void SaveCompleted([MarshalAs(UnmanagedType.LPWStr)] string pszFileName);
            void GetCurFile([MarshalAs(UnmanagedType.LPWStr)] out string ppszFileName);
        }

        [ComImport]
        [InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
        [Guid("886D8EEB-8CF2-4446-8D02-CDBA1DBDCF99")]
        private interface IPropertyStore
        {
            void GetCount(out uint cProps);
            void GetAt(uint iProp, out PROPERTYKEY pkey);
            void GetValue(ref PROPERTYKEY key, out PROPVARIANT pv);
            void SetValue(ref PROPERTYKEY key, ref PROPVARIANT pv);
            void Commit();
        }

        [DllImport("ole32.dll")]
        private static extern int PropVariantClear(ref PROPVARIANT pvar);

        public static ShortcutInfo ReadAll(string lnkPath)
        {
            object comObj = new ShellLinkCoClass();
            try
            {
                var persist = (IPersistFile)comObj;
                persist.Load(lnkPath, 0);

                var link = (IShellLinkW)comObj;
                var target = new StringBuilder(1024);
                var workDir = new StringBuilder(1024);
                var args = new StringBuilder(1024);
                var iconPath = new StringBuilder(1024);
                var desc = new StringBuilder(1024);
                int iconIndex = 0;

                // SLGP_RAWPATH = 0x4
                link.GetPath(target, target.Capacity, IntPtr.Zero, 4);
                link.GetWorkingDirectory(workDir, workDir.Capacity);
                link.GetArguments(args, args.Capacity);
                link.GetIconLocation(iconPath, iconPath.Capacity, out iconIndex);
                link.GetDescription(desc, desc.Capacity);

                var store = (IPropertyStore)comObj;
                var key = new PROPERTYKEY
                {
                    fmtid = new Guid("9F4C2855-9F79-4B39-A8D0-E1D42DE1D5F3"),
                    pid = 5
                };
                PROPVARIANT pv;
                store.GetValue(ref key, out pv);
                string aumid = string.Empty;
                try
                {
                    if ((pv.vt == 31 || pv.vt == 8) && pv.ptrVal != IntPtr.Zero)
                    {
                        aumid = Marshal.PtrToStringUni(pv.ptrVal) ?? string.Empty;
                    }
                }
                finally
                {
                    PropVariantClear(ref pv);
                }

                return new ShortcutInfo
                {
                    TargetPath = target.ToString(),
                    WorkingDirectory = workDir.ToString(),
                    Arguments = args.ToString(),
                    IconPath = iconPath.ToString(),
                    IconIndex = iconIndex,
                    Description = desc.ToString(),
                    AppUserModelId = aumid
                };
            }
            finally
            {
                Marshal.ReleaseComObject(comObj);
            }
        }
    }
}
'@
}

# 通过原生 Unicode COM IShellLinkW + IPropertyStore 读取 `.lnk` 全部属性与 System.AppUserModel.ID。
function Read-ShortcutProperties {
    param([Parameter(Mandatory = $true)][string]$LnkPath)
    Assert-True (Test-Path -LiteralPath $LnkPath) "Shortcut file does not exist: $LnkPath"
    $info = [UnboundE2E.ShellLinkInspector]::ReadAll($LnkPath)
    return [PSCustomObject]@{
        TargetPath       = [string]$info.TargetPath
        WorkingDirectory = [string]$info.WorkingDirectory
        Arguments        = [string]$info.Arguments
        IconLocation     = "$($info.IconPath),$($info.IconIndex)"
        IconPath         = [string]$info.IconPath
        IconIndex        = [int]$info.IconIndex
        Description      = [string]$info.Description
        AppUserModelId   = [string]$info.AppUserModelId
    }
}

# 断言 `.lnk` 的目标路径、工作目录、启动参数、图标位置含索引、描述与 AUMID 全部精确匹配。
function Assert-ShortcutMatches {
    param(
        [Parameter(Mandatory = $true)][string]$LnkPath,
        [Parameter(Mandatory = $true)][string]$ExpectedTarget,
        [Parameter(Mandatory = $true)][string]$ExpectedWorkingDir,
        [Parameter(Mandatory = $true)][string]$ExpectedArguments,
        [Parameter(Mandatory = $true)][string]$ExpectedIconPath,
        [Parameter(Mandatory = $true)][int]$ExpectedIconIndex,
        [Parameter(Mandatory = $true)][string]$ExpectedDescription,
        [Parameter(Mandatory = $true)][string]$ExpectedAumid,
        [Parameter(Mandatory = $true)][string]$Label
    )
    $props = Read-ShortcutProperties -LnkPath $LnkPath
    $norm = { param([string]$p) return $p.TrimEnd('\') }
    Assert-True ((& $norm $props.TargetPath).Equals((& $norm $ExpectedTarget), [System.StringComparison]::OrdinalIgnoreCase)) `
        "[$Label] TargetPath mismatch: expected '$ExpectedTarget', got '$($props.TargetPath)'"
    Assert-True ((& $norm $props.WorkingDirectory).Equals((& $norm $ExpectedWorkingDir), [System.StringComparison]::OrdinalIgnoreCase)) `
        "[$Label] WorkingDirectory mismatch: expected '$ExpectedWorkingDir', got '$($props.WorkingDirectory)'"
    Assert-True ($props.Arguments -eq $ExpectedArguments) `
        "[$Label] Arguments mismatch: expected '$ExpectedArguments', got '$($props.Arguments)'"
    Assert-True ((& $norm $props.IconPath).Equals((& $norm $ExpectedIconPath), [System.StringComparison]::OrdinalIgnoreCase)) `
        "[$Label] IconPath mismatch: expected '$ExpectedIconPath', got '$($props.IconPath)' (raw: '$($props.IconLocation)')"
    Assert-True ($props.IconIndex -eq $ExpectedIconIndex) `
        "[$Label] IconIndex mismatch: expected $ExpectedIconIndex, got $($props.IconIndex) (raw: '$($props.IconLocation)')"
    Assert-True ($props.Description -eq $ExpectedDescription) `
        "[$Label] Description mismatch: expected '$ExpectedDescription', got '$($props.Description)'"
    Assert-True ($props.AppUserModelId -eq $ExpectedAumid) `
        "[$Label] System.AppUserModel.ID mismatch: expected '$ExpectedAumid', got '$($props.AppUserModelId)'"
}

# 将指定文件标记为只读属性（用于验证只读 `.lnk` 清理）。
function Set-FileReadOnly {
    param([Parameter(Mandatory = $true)][string]$Path)
    $attrs = [System.IO.File]::GetAttributes($Path)
    [System.IO.File]::SetAttributes($Path, ($attrs -bor [System.IO.FileAttributes]::ReadOnly))
}

# 检测当前 PowerShell 进程是否具备管理员权限。
function Test-IsAdministrator {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = [Security.Principal.WindowsPrincipal]::new($identity)
    return $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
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
$desktopShortcutName = "$appName $cjkSuffix"
$desktopShortcut = Join-Path $desktopDir "$desktopShortcutName.lnk"
$startMenuFolder = Join-Path $startMenuProgramsDir $appName
$startMenuShortcut = Join-Path $startMenuFolder "$appName.lnk"
$startMenuCustomAumid = "Unbound.E2E.StartMenu.$runId"

# V2 升级回滚测试与 PerMachine 公用桌面测试路径。
$manifestV2FailPath = Join-Path $tempRoot 'installer-v2-fail.toml'
$setupV2FailExe = Join-Path $tempRoot 'e2e-setup-v2-fail.exe'
$machineAppId = "com.unbound-installer.e2emachine.$runId"
$machineAppName = "Unbound E2E Machine $runId"
$machineDesktopName = "$machineAppName $cjkSuffix"
$machineInstallDir = Join-Path $tempRoot "MachineApp-$runId"
$machineManifestPath = Join-Path $tempRoot 'installer-machine.toml'
$machineSetupExe = Join-Path $tempRoot 'e2e-setup-machine.exe'
$commonDesktopDir = [Environment]::GetFolderPath('CommonDesktopDirectory')
$commonProgramsDir = [Environment]::GetFolderPath('CommonPrograms')
$machineDesktopShortcut = Join-Path $commonDesktopDir "$machineDesktopName.lnk"
$machineStartMenuFolder = Join-Path $commonProgramsDir $machineAppName
$machineStartMenuShortcut = Join-Path $machineStartMenuFolder "$machineAppName.lnk"
$machineArpKeyPath = "HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall\$machineAppId"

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
arguments = "--from-start-menu"
description = "Launch Unbound E2E Start Menu"
icon = "e2e-app.exe"
icon_index = 2
working_dir = "{install_dir}\\data"
app_user_model_id = "$(ConvertTo-TomlString $startMenuCustomAumid)"
location = "start_menu_program_folder"
component = "core"
default_enabled = true
optional = true

[[shortcuts]]
name = "$(ConvertTo-TomlString $desktopShortcutName)"
target = "e2e-app.exe"
arguments = "--from-desktop"
description = "Launch Unbound E2E Desktop"
icon = "e2e-app.exe"
icon_index = 1
working_dir = "{install_dir}"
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
    Assert-ShortcutMatches `
        -LnkPath $desktopShortcut `
        -ExpectedTarget $installedExe `
        -ExpectedWorkingDir $installDir `
        -ExpectedArguments '--from-desktop' `
        -ExpectedIconPath $installedExe `
        -ExpectedIconIndex 1 `
        -ExpectedDescription 'Launch Unbound E2E Desktop' `
        -ExpectedAumid $appId `
        -Label 'PerUser Desktop (non-ASCII + auto AUMID)'
    Assert-ShortcutMatches `
        -LnkPath $startMenuShortcut `
        -ExpectedTarget $installedExe `
        -ExpectedWorkingDir (Join-Path $installDir 'data') `
        -ExpectedArguments '--from-start-menu' `
        -ExpectedIconPath $installedExe `
        -ExpectedIconIndex 2 `
        -ExpectedDescription 'Launch Unbound E2E Start Menu' `
        -ExpectedAumid $startMenuCustomAumid `
        -Label 'PerUser StartMenu (explicit AUMID + icon_index=2 + custom working_dir)'
    Write-Host '  OK: dual shortcuts (full COM properties + AUMID + non-ASCII name) & multi-level registry verified'

    # --- 阶段 B2：纯 Stub 维护闭环（删除桌面 .lnk -> query missing -> apply 重建并核验 AUMID 与收据一致 -> apply 禁用与收据同步 -> 升级不复活） ---
    Write-Host "[Step 2b] Pure stub artifacts maintenance cycle (query, apply enable/disable, AUMID, receipt sync, no-resurrect)..."
    $receiptPath = Join-Path $installDir '.unbound-installer-receipt.json'
    Assert-True (Test-Path -LiteralPath $receiptPath) "Install receipt missing: $receiptPath"
    $initialReceipt = [System.IO.File]::ReadAllText($receiptPath) | ConvertFrom-Json
    Assert-True ([int]$initialReceipt.schema_version -eq 2) "Expected receipt schema_version = 2, got $($initialReceipt.schema_version)"
    Assert-True ([int]$initialReceipt.manifest_snapshot.artifacts_protocol_version -eq 1) "Expected manifest_snapshot.artifacts_protocol_version = 1"

    $artifactsTmpDir = Join-Path $tempRoot 'artifacts-e2e'
    [void](New-Item -ItemType Directory -Path $artifactsTmpDir -Force)
    $normPath = { param([string]$p) return $p.TrimEnd('\') }

    # 1. 手动删除桌面快捷方式并确认磁盘消失。
    Remove-Item -LiteralPath $desktopShortcut -Force
    Assert-True (-not (Test-Path -LiteralPath $desktopShortcut)) 'Desktop shortcut should be deleted before artifacts query'

    # 2. 调用纯 Stub `artifacts query --json`，确认识别 `shortcut.desktop` 为 `missing` 且不泄露底层 `registry_entries`。
    $queryRes = Invoke-ProcessExact -FilePath $installedUninstaller -Arguments @('artifacts', 'query', '--json')
    Assert-ExitCode $queryRes 0 'pure stub artifacts query'
    $queryJson = $queryRes.StdOut | ConvertFrom-Json
    Assert-True ([int]$queryJson.protocol_version -eq 1) "Expected artifacts query protocol_version = 1, got $($queryJson.protocol_version)"
    Assert-True ($queryJson.app_id -eq $appId) "Expected query app_id '$appId', got '$($queryJson.app_id)'"
    Assert-True ($queryJson.scope -eq 'per_user') "Expected query scope 'per_user', got '$($queryJson.scope)'"
    Assert-True (-not [bool]$queryJson.elevation_required) 'PerUser artifacts query should not require elevation'
    Assert-True ([bool]$queryJson.elevation_supported) 'Windows artifacts query should report elevation_supported = true'
    Assert-True ($queryJson.artifacts.Count -eq 2) "Expected exactly 2 projected artifacts (no registry_entries leak), got $($queryJson.artifacts.Count)"

    $desktopArtifact = @($queryJson.artifacts | Where-Object { $_.id -eq 'shortcut.desktop' })
    $startMenuArtifact = @($queryJson.artifacts | Where-Object { $_.id -eq 'shortcut.start_menu' })
    Assert-True ($desktopArtifact.Count -eq 1) 'Expected shortcut.desktop descriptor in query response'
    Assert-True ($desktopArtifact[0].state -eq 'missing') "Expected shortcut.desktop state 'missing', got '$($desktopArtifact[0].state)'"
    Assert-True (-not [bool]$desktopArtifact[0].mandatory) 'Optional desktop shortcut should report mandatory = false'
    Assert-True ($startMenuArtifact.Count -eq 1 -and $startMenuArtifact[0].state -eq 'present') 'Expected shortcut.start_menu state present'

    # 3. 调用纯 Stub `artifacts apply` 重建桌面快捷方式，并核验磁盘存在、全属性/AUMID 与收据一致。
    $enablePlanPath = Join-Path $artifactsTmpDir 'plan-enable.json'
    $enableResultPath = Join-Path $artifactsTmpDir 'result-enable.json'
    $enablePlanJson = @{
        protocol_version = 1
        operations       = @(
            @{ id = 'shortcut.desktop'; action = 'enable' }
        )
    } | ConvertTo-Json -Depth 4
    [System.IO.File]::WriteAllText($enablePlanPath, $enablePlanJson, [System.Text.UTF8Encoding]::new($false))

    $enableRes = Invoke-ProcessExact -FilePath $installedUninstaller -Arguments @('artifacts', 'apply', '--plan-file', $enablePlanPath, '--result-file', $enableResultPath)
    Assert-ExitCode $enableRes 0 'pure stub artifacts apply enable'
    Assert-True (Test-Path -LiteralPath $enableResultPath) "Artifacts apply result file missing: $enableResultPath"
    $enableResultJson = [System.IO.File]::ReadAllText($enableResultPath) | ConvertFrom-Json
    Assert-True ([int]$enableResultJson.protocol_version -eq 1) 'Expected apply result protocol_version = 1'
    Assert-True ($enableResultJson.status -eq 'ok') "Expected apply enable status 'ok', got '$($enableResultJson.status)'"
    Assert-True ($enableResultJson.results.Count -eq 1) "Expected 1 apply result entry, got $($enableResultJson.results.Count)"
    Assert-True ($enableResultJson.results[0].id -eq 'shortcut.desktop') 'Unexpected artifact id in enable result'
    Assert-True ($enableResultJson.results[0].outcome -eq 'applied') "Expected enable outcome 'applied', got '$($enableResultJson.results[0].outcome)'"
    Assert-True ($enableResultJson.results[0].new_state -eq 'present') "Expected enable new_state 'present', got '$($enableResultJson.results[0].new_state)'"

    Assert-True (Test-Path -LiteralPath $desktopShortcut) 'Desktop shortcut should exist after artifacts apply enable'
    Assert-ShortcutMatches `
        -LnkPath $desktopShortcut `
        -ExpectedTarget $installedExe `
        -ExpectedWorkingDir $installDir `
        -ExpectedArguments '--from-desktop' `
        -ExpectedIconPath $installedExe `
        -ExpectedIconIndex 1 `
        -ExpectedDescription 'Launch Unbound E2E Desktop' `
        -ExpectedAumid $appId `
        -Label 'Rebuilt Desktop shortcut via pure stub artifacts apply'

    $receiptAfterEnable = [System.IO.File]::ReadAllText($receiptPath) | ConvertFrom-Json
    $rebuiltProps = Read-ShortcutProperties -LnkPath $desktopShortcut
    Assert-True ($rebuiltProps.AppUserModelId -eq $receiptAfterEnable.app_id) "Rebuilt .lnk AUMID '$($rebuiltProps.AppUserModelId)' must match receipt app_id '$($receiptAfterEnable.app_id)'"
    $desktopInReceiptAfterEnable = @($receiptAfterEnable.shortcuts | Where-Object { (& $normPath ([string]$_)).Equals((& $normPath $desktopShortcut), [System.StringComparison]::OrdinalIgnoreCase) })
    Assert-True ($desktopInReceiptAfterEnable.Count -ge 1) 'Receipt shortcuts must include rebuilt desktop shortcut'
    Assert-True (@($receiptAfterEnable.shortcut_locations_offered) -contains 'desktop') 'Receipt shortcut_locations_offered must include desktop after enable'

    # 4. 调用纯 Stub `artifacts apply` 禁用桌面快捷方式，核验磁盘删除与收据 `shortcuts`/`shortcut_locations_offered` 同步更新。
    $disablePlanPath = Join-Path $artifactsTmpDir 'plan-disable.json'
    $disableResultPath = Join-Path $artifactsTmpDir 'result-disable.json'
    $disablePlanJson = @{
        protocol_version = 1
        operations       = @(
            @{ id = 'shortcut.desktop'; action = 'disable' }
        )
    } | ConvertTo-Json -Depth 4
    [System.IO.File]::WriteAllText($disablePlanPath, $disablePlanJson, [System.Text.UTF8Encoding]::new($false))

    $disableRes = Invoke-ProcessExact -FilePath $installedUninstaller -Arguments @('artifacts', 'apply', '--plan-file', $disablePlanPath, '--result-file', $disableResultPath)
    Assert-ExitCode $disableRes 0 'pure stub artifacts apply disable'
    $disableResultJson = [System.IO.File]::ReadAllText($disableResultPath) | ConvertFrom-Json
    Assert-True ($disableResultJson.status -eq 'ok') "Expected apply disable status 'ok', got '$($disableResultJson.status)'"
    Assert-True ($disableResultJson.results[0].outcome -eq 'applied') "Expected disable outcome 'applied', got '$($disableResultJson.results[0].outcome)'"
    Assert-True ($disableResultJson.results[0].new_state -eq 'missing') "Expected disable new_state 'missing', got '$($disableResultJson.results[0].new_state)'"
    Assert-True (-not (Test-Path -LiteralPath $desktopShortcut)) 'Desktop shortcut should be deleted after artifacts apply disable'
    Assert-True (Test-Path -LiteralPath $startMenuShortcut) 'Start Menu shortcut must remain intact when disabling desktop shortcut'

    $receiptAfterDisable = [System.IO.File]::ReadAllText($receiptPath) | ConvertFrom-Json
    $desktopInReceiptAfterDisable = @($receiptAfterDisable.shortcuts | Where-Object { (& $normPath ([string]$_)).Equals((& $normPath $desktopShortcut), [System.StringComparison]::OrdinalIgnoreCase) })
    $startMenuInReceiptAfterDisable = @($receiptAfterDisable.shortcuts | Where-Object { (& $normPath ([string]$_)).Equals((& $normPath $startMenuShortcut), [System.StringComparison]::OrdinalIgnoreCase) })
    Assert-True ($desktopInReceiptAfterDisable.Count -eq 0) 'Receipt shortcuts must remove desktop shortcut after disable'
    Assert-True ($startMenuInReceiptAfterDisable.Count -ge 1) 'Receipt shortcuts must preserve start menu shortcut after desktop disable'
    Assert-True (@($receiptAfterDisable.shortcut_locations_offered) -contains 'desktop') 'Receipt shortcut_locations_offered must retain desktop after disable to prevent upgrade resurrection'

    # 5. 验证经维护代理禁用桌面快捷方式后执行无参升级不会复活已关闭的可选快捷方式。
    $upgNoResurrect = Invoke-ProcessExact -FilePath $setupExe -Arguments @('--silent', '--upgrade', '--scope', 'user', '--dir', $installDir)
    Assert-ExitCode $upgNoResurrect 0 'upgrade after maintenance disable must not resurrect desktop shortcut'
    Assert-True (-not (Test-Path -LiteralPath $desktopShortcut)) 'Upgrade must not resurrect desktop shortcut disabled via maintenance stub'
    Assert-True (Test-Path -LiteralPath $startMenuShortcut) 'Upgrade must preserve start menu shortcut'

    # 6. 通过 `artifacts apply` (`repair`) 恢复桌面快捷方式，供后续只读升级差量与卸载清理阶段使用。
    $repairPlanPath = Join-Path $artifactsTmpDir 'plan-repair.json'
    $repairResultPath = Join-Path $artifactsTmpDir 'result-repair.json'
    $repairPlanJson = @{
        protocol_version = 1
        operations       = @(
            @{ id = 'shortcut.desktop'; action = 'repair' }
        )
    } | ConvertTo-Json -Depth 4
    [System.IO.File]::WriteAllText($repairPlanPath, $repairPlanJson, [System.Text.UTF8Encoding]::new($false))

    $repairRes = Invoke-ProcessExact -FilePath $installedUninstaller -Arguments @('artifacts', 'apply', '--plan-file', $repairPlanPath, '--result-file', $repairResultPath)
    Assert-ExitCode $repairRes 0 'pure stub artifacts apply repair'
    $repairResultJson = [System.IO.File]::ReadAllText($repairResultPath) | ConvertFrom-Json
    Assert-True ($repairResultJson.status -eq 'ok' -and $repairResultJson.results[0].new_state -eq 'present') 'Repair action must restore desktop shortcut'
    Assert-True (Test-Path -LiteralPath $desktopShortcut) 'Desktop shortcut should exist after repair restore'
    Write-Host '  OK: pure stub artifacts maintenance cycle (query/apply/AUMID/receipt/no-resurrect) verified'

    # --- 阶段 C：双快捷方式 Upgrade 差量删除与开始菜单空子目录回收 ---
    Write-Host "[Step 3] Upgrade shortcut diff deletion & Start Menu folder pruning..."
    # 将桌面快捷方式设为只读，验证升级差量删除能清除只读属性并成功删除。
    Set-FileReadOnly -Path $desktopShortcut
    $upg1 = Invoke-ProcessExact -FilePath $setupExe -Arguments @('--silent', '--upgrade', '--scope', 'user', '--dir', $installDir, '--no-desktop-shortcut', '--start-menu-shortcut')
    Assert-ExitCode $upg1 0 'upgrade remove readonly desktop shortcut'
    Assert-True (-not (Test-Path -LiteralPath $desktopShortcut)) 'Read-only desktop shortcut should be removed on upgrade'
    Assert-True (Test-Path -LiteralPath $startMenuShortcut) 'Start Menu shortcut should be preserved on upgrade'

    # 恢复桌面快捷方式、关闭开始菜单快捷方式，并验证开始菜单应用子目录被自动回收。
    $upg2 = Invoke-ProcessExact -FilePath $setupExe -Arguments @('--silent', '--upgrade', '--scope', 'user', '--dir', $installDir, '--desktop-shortcut', '--no-start-menu-shortcut')
    Assert-ExitCode $upg2 0 'upgrade remove start menu shortcut'
    Assert-True (Test-Path -LiteralPath $desktopShortcut) 'Desktop shortcut should be recreated on upgrade'
    Assert-True (-not (Test-Path -LiteralPath $startMenuShortcut)) 'Start Menu shortcut should be removed on upgrade'
    Assert-True (-not (Test-Path -LiteralPath $startMenuFolder)) 'Empty Start Menu program folder should be pruned'

    # 恢复双快捷方式，供升级回滚与卸载清理验证。
    $upg3 = Invoke-ProcessExact -FilePath $setupExe -Arguments @('--silent', '--upgrade', '--scope', 'user', '--dir', $installDir, '--desktop-shortcut', '--start-menu-shortcut')
    Assert-ExitCode $upg3 0 'upgrade restore both shortcuts'
    Assert-True (Test-Path -LiteralPath $desktopShortcut) 'Desktop shortcut should exist after restore'
    Assert-True (Test-Path -LiteralPath $startMenuShortcut) 'Start Menu shortcut should exist after restore'
    Write-Host '  OK: dual shortcut upgrade diff (incl. read-only .lnk) & folder pruning verified'

    # --- 阶段 C2：升级覆盖 `.lnk` 后置钩子失败触发 LIFO 回滚，验证原 v1 `.lnk` 属性完整复原 ---
    Write-Host "[Step 3b] Upgrade failure rollback restores previous .lnk properties..."
    $v2FailToml = $tomlContent.Replace('version = "1.2.3"', 'version = "1.2.4"')
    $v2FailToml = $v2FailToml.Replace('arguments = "--from-desktop"', 'arguments = "--v2-should-rollback"')
    $v2FailToml = $v2FailToml.Replace('description = "Launch Unbound E2E Desktop"', 'description = "V2 Rollback Probe"')
    $v2FailToml = $v2FailToml.Replace('icon_index = 1', 'icon_index = 3')
    $v2FailToml = $v2FailToml + @"

[[hooks.post_install]]
program = "cmd.exe"
args = ["/C", "exit", "1"]
ignore_failure = false
"@
    [System.IO.File]::WriteAllText($manifestV2FailPath, $v2FailToml, [System.Text.UTF8Encoding]::new($false))
    Assert-ExitCode (Invoke-ProcessExact -FilePath $resolvedCli -Arguments @('pack', '--manifest', $manifestV2FailPath, '--source', $payloadDir, '--stub', $resolvedStub, '--output', $setupV2FailExe, '--level', '1')) 0 'cli pack v2 fail'

    $upgRollback = Invoke-ProcessExact -FilePath $setupV2FailExe -Arguments @('--silent', '--upgrade', '--scope', 'user', '--dir', $installDir, '--desktop-shortcut', '--start-menu-shortcut')
    Assert-True ($upgRollback.ExitCode -ne 0) "Expected v2 upgrade with failing post_install hook to fail, got exit code 0"
    Assert-ShortcutMatches `
        -LnkPath $desktopShortcut `
        -ExpectedTarget $installedExe `
        -ExpectedWorkingDir $installDir `
        -ExpectedArguments '--from-desktop' `
        -ExpectedIconPath $installedExe `
        -ExpectedIconIndex 1 `
        -ExpectedDescription 'Launch Unbound E2E Desktop' `
        -ExpectedAumid $appId `
        -Label 'Desktop shortcut restored after failed upgrade rollback'
    Write-Host '  OK: failed upgrade rolled back .lnk properties to v1 cleanly'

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

    # 将桌面快捷方式设为只读，验证卸载路径自动清除只读位并彻底删净。
    Set-FileReadOnly -Path $desktopShortcut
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

    # --- 阶段 H：PerMachine 公用桌面 / 公用开始菜单全属性断言与只读卸载零残留验证 ---
    if (Test-IsAdministrator) {
        Write-Host "[Step 8] PerMachine PublicDesktop & CommonPrograms shortcut E2E..."
        $machineAumid = "Unbound.E2E.Machine.$runId"
        $machineToml = @"
schema_version = 2

[app]
id = "$(ConvertTo-TomlString $machineAppId)"
name = "$(ConvertTo-TomlString $machineAppName)"
version = "1.0.0"
publisher = "Unbound E2E Suite"
description = "PerMachine shortcut E2E fixture"
executable = "e2e-app.exe"

[install]
scope = "per_machine"
default_scope = "per_machine"
allow_dir_change = true
allow_scope_change = false
register_uninstaller = true

[[components]]
id = "core"
name = "Core Application"
required = true
default_selected = true
size_bytes = 0
payload_prefix = ""

[[shortcuts]]
name = "$(ConvertTo-TomlString $machineDesktopName)"
target = "e2e-app.exe"
arguments = "--machine-desktop"
description = "PerMachine Public Desktop Shortcut"
icon = "e2e-app.exe"
icon_index = 1
working_dir = "{install_dir}"
app_user_model_id = "$(ConvertTo-TomlString $machineAumid)"
location = "desktop"
component = "core"
default_enabled = true
optional = true

[[shortcuts]]
name = "$(ConvertTo-TomlString $machineAppName)"
target = "e2e-app.exe"
arguments = "--machine-start"
description = "PerMachine Common Programs Shortcut"
icon = "e2e-app.exe"
icon_index = 0
working_dir = "{install_dir}"
location = "start_menu_program_folder"
component = "core"
default_enabled = true
optional = true
"@
        [System.IO.File]::WriteAllText($machineManifestPath, $machineToml, [System.Text.UTF8Encoding]::new($false))
        Assert-ExitCode (Invoke-ProcessExact -FilePath $resolvedCli -Arguments @('validate', $machineManifestPath)) 0 'cli validate machine'
        Assert-ExitCode (Invoke-ProcessExact -FilePath $resolvedCli -Arguments @('pack', '--manifest', $machineManifestPath, '--source', $payloadDir, '--stub', $resolvedStub, '--output', $machineSetupExe, '--level', '1')) 0 'cli pack machine'

        Assert-ExitCode (Invoke-ProcessExact -FilePath $machineSetupExe -Arguments @('--silent', '--scope', 'machine', '--dir', $machineInstallDir)) 0 'silent machine install'
        $machineExe = Join-Path $machineInstallDir 'e2e-app.exe'
        $machineUninstaller = Join-Path $machineInstallDir 'uninstall.exe'
        Assert-True (Test-Path -LiteralPath $machineArpKeyPath) "HKLM ARP key missing: $machineArpKeyPath"

        Assert-ShortcutMatches `
            -LnkPath $machineDesktopShortcut `
            -ExpectedTarget $machineExe `
            -ExpectedWorkingDir $machineInstallDir `
            -ExpectedArguments '--machine-desktop' `
            -ExpectedIconPath $machineExe `
            -ExpectedIconIndex 1 `
            -ExpectedDescription 'PerMachine Public Desktop Shortcut' `
            -ExpectedAumid $machineAumid `
            -Label 'PerMachine PublicDesktop'
        Assert-ShortcutMatches `
            -LnkPath $machineStartMenuShortcut `
            -ExpectedTarget $machineExe `
            -ExpectedWorkingDir $machineInstallDir `
            -ExpectedArguments '--machine-start' `
            -ExpectedIconPath $machineExe `
            -ExpectedIconIndex 0 `
            -ExpectedDescription 'PerMachine Common Programs Shortcut' `
            -ExpectedAumid $machineAppId `
            -Label 'PerMachine CommonPrograms'

        Set-FileReadOnly -Path $machineDesktopShortcut
        Assert-ExitCode (Invoke-ProcessExact -FilePath $machineUninstaller -Arguments @('--silent', '--remove-data')) 0 'silent machine uninstall'
        Assert-True (-not (Test-Path -LiteralPath $machineDesktopShortcut)) 'PerMachine PublicDesktop shortcut should be deleted on uninstall'
        Assert-True (-not (Test-Path -LiteralPath $machineStartMenuShortcut)) 'PerMachine CommonPrograms shortcut should be deleted on uninstall'
        Assert-True (-not (Test-Path -LiteralPath $machineStartMenuFolder)) 'PerMachine CommonPrograms folder should be pruned on uninstall'
        Assert-True (-not (Test-Path -LiteralPath $machineArpKeyPath)) 'HKLM ARP key should be deleted on uninstall'
        Assert-True (-not (Test-Path -LiteralPath $machineInstallDir)) 'PerMachine install dir should be removed on uninstall'
        Write-Host '  OK: PerMachine PublicDesktop & CommonPrograms E2E verified'
    } else {
        Write-Host '[Step 8] Skipped PerMachine PublicDesktop E2E (process is not elevated)'
    }

    $stopwatch.Stop()
    Write-Host "=== ALL WINDOWS E2E CHECKS PASSED in $([math]::Round($stopwatch.Elapsed.TotalSeconds, 2))s ==="
}
finally {
    if ($null -ne $lockedStream) {
        try { $lockedStream.Dispose() } catch {}
    }
    Remove-TestPendingFileRenameEntries -RunToken $runId
    foreach ($path in @($desktopShortcut, $startMenuFolder, $machineDesktopShortcut, $machineStartMenuFolder, $tempRoot)) {
        if (-not [string]::IsNullOrWhiteSpace($path) -and (Test-Path -LiteralPath $path)) {
            try {
                if ((Get-Item -LiteralPath $path -Force) -is [System.IO.FileInfo]) {
                    [System.IO.File]::SetAttributes($path, [System.IO.FileAttributes]::Normal)
                }
            } catch {}
            Remove-Item -LiteralPath $path -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
    foreach ($regPath in @($arpKeyPath, $customRegRoot, $machineArpKeyPath)) {
        if (Test-Path -LiteralPath $regPath) {
            Remove-Item -LiteralPath $regPath -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
    Write-Host "[cleanup] Zero-leftover teardown complete for $runId"
}
