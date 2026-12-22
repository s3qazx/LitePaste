param([Parameter(Mandatory = $true)][string]$Exe)
$ErrorActionPreference = 'Stop'
$project = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '../..')).Path
$source = (Resolve-Path -LiteralPath $Exe).Path
if ($env:GITHUB_ACTIONS -ne 'true' -or $env:LITEPASTE_RUNNER -ne 'github-hosted') {
    # 本地仅验证诊断短路和离线推理，不启动托盘、窗口或剪贴板监听。
    & python (Join-Path $project 'tools/verify_bundle.py') --exe $source --assets (Join-Path $project 'target/ocr-assets')
    if ($LASTEXITCODE -ne 0) { throw "CLI 诊断或离线 OCR 验证失败，退出码 $LASTEXITCODE" }
    return
}

Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class SmokeNative {
    [DllImport("user32.dll")] public static extern uint GetGuiResources(IntPtr process, uint flags);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindowW(string cls, string title);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hwnd);
    public static IntPtr FindOwnedWindow(string cls, string title, uint expected) {
        IntPtr hwnd = FindWindowW(String.IsNullOrEmpty(cls) ? null : cls, title);
        uint owner;
        GetWindowThreadProcessId(hwnd, out owner);
        return owner == expected ? hwnd : IntPtr.Zero;
    }
    [DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr hwnd, uint msg, IntPtr wp, IntPtr lp);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
}
'@

# 只有 GitHub 托管的临时 runner 在此处运行剪贴板和三窗口测试。
$tag = 'CI-' + [guid]::NewGuid().ToString('N').Substring(0, 16)
$stage = Join-Path $project "target/validation/$tag"
New-Item -ItemType Directory -Path $stage | Out-Null
$path = Join-Path $stage 'litepaste.exe'
Copy-Item -LiteralPath $source -Destination $path
New-Item -ItemType File -Path (Join-Path $stage 'portable.txt') | Out-Null
$process = Start-Process -FilePath $path -ArgumentList "--hidden --instance-id $tag" -WorkingDirectory $stage -WindowStyle Hidden -PassThru
$samples = [System.Collections.Generic.List[object]]::new()
function Read-Sample([string]$Stage) {
    $process.Refresh()
    [PSCustomObject]@{
        Stage = $Stage
        WorkingSet_MB = [math]::Round($process.WorkingSet64 / 1MB, 2)
        PrivateBytes_MB = [math]::Round($process.PrivateMemorySize64 / 1MB, 2)
        PrivateBytes = $process.PrivateMemorySize64
        WorkingSetBytes = $process.WorkingSet64
        PeakWorkingSetBytes = $process.PeakWorkingSet64
        Handles = $process.HandleCount
        GDI_Objects = [SmokeNative]::GetGuiResources($process.Handle, 0)
        USER_Objects = [SmokeNative]::GetGuiResources($process.Handle, 1)
    }
}

function Wait-AppWindow {
    param(
        [string]$Title,
        [ValidateSet('Created', 'Visible', 'Hidden', 'Destroyed')][string]$State,
        [string]$ClassName = '',
        [int]$TimeoutSeconds = 12
    )
    $watch = [Diagnostics.Stopwatch]::StartNew()
    while ($watch.Elapsed.TotalSeconds -lt $TimeoutSeconds) {
        if ($process.HasExited) { throw "LitePaste 意外退出，退出码 $($process.ExitCode)" }
        $handle = [SmokeNative]::FindOwnedWindow($ClassName, $Title, $process.Id)
        $exists = $handle -ne [IntPtr]::Zero
        $visible = $exists -and [SmokeNative]::IsWindowVisible($handle)
        if (($State -eq 'Created' -and $exists) -or ($State -eq 'Visible' -and $visible) -or
            ($State -eq 'Hidden' -and -not $visible) -or ($State -eq 'Destroyed' -and -not $exists)) {
            return $handle
        }
        Start-Sleep -Milliseconds 40
    }
    throw "窗口状态超时：$Title / $State"
}

function Send-AppWindowMessage([IntPtr]$Handle, [uint32]$Message, [int]$Value = 0, [long]$Data = 0) {
    [uint32]$ownerId = 0
    [void][SmokeNative]::GetWindowThreadProcessId($Handle, [ref]$ownerId)
    if ($ownerId -ne $process.Id) { throw '目标窗口不属于本次测试实例' }
    if (-not [SmokeNative]::PostMessageW($Handle, $Message, [IntPtr]$Value, [IntPtr]$Data)) {
        throw "测试窗口消息投递失败：$Message"
    }
}

try {
    $hostWindow = Wait-AppWindow 'LitePasteHost' Created "LitePasteHiddenHostClass_$tag"
    Start-Sleep -Seconds 2
    [void](Wait-AppWindow 'LitePaste' Destroyed)
    $samples.Add((Read-Sample 'ColdHidden'))
    foreach ($cycle in 1..20) {
        Set-Clipboard -Value ("LitePaste CI entry $cycle " + ('检索填充_' * 20) + " TARGET_$cycle")
        Start-Sleep -Milliseconds 150
        $wake = Start-Process -FilePath $path -ArgumentList "--instance-id $tag" -WorkingDirectory $stage -WindowStyle Hidden -PassThru
        try {
            if (-not $wake.WaitForExit(5000)) { throw '单实例唤醒超时' }
            if ($wake.ExitCode -ne 0) { throw "唤醒进程退出码：$($wake.ExitCode)" }
        } finally {
            $wake.Dispose()
        }
        $panel = Wait-AppWindow 'LitePaste' Visible
        if ($cycle -eq 4) {
            # 只向已核验进程所属的浮窗投递 Space，不依赖 runner 前台进程或全局导航钩子。
            Send-AppWindowMessage $panel 0x0100 0x20 0x00390001
            Send-AppWindowMessage $panel 0x0101 0x20 0xC0390001
            $preview = Wait-AppWindow 'LitePaste 预览' Visible
            Send-AppWindowMessage $preview 0x0010
            [void](Wait-AppWindow 'LitePaste 预览' Destroyed)
            Send-AppWindowMessage $hostWindow 0x0111 2002
            $preferences = Wait-AppWindow 'LitePaste 偏好设置' Visible
            [void](Wait-AppWindow 'LitePaste' Hidden)
            Send-AppWindowMessage $preferences 0x0010
            [void](Wait-AppWindow 'LitePaste 偏好设置' Destroyed)
            $panel = [SmokeNative]::FindOwnedWindow('', 'LitePaste', $process.Id)
        }
        if ($panel -ne [IntPtr]::Zero -and [SmokeNative]::IsWindowVisible($panel)) {
            Send-AppWindowMessage $panel 0x0010
        }
        [void](Wait-AppWindow 'LitePaste' Hidden)
        if ($cycle % 5 -eq 0) { $samples.Add((Read-Sample "Cycle$cycle")) }
    }
    # 预热面板隐藏时仍可保留 HWND，等待 60 秒闲置回收后再测驻留内存。
    [void](Wait-AppWindow 'LitePaste' Destroyed -TimeoutSeconds 80)
    # 取闲置期的三次采样中位数，避免单次心跳或 runner 调度抖动影响门槛。
    $lastCycle = $samples[-1]
    $idleSamples = @(foreach ($n in 1..3) {
        Start-Sleep -Seconds 1
        Read-Sample "Settled$n"
    })
    $samples.AddRange([object[]]$idleSamples)
    $median = ($idleSamples | Sort-Object WorkingSetBytes)[1]
    $watch = [Diagnostics.Stopwatch]::StartNew()
    Send-AppWindowMessage $hostWindow 0x0111 2006
    $clean = $process.WaitForExit(5000)
    $watch.Stop()
    $result = [ordered]@{
        Samples = $samples
        Backend = $env:ICED_BACKEND
        ThreeWindowsVerified = $true
        IdleWorkingSetBytes = $median.WorkingSetBytes
        CleanGracefulExit = $clean
        ExitMilliseconds = $watch.ElapsedMilliseconds
        ExitCode = $(if ($clean) { $process.ExitCode } else { $null })
    }
    $result | ConvertTo-Json -Depth 5 | Set-Content target/ci-logs/runtime-metrics.json -Encoding utf8NoBOM
    $samples | Format-Table -AutoSize
    if (-not $clean -or $process.ExitCode -ne 0) { throw '进程未在 5 秒内正常退出' }
    if ($watch.ElapsedMilliseconds -gt 1500) { Write-Warning "进程退出耗时 $($watch.ElapsedMilliseconds) ms" }
    if ($result.IdleWorkingSetBytes -gt 28MB) {
        throw "窗口销毁后 Working Set 超过 28 MiB：$($result.IdleWorkingSetBytes) bytes"
    }
    $warm = $samples[1]
    if ($lastCycle.GDI_Objects -gt $warm.GDI_Objects + 2 -or $lastCycle.USER_Objects -gt $warm.USER_Objects + 2) {
        Write-Warning '预热后 GDI / USER 对象数量增加，请检查 runtime-metrics.json'
    }
    "## Runtime smoke" >> $env:GITHUB_STEP_SUMMARY
    "20 wake/hide cycles and all three windows passed. Median idle working set $($median.WorkingSet_MB) MiB. Exit $($watch.ElapsedMilliseconds) ms." >> $env:GITHUB_STEP_SUMMARY
} finally {
    if (-not $process.HasExited) { Stop-Process -Id $process.Id -Force }
    $process.Dispose()
}
