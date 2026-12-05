param([Parameter(Mandatory = $true)][string]$Exe)
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true') { throw '此脚本写测试剪贴板，仅在临时 GitHub Actions runner 中运行' }

Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class SmokeNative {
    [DllImport("user32.dll")] public static extern uint GetGuiResources(IntPtr process, uint flags);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindowW(string cls, string title);
    [DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr hwnd, uint msg, IntPtr wp, IntPtr lp);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
}
'@

$path = (Resolve-Path -LiteralPath $Exe).Path
$process = Start-Process -FilePath $path -ArgumentList '--hidden' -WindowStyle Hidden -PassThru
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

try {
    Start-Sleep -Seconds 2
    if ($process.HasExited) { throw '冷启动失败' }
    $hostWindow = [SmokeNative]::FindWindowW('LitePasteHiddenHostClass', 'LitePasteHost')
    [uint32]$ownerId = 0
    [void][SmokeNative]::GetWindowThreadProcessId($hostWindow, [ref]$ownerId)
    if ($hostWindow -eq [IntPtr]::Zero -or $ownerId -ne $process.Id) { throw '宿主窗口不属于本次进程' }
    $samples.Add((Read-Sample 'ColdHidden'))
    foreach ($cycle in 1..20) {
        Set-Clipboard -Value ("LitePaste CI entry $cycle " + ('检索填充_' * 20) + " TARGET_$cycle")
        Start-Sleep -Milliseconds 90
        $wake = Start-Process -FilePath $path -WindowStyle Hidden -PassThru
        if (-not $wake.WaitForExit(5000)) { throw '单实例唤醒超时' }
        if ($wake.ExitCode -ne 0) { throw "唤醒进程退出码：$($wake.ExitCode)" }
        Start-Sleep -Milliseconds 80
        if ($cycle % 5 -eq 0) { $samples.Add((Read-Sample "Cycle$cycle")) }
    }
    Start-Sleep -Seconds 1
    $samples.Add((Read-Sample 'Settled'))
    $watch = [Diagnostics.Stopwatch]::StartNew()
    if (-not [SmokeNative]::PostMessageW($hostWindow, 0x0111, [IntPtr]2006, [IntPtr]::Zero)) { throw '退出消息投递失败' }
    $clean = $process.WaitForExit(1500)
    $watch.Stop()
    $result = [ordered]@{
        Samples = $samples
        CleanGracefulExit = $clean
        ExitMilliseconds = $watch.ElapsedMilliseconds
        ExitCode = $(if ($clean) { $process.ExitCode } else { $null })
    }
    $result | ConvertTo-Json -Depth 5 | Set-Content target/ci-logs/runtime-metrics.json -Encoding utf8NoBOM
    $samples | Format-Table -AutoSize
    "CleanGracefulExit=$clean; ExitMilliseconds=$($watch.ElapsedMilliseconds)"
    if (-not $clean -or $process.ExitCode -ne 0) { throw '进程未在 1.5 秒内正常退出' }
    $warm = $samples[1]
    $last = $samples[$samples.Count - 1]
    if ($last.PrivateBytes -ge 35MB) {
        throw "静息 PrivateBytes 超限：$($last.PrivateBytes) bytes，要求 < 35MB"
    }
    if ($last.PeakWorkingSetBytes -ge 75MB) {
        throw "峰值 WorkingSet 超限：$($last.PeakWorkingSetBytes) bytes，要求 < 75MB"
    }
    if ($last.GDI_Objects -gt $warm.GDI_Objects + 2 -or $last.USER_Objects -gt $warm.USER_Objects + 2) {
        throw '预热后 GDI / USER 对象持续增加，请检查 runtime-metrics.json'
    }
    "## Runtime smoke`n`n20 cycles passed. Graceful exit: $($watch.ElapsedMilliseconds) ms. See runtime-metrics.json for sampled counters." >> $env:GITHUB_STEP_SUMMARY
} finally {
    if (-not $process.HasExited) { Stop-Process -Id $process.Id -Force }
}
