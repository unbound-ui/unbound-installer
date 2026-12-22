#Requires -Version 5.1
<#
.SYNOPSIS
    针对 unbound-installer 的 Windows 实况窗口精准采图驱动。
    通过 `--visual-scene` 零副作用预览全部向导界面，等待真实顶层 HWND 渲染就绪并置顶后，
    精准按窗口矩形截取（绝不截取双屏桌面或 Runner 控制台），并校验像素非纯色后输出 PNG 与 capture-report.json。
#>
[CmdletBinding()]
param(
    [string]$AppBin = $env:VISUAL_APP_BIN,
    [string]$OutputDir = $env:VISUAL_OUTPUT_DIR,
    [string]$BoardId = $env:VISUAL_BOARD_ID,
    [string]$BoardName = $env:VISUAL_BOARD_NAME,
    [string]$Lang = "zh-cn",
    [string]$ThemesCsv = $env:VISUAL_THEMES,
    [int]$WindowTimeoutMs = 35000,
    [int]$SettleMs = 2000
)

$ErrorActionPreference = "Stop"

if ([string]::IsNullOrWhiteSpace($AppBin) -or -not (Test-Path $AppBin)) {
    throw "VISUAL_APP_BIN is missing or does not exist: '$AppBin'"
}
if ([string]::IsNullOrWhiteSpace($OutputDir)) {
    $OutputDir = ".visual-capture-out"
}
New-Item -ItemType Directory -Force -Path $OutputDir | Out-Null

$ScenesByBoard = @{
    "installer-wizard"    = @("welcome", "maintenance", "license", "options")
    "installer-lifecycle" = @("uninstall-confirm", "installing", "complete", "error")
}

$Scenes = if ($ScenesByBoard.ContainsKey($BoardId)) {
    $ScenesByBoard[$BoardId]
} else {
    @("welcome", "maintenance", "license", "options", "uninstall-confirm", "installing", "complete", "error")
}

$Themes = @()
if (-not [string]::IsNullOrWhiteSpace($ThemesCsv)) {
    foreach ($part in ($ThemesCsv -split ",")) {
        $norm = $part.Trim().ToLowerInvariant()
        if ($norm -and ($Themes -notcontains $norm)) {
            $Themes += $norm
        }
    }
}
if ($Themes.Count -eq 0) {
    $Themes = @("light", "dark")
}

Add-Type -ReferencedAssemblies System.Drawing -TypeDefinition @"
using System;
using System.Collections.Generic;
using System.Drawing;
using System.Drawing.Imaging;
using System.Runtime.InteropServices;

public static class Win32WindowCapture {
    [StructLayout(LayoutKind.Sequential)]
    public struct RECT {
        public int Left;
        public int Top;
        public int Right;
        public int Bottom;
    }

    private delegate bool EnumWindowsProc(IntPtr hWnd, IntPtr lParam);

    [DllImport("user32.dll")]
    private static extern bool EnumWindows(EnumWindowsProc lpEnumFunc, IntPtr lParam);

    [DllImport("user32.dll")]
    private static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint lpdwProcessId);

    [DllImport("user32.dll")]
    private static extern bool IsWindowVisible(IntPtr hWnd);

    [DllImport("user32.dll")]
    private static extern bool GetWindowRect(IntPtr hWnd, out RECT lpRect);

    [DllImport("dwmapi.dll")]
    private static extern int DwmGetWindowAttribute(IntPtr hwnd, int dwAttribute, out RECT pvAttribute, int cbAttribute);

    [DllImport("user32.dll")]
    private static extern bool ShowWindow(IntPtr hWnd, int nCmdShow);

    [DllImport("user32.dll")]
    private static extern bool SetForegroundWindow(IntPtr hWnd);

    [DllImport("user32.dll")]
    private static extern bool SetWindowPos(IntPtr hWnd, IntPtr hWndInsertAfter, int X, int Y, int cx, int cy, uint uFlags);

    [DllImport("user32.dll")]
    private static extern bool PrintWindow(IntPtr hwnd, IntPtr hdcBlt, uint nFlags);

    private static readonly IntPtr HWND_TOPMOST = new IntPtr(-1);
    private const int SW_RESTORE = 9;
    private const uint SWP_NOMOVE = 0x0002;
    private const uint SWP_NOSIZE = 0x0001;
    private const uint SWP_SHOWWINDOW = 0x0040;
    private const int DWMWA_EXTENDED_FRAME_BOUNDS = 9;
    private const uint PW_RENDERFULLCONTENT = 0x00000002;

    public static IntPtr FindMainWindow(int pid) {
        IntPtr found = IntPtr.Zero;
        EnumWindows((hWnd, lParam) => {
            uint wPid;
            GetWindowThreadProcessId(hWnd, out wPid);
            if ((int)wPid != pid) return true;
            if (!IsWindowVisible(hWnd)) return true;
            RECT r;
            if (!GetWindowRect(hWnd, out r)) return true;
            int w = r.Right - r.Left;
            int h = r.Bottom - r.Top;
            if (w >= 500 && h >= 350) {
                found = hWnd;
                return false;
            }
            return true;
        }, IntPtr.Zero);
        return found;
    }

    public static void BringToFront(IntPtr hWnd) {
        ShowWindow(hWnd, SW_RESTORE);
        SetWindowPos(hWnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW);
        SetForegroundWindow(hWnd);
    }

    private static RECT GetBounds(IntPtr hWnd) {
        RECT r;
        int hr = DwmGetWindowAttribute(hWnd, DWMWA_EXTENDED_FRAME_BOUNDS, out r, Marshal.SizeOf(typeof(RECT)));
        if (hr == 0 && (r.Right - r.Left) >= 400 && (r.Bottom - r.Top) >= 300) {
            return r;
        }
        GetWindowRect(hWnd, out r);
        return r;
    }

    private static bool HasRichContent(Bitmap bmp) {
        var distinct = new HashSet<int>();
        int stepX = Math.Max(1, bmp.Width / 24);
        int stepY = Math.Max(1, bmp.Height / 24);
        for (int y = stepY; y < bmp.Height - stepY; y += stepY) {
            for (int x = stepX; x < bmp.Width - stepX; x += stepX) {
                Color c = bmp.GetPixel(x, y);
                int q = ((c.R >> 3) << 10) | ((c.G >> 3) << 5) | (c.B >> 3);
                distinct.Add(q);
                if (distinct.Count >= 3) return true;
            }
        }
        return distinct.Count >= 3;
    }

    public static bool CaptureWindowToPng(IntPtr hWnd, string outPath) {
        RECT r = GetBounds(hWnd);
        int w = r.Right - r.Left;
        int h = r.Bottom - r.Top;
        if (w <= 0 || h <= 0) return false;

        // 优先使用 PrintWindow(PW_RENDERFULLCONTENT) 避免任何外部窗口遮挡；若软光栅返回纯色则回退至窗口矩形 CopyFromScreen。
        using (var bmp = new Bitmap(w, h, PixelFormat.Format32bppArgb)) {
            bool ok = false;
            using (var g = Graphics.FromImage(bmp)) {
                IntPtr hdc = g.GetHdc();
                try {
                    ok = PrintWindow(hWnd, hdc, PW_RENDERFULLCONTENT);
                } finally {
                    g.ReleaseHdc(hdc);
                }
            }
            if (ok && HasRichContent(bmp)) {
                bmp.Save(outPath, ImageFormat.Png);
                return true;
            }
        }

        using (var bmp = new Bitmap(w, h, PixelFormat.Format32bppArgb)) {
            using (var g = Graphics.FromImage(bmp)) {
                g.CopyFromScreen(r.Left, r.Top, 0, 0, new Size(w, h), CopyPixelOperation.SourceCopy);
            }
            bool rich = HasRichContent(bmp);
            bmp.Save(outPath, ImageFormat.Png);
            return rich;
        }
    }
}
"@

$Issues = [System.Collections.Generic.List[string]]::new()
$Media = [System.Collections.Generic.List[object]]::new()
$Steps = [System.Collections.Generic.List[object]]::new()

foreach ($scene in $Scenes) {
  foreach ($theme in $Themes) {
    $stepName = "${scene}_${theme}"
    $outPath = Join-Path $OutputDir "$stepName.png"
    $stdoutLog = Join-Path $OutputDir "app-${scene}-${theme}.stdout.log"
    $stderrLog = Join-Path $OutputDir "app-${scene}-${theme}.stderr.log"
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    $proc = $null
    $stepStatus = "ok"
    $stepError = $null

    try {
        $psi = [System.Diagnostics.ProcessStartInfo]::new()
        $psi.FileName = $AppBin
        $psi.WorkingDirectory = (Split-Path -Parent $AppBin)
        $psi.Arguments = "--visual-scene $scene --visual-lang $Lang --visual-theme $theme"
        $psi.UseShellExecute = $false
        $psi.RedirectStandardOutput = $true
        $psi.RedirectStandardError = $true
        $psi.EnvironmentVariables["RUST_LOG"] = "info"
        $psi.EnvironmentVariables["RUST_BACKTRACE"] = "1"
        $psi.EnvironmentVariables["UNBOUND_THEME"] = $theme

        $proc = [System.Diagnostics.Process]::Start($psi)
        $stdoutTask = $proc.StandardOutput.ReadToEndAsync()
        $stderrTask = $proc.StandardError.ReadToEndAsync()

        $hwnd = [IntPtr]::Zero
        $deadline = [DateTime]::UtcNow.AddMilliseconds($WindowTimeoutMs)
        while ([DateTime]::UtcNow -lt $deadline) {
            if ($proc.HasExited) {
                throw "installer process exited early with code $($proc.ExitCode)"
            }
            $hwnd = [Win32WindowCapture]::FindMainWindow($proc.Id)
            if ($hwnd -ne [IntPtr]::Zero) {
                break
            }
            Start-Sleep -Milliseconds 250
        }

        if ($hwnd -eq [IntPtr]::Zero) {
            throw "timed out after ${WindowTimeoutMs}ms waiting for visible installer window"
        }

        [Win32WindowCapture]::BringToFront($hwnd)
        Start-Sleep -Milliseconds $SettleMs

        $capturedRich = $false
        for ($attempt = 1; $attempt -le 6; $attempt++) {
            if ($proc.HasExited) {
                throw "installer process exited during capture (code=$($proc.ExitCode))"
            }
            [Win32WindowCapture]::BringToFront($hwnd)
            $capturedRich = [Win32WindowCapture]::CaptureWindowToPng($hwnd, $outPath)
            if ($capturedRich) {
                break
            }
            Start-Sleep -Milliseconds 1500
        }

        if (-not (Test-Path $outPath)) {
            throw "screenshot output file was not written: $outPath"
        }
        if (-not $capturedRich) {
            $Issues.Add("uniform-frame-warning:$stepName")
        }

        $fi = Get-Item $outPath
        $Media.Add([ordered]@{
            kind       = "image"
            name       = $stepName
            file       = $fi.Name
            size_bytes = [int64]$fi.Length
        })
        Write-Host "[capture] captured $stepName ($($fi.Length) bytes, rich=$capturedRich) in $($sw.ElapsedMilliseconds)ms"
    }
    catch {
        $stepStatus = "error"
        $stepError = $_.Exception.Message
        $Issues.Add("step-failed:${stepName}:$stepError")
        Write-Warning "[capture] failed ${stepName}: $stepError"
    }
    finally {
        if ($null -ne $proc) {
            try {
                if (-not $proc.HasExited) {
                    $proc.Kill()
                    $proc.WaitForExit(5000) | Out-Null
                }
            } catch {}
            try {
                if ($null -ne $stdoutTask -and $stdoutTask.Wait(2000)) {
                    [System.IO.File]::WriteAllText($stdoutLog, $stdoutTask.Result)
                }
                if ($null -ne $stderrTask -and $stderrTask.Wait(2000)) {
                    [System.IO.File]::WriteAllText($stderrLog, $stderrTask.Result)
                }
            } catch {}
            $proc.Dispose()
        }
        Start-Sleep -Milliseconds 300
    }

    $Steps.Add([ordered]@{
        kind        = "state"
        name        = $stepName
        status      = $stepStatus
        error       = $stepError
        duration_ms = [int64]$sw.ElapsedMilliseconds
        actions     = @()
    })
  }
}

$Report = [ordered]@{
    schema_version  = 1
    platform        = "windows"
    board_id        = if ($BoardId) { $BoardId } else { "default" }
    board_name      = if ($BoardName) { $BoardName } else { $BoardId }
    app_bin         = $AppBin
    control_backend = "win32-window-capture"
    dry_run         = $false
    status          = if ($Issues.Count -gt 0) { "warning" } else { "ok" }
    issues          = $Issues
    media           = $Media
    steps           = $Steps
    generated_at    = (Get-Date).ToUniversalTime().ToString("o")
}

$Utf8NoBom = [System.Text.UTF8Encoding]::new($false)
$ReportPath = Join-Path $OutputDir "capture-report.json"
[System.IO.File]::WriteAllText($ReportPath, ($Report | ConvertTo-Json -Depth 6), $Utf8NoBom)

if ($Issues.Count -gt 0) {
    $HealthPath = Join-Path $OutputDir "driver-health.json"
    $HealthJson = [ordered]@{
        issues = $Issues
        source = "capture-installer-visuals"
    } | ConvertTo-Json -Depth 4
    [System.IO.File]::WriteAllText($HealthPath, $HealthJson, $Utf8NoBom)
}

if ($Media.Count -eq 0) {
    throw "No screenshots were captured."
}
