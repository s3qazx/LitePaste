$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true' -or $env:LITEPASTE_RUNNER -ne 'github-hosted') {
    throw '仅允许在 GitHub 托管的临时 runner 上执行安装器测试'
}
$setup = @(Get-ChildItem -Path 'target/dist/*-setup.exe' -File)
if ($setup.Count -ne 1) { throw '安装器数量异常' }
$dir = Join-Path $env:RUNNER_TEMP "LitePaste-$env:GITHUB_RUN_ID"
$binary = Join-Path $dir 'litepaste.exe'
$stage = @(Get-ChildItem -Path 'target/package/*/litepaste.exe' -File)
if ($stage.Count -ne 1 -or (Test-Path -LiteralPath $dir)) { throw '测试目录或源文件异常' }
$expected = (Get-FileHash -LiteralPath $stage[0].FullName).Hash
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class SmokeNative {
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindowW(string cls, string title);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
}
'@

$dataDir = Join-Path $env:LOCALAPPDATA 'LitePaste\LitePaste\data'
$sentinel = Join-Path $dataDir "installer-smoke-$env:GITHUB_RUN_ID.txt"
$sentinelContent = "preserve-$env:GITHUB_RUN_ID"
$diagOut = Join-Path $env:RUNNER_TEMP "LitePaste-diag-$env:GITHUB_RUN_ID.json"
$createdDataDir = -not (Test-Path -LiteralPath $dataDir)
$runningProc = $null

function Invoke-InstallerStep([string]$Exe, [string]$StageName, [string]$Options) {
    $log = Join-Path $PWD "target/ci-logs/installer-$StageName.log"
    $arguments = "/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /LOG=`"$log`" $Options"
    $proc = Start-Process -FilePath $Exe -ArgumentList $arguments -WindowStyle Hidden -PassThru -Wait
    if ($proc.ExitCode -ne 0) { throw "$StageName 退出码 $($proc.ExitCode)" }
}

try {
    New-Item -ItemType Directory -Path $dataDir -Force | Out-Null
    Set-Content -LiteralPath $sentinel -Value $sentinelContent -Encoding utf8NoBOM

    # 1. 干净安装并校验随包资产与安装后 --diagnose 可运行性
    Invoke-InstallerStep $setup[0].FullName 'install' "/DIR=`"$dir`" /NOLAUNCH=1 /TASKS=`"`""
    if ((Get-FileHash -LiteralPath $binary).Hash -ne $expected) { throw 'install 主程序哈希不符' }
    foreach ($rel in 'ocr\onnxruntime.dll', 'docs\LICENSE.txt', 'docs\PRIVACY.md', 'docs\THIRD-PARTY-NOTICES.txt', 'LICENSE.txt', 'BUILD-INFO.json') {
        $asset = Join-Path $dir $rel
        if (-not (Test-Path -LiteralPath $asset)) { throw "install 缺少必要文件：$rel" }
    }
    $diagArgs = "--diagnose --diagnose-out `"$diagOut`""
    $diagProc = Start-Process -FilePath $binary -WorkingDirectory $dir -ArgumentList $diagArgs -WindowStyle Hidden -PassThru -Wait
    if ($diagProc.ExitCode -ne 0 -or -not (Test-Path -LiteralPath $diagOut)) {
        throw "安装后 --diagnose 失败，退出码 $($diagProc.ExitCode)"
    }
    $diag = Get-Content -LiteralPath $diagOut -Raw | ConvertFrom-Json
    $build = Get-Content -LiteralPath (Join-Path $dir 'BUILD-INFO.json') -Raw | ConvertFrom-Json
    if ([string]::IsNullOrWhiteSpace($diag.version) -or $diag.version -ne $build.version -or
        $build.ui -ne 'iced' -or -not $diag.onnxruntime -or -not $diag.ppocr_v5_mobile) {
        throw "安装后 --diagnose 校验未通过：$($diag | ConvertTo-Json -Compress)"
    }

    # 2. 启动已安装实例后执行覆盖升级，实测 TryCloseRunningLitePaste 与用户数据保留
    $runningProc = Start-Process -FilePath $binary -WorkingDirectory $dir -ArgumentList '--hidden' -WindowStyle Hidden -PassThru
    $deadline = [DateTime]::UtcNow.AddSeconds(12)
    $hostReady = $false
    while ([DateTime]::UtcNow -lt $deadline) {
        if ($runningProc.HasExited) { throw "已安装实例启动失败，退出码 $($runningProc.ExitCode)" }
        $hwnd = [SmokeNative]::FindWindowW('LitePasteHiddenHostClass', 'LitePasteHost')
        if ($hwnd -ne [IntPtr]::Zero) {
            [uint32]$ownerId = 0
            [void][SmokeNative]::GetWindowThreadProcessId($hwnd, [ref]$ownerId)
            if ($ownerId -eq $runningProc.Id) {
                $hostReady = $true
                break
            }
        }
        Start-Sleep -Milliseconds 100
    }
    if (-not $hostReady) { throw '已安装实例未在 12 秒内创建宿主窗口' }

    Set-Content -LiteralPath (Join-Path $dir 'README.md') -Value 'upgrade-probe'
    Invoke-InstallerStep $setup[0].FullName 'upgrade' "/DIR=`"$dir`" /NOLAUNCH=1 /TASKS=`"`""
    if (-not $runningProc.WaitForExit(3000)) { throw '覆盖升级未正常关闭旧运行实例' }
    $runningProc.Dispose()
    $runningProc = $null
    if ((Get-FileHash -LiteralPath $binary).Hash -ne $expected) { throw 'upgrade 主程序哈希不符' }
    if ((Get-Content -LiteralPath (Join-Path $dir 'README.md') -Raw).Trim() -eq 'upgrade-probe') {
        throw '覆盖升级未更新文件'
    }
    if (-not (Test-Path -LiteralPath $sentinel) -or (Get-Content -LiteralPath $sentinel -Raw).Trim() -ne $sentinelContent) {
        throw '覆盖升级未保留用户数据哨兵文件'
    }

    # 3. 静默卸载并校验安装目录清理与用户数据保留
    $uninstall = Join-Path $dir 'unins000.exe'
    Invoke-InstallerStep $uninstall 'uninstall' ''
    if ((Test-Path -LiteralPath $binary) -or (Test-Path -LiteralPath $uninstall)) { throw '静默卸载不完整' }
    if (Test-Path -LiteralPath $dir) {
        $leftover = @(Get-ChildItem -LiteralPath $dir -Force -Recurse)
        if ($leftover.Count -gt 0) {
            $names = ($leftover | Select-Object -First 10 -ExpandProperty FullName) -join '; '
            throw "静默卸载后仍有残留文件：$names"
        }
    }
    if (-not (Test-Path -LiteralPath $sentinel) -or (Get-Content -LiteralPath $sentinel -Raw).Trim() -ne $sentinelContent) {
        throw '静默卸载误删了用户数据哨兵文件'
    }
} finally {
    if ($null -ne $runningProc) {
        if (-not $runningProc.HasExited) { Stop-Process -Id $runningProc.Id -Force }
        $runningProc.Dispose()
    }
    Remove-Item -LiteralPath $diagOut -Force -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath $sentinel -Force -ErrorAction SilentlyContinue
    if ($createdDataDir -and (Test-Path -LiteralPath $dataDir) -and @(Get-ChildItem -LiteralPath $dataDir -Force).Count -eq 0) {
        Remove-Item -LiteralPath $dataDir -Force -ErrorAction SilentlyContinue
    }
}
