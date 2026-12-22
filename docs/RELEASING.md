# LitePaste 构建、验收与发布

本文适用于仓库根目录的 Rust 工作区。**本地流程只生成未签名文件并在隔离副本上验证。** 正式发布、标签推送、签名配置和远端变更由获得授权的维护者执行。仓库的[验收记录](../validation/README.md)列出了实际检查结果、截图和仍须实机确认的项目。

## 版本与环境

- 核对根目录 `Cargo.toml`、`Cargo.lock`、安装器默认版本和 [CHANGELOG.md](../CHANGELOG.md) 中的版本。发布说明标题使用 `## 1.2.1` 形式，工作流据此提取对应章节。
- 检查 `LICENSE`、[项目说明](../README.md)、[隐私说明](PRIVACY.md)、[键盘操作与读屏支持](accessibility.md)和[第三方声明](THIRD-PARTY-NOTICES.txt)。如替换 OCR 资源，需复核其来源、散列值和再分发条款。
- 使用 Windows x64、PowerShell 7、Rust、Clippy、MSVC C++ 构建工具和 Windows SDK。GNU 交叉检查另需对应 Rust 目标和 `windres`。本地冒烟检查需要 Python、Pillow 和 psutil。安装包需要 Inno Setup 6，当前终端的 `PATH` 应能找到 `ISCC.exe`。
- 旧版 Slint 源码保存在本地分支 `backup/slint-v1.1-polished`。进行升级或回退抽检前，先导出加密备份并退出托盘程序。用独立的测试库验证，避免旧版直接打开已升级的个人数据库。

## 在根目录构建

以下命令按顺序运行。任一步失败先检查输出，避免打包上次构建遗留的可执行文件。静态 CRT 选项用于 MSVC Release 构建，预编译 OCR 动态库可能仍需要 Microsoft VC++ x64 运行库。

```powershell
cargo check --workspace --locked --target x86_64-pc-windows-gnu
cargo clippy --workspace --locked --target x86_64-pc-windows-msvc --all-targets -- -D warnings
$env:ICED_TEST_BACKEND = 'tiny-skia'
cargo test --workspace --locked --target x86_64-pc-windows-msvc
$env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS = '-C target-feature=+crt-static'
cargo build --workspace --locked --release --target x86_64-pc-windows-msvc
$exe = '.\target\x86_64-pc-windows-msvc\release\litepaste.exe'
```

Iced 离屏快照位于 `target\screenshots\`。对照主面板、预览、设置和错误状态检查文字、按钮、键盘选中项与深浅主题。实际渲染默认优先使用 tiny-skia。要单独排查 GPU 路径，可在演示库中使用 `--demo --renderer wgpu`，软件路径使用 `--demo --renderer tiny-skia`。外部设置的 `ICED_BACKEND` 或 `WGPU_BACKEND` 会阻止启动器覆盖渲染配置。

## 离线 OCR 与本地打包

首次准备资产时，[资源脚本](../.github/scripts/fetch-ocr-assets.ps1)会联网下载并核对固定的 SHA-256。已具备完整、校验通过的资产时，可省略下载。资产根目录应含 `ocr-manifest.json`、`ocr\onnxruntime.dll` 以及 `ocr\models\ppocr-v5-mobile\` 中的检测、识别、方向分类模型和字典。

```powershell
.\.github\scripts\fetch-ocr-assets.ps1 -OutputDir .\target\ocr-assets
.\.github\scripts\windows-smoke.ps1 -Exe $exe
.\tools\package-local.ps1 -Exe $exe -Assets .\target\ocr-assets
python .\tools\verify_bundle.py .\dist\LitePaste-v1.2.1-windows-x64.zip
```

[冒烟脚本](../.github/scripts/windows-smoke.ps1)在本地调用 [verify_bundle.py](../tools/verify_bundle.py)，在隔离副本中检查脱敏诊断、合成图片推理和识别进程退出情况。该路径不启动托盘或剪贴板监听。最后一条命令使用生成的 ZIP 重做检查。测试数据与报告位于 `target\validation\`。

[本地打包脚本](../tools/package-local.ps1)校验程序版本、文档和 OCR 资产，复查 ZIP 内容，并调用 [Inno Setup 配置](../.github/installer/LitePaste.iss)生成安装器。脚本不会执行安装或上传文件。若 `dist\` 已存在同名文件或展开目录，脚本会停止。同版本修订可给打包命令追加 `-Revision r2`，本次输出和后续校验路径均改用 `dist\r2\`，保留旧包和便携数据。

| `dist\` 中的本地输出 | 核对内容 |
| --- | --- |
| `LitePaste-v1.2.1-windows-x64\` | 展开目录中的程序、`BUILD-INFO.json`、文档及 OCR 资源 |
| `LitePaste-v1.2.1-windows-x64.zip` | 便携包完整性与独立启动能力 |
| `LitePaste-v1.2.1-windows-x64-setup.exe` | 安装器的产品名称和版本 |
| `LitePaste-v1.2.1-windows-x64.sha256` | 两行散列值，依次对应 ZIP 与安装器 |

用 PowerShell 的 `Get-FileHash -Algorithm SHA256` 分别校验两个文件。散列值用于核对文件完整性，判断来源还需检查取得校验清单的渠道和签名状态。

## 维护者发布检查

1. 在受控的 Windows 测试环境复核安装、覆盖升级、交互及静默卸载的数据保留行为。检查默认渲染与 GPU 模式、150% DPI 下的圆角和顶边、拖拽与八向缩放是否保持原目标窗口焦点，以及从托盘退出后主进程和 OCR 子进程是否结束。离屏截图无法验证 DWM 和系统焦点。
2. 核查 [Windows CI](../.github/workflows/windows.yml) 的验证与打包任务。托管的临时 Windows 运行器还会执行原生剪贴板、钩子、窗口生命周期、内存和安装卸载测试。这些步骤可能改写剪贴板或安装软件，请保留脚本的运行环境限制。
3. 正式签名可由维护者在可信的标签工作流中配置 `LITEPASTE_SIGNTOOL_CMD`，按需配置 Inno 签名工具名 `LITEPASTE_SIGNTOOL_NAME`。只在受保护的 CI 配置中管理签名凭据。签名过程先处理主程序，再计算程序散列并构建 ZIP，安装器签名验证后计算最终散列。已有签名的客户端会拒绝降级为未签名的更新。
4. 发布标签应为与 Cargo 版本匹配的 `vX.Y.Z`。当前工作流会在维护者推送相应标签且验证成功后创建并公开 GitHub Release。常规构建和本地打包不要求推送标签。
5. 发布后独立下载 ZIP、安装器、`BUILD-INFO.json` 和 `SHA256SUMS.txt`。核对来源提交、版本、签名状态、OCR 清单和两个发布文件的散列值。分享诊断或测试材料前移除个人路径、凭据和真实剪贴板内容。
