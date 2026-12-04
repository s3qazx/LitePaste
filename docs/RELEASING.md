# 发布流程

1. 更新 `Cargo.toml` / `Cargo.lock` 中的版本及 `CHANGELOG.md`，提交到 `master`。
2. 等待该提交的 **Windows CI** 成功，查看各检查步骤及日志；不要把 queued / in_progress 当成成功。
3. 创建与 Cargo 包版本相同的标签并推送，例如：

   ```powershell
   git tag -a v0.1.0 -m "LitePaste v0.1.0"
   git push origin v0.1.0
   ```

4. 标签运行会重新检出标签源码、验证并构建，通过后创建草稿 Release，上传云端生成的 ZIP、`BUILD-INFO.json` 与 `SHA256SUMS.txt`，最后发布。
5. 核对标签运行成功、Release 的源码提交和下载附件中的 `BUILD-INFO.json` 一致，下载 ZIP 并验证 SHA-256。

失败时在 Actions 中查看 `windows-verification-提交SHA` artifact 的日志。修复代码后用新版本标签发布，不覆盖已发布标签或混入本地 EXE。普通分支推送、PR 或手动运行只生成 Actions artifacts，不发布 Release。

工作流使用 GitHub 自带 `GITHUB_TOKEN`；仅发布 job 有 `contents: write` 权限，不需要个人 Token。首次构建会下载依赖，后续运行缓存 Rust 依赖与目标目录。

`.github/scripts/windows-smoke.ps1` 会写测试剪贴板和测试历史，仅允许在 GitHub Actions 的临时 Windows runner 上运行。它检查启动、20 次单实例唤醒、GDI / USER 趋势和 1.5 秒内退出，不替代实际用户的长期使用验证。
