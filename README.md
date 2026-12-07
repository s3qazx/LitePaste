# LitePaste

[![Windows CI](https://github.com/s3qazx/LitePaste/actions/workflows/windows.yml/badge.svg)](https://github.com/s3qazx/LitePaste/actions/workflows/windows.yml)
[![Release](https://img.shields.io/github/v/release/s3qazx/LitePaste)](https://github.com/s3qazx/LitePaste/releases/latest)

基于 Rust + Slint 的 Windows 剪贴板工作台，使用软件渲染，不依赖 WebView2。

## 下载与使用

1. 打开 [GitHub Releases](https://github.com/s3qazx/LitePaste/releases/latest)，按需二选一：
   - **安装版（推荐日常使用）**：下载 `LitePaste-v版本号-windows-x64-setup.exe`，默认安装至 `%LOCALAPPDATA%\Programs\LitePaste`（无需管理员权限），后续支持在「偏好设置 → 通用」中点击「立即更新」静默覆盖升级。
   - **便携版**：下载 `LitePaste-v版本号-windows-x64.zip`，解压到固定目录双击 `litepaste.exe` 即可运行；如需将数据也保存在程序目录旁（真便携模式），在 `litepaste.exe` 同级新建空白 `portable.txt` 文件即可。
2. 按 **Win+V** 呼出面板；已有版本可在「偏好设置 → 通用」中检查并一键原地覆盖更新（自动校验 `SHA256SUMS.txt` 与 PE 头，升级过程保留历史记录与自定义 OCR 模型）。
3. 退出时使用系统托盘菜单中的“退出 LitePaste”；窗口关闭按钮会隐藏面板。

面向 Windows 11 x64。离线 OCR 使用 Windows 自带的 OCR 引擎，需要系统安装相应语言支持。Windows 10、ARM64、跨屏和提权应用的具体使用情况请以实机验证为准。

**下载来源说明：** Releases 中的正式 ZIP 由 GitHub Actions 的 Windows runner 从版本标签源码编译并发布。每次推送的试用构建位于对应 [Actions 运行](https://github.com/s3qazx/LitePaste/actions/workflows/windows.yml)的 Artifacts 中，需要登录 GitHub 下载。两者都不同于开发者本机 `target/release` 下的编译产物。

每个发布包包含 `BUILD-INFO.json`，记录源码提交、工具链、构建任务链接和 EXE 的 SHA-256；Release 同时提供 `SHA256SUMS.txt`。在 PowerShell 中用 `Get-FileHash .\LitePaste-v0.5.0-windows-x64.zip -Algorithm SHA256` 核对下载文件。

## 功能

- v0.5.0：流式 ZIP / 加密备份、合并导入、覆盖恢复和在线更改数据目录。
- 可录制全局唤醒/设置快捷键；复制提示音、管理员重启与更新检查均为可选功能。

- HTML / RTF 原始载荷独立冷表保存（每种格式最多 4 MiB），普通复制/粘贴保留格式，Ctrl+Enter 仅粘贴纯文本。详情支持可读排版与源码切换，不执行 HTML。
- 卡片左键拖动超过 8 DIP 后通过原生 OLE 拖出文本、富文本、图片与文件；Esc 取消，成功拖出累计使用次数。
- 来源应用筛选、跟随系统深浅色，以及可选的非空备注自动收藏。
- 文本、图片和文件历史，收藏、列表置顶、自定义分组、搜索、预览、分页加载。
- 最近更新 / 创建时间 / 使用次数排序；面板与托盘暂停、恢复监听。
- 链接与邮件打开、文件定位、图片另存为、纯文本及文件路径粘贴。
- 有效文本优先采集；普通图片文件仍以文件列表保留。PNG 支持原字节保存。
- Unicode 字面搜索，长文本及 OCR 搜索命中上下文高亮。
- 无焦点面板、仅复制模式、钉住后连续粘贴；向提权程序粘贴时提示手动操作。
- Windows 离线 OCR 与长截图分块识别，缩略图后台补全。
- 只读导入新版 / 旧版 EcoPaste 历史、收藏及备注；重复项合并收藏和备注。
- 石墨深色 / 素纸浅色界面、分组设置和紧凑卡片；来源应用图标、文本子类型及 CSS 色值预览。
- 敏感凭据支持自动遮罩（默认）、跳过不录、关闭；历史设置可自定义排除进程，内置密码管理器排除仍有效。遮罩不是加密，悬停、详情和复制仍可查看原文。
- 备注参与搜索，列表中带备注记录默认遮住正文，悬停显示。
- 删除确认、5 分钟多步撤销；收藏和带备注记录删除前始终确认。

![列表与分组示例（测试数据）](docs/images/list-hover.png)

## 快捷键

| 快捷键 | 行为 |
| --- | --- |
| Win+V | 显示 / 隐藏面板 |
| Enter | 使用当前记录，遵循“仅复制”设置 |
| Ctrl+Enter | 纯文本粘贴；文件为路径，图片为 OCR 或原图路径 |
| Ctrl+1～9 / Ctrl+0 | 使用前九条 / 第十条记录 |
| Space / Alt+P / Ctrl+Space | 打开详情，详情空格返回；输入框保留空格 |
| Ctrl+C / Ctrl+O | 仅复制 / 执行外延动作 |
| Ctrl+D / Ctrl+T | 收藏 / 列表置顶 |
| Ctrl+M | 编辑备注 |
| Delete / Ctrl+Backspace | 删除记录；输入框保留删字 |
| Ctrl+Z | 撤销最近一批删除；输入框保留文本撤销 |
| Ctrl+Q | 全部 / 收藏范围 |
| ← / → | 循环切换类型；有搜索词时保留光标移动 |
| Tab / Shift+Tab | 正向 / 反向切换分组 |
| Ctrl+N | 新建分组 |
| Ctrl+F | 搜索并全选 |
| Ctrl+P | 钉住 / 取消钉住面板 |
| Ctrl+K | 快捷键速查 |
| Ctrl+, / Alt+X | 打开或关闭设置 |
| ↑ / ↓ | 选择记录 |
| Esc | 关闭确认/分组条、子页面或隐藏面板 |

支持 `--hidden`、`--settings`、`--query 关键词`、`--light`、`--dark`、`--size 宽x高` 启动参数。

## 数据与 EcoPaste 导入

默认情况下，历史和图片缓存位于 `%LOCALAPPDATA%\LitePaste\LitePaste\data`（若在 `litepaste.exe` 同级放置 `portable.txt` 或 `portable.flag`，则改为程序目录下的 `data/` 与 `config/`），设置中可查看实际路径。支持应用内一键原地覆盖更新，也可直接运行新版安装器覆盖升级，历史数据均会自动保留。

优先读取新版 `%LOCALAPPDATA%\com.ayangweb.eco-paste\prod\storage.json`（也支持 `dev`）中的 `dataDir`，导入该目录下 `db\clipboard.db`。未找到新版库时，回退旧版 `%APPDATA%\com.ayangweb.EcoPaste\.store.json` 的 `globalStore.env.saveDataDir` / 顶层 `saveDataDir` 及默认目录中的 `EcoPaste.db`。源数据库只读打开。

新版文件列表按换行分隔，旧版按 JSON 数组解析；HTML / RTF 使用可用纯文本建立检索，并保存不超过 4 MiB 的原始载荷。超长组名截断至 24 个字符，空白组名跳过。重复导入仍会合并收藏、置顶、使用次数和分组、补齐备注并恢复软删除记录；已有本地分组归属优先保留。空内容、不支持类型或原图已丢失的记录可能被略过。导入图片引用 EcoPaste 原图路径，请保留原目录。

升级按缺列检查补齐置顶、分组、使用次数、富文本标记与敏感标记；富文本冷表不参与列表查询，物理删除时在同一事务由触发器清理。已有 schema v2 搜索索引不会重复重建。备注会遮住列表正文，但不是加密保护。清空未收藏项始终确认，收藏或置顶记录不受批量清理与自动淘汰影响；回收站保留 5 分钟，通常最多 200 条。为保证批量撤销完整，最新一次超过 200 条的清空批次会整体保留至过期，旧批次整批清理。已过期删除不可撤销，原图 / 缩略图在清理时回收（不删除外部 EcoPaste 原图）。

## 构建与验证

安装 Rust stable 和 Visual Studio Build Tools 的 C++ / Windows SDK 组件，在 Windows PowerShell 执行：

```powershell
rustup target add x86_64-pc-windows-msvc
cargo clippy --locked --target x86_64-pc-windows-msvc --all-targets -- -D warnings
cargo test --locked --target x86_64-pc-windows-msvc
cargo build --locked --release --target x86_64-pc-windows-msvc
```

EXE 位于 `target/x86_64-pc-windows-msvc/release/litepaste.exe`。MinGW GNU 构建也可用；没有 `windres` 时会跳过 PE 图标和版本资源嵌入并给出警告。

需要桌面会话的测试单独运行，固定截图测试的缩放条件：

```powershell
$env:SLINT_SCALE_FACTOR = '1.5'
cargo test --locked --target x86_64-pc-windows-msvc -- --ignored --test-threads=1 --nocapture
Remove-Item Env:SLINT_SCALE_FACTOR
```

### 云端验证边界

工作流分别运行 Clippy、常规测试、桌面回归、Release 构建和 20 轮剪贴板 / 单实例唤醒冒烟测试，并上传日志、截图与运行指标。内存硬门禁为静息 PrivateBytes < 35 MiB、进程生命周期峰值 WorkingSet < 75 MiB；超限会失败。**工作流文件存在不代表通过，请查看对应提交或标签的实际运行结果。**

OLE 接口单测核验格式枚举与内存所有权；具体应用是否接受某种拖入格式取决于目标应用。未新增依赖包，显式声明锁文件已有的 windows-core 0.58 供 COM 实现宏使用。

Hosted runner 的测试不能代替真实用户环境中的 Office / 微信粘贴、锁屏恢复、多显示器 DPI、管理员权限或长时间使用测试。历史上的本机测试结果也不等于 GitHub Actions 成功。

发布操作见 [发布说明](docs/RELEASING.md)，版本变化见 [CHANGELOG](CHANGELOG.md)。遇到问题请提交 [Issue](https://github.com/s3qazx/LitePaste/issues)，注明版本、系统、复现步骤；避免上传包含私人剪贴板内容的数据库。

## 备份与运行设置（v0.5.0）

设置 → 历史可导出备份：密码留空生成普通 ZIP，填写密码生成 `.lpbackup`。加密格式采用 Argon2id（19 MiB、2 轮、单通道）与 XChaCha20-Poly1305，64 KiB 分帧并认证终止帧。密码无法找回；处理时暂停采集，完成后恢复原监听状态。

合并导入按内容 hash 去重并合并收藏、置顶、备注、分组和富文本。覆盖恢复先在临时目录完整校验，再切换数据库，失败回滚。更改目录需选择空目录，在线复制并热切换，旧目录保留供核对；默认配置目录中的 `data_root.txt` 保存新位置。普通备份包含明文历史，包括被遮罩的敏感内容。

设置 → 快捷键可录制唤醒键（默认 Win+V）与设置键（默认 Alt+X，可禁用）。冲突时恢复原绑定。提示音默认关闭；管理员重启只有 UAC 成功后才退出旧进程。自动检查更新默认关闭，不主动联网；手动检查或启用自动检查才访问本仓库 GitHub API，可点击「立即更新」校验 `SHA256SUMS.txt` 后原地覆盖升级，或通过「前往下载」手动获取。

验证范围：自动测试覆盖备份往返、错误密码、篡改、截断、丢帧/换序、热切换、快捷键解析、WAV 和更新响应；桌面测试覆盖双缩放设置页与既有交互。实际 UAC 确认、真实网络代理、跨屏与其他应用全局热键冲突仍需对应环境实机验证，不将功能清单视为全场景覆盖证明。
