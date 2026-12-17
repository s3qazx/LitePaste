# 发布流程（v1.x 商用规范）

1. **版本与合规文档核对**：
   - 同步更新 `Cargo.toml` / `Cargo.lock` 中的 `version` 以及 `CHANGELOG.md` 顶部对应版本章节。
   - 确认 `LICENSE`、`docs/PRIVACY.md` 与 `docs/THIRD-PARTY-NOTICES.txt` 完整且非空（`.github/scripts/package.ps1` 会在打包前执行硬门禁检查）。
   - 提交到 `master` 分支并等待 **Windows CI** 全绿通过（Clippy 零警告、全量单元测试、100% / 150% 双缩放桌面视觉与交互回归、Release 编译、20 轮剪贴板单实例唤醒与 `<35 MiB / <75 MiB` 内存硬门禁、`--diagnose` 冒烟、PP-OCRv5 子进程端到端推理与优雅退出、Inno Setup 6 中英双语安装器构建）。

2. **（可选）商业代码签名配置**：
   - 如需产出带 Windows Authenticode 数字签名的商业发行版，在 CI 环境注入 `LITEPASTE_SIGNTOOL_CMD`（例如调用 Azure Trusted Signing / 硬件证书 `signtool sign /fd SHA256 /tr http://timestamp.digicert.com /td SHA256`）。
   - `package.ps1` 会在计算 `exe_sha256` 及构建 ZIP / Setup 前对 `litepaste.exe` 签名并验证 `Get-AuthenticodeSignature == Valid`，随后对生成的 `*-setup.exe` 签名并写入最终 `SHA256SUMS.txt`。已签名的客户端在后续应用内更新时会自动启用防无签名降级保护。

3. **打标签并触发云端可追溯发布**：

   ```powershell
   git tag -a v1.1.0 -m "LitePaste v1.1.0"
   git push origin v1.1.0
   ```

4. **发布后独立核验**：
   - 标签工作流会自动提取 `CHANGELOG.md` 中当前标签的更新说明创建 GitHub Release，上传便携包 `LitePaste-vX.Y.Z-windows-x64.zip`、中英双语安装器 `LitePaste-vX.Y.Z-windows-x64-setup.exe`、`BUILD-INFO.json` 与 `SHA256SUMS.txt`。
   - 下载 Release 附件后核对 `SHA256SUMS.txt`、`BUILD-INFO.json` 中的源码提交与合规文档清单，并在干净 Windows 环境抽检覆盖升级与卸载保留/清理分支。
