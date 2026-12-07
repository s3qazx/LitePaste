$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true') { throw '正式打包脚本仅在 GitHub Actions 中执行' }

$label = if ($env:GITHUB_REF_TYPE -eq 'tag') { $env:GITHUB_REF_NAME } else { $env:GITHUB_SHA.Substring(0, 7) }
$cargoVersion = (Select-String -Path Cargo.toml -Pattern '^version = "([^"]+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
$name = "LitePaste-$label-windows-x64"
$setupBase = "$name-setup"
$stage = Join-Path 'target/package' $name
$dist = 'target/dist'
if (Test-Path -LiteralPath $stage) { Remove-Item -LiteralPath $stage -Recurse -Force }
New-Item -ItemType Directory -Path $stage, $dist -Force | Out-Null
$exe = "target/$env:BUILD_TARGET/release/litepaste.exe"
Copy-Item -LiteralPath $exe -Destination "$stage/litepaste.exe"
Copy-Item -LiteralPath README.md, CHANGELOG.md -Destination $stage
Copy-Item -LiteralPath docs -Destination "$stage/docs" -Recurse
$ocrBundle = 'target/ocr-assets/ocr'
$ocrManifestPath = 'target/ocr-assets/ocr-manifest.json'
if (-not (Test-Path -LiteralPath $ocrBundle) -or -not (Test-Path -LiteralPath $ocrManifestPath)) {
    throw '缺少校验后的 OCR 随包资产，请先运行 ./.github/scripts/fetch-ocr-assets.ps1'
}
Copy-Item -LiteralPath $ocrBundle -Destination "$stage/ocr" -Recurse
$ocrManifest = Get-Content -LiteralPath $ocrManifestPath -Raw | ConvertFrom-Json
$info = [ordered]@{
    repository = $env:GITHUB_REPOSITORY
    commit = $env:GITHUB_SHA
    ref = $env:GITHUB_REF
    run_url = "$env:GITHUB_SERVER_URL/$env:GITHUB_REPOSITORY/actions/runs/$env:GITHUB_RUN_ID"
    target = $env:BUILD_TARGET
    rustflags = $env:RUSTFLAGS
    rustc = (rustc --version)
    built_at_utc = [DateTime]::UtcNow.ToString('o')
    version = $cargoVersion
    exe_sha256 = (Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash.ToLowerInvariant()
    artifacts = @("$name.zip", "$setupBase.exe")
    ocr_bundle = $ocrManifest
    checks = @('clippy-all-targets-deny-warnings', 'unit-tests', 'desktop-tests-150-percent', 'release-build', 'runtime-20-cycles', 'ocr-worker-smoke', 'inno-setup-installer')
}
$info | ConvertTo-Json -Depth 8 | Set-Content "$stage/BUILD-INFO.json" -Encoding utf8NoBOM
Copy-Item -LiteralPath "$stage/BUILD-INFO.json" -Destination $dist

# 1. 便携压缩包
$zip = "$dist/$name.zip"
Compress-Archive -LiteralPath $stage -DestinationPath $zip -Force
$zipHash = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash.ToLowerInvariant()

# 2. Inno Setup 6 安装器（覆盖升级 & 无 UAC 单用户安装）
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
& $iscc `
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
$setupHash = (Get-FileHash -LiteralPath $setupExe -Algorithm SHA256).Hash.ToLowerInvariant()

@(
    "$zipHash  $name.zip"
    "$setupHash  $setupBase.exe"
) | Set-Content "$dist/SHA256SUMS.txt" -Encoding ascii

"## Cloud package`n`n- Commit: $env:GITHUB_SHA`n- Portable ZIP: $name.zip (SHA-256: $zipHash)`n- Installer EXE: $setupBase.exe (SHA-256: $setupHash)`n- Verification logs and screenshots are uploaded separately." >> $env:GITHUB_STEP_SUMMARY
