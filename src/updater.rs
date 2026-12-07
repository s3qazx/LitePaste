use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
use windows::Win32::Networking::WinHttp::*;
use windows::Win32::Storage::FileSystem::{
    MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
};
use windows::Win32::System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE};

const MAX_API_BYTES: usize = 256 * 1024;
const MAX_SUMS_BYTES: usize = 64 * 1024;
const MAX_PACKAGE_BYTES: u64 = 160 * 1024 * 1024;
const MAX_REDIRECT_HOPS: usize = 5;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const DETACHED_PROCESS: u32 = 0x0000_0008;

/// 当前运行安装形态
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallMode {
    /// 由 Inno Setup 安装器安装（同级存在 unins000.exe）
    Installed,
    /// 便携解压运行（可选同级 portable.txt 启用真便携数据目录）
    Portable,
}

impl InstallMode {
    pub fn label(self, portable_data: bool) -> &'static str {
        match (self, portable_data) {
            (Self::Installed, _) => "安装版",
            (Self::Portable, true) => "真便携版",
            (Self::Portable, false) => "便携版",
        }
    }
}

/// 识别当前 EXE 是安装版还是便携版
pub fn detect_install_mode() -> InstallMode {
    let Ok(exe) = std::env::current_exe() else {
        return InstallMode::Portable;
    };
    let Some(dir) = exe.parent() else {
        return InstallMode::Portable;
    };
    detect_install_mode_at(dir)
}

pub(crate) fn detect_install_mode_at(dir: &Path) -> InstallMode {
    if dir.join("unins000.exe").is_file() || dir.join(".installed").is_file() {
        InstallMode::Installed
    } else {
        InstallMode::Portable
    }
}

/// GitHub Release 元数据与可自动安装的资产链接
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub tag: String,
    pub html_url: String,
    pub portable_zip_name: String,
    pub portable_zip_url: Option<String>,
    pub installer_exe_name: String,
    pub installer_exe_url: Option<String>,
    pub checksums_url: Option<String>,
}

impl ReleaseInfo {
    /// 是否具备当前安装形态所需的直接覆盖更新资产（目标包 + SHA256SUMS.txt）
    pub fn can_self_update(&self, mode: InstallMode) -> bool {
        self.checksums_url.is_some()
            && match mode {
                InstallMode::Installed => self.installer_exe_url.is_some(),
                InstallMode::Portable => self.portable_zip_url.is_some(),
            }
    }
}

struct Internet(*mut std::ffi::c_void);
impl Internet {
    fn new(h: *mut std::ffi::c_void) -> Result<Self, String> {
        if h.is_null() {
            Err(windows::core::Error::from_win32().to_string())
        } else {
            Ok(Self(h))
        }
    }
}
impl Drop for Internet {
    fn drop(&mut self) {
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

fn version(raw: &str) -> Option<[u64; 3]> {
    let raw = raw.strip_prefix('v').unwrap_or(raw);
    let mut parts = raw.split('.');
    let v = [
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    ];
    parts.next().is_none().then_some(v)
}

/// 保留向后兼容的精简解析入口（返回 `(tag, html_url)`）
#[cfg_attr(not(test), allow(dead_code))]
pub fn parse_release(bytes: &[u8], current: &str) -> Result<Option<(String, String)>, String> {
    Ok(parse_release_info(bytes, current)?.map(|r| (r.tag, r.html_url)))
}

/// 解析 GitHub Releases API JSON，校验仓库归属、版本号及各安装包白名单 URL
pub fn parse_release_info(bytes: &[u8], current: &str) -> Result<Option<ReleaseInfo>, String> {
    let json: serde_json::Value = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    let tag = json["tag_name"].as_str().ok_or("更新响应缺少版本号")?;
    let url = json["html_url"].as_str().ok_or("更新响应缺少下载页")?;
    if url != format!("https://github.com/s3qazx/LitePaste/releases/tag/{tag}")
        || tag
            .chars()
            .any(|c| !c.is_ascii_digit() && c != 'v' && c != '.')
    {
        return Err("更新地址不属于本仓库".into());
    }
    let latest = version(tag).ok_or("无法识别版本号")?;
    let current = version(current).ok_or("无法识别当前版本号")?;
    if latest <= current {
        return Ok(None);
    }

    let zip_name = format!("LitePaste-{tag}-windows-x64.zip");
    let setup_name = format!("LitePaste-{tag}-windows-x64-setup.exe");
    let prefix = format!("https://github.com/s3qazx/LitePaste/releases/download/{tag}/");

    let mut portable_zip_url = None;
    let mut installer_exe_url = None;
    let mut checksums_url = None;

    if let Some(assets) = json["assets"].as_array() {
        for asset in assets {
            let Some(name) = asset["name"].as_str() else {
                continue;
            };
            let Some(dl) = asset["browser_download_url"].as_str() else {
                continue;
            };
            let expected = format!("{prefix}{name}");
            if dl != expected {
                continue;
            }
            if name == zip_name {
                portable_zip_url = Some(dl.to_string());
            } else if name == setup_name {
                installer_exe_url = Some(dl.to_string());
            } else if name == "SHA256SUMS.txt" {
                checksums_url = Some(dl.to_string());
            }
        }
    }

    Ok(Some(ReleaseInfo {
        tag: tag.into(),
        html_url: url.into(),
        portable_zip_name: zip_name,
        portable_zip_url,
        installer_exe_name: setup_name,
        installer_exe_url,
        checksums_url,
    }))
}

/// 查询本仓库最新正式 Release（不自动下载）
pub fn check_latest() -> Result<Option<ReleaseInfo>, String> {
    unsafe {
        let agent: Vec<u16> = format!("LitePaste/{}", env!("CARGO_PKG_VERSION"))
            .encode_utf16()
            .chain(Some(0))
            .collect();
        let session = Internet::new(WinHttpOpen(
            PCWSTR(agent.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            None,
            None,
            0,
        ))?;
        WinHttpSetTimeouts(session.0, 5000, 5000, 5000, 10_000).map_err(|e| e.to_string())?;
        let conn = Internet::new(WinHttpConnect(session.0, w!("api.github.com"), 443, 0))?;
        let request = Internet::new(WinHttpOpenRequest(
            conn.0,
            w!("GET"),
            w!("/repos/s3qazx/LitePaste/releases/latest"),
            None,
            None,
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        ))?;
        // 禁止重定向，避免网络请求离开固定的 GitHub API。
        WinHttpSetOption(
            Some(request.0),
            WINHTTP_OPTION_DISABLE_FEATURE,
            Some(&WINHTTP_DISABLE_REDIRECTS.to_le_bytes()),
        )
        .map_err(|e| e.to_string())?;
        WinHttpSendRequest(request.0, None, None, 0, 0, 0).map_err(|e| e.to_string())?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut()).map_err(|e| e.to_string())?;
        let mut status = 0u32;
        let mut len = 4;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            None,
            Some((&mut status as *mut u32).cast()),
            &mut len,
            std::ptr::null_mut(),
        )
        .map_err(|e| e.to_string())?;
        if status != 200 {
            return Err(format!("检查更新失败：HTTP {status}"));
        }
        let mut body = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            let mut n = 0;
            WinHttpReadData(request.0, chunk.as_mut_ptr().cast(), chunk.len() as u32, &mut n)
                .map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            if body.len() + n as usize > MAX_API_BYTES {
                return Err("更新响应超过 256 KiB".into());
            }
            body.extend_from_slice(&chunk[..n as usize]);
        }
        parse_release_info(&body, env!("CARGO_PKG_VERSION"))
    }
}

/// 严格校验 GitHub 官方发布附件 HTTPS 域名白名单（防开放重定向与劫持）
pub(crate) fn parse_allowed_github_https_url(raw: &str) -> Result<(String, u16, String), String> {
    let trimmed = raw.trim();
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("下载地址包含非法字符".into());
    }
    let rest = trimmed
        .strip_prefix("https://")
        .ok_or("安全限制：更新下载仅允许 HTTPS 协议")?;
    let (authority, path) = match rest.find(['/', '?']) {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    if authority.contains('@') || path.contains('#') {
        return Err("下载地址格式不被允许".into());
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (
            h.to_ascii_lowercase(),
            p.parse::<u16>().map_err(|_| "下载端口无效")?,
        ),
        None => (authority.to_ascii_lowercase(), 443),
    };
    if port != 443 {
        return Err("安全限制：更新下载仅允许 443 端口".into());
    }
    let allowed = matches!(
        host.as_str(),
        "github.com"
            | "objects.githubusercontent.com"
            | "release-assets.githubusercontent.com"
            | "raw.githubusercontent.com"
    );
    if !allowed {
        return Err(format!("安全限制：拒绝从非官方域名下载（{host}）"));
    }
    Ok((host, port, path.to_string()))
}

/// 解析 `SHA256SUMS.txt` 并提取指定文件名的 64 位小写十六进制 SHA-256
pub(crate) fn find_expected_sha256(sums_text: &str, file_name: &str) -> Result<String, String> {
    for raw_line in sums_text.lines() {
        let line = raw_line.trim_start_matches('\u{feff}').trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(hash) = parts.next() else { continue };
        let Some(name) = parts.next() else { continue };
        let clean_name = name.trim_start_matches('*');
        if clean_name.eq_ignore_ascii_case(file_name) {
            if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(format!("SHA256SUMS.txt 中 {file_name} 的哈希格式无效"));
            }
            return Ok(hash.to_ascii_lowercase());
        }
    }
    Err(format!("SHA256SUMS.txt 中缺少 {file_name} 的校验记录"))
}

/// 带逐跳官方白名单重定向校验的 WinHTTP 流式下载，返回文件真实 SHA-256（小写 hex）
fn download_github_file<F>(
    initial_url: &str,
    dest: &Path,
    max_bytes: u64,
    mut on_progress: F,
) -> Result<String, String>
where
    F: FnMut(u64, u64),
{
    let mut current_url = initial_url.to_string();
    for _hop in 0..=MAX_REDIRECT_HOPS {
        let (host, port, path) = parse_allowed_github_https_url(&current_url)?;
        unsafe {
            let agent: Vec<u16> = format!("LitePaste/{}", env!("CARGO_PKG_VERSION"))
                .encode_utf16()
                .chain(Some(0))
                .collect();
            let session = Internet::new(WinHttpOpen(
                PCWSTR(agent.as_ptr()),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                None,
                None,
                0,
            ))?;
            WinHttpSetTimeouts(session.0, 10_000, 15_000, 30_000, 120_000)
                .map_err(|e| format!("设置下载超时失败: {e}"))?;
            let host_w: Vec<u16> = host.encode_utf16().chain(Some(0)).collect();
            let path_w: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
            let conn = Internet::new(WinHttpConnect(session.0, PCWSTR(host_w.as_ptr()), port, 0))?;
            let request = Internet::new(WinHttpOpenRequest(
                conn.0,
                w!("GET"),
                PCWSTR(path_w.as_ptr()),
                None,
                None,
                std::ptr::null(),
                WINHTTP_FLAG_SECURE,
            ))?;
            // 手动逐跳校验重定向域名，绝不放任任意跳转
            WinHttpSetOption(
                Some(request.0),
                WINHTTP_OPTION_DISABLE_FEATURE,
                Some(&WINHTTP_DISABLE_REDIRECTS.to_le_bytes()),
            )
            .map_err(|e| e.to_string())?;
            WinHttpSendRequest(request.0, None, None, 0, 0, 0)
                .map_err(|e| format!("发起下载请求失败: {e}"))?;
            WinHttpReceiveResponse(request.0, std::ptr::null_mut())
                .map_err(|e| format!("接收下载响应失败: {e}"))?;

            let mut status = 0u32;
            let mut len = 4u32;
            WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                None,
                Some((&mut status as *mut u32).cast()),
                &mut len,
                std::ptr::null_mut(),
            )
            .map_err(|e| e.to_string())?;

            if matches!(status, 301 | 302 | 303 | 307 | 308) {
                let location = query_header_string(request.0, WINHTTP_QUERY_LOCATION)?;
                current_url = if location.starts_with('/') {
                    format!("https://{host}{location}")
                } else {
                    location
                };
                continue;
            }
            if status != 200 {
                return Err(format!("下载失败：HTTP {status}"));
            }

            let total_bytes = query_header_string(request.0, WINHTTP_QUERY_CONTENT_LENGTH)
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok())
                .unwrap_or(0);
            if total_bytes > max_bytes {
                return Err("下载文件体积超过安全上限".into());
            }

            let mut out = BufWriter::new(
                File::create(dest).map_err(|e| format!("创建下载临时文件失败: {e}"))?,
            );
            let mut hasher = Sha256::new();
            let mut downloaded = 0u64;
            let mut buf = [0u8; 65536];
            let mut last_tick = Instant::now();
            loop {
                let mut n = 0u32;
                WinHttpReadData(request.0, buf.as_mut_ptr().cast(), buf.len() as u32, &mut n)
                    .map_err(|e| format!("读取下载流失败: {e}"))?;
                if n == 0 {
                    break;
                }
                downloaded += n as u64;
                if downloaded > max_bytes {
                    drop(out);
                    let _ = fs::remove_file(dest);
                    return Err("下载文件体积超过安全上限".into());
                }
                let slice = &buf[..n as usize];
                hasher.update(slice);
                out.write_all(slice)
                    .map_err(|e| format!("写入下载文件失败: {e}"))?;
                if last_tick.elapsed() >= Duration::from_millis(120) {
                    on_progress(downloaded, total_bytes);
                    last_tick = Instant::now();
                }
            }
            out.flush().map_err(|e| e.to_string())?;
            on_progress(downloaded, total_bytes.max(downloaded));
            let digest = hasher.finalize();
            let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
            return Ok(hex);
        }
    }
    Err("下载重定向次数过多".into())
}

unsafe fn query_header_string(request: *mut std::ffi::c_void, query: u32) -> Result<String, String> {
    let mut byte_len = 0u32;
    let _ = WinHttpQueryHeaders(request, query, None, None, &mut byte_len, std::ptr::null_mut());
    if byte_len == 0 || byte_len > 16384 {
        return Err("响应头缺失或超长".into());
    }
    let mut wide = vec![0u16; (byte_len as usize).div_ceil(2)];
    WinHttpQueryHeaders(
        request,
        query,
        None,
        Some(wide.as_mut_ptr().cast()),
        &mut byte_len,
        std::ptr::null_mut(),
    )
    .map_err(|e| format!("读取响应头失败: {e}"))?;
    let end = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
    Ok(String::from_utf16_lossy(&wide[..end]))
}

/// 准备完成的待执行更新句柄（校验通过后触发重启/覆盖）
pub enum PreparedUpdate {
    Installer {
        setup_exe: PathBuf,
    },
    Portable {
        helper_exe: PathBuf,
        target_dir: PathBuf,
        staged_dir: PathBuf,
        tag: String,
    },
}

/// 下载、强制 SHA-256 校验并暂存更新包（绝不修改当前运行目录，确认全部校验通过后才返回执行句柄）
pub fn download_and_prepare_update<F>(
    release: &ReleaseInfo,
    mode: InstallMode,
    mut on_status: F,
) -> Result<PreparedUpdate, String>
where
    F: FnMut(String),
{
    let sums_url = release
        .checksums_url
        .as_deref()
        .ok_or("该版本缺少 SHA256SUMS.txt 校验文件，请前往下载页手动更新")?;
    let current_exe = std::env::current_exe().map_err(|e| format!("无法定位当前程序路径: {e}"))?;
    let target_dir = current_exe
        .parent()
        .ok_or("无法定位程序所在目录")?
        .to_path_buf();

    if mode == InstallMode::Portable {
        probe_writable_dir(&target_dir)?;
    }

    let work_dir = create_update_temp_dir()?;
    let result = (|| -> Result<PreparedUpdate, String> {
        on_status("正在下载 SHA256SUMS.txt 校验清单…".into());
        let sums_path = work_dir.join("SHA256SUMS.txt");
        let _ = download_github_file(sums_url, &sums_path, MAX_SUMS_BYTES as u64, |_, _| {})?;
        let sums_text =
            fs::read_to_string(&sums_path).map_err(|e| format!("读取校验清单失败: {e}"))?;

        match mode {
            InstallMode::Installed => {
                let setup_url = release
                    .installer_exe_url
                    .as_deref()
                    .ok_or("该版本未提供安装器包，请前往下载页获取")?;
                let expected = find_expected_sha256(&sums_text, &release.installer_exe_name)?;
                let setup_path = work_dir.join(&release.installer_exe_name);
                let tag = release.tag.clone();
                let actual = download_github_file(
                    setup_url,
                    &setup_path,
                    MAX_PACKAGE_BYTES,
                    |done, total| {
                        on_status(format_download_progress(&tag, done, total));
                    },
                )?;
                if actual != expected {
                    let _ = fs::remove_file(&setup_path);
                    return Err("安装器 SHA-256 校验不匹配，已删除文件并中止更新".into());
                }
                verify_pe_header(&setup_path)?;
                on_status("校验通过，正在启动安装器覆盖升级…".into());
                Ok(PreparedUpdate::Installer {
                    setup_exe: setup_path,
                })
            }
            InstallMode::Portable => {
                let zip_url = release
                    .portable_zip_url
                    .as_deref()
                    .ok_or("该版本未提供便携压缩包，请前往下载页获取")?;
                let expected = find_expected_sha256(&sums_text, &release.portable_zip_name)?;
                let zip_path = work_dir.join(&release.portable_zip_name);
                let tag = release.tag.clone();
                let actual = download_github_file(
                    zip_url,
                    &zip_path,
                    MAX_PACKAGE_BYTES,
                    |done, total| {
                        on_status(format_download_progress(&tag, done, total));
                    },
                )?;
                if actual != expected {
                    let _ = fs::remove_file(&zip_path);
                    return Err("便携包 SHA-256 校验不匹配，已删除文件并中止更新".into());
                }
                on_status("校验通过，正在安全解压更新包…".into());
                let staged_dir = work_dir.join("staged");
                unpack_portable_release_zip(&zip_path, &staged_dir)?;
                let helper_exe = work_dir.join("litepaste-updater.exe");
                fs::copy(&current_exe, &helper_exe)
                    .map_err(|e| format!("准备临时更新器失败: {e}"))?;
                on_status("准备就绪，即将退出旧版并完成原地覆盖…".into());
                Ok(PreparedUpdate::Portable {
                    helper_exe,
                    target_dir,
                    staged_dir,
                    tag: release.tag.clone(),
                })
            }
        }
    })();

    if result.is_err() {
        let _ = fs::remove_dir_all(&work_dir);
    }
    result
}

/// 启动外部更新进程（调用方随后必须立即关闭 OCR Worker 与主事件循环退出）
pub fn spawn_prepared_update(prepared: PreparedUpdate) -> Result<(), String> {
    match prepared {
        PreparedUpdate::Installer { setup_exe } => {
            Command::new(&setup_exe)
                .args([
                    "/SILENT",
                    "/SP-",
                    "/CLOSEAPPLICATIONS",
                    "/RESTARTAPPLICATIONS",
                    "/NORESTART",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(DETACHED_PROCESS)
                .spawn()
                .map_err(|e| format!("启动安装器失败: {e}"))?;
            Ok(())
        }
        PreparedUpdate::Portable {
            helper_exe,
            target_dir,
            staged_dir,
            tag,
        } => {
            Command::new(&helper_exe)
                .args([
                    "--apply-update",
                    "--pid",
                    &std::process::id().to_string(),
                    "--target",
                    &target_dir.to_string_lossy(),
                    "--staged",
                    &staged_dir.to_string_lossy(),
                    "--tag",
                    &tag,
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS)
                .spawn()
                .map_err(|e| format!("启动便携覆盖更新器失败: {e}"))?;
            Ok(())
        }
    }
}

/// 便携版临时更新器入口（`litepaste-updater.exe --apply-update ...`）：
/// 等待原主进程退出 -> 事务性备份/替换 `litepaste.exe` 与 `ocr/`（保留用户自定义模型与数据）-> 失败自动回滚 -> 拉起新版。
pub fn run_apply_update_cli(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let arg_val = |flag: &str| -> Option<String> {
        args.iter()
            .position(|a| a == flag)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let parent_pid = arg_val("--pid")
        .and_then(|s| s.parse::<u32>().ok())
        .ok_or("缺少 --pid")?;
    let target_dir = PathBuf::from(arg_val("--target").ok_or("缺少 --target")?);
    let staged_dir = PathBuf::from(arg_val("--staged").ok_or("缺少 --staged")?);
    let tag = arg_val("--tag").unwrap_or_default();

    wait_for_pid_exit(parent_pid, Duration::from_secs(12));
    // 给 OS 极短时间释放刚退出进程的句柄（含 onnxruntime.dll）
    thread::sleep(Duration::from_millis(200));

    match apply_portable_swap(&target_dir, &staged_dir) {
        Ok(()) => {
            let new_exe = target_dir.join("litepaste.exe");
            let mut cmd = Command::new(&new_exe);
            cmd.arg("--wait-prev");
            if !tag.is_empty() {
                cmd.arg("--updated").arg(&tag);
            }
            let _ = cmd
                .current_dir(&target_dir)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(DETACHED_PROCESS)
                .spawn();
            Ok(())
        }
        Err(err) => {
            // 事务已自动回滚至旧版，重新拉起旧版并附带简短失败提示，避免用户失去剪贴板工具
            let old_exe = target_dir.join("litepaste.exe");
            if old_exe.is_file() {
                let short_err: String = err.chars().take(120).collect();
                let _ = Command::new(&old_exe)
                    .arg("--wait-prev")
                    .arg("--update-failed")
                    .arg(short_err)
                    .current_dir(&target_dir)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .creation_flags(DETACHED_PROCESS)
                    .spawn();
            }
            Ok(())
        }
    }
}

/// 清理历史遗留在 `%TEMP%` 中的 `litepaste-update-*` 临时目录（由新版启动后顺手回收）
pub fn cleanup_stale_update_temp_dirs() {
    let temp = std::env::temp_dir();
    let Ok(entries) = fs::read_dir(&temp) else {
        return;
    };
    let my_pid_prefix = format!("litepaste-update-{}-", std::process::id());
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with("litepaste-update-") && !name.starts_with(&my_pid_prefix) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// 便携目录原地覆盖（可单测）：先备份 `.old` 再替换，任何关键步骤失败则全量回滚，并保留用户自定义模型子目录
pub(crate) fn apply_portable_swap(target_dir: &Path, staged_dir: &Path) -> Result<(), String> {
    let staged_exe = staged_dir.join("litepaste.exe");
    verify_pe_header(&staged_exe)?;

    let target_exe = target_dir.join("litepaste.exe");
    let backup_exe = target_dir.join("litepaste.exe.old");
    let target_ocr = target_dir.join("ocr");
    let backup_ocr = target_dir.join("ocr.old");
    let staged_ocr = staged_dir.join("ocr");

    let mut exe_backed_up = false;
    let mut ocr_backed_up = false;

    let result: Result<(), String> = (|| {
        // 1. 重命名旧主程序（带短暂重试防杀软/文件锁瞬时占用）
        if target_exe.exists() {
            retry_fs_op(|| atomic_replace(&target_exe, &backup_exe))?;
            exe_backed_up = true;
        }
        // 2. 放入新主程序
        copy_file_flush(&staged_exe, &target_exe)?;

        // 3. 覆盖随包 ocr/ 目录，同时保留用户自行放进 ocr/models/ 的自定义子目录
        if staged_ocr.is_dir() {
            if target_ocr.exists() {
                if backup_ocr.exists() {
                    let _ = fs::remove_dir_all(&backup_ocr);
                }
                retry_fs_op(|| fs::rename(&target_ocr, &backup_ocr).map_err(|e| e.to_string()))?;
                ocr_backed_up = true;
            }
            copy_dir_recursive(&staged_ocr, &target_ocr)?;
            if ocr_backed_up {
                preserve_custom_ocr_models(&backup_ocr, &target_ocr);
            }
        }

        // 4. 顺手同步文档与溯源清单（非关键文件，失败不回滚主程序）
        for file in ["README.md", "CHANGELOG.md", "BUILD-INFO.json"] {
            let src = staged_dir.join(file);
            if src.is_file() {
                let _ = copy_file_flush(&src, &target_dir.join(file));
            }
        }
        let staged_docs = staged_dir.join("docs");
        if staged_docs.is_dir() {
            let _ = copy_dir_recursive(&staged_docs, &target_dir.join("docs"));
        }
        Ok(())
    })();

    if let Err(err) = result {
        // 自动回滚
        if exe_backed_up && backup_exe.is_file() {
            let _ = retry_fs_op(|| atomic_replace(&backup_exe, &target_exe));
        }
        if ocr_backed_up && backup_ocr.is_dir() {
            let _ = fs::remove_dir_all(&target_ocr);
            let _ = retry_fs_op(|| fs::rename(&backup_ocr, &target_ocr).map_err(|e| e.to_string()));
        }
        return Err(err);
    }

    let _ = fs::remove_file(&backup_exe);
    if backup_ocr.exists() {
        let _ = fs::remove_dir_all(&backup_ocr);
    }
    Ok(())
}

/// 升级覆盖随包 `ocr/` 时，自动将用户自行添加到旧 `ocr/models/` 下的非默认模型子目录保留回新目录
fn preserve_custom_ocr_models(old_ocr: &Path, new_ocr: &Path) {
    let old_models = old_ocr.join("models");
    let new_models = new_ocr.join("models");
    let Ok(entries) = fs::read_dir(&old_models) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let dest = new_models.join(&name);
        if dest.exists() {
            // 默认随包目录（如 ppocr-v5-mobile）使用新版覆盖，不从旧版回拷
            continue;
        }
        if let Ok(ft) = entry.file_type() {
            if ft.is_dir() {
                let _ = copy_dir_recursive(&entry.path(), &dest);
            } else if ft.is_file() {
                let _ = copy_file_flush(&entry.path(), &dest);
            }
        }
    }
}

/// 安全解压官方便携 ZIP（反路径穿越、禁符号链接、仅放行白名单发布文件）
pub(crate) fn unpack_portable_release_zip(zip_path: &Path, staged_dir: &Path) -> Result<(), String> {
    let file = File::open(zip_path).map_err(|e| format!("打开更新压缩包失败: {e}"))?;
    let mut archive =
        zip::ZipArchive::new(BufReader::new(file)).map_err(|e| format!("解析更新 ZIP 失败: {e}"))?;
    fs::create_dir_all(staged_dir).map_err(|e| e.to_string())?;

    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|e| e.to_string())?;
        if entry.is_dir() {
            continue;
        }
        if entry.unix_mode().is_some_and(|m| m & 0o170000 == 0o120000) {
            return Err("安全限制：更新包不允许包含符号链接".into());
        }
        let enclosed = entry
            .enclosed_name()
            .ok_or("安全限制：更新包包含非法穿越路径")?
            .to_path_buf();
        let comps: Vec<String> = enclosed
            .components()
            .filter_map(|c| match c {
                Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect();
        if comps.is_empty() {
            continue;
        }
        // 剥离便携 ZIP 的单层顶层目录 `LitePaste-vX.Y.Z-windows-x64/`
        let rel_comps: &[String] = if comps.len() >= 2
            && comps[0].starts_with("LitePaste-")
            && comps[0].ends_with("-windows-x64")
        {
            &comps[1..]
        } else {
            &comps[..]
        };
        if !is_allowed_release_relpath(rel_comps) {
            return Err(format!(
                "安全限制：更新包包含白名单之外的文件（{}）",
                rel_comps.join("/")
            ));
        }
        let mut dest = staged_dir.to_path_buf();
        for seg in rel_comps {
            dest.push(seg);
        }
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let mut out = File::create(&dest).map_err(|e| e.to_string())?;
        io::copy(&mut entry, &mut out).map_err(|e| e.to_string())?;
    }

    let exe = staged_dir.join("litepaste.exe");
    verify_pe_header(&exe)?;
    Ok(())
}

fn is_allowed_release_relpath(parts: &[String]) -> bool {
    let Some(first) = parts.first().map(String::as_str) else {
        return false;
    };
    if parts.len() == 1 {
        return matches!(
            first,
            "litepaste.exe" | "README.md" | "CHANGELOG.md" | "BUILD-INFO.json"
        );
    }
    matches!(first, "ocr" | "docs")
}

fn verify_pe_header(path: &Path) -> Result<(), String> {
    use std::io::Seek;
    if !path.is_file() {
        return Err(format!("更新包缺少必要文件：{}", path.display()));
    }
    let mut file = File::open(path).map_err(|e| format!("校验可执行文件头失败: {e}"))?;
    let mut dos = [0u8; 64];
    file.read_exact(&mut dos)
        .map_err(|_| "校验失败：更新包内的可执行文件头不完整".to_string())?;
    if &dos[0..2] != b"MZ" {
        return Err("校验失败：更新包内的可执行文件格式无效".into());
    }
    let pe_offset = u32::from_le_bytes([dos[60], dos[61], dos[62], dos[63]]) as u64;
    if !(64..=1024 * 1024).contains(&pe_offset) {
        return Err("校验失败：PE 文件头偏移异常".into());
    }
    file.seek(io::SeekFrom::Start(pe_offset))
        .map_err(|_| "校验失败：无法定位 PE 签名".to_string())?;
    let mut pe_hdr = [0u8; 6];
    file.read_exact(&mut pe_hdr)
        .map_err(|_| "校验失败：缺少有效的 Windows PE 签名".to_string())?;
    let machine = u16::from_le_bytes([pe_hdr[4], pe_hdr[5]]);
    // 兼容 64 位主程序 (AMD64=0x8664) 与 32 位 Inno Setup 安装器外壳 (I386=0x014C)
    if &pe_hdr[0..4] != b"PE\0\0" || !matches!(machine, 0x8664 | 0x014C) {
        return Err("校验失败：更新包内可执行文件并非合法 Windows PE".into());
    }
    Ok(())
}

fn probe_writable_dir(dir: &Path) -> Result<(), String> {
    let probe = dir.join(format!(".litepaste-update-probe-{}", std::process::id()));
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .map_err(|_| "当前程序目录无写入权限（如 Program Files），请改用安装器或以管理员身份运行")?;
    drop(file);
    let _ = fs::remove_file(&probe);
    Ok(())
}

fn create_update_temp_dir() -> Result<PathBuf, String> {
    let base = std::env::temp_dir();
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let dir = base.join(format!("litepaste-update-{}-{ts}", std::process::id()));
    fs::create_dir_all(&dir).map_err(|e| format!("创建更新临时目录失败: {e}"))?;
    Ok(dir)
}

fn format_download_progress(tag: &str, done: u64, total: u64) -> String {
    let done_mb = done as f64 / (1024.0 * 1024.0);
    if total > 0 {
        let total_mb = total as f64 / (1024.0 * 1024.0);
        let pct = ((done as f64 / total as f64) * 100.0).min(100.0);
        format!("正在下载 {tag}：{done_mb:.1} / {total_mb:.1} MB（{pct:.0}%）")
    } else {
        format!("正在下载 {tag}：{done_mb:.1} MB…")
    }
}

fn wait_for_pid_exit(pid: u32, timeout: Duration) {
    unsafe {
        if let Ok(handle) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            let ms = timeout.as_millis().min(u32::MAX as u128) as u32;
            let _ = WaitForSingleObject(handle, ms) == WAIT_OBJECT_0;
            let _ = CloseHandle(handle);
        }
    }
}

fn atomic_replace(src: &Path, dest: &Path) -> Result<(), String> {
    let a: Vec<u16> = src.as_os_str().encode_wide().chain(Some(0)).collect();
    let b: Vec<u16> = dest.as_os_str().encode_wide().chain(Some(0)).collect();
    unsafe {
        MoveFileExW(
            PCWSTR(a.as_ptr()),
            PCWSTR(b.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    }
    .map_err(|e| e.to_string())
}

fn retry_fs_op<F>(mut op: F) -> Result<(), String>
where
    F: FnMut() -> Result<(), String>,
{
    let mut last_err = String::new();
    for _ in 0..20 {
        match op() {
            Ok(()) => return Ok(()),
            Err(e) => {
                last_err = e;
                thread::sleep(Duration::from_millis(150));
            }
        }
    }
    Err(last_err)
}

fn copy_file_flush(src: &Path, dest: &Path) -> Result<(), String> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let mut input = File::open(src).map_err(|e| e.to_string())?;
    let mut out = File::create(dest).map_err(|e| e.to_string())?;
    io::copy(&mut input, &mut out).map_err(|e| e.to_string())?;
    out.sync_all().map_err(|e| e.to_string())
}

fn copy_dir_recursive(src: &Path, dest: &Path) -> Result<(), String> {
    fs::create_dir_all(dest).map_err(|e| e.to_string())?;
    for entry in fs::read_dir(src).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let ft = entry.file_type().map_err(|e| e.to_string())?;
        let target = dest.join(entry.file_name());
        if ft.is_dir() {
            copy_dir_recursive(&entry.path(), &target)?;
        } else if ft.is_file() {
            copy_file_flush(&entry.path(), &target)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_and_url_allowlist() {
        assert!(version("v0.5.0") < version("0.5.1"));
        assert!(version("0.5.1") < version("1.0.0"));
        assert!(version("0.5.0.beta").is_none());
        let response = |url| {
            serde_json::json!({
                "tag_name": "v0.7.0",
                "html_url": url,
                "assets": [
                    {
                        "name": "LitePaste-v0.7.0-windows-x64.zip",
                        "browser_download_url": "https://github.com/s3qazx/LitePaste/releases/download/v0.7.0/LitePaste-v0.7.0-windows-x64.zip"
                    },
                    {
                        "name": "LitePaste-v0.7.0-windows-x64-setup.exe",
                        "browser_download_url": "https://github.com/s3qazx/LitePaste/releases/download/v0.7.0/LitePaste-v0.7.0-windows-x64-setup.exe"
                    },
                    {
                        "name": "SHA256SUMS.txt",
                        "browser_download_url": "https://github.com/s3qazx/LitePaste/releases/download/v0.7.0/SHA256SUMS.txt"
                    }
                ]
            })
            .to_string()
        };
        let info = parse_release_info(
            response("https://github.com/s3qazx/LitePaste/releases/tag/v0.7.0").as_bytes(),
            "0.6.1",
        )
        .unwrap()
        .unwrap();
        assert!(info.can_self_update(InstallMode::Portable));
        assert!(info.can_self_update(InstallMode::Installed));
        assert!(parse_release(
            response("https://github.com/s3qazx/LitePaste/releases/tag/v0.7.0").as_bytes(),
            "0.6.1"
        )
        .unwrap()
        .is_some());

        for url in [
            "https://evil.test/releases/tag/v0.7.0",
            "https://github.com/s3qazx/LitePaste.evil/releases/",
            "https://github.com/s3qazx/LitePaste/../evil/",
            "https://github.com/s3qazx/LitePaste/releases/../../evil",
        ] {
            assert!(parse_release(response(url).as_bytes(), "0.6.1").is_err());
        }
    }

    #[test]
    fn github_download_host_allowlist_and_sha256_sums() {
        assert!(parse_allowed_github_https_url(
            "https://github.com/s3qazx/LitePaste/releases/download/v0.7.0/LitePaste-v0.7.0-windows-x64.zip"
        )
        .is_ok());
        assert!(parse_allowed_github_https_url(
            "https://objects.githubusercontent.com/github-production-release-asset/abc"
        )
        .is_ok());
        assert!(parse_allowed_github_https_url(
            "https://release-assets.githubusercontent.com/github-production-release-asset/abc"
        )
        .is_ok());
        assert!(parse_allowed_github_https_url("http://github.com/s3qazx/LitePaste").is_err());
        assert!(parse_allowed_github_https_url("https://evil.com/LitePaste.zip").is_err());
        assert!(parse_allowed_github_https_url("https://github.com:8443/a").is_err());

        let sums = format!(
            "{}  LitePaste-v0.7.0-windows-x64.zip\n{}  LitePaste-v0.7.0-windows-x64-setup.exe\n",
            "a".repeat(64),
            "b".repeat(64)
        );
        assert_eq!(
            find_expected_sha256(&sums, "LitePaste-v0.7.0-windows-x64.zip").unwrap(),
            "a".repeat(64)
        );
        assert_eq!(
            find_expected_sha256(&sums, "LitePaste-v0.7.0-windows-x64-setup.exe").unwrap(),
            "b".repeat(64)
        );
        assert!(find_expected_sha256(&sums, "missing.zip").is_err());
    }

    fn fake_valid_pe(tag: &[u8]) -> Vec<u8> {
        let mut buf = vec![0u8; 128];
        buf[0..2].copy_from_slice(b"MZ");
        buf[60..64].copy_from_slice(&64u32.to_le_bytes());
        buf[64..68].copy_from_slice(b"PE\0\0");
        buf[68..70].copy_from_slice(&0x8664u16.to_le_bytes());
        buf.extend_from_slice(tag);
        buf
    }

    #[test]
    fn portable_zip_unpack_swap_and_custom_model_preservation() {
        let base = std::env::temp_dir().join(format!("litepaste-swap-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let target = base.join("app");
        let staged = base.join("staged");
        fs::create_dir_all(target.join("ocr/models/ppocr-v5-mobile")).unwrap();
        fs::create_dir_all(target.join("ocr/models/my-custom-v5")).unwrap();
        let old_pe = fake_valid_pe(b"old-binary");
        let new_pe = fake_valid_pe(b"new-binary");
        fs::write(target.join("litepaste.exe"), &old_pe).unwrap();
        fs::write(target.join("portable.txt"), b"1").unwrap();
        fs::write(target.join("ocr/onnxruntime.dll"), b"old-ort").unwrap();
        fs::write(target.join("ocr/models/ppocr-v5-mobile/det.onnx"), b"old-det").unwrap();
        fs::write(target.join("ocr/models/my-custom-v5/det.onnx"), b"custom-det").unwrap();

        let zip_path = base.join("LitePaste-v0.7.0-windows-x64.zip");
        {
            let mut z = zip::ZipWriter::new(File::create(&zip_path).unwrap());
            let opt = zip::write::SimpleFileOptions::default();
            z.start_file("LitePaste-v0.7.0-windows-x64/litepaste.exe", opt).unwrap();
            z.write_all(&new_pe).unwrap();
            z.start_file("LitePaste-v0.7.0-windows-x64/ocr/onnxruntime.dll", opt).unwrap();
            z.write_all(b"new-ort").unwrap();
            z.start_file("LitePaste-v0.7.0-windows-x64/ocr/models/ppocr-v5-mobile/det.onnx", opt).unwrap();
            z.write_all(b"new-det").unwrap();
            z.finish().unwrap();
        }

        unpack_portable_release_zip(&zip_path, &staged).unwrap();
        apply_portable_swap(&target, &staged).unwrap();

        assert_eq!(fs::read(target.join("litepaste.exe")).unwrap(), new_pe);
        assert_eq!(fs::read(target.join("ocr/onnxruntime.dll")).unwrap(), b"new-ort");
        assert_eq!(
            fs::read(target.join("ocr/models/ppocr-v5-mobile/det.onnx")).unwrap(),
            b"new-det"
        );
        // 验证用户自定义模型与 portable.txt 在覆盖升级后完好无损
        assert_eq!(
            fs::read(target.join("ocr/models/my-custom-v5/det.onnx")).unwrap(),
            b"custom-det"
        );
        assert!(target.join("portable.txt").is_file());
        assert!(!target.join("litepaste.exe.old").exists());
        assert!(!target.join("ocr.old").exists());

        // 安装形态识别测试
        assert_eq!(detect_install_mode_at(&target), InstallMode::Portable);
        fs::write(target.join("unins000.exe"), b"MZ").unwrap();
        assert_eq!(detect_install_mode_at(&target), InstallMode::Installed);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn portable_zip_rejects_unknown_files_and_bad_pe() {
        let base = std::env::temp_dir().join(format!("litepaste-badzip-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let bad_zip = base.join("evil.zip");
        {
            let mut z = zip::ZipWriter::new(File::create(&bad_zip).unwrap());
            let opt = zip::write::SimpleFileOptions::default();
            z.start_file("LitePaste-v0.7.0-windows-x64/evil.bat", opt).unwrap();
            z.write_all(b"calc.exe").unwrap();
            z.finish().unwrap();
        }
        assert!(unpack_portable_release_zip(&bad_zip, &base.join("out")).is_err());
        let _ = fs::remove_dir_all(&base);
    }
}
