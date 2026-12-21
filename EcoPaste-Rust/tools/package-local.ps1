# PowerShell 7。保留现有打包目录，避免覆盖其中可能存在的便携数据库。
param(
    [string]$Exe = 'target/production/release/litepaste.exe',
    [string]$Assets = 'target/ocr-assets'
)
$ErrorActionPreference = 'Stop'
Push-Location (Join-Path $PSScriptRoot '..')
try {
    $version = (Select-String -Path Cargo.toml -Pattern '^version = "([^"]+)"').Matches[0].Groups[1].Value
    $name = "LitePaste-v$version-windows-x64"
    $stage = Join-Path 'dist' $name
    $zip = "$stage.zip"
    if ((Test-Path -LiteralPath $stage) -or (Test-Path -LiteralPath $zip)) {
        throw '已有输出，先将先前的便携包移到独立目录。'
    }
    $exeFile = Get-Item -LiteralPath $Exe
    if ($exeFile.VersionInfo.ProductVersion -ne $version) { throw "版本不一致，请先编译 $version" }
    $manifest = Get-Content -Raw -LiteralPath (Join-Path $Assets 'ocr-manifest.json') | ConvertFrom-Json
    $pins = Get-Content -Raw -LiteralPath .github/scripts/fetch-ocr-assets.ps1
    $paths = @(
        'ocr/onnxruntime.dll',
        'ocr/models/ppocr-v5-mobile/ch_PP-OCRv5_det_mobile.onnx',
        'ocr/models/ppocr-v5-mobile/ch_PP-OCRv5_rec_mobile.onnx',
        'ocr/models/ppocr-v5-mobile/ch_ppocr_mobile_v2.0_cls_mobile.onnx',
        'ocr/models/ppocr-v5-mobile/ppocrv5_dict.txt'
    )
    if ($manifest.files.Count -ne $paths.Count) { throw 'OCR 清单数量不符' }
    foreach ($file in $manifest.files) {
        $path = $file.path
        if ($path -notin $paths -or $file.sha256 -notmatch '^[0-9a-f]{64}$' -or
            -not $pins.Contains($file.sha256) -or -not $pins.Contains($file.source)) {
            throw "未知的 OCR 资产 $path"
        }
        $source = Get-Item -LiteralPath (Join-Path $Assets $path)
        if ($source.Length -ne $file.size -or (Get-FileHash -LiteralPath $source.FullName).Hash -ne $file.sha256) {
            throw "OCR 文件校验失败 $path"
        }
    }
    if (($manifest.files.path | Sort-Object -Unique).Count -ne $paths.Count) { throw 'OCR 清单含重复文件' }
    New-Item -ItemType Directory -Path "$stage/docs","$stage/ocr/models/ppocr-v5-mobile" -Force | Out-Null
    Copy-Item -LiteralPath $exeFile.FullName -Destination "$stage/litepaste.exe"
    Copy-Item -LiteralPath README.md,CHANGELOG.md -Destination $stage
    Copy-Item -LiteralPath docs/PRIVACY.md,docs/THIRD-PARTY-NOTICES.txt -Destination "$stage/docs"
    Copy-Item -LiteralPath LICENSE -Destination "$stage/docs/LICENSE.txt"
    foreach ($path in $paths) {
        Copy-Item -LiteralPath (Join-Path $Assets $path) -Destination (Join-Path $stage $path)
    }
    [ordered]@{
        version = $version
        ui = 'iced'
        build = 'local'
        code_signed = $false
        built_at_utc = [DateTime]::UtcNow.ToString('o')
        exe_sha256 = (Get-FileHash -LiteralPath "$stage/litepaste.exe").Hash.ToLowerInvariant()
        ocr_bundle = $manifest
    } | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath "$stage/BUILD-INFO.json" -Encoding utf8NoBOM
    [IO.Compression.ZipFile]::CreateFromDirectory((Resolve-Path -LiteralPath $stage).Path,
        (Join-Path $PWD $zip), [IO.Compression.CompressionLevel]::Optimal, $true)
    $archive = [IO.Compression.ZipFile]::OpenRead((Resolve-Path -LiteralPath $zip).Path)
    try {
        if ($archive.Entries.Count -ne 12) { throw 'ZIP 文件数量异常' }
        foreach ($entry in $archive.Entries) {
            $stream = $entry.Open()
            try {
                $sum = (Get-FileHash -InputStream $stream).Hash
                $fromDisk = (Get-FileHash -LiteralPath (Join-Path 'dist' $entry.FullName)).Hash
                if ($sum -ne $fromDisk) { throw "ZIP 校验失败 $($entry.FullName)" }
            } finally { $stream.Dispose() }
        }
    } finally { $archive.Dispose() }
    $hash = (Get-FileHash -LiteralPath $zip).Hash.ToLowerInvariant()
    "$hash  $name.zip" | Set-Content -LiteralPath "dist/$name.sha256" -Encoding ascii
    Write-Output "$zip  $hash"
} finally {
    Pop-Location
}
