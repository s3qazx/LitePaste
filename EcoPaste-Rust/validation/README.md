# LitePaste 1.2.0 本机验收

本次验证使用 Windows x64、Rust 1.100.1、`x86_64-pc-windows-gnu` 和锁定的 Cargo 依赖。日期为 2026 年 12 月 21 日至 22 日。截图和样本均来自演示数据或临时测试库。

![Windows 浅色演示面板和深色暂停采集面板](panels.png)

[图像检视与识别抽屉](quicklook.png) · [偏好设置](settings.png) · [万条窗口滚动](scroll.png) · [窗口原始数据](desktop.json) · [压缩包和 OCR 结果](bundle.json)

## 本机结果

| 验证 | 实测结果 |
| --- | --- |
| `cargo clippy --workspace --all-targets --locked --offline -- -D warnings` | 退出码 0 |
| `cargo test --workspace --locked --offline` | 应用 32 项、内核 223 项通过。默认忽略 3 项桌面测试 |
| 独立 Win32 桌面 | 另行运行 Shell 图标资源释放和全局鼠标钩子生命周期，两项通过 |
| Iced 测试界面 | 19 张软件渲染快照，覆盖浅深色、紧凑模式、菜单、七个设置分区及预览。测试比对同一次运行中的连续两帧 |
| Win32 实窗 | 主面板 380×600，预览 680×540，设置 780×560。测得 `WS_EX_NOACTIVATE`、工具窗口及置顶样式。模拟锁屏通知后主窗口被销毁，程序正常退出 |
| 热呼出 | 20 次，中位数 1.508 ms，最慢 2.330 ms。计时从投递唤醒消息到 HWND 可见 |
| 闲置工作集 | 首轮 GPU 渲染后热保留期为 229.36 MiB。隐藏后约 60.079 秒销毁面板，随后三次 Working Set 为 2.82 / 2.84 / 2.84 MiB。该指标包括系统裁剪的效果，不能代替私有内存或显存统计 |
| 销毁后重建 | 自动回退开启时本轮 39.306 ms。初版使用自动 GPU 路径重建约 697 ms，指定 DX12 约 560 ms。未承诺进程首次 GPU 建窗小于 45 ms |
| 一万条卡片视图 | Release 下构建 1,000 次，P50 为 0.0345 ms，P95 为 0.0559 ms，P99 为 0.0832 ms。计时排除 SQLite 和 GPU 绘制 |
| 一万条列表滚动 | 合成文本卡片预热 30 帧后滚动，5.0003 秒记录 1,199 个 Iced 重绘事件，约 239.8 次/秒。记录的是窗口请求重绘的频率，显示器实际呈现帧率未测 |
| 解压后自检 | ZIP 内 12 项、主程序和 5 项 OCR 资产校验成功。诊断与 OCR worker 均正常退出，无数据库残留。ONNX Runtime 1.22.0 配合 PP-OCRv5 将合成图识别为 `LITEPASTE 2026` |

## 复验

从 `EcoPaste-Rust` 执行。测试脚本使用本机 Python 3、pywin32、psutil 与 Pillow。`desktop_probe.py` 使用独立桌面和可写的临时便携副本，分别以演示模式和禁采集模式启动。脚本只向子进程自己的窗口投递消息。

```powershell
$env:ICED_TEST_BACKEND = 'tiny-skia'
cargo test --workspace --locked
cargo build --release --locked --target-dir target/production
cargo test --release --locked --target-dir target/production -p litepaste popup_view_with_ten_thousand_rows -- --nocapture
python tools/desktop_probe.py
python tools/verify_bundle.py dist/LitePaste-v1.2.0-windows-x64.zip
```

`tools/native_tests.py` 的第一个参数为 Cargo 输出的 `litepaste_core-*.exe` 测试二进制路径。`--desktop-only` 跳过系统剪贴板写入。测试子进程还会核对窗口站名称，隔离不成立时拒绝本地剪贴板测试。

## 仍需交互桌面或 CI 验证

- 本机不允许创建独立窗口站。为保留现有系统剪贴板，未运行写入文本、DIB 和文件列表的真实序列号测试。
- 隔离桌面提示 `Alt+X` 注册受限。通过托盘宿主消息打开了偏好设置。未向用户桌面模拟 `Win+V`、中文输入法、跨应用粘贴或 OLE 拖放。
- 敏感项遮罩、缓存限制和过期回调有测试覆盖。未执行显存取证，无法证明所有 GPU 内存都已物理擦除。
- 本地验证覆盖离线 ZIP，不覆盖签名、MSVC、Inno Setup 安装器和在线发布或更新。未执行真实数据的导入、迁移或覆盖恢复。
