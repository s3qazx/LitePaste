param(
    [string]$OutputDir = 'target/ocr-assets'
)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$root = Join-Path $OutputDir 'ocr'
$modelDir = Join-Path $root 'models/ppocr-v5-mobile'
$cacheDir = Join-Path $OutputDir '.cache'
New-Item -ItemType Directory -Path $root, $modelDir -Force | Out-Null

function Assert-Sha256([string]$Path, [string]$Expected) {
    $actual = (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($actual -ne $Expected.ToLowerInvariant()) {
        Remove-Item -LiteralPath $Path -Force -ErrorAction SilentlyContinue
        throw "SHA-256 校验失败：$Path`n期望：$Expected`n实际：$actual"
    }
    return $actual
}

function Fetch-Verified([string]$Url, [string]$Dest, [string]$Sha256) {
    if (Test-Path -LiteralPath $Dest) {
        $existing = (Get-FileHash -LiteralPath $Dest -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($existing -eq $Sha256.ToLowerInvariant()) {
            return $existing
        }
        Remove-Item -LiteralPath $Dest -Force
    }
    $tmp = "$Dest.download"
    $maxAttempts = 5
    $lastError = $null
    for ($attempt = 1; $attempt -le $maxAttempts; $attempt++) {
        if (Test-Path -LiteralPath $tmp) { Remove-Item -LiteralPath $tmp -Force }
        try {
            Write-Host "Downloading $(Split-Path -Leaf $Dest) (attempt $attempt/$maxAttempts)..."
            Invoke-WebRequest -Uri $Url -OutFile $tmp -UseBasicParsing -MaximumRedirection 5 -TimeoutSec 60
            $hash = Assert-Sha256 $tmp $Sha256
            Move-Item -LiteralPath $tmp -Destination $Dest -Force
            return $hash
        } catch {
            $lastError = $_.Exception.Message
            Remove-Item -LiteralPath $tmp -Force -ErrorAction SilentlyContinue
            if ($attempt -eq $maxAttempts) {
                throw "下载 OCR 资产失败（已重试 $maxAttempts 次）：$Url`n最后错误：$lastError`n请检查 runner 网络出口或 GitHub Actions 缓存状态。"
            }
            $delay = [math]::Min($attempt * 5, 20) + (Get-Random -Minimum 0 -Maximum 3)
            Write-Warning "Download failed (attempt $attempt/$maxAttempts): $lastError; retrying in ${delay}s..."
            Start-Sleep -Seconds $delay
        }
    }
}

# 1. 官方 Microsoft.ML.OnnxRuntime 1.22.0 (NuGet) -> 提取微软官方签名 onnxruntime.dll
$ortUrl = 'https://api.nuget.org/v3-flatcontainer/microsoft.ml.onnxruntime/1.22.0/microsoft.ml.onnxruntime.1.22.0.nupkg'
$ortNupkgSha = 'd571e63a2329baacb713f441e65ad75284de354db6e1ac435fe4bebbb417986a'
$ortDllSha = '579b636403983254346a5c1d80bd28f1519cd1e284cd204f8d4ff41f8d711559'
$ortDllPath = Join-Path $root 'onnxruntime.dll'

if (-not (Test-Path -LiteralPath $ortDllPath) -or ((Get-FileHash -LiteralPath $ortDllPath -Algorithm SHA256).Hash.ToLowerInvariant() -ne $ortDllSha)) {
    New-Item -ItemType Directory -Path $cacheDir -Force | Out-Null
    $nupkgPath = Join-Path $cacheDir 'microsoft.ml.onnxruntime.1.22.0.nupkg'
    try {
        [void](Fetch-Verified $ortUrl $nupkgPath $ortNupkgSha)
        Add-Type -AssemblyName System.IO.Compression.FileSystem
        $zip = [System.IO.Compression.ZipFile]::OpenRead((Resolve-Path -LiteralPath $nupkgPath).Path)
        try {
            $entry = $zip.Entries | Where-Object { $_.FullName -eq 'runtimes/win-x64/native/onnxruntime.dll' } | Select-Object -First 1
            if (-not $entry) { throw 'NuGet 包中缺少 runtimes/win-x64/native/onnxruntime.dll' }
            [System.IO.Compression.ZipFileExtensions]::ExtractToFile($entry, (Join-Path (Resolve-Path -LiteralPath $root).Path 'onnxruntime.dll'), $true)
        } finally {
            $zip.Dispose()
        }
        [void](Assert-Sha256 $ortDllPath $ortDllSha)
    } finally {
        # 解压校验后清理大型 .nupkg，避免 CI actions/cache 冗余存储 50MB+ 临时包
        Remove-Item -LiteralPath $cacheDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}

# 2. 官方 RapidAI/RapidOCR v3.10.0 PP-OCRv5 Mobile ONNX 模型三件套 + 字典
$models = @(
    @{
        Rel = 'models/ppocr-v5-mobile/ch_PP-OCRv5_det_mobile.onnx'
        Url = 'https://www.modelscope.cn/models/RapidAI/RapidOCR/resolve/v3.10.0/onnx/PP-OCRv5/det/ch_PP-OCRv5_det_mobile.onnx'
        Sha256 = '4d97c44a20d30a81aad087d6a396b08f786c4635742afc391f6621f5c6ae78ae'
    },
    @{
        Rel = 'models/ppocr-v5-mobile/ch_PP-OCRv5_rec_mobile.onnx'
        Url = 'https://www.modelscope.cn/models/RapidAI/RapidOCR/resolve/v3.10.0/onnx/PP-OCRv5/rec/ch_PP-OCRv5_rec_mobile.onnx'
        Sha256 = '5825fc7ebf84ae7a412be049820b4d86d77620f204a041697b0494669b1742c5'
    },
    @{
        Rel = 'models/ppocr-v5-mobile/ch_ppocr_mobile_v2.0_cls_mobile.onnx'
        Url = 'https://www.modelscope.cn/models/RapidAI/RapidOCR/resolve/v3.10.0/onnx/PP-OCRv4/cls/ch_ppocr_mobile_v2.0_cls_mobile.onnx'
        Sha256 = 'e47acedf663230f8863ff1ab0e64dd2d82b838fceb5957146dab185a89d6215c'
    },
    @{
        Rel = 'models/ppocr-v5-mobile/ppocrv5_dict.txt'
        Url = 'https://www.modelscope.cn/models/RapidAI/RapidOCR/resolve/v3.10.0/paddle/PP-OCRv5/rec/ch_PP-OCRv5_rec_mobile/ppocrv5_dict.txt'
        Sha256 = 'd1979e9f794c464c0d2e0b70a7fe14dd978e9dc644c0e71f14158cdf8342af1b'
    }
)

$manifestFiles = [System.Collections.Generic.List[object]]::new()
$manifestFiles.Add([ordered]@{
    path = 'ocr/onnxruntime.dll'
    source = $ortUrl
    size = (Get-Item -LiteralPath $ortDllPath).Length
    sha256 = $ortDllSha
})

foreach ($m in $models) {
    $dest = Join-Path $root $m.Rel
    $hash = Fetch-Verified $m.Url $dest $m.Sha256
    $manifestFiles.Add([ordered]@{
        path = "ocr/$($m.Rel)"
        source = $m.Url
        size = (Get-Item -LiteralPath $dest).Length
        sha256 = $hash
    })
}

$manifest = [ordered]@{
    onnxruntime_version = '1.22.0'
    model_pack = 'PP-OCRv5-mobile (RapidOCR v3.10.0)'
    files = $manifestFiles
}
$manifestPath = Join-Path (Resolve-Path -LiteralPath $OutputDir).Path 'ocr-manifest.json'
$json = $manifest | ConvertTo-Json -Depth 6
[System.IO.File]::WriteAllText($manifestPath, $json, [System.Text.UTF8Encoding]::new($false))
Write-Host "OCR assets verified in $root ($($manifestFiles.Count) files)."
