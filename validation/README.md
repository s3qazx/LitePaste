# LitePaste 1.2.0 本机验收

**最新版本见 [1.2.1 R3 备注悬停验收](v1.2.1-r3/README.md)。** [R2](v1.2.1-r2/README.md) 记录手动查看备注遮罩内容与同步修复。 [1.2.1 首版](v1.2.1/README.md)记录旧的全局与单条遮罩行为。下文保留 1.2.0 的原始测试记录。

2026 年 12 月 22 日，Windows x64、144 DPI（150%）、Rust 1.100.1。所有截图、OCR 输入和查询用例都来自合成样本。发布目录中的两个包与[验收清单](bundle.json)匹配，未签名，未推送到远端。

![150% 缩放下的浅色演示面板与深色安全模式](panels.png)

## 构建与发布包

| 检查 | 实测结果 |
| --- | --- |
| GNU 交叉检查 | `cargo check --workspace --locked --target x86_64-pc-windows-gnu` 通过。使用 MSVC 宿主及本机同版本 GNU 标准库，避开旧 MinGW 宿主链接器的 `_Unwind_Resume` 缺失 |
| MSVC Clippy | 全工作区、全部目标、`-D warnings` 通过 |
| MSVC 测试 | 前端 59 项、内核 225 项通过，0 失败。`ICED_TEST_BACKEND=tiny-skia`，29 张快照 |
| Windows 专项 | 工作区默认跳过的三项中，单独在独立桌面运行 Shell 图标资源释放和低级鼠标钩子生命周期，两项通过。未运行实际改写剪贴板的一项 |
| Release | MSVC x64、`-C target-feature=+crt-static`，文件和产品版本均为 1.2.0。`dumpbin /dependents` 未列出动态 VC 或 UCRT 依赖。随包 ONNX Runtime DLL 有自己的运行库需求 |
| CLI 和推理 | 编译产物和解压副本均通过诊断字段白名单、脱敏、无新建数据库检查。5 个 OCR 文件的路径、来源、长度和 SHA-256 均已验证。ONNX Runtime 1.22.0 载入 PP-OCRv5 后识别出 `LITEPASTE 2026`，收到 quit 后进程正常结束 |
| 本地打包 | ZIP 内 13 个文件逐个核对，Inno Setup 6.7.3 安装程序的 PE 和版本检查通过，两个文件的 SHA-256 与同一份清单一致 |
| 安装向导 | 独立桌面打开[简体中文许可页面](installer.png)，在首屏取消并确认，退出码 2。没有运行安装、覆盖升级与卸载流程 |

## 窗口与性能

实测使用发布主程序副本。普通桌面共享窗口站剪贴板，因此采集测试之外的桌面探针均使用 `portable.txt`、唯一 `--instance-id`，以及 `--demo` 或 `--safe-mode`。未向用户剪贴板读写内容。测试进程未设置 `ICED_BACKEND` 或 `WGPU_BACKEND`，使用默认 tiny-skia。

| 场景 | 专用内存 | 工作集 |
| --- | ---: | ---: |
| `--demo --light`，图文样本 | 15.51 MiB | 34.41 MiB |
| `--hidden --safe-mode --dark`，尚未打开任何窗口 | 3.92 MiB | 15.68 MiB |
| 上述进程首次唤出图文列表 | 15.95 MiB | 34.52 MiB |

以上为三次采样的中位数。首次呼出到窗口可见用时 66.99 ms，随后打开预览和设置，20 次热呼出中位数为 1.315 ms。最后一次收起时工作集 50.50 MiB，60 秒回收后工作集中位数 2.73 MiB，再次建窗到可见用时 35.507 ms。可见时间不含首帧完成。万行合成列表在 5.005 秒内记录到 337 次重绘，约 67.33 次每秒。详细数值见[桌面记录](desktop.json)。

- 主面板样式已检查 `WS_EX_NOACTIVATE`、`WS_EX_TOOLWINDOW` 和置顶位。独立的 Win32 EDIT 输入框在真实左键拖动顶栏 48 × 36 像素、右下角放大 60 × 42 像素及释放之后始终持有焦点，连续收到 ABC。松开后移动指针，窗口不再跟随。其余边向和负坐标通过单元测试覆盖。
- 安全模式横幅与重试页、设置保存失败、来源胶囊、文件不存在、OCR 状态、Rust 与 JSON 只读拖选均有模拟器覆盖。连续输入五个前缀只执行一次新查询，预览窗口保持原 ID 并切换到首条匹配记录。
- 通过键盘在合成图片菜单中选择“识别文字”，检查高亮位置和未选行的亮度，确认局部重绘没有叠加黑色阴影。`WM_COMMAND(2006)` 使主程序与一个正在运行的内置 OCR 工作进程在 72.60 ms 内都以 0 退出。未启动工作进程的一轮为 71.24 ms。纯托盘启动后立即、0.5 秒、2 秒发出退出指令，耗时分别为 59.69、65.58、58.62 ms。最后查询 `Win32_Process`，主程序、OCR 与安装器均为 0 个。
- [四角与顶边放大图](corners.png)来自 150% 缩放下的 `PrintWindow` 截图，未见异常白边。此方式无法覆盖所有显卡驱动和桌面合成器的外部阴影。

[图片菜单](ocr-menu.png) · [预览与代码选区](quicklook.png) · [深色开关](preferences.png) · [设置窗](settings.png) · [状态反馈](states.png) · [万行滚动](scroll.png)

## 本地复验

先按[构建说明](../docs/RELEASING.md)准备 Release、模型与本地打包产物。Windows 需要 PowerShell 7 及 Python 3，桌面脚本使用 pywin32、psutil 和 Pillow。桌面用例用新目录隔离。下列指令不需要真实历史或 API 密钥。

```powershell
$exe = './target/x86_64-pc-windows-msvc/release/litepaste.exe'
./.github/scripts/windows-smoke.ps1 -Exe $exe
python -B tools/verify_bundle.py dist/LitePaste-v1.2.0-windows-x64.zip
python -B tools/desktop_probe.py
python -B tools/desktop_probe.py --early-exit
python -B tools/desktop_probe.py --ocr-exit
python -B tools/installer_probe.py dist/LitePaste-v1.2.0-windows-x64-setup.exe
```

## 未覆盖的边界

未在用户真实历史上运行新版，未测启用实际采集后的内存。没有在记事本或浏览器执行真实双击、回车粘贴，也没有把代码选区写入系统剪贴板。Win32 EDIT 焦点验证和模拟器消息验证只覆盖对应环节。自绘界面缺少面向屏幕阅读器的完整 Windows UIA 控件树，详见[键盘操作与读屏支持](../docs/accessibility.md)。
