#requires -Version 7.0
# 只编译和检查本机产物，不运行安装器或接触便携版用户数据。
param(
    [string]$Exe = 'target/x86_64-pc-windows-msvc/release/litepaste.exe',
    [string]$Assets = 'target/ocr-assets',
    [ValidatePattern('^r[1-9][0-9]*$')][string]$Revision
)
$ErrorActionPreference = 'Stop'

function Get-PackageHash([string]$Path) {
    (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

$root = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
Push-Location -LiteralPath $root
try {
    $line = Select-String -LiteralPath Cargo.toml -Pattern '^version = "(\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.+-]+)?)"$' | Select-Object -First 1
    if (-not $line) { throw '无法从 Cargo.toml 读取应用版本' }
    $version = $line.Matches[0].Groups[1].Value
    $name = "LitePaste-v$version-windows-x64"
    $setupBase = "$name-setup"
    $dist = Join-Path $root 'dist'
    $outputRoot = $dist
    if ($Revision) { $dist = Join-Path $dist $Revision }
    $target = Join-Path $root 'target'
    foreach ($dir in $outputRoot, $dist, $target) {
        if ((Test-Path -LiteralPath $dir) -and
            ((Get-Item -LiteralPath $dir -Force).Attributes -band [IO.FileAttributes]::ReparsePoint)) {
            throw "打包目录不能是链接或重解析点 $dir"
        }
    }
    $outputs = @("$name.zip", "$setupBase.exe", "$name.sha256")
    foreach ($leaf in @($name) + $outputs) {
        if (Test-Path -LiteralPath (Join-Path $dist $leaf)) {
            throw "已有同名输出 $dist/$leaf，请先将旧包和便携数据移至独立目录。"
        }
    }

    $iscc = Get-Command -Name ISCC.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if (-not $iscc) { throw '请将 Inno Setup 6 的 ISCC.exe 所在目录加入当前进程的 PATH。' }
    $iss = (Resolve-Path -LiteralPath '.github/installer/LitePaste.iss').Path
    $exeFile = Get-Item -LiteralPath $Exe
    if ($exeFile.VersionInfo.ProductVersion -ne $version) { throw "版本不一致，请先编译 $version" }
    $docs = [ordered]@{
        'README.md' = 'README.md'
        'CHANGELOG.md' = 'CHANGELOG.md'
        'docs/LICENSE.txt' = 'LICENSE'
        'docs/PRIVACY.md' = 'docs/PRIVACY.md'
        'docs/THIRD-PARTY-NOTICES.txt' = 'docs/THIRD-PARTY-NOTICES.txt'
        'docs/accessibility.md' = 'docs/accessibility.md'
    }
    foreach ($doc in $docs.Values) {
        if ((Get-Item -LiteralPath $doc).Length -lt 256) { throw "打包文档为空或不完整 $doc" }
    }

    $manifest = Get-Content -Raw -LiteralPath (Join-Path $Assets 'ocr-manifest.json') | ConvertFrom-Json
    # 只读取仓库中固定的资源映射，不运行联网下载脚本。
    $pins = Get-Content -Raw -LiteralPath '.github/scripts/fetch-ocr-assets.ps1'
    $paths = @(
        'ocr/onnxruntime.dll',
        'ocr/models/ppocr-v5-mobile/ch_PP-OCRv5_det_mobile.onnx',
        'ocr/models/ppocr-v5-mobile/ch_PP-OCRv5_rec_mobile.onnx',
        'ocr/models/ppocr-v5-mobile/ch_ppocr_mobile_v2.0_cls_mobile.onnx',
        'ocr/models/ppocr-v5-mobile/ppocrv5_dict.txt'
    )
    if ($manifest.files.Count -ne $paths.Count) { throw 'OCR 清单数量不符' }
    foreach ($path in $paths) {
        $files = @($manifest.files | Where-Object { $_.path -ceq $path })
        if ($files.Count -ne 1) { throw "OCR 清单缺失或重复 $path" }
        $file = $files[0]
        if ($file.sha256 -cnotmatch '^[0-9a-f]{64}$' -or $file.source -cnotmatch "^https://[^'\s]+$") {
            throw "OCR 清单无效 $path"
        }
        if ($path -eq 'ocr/onnxruntime.dll') {
            $pinned = $pins.Contains('$ortUrl = ' + "'$($file.source)'") -and
                      $pins.Contains('$ortDllSha = ' + "'$($file.sha256)'")
        } else {
            $rel = [regex]::Escape($path.Substring(4))
            $url = [regex]::Escape($file.source)
            $pinned = $pins -cmatch "Rel\s*=\s*'$rel'\s+Url\s*=\s*'$url'\s+Sha256\s*=\s*'$($file.sha256)'"
        }
        if (-not $pinned) { throw "OCR 来源或哈希与仓库固定值不符 $path" }
        $source = Get-Item -LiteralPath (Join-Path $Assets $path)
        if ($source.Length -ne $file.size -or (Get-PackageHash $source.FullName) -ne $file.sha256) {
            throw "OCR 文件校验失败 $path"
        }
    }

    # 在新目录中生成完整包。出错时保留编译日志，避免留下阻塞下一次构建的 dist 半成品。
    $work = Join-Path $target ("package-local-" + [Guid]::NewGuid().ToString('N'))
    $stage = Join-Path $work $name
    $zip = Join-Path $work "$name.zip"
    $setup = Join-Path $work "$setupBase.exe"
    New-Item -ItemType Directory -Path "$stage/docs", "$stage/ocr/models/ppocr-v5-mobile" | Out-Null
    Copy-Item -LiteralPath $exeFile.FullName -Destination "$stage/litepaste.exe"
    foreach ($doc in $docs.GetEnumerator()) {
        Copy-Item -LiteralPath $doc.Value -Destination (Join-Path $stage $doc.Key)
    }
    foreach ($file in $manifest.files) {
        $destination = Join-Path $stage $file.path
        Copy-Item -LiteralPath (Join-Path $Assets $file.path) -Destination $destination
        if ((Get-PackageHash $destination) -ne $file.sha256) { throw "OCR 复制校验失败 $($file.path)" }
    }
    [ordered]@{
        version = $version
        ui = 'iced'
        build = 'local'
        code_signed = $false
        built_at_utc = [DateTime]::UtcNow.ToString('o')
        exe_sha256 = Get-PackageHash "$stage/litepaste.exe"
        artifacts = @("$name.zip", "$setupBase.exe")
        ocr_bundle = $manifest
    } | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath "$stage/BUILD-INFO.json" -Encoding utf8NoBOM

    [IO.Compression.ZipFile]::CreateFromDirectory($stage, $zip, [IO.Compression.CompressionLevel]::Optimal, $true)
    $expected = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    foreach ($relative in @('litepaste.exe', 'BUILD-INFO.json') + @($docs.Keys) + $paths) {
        [void]$expected.Add("$name/$relative")
    }
    $archive = [IO.Compression.ZipFile]::OpenRead($zip)
    try {
        if ($expected.Count -ne 13 -or $archive.Entries.Count -ne $expected.Count) { throw 'ZIP 文件数量异常' }
        foreach ($entry in $archive.Entries) {
            $path = $entry.FullName.Replace('\', '/')
            if (-not $expected.Remove($path)) { throw "ZIP 文件重复或未列入清单 $path" }
            $stream = $entry.Open()
            try {
                $sum = (Get-FileHash -InputStream $stream -Algorithm SHA256).Hash
                if ($sum -ne (Get-PackageHash (Join-Path $work $path))) { throw "ZIP 校验失败 $path" }
            } finally { $stream.Dispose() }
        }
    } finally { $archive.Dispose() }

    $compilerArgs = @(
        "/DMyAppVersion=$version"
        "/DMyAppReleaseTag=v$version"
        "/DSourceDir=$stage"
        "/DOutputDir=$work"
        "/DOutputBaseFilename=$setupBase"
        $iss
    )
    $log = Join-Path $work 'iscc.log'
    & $iscc.Source @compilerArgs *> $log
    if ($LASTEXITCODE -ne 0 -or -not (Test-Path -LiteralPath $setup -PathType Leaf)) {
        throw "ISCC 构建安装器失败，退出码 $LASTEXITCODE，详见 $log"
    }
    $installer = Get-Item -LiteralPath $setup
    $info = $installer.VersionInfo
    $numeric = "$($info.FileMajorPart).$($info.FileMinorPart).$($info.FileBuildPart)"
    # Inno Setup 的版本资源字符串使用空格填充到固定长度。
    if ($installer.Length -eq 0 -or $info.ProductName.TrimEnd() -cne 'LitePaste' -or $numeric -ne ($version -split '[-+]')[0]) {
        throw "安装器版本资源校验失败 $setup"
    }

    $sums = Join-Path $work "$name.sha256"
    @(
        "$(Get-PackageHash $zip)  $name.zip"
        "$(Get-PackageHash $setup)  $setupBase.exe"
    ) | Set-Content -LiteralPath $sums -Encoding ascii
    $lines = Get-Content -LiteralPath $sums
    foreach ($i in 0, 1) {
        $leaf = $outputs[$i]
        $hash = Get-PackageHash (Join-Path $work $leaf)
        if ($lines[$i] -cne "$hash  $leaf") { throw "SHA-256 清单校验失败 $leaf" }
    }

    # 绝对路径均位于当前仓库的普通目录中，Move 的无覆盖重载可防止并发打包覆盖旧文件。
    [void][IO.Directory]::CreateDirectory($dist)
    [IO.Directory]::Move($stage, (Join-Path $dist $name))
    foreach ($leaf in $outputs) {
        [IO.File]::Move((Join-Path $work $leaf), (Join-Path $dist $leaf))
    }
    Write-Output $lines
    Write-Output "校验清单位于 $dist/$name.sha256"
} finally {
    Pop-Location
}
