use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use windows::core::{s, w, GUID, PCWSTR};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
use windows::Win32::Networking::WinHttp::*;
use windows::Win32::Storage::FileSystem::{
    MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
};
use windows::Win32::System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE};

const MAX_API_BYTES: usize = 256 * 1024;
const MAX_SUMS_BYTES: usize = 64 * 1024;
const MAX_PACKAGE_BYTES: u64 = 160 * 1024 * 1024;
const MAX_ENTRY_BYTES: u64 = 128 * 1024 * 1024;
const MAX_UNPACK_BYTES: u64 = 320 * 1024 * 1024;
const MAX_ZIP_ENTRIES: usize = 256;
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

pub fn detect_install_mode_at(dir: &Path) -> InstallMode {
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
    Ok(check_latest_with_notes()?.map(|(info, _)| info))
}

pub fn check_latest_with_notes() -> Result<Option<(ReleaseInfo, String)>, String> {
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
        let Some(info) = parse_release_info(&body, env!("CARGO_PKG_VERSION"))? else { return Ok(None); };
        let release: serde_json::Value = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
        Ok(Some((info, release["body"].as_str().unwrap_or_default().to_owned())))
    }
}

/// 严格校验 GitHub 官方发布附件 HTTPS 域名白名单（防开放重定向与劫持）
pub fn parse_allowed_github_https_url(raw: &str) -> Result<(String, u16, String), String> {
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
pub fn find_expected_sha256(sums_text: &str, file_name: &str) -> Result<String, String> {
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
                verify_update_binary(&setup_path, requires_signature(&current_exe)?)?;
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
            let current = std::env::current_exe().map_err(|e| e.to_string())?;
            verify_update_binary(&setup_exe, requires_signature(&current)?)?;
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

    if !wait_for_pid_exit(parent_pid, Duration::from_secs(12)) {
        return Err("无法确认旧版进程已退出，已取消覆盖更新".into());
    }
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
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let Some((pid, stamp)) = name.strip_prefix("litepaste-update-").and_then(|s| s.split_once('-')) else { continue; };
        let Ok(pid) = pid.parse::<u32>() else { continue; };
        if pid == 0 || pid == std::process::id() || stamp.parse::<u128>().is_err() { continue; }
        if entry.metadata().is_ok_and(|m| m.is_dir() && !m.is_symlink()
            && m.modified().ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age > Duration::from_secs(600)))
            && wait_for_pid_exit(pid, Duration::ZERO)
        {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// 便携目录原地覆盖（可单测）：先备份 `.old` 再替换，任何关键步骤失败则全量回滚，并保留用户自定义模型子目录
pub fn apply_portable_swap(target_dir: &Path, staged_dir: &Path) -> Result<(), String> {
    swap_with_model_copy(target_dir, staged_dir, preserve_custom_ocr_models)
}

fn swap_with_model_copy(
    target_dir: &Path,
    staged_dir: &Path,
    preserve: impl FnOnce(&Path, &Path) -> Result<usize, String>,
) -> Result<(), String> {
    let staged_exe = staged_dir.join("litepaste.exe");
    let target_exe = target_dir.join("litepaste.exe");
    let temp_exe = target_dir.join("litepaste.exe.staged_new");
    let backup_exe = target_dir.join("litepaste.exe.old");
    let target_ocr = target_dir.join("ocr");
    let backup_ocr = target_dir.join("ocr.old");
    let staged_ocr = staged_dir.join("ocr");
    let exists = |p: &Path| p.try_exists().map_err(|e| e.to_string());
    if exists(&backup_exe)? || exists(&backup_ocr)? || exists(&temp_exe)? {
        return Err("发现尚未处理的更新备份或暂存文件，已停止覆盖".into());
    }
    let current = std::env::current_exe().map_err(|e| e.to_string())?;
    let require_signed = requires_signature(&target_exe)? || requires_signature(&current)?;
    let update_ocr = exists(&staged_ocr)?;
    let mut exe_backed_up = false;
    let mut ocr_backed_up = false;
    let mut ocr_started = false;
    // 独占创建同目录暂存文件，避免两个更新器互相覆盖。
    File::create_new(&temp_exe).map_err(|e| format!("创建暂存程序失败：{e}"))?;
    let result: Result<(), String> = (|| {
        copy_file_flush(&staged_exe, &temp_exe)?;
        verify_update_binary(&temp_exe, require_signed)?;
        retry_fs_op(|| fs::rename(&target_exe, &backup_exe).map_err(|e| e.to_string()))?;
        exe_backed_up = true;
        retry_fs_op(|| atomic_replace(&temp_exe, &target_exe))?;

        if update_ocr {
            if exists(&target_ocr)? {
                retry_fs_op(|| fs::rename(&target_ocr, &backup_ocr).map_err(|e| e.to_string()))?;
                ocr_backed_up = true;
            }
            ocr_started = true;
            copy_dir_recursive(&staged_ocr, &target_ocr)?;
            verify_runtime(&target_ocr)?;
            if ocr_backed_up {
                preserve(&backup_ocr, &target_ocr)?;
            }
        }
        Ok(())
    })();

    if let Err(mut err) = result {
        let _ = fs::remove_file(&temp_exe);
        if ocr_started {
            let restore = (|| -> Result<(), String> {
                if exists(&target_ocr)? {
                    retry_fs_op(|| fs::remove_dir_all(&target_ocr).map_err(|e| e.to_string()))?;
                }
                if ocr_backed_up {
                    retry_fs_op(|| fs::rename(&backup_ocr, &target_ocr).map_err(|e| e.to_string()))?;
                }
                Ok(())
            })();
            if let Err(e) = restore { err.push_str(&format!("；OCR 回滚失败：{e}")); }
        }
        if exe_backed_up {
            if let Err(e) = retry_fs_op(|| atomic_replace(&backup_exe, &target_exe)) {
                err.push_str(&format!("；主程序回滚失败：{e}"));
            }
        }
        return Err(err);
    }

    let _ = fs::remove_file(&backup_exe);
    if ocr_backed_up { let _ = fs::remove_dir_all(&backup_ocr); }
    // 文档不参与程序与模型的事务。
    for file in ["README.md", "CHANGELOG.md", "BUILD-INFO.json", "LICENSE", "THIRD-PARTY-NOTICES.txt"] {
        let src = staged_dir.join(file);
        if src.is_file() { let _ = copy_file_flush(&src, &target_dir.join(file)); }
    }
    let docs = staged_dir.join("docs");
    if docs.is_dir() { let _ = copy_dir_recursive(&docs, &target_dir.join("docs")); }
    Ok(())
}

fn model_totals(path: &Path) -> io::Result<(u64, u64)> {
    let meta = fs::symlink_metadata(path)?;
    if meta.is_file() { return Ok((1, meta.len())); }
    if !meta.is_dir() { return Err(io::Error::other("模型目录包含不支持的链接或特殊文件")); }
    let mut totals = (0, 0);
    for entry in fs::read_dir(path)? {
        let (count, bytes) = model_totals(&entry?.path())?;
        totals.0 += count;
        totals.1 += bytes;
    }
    Ok(totals)
}

fn preserve_custom_ocr_models(old_ocr: &Path, new_ocr: &Path) -> Result<usize, String> {
    let old_models = old_ocr.join("models");
    let new_models = new_ocr.join("models");
    if !old_models.try_exists().map_err(|e| e.to_string())? { return Ok(0); }
    let mut preserved = 0;
    for entry in fs::read_dir(&old_models).map_err(|e| format!("读取旧模型目录失败：{e}"))? {
        let entry = entry.map_err(|e| e.to_string())?;
        let src = entry.path();
        let dest = new_models.join(entry.file_name());
        let ft = entry.file_type().map_err(|e| e.to_string())?;
        if dest.try_exists().map_err(|e| e.to_string())? {
            if ft.is_dir() && dest.is_dir() && entry.file_name().eq_ignore_ascii_case("ppocr-v5-mobile") {
                continue;
            }
            return Err(format!("新版文件与自定义模型重名：{}", dest.display()));
        }
        let before = model_totals(&src).map_err(|e| format!("读取模型 {} 失败：{e}", src.display()))?;
        if ft.is_dir() {
            copy_dir_recursive(&src, &dest)
        } else {
            copy_file_flush(&src, &dest)
        }.map_err(|e| format!("保留自定义模型 {} 失败：{e}", src.display()))?;
        if model_totals(&dest).map_err(|e| e.to_string())? != before {
            return Err(format!("模型文件数或字节数校验失败：{}", dest.display()));
        }
        preserved += 1;
    }
    Ok(preserved)
}

/// 安全解压官方便携 ZIP（反路径穿越、禁符号链接、仅放行白名单发布文件）
pub fn unpack_portable_release_zip(zip_path: &Path, staged_dir: &Path) -> Result<(), String> {
    let file = File::open(zip_path).map_err(|e| format!("打开更新压缩包失败: {e}"))?;
    let mut archive =
        zip::ZipArchive::new(BufReader::new(file)).map_err(|e| format!("解析更新 ZIP 失败: {e}"))?;
    if archive.len() > MAX_ZIP_ENTRIES { return Err("更新 ZIP 条目数量超限".into()); }
    let mut remaining = MAX_UNPACK_BYTES;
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
        let declared = entry.size();
        let limit = zip_entry_limit(declared, remaining)?;
        let mut dest = staged_dir.to_path_buf();
        for seg in rel_comps {
            if seg.contains(':') || seg.ends_with(['.', ' ']) {
                return Err("更新包包含非法 Windows 文件名".into());
            }
            dest.push(seg);
        }
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let mut out = File::create_new(&dest).map_err(|e| e.to_string())?;
        let actual = copy_bounded(&mut entry, &mut out, limit)?;
        if actual != declared { return Err("更新 ZIP 解压大小与声明不一致".into()); }
        remaining -= actual;
    }

    let current = std::env::current_exe().map_err(|e| e.to_string())?;
    verify_update_binary(&staged_dir.join("litepaste.exe"), requires_signature(&current)?)?;
    verify_runtime(&staged_dir.join("ocr"))
}

fn zip_entry_limit(declared: u64, remaining: u64) -> Result<u64, String> {
    let limit = MAX_ENTRY_BYTES.min(remaining);
    if declared > limit { return Err("更新 ZIP 超出解压容量限制".into()); }
    Ok(limit)
}

fn copy_bounded(input: &mut impl Read, output: &mut impl Write, limit: u64) -> Result<u64, String> {
    let count = io::copy(&mut input.take(limit), output).map_err(|e| e.to_string())?;
    if input.read(&mut [0]).map_err(|e| e.to_string())? != 0 {
        return Err("更新 ZIP 超出解压容量限制".into());
    }
    Ok(count)
}

fn is_allowed_release_relpath(parts: &[String]) -> bool {
    let Some(first) = parts.first().map(String::as_str) else {
        return false;
    };
    if parts.len() == 1 {
        return matches!(
            first,
            "litepaste.exe" | "README.md" | "CHANGELOG.md" | "BUILD-INFO.json" | "LICENSE" | "THIRD-PARTY-NOTICES.txt"
        );
    }
    matches!(first, "ocr" | "docs")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthenticodeStatus {
    ValidSigned,
    Unsigned,
    InvalidSignature(u32),
}

// 对齐 wintrust.h 的 WINTRUST_FILE_INFO / WINTRUST_DATA，联合体仅使用 pFile。
#[repr(C)]
struct TrustFile {
    size: u32,
    path: PCWSTR,
    file: windows::Win32::Foundation::HANDLE,
    subject: *mut GUID,
}

#[repr(C)]
struct TrustData {
    size: u32,
    callback: *mut std::ffi::c_void,
    sip: *mut std::ffi::c_void,
    ui: u32,
    revocation: u32,
    choice: u32,
    file: *mut TrustFile,
    state_action: u32,
    state: windows::Win32::Foundation::HANDLE,
    url: *mut u16,
    flags: u32,
    context: u32,
    signature_settings: *mut std::ffi::c_void,
}

pub fn verify_authenticode(path: &Path) -> AuthenticodeStatus {
    use windows::Win32::Foundation::{FreeLibrary, HWND};
    use AuthenticodeStatus::*;
    type Verify = unsafe extern "system" fn(HWND, *mut GUID, *mut TrustData) -> i32;

    let wide: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut file = TrustFile {
        size: std::mem::size_of::<TrustFile>() as u32,
        path: PCWSTR(wide.as_ptr()),
        file: Default::default(),
        subject: std::ptr::null_mut(),
    };
    let mut action = GUID::from_u128(0x00aac56b_cd44_11d0_8cc2_00c04fc295ee);
    unsafe {
        // 其余字段按 WTD_STATEACTION_IGNORE 置零，不申请需手动释放的验证状态。
        let mut data: TrustData = std::mem::zeroed();
        data.size = std::mem::size_of::<TrustData>() as u32;
        data.ui = 2; // WTD_UI_NONE
        data.choice = 1; // WTD_CHOICE_FILE
        data.file = &mut file;
        data.flags = 0x80; // WTD_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT
        let module = match LoadLibraryExW(w!("wintrust.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) {
            Ok(module) => module,
            Err(e) => return InvalidSignature(e.code().0 as u32),
        };
        let status = match GetProcAddress(module, s!("WinVerifyTrust")) {
            Some(proc) => {
                let verify: Verify = std::mem::transmute(proc);
                match verify(HWND(-1isize as *mut _), &mut action, &mut data) as u32 {
                    0 => ValidSigned,
                    0x800b0100 => Unsigned, // TRUST_E_NOSIGNATURE
                    code => InvalidSignature(code),
                }
            }
            None => InvalidSignature(windows::core::Error::from_win32().code().0 as u32),
        };
        let _ = FreeLibrary(module);
        status
    }
}

fn check_signature(status: AuthenticodeStatus, require_signed: bool) -> Result<bool, String> {
    match status {
        AuthenticodeStatus::ValidSigned => Ok(true),
        AuthenticodeStatus::Unsigned if !require_signed => Ok(false),
        AuthenticodeStatus::Unsigned => Err("已签名版本不可降级为未签名程序".into()),
        AuthenticodeStatus::InvalidSignature(code) => Err(format!("数字签名验证失败（0x{code:08X}）")),
    }
}

fn requires_signature(current: &Path) -> Result<bool, String> {
    check_signature(verify_authenticode(current), false)
        .map_err(|e| format!("当前程序 {e}"))
}

fn verify_update_binary(path: &Path, require_signed: bool) -> Result<(), String> {
    verify_pe_header(path)?;
    check_signature(verify_authenticode(path), require_signed)
        .map_err(|e| format!("{}：{e}", path.display()))?;
    Ok(())
}

fn verify_runtime(ocr: &Path) -> Result<(), String> {
    let dll = ocr.join("onnxruntime.dll");
    if dll.try_exists().map_err(|e| e.to_string())? {
        verify_update_binary(&dll, false)?;
    }
    Ok(())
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
    fs::create_dir(&dir).map_err(|e| format!("创建更新临时目录失败: {e}"))?;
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

fn wait_for_pid_exit(pid: u32, timeout: Duration) -> bool {
    unsafe {
        match OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            Ok(handle) => {
                let ms = timeout.as_millis().min((u32::MAX - 1) as u128) as u32;
                let exited = WaitForSingleObject(handle, ms) == WAIT_OBJECT_0;
                let _ = CloseHandle(handle);
                exited
            }
            Err(e) => e.code() == windows::core::HRESULT::from_win32(87), // PID 已不存在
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
        } else {
            return Err(format!("不支持复制链接或特殊文件：{}", entry.path().display()));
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
        // WinTrust 需要完整的 PE32+ 可选头、数据目录与节表，不能仅伪造 MZ/PE 魔数。
        let mut buf = vec![0u8; 1024];
        buf[..2].copy_from_slice(b"MZ");
        buf[60] = 128;
        buf[128..132].copy_from_slice(b"PE\0\0");
        buf[132..136].copy_from_slice(&[0x64, 0x86, 1, 0]);
        buf[148..152].copy_from_slice(&[240, 0, 0x22, 0]);
        let opt = &mut buf[152..392];
        opt[..2].copy_from_slice(&0x20bu16.to_le_bytes());
        for (offset, value) in [(4, 512u32), (16, 4096), (20, 4096), (24, 0x400000),
            (32, 4096), (36, 512), (40, 6), (48, 6), (56, 8192), (60, 512),
            (68, 3), (72, 1048576), (80, 4096), (88, 1048576), (96, 4096), (108, 16)] {
            opt[offset..offset+4].copy_from_slice(&value.to_le_bytes());
        }
        buf[392..397].copy_from_slice(b".text");
        for (offset, value) in [(400, 1u32), (404, 4096), (408, 512), (412, 512), (428, 0x60000020)] {
            buf[offset..offset+4].copy_from_slice(&value.to_le_bytes());
        }
        buf[512] = 0xc3;
        buf.extend_from_slice(tag);
        buf
    }

    #[test]
    fn authenticode_signed_unsigned_tampered_and_downgrade() {
        use AuthenticodeStatus::*;
        let unsigned = std::env::current_exe().unwrap();
        assert_eq!(verify_authenticode(&unsigned), Unsigned);
        let signed = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32/kernel32.dll");
        assert_eq!(verify_authenticode(&signed), ValidSigned);
        assert!(verify_update_binary(&unsigned, true).is_err());
        assert!(verify_update_binary(&unsigned, false).is_ok());
        assert!(verify_update_binary(&signed, true).is_ok());
        let dir = test_dir("signature");
        let staged = dir.join("litepaste.exe.staged_new");
        fs::copy(&signed, &staged).unwrap();
        assert_eq!(verify_authenticode(&staged), ValidSigned);
        let dll = dir.join("onnxruntime.dll");
        let mut bytes = fs::read(signed).unwrap();
        bytes[0x40] ^= 1; // 仅改隔离副本的 DOS stub，保留 PE 头与证书表。
        fs::write(&dll, bytes).unwrap();
        assert!(matches!(verify_authenticode(&dll), InvalidSignature(_)));
        assert!(verify_runtime(&dir).is_err());
        assert!(verify_update_binary(&dll, true).is_err());
        let zip = dir.join("tampered.zip");
        let mut writer = zip::ZipWriter::new(File::create(&zip).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        writer.start_file("litepaste.exe", options).unwrap();
        writer.write_all(&fake_valid_pe(b"unsigned")).unwrap();
        writer.start_file("ocr/onnxruntime.dll", options).unwrap();
        writer.write_all(&fs::read(&dll).unwrap()).unwrap();
        writer.finish().unwrap();
        let err = unpack_portable_release_zip(&zip, &dir.join("out")).unwrap_err();
        assert!(err.contains("onnxruntime.dll") && err.contains("数字签名验证失败"), "{err}");
        fs::remove_dir_all(dir).unwrap();
    }

    fn test_dir(label: &str) -> PathBuf {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("litepaste-{label}-{}-{stamp}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        dir
    }

    #[test]
    fn locked_custom_model_rolls_back_exe_and_ocr() {
        use std::os::windows::fs::OpenOptionsExt;
        let base = test_dir("rollback");
        let target = base.join("app");
        let staged = base.join("staged");
        let custom = target.join("ocr/models/my-model/nested/weights.bin");
        fs::create_dir_all(custom.parent().unwrap()).unwrap();
        fs::create_dir_all(staged.join("ocr")).unwrap();
        fs::write(&custom, b"only copy").unwrap();
        fs::write(target.join("ocr/old.txt"), b"old").unwrap();
        fs::write(staged.join("ocr/new.txt"), b"new").unwrap();
        let old = fake_valid_pe(b"old");
        fs::write(target.join("litepaste.exe"), &old).unwrap();
        fs::write(staged.join("litepaste.exe"), fake_valid_pe(b"new")).unwrap();
        // Windows 会阻止包含打开文件的目录改名。等 ocr.old 就位后再锁住唯一副本。
        let err = swap_with_model_copy(&target, &staged, |backup, new| {
            let _locked = File::options().read(true).share_mode(0)
                .open(backup.join("models/my-model/nested/weights.bin")).unwrap();
            preserve_custom_ocr_models(backup, new)
        }).unwrap_err();
        assert!(err.contains("保留自定义模型"), "{err}");
        assert_eq!(fs::read(target.join("litepaste.exe")).unwrap(), old);
        assert_eq!(fs::read(&custom).unwrap(), b"only copy");
        assert_eq!(fs::read(target.join("ocr/old.txt")).unwrap(), b"old");
        for name in ["ocr/new.txt", "ocr.old", "litepaste.exe.old", "litepaste.exe.staged_new"] {
            assert!(!target.join(name).exists(), "{name}");
        }
        assert_eq!(model_totals(&target.join("ocr/models")).unwrap(), (1, 9));
        assert!(!wait_for_pid_exit(std::process::id(), Duration::ZERO));
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn zip_budget_rejects_excess_entries_and_stream_overflow() {
        let mib = 1024 * 1024;
        assert_eq!(zip_entry_limit(128 * mib, MAX_UNPACK_BYTES), Ok(128 * mib));
        assert!(zip_entry_limit(128 * mib + 1, MAX_UNPACK_BYTES).is_err());
        let remaining = MAX_UNPACK_BYTES - 2 * 128 * mib;
        assert_eq!(zip_entry_limit(64 * mib, remaining), Ok(64 * mib));
        assert!(zip_entry_limit(64 * mib + 1, remaining).is_err());
        let base = test_dir("budget");
        let zip = base.join("large.zip");
        let mut writer = zip::ZipWriter::new(File::create(&zip).unwrap());
        for i in 0..257 {
            writer.start_file(format!("docs/{i}.txt"), zip::write::SimpleFileOptions::default()).unwrap();
        }
        writer.finish().unwrap();
        let err = unpack_portable_release_zip(&zip, &base.join("out")).unwrap_err();
        assert!(err.contains("条目数量"), "{err}");
        for name in ["LICENSE", "THIRD-PARTY-NOTICES.txt"] {
            assert!(is_allowed_release_relpath(&[name.into()]));
        }
        let mut out = Vec::new();
        assert!(copy_bounded(&mut &b"12345"[..], &mut out, 4).is_err());
        assert_eq!(out, b"1234");
        assert_eq!(copy_bounded(&mut &b"abc"[..], &mut io::sink(), 3).unwrap(), 3);
        fs::remove_dir_all(base).unwrap();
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
            z.write_all(&fake_valid_pe(b"new-ort")).unwrap();
            z.start_file("LitePaste-v0.7.0-windows-x64/ocr/models/ppocr-v5-mobile/det.onnx", opt).unwrap();
            z.write_all(b"new-det").unwrap();
            z.finish().unwrap();
        }

        unpack_portable_release_zip(&zip_path, &staged).unwrap();
        apply_portable_swap(&target, &staged).unwrap();

        assert_eq!(fs::read(target.join("litepaste.exe")).unwrap(), new_pe);
        assert_eq!(fs::read(target.join("ocr/onnxruntime.dll")).unwrap(), fake_valid_pe(b"new-ort"));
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
    fn custom_model_collision_keeps_both_versions_and_existing_backup() {
        let base = test_dir("collision");
        let old = base.join("app/ocr");
        let new = base.join("staged/ocr");
        for dir in [&old, &new] { fs::create_dir_all(dir.join("models/custom")).unwrap(); }
        let file = "models/custom/model.onnx";
        fs::write(old.join(file), b"user").unwrap();
        fs::write(new.join(file), b"incoming").unwrap();
        assert!(preserve_custom_ocr_models(&old, &new).is_err());
        assert_eq!(fs::read(old.join(file)).unwrap(), b"user");
        assert_eq!(fs::read(new.join(file)).unwrap(), b"incoming");
        let backup = base.join("app/ocr.old");
        fs::create_dir(&backup).unwrap();
        fs::write(backup.join("saved"), b"saved").unwrap();
        assert!(apply_portable_swap(&base.join("app"), &base.join("staged")).unwrap_err().contains("备份"));
        assert_eq!(fs::read(backup.join("saved")).unwrap(), b"saved");
        fs::remove_dir_all(base).unwrap();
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
