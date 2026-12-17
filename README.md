# LitePaste

[![Windows CI](https://github.com/s3qazx/LitePaste/actions/workflows/windows.yml/badge.svg)](https://github.com/s3qazx/LitePaste/actions/workflows/windows.yml)
[![Release](https://img.shields.io/github/v/release/s3qazx/LitePaste)](https://github.com/s3qazx/LitePaste/releases/latest)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Made with Slint](https://img.shields.io/badge/Made%20with-Slint-2379F4?logo=slint)](https://slint.dev)

基于 Rust + [Slint](https://slint.dev) 纯软件渲染构建的轻量级、本地优先 Windows 剪贴板工作台——**零 WebView2 依赖，静息内存 `< 35 MiB`**。

<a href="https://slint.dev">
  <img src="https://raw.githubusercontent.com/slint-ui/slint/v1.19.1/logo/MadeWithSlint-logo-whitebg.png" alt="Made with Slint" height="44">
</a>

## 下载与使用

1. 打开 [GitHub Releases](https://github.com/s3qazx/LitePaste/releases/latest)，按需二选一：
   - **安装版（推荐日常使用）**：下载 `LitePaste-v1.1.0-windows-x64-setup.exe`（简体中文 / 英文双语安装向导），默认安装至 `%LOCALAPPDATA%\Programs\LitePaste`（无需管理员权限），后续支持在「偏好设置 → 通用 / 关于」中点击「立即更新」静默覆盖升级；卸载时可自主选择保留或清理本机个人剪贴板数据。
   - **便携版**：下载 `LitePaste-v1.1.0-windows-x64.zip`，解压到固定目录双击 `litepaste.exe` 即可运行；如需将数据与加密配置也保存在程序目录旁（真便携模式），在 `litepaste.exe` 同级新建空白 `portable.txt` 文件即可。
2. 按 **Win+V**（或你录制的自定义唤醒热键）呼出面板；已有版本可在「偏好设置 → 通用」中检查并一键原地覆盖更新（自动校验 `SHA256SUMS.txt`、PE 文件头与 Authenticode 数字签名状态，升级过程完整保留历史记录与自定义 OCR 模型，异常自动回滚）。
3. 退出时使用系统托盘菜单中的“退出 LitePaste”；窗口关闭按钮会隐藏面板并主动释放像素缓存。

面向 Windows 11 / Windows 10 x64。默认随包附带离线高精 `PP-OCRv5 Mobile + ONNX Runtime 1.22.0` 识别引擎（外置 `--ocr-worker` 子进程空闲 30 秒自动退出归零推理内存），同时兼容 Windows 原生离线 OCR 与自定义 OpenAI 兼容 Vision 接口。

**下载校验说明：** 每个发布包均包含 `BUILD-INFO.json`（记录源码提交、编译器、构建任务链接与 EXE SHA-256）及合规文档（`LICENSE`、`docs/PRIVACY.md`、`docs/THIRD-PARTY-NOTICES.txt`）；Release 同时提供 `SHA256SUMS.txt`。可在 PowerShell 中核对：

```powershell
Get-FileHash .\LitePaste-v1.1.0-windows-x64-setup.exe -Algorithm SHA256
```

## 核心特性（v1.1）

- **全量快捷键自定义与纯图标悬浮提示**：3 项系统全局热键与 28 项面板内快捷键均支持可视化录制、冲突检测、清空与恢复默认；顶栏、分组栏、卡片与详情页纯图标按钮配备防裁切极速悬浮提示（动态同步最新键位）。

- **全类型历史与富文本冷表**：文本、HTML / RTF 富文本（独立冷表上限 4 MiB，普通粘贴保留排版、`Ctrl+Enter` 纯文本粘贴，详情支持阅读与源码切换）、截图原图与文件列表；支持收藏、独立列表置顶、自定义分组、来源应用筛选及排序切换。
- **混合三引擎图片 OCR**：随包离线 `PP-OCRv5 Mobile`（ONNX Runtime 1.22.0）、Windows 原生离线 OCR（智能消除中日文行内多余空格并保留韩文词距与代码缩进）及可选本地/在线 Vision 接口；图片详情支持状态反馈与一键重识。
- **精细交互与多屏跟随**：支持记住位置、**跟随文本输入光标（Caret）**、跟随鼠标与屏幕居中四种定位模式；支持卡片原生 **OLE 拖出**、**右键上下文菜单**（含 `Shift+F10`）、无焦点面板连续钉住粘贴与 60ms 零竞态即时搜索粘贴。
- **隐私保护与数据韧性**：自动跳过带 Windows 隐私排除标记的内容及主流密码管理器；敏感凭据支持**点击显式揭示**（防投屏悬停泄密）与**跳过不录**（覆盖文本、富文本与自动 OCR）；在线 Vision API Key 采用 Windows DPAPI 加密并与服务 Origin 强绑定。
- **流式加密备份、三态目录切换与损坏自愈**：支持普通 ZIP 与 `Argon2id + XChaCha20-Poly1305` 流式加密备份（`.lpbackup`）、按时间戳保护的合并导入、隔离机器级安全配置的覆盖恢复、原生现代文件夹选择器与三态存储目录切换（迁移当前数据 / 加载已有数据 / 初始化空白库，外置盘离线自动进入临时保护模式防脑裂）以及数据库损坏自动保全自愈。
- **关于与零 PII 脱敏诊断**：内置「关于与诊断」中心（托盘一级菜单直达），实时检查钩子、剪贴板监听、SQLite/FTS5 索引与离线 OCR 资产状态，支持一键复制脱敏诊断报告以及 `--diagnose` / `--safe-mode` 命令行故障排查。
- **无缝生态迁移**：只读幂等导入新版 / 旧版 EcoPaste 历史、分组、置顶、收藏、富文本与备注。

![列表与分组示例（测试数据）](docs/images/list-hover.png)

## 快捷键（默认键位，均可在「偏好设置 → 快捷键」中自定义）

| 快捷键 | 行为 |
| --- | --- |
| Win+V（可自定义） | 显示 / 隐藏面板 |
| Enter | 粘贴当前记录（遵循“仅复制”设置，自动同步未决搜索词） |
| Ctrl+Enter | 纯文本粘贴；文件为路径，图片为 OCR 文字或原图路径 |
| Ctrl+1～9 / Ctrl+0 | 快速粘贴第 1～9 条 / 第 10 条记录 |
| Shift+F10 / 菜单键 | 打开当前记录的右键上下文菜单 |
| Space / Alt+P / Ctrl+Space | 打开详情检视镜，详情内按空格返回（关闭即释放大图内存） |
| Ctrl+C / Ctrl+O | 仅复制 / 执行外延动作（打开链接、发邮件、定位文件、另存图片） |
| Ctrl+D / Ctrl+T | 收藏 / 列表置顶 |
| Ctrl+M | 打开详情并编辑备注 |
| Delete / Ctrl+Backspace | 删除记录（5 分钟多步可撤销；收藏/备注/敏感项删除前确认） |
| Ctrl+Z | 撤销最近一批删除 |
| Ctrl+Q | 切换 全部 / 收藏 范围 |
| ← / → | 循环切换内容类型（搜索框有词时保留光标移动） |
| Tab / Shift+Tab | 正向 / 反向切换自定义分组 |
| Ctrl+N | 新建分组 |
| Ctrl+F | 聚焦搜索框并全选 |
| Ctrl+P | 钉住 / 取消钉住面板窗口 |
| Ctrl+K | 打开快捷键速查 |
| Ctrl+, / Alt+X | 打开或关闭偏好设置 |
| ↑ / ↓ | 上下选择记录 |
| Esc | 依次关闭菜单、确认条、分组条、子页面或隐藏面板 |

### 命令行参数

- 常规启动参数：`--hidden`、`--settings`、`--query <关键词>`、`--light`、`--dark`、`--size <宽x高>`。
- 诊断与安全恢复：
  - `litepaste.exe --diagnose [--diagnose-out report.json]`：无需启动界面或获取单实例锁，只读输出脱敏健康诊断 JSON（不含任何剪贴板正文或隐私路径）。
  - `litepaste.exe --safe-mode`：暂停剪贴板自动采集、后台自动 OCR 与自动更新检查并以可见面板启动，便于故障排查与安全导出备份。
  - `litepaste.exe --instance-id <tag>`：使用隔离互斥量与宿主类名启动独立测试实例（配合 `portable.txt` 用于自动化验收）。

## 隐私、开源合规与许可说明

- **项目许可**：LitePaste 源码基于 [MIT License](LICENSE) 开源，允许个人与商业使用。
- **隐私说明**：详细的数据本地存储边界、离线/在线 OCR 流向、DPAPI 凭据绑定及卸载清理机制见 [docs/PRIVACY.md](docs/PRIVACY.md)。
- **第三方开源声明**：用户界面基于 [Slint](https://slint.dev)（遵循 `Slint Royalty-free Desktop, Mobile, and Web Applications License 2.0`，在应用「关于」页与本页提供官方署名）；离线 OCR 运行库与模型等完整第三方许可证声明见 [docs/THIRD-PARTY-NOTICES.txt](docs/THIRD-PARTY-NOTICES.txt)。

## 构建与验证

安装 Rust stable 工具链（MSVC 或 MinGW GNU）：

```powershell
# MSVC 目标（GitHub Actions 官方构建使用）
rustup target add x86_64-pc-windows-msvc
cargo clippy --locked --target x86_64-pc-windows-msvc --all-targets -- -D warnings
cargo test --locked --target x86_64-pc-windows-msvc
cargo build --locked --release --target x86_64-pc-windows-msvc

# 桌面双缩放 UI 渲染与交互回归测试
$env:SLINT_SCALE_FACTOR = '1.5'
cargo test --locked --target x86_64-pc-windows-msvc -- --ignored --test-threads=1 --nocapture
Remove-Item Env:SLINT_SCALE_FACTOR
```

发布流程与可选 Authenticode 代码签名配置见 [docs/RELEASING.md](docs/RELEASING.md)，历史版本记录见 [CHANGELOG.md](CHANGELOG.md)。
