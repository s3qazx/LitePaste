# LitePaste 1.2.1 · Rust 多窗口版

LitePaste 是 Windows 10 / 11 x64 的本地剪贴板管理器。按 `Win+V` 搜索、预览和粘贴文字、图片或文件，还可以用收藏、置顶、备注和分组整理记录。界面使用 Rust 与 iced 0.14，默认通过 tiny-skia 软件渲染。

## 安装前先备份

**从旧版升级时，请先在旧版导出加密备份，保存好密码，再从托盘退出旧程序。** 普通启动会沿用既有 LitePaste 历史与配置，并可能升级数据库结构。请勿让两个版本同时操作同一数据库。

**1.2.1 修订版的显示规则有变化。** 只有带备注的卡片默认隐藏原文。旧版手动遮罩或自动标记过、但没有备注的记录会直接显示。分享屏幕前请检查历史。

| 使用方式 | 操作 | 数据位置 |
| --- | --- | --- |
| 安装版 | 运行 `LitePaste-v1.2.1-windows-x64-setup.exe`，按 Inno Setup 6 向导安装 | 默认使用当前 Windows 用户的 LitePaste 数据目录 |
| 免安装 ZIP | 将 `LitePaste-v1.2.1-windows-x64.zip` 完整解压到固定、可写目录，运行 `litepaste.exe` | 默认与安装版共用同一套数据 |
| 独立便携目录 | 将 ZIP 解压到新目录，在首次启动前于程序旁创建空文件 `portable.txt` | 默认使用程序旁的 `data\` 和 `config\` |
| 演示模式 | 在可写目录中运行 `litepaste.exe --demo` | 程序旁的 `LitePaste-demo\` 样本库 |

本地构建的 ZIP 和安装器均未做代码签名。请确认文件来源，核对同批次校验清单中的 SHA-256。安装器和 ZIP 均含离线 OCR 资源，请保留完整目录结构。更换 Windows 用户或电脑后，原用户保护的密钥可能需要重新绑定。

只想先看界面时，在解压后的程序目录里用 PowerShell 任选一条命令。演示模式使用合成样本，不启动剪贴板监听、不注册全局热键，也不会向外部应用粘贴记录。

```powershell
.\litepaste.exe --demo --light
.\litepaste.exe --demo --dark --settings
```

## 快速操作

| 操作 | 默认按键 |
| --- | --- |
| 呼出或收起主面板 | `Win+V`。收起后保留托盘，完全退出请用托盘菜单 |
| 查找记录 | 直接输入或按 `Ctrl+F`。上下键选记录，左右键切换类型，`Tab` 和 `Shift+Tab` 切换分组 |
| 筛选与分组 | `Ctrl+L` 筛选来源或调整排序，`Ctrl+G` 管理分组。点击来源标签可清除筛选 |
| 粘贴与复制 | 双击或 `Enter` 粘贴，`Ctrl+Enter` 粘贴纯文本或路径，`Ctrl+C` 仅复制 |
| 快速粘贴 | `Ctrl+1` 至 `Ctrl+9` 对应当前列表前九条，`Ctrl+0` 对应第十条。「剪贴板与交互」中的卡片快捷键角标默认隐藏，可选择按住 Ctrl 显示或始终显示 |
| 备注遮罩 | 用 `Ctrl+M` 添加备注，卡片默认只显示备注。鼠标停留 120 毫秒后临时显示原文或图片，移开即恢复备注。按 `Space` 查看完整内容。清空备注后恢复正常显示，粘贴始终使用原内容 |
| 记录菜单 | `Shift+F10` 或菜单键打开。方向键、`Tab`、`Shift+Tab` 移动，`Home` 和 `End` 跳至首尾，`Enter` 执行，`Esc` 返回 |
| 预览 | `Space` 开关，方向键切换记录。图片可用 `Ctrl+滚轮` 缩放，代码和文本可选中一部分复制 |
| 整理 | `Ctrl+D` 收藏，`Ctrl+T` 置顶，`Ctrl+M` 编辑备注，`Ctrl+N` 新建分组，`Ctrl+P` 固定面板 |
| 删除与撤销 | `Delete` 删除，`Ctrl+Z` 在五分钟内撤销最近删除 |
| 设置 | 全局 `Alt+X` 或面板内 `Ctrl+,` 打开偏好设置，`Ctrl+K` 打开快捷键页。用 `Ctrl+Tab` 或 `Ctrl+Shift+Tab` 切页，`Ctrl+S` 保存当前页草稿 |

搜索框有文字时，剪切、复制、删除、撤销及部分导航键优先编辑搜索词。已有自定义绑定优先于 `Ctrl+L` 和 `Ctrl+G` 的默认操作。快捷键页有 3 个全局键、14 个常用面板操作、10 个快速粘贴槽和 4 个分类键。点击键帽录制，`Esc` 取消，退格键清除可选项。数字组合保留给对应快速粘贴槽。若全局快捷键被占用，可从托盘进入设置。

**读屏支持有限。** 当前自绘控件没有完整的 Windows UI Automation（UIA）控件树，讲述人或 NVDA 可能无法逐项朗读。部分操作仍需指针。详见[键盘操作与读屏支持](docs/accessibility.md)。

## 跨端图片去重

- SyncClipboard、微信输入法、GameViewer 等同步工具回传的单图尽量按图片保存。资源管理器正常复制的普通文件仍按文件粘贴。
- 刚粘贴的历史记录在 60 秒内收到中继回声时，不重复置顶或提示。中继重发的同图若仍是最新记录，或上次更新时间不足 5 分钟，也会静默处理。近似比较仅用于涉及中继的同尺寸静态图。
- 首次普通启动会尝试修复历史中继单图，将可读取的图片纳入托管目录，并合并同图的备注、收藏、置顶、分组和识别文字。分组冲突时保留两条。只清理确认文件已丢失且没有用户标记或内容的失效记录。

## 数据和隐私

- 投屏前可在「隐私与备份」开启「防截屏与录屏捕获」。默认关闭，实际效果取决于系统和捕获软件。备注遮罩仍会显示来源、类型、时间和分组。分享屏幕时请留意鼠标位置，停在卡片上会自动显示原内容。直接粘贴仍会把原文写入系统剪贴板。
- 常规数据位于 `%LOCALAPPDATA%\LitePaste\LitePaste\`。数据库和图片默认没有整体加密。可开启「自动跳过敏感凭据不录」并添加排除进程。凭据检测默认关闭。
- 在「隐私与备份」导出加密备份、合并导入、覆盖恢复或导入 EcoPaste 历史。覆盖恢复会替换当前历史和图片。部分导入资源仍依赖原目录，确认可用前请保留原文件。
- 在「历史与存储」更改目录时，「迁移」会转移现有数据，「加载」使用目标已有的库，「初始化」建立空库。
- 新安装默认在本机使用 PP-OCRv5。可选 Windows OCR 或自行配置的 Vision 服务。使用 Vision 时，图片会先发往所选接口，再进行识别和敏感内容检测。API Key 需单独绑定。

更多信息见[隐私说明](docs/PRIVACY.md)、[第三方声明](docs/THIRD-PARTY-NOTICES.txt)和[更新记录](CHANGELOG.md)。

LitePaste 自有源码采用 MIT 许可证，允许个人和商业使用。再分发时请保留版权和许可声明。完整条款见源码根目录的 `LICENSE` 或发行包内的 `docs/LICENSE.txt`。界面依赖、OCR 模型和运行库各自适用的许可见第三方声明。

## 启动和排查

在「偏好设置 → 通用设置 → 渲染引擎」选择轻量软件或 GPU 加速，退出托盘程序后重新启动生效。下列 `--renderer` 参数仅为本次启动指定首选后端。若首选后端无法初始化，程序可尝试另一后端。若已设置 `ICED_BACKEND` 或 `WGPU_BACKEND`，启动器保留外部配置。

```powershell
.\litepaste.exe --demo --renderer tiny-skia
.\litepaste.exe --demo --renderer wgpu
```

| 参数 | 用途 |
| --- | --- |
| `--hidden` | 常规情况下从托盘启动 |
| `--settings` | 启动时打开偏好设置 |
| `--safe-mode` | 暂停采集和自动清理以便排查，仍会打开当前数据目录 |
| `--diagnose --diagnose-out .\diagnose.json` | 生成脱敏诊断报告后退出。分享前请自行检查内容 |

## 从源码构建

在仓库根目录使用 PowerShell 7、Rust 的 Windows x64 MSVC 工具链、Visual Studio C++ 构建工具和 Windows SDK。以下命令生成主程序，最后一行启动样本库。

```powershell
$env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS = '-C target-feature=+crt-static'
cargo build --workspace --locked --release --target x86_64-pc-windows-msvc
.\target\x86_64-pc-windows-msvc\release\litepaste.exe --demo
```

单独编译主程序不会下载模型。生成完整本地包还需将 Inno Setup 6 的 `ISCC.exe` 加入当前终端的 `PATH`。首次准备 OCR 资源需要联网，已有校验通过的 `target\ocr-assets\` 时可跳过第一条命令。

```powershell
.\.github\scripts\fetch-ocr-assets.ps1 -OutputDir .\target\ocr-assets
.\tools\package-local.ps1 -Exe .\target\x86_64-pc-windows-msvc\release\litepaste.exe -Assets .\target\ocr-assets
```

打包脚本在 `dist\` 生成展开目录、ZIP、安装器和两行 SHA-256 校验清单，遇到同名输出时停止。正式发布由维护者执行。

源码中的 `crates/litepaste-core` 管理存储、Win32 集成、剪贴板、OCR、备份和更新。三个窗口位于 `src/windows`，共享组件位于 `src/widgets`。旧版 Slint 源码保存在本地备份分支 `backup/slint-v1.1-polished`。该分支只保留源码，个人数据仍需单独备份。源码仓库另有[构建与发布说明](docs/RELEASING.md)和[验收记录](validation/README.md)。
