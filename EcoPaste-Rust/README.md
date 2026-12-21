# LitePaste 1.2 · Rust 多窗口版

这是按路线 A 实现的 Windows x64 剪贴板管理器。项目目录名为 `EcoPaste-Rust`，程序沿用 `LitePaste` 的应用名、数据格式和单实例标识。可从 EcoPaste 历史库导入记录。桌面界面采用 iced 0.14，文字使用系统字体，图标由本地 SVG 绘制。

## 先试用，再使用真实数据

将 ZIP 完整解压到可写目录，在 `litepaste.exe` 所在目录执行以下命令，即可浏览十条合成样本。演示模式的数据库在程序旁的 `EcoPaste-Rust-demo\`，不注册全局热键、不监听剪贴板、不执行真实粘贴。

```powershell
.\litepaste.exe --demo --light
.\litepaste.exe --demo --dark --settings
```

**正常启动会沿用已有 LitePaste 的历史与配置。** 首次切换版本前，请在原版本导出加密备份，并从托盘退出旧程序。普通启动可能升级数据库结构。不要并行运行两个版本操作同一个数据库。

需要单独试用真实采集时，请将程序解压到新的可写目录，在首次启动前于程序旁创建空文件 `portable.txt`，数据与设置将保存在该目录下的 `data\` 和 `config\`。也请先退出旧版，避免单实例唤醒和快捷键冲突。更换 Windows 用户后，原账号保护的密钥可能无法使用。

## 快速操作

| 目的 | 默认操作 |
| --- | --- |
| 呼出和收起 | `Win+V`。关闭主面板后保留托盘，在托盘菜单中退出 |
| 查找记录 | 输入文字或按 `Ctrl+F`。方向键选记录，左右切类型，`Tab` 和 `Shift+Tab` 切换分组 |
| 粘贴 | 双击或 `Enter`。`Ctrl+Enter` 粘贴纯文本或路径，`Ctrl+C` 仅复制 |
| 快速粘贴 | `Ctrl+1` 至 `Ctrl+0` 对应当前列表前十条，卡片右上角显示实际键位 |
| 检视 | `Space` 开关预览，上下键联动。图片支持适应窗口、1:1、`Ctrl+滚轮` 缩放和 OCR 抽屉 |
| 整理 | `Ctrl+D` 收藏，`Ctrl+T` 置顶，`Ctrl+M` 备注，`Ctrl+N` 新建分组 |
| 撤销 | `Delete` 删除，`Ctrl+Z` 在五分钟内撤销最近删除 |
| 连续粘贴 | `Ctrl+P` 钉住面板，点选记录后在目标窗口粘贴 |
| 设置 | `Alt+X` 打开偏好设置，`Ctrl+K` 打开快捷键页。系统占用的组合键会显示提示，也可直接点齿轮 |

搜索框已有文字时，剪切、复制、删除、撤销及部分方向键优先用于编辑。快捷键页提供 3 个全局键、14 个常用动作、10 个快速粘贴槽和 4 个分类键。点击键帽录制，`Esc` 取消，退格键清除可选项。数字组合保留给对应快速粘贴槽。

## 数据和隐私

- 从“隐私与备份”导出加密备份、合并导入或覆盖恢复。覆盖前会再次确认。导入 EcoPaste 历史也在这个页面。
- 更改存储目录时，“迁移”带走现有数据，“加载”使用目标已有的库，“初始化”建立空库。界面只提供当前目录允许的操作。
- 默认启用本地 PP-OCRv5。随包提供 ONNX Runtime、检测模型、识别模型、方向分类器与字典。若自检失败，检查模型目录以及系统是否具备相应的 Microsoft VC++ x64 运行库。Windows OCR 和自行配置的 Vision 服务也可选。
- 敏感记录默认遮罩。需避免写入磁盘时选择“跳过不录”，并排除密码管理器等应用。数据库与图片默认没有整体加密。详见 [隐私说明](docs/PRIVACY.md) 和 [第三方声明](docs/THIRD-PARTY-NOTICES.txt)。

## 启动和排查

```powershell
.\litepaste.exe --hidden
.\litepaste.exe --settings
.\litepaste.exe --safe-mode
.\litepaste.exe --diagnose --diagnose-out .\diagnose.json
```

`--hidden` 从托盘启动，`--safe-mode` 会暂停采集并打开面板，`--diagnose` 只输出脱敏诊断后退出。使用诊断命令前无需启动主程序。

默认使用 wgpu 并保留 tiny-skia 软件回退。最后一个窗口被销毁后，若上次冷建窗耗时达到 45 ms，下一次会在本进程内优先尝试软件渲染。显式设置 `ICED_BACKEND` 或 `WGPU_BACKEND` 时沿用指定后端。初次 GPU 初始化延时受驱动影响。

## 从源码构建

使用 Windows x64 Rust 工具链，GNU 目标还需要可运行的 `windres`。从本子项目根目录运行。不同工具链的产物目录请按实际情况调整。

```powershell
cargo clippy --workspace --locked --all-targets -- -D warnings
$env:ICED_TEST_BACKEND = 'tiny-skia'
cargo test --workspace --locked
cargo build --release --locked --target-dir target/production
.\target\production\release\litepaste.exe --demo
```

本地打包使用 `.\tools\package-local.ps1 -Assets <已校验的OCR资产目录>`。资产目录需包含 `ocr-manifest.json` 和 `ocr\`。打包脚本核对本项目固定的资源哈希，并在 `dist\` 生成 ZIP、展开目录和 SHA-256 文件。脚本拒绝覆盖已有同名输出，避免误删便携数据。

源码中 `crates/litepaste-core` 管理存储、Win32、剪贴板、OCR、备份和更新。`src/windows` 提供三个独立窗口，`src/widgets` 实现虚拟卡片、筛选、菜单和键帽。`.github` 内含独立仓库使用的 CI 和 Inno Setup 6 安装器模板。在父仓库的子目录内，GitHub 不会自动运行这套工作流。
