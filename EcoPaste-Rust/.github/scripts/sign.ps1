param([Parameter(Mandatory)][string]$FilePath)
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true' -or $env:GITHUB_REF_TYPE -ne 'tag' -or
    [string]::IsNullOrWhiteSpace($env:LITEPASTE_SIGNTOOL_CMD)) { throw '签名配置不可用' }

$resolved = (Resolve-Path -LiteralPath $FilePath).Path
# 校验 LITEPASTE_SIGNTOOL_CMD 为单条命令前缀（禁止多语句、管道、尾随分号或注释），
# 并通过显式参数传递文件路径而非拼接脚本；执行前归零 LASTEXITCODE 以防陈旧值或 cmdlet $null 误报。
$tokens = $null
$errors = $null
$ast = [System.Management.Automation.Language.Parser]::ParseInput(
    $env:LITEPASTE_SIGNTOOL_CMD,
    [ref]$tokens,
    [ref]$errors
)
if ($errors.Count -ne 0) {
    throw "签名命令语法无效：$($errors[0].Message)"
}
$stmts = @($ast.EndBlock.Statements)
if ($null -ne $ast.BeginBlock -or $null -ne $ast.ProcessBlock -or $stmts.Count -ne 1 -or
    $stmts[0] -isnot [System.Management.Automation.Language.PipelineAst] -or
    $stmts[0].PipelineElements.Count -ne 1 -or
    $stmts[0].PipelineElements[0] -isnot [System.Management.Automation.Language.CommandAst]) {
    throw 'LITEPASTE_SIGNTOOL_CMD 必须为单条命令前缀（不支持多语句、管道或末尾分号）'
}
$cmdAst = $stmts[0].PipelineElements[0]
$cmdText = $env:LITEPASTE_SIGNTOOL_CMD.Substring(
    $cmdAst.Extent.StartOffset,
    $cmdAst.Extent.EndOffset - $cmdAst.Extent.StartOffset
)
if ($cmdText.Trim() -ne $env:LITEPASTE_SIGNTOOL_CMD.Trim()) {
    throw 'LITEPASTE_SIGNTOOL_CMD 包含多余的尾随内容或注释'
}
$command = [scriptblock]::Create('param([string]$__lpTarget) ' + $cmdText + ' $__lpTarget')
$global:LASTEXITCODE = 0
& $command $resolved
$cmdOk = $?
$exitCode = $LASTEXITCODE
if (-not $cmdOk -or ($null -ne $exitCode -and $exitCode -ne 0)) {
    throw "签名命令失败 ($exitCode)"
}
$sig = Get-AuthenticodeSignature -LiteralPath $resolved
if ($sig.Status -ne 'Valid') { throw "签名校验未通过：$($sig.Status)" }
