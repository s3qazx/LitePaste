# LitePaste 1.2.1 窗口与隐私验收

2026 年 12 月 22 日在 Windows x64、144 DPI（150%）、默认 tiny-skia 下验证。桌面测试使用独立 Win32 桌面、唯一实例标识和合成数据。所有探针均已正常退出。运行中的 1.2.0 实例及其数据未切换。

![演示库原始画面、重启后恢复全局遮罩、单条临时显示](panels.png)

## 交互

| 场景 | 实测结果 |
| --- | --- |
| 打开设置 | iced 命中测试点齿轮后主面板收起、预览关闭，未触发演示进程退出。真实演示进程使用自定义快捷键打开设置，主面板隐藏、设置为普通层，关设置后正常退出。安全模式下从托盘打开设置同样通过 |
| 侧边停靠 | 面板物理边界为 `[60, 64, 630, 964]`。按空格后预览为 `[648, 109, 1668, 919]`。钉住时设置为 `[648, 94, 1818, 934]`。两者均有 18 像素间隔、0 像素重叠。检查了 `WS_EX_TOPMOST` 和 `GW_HWNDPREV` 链，隐藏面板后设置复原为普通层 |
| 图片另存为 | 在预览上打开系统文件框，验证它高于预览、临时所属窗口置顶且和文件框同线程，随后取消。未保存文件 |
| 键盘与角标 | 默认无角标。独立桌面对钩子转发的 Ctrl 按下、抬起消息分别验图，按下出现、抬起消失。单测覆盖左右 Ctrl、长按 H、自定义键优先和三种角标选项 |
| 手动遮罩 | 在演示库通过菜单遮罩首条文字和图片，重启后检查界面及两条数据库标记，图片缩略图路径为空。单测覆盖取消、去重、文件占用重试、迟到的 OCR 和旧备份恢复 |
| 全局遮罩 | 测试库启用后通过菜单单独显示一条，重启同位置像素恢复到遮罩状态。单测覆盖顶栏按钮、`Ctrl+H`、锁屏、搜索、切换、敏感图片按需读取及预览再次确认 |
| 防捕获 | 分别以启用、关闭配置启动同一演示库，`GetWindowDisplayAffinity` 对主面板、预览、设置均读到 `0x11` 和 `0`。未验证第三方截图、录屏或会议软件的具体行为 |

![Ctrl 角标、深色紧凑遮罩和菜单](controls.png)

![卡片快捷键角标与防截屏设置](preferences.png)

## 构建和运行

- GNU 目标交叉检查、MSVC 全目标 Clippy（`-D warnings`）、MSVC 工作区测试均通过，均使用锁定依赖。73 项前端和 236 项内核测试通过，生成 38 份 iced 快照。默认跳过的三项中，另在独立桌面运行 GDI 释放和鼠标钩子生命周期，两项通过。
- 18 个改动的应用 Rust 文件通过 rustfmt。整包格式检查仍报告未改动的 `build.rs` 和 `crates/litepaste-core/src/icon.rs` 的既有格式差异。
- MSVC x64 Release 静态链接 CRT。文件和产品版本均为 1.2.1。主 EXE 的 `dumpbin /dependents` 未列出动态 VC 或 UCRT 依赖。OCR 模块另带 ONNX Runtime。
- 实机首开面板 63.63 ms，20 次热唤醒中位数 1.27 ms。面板工作集 34.44 MiB，隐藏后保留窗口时 51.45 MiB，60 秒回收后 3 次工作集中位数 2.71 MiB。再次唤醒 34.30 ms。1 万条记录在 5.01 秒内重绘 328 次。详见[桌面测试数据](desktop.json)。
- 在解压副本验证 13 个 ZIP 条目、5 个 OCR 资源、安装器 PE、两个 SHA-256、诊断脱敏与离线推理。PP-OCRv5 识别出 `LITEPASTE 2026`。从菜单触发 OCR 后经托盘退出，子进程退出码 0。详见[打包校验](bundle.json)。
- [简体中文安装向导](installer.png)首屏显示 1.2.1，取消后退出码 2。包未签名，未执行安装、升级、卸载或远程发布。

## 验证边界与复现

独立桌面共享系统剪贴板，因此未执行写入系统剪贴板的专项，也未向真实外部应用粘贴。测试覆盖双击、回车和数字键到达粘贴入口，以及从受保护记录读取原始文本、富文本、图片与路径。独立桌面未模拟物理键鼠输入。实机测试通过应用按键处理路径打开设置等窗口，鼠标按钮用 iced 事件模拟器验证。混合 DPI 和窄屏回退用几何单测覆盖。隔离实例提示 `Alt+X` 被占用，测试时另有 1.2.0 实例在运行，未改动其热键。

使用[发布说明](../../docs/RELEASING.md)中的构建与打包流程后，在仓库根目录运行以下命令。所有演示库均位于 `target/validation`。

```powershell
python -B tools/desktop_probe.py
python -B tools/desktop_probe.py --privacy
python -B tools/desktop_probe.py --dialog
python -B tools/desktop_probe.py --early-exit
python -B tools/desktop_probe.py --ocr-exit
python -B tools/verify_bundle.py dist/LitePaste-v1.2.1-windows-x64.zip
python -B tools/installer_probe.py dist/LitePaste-v1.2.1-windows-x64-setup.exe
```
