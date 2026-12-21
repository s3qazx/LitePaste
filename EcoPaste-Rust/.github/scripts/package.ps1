$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true') { throw '正式打包脚本仅在 GitHub Actions 中执行' }

$label = if ($env:GITHUB_REF_TYPE -eq 'tag') { $env:GITHUB_REF_NAME } else { $env:GITHUB_SHA.Substring(0, 7) }
$cargoVersion = (Select-String -Path Cargo.toml -Pattern '^version = "([^"]+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
$name = "LitePaste-$label-windows-x64"
$setupBase = "$name-setup"
$stage = Join-Path 'target/package' $name
$dist = 'target/dist'
if (Test-Path -LiteralPath $stage) { throw '打包目录已存在，请使用干净的 CI 工作区' }
New-Item -ItemType Directory -Path $stage, $dist -Force | Out-Null

# 0. 商用许可证与隐私声明硬门禁校验
foreach ($requiredDoc in @('README.md', 'CHANGELOG.md', 'LICENSE', 'docs/PRIVACY.md', 'docs/THIRD-PARTY-NOTICES.txt')) {
    if (-not (Test-Path -LiteralPath $requiredDoc) -or (Get-Item -LiteralPath $requiredDoc).Length -lt 256) {
        throw "缺少必要的商用合规声明文件或内容为空：$requiredDoc"
    }
}

$exe = "target/$env:BUILD_TARGET/release/litepaste.exe"
Copy-Item -LiteralPath $exe -Destination "$stage/litepaste.exe"

# 可选商业代码签名钩子（配置 LITEPASTE_SIGNTOOL_CMD 时在计算哈希与封装前对主程序签名）
$codeSigned = $false
if (-not [string]::IsNullOrWhiteSpace($env:LITEPASTE_SIGNTOOL_CMD)) {
    Write-Host "Executing configured Authenticode signing command for litepaste.exe..."
    & "$PSScriptRoot/sign.ps1" -FilePath "$stage/litepaste.exe"
    $codeSigned = $true
}

# 顶层文件保持便携更新器白名单兼容，许可证随 docs 目录打包。
Copy-Item -LiteralPath README.md, CHANGELOG.md -Destination $stage
Copy-Item -LiteralPath docs -Destination "$stage/docs" -Recurse
Copy-Item -LiteralPath LICENSE -Destination "$stage/docs/LICENSE.txt" -Force

$ocrBundle = 'target/ocr-assets/ocr'
$ocrManifestPath = 'target/ocr-assets/ocr-manifest.json'
if (-not (Test-Path -LiteralPath $ocrBundle) -or -not (Test-Path -LiteralPath $ocrManifestPath)) {
    throw '缺少校验后的 OCR 随包资产，请先运行 ./.github/scripts/fetch-ocr-assets.ps1'
}
Copy-Item -LiteralPath $ocrBundle -Destination "$stage/ocr" -Recurse
$ocrManifest = Get-Content -LiteralPath $ocrManifestPath -Raw | ConvertFrom-Json
$targetRustflagsVar = 'CARGO_TARGET_' + ($env:BUILD_TARGET.ToUpperInvariant() -replace '-', '_') + '_RUSTFLAGS'
$effectiveRustflags = if (-not [string]::IsNullOrWhiteSpace($env:RUSTFLAGS)) {
    $env:RUSTFLAGS
} else {
    [Environment]::GetEnvironmentVariable($targetRustflagsVar)
}
$runtime = Get-Content -LiteralPath 'target/ci-logs/runtime-metrics.json' -Raw | ConvertFrom-Json
if (-not $runtime.CleanGracefulExit -or -not $runtime.ThreeWindowsVerified -or
    $runtime.IdleWorkingSetBytes -le 0 -or $runtime.IdleWorkingSetBytes -gt 28MB) {
    throw '运行时验收结果缺失或异常'
}
$info = [ordered]@{
    repository = $env:GITHUB_REPOSITORY
    commit = $env:GITHUB_SHA
    ref = $env:GITHUB_REF
    run_url = "$env:GITHUB_SERVER_URL/$env:GITHUB_REPOSITORY/actions/runs/$env:GITHUB_RUN_ID"
    target = $env:BUILD_TARGET
    rustflags = $effectiveRustflags
    rustc = (rustc --version)
    built_at_utc = [DateTime]::UtcNow.ToString('o')
    version = $cargoVersion
    ui = 'iced'
    windows = @('popup', 'preview', 'preferences')
    test_backend = $env:ICED_TEST_BACKEND
    idle_working_set_bytes = $runtime.IdleWorkingSetBytes
    authenticode_signed = $codeSigned
    exe_sha256 = (Get-FileHash -LiteralPath "$stage/litepaste.exe" -Algorithm SHA256).Hash.ToLowerInvariant()
    artifacts = @("$name.zip", "$setupBase.exe")
    compliance_docs = @('docs/LICENSE.txt', 'docs/PRIVACY.md', 'docs/THIRD-PARTY-NOTICES.txt')
    ocr_bundle = $ocrManifest
    checks = @(
        'clippy-all-targets-deny-warnings',
        'workspace-tests',
        'desktop-clipboard-shell-hooks',
        'iced-three-window-lifecycle',
        'working-set-idle-at-most-28-mib',
        'release-build',
        'runtime-20-cycles',
        'ocr-worker-smoke',
        'compliance-docs-present',
        'inno-setup-bilingual-installer'
    )
}
$info | ConvertTo-Json -Depth 8 | Set-Content "$stage/BUILD-INFO.json" -Encoding utf8NoBOM
Copy-Item -LiteralPath "$stage/BUILD-INFO.json" -Destination $dist

# 1. 便携压缩包
$zip = "$dist/$name.zip"
Compress-Archive -LiteralPath $stage -DestinationPath $zip -Force
$zipHash = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash.ToLowerInvariant()

# 2. Inno Setup 6 安装器（中英双语、覆盖升级 & 无 UAC 单用户安装 & 可选清理卸载）
$iscc = (Get-Command iscc -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Source -First 1)
if (-not $iscc) {
    foreach ($candidate in @(
        'C:\Program Files (x86)\Inno Setup 6\ISCC.exe',
        'C:\Program Files\Inno Setup 6\ISCC.exe'
    )) {
        if (Test-Path -LiteralPath $candidate) {
            $iscc = $candidate
            break
        }
    }
}
if (-not $iscc) {
    throw '未找到 Inno Setup 6 (ISCC.exe)，无法生成 Windows 安装器'
}
$stageAbs = (Resolve-Path -LiteralPath $stage).Path
$distAbs = (Resolve-Path -LiteralPath $dist).Path
$issAbs = (Resolve-Path -LiteralPath '.github/installer/LitePaste.iss').Path
$signArgs = @()
if ($codeSigned) {
    $tool = $env:LITEPASTE_SIGNTOOL_NAME
    if ($tool -notmatch '^[A-Za-z][A-Za-z0-9_]*$') { throw '无效的 Inno 签名工具名' }
    $wrapper = Join-Path $PSScriptRoot 'sign.ps1'
    $signArgs = @("/DSignToolName=$tool", ('/S{0}=pwsh.exe -NoProfile -ExecutionPolicy Bypass -File $q{1}$q -FilePath $f' -f $tool, $wrapper))
}
& $iscc @signArgs `
    "/DMyAppVersion=$cargoVersion" `
    "/DMyAppReleaseTag=$label" `
    "/DSourceDir=$stageAbs" `
    "/DOutputDir=$distAbs" `
    "/DOutputBaseFilename=$setupBase" `
    $issAbs
if ($LASTEXITCODE -ne 0) {
    throw "ISCC 编译安装器失败（退出码 $LASTEXITCODE）"
}
$setupExe = "$dist/$setupBase.exe"
if (-not (Test-Path -LiteralPath $setupExe)) {
    throw "未找到编译输出的安装器文件：$setupExe"
}
if ($codeSigned) {
    $sig = Get-AuthenticodeSignature -LiteralPath $setupExe
    if ($sig.Status -ne 'Valid') { throw "安装器签名校验未通过：$($sig.Status)" }
}
$setupHash = (Get-FileHash -LiteralPath $setupExe -Algorithm SHA256).Hash.ToLowerInvariant()

@(
    "$zipHash  $name.zip"
    "$setupHash  $setupBase.exe"
) | Set-Content "$dist/SHA256SUMS.txt" -Encoding ascii

"## Cloud package`n`n- Commit: $env:GITHUB_SHA`n- Signed: $codeSigned`n- Portable ZIP: $name.zip (SHA-256: $zipHash)`n- Installer EXE: $setupBase.exe (SHA-256: $setupHash)`n- Compliance docs verified and bundled.`n- Verification logs and screenshots are uploaded separately." >> $env:GITHUB_STEP_SUMMARY
