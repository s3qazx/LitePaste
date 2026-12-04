use std::path::Path;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;
use windows::core::{w, PWSTR};
use windows::Win32::Foundation::{HANDLE, HGLOBAL, HWND};
use windows::Win32::Graphics::Gdi::{BITMAPINFOHEADER, BI_BITFIELDS, BI_RGB};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::{CF_DIB, CF_HDROP, CF_UNICODETEXT};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VIRTUAL_KEY,
    VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT, VK_V,
};
use windows::Win32::UI::Shell::{DragQueryFileW, DROPFILES, HDROP};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowThreadProcessId, SetForegroundWindow,
};

/// 内部回填剪贴板时的防自触发标记
static IGNORE_NEXT_UPDATE: AtomicBool = AtomicBool::new(false);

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
        source_app: String,
    },
    Files {
        paths: Vec<String>,
        source_app: String,
    },
    Image {
        rgba: Vec<u8>,
        width: u32,
        height: u32,
        source_app: String,
    },
}

/// 标记下一次剪贴板更新为自身回填，监听器应忽略
pub fn mark_ignore_next_update() {
    IGNORE_NEXT_UPDATE.store(true, Ordering::SeqCst);
}

/// 消费并检查是否应忽略本次剪贴板更新
pub fn take_ignore_next_update() -> bool {
    IGNORE_NEXT_UPDATE.swap(false, Ordering::SeqCst)
}

/// 获取指定窗口（或当前前台窗口）的进程名
pub fn get_window_process_name(hwnd: HWND) -> String {
    if hwnd.0.is_null() {
        return String::new();
    }
    unsafe {
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return String::new();
        }
        let Ok(proc_handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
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
            return String::new();
        }
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        Path::new(&full)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string()
    }
}

/// 带重试打开剪贴板（防止其他程序瞬时占锁）
fn open_clipboard_with_retry() -> bool {
    for _ in 0..6 {
        unsafe {
            if OpenClipboard(HWND(ptr::null_mut())).is_ok() {
                return true;
            }
        }
        thread::sleep(Duration::from_millis(20));
    }
    false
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
            let ptr = GlobalLock(HGLOBAL(handle.0));
            if !ptr.is_null() {
                let val = *(ptr as *const u32);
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
        "png" | "jpg" | "jpeg" | "bmp" | "webp" | "gif"
    )
}

/// 判断路径是否来自微信/微信输入法/SyncClipboard 等临时剪贴板图片目录
fn is_ephemeral_clipboard_image(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.contains("\\clipboardtmp\\")
        || lower.contains("\\rwtemp\\")
        || lower.contains("\\syncclipboard\\")
        || lower.contains("\\appdata\\local\\temp\\")
        || lower.contains("\\appdata\\locallow\\")
}

/// 从单个图片文件直接解码为 RGBA 像素（用于临时图片落盘永久保存）
fn decode_image_file_rgba(path: &str) -> Option<(Vec<u8>, u32, u32)> {
    let dyn_img = image::open(Path::new(path)).ok()?;
    let rgba = dyn_img.to_rgba8();
    let (w, h) = rgba.dimensions();
    if w == 0 || h == 0 || w > 16384 || h > 16384 {
        return None;
    }
    Some((rgba.into_raw(), w, h))
}

/// 读取当前 Windows 剪贴板快照（自动执行隐私过滤）
pub fn read_clipboard_snapshot() -> Option<ClipboardSnapshot> {
    let fg = unsafe { GetForegroundWindow() };
    let source_app = get_window_process_name(fg);
    let lower_app = source_app.to_lowercase();
    if BLOCKED_APPS.iter().any(|b| *b == lower_app) {
        return None;
    }

    if !open_clipboard_with_retry() {
        return None;
    }

    let result = unsafe {
        if has_privacy_exclusion() {
            None
        } else if IsClipboardFormatAvailable(CF_HDROP.0 as u32).is_ok() {
            let paths = read_hdrop_files();
            // 微信/微信输入法/SyncClipboard 复制图片时常同时写入 CF_HDROP 临时文件与 CF_DIB：
            // 若是单张图片且有 CF_DIB 或位于临时目录，则优先按永久图片收录，避免临时文件被删后丢失
            let mut promoted_image: Option<ClipboardSnapshot> = None;
            if let Some(ref ps) = paths {
                if ps.len() == 1 && is_image_file_path(&ps[0]) {
                    if IsClipboardFormatAvailable(CF_DIB.0 as u32).is_ok() {
                        if let Some((rgba, width, height)) = read_dib_rgba() {
                            promoted_image = Some(ClipboardSnapshot::Image {
                                rgba,
                                width,
                                height,
                                source_app: source_app.clone(),
                            });
                        }
                    }
                    if promoted_image.is_none() && is_ephemeral_clipboard_image(&ps[0]) {
                        if let Some((rgba, width, height)) = decode_image_file_rgba(&ps[0]) {
                            promoted_image = Some(ClipboardSnapshot::Image {
                                rgba,
                                width,
                                height,
                                source_app: source_app.clone(),
                            });
                        }
                    }
                }
            }
            promoted_image.or_else(|| {
                paths.map(|paths| ClipboardSnapshot::Files {
                    paths,
                    source_app: source_app.clone(),
                })
            })
        } else if IsClipboardFormatAvailable(CF_DIB.0 as u32).is_ok() {
            read_dib_rgba().map(|(rgba, width, height)| ClipboardSnapshot::Image {
                rgba,
                width,
                height,
                source_app: source_app.clone(),
            })
        } else if IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32).is_ok() {
            read_unicode_text().and_then(|text| {
                if text.trim().is_empty() {
                    None
                } else {
                    Some(ClipboardSnapshot::Text {
                        text,
                        source_app: source_app.clone(),
                    })
                }
            })
        } else {
            None
        }
    };

    unsafe {
        let _ = CloseClipboard();
    }
    result
}

unsafe fn read_unicode_text() -> Option<String> {
    let handle = GetClipboardData(CF_UNICODETEXT.0 as u32).ok()?;
    let ptr = GlobalLock(HGLOBAL(handle.0)) as *const u16;
    if ptr.is_null() {
        return None;
    }
    let mut len = 0usize;
    while *ptr.add(len) != 0 {
        len += 1;
        // 单次文本保护上限（2M UTF-16 字符），避免极端异常数据卡死
        if len >= 2_000_000 {
            break;
        }
    }
    let slice = std::slice::from_raw_parts(ptr, len);
    let text = String::from_utf16_lossy(slice);
    let _ = GlobalUnlock(HGLOBAL(handle.0));
    Some(text)
}

unsafe fn read_hdrop_files() -> Option<Vec<String>> {
    let handle = GetClipboardData(CF_HDROP.0 as u32).ok()?;
    let hdrop = HDROP(handle.0);
    let count = DragQueryFileW(hdrop, u32::MAX, None);
    if count == 0 {
        return None;
    }
    let mut paths = Vec::with_capacity(count as usize);
    for i in 0..count {
        let len = DragQueryFileW(hdrop, i, None);
        if len == 0 {
            continue;
        }
        let mut buf = vec![0u16; (len + 1) as usize];
        DragQueryFileW(hdrop, i, Some(&mut buf));
        paths.push(String::from_utf16_lossy(&buf[..len as usize]));
    }
    if paths.is_empty() {
        None
    } else {
        Some(paths)
    }
}

/// 解析 CF_DIB 位图数据为标准 RGBA 像素数组
unsafe fn read_dib_rgba() -> Option<(Vec<u8>, u32, u32)> {
    let handle = GetClipboardData(CF_DIB.0 as u32).ok()?;
    let base = GlobalLock(HGLOBAL(handle.0)) as *const u8;
    if base.is_null() {
        return None;
    }

    let res = (|| {
        let header = ptr::read_unaligned(base as *const BITMAPINFOHEADER);
        let width = header.biWidth;
        let raw_height = header.biHeight;
        let bpp = header.biBitCount;
        if width <= 0 || raw_height == 0 || width > 16384 || raw_height.abs() > 16384 {
            return None;
        }
        let w = width as usize;
        let h = raw_height.unsigned_abs() as usize;
        let top_down = raw_height < 0;

        let mut offset = header.biSize as usize;
        if header.biCompression == BI_BITFIELDS.0 && header.biSize == 40 {
            offset += 12;
        } else if header.biClrUsed > 0 {
            offset += (header.biClrUsed as usize) * 4;
        }

        let pixels = base.add(offset);
        let mut rgba = vec![0u8; w * h * 4];

        match bpp {
            32 => {
                let stride = w * 4;
                for y in 0..h {
                    let src_y = if top_down { y } else { h - 1 - y };
                    let row = std::slice::from_raw_parts(pixels.add(src_y * stride), stride);
                    let dst_row = &mut rgba[y * stride..(y + 1) * stride];
                    let mut all_alpha_zero = true;
                    for x in 0..w {
                        let i = x * 4;
                        dst_row[i] = row[i + 2];     // R
                        dst_row[i + 1] = row[i + 1]; // G
                        dst_row[i + 2] = row[i];     // B
                        let a = row[i + 3];
                        if a != 0 {
                            all_alpha_zero = false;
                        }
                        dst_row[i + 3] = a;
                    }
                    // 某些 Windows 截图工具写入 32bpp DIB 时 Alpha 通道全 0，补为不透明 255
                    if all_alpha_zero {
                        for x in 0..w {
                            dst_row[x * 4 + 3] = 255;
                        }
                    }
                }
                Some((rgba, w as u32, h as u32))
            }
            24 => {
                let stride = (w * 3 + 3) & !3;
                for y in 0..h {
                    let src_y = if top_down { y } else { h - 1 - y };
                    let row = std::slice::from_raw_parts(pixels.add(src_y * stride), stride);
                    let dst_row = &mut rgba[y * w * 4..(y + 1) * w * 4];
                    for x in 0..w {
                        let si = x * 3;
                        let di = x * 4;
                        dst_row[di] = row[si + 2];     // R
                        dst_row[di + 1] = row[si + 1]; // G
                        dst_row[di + 2] = row[si];     // B
                        dst_row[di + 3] = 255;         // A
                    }
                }
                Some((rgba, w as u32, h as u32))
            }
            _ => None,
        }
    })();

    let _ = GlobalUnlock(HGLOBAL(handle.0));
    res
}

/// 将纯文本回填写入系统剪贴板
pub fn write_text_to_clipboard(text: &str) -> Result<(), String> {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    wide.push(0);
    let byte_len = wide.len() * 2;

    if !open_clipboard_with_retry() {
        return Err("无法打开剪贴板".into());
    }
    mark_ignore_next_update();

    let res = unsafe {
        let _ = EmptyClipboard();
        let hmem = GlobalAlloc(GMEM_MOVEABLE, byte_len).map_err(|e| e.to_string())?;
        let ptr = GlobalLock(hmem) as *mut u16;
        if ptr.is_null() {
            return Err("GlobalLock 失败".into());
        }
        ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
        let _ = GlobalUnlock(hmem);
        SetClipboardData(CF_UNICODETEXT.0 as u32, HANDLE(hmem.0))
            .map(|_| ())
            .map_err(|e| e.to_string())
    };

    unsafe {
        let _ = CloseClipboard();
    }
    res
}

/// 将图片文件回填为 CF_DIB 写入系统剪贴板
pub fn write_image_file_to_clipboard(path: &Path) -> Result<(), String> {
    let img = image::open(path)
        .map_err(|e| format!("读取原图失败: {e}"))?
        .to_rgba8();
    let (w, h) = img.dimensions();
    let header_size = std::mem::size_of::<BITMAPINFOHEADER>();
    let pixel_bytes = (w as usize) * (h as usize) * 4;
    let total_size = header_size + pixel_bytes;

    let header = BITMAPINFOHEADER {
        biSize: header_size as u32,
        biWidth: w as i32,
        biHeight: -(h as i32), // top-down DIB
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        biSizeImage: pixel_bytes as u32,
        ..Default::default()
    };

    if !open_clipboard_with_retry() {
        return Err("无法打开剪贴板".into());
    }
    mark_ignore_next_update();

    let res = unsafe {
        let _ = EmptyClipboard();
        let hmem = GlobalAlloc(GMEM_MOVEABLE, total_size).map_err(|e| e.to_string())?;
        let ptr = GlobalLock(hmem) as *mut u8;
        if ptr.is_null() {
            return Err("GlobalLock 失败".into());
        }
        ptr::write_unaligned(ptr as *mut BITMAPINFOHEADER, header);
        let dst = std::slice::from_raw_parts_mut(ptr.add(header_size), pixel_bytes);
        let src = img.as_raw();
        for i in (0..pixel_bytes).step_by(4) {
            dst[i] = src[i + 2];     // B
            dst[i + 1] = src[i + 1]; // G
            dst[i + 2] = src[i];     // R
            dst[i + 3] = src[i + 3]; // A
        }
        let _ = GlobalUnlock(hmem);
        SetClipboardData(CF_DIB.0 as u32, HANDLE(hmem.0))
            .map(|_| ())
            .map_err(|e| e.to_string())
    };

    unsafe {
        let _ = CloseClipboard();
    }
    res
}

/// 将文件路径列表回填为 CF_HDROP 写入系统剪贴板
pub fn write_files_to_clipboard(paths: &[String]) -> Result<(), String> {
    let mut wide_list: Vec<u16> = Vec::new();
    for p in paths {
        wide_list.extend(p.encode_utf16());
        wide_list.push(0);
    }
    wide_list.push(0); // 双 null 结尾

    let header_size = std::mem::size_of::<DROPFILES>();
    let total_size = header_size + wide_list.len() * 2;
    let dropfiles = DROPFILES {
        pFiles: header_size as u32,
        pt: Default::default(),
        fNC: false.into(),
        fWide: true.into(),
    };

    if !open_clipboard_with_retry() {
        return Err("无法打开剪贴板".into());
    }
    mark_ignore_next_update();

    let res = unsafe {
        let _ = EmptyClipboard();
        let hmem = GlobalAlloc(GMEM_MOVEABLE, total_size).map_err(|e| e.to_string())?;
        let ptr = GlobalLock(hmem) as *mut u8;
        if ptr.is_null() {
            return Err("GlobalLock 失败".into());
        }
        ptr::write_unaligned(ptr as *mut DROPFILES, dropfiles);
        ptr::copy_nonoverlapping(
            wide_list.as_ptr() as *const u8,
            ptr.add(header_size),
            wide_list.len() * 2,
        );
        let _ = GlobalUnlock(hmem);
        SetClipboardData(CF_HDROP.0 as u32, HANDLE(hmem.0))
            .map(|_| ())
            .map_err(|e| e.to_string())
    };

    unsafe {
        let _ = CloseClipboard();
    }
    res
}

/// 恢复弹出前的前台窗口焦点并发送 Ctrl + V 实现一键自动粘贴
pub fn restore_focus_and_paste(prev_hwnd_raw: isize) {
    thread::spawn(move || {
        unsafe {
            if prev_hwnd_raw != 0 {
                let target = HWND(prev_hwnd_raw as *mut _);
                let _ = SetForegroundWindow(target);
            }
        }
        thread::sleep(Duration::from_millis(75));

        let key_event = |vk: VIRTUAL_KEY, key_up: bool| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: if key_up { KEYEVENTF_KEYUP } else { Default::default() },
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };

        // 先释放可能残余的 Win/Alt/Shift 修饰键，再触发干净的 Ctrl+V
        let inputs = [
            key_event(VK_LWIN, true),
            key_event(VK_RWIN, true),
            key_event(VK_MENU, true),
            key_event(VK_SHIFT, true),
            key_event(VK_CONTROL, false),
            key_event(VK_V, false),
            key_event(VK_V, true),
            key_event(VK_CONTROL, true),
        ];

        unsafe {
            SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
        }
    });
}

/// 供钩子使用：发送无害虚拟键 0xFF 阻止松开 Win 键时弹出开始菜单
pub fn suppress_start_menu() {
    let inputs = [
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0xFF),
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
                    wVk: VIRTUAL_KEY(0xFF),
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

/// 读取当前前台窗口句柄原始值
pub fn current_foreground_hwnd() -> isize {
    unsafe { GetForegroundWindow().0 as isize }
}
