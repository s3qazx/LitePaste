use std::path::Path;
use std::ptr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;
use sha2::{Digest, Sha256};
use std::thread;
use std::time::{Duration, Instant};
use windows::core::{w, PWSTR};
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::Globalization::{MultiByteToWideChar, CP_ACP, MB_ERR_INVALID_CHARS};
use windows::Win32::Graphics::Gdi::{BITMAPINFOHEADER, BI_BITFIELDS, BI_RGB};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardOwner, GetClipboardSequenceNumber, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::{CF_DIB, CF_HDROP, CF_UNICODETEXT};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
    MAPVK_VK_TO_VSC, VIRTUAL_KEY, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT, VK_V,
};
use windows::Win32::UI::Shell::{DROPFILES};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetForegroundWindow, GetWindowThreadProcessId, IsWindow,
};

/// 内部回填剪贴板时的防自触发标记
static WRITEBACK: Mutex<WritebackGuard> = Mutex::new(WritebackGuard { entries: Vec::new(), clip_echoes: Vec::new() });
const CLIP_ECHO_WINDOW: Duration = Duration::from_secs(60);
static LAST_WRITEBACK_SEQ: AtomicU32 = AtomicU32::new(0);

#[allow(dead_code)] // 供诊断读取，自动粘贴直接携带本次写入返回的序列号。
pub fn last_writeback_sequence() -> u32 {
    LAST_WRITEBACK_SEQ.load(Ordering::Acquire)
}

type FormatFingerprint = (u32, usize, [u8; 32]);

#[derive(Default)]
struct WritebackGuard {
    clip_echoes: Vec<(String, bool, Instant)>,
    entries: Vec<(u32, Vec<FormatFingerprint>, Instant)>,
}

/// 只在显式写入剪贴板成功后记录内容哈希。中继重打包会改变序列号及格式。
pub fn record_clip_writeback(hash: &str, allow_touch_updated: bool) {
    let mut guard = WRITEBACK.lock().unwrap_or_else(|e| e.into_inner());
    guard.record_clip(hash, allow_touch_updated, Instant::now());
}

/// 同一次写入可能被多个中继反复同步。命中不会消费标记，也不延长有效期。
pub fn check_clip_writeback(hash: &str) -> Option<bool> {
    let mut guard = WRITEBACK.lock().unwrap_or_else(|e| e.into_inner());
    guard.check_clip(hash, Instant::now())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceTrust { Authoritative, FallbackForeground, Relay }
pub fn is_clipboard_relay_app(app: &str) -> bool {
    Path::new(app).file_stem().and_then(|s| s.to_str()).is_some_and(|stem| {
        matches!(stem.to_ascii_lowercase().as_str(),
            "syncclipboard" | "wetype" | "wetype_server" | "wetype_service" | "wetyperenderer"
            | "gameviewer" | "kdeconnectd" | "localsend" | "phoneexperiencehost"
            | "crossdeviceservice" | "todesk" | "todesk_service" | "sunloginclient"
            | "rustdesk" | "anydesk" | "scrcpy")
    })
}
impl WritebackGuard {
    fn record_clip(&mut self, hash: &str, touch: bool, now: Instant) {
        if hash.is_empty() { return; }
        self.clip_echoes.retain(|(key, _, at)| key != hash && now.duration_since(*at) < CLIP_ECHO_WINDOW);
        self.clip_echoes.push((hash.to_owned(), touch, now));
    }
    fn check_clip(&mut self, hash: &str, now: Instant) -> Option<bool> {
        self.clip_echoes.retain(|(_, _, at)| now.duration_since(*at) < CLIP_ECHO_WINDOW);
        self.clip_echoes.iter().find(|entry| entry.0 == hash).map(|entry| entry.1)
    }

    fn record(&mut self, seq: u32, fingerprints: Vec<FormatFingerprint>, now: Instant) {
        self.entries.retain(|e| now.duration_since(e.2) < Duration::from_secs(2));
        self.entries.push((seq, fingerprints, now));
    }
    fn expected(&mut self, seq: u32, now: Instant) -> Option<Vec<FormatFingerprint>> {
        self.entries.retain(|e| now.duration_since(e.2) < Duration::from_secs(2));
        self.entries.iter().rev().find(|e| seq != 0 && e.0 == seq && !e.1.is_empty()).map(|e| e.1.clone())
    }
}
fn expected_writeback(state: &Mutex<WritebackGuard>, seq: u32) -> Option<Vec<FormatFingerprint>> {
    state.lock().ok()?.expected(seq, Instant::now())
}

struct ClipboardOpenGuard;
impl Drop for ClipboardOpenGuard { fn drop(&mut self) { unsafe { let _ = CloseClipboard(); } } }
pub struct GlobalMemGuard(HGLOBAL);
impl GlobalMemGuard {
    pub fn into_raw(self) -> HGLOBAL { let h = self.0; std::mem::forget(self); h }
    pub fn new(bytes: &[u8]) -> Result<Self, String> { unsafe {
        let mem = Self(GlobalAlloc(GMEM_MOVEABLE, bytes.len()).map_err(|e| e.to_string())?);
        let p = GlobalLock(mem.0) as *mut u8;
        if p.is_null() { return Err("GlobalLock 失败".into()); }
        ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
        let _ = GlobalUnlock(mem.0);
        Ok(mem)
    } }
}
impl Drop for GlobalMemGuard { fn drop(&mut self) { unsafe { let _ = GlobalFree(self.0); } } }
pub const RICH_LIMIT: usize = 4 * 1024 * 1024;
const IMAGE_LIMIT: usize = 100 * 1024 * 1024;

/// 常见密码管理器黑名单（命中时跳过记录，保护隐私）
const BLOCKED_APPS: &[&str] = &[
    "keepass.exe",
    "keepassxc.exe",
    "1password.exe",
    "bitwarden.exe",
    "enpass.exe",
    "lastpass.exe",
    "dashlane.exe",
];

/// 读取到的剪贴板快照
pub enum ClipboardSnapshot {
    Text {
        text: String,
        html: Option<Vec<u8>>,
        rtf: Option<Vec<u8>>,
        source_app: String,
        source_exe: String,
    },
    Files {
        paths: Vec<String>,
        source_app: String,
        source_exe: String,
    },
    Image {
        rgba: Vec<u8>,
        raw_original: Option<(Vec<u8>, &'static str)>,
        is_animated: bool, hash: String, trust: SourceTrust,
        width: u32,
        height: u32,
        source_app: String,
        source_exe: String,
    },
}

pub fn take_ignore_next_update() -> bool {
    let seq = unsafe { GetClipboardSequenceNumber() };
    let Some(expected) = expected_writeback(&WRITEBACK, seq) else { return false; };
    let copies = {
        let Some(_guard) = open_clipboard_with_retry(HWND::default()) else { return false; };
        if unsafe { GetClipboardSequenceNumber() } != seq { return false; }
        expected.iter().map(|(f,len,hash)| unsafe { copy_format(*f, IMAGE_LIMIT) }.and_then(|mut b| { if b.len() < *len { return None; } b.truncate(*len); Some((b,*hash)) })).collect::<Option<Vec<_>>>()
    };
    copies.is_some_and(|copies| copies.iter().all(|(bytes,hash)| <[u8;32]>::from(Sha256::digest(bytes)) == *hash))
}

/// 获取指定窗口（或当前前台窗口）的进程名
#[allow(dead_code)] // 保留原进程名查询接口。
pub fn get_window_process_name(hwnd: HWND) -> String { get_window_process_info(hwnd).0 }

pub fn get_window_process_info(hwnd: HWND) -> (String, String) {
    if hwnd.0.is_null() {
        return (String::new(), String::new());
    }
    unsafe {
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return (String::new(), String::new());
        }
        let Ok(proc_handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return (String::new(), String::new());
        };
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            proc_handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        );
        let _ = windows::Win32::Foundation::CloseHandle(proc_handle);
        if ok.is_err() || len == 0 {
            return (String::new(), String::new());
        }
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        let name = Path::new(&full)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();
        (name, full)
    }
}

/// 带重试打开剪贴板（防止其他程序瞬时占锁）
fn open_clipboard_with_retry(owner: HWND) -> Option<ClipboardOpenGuard> {
    for delay in [0, 15, 35, 75] {
        if delay != 0 { thread::sleep(Duration::from_millis(delay)); }
        if unsafe { OpenClipboard(owner) }.is_ok() { return Some(ClipboardOpenGuard); }
    }
    None
}
unsafe fn copy_format(format: u32, limit: usize) -> Option<Vec<u8>> {
    let h = HGLOBAL(GetClipboardData(format).ok()?.0);
    let size = GlobalSize(h);
    if size == 0 || size > limit { return None; }
    let p = GlobalLock(h) as *const u8;
    if p.is_null() { return None; }
    let bytes = std::slice::from_raw_parts(p, size).to_vec();
    let _ = GlobalUnlock(h);
    Some(bytes)
}

/// 检测剪贴板中是否带有隐私排除标记
unsafe fn has_privacy_exclusion() -> bool {
    let fmt_exclude =
        RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing"));
    if fmt_exclude != 0 && IsClipboardFormatAvailable(fmt_exclude).is_ok() {
        return true;
    }

    let fmt_history = RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory"));
    if fmt_history != 0 && IsClipboardFormatAvailable(fmt_history).is_ok() {
        if let Ok(handle) = GetClipboardData(fmt_history) {
            if GlobalSize(HGLOBAL(handle.0)) < 4 { return false; }
            let ptr = GlobalLock(HGLOBAL(handle.0));
            if !ptr.is_null() {
                let val = ptr::read_unaligned(ptr as *const u32);
                let _ = GlobalUnlock(HGLOBAL(handle.0));
                if val == 0 {
                    return true;
                }
            }
        }
    }
    false
}

/// 判断文件路径是否为常见位图/图片扩展名
pub fn is_image_file_path(path: &str) -> bool {
    let Some(ext) = Path::new(path).extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "bmp" | "webp" | "gif" | "apng"
    )
}

// 当剪贴板所有者为空时，从有明确特征的图片目录恢复中继来源。
fn relay_image_directory(path: &str, lower: &str) -> Option<&'static str> {
    if lower.contains("\\syncclipboard\\")
        || (lower.contains("\\appdata\\file\\")
            && Path::new(path).file_name().and_then(|s| s.to_str())
                .is_some_and(|name| name.starts_with("Image_") && name.len() >= 70))
    {
        Some("SyncClipboard")
    } else if lower.contains("\\wetype\\") {
        Some("WeType")
    } else if lower.contains("\\gameviewer\\") {
        Some("GameViewer")
    } else {
        None
    }
}

/// 判断路径是否来自微信/微信输入法/SyncClipboard 等临时剪贴板图片目录
pub fn is_ephemeral_clipboard_image(path: &str) -> bool {
    if !is_image_file_path(path) || crate::fs_guard::is_unc_like(Path::new(path)) {
        return false;
    }
    let lower = path.replace('/', "\\").to_lowercase();
    let temp = std::env::temp_dir().to_string_lossy().replace('/', "\\").to_lowercase();
    let temp_prefix = format!("{}\\", temp.trim_end_matches('\\'));
    lower.starts_with(&temp_prefix)
        || lower.contains("\\appdata\\local\\temp\\")
        || lower.contains("\\appdata\\locallow\\")
        || lower.contains("\\clipboardtmp\\")
        || lower.contains("\\rwtemp\\")
        || relay_image_directory(path, &lower).is_some()
        || lower.contains("\\appdata\\local\\pixpin\\temp\\")
        || lower.match_indices("\\wechat").chain(lower.match_indices("\\xwechat")).any(|(offset,_)| lower[offset..].contains("\\temp\\"))

}

pub fn path_under_dir(path:&Path,dir:&Path)->bool {
    use std::path::Component;
    fn clean_components(path:&Path, allow_parent:bool)->Option<Vec<String>> {
        let lower=path.to_string_lossy().replace('/',"\\").to_lowercase();
        let norm=if let Some(unc)=lower.strip_prefix(r"\\?\unc\"){format!(r"\\{unc}")}
            else {lower.strip_prefix(r"\\?\").unwrap_or(&lower).to_owned()};
        let mut stack:Vec<String>=Vec::new();
        let mut root_depth=0usize;
        for comp in Path::new(&norm).components() {
            match comp {
                Component::Prefix(p)=>{stack.push(p.as_os_str().to_string_lossy().into_owned());root_depth=stack.len();}
                Component::RootDir=>{stack.push("\\".into());root_depth=stack.len();}
                Component::CurDir=>{}
                Component::ParentDir=>{
                    if !allow_parent || stack.len()<=root_depth {return None;}
                    stack.pop();
                }
                Component::Normal(s)=>stack.push(s.to_string_lossy().into_owned()),
            }
        }
        (stack.len()>root_depth || root_depth>0).then_some(stack)
    }
    let (Some(p),Some(d))=(clean_components(path,false),clean_components(dir,true)) else {return false;};
    p.len()>=d.len() && p[..d.len()]==d[..]
}
pub fn is_im_or_managed_cache_image(path:&str, managed:Option<&Path>)->bool {
    if crate::fs_guard::is_unc_like(Path::new(path)) {
        return false;
    }
    let lower=path.replace('/',"\\").to_lowercase();
    is_image_file_path(path) && (["\\nt_qq\\nt_data\\pic\\","\\filestorage\\msgattach\\","\\filestorage\\image\\","\\tdata\\temp_data\\"].iter().any(|part|lower.contains(part)) || managed.is_some_and(|dir|path_under_dir(Path::new(path),dir)))
}
pub fn compute_static_rgba_hash(width:u32,height:u32,rgba:&[u8])->String {
    let mut digest=Sha256::new(); digest.update(b"img:rgba8:v2\0"); digest.update(width.to_le_bytes());digest.update(height.to_le_bytes());
    for pixel in rgba.as_chunks::<4>().0 {digest.update(if pixel[3]==0 { &[0;4] } else {pixel});} format!("{:x}",digest.finalize())
}
pub fn compute_animated_hash(fmt:&str,bytes:&[u8])->String {
    let mut digest=Sha256::new();digest.update(b"img:anim:v2:");digest.update(fmt);digest.update(b"\0");digest.update(bytes);format!("{:x}",digest.finalize())
}
pub fn detect_animated_format(bytes:&[u8])->Option<&'static str> {
    if bytes.starts_with(b"GIF89a") || bytes.starts_with(b"GIF87a") {
        let table=|packed:u8| if packed&128!=0 {3usize<<(1+(packed&7))} else {0};
        let mut blocks=bytes.get(13+table(*bytes.get(10)?)..)?;let mut images=0;
        loop {match blocks.first()? {
            0x21=>blocks=blocks.get(2..)?,
            0x2c=>{let packed=*blocks.get(9)?;blocks=blocks.get(11+table(packed)..)?;images+=1;if images==2{return Some("gif");}},
            _=>return None,
        } loop {let size=*blocks.first()? as usize;blocks=blocks.get(1+size..)?;if size==0 {break;}}}
    }
    if bytes.len()>=30 && bytes.starts_with(b"RIFF") && bytes.get(8..12)==Some(b"WEBP") {
        let mut chunks=&bytes[12..];loop {let size=u32::from_le_bytes(chunks.get(4..8)?.try_into().ok()?) as usize;let data=chunks.get(8..)?.get(..size)?;
        if &chunks[..4]==b"ANIM" || (&chunks[..4]==b"VP8X" && data.first().is_some_and(|v|v&2!=0)){return Some("webp");}chunks=chunks.get(8+size+(size&1)..)?;}
    }
    let mut chunks=bytes.strip_prefix(b"\x89PNG\r\n\x1a\n")?;loop {let size=u32::from_be_bytes(chunks.get(..4)?.try_into().ok()?) as usize;let kind=chunks.get(4..8)?;let data=chunks.get(8..)?.get(..size)?;
        if kind==b"IDAT" || kind==b"IEND" {return None;} else if kind==b"acTL" && size>=8 && u32::from_be_bytes(data[..4].try_into().ok()?)>1{return Some("apng");}chunks=chunks.get(12+size..)?;}
}
fn png_dimensions(b: &[u8]) -> Option<(u32, u32)> {
    if b.len() < 33 || &b[..8] != b"\x89PNG\r\n\x1a\n" || b[8..12] != 13u32.to_be_bytes() || &b[12..16] != b"IHDR" { return None; }
    let w = u32::from_be_bytes(b[16..20].try_into().ok()?);
    let h = u32::from_be_bytes(b[20..24].try_into().ok()?);
    if !(1..=16384).contains(&w) || !(1..=16384).contains(&h) || w as usize * h as usize * 4 > IMAGE_LIMIT { return None; }
    Some((w,h))
}
pub fn read_image_bytes(path: &Path) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    if crate::fs_guard::is_unc_like(path) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "拒绝读取网络共享路径图片"));
    }
    let file = crate::fs_guard::open_regular_non_reparse_readonly(path)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let mut bytes = Vec::new();
    file.take(IMAGE_LIMIT as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > IMAGE_LIMIT {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "图片超过 100MB"));
    }
    Ok(bytes)
}
pub fn image_snapshot(bytes: impl Into<Vec<u8>>, source_app: String, source_exe: String, trust: SourceTrust) -> Option<ClipboardSnapshot> {
    let owned = bytes.into();
    let bytes = owned.as_slice();
    if bytes.len() > IMAGE_LIMIT { return None; }
    let animated = detect_animated_format(bytes);
    let reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().ok()?;
    let (w,h) = reader.into_dimensions().ok()?;
    if w == 0 || h == 0 || w > 16384 || h > 16384 || w as usize * h as usize * 4 > IMAGE_LIMIT { return None; }
    let img = image::load_from_memory(bytes).ok()?.into_rgba8();
    let rgba=img.into_raw();let hash=animated.map_or_else(||compute_static_rgba_hash(w,h,&rgba),|fmt|compute_animated_hash(fmt,bytes));
    let raw_original=animated.map(|fmt|if fmt=="apng" {"png"} else {fmt}).or_else(||png_dimensions(bytes).map(|_|"png")).map(|ext|(owned,ext));
    Some(ClipboardSnapshot::Image { rgba, width:w,height:h,raw_original,is_animated:animated.is_some(),hash,source_app,source_exe,trust })
}
pub fn read_clipboard_snapshot(excluded_apps: &str, managed:Option<&Path>) -> Option<ClipboardSnapshot> {
    let sequence = unsafe { GetClipboardSequenceNumber() };
    let mut fg_hwnd=unsafe { GetForegroundWindow() };let mut fg_pid=0;
    unsafe {GetWindowThreadProcessId(fg_hwnd,Some(&mut fg_pid));}
    if fg_pid==std::process::id() {fg_hwnd=HWND(crate::win_hooks::last_external_hwnd() as *mut _);}
    unsafe {GetWindowThreadProcessId(fg_hwnd,Some(&mut fg_pid));}
    let (fg,fg_exe)=if fg_pid==std::process::id() {(String::new(),String::new())} else {get_window_process_info(fg_hwnd)};
    let owner = unsafe { GetClipboardOwner() }.unwrap_or_default();
    let (owner_name, owner_exe) = get_window_process_info(owner);
    if [fg.as_str(), owner_name.as_str()].iter().any(|n| BLOCKED_APPS.iter().any(|b| n.eq_ignore_ascii_case(b)) || excluded_apps.split([',',';']).any(|b| !b.trim().is_empty() && n.eq_ignore_ascii_case(b.trim()))) { return None; }
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(owner, Some(&mut pid)); }
    let owned=!owner.is_invalid() && !owner_name.is_empty() && pid!=std::process::id();
    let (source_app,source_exe)=if owned {(owner_name,owner_exe)} else {(fg,fg_exe)};
    let trust=if is_clipboard_relay_app(&source_app){SourceTrust::Relay} else if owned {SourceTrust::Authoritative} else {SourceTrust::FallbackForeground};
    let same_clipboard = || unsafe {
        sequence != 0 && GetClipboardSequenceNumber() == sequence
            && GetClipboardOwner().unwrap_or_default() == owner
    };
    let (files, text, png, dib, html, rtf, shell, effect, im) = unsafe {
        let _guard = open_clipboard_with_retry(HWND::default())?;
        if !same_clipboard() || has_privacy_exclusion() { return None; }
        let files = copy_format(CF_HDROP.0 as u32, 8*1024*1024);
        let text = copy_format(CF_UNICODETEXT.0 as u32, 8*1024*1024);
        let text_only = files.is_none() && text.as_deref().is_some_and(|bytes| {
            let units = bytes.as_chunks::<2>().0.iter().take(2_000_000)
                .map(|b| u16::from_le_bytes(*b)).take_while(|&v| v != 0);
            char::decode_utf16(units).any(|c| !c.unwrap_or(char::REPLACEMENT_CHARACTER).is_whitespace())
        });
        let png = if text_only { None } else { copy_format(RegisterClipboardFormatW(w!("PNG")), IMAGE_LIMIT) };
        // 有合法 PNG 头时延迟读取 DIB，解码失败才重新打开同一份剪贴板。
        let dib = if text_only || png.as_deref().and_then(png_dimensions).is_some() { None }
            else { copy_format(CF_DIB.0 as u32, IMAGE_LIMIT) };
        (files, text, png, dib,
         copy_format(RegisterClipboardFormatW(w!("HTML Format")), RICH_LIMIT),
         copy_format(RegisterClipboardFormatW(w!("Rich Text Format")), RICH_LIMIT),
         IsClipboardFormatAvailable(RegisterClipboardFormatW(w!("Shell IDList Array"))).is_ok(),
         copy_format(RegisterClipboardFormatW(w!("Preferred DropEffect")),1024).and_then(|b|Some(u32::from_le_bytes(b.get(..4)?.try_into().ok()?))),
         IsClipboardFormatAvailable(RegisterClipboardFormatW(w!("QQ_Unicode_RichEdit_Format"))).is_ok() || IsClipboardFormatAvailable(RegisterClipboardFormatW(w!("WeChat_RichEdit_Format"))).is_ok())
    };
    let trim_rich = |bytes: Option<Vec<u8>>| bytes.and_then(|mut b| { while b.last()==Some(&0) { b.pop(); } (!b.is_empty()).then_some(b) });
    let html=trim_rich(html); let rtf=trim_rich(rtf);
    let plain=text.as_deref().and_then(read_unicode_text).or_else(||html.as_deref().and_then(|b|meaningful_text(strip_html_to_text(b))));
    let paths=files.as_deref().and_then(read_hdrop_files).unwrap_or_default();
    let deferred = png.as_deref().and_then(png_dimensions).is_some();
    CapturedFormats{paths,plain,png,dib,html,rtf,shell,effect,im}.classify_with_fallback(managed,source_app,source_exe,trust,!owned, || unsafe {
        if !deferred { return None; }
        let _guard = open_clipboard_with_retry(HWND::default())?;
        if !same_clipboard() || has_privacy_exclusion() { return None; }
        copy_format(CF_DIB.0 as u32, IMAGE_LIMIT)
    })
}
#[derive(Default)]
struct CapturedFormats {
    paths:Vec<String>, plain:Option<String>, png:Option<Vec<u8>>, dib:Option<Vec<u8>>, html:Option<Vec<u8>>, rtf:Option<Vec<u8>>, shell:bool,effect:Option<u32>,im:bool,
}
impl CapturedFormats {
    #[cfg(test)]
    fn classify(self,managed:Option<&Path>,app:String,exe:String,trust:SourceTrust,empty:bool)->Option<ClipboardSnapshot>{
        self.classify_with_fallback(managed,app,exe,trust,empty,||None)
    }
    fn classify_with_fallback(
        self, managed: Option<&Path>, mut source_app: String, mut source_exe: String,
        mut trust: SourceTrust, owner_empty: bool, fallback: impl FnOnce() -> Option<Vec<u8>>,
    ) -> Option<ClipboardSnapshot> {
        let Self { paths, plain, png, dib, html, rtf, shell, effect, im } = self;
        let bitmap = png.as_deref().and_then(png_dimensions).is_some() || dib.as_deref().is_some_and(is_valid_dib);
        let echo = plain.as_deref().is_some_and(|text| is_path_echo_text(text, &paths));
        let single_local_image = paths.len() == 1
            && !crate::fs_guard::is_unc_like(Path::new(&paths[0]))
            && is_image_file_path(&paths[0]);
        let temp = single_local_image && is_ephemeral_clipboard_image(&paths[0]);
        let relay_or_cache_image = single_local_image
            && (trust == SourceTrust::Relay || temp || is_im_or_managed_cache_image(&paths[0], managed));

        // 同步软件也会附带 Shell IDList、剪切标志或路径文本。只放行中继和缓存单图。
        if !paths.is_empty() && ((!relay_or_cache_image && ((shell && !bitmap) || effect == Some(2)))
            || paths.iter().any(|p| !is_image_file_path(p)))
        {
            return Some(ClipboardSnapshot::Files { paths, source_app, source_exe });
        }
        if paths.len() > 1 && (plain.is_none() || echo) {
            if plain.is_none() && paths.iter().all(|p| is_ephemeral_clipboard_image(p) && !Path::new(p).exists()) {
                return None;
            }
            return Some(ClipboardSnapshot::Files { paths, source_app, source_exe });
        }
        if let Some(text) = plain.filter(|_| paths.is_empty() || (!shell && !echo && !relay_or_cache_image)) {
            return Some(ClipboardSnapshot::Text { text, html, rtf, source_app, source_exe });
        }
        let convert = relay_or_cache_image || (single_local_image && !shell && (bitmap || im));
        if convert {
            if relay_or_cache_image {
                // 粘贴历史中的单图文件后，回声若改按像素入库会绕过原文件哈希。
                let hash = crate::storage::Storage::compute_kind_content_hash("files", &paths[0]);
                if check_clip_writeback(&hash).is_some() { return None; }
            }
            let relay_app = is_clipboard_relay_app(&source_app);
            if temp || relay_app { trust = SourceTrust::Relay; }
            if temp && owner_empty && !relay_app {
                let lower = paths[0].replace('/', "\\").to_ascii_lowercase();
                if let Some(name) = relay_image_directory(&paths[0], &lower) {
                    source_app = name.into();
                    source_exe.clear();
                }
            }
            if let Some(img) = read_image_bytes(Path::new(&paths[0])).ok()
                .and_then(|b| image_snapshot(b, source_app.clone(), source_exe.clone(), trust))
            {
                return Some(img);
            }
        }
        if paths.is_empty() || convert {
            if let Some(img) = png.and_then(|b| image_snapshot(b, source_app.clone(), source_exe.clone(), trust)) {
                return Some(img);
            }
            if let Some((rgba, width, height)) = dib.or_else(fallback).as_deref().and_then(read_dib_rgba) {
                let hash = compute_static_rgba_hash(width, height, &rgba);
                return Some(ClipboardSnapshot::Image {
                    rgba, width, height, hash, raw_original: None, is_animated: false, trust, source_app, source_exe,
                });
            }
        }
        if paths.is_empty() || (relay_or_cache_image && !Path::new(&paths[0]).exists()) {
            return None;
        }
        Some(ClipboardSnapshot::Files { paths, source_app, source_exe })
    }
}
fn is_path_echo_text(text:&str,paths:&[String])->bool {
    let mut lines=text.lines().map(str::trim).filter(|line|!line.is_empty()).peekable();
    !paths.is_empty() && lines.peek().is_some() && lines.all(|line|paths.iter().any(|p|line.eq_ignore_ascii_case(p) || Path::new(p).file_name().and_then(|s|s.to_str()).is_some_and(|name|line.eq_ignore_ascii_case(name))))
}
fn meaningful_text(text: String) -> Option<String> {
    if text.trim().is_empty() { None } else { Some(text) }
}

fn read_unicode_text(bytes: &[u8]) -> Option<String> {
    let wide = bytes.as_chunks::<2>().0.iter().take(2_000_000)
        .map(|b| u16::from_le_bytes(*b)).take_while(|&v| v != 0);
    meaningful_text(char::decode_utf16(wide).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER)).collect())
}
fn read_hdrop_files(b: &[u8]) -> Option<Vec<String>> {
    if b.len() < 20 { return None; }
    let offset = u32::from_le_bytes(b[..4].try_into().ok()?) as usize;
    if offset < 20 { return None; }
    let data = b.get(offset..)?;
    let wide: Vec<u16> = if b[16..20] == [0;4] {
        let len = unsafe { MultiByteToWideChar(CP_ACP, MB_ERR_INVALID_CHARS, data, None) };
        if len <= 0 { return None; }
        let mut wide = vec![0; len as usize];
        if unsafe { MultiByteToWideChar(CP_ACP, MB_ERR_INVALID_CHARS, data, Some(&mut wide)) } != len { return None; }
        wide
    } else {
        data.as_chunks::<2>().0.iter().map(|v| u16::from_le_bytes([v[0],v[1]])).collect()
    };
    let paths: Vec<String> = wide.split(|&v| v == 0).take_while(|v| !v.is_empty()).map(String::from_utf16_lossy).collect();
    if paths.is_empty() { None } else { Some(paths) }
}
struct DibLayout { w:usize,h:usize,n:usize,stride:usize,offset:usize,masks:[u32;4],top_down:bool }
fn dib_layout(b:&[u8])->Option<DibLayout> {
    if b.len() < 40 || b.len() > IMAGE_LIMIT { return None; }
    let header = unsafe { ptr::read_unaligned(b.as_ptr() as *const BITMAPINFOHEADER) };
    let w = usize::try_from(header.biWidth).ok()?;
    let h = header.biHeight.unsigned_abs() as usize;
    let size = header.biSize as usize;
    if w == 0 || h == 0 || w > 16384 || h > 16384 || w*h*4 > IMAGE_LIMIT || ![40,52,56,108,124].contains(&size) || size > b.len() || header.biPlanes != 1 || ![24,32].contains(&header.biBitCount) || ![BI_RGB.0,BI_BITFIELDS.0].contains(&header.biCompression) { return None; }
    let n = header.biBitCount as usize / 8;
    let stride = (w*n+3)&!3;
    let mut offset = size;
    let mut masks = [0xff0000u32,0xff00,0xff, if n == 4 { 0xff000000 } else { 0 }];
    if header.biCompression == BI_BITFIELDS.0 {
        let count = if size >= 56 {4} else {3};
        masks = [0;4];
        for (i, mask) in masks.iter_mut().enumerate().take(count) { *mask = u32::from_le_bytes(b.get(40+i*4..44+i*4)?.try_into().ok()?); }
        if size == 40 { offset += 12; }
        for i in 0..4 {
            let m = masks[i];
            if i < 3 && m == 0 { return None; }
            if m != 0 { let v = m >> m.trailing_zeros(); if v & v.wrapping_add(1) != 0 || (n == 3 && m >> 24 != 0) { return None; } }
            for previous in masks.iter().take(i) { if m & previous != 0 { return None; } }
        }
    }
    offset = offset.checked_add((header.biClrUsed as usize).checked_mul(4)?)?;
    if offset.checked_add(h.checked_mul(stride)?)? > b.len() { return None; }
    Some(DibLayout{w,h,n,stride,offset,masks,top_down:header.biHeight<0})
}
fn is_valid_dib(b:&[u8])->bool {dib_layout(b).is_some()}
fn read_dib_rgba(b:&[u8])->Option<(Vec<u8>,u32,u32)> {
    let DibLayout{w,h,n,stride,offset,masks,top_down}=dib_layout(b)?;
    let mut rgba = vec![0;w*h*4];
    if masks == [0xff0000, 0xff00, 0xff, if n == 4 { 0xff000000 } else { 0 }] {
        for (y, row) in rgba.chunks_exact_mut(w*4).enumerate() {
            let start = offset + (if top_down { y } else { h-1-y }) * stride;
            for (dst, src) in row.as_chunks_mut::<4>().0.iter_mut().zip(b[start..start+w*n].chunks_exact(n)) {
                dst.copy_from_slice(&[src[2], src[1], src[0], if n == 4 {src[3]} else {255}]);
            }
        }
    } else {
    for y in 0..h { for x in 0..w {
        let sy = if top_down { y } else { h-1-y };
        let start = offset+sy*stride+x*n;
        let mut pixel = [0;4]; pixel[..n].copy_from_slice(&b[start..start+n]);
        let value = u32::from_le_bytes(pixel);
        for c in 0..4 {
            let m = masks[c];
            rgba[(y*w+x)*4+c] = if m == 0 {255} else { let shift=m.trailing_zeros(); (((value&m) >> shift) as u64*255/(m >> shift) as u64) as u8 };
        }
    } }
    }
    if n == 4 && rgba.as_chunks::<4>().0.iter().all(|p| p[3] == 0) { for p in rgba.as_chunks_mut::<4>().0 { p[3]=255; } }
    Some((rgba,w as u32,h as u32))
}
fn verify_owned_sequence(before: u32, owned: bool, after: u32) -> u32 {
    if owned && before != 0 && before == after { after } else { 0 }
}

unsafe fn capture_owned_sequence(owner: HWND) -> u32 {
    let before = GetClipboardSequenceNumber();
    let owned = GetClipboardOwner().ok() == Some(owner);
    let after = GetClipboardSequenceNumber();
    verify_owned_sequence(before, owned, after)
}

fn write_formats_with_owner(owner: HWND, formats: Vec<(u32, Vec<u8>)>) -> Result<u32, String> {
    let fingerprints = formats.iter().map(|(f,b)| (*f, b.len(), Sha256::digest(b).into())).collect();
    let prepared: Vec<_> = formats.iter().map(|(f,b)| GlobalMemGuard::new(b).map(|m| (*f,m))).collect::<Result<_,_>>()?;
    let guard = open_clipboard_with_retry(owner).ok_or("无法打开剪贴板，可能被其他程序占用，请稍后重试")?;
    unsafe { EmptyClipboard().map_err(|e| format!("清空剪贴板失败：{e}"))?; }
    for (format, mem) in prepared {
        unsafe { SetClipboardData(format, HANDLE(mem.0.0)).map_err(|e| format!("写入剪贴板格式 {format} 失败：{e}"))?; }
        mem.into_raw();
    }
    // CloseClipboard() 会为文本/位图隐式合成 CF_LOCALE、CF_TEXT、CF_OEMTEXT、CF_BITMAP、CF_DIBV5 并递增序列号，
    // 必须在关闭剪贴板后再读取最终序列号，同时验证剪贴板归属未在并发窗口内被外部进程抢占。
    drop(guard);
    let seq = unsafe { capture_owned_sequence(owner) };
    if seq != 0 {
        WRITEBACK.lock().unwrap_or_else(|e| e.into_inner()).record(seq, fingerprints, Instant::now());
        LAST_WRITEBACK_SEQ.store(seq, Ordering::Release);
    }
    Ok(seq)
}

fn write_formats(formats: Vec<(u32, Vec<u8>)>) -> Result<u32, String> {
    let host_class = crate::win_hooks::host_class_name();
    let owner = unsafe { FindWindowW(&host_class, None) }
        .map_err(|e| format!("获取剪贴板宿主失败: {e}"))?;
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(owner, Some(&mut pid)); }
    if pid != std::process::id() { return Err("剪贴板宿主不属于当前进程".into()); }
    write_formats_with_owner(owner, formats)
}
pub fn strip_html_to_text(raw: &[u8]) -> String { crate::content::format_html_readable(raw) }

pub fn ensure_cf_html_payload(raw: &[u8]) -> Vec<u8> {
    if raw.starts_with(b"Version:") && raw.windows(10).any(|w|w==b"StartHTML:") { return raw.to_vec(); }
    let prefix=b"<html><body><!--StartFragment-->";
    let suffix=b"<!--EndFragment--></body></html>";
    let header=|start, end, fragment, finish|format!("Version:0.9\r\nStartHTML:{start:010}\r\nEndHTML:{end:010}\r\nStartFragment:{fragment:010}\r\nEndFragment:{finish:010}\r\n");
    let start=header(0,0,0,0).len();
    let fragment=start+prefix.len(); let finish=fragment+raw.len();
    let mut result=header(start,finish+suffix.len(),fragment,finish).into_bytes();
    result.extend(prefix); result.extend(raw); result.extend(suffix); result
}
pub fn rich_text_formats(plain: &str, html: Option<&[u8]>, rtf: Option<&[u8]>) -> Vec<(u32,Vec<u8>)> {
    let mut formats=vec![(CF_UNICODETEXT.0 as u32,plain.encode_utf16().chain(Some(0)).flat_map(u16::to_le_bytes).collect())];
    for (format,bytes) in [(unsafe {RegisterClipboardFormatW(w!("HTML Format"))},html.map(ensure_cf_html_payload)),
        (unsafe {RegisterClipboardFormatW(w!("Rich Text Format"))},rtf.map(<[u8]>::to_vec))] {
        if let Some(mut b)=bytes.filter(|b|!b.is_empty()) { if b.last()!=Some(&0) { b.push(0); } formats.push((format,b)); }
    }
    formats
}
pub fn write_rich_text_to_clipboard(plain: &str, html: Option<&[u8]>, rtf: Option<&[u8]>) -> Result<u32,String> {
    write_formats(rich_text_formats(plain,html,rtf))
}
pub fn write_text_to_clipboard(text: &str) -> Result<u32, String> {
    let bytes = text.encode_utf16().chain(Some(0)).flat_map(u16::to_le_bytes).collect();
    write_formats(vec![(CF_UNICODETEXT.0 as u32, bytes)])
}
pub fn image_formats(path: &Path) -> Result<Vec<(u32,Vec<u8>)>, String> {
    let bytes = read_image_bytes(path).map_err(|e| format!("无法读取原图：{e}"))?;
    let ClipboardSnapshot::Image { rgba, width:w, height:h, raw_original, is_animated, .. } = image_snapshot(bytes, String::new(), String::new(), SourceTrust::Authoritative).ok_or("无效或过大的图片")? else { unreachable!() };
    let mut dib = vec![0u8;40+rgba.len()];
    let header = BITMAPINFOHEADER { biSize:40, biWidth:w as i32, biHeight:h as i32, biPlanes:1, biBitCount:32, biCompression:BI_RGB.0, biSizeImage:rgba.len() as u32, ..Default::default() };
    unsafe { ptr::write_unaligned(dib.as_mut_ptr() as *mut BITMAPINFOHEADER,header); }
    for y in 0..h as usize { for x in 0..w as usize {
        let src=(y*w as usize+x)*4; let dst=40+((h as usize-1-y)*w as usize+x)*4;
        dib[dst..dst+4].copy_from_slice(&[rgba[src+2],rgba[src+1],rgba[src],rgba[src+3]]);
    } }
    let mut formats=vec![(CF_DIB.0 as u32,dib)];
    if is_animated {formats.push((CF_HDROP.0 as u32,hdrop_bytes(&[path.to_string_lossy().into_owned()])));}
    if let Some((png,"png"))=raw_original { let f=unsafe { RegisterClipboardFormatW(w!("PNG")) }; if f == 0 { return Err("注册 PNG 格式失败".into()); } formats.push((f,png)); }
    Ok(formats)
}
pub fn write_image_file_to_clipboard(path: &Path) -> Result<u32,String> { write_formats(image_formats(path)?) }
pub fn write_files_to_clipboard(paths: &[String]) -> Result<u32,String> { write_formats(vec![(CF_HDROP.0 as u32,hdrop_bytes(paths))]) }
pub fn hdrop_bytes(paths: &[String]) -> Vec<u8> {
    let mut bytes=vec![0;std::mem::size_of::<DROPFILES>()];
    let header=DROPFILES { pFiles:bytes.len() as u32, fWide:true.into(), ..Default::default() };
    unsafe { ptr::write_unaligned(bytes.as_mut_ptr() as *mut DROPFILES,header); }
    for path in paths { bytes.extend(path.encode_utf16().chain(Some(0)).flat_map(u16::to_le_bytes)); }
    bytes.extend([0,0]);
    bytes
}

pub fn process_elevated(pid: u32) -> windows::core::Result<bool> {
    use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
    use windows::Win32::System::Threading::OpenProcessToken;
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)?;
        let mut token = HANDLE::default();
        let opened = OpenProcessToken(process, TOKEN_QUERY, &mut token);
        let _ = windows::Win32::Foundation::CloseHandle(process);
        opened?;
        let mut elevation = TOKEN_ELEVATION::default();
        let mut size = 0;
        let result = GetTokenInformation(token, TokenElevation,
            Some(&mut elevation as *mut _ as *mut _), std::mem::size_of_val(&elevation) as u32, &mut size);
        let _ = windows::Win32::Foundation::CloseHandle(token);
        result?;
        Ok(elevation.TokenIsElevated != 0)
    }
}

fn validate_paste_target(pid: u32, current_pid: u32, focused: bool, expected_seq: Option<u32>, seq: u32) -> Result<(), String> {
    if pid == 0 || pid != current_pid || !focused {
        return Err("目标窗口已改变，已取消自动发送".into());
    }
    if expected_seq.is_some_and(|expected| expected == 0 || seq == 0 || expected != seq) {
        return Err("剪贴板在粘贴前已被其他程序更新，已取消自动发送".into());
    }
    Ok(())
}

/// 在后台恢复焦点；完成后报告实际发送结果，由 UI 决定是否隐藏。
pub fn restore_focus_and_paste(
    target_raw: isize,
    expected_seq: Option<u32>,
    still_current: impl Fn() -> bool + Send + 'static,
    done: impl FnOnce(Result<(), String>) + Send + 'static,
) {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(HWND(target_raw as *mut _), Some(&mut pid)); }
    thread::spawn(move || {
        let result = (|| unsafe {
            let target = HWND(target_raw as *mut _);
            let manual = "已写入剪贴板，请手动 Ctrl+V";
            let own_elevated = process_elevated(std::process::id()).map_err(|_| manual.to_string())?;
            match process_elevated(pid) {
                Ok(true) if !own_elevated => return Err(format!("目标程序以管理员身份运行；{manual}")),
                Err(error) if pid != 0 && !own_elevated && error.code() == windows::core::HRESULT::from_win32(5) => {
                    return Err(format!("目标进程权限受限（可能以管理员身份运行）；{manual}"));
                }
                Err(_) => return Err(manual.into()),
                _ => {}
            }
            if !still_current() { return Err("粘贴已取消".into()); }
            if GetForegroundWindow() != target {
                if !crate::win_hooks::activate_window(target) { return Err(manual.into()); }
                thread::sleep(Duration::from_millis(75));
                if GetForegroundWindow() != target { return Err(manual.into()); }
            }
            let key_event = |vk: VIRTUAL_KEY, up| INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 { ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: MapVirtualKeyW(vk.0 as u32, MAPVK_VK_TO_VSC) as u16,
                    dwFlags: if up { KEYEVENTF_KEYUP } else { Default::default() },
                    ..Default::default()
                } },
            };
            let mut inputs = Vec::new();
            for vk in [VK_LWIN, VK_RWIN, VK_MENU, VK_SHIFT, VK_CONTROL] {
                if windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(vk.0 as i32) < 0 {
                    inputs.push(key_event(vk, true));
                }
            }
            inputs.extend([key_event(VK_CONTROL, false), key_event(VK_V, false), key_event(VK_V, true), key_event(VK_CONTROL, true)]);
            let mut current_pid = 0;
            if IsWindow(target).as_bool() {
                GetWindowThreadProcessId(target, Some(&mut current_pid));
            }
            validate_paste_target(pid, current_pid, GetForegroundWindow() == target, expected_seq, GetClipboardSequenceNumber())?;
            if !still_current() { return Err("粘贴已取消".into()); }
            if SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) != inputs.len() as u32 { return Err(manual.into()); }
            Ok(())
        })();
        done(result);
    });
}

/// 供钩子使用：发送无害虚拟键 0xE8 阻止松开 Win 键时弹出开始菜单
pub fn suppress_start_menu() {
    let inputs = [
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0xE8),
                    wScan: 0,
                    dwFlags: Default::default(),
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0xE8),
                    wScan: 0,
                    dwFlags: KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
    ];
    unsafe {
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}


// Shell 图标及 GDI 位图各有独立所有权，任何错误分支均成对释放。
pub fn extract_exe_icon_rgba(exe_path: &Path) -> Option<(u32, u32, Vec<u8>)> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Graphics::Gdi::{GetDC, ReleaseDC, GetDIBits, GetObjectW, DeleteObject, BITMAP, BITMAPINFO, HDC, DIB_RGB_COLORS};
    use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
    use windows::Win32::UI::Shell::{SHGetFileInfoW, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGFI_SMALLICON};
    use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, ICONINFO, HICON};
    struct Icon(HICON);
    impl Drop for Icon { fn drop(&mut self) { unsafe { let _ = DestroyIcon(self.0); } } }
    struct Bitmaps(ICONINFO);
    impl Drop for Bitmaps { fn drop(&mut self) { unsafe {
        if !self.0.hbmColor.0.is_null() { let _ = DeleteObject(self.0.hbmColor); }
        if !self.0.hbmMask.0.is_null() { let _ = DeleteObject(self.0.hbmMask); }
    } } }
    struct Dc(HDC);
    impl Drop for Dc { fn drop(&mut self) { unsafe { ReleaseDC(HWND::default(), self.0); } } }
    let path = exe_path.to_string_lossy();
    if path.is_empty() || path.starts_with(r"\\") || path.starts_with("//") || !exe_path.is_file() { return None; }
    let wide: Vec<u16> = exe_path.as_os_str().encode_wide().chain(Some(0)).collect();
    unsafe {
        let mut icon = None;
        for size in [SHGFI_LARGEICON, SHGFI_SMALLICON] {
            let mut info = SHFILEINFOW::default();
            SHGetFileInfoW(PCWSTR(wide.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(0), Some(&mut info), std::mem::size_of::<SHFILEINFOW>() as u32, SHGFI_ICON | size);
            if !info.hIcon.0.is_null() { icon = Some(Icon(info.hIcon)); break; }
        }
        let icon = icon?;
        let mut bitmaps = Bitmaps(ICONINFO::default());
        GetIconInfo(icon.0, &mut bitmaps.0).ok()?;
        let mono = bitmaps.0.hbmColor.0.is_null();
        let bitmap = if mono { bitmaps.0.hbmMask } else { bitmaps.0.hbmColor };
        let mut dimensions = BITMAP::default();
        if GetObjectW(bitmap, std::mem::size_of::<BITMAP>() as i32, Some((&mut dimensions as *mut BITMAP).cast())) == 0 { return None; }
        let w = u32::try_from(dimensions.bmWidth).ok()?;
        let full_h = u32::try_from(dimensions.bmHeight).ok()?;
        let h = if mono { full_h / 2 } else { full_h };
        if w == 0 || h == 0 || w > 256 || full_h > 512 { return None; }
        let dc = Dc(GetDC(HWND::default()));
        if dc.0.0.is_null() { return None; }
        let read = |bitmap, height| {
            let mut info = BITMAPINFO { bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: w as i32, biHeight: -(height as i32), biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() }, ..Default::default() };
            let mut pixels = vec![0u8; (w*height*4) as usize];
            (GetDIBits(dc.0, bitmap, 0, height, Some(pixels.as_mut_ptr().cast()), &mut info, DIB_RGB_COLORS) == height as i32).then_some(pixels)
        };
        let mut pixels = read(bitmap, full_h)?;
        let mask = if mono { Some(pixels[..(w*h*4) as usize].to_vec()) }
            else if pixels.as_chunks::<4>().0.iter().all(|p| p[3] == 0) { read(bitmaps.0.hbmMask, h) } else { None };
        if mono { pixels.drain(..(w*h*4) as usize); }
        let zero_alpha = pixels.as_chunks::<4>().0.iter().all(|p| p[3] == 0);
        for (i, pixel) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            pixel.swap(0,2);
            if zero_alpha { pixel[3] = if mask.as_ref().map_or(pixel[..3].iter().any(|&c| c != 0), |m| m[i*4] == 0) { 255 } else { 0 }; }
            else if pixel[3] > 0 { // Win32 彩色图标为预乘 alpha，转换成 image 库使用的直 alpha。
                for c in 0..3 { pixel[c] = ((pixel[c] as u16 * 255) / pixel[3] as u16).min(255) as u8; }
            }
        }
        let image = image::RgbaImage::from_raw(w,h,pixels)?;
        let image = image::imageops::resize(&image,32,32,image::imageops::FilterType::Triangle);
        Some((32,32,image.into_raw()))
    }
}

struct ShellApartment(bool);
impl ShellApartment {
    fn enter() -> Self { Self(unsafe { windows::Win32::System::Com::CoInitializeEx(None,windows::Win32::System::Com::COINIT_APARTMENTTHREADED) }.is_ok()) }
}
impl Drop for ShellApartment {
    fn drop(&mut self) { if self.0 { unsafe { windows::Win32::System::Com::CoUninitialize(); } } }
}

// 模态框只禁用当前 STA 创建的临时拥有者，不跨线程占用 winit 的窗口。
struct OwnerWindow(HWND);
impl OwnerWindow {
    fn dialog(apartment: &ShellApartment) -> Result<Self, String> {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
        };
        if !apartment.0 {
            return Err("无法初始化文件对话框的 STA 线程".into());
        }
        let (x, y) = crate::win_hooks::cursor_position();
        unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST, w!("STATIC"), w!(""), WS_POPUP,
                x, y, 0, 0, None, None, None, None,
            )
        }
        .map(Self)
        .map_err(|e| format!("无法创建文件对话框所属窗口：{e}"))
    }
}
impl Drop for OwnerWindow {
    fn drop(&mut self) {
        unsafe { let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(self.0); }
    }
}

/// 只把允许的网络协议交给系统处理，不能打开任意文件或命令。
pub fn external_url(text: &str, email: bool) -> Result<String, String> {
    let text = text.trim();
    if text.is_empty() || text.chars().any(|c| c.is_control() || c.is_whitespace()) { return Err("链接含空白或控制字符".into()); }
    if email {
        if !text.contains('@') || text.contains([':', '?', '#', '&']) { return Err("邮箱格式不正确".into()); }
        return Ok(format!("mailto:{text}"));
    }
    let url = if text.to_ascii_lowercase().starts_with("www.") { format!("https://{text}") } else { text.into() };
    if !["http://", "https://", "ftp://"].iter().any(|prefix|url.to_ascii_lowercase().starts_with(prefix) && url.len()>prefix.len()) { return Err("仅允许 HTTP、HTTPS 或 FTP 链接".into()); }
    Ok(url)
}

pub fn open_url_or_mailto(text: &str, email: bool) -> Result<(), String> {
    let url=external_url(text,email)?;
    let _apartment=ShellApartment::enter();
    let wide: Vec<u16> = url.encode_utf16().chain(Some(0)).collect();
    let result=unsafe { windows::Win32::UI::Shell::ShellExecuteW(None,w!("open"),windows::core::PCWSTR(wide.as_ptr()),None,None,windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL) };
    if result.0 as isize <= 32 { return Err("无法打开系统关联程序".into()); }
    Ok(())
}

pub fn first_local_path(text: &str) -> Option<&Path> {
    text.lines().map(str::trim).filter(|s| !s.starts_with(r"\\") && !s.starts_with("//")).map(Path::new).find(|p| p.is_absolute() && p.exists())
}

pub fn reveal_in_explorer(text: &str) -> Result<(), String> {
    use windows::Win32::UI::Shell::{ILCreateFromPathW,ILFree,SHOpenFolderAndSelectItems};
    use std::os::windows::ffi::OsStrExt;
    let path=first_local_path(text).ok_or("未找到可定位的本地文件")?;
    let _apartment=ShellApartment::enter();
    let wide:Vec<u16>=path.as_os_str().encode_wide().chain(Some(0)).collect();
    unsafe {
        let pidl=ILCreateFromPathW(windows::core::PCWSTR(wide.as_ptr()));
        if !pidl.is_null() {
            let result=SHOpenFolderAndSelectItems(pidl,None,0);
            ILFree(Some(pidl));
            if result.is_ok() { return Ok(()); }
        }
    }
    std::process::Command::new("explorer.exe").arg(format!("/select,{}",path.display())).spawn().map_err(|e|e.to_string())?;
    Ok(())
}

pub fn save_image_as(src: &Path, id: i64) -> Result<Option<std::path::PathBuf>, String> {
    use windows::Win32::UI::Controls::Dialogs::{GetSaveFileNameW,CommDlgExtendedError,OPENFILENAMEW,OFN_OVERWRITEPROMPT,OFN_PATHMUSTEXIST,OFN_NOCHANGEDIR};
    use std::os::windows::ffi::OsStringExt;
    let apartment=ShellApartment::enter();
    let owner=OwnerWindow::dialog(&apartment)?;
    let mut name=[0u16;32768];
    for (slot,c) in name.iter_mut().zip(format!("LitePaste_{id}.png").encode_utf16()) { *slot=c; }
    let mut dialog=OPENFILENAMEW { lStructSize:std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner:owner.0,
        lpstrFile:PWSTR(name.as_mut_ptr()),nMaxFile:name.len() as u32,
        lpstrFilter:w!("PNG 图片 (*.png)\0*.png\0所有文件 (*.*)\0*.*\0\0"),lpstrDefExt:w!("png"),
        Flags:OFN_OVERWRITEPROMPT|OFN_PATHMUSTEXIST|OFN_NOCHANGEDIR,..Default::default() };
    if !unsafe { GetSaveFileNameW(&mut dialog) }.as_bool() {
        let code=unsafe { CommDlgExtendedError() }.0;
        return if code==0 { Ok(None) } else { Err(format!("保存对话框失败：{code}")) };
    }
    let end=name.iter().position(|&v|v==0).unwrap_or(name.len());
    let dest=std::path::PathBuf::from(std::ffi::OsString::from_wide(&name[..end]));
    copy_image_as_png(src,&dest)?;
    Ok(Some(dest))
}

fn copy_image_as_png(src: &Path, dest: &Path) -> Result<(), String> {
    let source=std::fs::canonicalize(src).map_err(|e|e.to_string())?;
    if std::fs::canonicalize(dest).is_ok_and(|p|p==source) { return Err("不能覆盖原始图片，请选择其他位置".into()); }
    // 导入图片可能是 JPEG/WebP；PNG 扩展名必须对应真正的 PNG 数据。
    let reader=image::ImageReader::open(src).map_err(|e|e.to_string())?.with_guessed_format().map_err(|e|e.to_string())?;
    if reader.format()==Some(image::ImageFormat::Png) {
        std::fs::copy(src,dest).map_err(|e|e.to_string())?;
    } else { reader.decode().map_err(|e|e.to_string())?.save_with_format(dest,image::ImageFormat::Png).map_err(|e|e.to_string())?; }
    Ok(())
}

pub fn choose_backup_path(save:bool,encrypted:bool)->Result<Option<std::path::PathBuf>,String> {
    use windows::Win32::UI::Controls::Dialogs::*;
    use std::os::windows::ffi::OsStringExt;
    let apartment=ShellApartment::enter();
    let owner=OwnerWindow::dialog(&apartment)?;
    let mut name=vec![0u16;32768];
    if save {let text:Vec<_>=if encrypted {"LitePaste.lpbackup"} else {"LitePaste.zip"}.encode_utf16().collect();name[..text.len()].copy_from_slice(&text);}
    let mut dialog=OPENFILENAMEW {lStructSize:std::mem::size_of::<OPENFILENAMEW>() as u32,lpstrFile:PWSTR(name.as_mut_ptr()),nMaxFile:name.len() as u32,
        hwndOwner:owner.0,
        lpstrFilter:w!("LitePaste 备份\0*.lpbackup;*.zip\0所有文件\0*.*\0\0"),lpstrDefExt:if encrypted {w!("lpbackup")}else{w!("zip")},
        Flags:OFN_NOCHANGEDIR|OFN_PATHMUSTEXIST|if save {OFN_OVERWRITEPROMPT}else{OFN_FILEMUSTEXIST},..Default::default()};
    let ok=unsafe {if save {GetSaveFileNameW(&mut dialog)}else{GetOpenFileNameW(&mut dialog)}};
    if !ok.as_bool(){let code=unsafe {CommDlgExtendedError()}.0;return if code==0 {Ok(None)}else{Err(format!("备份文件对话框失败：{code}"))};}
    let end=name.iter().position(|&v|v==0).unwrap_or(name.len());Ok(Some(std::ffi::OsString::from_wide(&name[..end]).into()))
}
pub fn choose_data_directory(initial_dir: Option<&Path>) -> Result<Option<std::path::PathBuf>, String> {
    choose_directory_with_title(
        w!("选择存储目录（支持空文件夹、普通目录或已有数据目录）"),
        initial_dir,
    )
}

pub fn choose_ocr_model_directory() -> Result<Option<std::path::PathBuf>, String> {
    choose_directory_with_title(w!("选择自定义 PP-OCR ONNX 模型文件夹"), None)
}

fn choose_directory_with_title(
    title: windows::core::PCWSTR,
    initial_dir: Option<&Path>,
) -> Result<Option<std::path::PathBuf>, String> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::ERROR_CANCELLED;
    use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};
    use windows::Win32::UI::Shell::*;

    struct CoMemWide(PWSTR);
    impl Drop for CoMemWide {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    CoTaskMemFree(Some(self.0 .0.cast()));
                }
            }
        }
    }

    let apartment = ShellApartment::enter();
    let owner = OwnerWindow::dialog(&apartment)?;
    unsafe {
        if let Ok(dialog) =
            CoCreateInstance::<_, IFileOpenDialog>(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)
        {
            let opts = dialog
                .GetOptions()
                .map_err(|e| format!("读取目录对话框选项失败：{e}"))?;
            dialog
                .SetOptions(
                    opts | FOS_PICKFOLDERS
                        | FOS_FORCEFILESYSTEM
                        | FOS_PATHMUSTEXIST
                        | FOS_NOCHANGEDIR,
                )
                .map_err(|e| format!("配置目录对话框失败：{e}"))?;
            let _ = dialog.SetTitle(title);
            let _ = dialog.SetOkButtonLabel(w!("选择此目录"));
            if let Some(dir) = initial_dir.filter(|p| p.is_dir()) {
                let normalized = crate::backup::clean_local_path(dir);
                let wide: Vec<u16> = normalized
                    .as_os_str()
                    .encode_wide()
                    .chain(Some(0))
                    .collect();
                if let Ok(folder) =
                    SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(wide.as_ptr()), None)
                {
                    let _ = dialog.SetFolder(&folder);
                }
            }
            match dialog.Show(owner.0) {
                Ok(()) => {}
                Err(err) if err.code() == ERROR_CANCELLED.to_hresult() => return Ok(None),
                Err(err) => return Err(format!("目录选择对话框失败：{err}")),
            }
            let item = dialog
                .GetResult()
                .map_err(|e| format!("读取所选目录失败：{e}"))?;
            let raw_pwstr = item
                .GetDisplayName(SIGDN_FILESYSPATH)
                .map_err(|e| format!("解析所选目录路径失败：{e}"))?;
            let guard = CoMemWide(raw_pwstr);
            if guard.0.is_null() {
                return Err("无法读取所选目录路径".into());
            }
            let mut len = 0usize;
            while *guard.0 .0.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(guard.0 .0, len);
            return Ok(Some(std::ffi::OsString::from_wide(slice).into()));
        }

        // 极精简系统环境下若 IFileOpenDialog COM 组件不可用，回退传统目录框并用 IShellItem 支持长路径
        let info = BROWSEINFOW {
            hwndOwner: owner.0,
            lpszTitle: title,
            ulFlags: BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE,
            ..Default::default()
        };
        let pidl = SHBrowseForFolderW(&info);
        if pidl.is_null() {
            return Ok(None);
        }
        let item_res = SHCreateItemFromIDList::<IShellItem>(pidl);
        CoTaskMemFree(Some(pidl.cast()));
        let item = item_res.map_err(|e| format!("无法读取所选目录：{e}"))?;
        let raw_pwstr = item
            .GetDisplayName(SIGDN_FILESYSPATH)
            .map_err(|e| format!("解析所选目录路径失败：{e}"))?;
        let guard = CoMemWide(raw_pwstr);
        if guard.0.is_null() {
            return Err("无法读取所选目录路径".into());
        }
        let mut len = 0usize;
        while *guard.0 .0.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(guard.0 .0, len);
        Ok(Some(std::ffi::OsString::from_wide(slice).into()))
    }
}

pub fn choose_rapidocr_executable() -> Result<Option<std::path::PathBuf>, String> {
    use windows::Win32::UI::Controls::Dialogs::*;
    use std::os::windows::ffi::OsStringExt;
    let apartment = ShellApartment::enter();
    let owner = OwnerWindow::dialog(&apartment)?;
    let mut name = vec![0u16; 32768];
    let mut dialog = OPENFILENAMEW {
        hwndOwner: owner.0,
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        lpstrFile: PWSTR(name.as_mut_ptr()),
        nMaxFile: name.len() as u32,
        lpstrFilter: w!("RapidOCR-json 可执行文件\0*.exe\0所有文件\0*.*\0\0"),
        lpstrTitle: w!("选择外部 RapidOCR-json.exe"),
        Flags: OFN_NOCHANGEDIR | OFN_PATHMUSTEXIST | OFN_FILEMUSTEXIST,
        ..Default::default()
    };
    let ok = unsafe { GetOpenFileNameW(&mut dialog) };
    if !ok.as_bool() {
        let code = unsafe { CommDlgExtendedError() }.0;
        return if code == 0 { Ok(None) } else { Err(format!("文件选择对话框失败：{code}")) };
    }
    let end = name.iter().position(|&v| v == 0).unwrap_or(name.len());
    Ok(Some(std::ffi::OsString::from_wide(&name[..end]).into()))
}

#[cfg(test)]
mod relay_tests;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn semantic_capture_matrix() {
        let run=|paths:Vec<&str>,plain:Option<&str>,shell,effect,png,dib|CapturedFormats{paths:paths.into_iter().map(str::to_owned).collect(),plain:plain.map(str::to_owned),shell,effect,png,dib,..Default::default()}.classify(None,"Editor".into(),String::new(),SourceTrust::FallbackForeground,true);
        let paths=vec![r"project\asset.png"];let name=Some("ASSET.PNG");
        assert!(matches!(run(paths.clone(),name,true,None,None,None),Some(ClipboardSnapshot::Files{..})));
        assert!(matches!(run(paths.clone(),Some("caption"),false,Some(2),None,None),Some(ClipboardSnapshot::Files{..})));
        assert!(matches!(run(paths,name,false,None,None,None),Some(ClipboardSnapshot::Files{..})));
        assert!(matches!(run(vec!["a.png","b.png"],Some("正文"),false,None,None,None),Some(ClipboardSnapshot::Text{..})));
        let store=crate::storage::tests::fixture();let missing=store.data_dir().join("SyncClipboard/missing.png");let missing=missing.to_str().unwrap();
        let mut png=std::io::Cursor::new(Vec::new());image::RgbaImage::from_pixel(1,1,image::Rgba([1,2,3,255])).write_to(&mut png,image::ImageFormat::Png).unwrap();
        for (png,dib) in [(Some(png.into_inner()),None),(None,Some(dib(1,&[3,2,1,255])))] {let Some(ClipboardSnapshot::Image{hash,trust,source_app,..})=run(vec![missing],None,false,None,png,dib) else {panic!()};assert_eq!(hash,compute_static_rgba_hash(1,1,&[1,2,3,255]));assert_eq!(trust,SourceTrust::Relay);assert_eq!(source_app,"SyncClipboard");}
        assert!(run(vec![missing],None,false,None,None,None).is_none());assert!(run(vec![missing,missing],None,false,None,None,None).is_none());
        assert!(is_im_or_managed_cache_image(r"C:\chat\FileStorage\Image\x.png",None));assert!(!is_ephemeral_clipboard_image(r"C:\chat\FileStorage\Image\x.png"));
        assert_eq!(compute_static_rgba_hash(1,1,&[1,2,3,0]),compute_static_rgba_hash(1,1,&[9,8,7,0]));assert_ne!(compute_static_rgba_hash(2,1,&[0;8]),compute_static_rgba_hash(1,2,&[0;8]));
    }
    #[test]
    fn animated_files_keep_original_and_distinct_second_frames() {
        let store=crate::storage::tests::fixture();
        for (fmt,start,end1,end2) in [
            ("gif","47494638396101000100810000ff000000000000000000000021ff0b4e45545343415045322e30030100000021f904000a0000002c0000000001000100000804000104040021f904010a0001002c000000000100010081","0000ff000000000000000000080400010404003b","008000000000000000000000080400010404003b"),
            ("webp","524946468400000057454250565038580a00000002000000000000000000414e494d06000000000000000000414e4d4628000000000000000000000000000000640000025650384c0f0000002f000000000710fd8ffe0722a2ff0100414e4d4628000000000000000000000000000000640000005650384c0f0000002f0000000007","10d1fffe0722a2ff0100","50c088fe0722a2ff0100"),
            ("apng","89504e470d0a1a0a0000000d49484452000000010000000108060000001f15c489000000086163544c0000000200000000f38d93700000001a6663544c0000000000000001000000010000000000000000006403e80000b37e63cd0000000d49444154789c63f8cfc0f01f00050001ff89993d1d0000001a6663544c0000000100000001000000010000000000000000006403e80000280d8919000000116664415400000002789c63","6060f8ff1f00030201fff57ba5d70000000049454e44ae426082","606860f80f0002840180e909f8640000000049454e44ae426082")]{
            let mut hashes=Vec::new();for end in [end1,end2]{let hex=format!("{start}{end}");let bytes:Vec<_>=(0..hex.len()).step_by(2).map(|i|u8::from_str_radix(&hex[i..i+2],16).unwrap()).collect();assert_eq!(detect_animated_format(&bytes),Some(fmt));
                let ClipboardSnapshot::Image{rgba,raw_original,hash,is_animated,width,height,..}=image_snapshot(bytes.as_slice(),String::new(),String::new(),SourceTrust::Authoritative).unwrap() else {panic!()};assert!(is_animated);assert_eq!(rgba,[255,0,0,255]);let (original,ext)=raw_original.unwrap();let crate::storage::UpsertImageOutcome::Inserted{image_path,..}=store.upsert_image_snapshot(&rgba,Some((&original,ext)),width,height,&hash,"Editor","",SourceTrust::Authoritative).unwrap() else {panic!()};
                assert_eq!(image_path.extension().unwrap(),if fmt=="apng"{"png"}else{fmt});assert_eq!(std::fs::read(&image_path).unwrap(),bytes);assert!(image_formats(&image_path).unwrap().iter().any(|(format,_)|*format==CF_HDROP.0 as u32));hashes.push(hash);
            }assert_ne!(hashes[0],hashes[1]);
        }
    }
    #[test]
    fn cf_html_offsets_and_readable_text() {
        let raw="<p>你好 &amp; &#x1F600;</p><table><tr><td>A</td><td>B</td></tr></table><script>bad()</script>";
        let payload=ensure_cf_html_payload(raw.as_bytes());
        let text=String::from_utf8(payload.clone()).unwrap();
        let offset=|key:&str| text.lines().find_map(|l|l.strip_prefix(key)).unwrap().parse::<usize>().unwrap();
        assert_eq!(&payload[offset("StartFragment:")..offset("EndFragment:")],raw.as_bytes());
        assert_eq!(offset("EndHTML:"),payload.len());
        assert_eq!(&payload[offset("StartHTML:")..offset("StartHTML:")+6],b"<html>");
        assert_eq!(ensure_cf_html_payload(&payload),payload);
        assert_eq!(strip_html_to_text(&payload),"你好 & 😀\nA\tB");
        assert_eq!(strip_html_to_text(b"<head>hidden</head><body><ul><li>A&nbsp;&lt;</li><li>&quot;B&#39;</li></ul><style>x</style></body>"),"• A <\n• \"B'");
        let formats=rich_text_formats("plain",Some(raw.as_bytes()),Some(b"{\\rtf1 plain}"));assert_eq!(formats.len(),3);
    }

    #[test]
    fn image_export_preserves_png_and_converts_jpeg() {
        let dir=std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/image-export-tests").join(std::process::id().to_string());
        std::fs::create_dir_all(&dir).unwrap();
        let png=dir.join("source.png");let jpeg=dir.join("source.jpg");let dest=dir.join("export.png");
        let pixels=image::RgbImage::from_pixel(1,1,image::Rgb([40,80,120]));pixels.save(&png).unwrap();pixels.save(&jpeg).unwrap();
        copy_image_as_png(&png,&dest).unwrap();assert_eq!(std::fs::read(&png).unwrap(),std::fs::read(&dest).unwrap());
        assert!(copy_image_as_png(&png,&png).is_err());
        copy_image_as_png(&jpeg,&dest).unwrap();assert_eq!(image::guess_format(&std::fs::read(dest).unwrap()).unwrap(),image::ImageFormat::Png);
    }

    pub(super) fn dib(height: i32, pixels: &[u8]) -> Vec<u8> {
        let mut b = vec![0; 40];
        let header = BITMAPINFOHEADER { biSize: 40, biWidth: 1, biHeight: height, biPlanes: 1, biBitCount: 32, ..Default::default() };
        unsafe { ptr::write_unaligned(b.as_mut_ptr() as *mut BITMAPINFOHEADER, header); }
        b.extend_from_slice(pixels);
        b
    }
    #[test]
    #[ignore = "需要 Windows Shell，验证应用图标和 GDI/USER 资源释放"]
    fn application_icons_release_gdi_handles() {
        use windows::Win32::System::Threading::{GetGuiResources, GetCurrentProcess, GR_GDIOBJECTS, GR_USEROBJECTS};
        let exe = std::env::current_exe().unwrap();
        assert_eq!(extract_exe_icon_rgba(&exe).unwrap().2.len(),32*32*4);
        let count = || unsafe { (GetGuiResources(GetCurrentProcess(),GR_GDIOBJECTS),GetGuiResources(GetCurrentProcess(),GR_USEROBJECTS)) };
        let before = count();
        for _ in 0..40 { assert!(extract_exe_icon_rgba(&exe).is_some()); }
        assert_eq!(count(),before);
        assert!(extract_exe_icon_rgba(Path::new(r"\\server\missing.exe")).is_none());
    }

    #[test]
    fn managed_directory_normalizes_prefix_and_checks_boundary() {
        let root=Path::new(r"\\?\D:\DATA\images");assert!(path_under_dir(Path::new("d:/data/images/photo.png"),root));assert!(!path_under_dir(Path::new("d:/data/images2/photo.png"),root));assert!(!path_under_dir(Path::new("d:/data/images/../../outside.png"),root));assert!(!path_under_dir(Path::new(r"D:\DATA\images\..\images\..\secret.png"),root));assert!(is_im_or_managed_cache_image("//?/D:/data/Images/photo.png",Some(root)));
        let good=dib(1,&[1,2,3,255]);assert!(is_valid_dib(&good));assert!(!is_valid_dib(&good[..40]));let mut invalid=good;invalid[16..20].copy_from_slice(&BI_BITFIELDS.0.to_le_bytes());assert!(!is_valid_dib(&invalid));
    }
    #[test]
    fn dib_bounds_and_compression() {
        for len in 0..40 { assert!(read_dib_rgba(&vec![0;len]).is_none()); }
        assert!(read_dib_rgba(&dib(2, &[0;4])).is_none());
        assert!(read_dib_rgba(&dib(i32::MIN, &[])).is_none());
        let mut b = dib(1, &[0;4]);
        b[16..20].copy_from_slice(&1u32.to_le_bytes());
        assert!(read_dib_rgba(&b).is_none());
    }
    #[test]
    fn transparent_row_is_preserved() {
        let (rgba,_,_) = read_dib_rgba(&dib(-2, &[3,2,1,0,6,5,4,128])).unwrap();
        assert_eq!(rgba, [1,2,3,0,4,5,6,128]);
        assert_eq!(read_dib_rgba(&dib(1, &[3,2,1,0])).unwrap().0, [1,2,3,255]);
    }
    #[test]
    fn bitfields_and_bottom_up() {
        let mut b = dib(2, &[]);
        b[16..20].copy_from_slice(&BI_BITFIELDS.0.to_le_bytes());
        for mask in [0xffu32,0xff00,0xff0000] { b.extend(mask.to_le_bytes()); }
        b.extend([1,2,3,0,4,5,6,0]);
        assert_eq!(read_dib_rgba(&b).unwrap().0, [4,5,6,255,1,2,3,255]);
        b.truncate(51);
        assert!(read_dib_rgba(&b).is_none());
    }
    #[test]
    fn writeback_duplicate_external_and_expiry() {
        let now=Instant::now(); let mut guard=WritebackGuard::default();
        guard.record(10,vec![(13,2,[1;32])],now);
        assert!(guard.expected(10,now).is_some());
        assert!(guard.expected(11,now).is_none());
        let state = Mutex::new(guard);
        let expected = expected_writeback(&state, 10).unwrap();
        // 模拟延迟渲染时另一写入已开始，旧指纹仍可独立使用。
        state.try_lock().unwrap().record(11, vec![(13,2,[2;32])], now);
        assert_eq!(expected, [(13,2,[1;32])]);
        assert!(state.lock().unwrap().expected(10,now+Duration::from_secs(2)).is_none());
    }

    #[test]
    fn missing_image_reports_reason_before_opening_clipboard() {
        let missing = Path::new("");
        assert!(image_formats(missing).unwrap_err().contains("无法读取原图"));
    }

    #[test]
    fn automatic_paste_requires_original_window_and_sequence() {
        for expected in [None, Some(12)] {
            assert!(validate_paste_target(1, 1, true, expected, 12).is_ok());
        }
        assert!(validate_paste_target(1, 1, true, Some(0), 12).is_err());
        assert!(validate_paste_target(1, 1, true, Some(12), 0).is_err());
        for (pid, focused) in [(0,true),(2,true),(1,false)] {
            assert!(validate_paste_target(1, pid, focused, Some(12), 12).is_err());
        }
        assert_eq!(validate_paste_target(1, 1, true, Some(12), 13).unwrap_err(),
            "剪贴板在粘贴前已被其他程序更新，已取消自动发送");
    }

    #[test]
    fn owned_sequence_verification_rejects_external_takeover() {
        assert_eq!(verify_owned_sequence(42, true, 42), 42);
        assert_eq!(verify_owned_sequence(42, false, 42), 0);
        assert_eq!(verify_owned_sequence(42, true, 43), 0);
        assert_eq!(verify_owned_sequence(0, true, 0), 0);
    }

    #[test]
    #[ignore = "需要 Windows 桌面剪贴板，验证 CloseClipboard 合成格式后的序列号与自动粘贴校验"]
    fn write_formats_captures_post_close_sequence_for_synthesized_formats() {
        use windows::Win32::System::DataExchange::EnumClipboardFormats;
        use windows::Win32::System::StationsAndDesktops::{
            GetProcessWindowStation, GetUserObjectInformationW, UOI_NAME,
        };
        // 子进程必须再次确认所在窗口站，避免本地误运行 --ignored 改写用户剪贴板。
        if std::env::var("GITHUB_ACTIONS").as_deref() != Ok("true") {
            let expected = std::env::var("LITEPASTE_TEST_STATION").expect("请用 tools/native_tests.py");
            assert!(expected.starts_with("LPTest-"));
            let mut name = [0u16; 128];
            unsafe {
                let station = GetProcessWindowStation().unwrap();
                GetUserObjectInformationW(
                    HANDLE(station.0), UOI_NAME, Some(name.as_mut_ptr().cast()),
                    std::mem::size_of_val(&name) as u32, None,
                ).unwrap();
            }
            let count = name.iter().position(|&c| c == 0).unwrap();
            assert_eq!(String::from_utf16_lossy(&name[..count]), expected);
        }
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, HWND_MESSAGE, WS_OVERLAPPED,
        };
        struct RestoreClipboard {
            saved: Vec<(u32, Vec<u8>)>,
            fmt_exclude: u32,
        }
        impl Drop for RestoreClipboard {
            fn drop(&mut self) {
                if self.saved.is_empty() { return; }
                let Some(_guard) = open_clipboard_with_retry(HWND::default()) else { return; };
                unsafe {
                    if EmptyClipboard().is_err() { return; }
                    for (format, bytes) in &self.saved {
                        if let Ok(mem) = GlobalMemGuard::new(bytes) {
                            if SetClipboardData(*format, HANDLE(mem.0.0)).is_ok() {
                                mem.into_raw();
                            }
                        }
                    }
                    if self.fmt_exclude != 0 {
                        if let Ok(mem) = GlobalMemGuard::new(&1u32.to_le_bytes()) {
                            if SetClipboardData(self.fmt_exclude, HANDLE(mem.0.0)).is_ok() {
                                mem.into_raw();
                            }
                        }
                    }
                }
            }
        }

        let fmt_exclude = unsafe { RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing")) };
        let fmt_history = unsafe { RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory")) };
        let mut saved = Vec::new();
        {
            let _guard = open_clipboard_with_retry(HWND::default()).expect("打开剪贴板备份原内容失败");
            unsafe {
                let mut fmt = 0;
                loop {
                    fmt = EnumClipboardFormats(fmt);
                    if fmt == 0 { break; }
                    if matches!(fmt, 1 | 2 | 7 | 16 | 17) { continue; }
                    if let Some(bytes) = copy_format(fmt, 16 * 1024 * 1024) {
                        saved.push((fmt, bytes));
                    }
                }
            }
        }
        let _restore = RestoreClipboard { saved, fmt_exclude };
        let owner = OwnerWindow(unsafe {
            CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                w!("LitePasteSeqProbe"),
                WS_OVERLAPPED,
                0, 0, 0, 0,
                HWND_MESSAGE,
                None,
                None,
                None,
            ).expect("创建临时剪贴板宿主窗口失败")
        });
        let pid = std::process::id();
        type Formats = Vec<(u32, Vec<u8>)>;
        let cases: Vec<(&str, Formats)> = vec![
            ("text", vec![(CF_UNICODETEXT.0 as u32, "probe\0".encode_utf16().flat_map(u16::to_le_bytes).collect())]),
            ("dib", vec![(CF_DIB.0 as u32, dib(1, &[1, 2, 3, 255]))]),
            ("files", vec![(CF_HDROP.0 as u32, hdrop_bytes(&[r"C:\probe.txt".into()]))]),
        ];
        for (label, mut formats) in cases {
            if fmt_exclude != 0 { formats.push((fmt_exclude, 1u32.to_le_bytes().to_vec())); }
            if fmt_history != 0 { formats.push((fmt_history, 0u32.to_le_bytes().to_vec())); }
            let seq = write_formats_with_owner(owner.0, formats).expect(label);
            let live_seq = unsafe { GetClipboardSequenceNumber() };
            assert_ne!(seq, 0, "{label}: 序列号不应为 0");
            assert_eq!(seq, live_seq, "{label}: CloseClipboard 后序列号必须与返回值一致");
            assert!(
                validate_paste_target(pid, pid, true, Some(seq), live_seq).is_ok(),
                "{label}: 自动粘贴前序列号校验应放行"
            );
            assert!(take_ignore_next_update(), "{label}: 回写自触发防回环应命中");
        }
    }
    #[test]
    fn v4_masks_and_24bit_padding() {
        let mut b = dib(-1, &[]);
        b.resize(108, 0);
        b[..4].copy_from_slice(&108u32.to_le_bytes());
        b[16..20].copy_from_slice(&BI_BITFIELDS.0.to_le_bytes());
        for (i, mask) in [0xffu32, 0xff00, 0xff0000, 0xff000000].iter().enumerate() {
            b[40+i*4..44+i*4].copy_from_slice(&mask.to_le_bytes());
        }
        b.extend([1, 2, 3, 128]);
        assert_eq!(read_dib_rgba(&b).unwrap().0, [1, 2, 3, 128]);
        b[44..48].copy_from_slice(&0xffu32.to_le_bytes());
        assert!(read_dib_rgba(&b).is_none());
        let mut rgb = dib(1, &[3, 2, 1, 0]);
        rgb[14..16].copy_from_slice(&24u16.to_le_bytes());
        assert_eq!(read_dib_rgba(&rgb).unwrap().0, [1, 2, 3, 255]);
        rgb.pop();
        assert!(read_dib_rgba(&rgb).is_none());
    }
    #[test]
    fn invalid_png_retries_dib_only_after_decode_fails() {
        let mut png = vec![0;33];
        png[..16].copy_from_slice(b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR");
        png[19] = 1;
        png[23] = 1;
        assert_eq!(png_dimensions(&png), Some((1,1)));
        let formats = CapturedFormats { png: Some(png), ..Default::default() };
        let result = formats.classify_with_fallback(None, "test".into(), String::new(),
            SourceTrust::Authoritative, false, || Some(dib(1, &[3,2,1,0])));
        assert!(matches!(result, Some(ClipboardSnapshot::Image { rgba, .. }) if rgba == [1,2,3,255]));
    }

    #[test]
    fn png_signature_dimensions_and_passthrough() {
        let image = image::RgbaImage::from_pixel(1, 1, image::Rgba([1,2,3,4]));
        let mut output = std::io::Cursor::new(Vec::new());
        image.write_to(&mut output, image::ImageFormat::Png).unwrap();
        let bytes = output.into_inner();
        assert_eq!(png_dimensions(&bytes), Some((1,1)));
        let ClipboardSnapshot::Image { raw_original, rgba, .. } = image_snapshot(bytes.as_slice(), String::new(), String::new(), SourceTrust::Authoritative).unwrap() else { panic!() };
        assert_eq!(raw_original.unwrap().0, bytes);
        assert_eq!(rgba, [1,2,3,4]);
        let mut invalid = bytes;
        invalid[16..20].copy_from_slice(&0u32.to_be_bytes());
        assert!(png_dimensions(&invalid).is_none());
    }
    #[test]
    fn system_temp_image_is_ephemeral() {
        let path = std::env::temp_dir().join("clip_xxx.png");
        assert!(is_ephemeral_clipboard_image(&path.to_string_lossy()));
        assert!(!is_ephemeral_clipboard_image("C:\\Pictures\\clip.png"));
        assert!(!is_ephemeral_clipboard_image(r"\\attacker\share\ClipboardTmp\clip.png"));
        assert!(!is_ephemeral_clipboard_image("//attacker/share/ClipboardTmp/clip.png"));
        assert!(!is_ephemeral_clipboard_image(r"\\?\UNC\attacker\share\ClipboardTmp\clip.png"));
    }

    #[test]
    fn whitespace_does_not_override_image() {
        assert!(meaningful_text("   \r\n".into()).is_none());
        assert!(meaningful_text("\t".into()).is_none());
        assert_eq!(meaningful_text(" image caption ".into()), Some(" image caption ".into()));
    }

    #[test]
    fn bounded_unterminated_text() {
        assert_eq!(read_unicode_text(&[9,0,10,0,65]), None);
        assert_eq!(read_unicode_text(&[65,0,66]), Some("A".into()));
        assert_eq!(read_unicode_text(&[0,0]),None);
    }

    #[test]
    fn unc_and_reparse_paths_never_read_as_images() {
        for unc in [
            r"\\attacker\share\nt_qq\nt_data\pic\a.png",
            "//attacker/share/filestorage/image/a.png",
            r"\\?\UNC\attacker\share\nt_qq\nt_data\pic\a.png",
        ] {
            assert!(!is_im_or_managed_cache_image(unc, None), "{unc}");
            assert!(read_image_bytes(Path::new(unc)).is_err(), "{unc}");
            let mut png = std::io::Cursor::new(Vec::new());
            image::RgbaImage::from_pixel(1, 1, image::Rgba([1, 2, 3, 255]))
                .write_to(&mut png, image::ImageFormat::Png)
                .unwrap();
            let classified = CapturedFormats {
                paths: vec![unc.to_string()],
                png: Some(png.into_inner()),
                ..Default::default()
            }
            .classify(None, "Editor".into(), String::new(), SourceTrust::Authoritative, false);
            assert!(matches!(classified, Some(ClipboardSnapshot::Files { .. })), "{unc}");
        }
        let dir = crate::storage::tests::fixture().data_dir();
        assert!(read_image_bytes(&dir).is_err());
    }
}
