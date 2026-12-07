$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true') { throw '正式打包脚本仅在 GitHub Actions 中执行' }

$label = if ($env:GITHUB_REF_TYPE -eq 'tag') { $env:GITHUB_REF_NAME } else { $env:GITHUB_SHA.Substring(0, 7) }
$name = "LitePaste-$label-windows-x64"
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
    exe_sha256 = (Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash.ToLowerInvariant()
    ocr_bundle = $ocrManifest
    checks = @('clippy-all-targets-deny-warnings', 'unit-tests', 'desktop-tests-150-percent', 'release-build', 'runtime-20-cycles')
}
$info | ConvertTo-Json -Depth 8 | Set-Content "$stage/BUILD-INFO.json" -Encoding utf8NoBOM
Copy-Item -LiteralPath "$stage/BUILD-INFO.json" -Destination $dist
$zip = "$dist/$name.zip"
Compress-Archive -LiteralPath $stage -DestinationPath $zip -Force
$hash = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash.ToLowerInvariant()
"$hash  $name.zip" | Set-Content "$dist/SHA256SUMS.txt" -Encoding ascii
"## Cloud package`n`n- Commit: $env:GITHUB_SHA`n- ZIP: $name.zip`n- SHA-256: $hash`n- Verification logs and screenshots are uploaded separately." >> $env:GITHUB_STEP_SUMMARY
