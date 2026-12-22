use std::collections::VecDeque;
use std::time::Duration;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::{mpsc, Mutex, OnceLock};

use std::thread;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, BOOL, ERROR_ALREADY_EXISTS, HANDLE, HINSTANCE, HWND, LPARAM,
    LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, CreateBitmap, CreateDIBSection, DeleteObject, GetDC, GetMonitorInfoW, MonitorFromPoint,
    ReleaseDC, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, MONITORINFO,
    MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::DataExchange::{AddClipboardFormatListener, RemoveClipboardFormatListener};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::ProcessStatus::K32EmptyWorkingSet;
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_SZ,
};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId, CreateMutexW, GetCurrentProcess, GetCurrentProcessId};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_NOREPEAT,
    VK_CONTROL, VK_LBUTTON, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_MODIFY, NIM_DELETE, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CallNextHookEx, CreateIconIndirect, CreatePopupMenu, CreateWindowExW,
    DefWindowProcW, DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, EnumWindows,
    GetGUIThreadInfo, GUITHREADINFO, WM_POWERBROADCAST, IsWindow, GetClassNameW, GetForegroundWindow, FindWindowW, GetCursorPos, GetMessageW, GetWindowLongW, GetWindowRect,
    GetWindowThreadProcessId, IsWindowVisible, LoadIconW, PostMessageW, PostQuitMessage,
    RegisterClassW, RegisterWindowMessageW, SetTimer, KillTimer, SetForegroundWindow, SetWindowLongW, SetWindowPos, SetWindowsHookExW,
    TrackPopupMenu, TranslateMessage, UnhookWindowsHookEx, EVENT_SYSTEM_FOREGROUND, GWL_EXSTYLE,
    LLKHF_INJECTED, HHOOK, HICON, HWND_TOPMOST, ICONINFO, IDI_APPLICATION, KBDLLHOOKSTRUCT, MF_CHECKED,
    MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSG, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, TPM_BOTTOMALIGN, TPM_LEFTALIGN, WH_MOUSE_LL, MSLLHOOKSTRUCT, WM_LBUTTONDOWN, WM_RBUTTONDOWN, WM_MBUTTONDOWN, WS_EX_NOACTIVATE, WH_KEYBOARD_LL,
    WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_APP, WM_CLIPBOARDUPDATE, WM_COMMAND,
    WM_TIMER, WM_DESTROY, WM_HOTKEY, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONUP, WM_RBUTTONUP, WM_SYSKEYDOWN,
    WM_SYSKEYUP, WNDCLASSW, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW, WS_OVERLAPPED,
};

use crate::clipboard;

static WIN32_THREAD: Mutex<Option<thread::JoinHandle<()>>> = Mutex::new(None);
static INGEST_THREAD: Mutex<Option<thread::JoinHandle<()>>> = Mutex::new(None);
static SHUTDOWN_REQUESTED: AtomicBool = AtomicBool::new(false);
static INGEST_STOP: AtomicBool = AtomicBool::new(false);

const WM_TRAY_ICON: u32 = WM_APP + 1;
const WM_APP_TOGGLE: u32 = WM_APP + 2;
const WM_APP_SHUTDOWN: u32 = WM_APP + 3;
const WM_APP_WAKE: u32 = WM_APP + 4;
const WM_APP_SUPPRESS_START: u32 = WM_APP + 5;
const CLIPBOARD_TIMER: usize = 1;
const IDLE_TIMER: usize = 2;
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
static TRAY_ICON: AtomicIsize = AtomicIsize::new(0);
static INGEST_PENDING: AtomicU32 = AtomicU32::new(0);
static INGEST_WAKE: OnceLock<mpsc::SyncSender<()>> = OnceLock::new();

const HOTKEY_WAKE: i32=1001;
const WM_APP_REBIND_HOTKEYS: u32=WM_APP+20;
const WM_APP_RECORD_HOTKEY: u32=WM_APP+21;
const WM_APP_DISMISS_TOOLTIP: u32=WM_APP+22;
const WM_APP_REFRESH_TRAY: u32=WM_APP+23;
static TOOLTIP_DISMISS_QUEUED: AtomicBool=AtomicBool::new(false);
static WIN_V_ENABLED: AtomicBool=AtomicBool::new(true);
static RECORDING_HOTKEY: AtomicBool=AtomicBool::new(false);
static WAKE_COMBO: AtomicU32=AtomicU32::new(0);
static SETTINGS_COMBO: AtomicU32=AtomicU32::new(0);
static PAUSE_COMBO: AtomicU32=AtomicU32::new(0);
static HOTKEY_CONFIG: OnceLock<Mutex<(String,String,String)>>=OnceLock::new();
pub fn set_recording_hotkey(value:bool) { RECORDING_HOTKEY.store(value,Ordering::Relaxed); }
pub type Hotkey = crate::shortcuts::KeyCombo;
pub fn parse_hotkey(raw:&str) -> Result<Hotkey,String> {
    crate::shortcuts::parse_combo_for_scope(raw, crate::shortcuts::ShortcutScope::Global)
}
pub fn format_hotkey(key:u32,modifiers:u32)->String {
    crate::shortcuts::format_combo(key, modifiers)
}
type HotkeyRequest = (String, String, String, bool, mpsc::SyncSender<Result<(), String>>);
static HOTKEY_REQUESTS: Mutex<VecDeque<HotkeyRequest>> = Mutex::new(VecDeque::new());

fn take_hotkey_request() -> Option<HotkeyRequest> {
    HOTKEY_REQUESTS.lock().ok()?.pop_front()
}

pub fn apply_global_hotkeys(wake: &str, settings: &str, pause: &str) -> Result<(), String> {
    apply_global_hotkeys_inner(wake, settings, pause, false)
}

/// 启动与恢复阶段尽力独立注册三项全局热键：单项被其他软件临时占用时不影响其余热键生效，也不覆盖用户持久化配置
pub fn apply_global_hotkeys_best_effort(
    wake: &str,
    settings: &str,
    pause: &str,
) -> Result<(), String> {
    apply_global_hotkeys_inner(wake, settings, pause, true)
}

fn apply_global_hotkeys_inner(
    wake: &str,
    settings: &str,
    pause: &str,
    best_effort: bool,
) -> Result<(), String> {
    let parsed_wake = parse_hotkey(wake)?;
    let wake = format_hotkey(parsed_wake.key, parsed_wake.modifiers);
    let parsed_settings = if settings.is_empty() {
        None
    } else {
        let h = parse_hotkey(settings)?;
        if h == parsed_wake { return Err("全局热键之间不能相同".into()); }
        Some(h)
    };
    let settings = parsed_settings.map(|h| format_hotkey(h.key, h.modifiers)).unwrap_or_default();
    let parsed_pause = if pause.is_empty() {
        None
    } else {
        let h = parse_hotkey(pause)?;
        if h == parsed_wake || parsed_settings == Some(h) { return Err("全局热键之间不能相同".into()); }
        Some(h)
    };
    let pause = parsed_pause.map(|h| format_hotkey(h.key, h.modifiers)).unwrap_or_default();
    let mut host = HIDDEN_HWND.load(Ordering::Acquire);
    for _ in 0..100 {
        if host != 0 { break; }
        thread::sleep(Duration::from_millis(10));
        host = HIDDEN_HWND.load(Ordering::Acquire);
    }
    if host == 0 { return Err("热键宿主尚未就绪".into()); }
    let (tx, rx) = mpsc::sync_channel(1);
    {
        let mut queue = HOTKEY_REQUESTS.lock().map_err(|e| e.to_string())?;
        queue.push_back((wake.clone(), settings.clone(), pause.clone(), best_effort, tx));
        if let Err(e) = unsafe { PostMessageW(HWND(host as *mut _), WM_APP_REBIND_HOTKEYS, WPARAM(0), LPARAM(0)) } {
            queue.pop_back();
            return Err(format!("通知热键宿主失败：{e}"));
        }
    }
    match rx.recv_timeout(Duration::from_secs(2)) {
        Ok(result) => result,
        Err(_) => {
            // UI 串行保存。宿主阻塞时撤销仍未处理的请求，避免恢复后应用过期配置。
            let mut queue = HOTKEY_REQUESTS.lock().map_err(|e| e.to_string())?;
            if let Some(i) = queue.iter().position(|r| r.0 == wake && r.1 == settings && r.2 == pause && r.3 == best_effort) {
                queue.remove(i);
            }
            Err("热键宿主未及时响应".into())
        }
    }
}

unsafe fn rebind_hotkeys(
    hwnd: HWND,
    wake: &str,
    settings: &str,
    pause: &str,
    best_effort: bool,
) -> Result<(), String> {
    let mut config = HOTKEY_CONFIG
        .get_or_init(|| Mutex::new(("Win+V".into(), "Alt+X".into(), String::new())))
        .lock()
        .map_err(|e| e.to_string())?;
    let register_one = |id: i32, raw: &str| -> Result<(), String> {
        if raw.is_empty() {
            return Ok(());
        }
        if raw == "Win+V" {
            if id == HOTKEY_WAKE {
                return Ok(());
            }
            return Err("Win+V 仅可作为面板呼出热键使用".into());
        }
        let h = parse_hotkey(raw)?;
        RegisterHotKey(
            hwnd,
            id,
            HOT_KEY_MODIFIERS(h.modifiers | MOD_NOREPEAT.0),
            h.key,
        )
        .map_err(|_| format!("热键「{raw}」已被系统或其他程序占用"))
    };
    let unregister_all = || {
        for id in [HOTKEY_WAKE, HOTKEY_ALT_X, HOTKEY_PAUSE] {
            let _ = UnregisterHotKey(hwnd, id);
        }
    };
    let ([live_wake, live_settings, live_pause], result) = register_hotkeys_with_rollback(
        [wake, settings, pause],
        [&config.0, &config.1, &config.2],
        best_effort,
        unregister_all,
        register_one,
    );

    // 严格改键失败后也要发布实际恢复结果，供钩子和占用提示使用。
    let encode = |raw: &str| parse_hotkey(raw).map(Hotkey::encode).unwrap_or(0);
    WIN_V_ENABLED.store(live_wake == "Win+V", Ordering::Relaxed);
    V_CONSUMED.store(false, Ordering::Relaxed);
    WAKE_COMBO.store(encode(live_wake), Ordering::Relaxed);
    SETTINGS_COMBO.store(encode(live_settings), Ordering::Relaxed);
    PAUSE_COMBO.store(encode(live_pause), Ordering::Relaxed);
    *config = (live_wake.into(), live_settings.into(), live_pause.into());
    result
}

fn register_hotkeys_with_rollback<'a>(
    requested: [&'a str; 3],
    previous: [&'a str; 3],
    best_effort: bool,
    mut unregister_all: impl FnMut(),
    mut register_one: impl FnMut(i32, &str) -> Result<(), String>,
) -> ([&'a str; 3], Result<(), String>) {
    let ids = [HOTKEY_WAKE, HOTKEY_ALT_X, HOTKEY_PAUSE];
    let mut register_strict = |keys: [&str; 3]| -> Result<(), String> {
        unregister_all();
        for (id, raw) in ids.into_iter().zip(keys) {
            register_one(id, raw)?;
        }
        Ok(())
    };

    let mut live = requested;
    let mut edit_error = None;
    if !best_effort {
        let Err(e) = register_strict(requested) else {
            return (requested, Ok(()));
        };
        if register_strict(previous).is_ok() {
            return (previous, Err(e));
        }
        live = previous;
        edit_error = Some(e);
    }

    // 清掉上一轮残留的注册，再逐项恢复；呼出键被占用时由低级钩子接管 Win+V。
    unregister_all();
    let mut errors = Vec::new();
    for (id, raw) in ids.into_iter().zip(&mut live) {
        if let Err(e) = register_one(id, raw) {
            errors.push(e);
            *raw = if id == HOTKEY_WAKE { "Win+V" } else { "" };
        }
    }
    let result = match (edit_error, errors.is_empty()) {
        (None, true) => Ok(()),
        (Some(e), true) => Err(e),
        (None, false) => Err(format!("{}（配置已保留，释放占用后可重新应用）", errors.join("；"))),
        (Some(e), false) => Err(format!("{e}；原热键部分被占用已降级恢复：{}", errors.join("；"))),
    };
    (live, result)
}

const HOTKEY_ALT_X: i32 = 1002;
const HOTKEY_PAUSE: i32 = 1003;
const MENU_OPEN: usize = 2001;
const MENU_SETTINGS: usize = 2002;
const MENU_IMPORT: usize = 2003;
const MENU_AUTOSTART: usize = 2004;
const MENU_CLEAR: usize = 2005;
const MENU_EXIT: usize = 2006;
const MENU_PAUSE_CAPTURE: usize = 2007;
const MENU_ABOUT: usize = 2008;
use crate::runtime_state::PAUSE;
pub fn is_maintenance_paused() -> bool {
    PAUSE.is_maintenance_paused()
}
pub fn is_capture_paused() -> bool {
    PAUSE.is_capture_paused()
}
fn request_tray_refresh() {
    let raw = HIDDEN_HWND.load(Ordering::Acquire);
    if raw != 0 && !SHUTDOWN_REQUESTED.load(Ordering::Acquire) {
        unsafe {
            let _ = PostMessageW(HWND(raw as *mut _), WM_APP_REFRESH_TRAY, WPARAM(0), LPARAM(0));
        }
    }
}
pub fn set_capture_paused(paused: bool) {
    PAUSE.capture_paused.store(paused, Ordering::Release);
    let effective = is_capture_paused();
    request_tray_refresh();
    emit(WinEvent::CapturePausedChanged(effective));
}
pub fn set_maintenance_paused(paused: bool) {
    PAUSE.maintenance_paused.store(paused, Ordering::Release);
    let effective = is_capture_paused();
    request_tray_refresh();
    emit(WinEvent::CapturePausedChanged(effective));
}
pub fn toggle_user_capture_paused() {
    if is_maintenance_paused() {
        return;
    }
    set_capture_paused(!PAUSE.capture_paused.load(Ordering::Acquire));
}

const RUN_REG_PATH: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_VALUE_NAME: PCWSTR = w!("LitePaste");

/// 系统事件回调（由后台 Win32 线程推送给主 UI 线程）
pub enum WinEvent {
    SessionLocked,
    PopupIdle,
    SystemThemeChanged(bool),
    RecordHotkey(u32),
    ClipboardChanged,
    PruneHistory,
    AutostartChanged(bool),
    CapturePausedChanged(bool),
    TogglePopup {
        prev_hwnd: isize,
        cursor_x: i32,
        cursor_y: i32,
    },
    WakeShow {
        prev_hwnd: isize,
        cursor_x: i32,
        cursor_y: i32,
    },
    FocusLost,
    DismissTooltip,
    ControlChanged(bool),
    Navigate(u32),
    OpenSettings {
        cursor_x: i32,
        cursor_y: i32,
    },
    OpenAbout { cursor_x: i32, cursor_y: i32 },
    ImportEcoPaste,
    ClearUnpinned,
    ExitRequested,
}

static EVENT_CB: OnceLock<Box<dyn Fn(WinEvent) + Send + Sync>> = OnceLock::new();
static HIDDEN_HWND: AtomicIsize = AtomicIsize::new(0);
static LAST_EXTERNAL_HWND: AtomicIsize = AtomicIsize::new(0);
static PANEL_NOACTIVATE: AtomicBool = AtomicBool::new(false);
static PANEL_VISIBLE: AtomicBool = AtomicBool::new(false);
// 只在主动呼出无焦点面板时借用原窗口的导航键。切换窗口或点击外部即归还。
static PANEL_NAV_TARGET: AtomicIsize = AtomicIsize::new(0);
const WM_APP_NAVIGATE: u32 = WM_APP + 6;
const WM_APP_OUTSIDE: u32 = WM_APP + 7;
const WM_APP_SYNC_MOUSE_HOOK: u32 = WM_APP + 8;
const WM_APP_CONTROL_CHANGED: u32 = WM_APP + 9;
static MOUSE_HOOK: AtomicIsize = AtomicIsize::new(0);
static UI_HWND: AtomicIsize = AtomicIsize::new(0);
static MANAGED_HWNDS: Mutex<Vec<isize>> = Mutex::new(Vec::new());

pub fn track_window(raw: isize, opened: bool) {
    let mut windows = MANAGED_HWNDS.lock().unwrap_or_else(|e| e.into_inner());
    windows.retain(|&w| w != raw);
    if opened && raw != 0 { windows.push(raw); }
}

unsafe fn own_window(hwnd: HWND) -> bool {
    let mut pid = 0;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    pid == GetCurrentProcessId()
}

unsafe fn inside_managed_window(pt: POINT) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::WindowFromPoint;
    if own_window(WindowFromPoint(pt)) { return true; }
    let Ok(windows) = MANAGED_HWNDS.try_lock() else { return true; };
    windows.iter().any(|&raw| {
        let hwnd = HWND(raw as *mut _);
        let mut rect = RECT::default();
        IsWindowVisible(hwnd).as_bool() && GetWindowRect(hwnd, &mut rect).is_ok()
            && (rect.left..rect.right).contains(&pt.x) && (rect.top..rect.bottom).contains(&pt.y)
    })
}
static V_CONSUMED: AtomicBool = AtomicBool::new(false);

fn remember_external(hwnd: HWND) {
    unsafe {
        if !IsWindow(hwnd).as_bool() { return; }
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || pid == GetCurrentProcessId() { return; }
        let mut class = [0u16; 256];
        let len = GetClassNameW(hwnd, &mut class);
        let name = String::from_utf16_lossy(&class[..len.max(0) as usize]);
        if [
            "Shell_TrayWnd",
            "NotifyIconOverflowWindow",
            "TopLevelWindowForOverflowXamlIsland",
            "Progman",
            "WorkerW",
        ]
        .contains(&name.as_str())
        {
            return;
        }
        LAST_EXTERNAL_HWND.store(hwnd.0 as isize, Ordering::Relaxed);
    }
}

pub fn last_external_hwnd() -> isize {
    remember_external(unsafe { GetForegroundWindow() });
    let raw = LAST_EXTERNAL_HWND.load(Ordering::Relaxed);
    if unsafe { IsWindow(HWND(raw as *mut _)) }.as_bool() { raw } else { 0 }
}

pub fn activate_window(hwnd: HWND) -> bool {
    unsafe {
        if !IsWindow(hwnd).as_bool() { return false; }
        let current = GetCurrentThreadId();
        let foreground = GetWindowThreadProcessId(GetForegroundWindow(), None);
        let attached = foreground != 0 && foreground != current
            && AttachThreadInput(current, foreground, true).as_bool();
        let _ = SetForegroundWindow(hwnd);
        if attached { let _ = AttachThreadInput(current, foreground, false); }
        GetForegroundWindow() == hwnd
    }
}

fn request_mouse_hook_sync() {
    let host = HIDDEN_HWND.load(Ordering::Relaxed);
    if host != 0 {
        unsafe { let _ = PostMessageW(HWND(host as *mut _), WM_APP_SYNC_MOUSE_HOOK, WPARAM(0), LPARAM(0)); }
    }
}

unsafe fn clear_mouse_hook() {
    let raw = MOUSE_HOOK.swap(0, Ordering::Relaxed);
    if raw != 0 { let _ = UnhookWindowsHookEx(HHOOK(raw as *mut _)); }
}

unsafe fn sync_mouse_hook() {
    let host = HWND(HIDDEN_HWND.load(Ordering::Relaxed) as *mut _);
    let _ = KillTimer(host, IDLE_TIMER);
    if !PANEL_VISIBLE.load(Ordering::Acquire) && UI_HWND.load(Ordering::Acquire) != 0 {
        SetTimer(host, IDLE_TIMER, 60_000, None);
    }
    let should_hook = PANEL_VISIBLE.load(Ordering::Relaxed) && PANEL_NOACTIVATE.load(Ordering::Relaxed);
    if !should_hook { clear_mouse_hook(); }
    else if MOUSE_HOOK.load(Ordering::Relaxed) == 0 {
        let module = GetModuleHandleW(None).unwrap_or_default();
        if let Ok(hook) = SetWindowsHookExW(WH_MOUSE_LL, Some(low_level_mouse_proc), HINSTANCE(module.0), 0) {
            MOUSE_HOOK.store(hook.0 as isize, Ordering::Relaxed);
        }
    }
}

pub fn set_panel_visible(visible: bool) {
    if !visible { set_popup_navigation(false); }
    PANEL_VISIBLE.store(visible, Ordering::Relaxed);
    request_mouse_hook_sync();
}

pub fn set_popup_navigation(enabled: bool) {
    let target = if enabled {
        unsafe { GetForegroundWindow().0 as isize }
    } else { 0 };
    PANEL_NAV_TARGET.store(target, Ordering::Release);
}

// 取消钉住时只恢复原目标的免激活导航，不能把此时恰好在前台的其它窗口设为目标。
pub fn resume_popup_navigation(target: isize) {
    if target != 0 && unsafe { GetForegroundWindow() }.0 as isize == target {
        PANEL_NAV_TARGET.store(target, Ordering::Release);
    }
}

fn popup_printable_key(vk: u32) -> bool {
    matches!(vk, 0x30..=0x39 | 0x41..=0x5A | 0x60..=0x6F | 0xBA..=0xC0 | 0xDB..=0xDE | 0xE2)
}

pub fn popup_typed_text(vk: u32, shift: bool) -> Option<String> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyboardLayout, GetKeyboardState, GetKeyState, MapVirtualKeyExW, ToUnicodeEx,
        MAPVK_VK_TO_VSC, VK_CAPITAL, VK_SHIFT,
    };
    if !popup_printable_key(vk) {
        return None;
    }
    let mut keys = [0; 256];
    let mut text = [0; 16];
    let count = unsafe {
        let layout = GetKeyboardLayout(GetWindowThreadProcessId(GetForegroundWindow(), None));
        GetKeyboardState(&mut keys).ok()?;
        keys[VK_CAPITAL.0 as usize] = (GetKeyState(VK_CAPITAL.0.into()) & 1) as u8;
        keys[VK_SHIFT.0 as usize] = if shift { 0x80 } else { 0 };
        let scan = MapVirtualKeyExW(vk, MAPVK_VK_TO_VSC, layout);
        // 不改变前台输入队列的死键状态。
        ToUnicodeEx(vk, scan, &keys, &mut text, 4, layout)
    };
    if count <= 0 { return None; }
    String::from_utf16(&text[..count as usize]).ok().filter(|s| !s.contains(char::is_control))
}

pub fn popup_navigation_active() -> bool {
    let target = PANEL_NAV_TARGET.load(Ordering::Acquire);
    if target == 0 || !PANEL_VISIBLE.load(Ordering::Relaxed) || !PANEL_NOACTIVATE.load(Ordering::Relaxed) {
        return false;
    }
    unsafe {
        let foreground = GetForegroundWindow();
        foreground.0 as isize == target && !own_window(foreground)
    }
}

pub fn focus_search_window() {
    set_popup_navigation(false);
    if let Some(hwnd) = find_ui_hwnd() {
        unsafe {
            let style = GetWindowLongW(hwnd, GWL_EXSTYLE);
            let new_style = style & !(WS_EX_NOACTIVATE.0 as i32);
            if new_style != style {
                SetWindowLongW(hwnd, GWL_EXSTYLE, new_style);
                let _ = SetWindowPos(
                    hwnd,
                    HWND(ptr::null_mut()),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                );
            }
        }
        PANEL_NOACTIVATE.store(false, Ordering::Relaxed);
        request_mouse_hook_sync();
        activate_window(hwnd);
    }
}

unsafe extern "system" fn low_level_mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && PANEL_VISIBLE.load(Ordering::Relaxed)
        && matches!(wparam.0 as u32, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN) {
        let pt = (*(lparam.0 as *const MSLLHOOKSTRUCT)).pt;
        if !crate::drag_out::DRAG_OUT_ACTIVE.load(Ordering::Acquire) && !inside_managed_window(pt) {
            set_popup_navigation(false);
            let host = HWND(HIDDEN_HWND.load(Ordering::Relaxed) as *mut _);
            let _ = PostMessageW(host, WM_APP_OUTSIDE, WPARAM(0), LPARAM(0));
        }
    }
    CallNextHookEx(HHOOK::default(), code, wparam, lparam)
}

/// 单实例互斥锁守卫：Drop 时自动释放内核句柄
pub struct SingleInstanceGuard(HANDLE);

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.0 .0.is_null() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

static INSTANCE_ID: OnceLock<String> = OnceLock::new();

fn instance_name(base: &str, tag: Option<&str>) -> windows::core::HSTRING {
    match tag {
        Some(tag) => format!("{base}_{tag}").into(),
        None => base.into(),
    }
}

pub fn host_class_name() -> windows::core::HSTRING {
    instance_name("LitePasteHiddenHostClass", INSTANCE_ID.get().map(String::as_str))
}

/// 仅唤醒同一标签的宿主，默认名称保持兼容。
pub fn acquire_single_instance(tag: Option<&str>, wait: bool) -> Option<SingleInstanceGuard> {
    if let Some(tag) = tag { INSTANCE_ID.set(tag.into()).ok()?; }
    let name = instance_name(r"Local\LitePaste_SingleInstance_Mutex_v1", tag);
    let guard = acquire_named_instance(PCWSTR(name.as_ptr()), wait);
    if guard.is_none() {
        unsafe {
            if let Ok(hwnd) = FindWindowW(&host_class_name(), None) {
                let _ = PostMessageW(hwnd, WM_APP_WAKE, WPARAM(last_external_hwnd() as usize), LPARAM(0));
            }
        }
    }
    guard
}
fn acquire_named_instance(name:PCWSTR,wait:bool)->Option<SingleInstanceGuard> {
    for attempt in 0..=if wait {20}else{0} {
        unsafe {let handle=CreateMutexW(None,true,name).ok()?;if GetLastError()!=ERROR_ALREADY_EXISTS{return Some(SingleInstanceGuard(handle));}let _=CloseHandle(handle);}
        if wait && attempt<20 {thread::sleep(std::time::Duration::from_millis(100));}
    }
    None
}

pub fn request_prune_history() {
    emit(WinEvent::PruneHistory);
}

fn emit(ev: WinEvent) {
    let bit = match ev {
        WinEvent::ClipboardChanged => 1,
        WinEvent::ClearUnpinned => 2,
        WinEvent::PruneHistory => 4,
        _ => 0,
    };
    if bit != 0 {
        INGEST_PENDING.fetch_or(bit, Ordering::Release);
        if let Some(tx) = INGEST_WAKE.get() {
            let _ = tx.try_send(());
        }
        return;
    }
    if let Some(cb) = EVENT_CB.get() {
        cb(ev);
    }
}

pub use crate::icon::generate_app_icon_rgba;

/// 从 32x32 RGBA 像素构造带透明通道的 Win32 HICON（失败时回退系统默认图标）
unsafe fn create_custom_tray_icon() -> (HICON, bool) {
    let rgba = generate_app_icon_rgba();
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: 32,
            biHeight: -32, // Top-down DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let hdc = GetDC(HWND(ptr::null_mut()));
    let mut bits_ptr: *mut core::ffi::c_void = ptr::null_mut();
    let Ok(color_bmp) = CreateDIBSection(hdc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) else {
        ReleaseDC(HWND(ptr::null_mut()), hdc);
        return (LoadIconW(None, IDI_APPLICATION).unwrap_or_default(), false);
    };
    ReleaseDC(HWND(ptr::null_mut()), hdc);

    if !bits_ptr.is_null() {
        let dst = std::slice::from_raw_parts_mut(bits_ptr as *mut u8, 32 * 32 * 4);
        // RGBA -> BGRA
        for i in (0..rgba.len()).step_by(4) {
            dst[i] = rgba[i + 2];
            dst[i + 1] = rgba[i + 1];
            dst[i + 2] = rgba[i];
            dst[i + 3] = rgba[i + 3];
        }
    }

    let mask_bmp: HBITMAP = CreateBitmap(32, 32, 1, 1, None);
    let icon_info = ICONINFO {
        fIcon: BOOL(1),
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: mask_bmp,
        hbmColor: color_bmp,
    };

    let created = CreateIconIndirect(&icon_info);
    let _ = DeleteObject(color_bmp);
    let _ = DeleteObject(mask_bmp);

    match created {
        Ok(icon) if !icon.0.is_null() => (icon, true),
        _ => (LoadIconW(None, IDI_APPLICATION).unwrap_or_default(), false),
    }
}

fn run_ingest_loop(
    rx: &mpsc::Receiver<()>,
    pending_bits: &AtomicU32,
    stop: &AtomicBool,
    mut on_event: impl FnMut(WinEvent),
) {
    while rx.recv().is_ok() {
        if stop.load(Ordering::Acquire) {
            break;
        }
        let pending = pending_bits.swap(0, Ordering::AcqRel);
        if pending & 2 != 0 && !stop.load(Ordering::Acquire) {
            on_event(WinEvent::ClearUnpinned);
        }
        if pending & 4 != 0 && !stop.load(Ordering::Acquire) {
            on_event(WinEvent::PruneHistory);
        }
        if pending & 1 != 0 && !stop.load(Ordering::Acquire) && !clipboard::take_ignore_next_update() {
            on_event(WinEvent::ClipboardChanged);
        }
        if stop.load(Ordering::Acquire) {
            break;
        }
    }
}

/// 启动专用 Win32 消息循环线程：统一承载剪贴板监听、Win+V 接管、Alt+C 兜底、失焦钩子与托盘
pub fn start_win_service<F>(on_event: F)
where
    F: Fn(WinEvent) + Send + Sync + 'static,
{
    remember_external(unsafe { GetForegroundWindow() });
    let _ = EVENT_CB.set(Box::new(on_event));
    INGEST_STOP.store(false, Ordering::SeqCst);
    let (tx, rx) = mpsc::sync_channel(1);
    let _ = INGEST_WAKE.set(tx);
    let ingest_handle = thread::Builder::new()
        .name("litepaste-ingest".into())
        .spawn(move || {
            run_ingest_loop(&rx, &INGEST_PENDING, &INGEST_STOP, |ev| {
                if let Some(cb) = EVENT_CB.get() {
                    cb(ev);
                }
            });
        })
        .expect("启动剪贴板采集线程失败");
    *INGEST_THREAD.lock().unwrap_or_else(|e| e.into_inner()) = Some(ingest_handle);
    request_prune_history();
    emit(WinEvent::ClipboardChanged);

    let handle = thread::Builder::new()
        .name("litepaste-win32".into())
        .spawn(move || unsafe {
            run_win32_loop();
        })
        .expect("启动 Win32 后台监听线程失败");
    *WIN32_THREAD.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
}

/// 通知 Win32 后台线程优雅清理钩子与托盘图标并退出
pub fn request_shutdown() {
    SHUTDOWN_REQUESTED.store(true, Ordering::SeqCst);
    INGEST_STOP.store(true, Ordering::SeqCst);
    if let Some(tx) = INGEST_WAKE.get() {
        let _ = tx.try_send(());
    }
    let raw = HIDDEN_HWND.load(Ordering::SeqCst);
    if raw != 0 {
        unsafe {
            let _ = PostMessageW(HWND(raw as *mut _), WM_APP_SHUTDOWN, WPARAM(0), LPARAM(0));
        }
    }
}

fn join_service_thread(slot: &Mutex<Option<thread::JoinHandle<()>>>) {
    let handle = slot.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(handle) = handle {
        if handle.thread().id() != thread::current().id() {
            let _ = handle.join();
        } else {
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
        }
    }
}

pub fn shutdown_win_service() {
    request_shutdown();
    join_service_thread(&WIN32_THREAD);
    join_service_thread(&INGEST_THREAD);
}

/// 主动裁剪进程工作集，降低后台托盘常驻内存占用
pub fn trim_working_set() {
    unsafe {
        let _ = K32EmptyWorkingSet(GetCurrentProcess());
    }
}

pub fn cursor_position() -> (i32, i32) {
    let mut point = POINT::default();
    unsafe { let _ = GetCursorPos(&mut point); }
    (point.x, point.y)
}

fn caret_anchor(pt: POINT) -> Option<(i32, i32)> {
    if !(-31999..=100_000).contains(&pt.x) || !(-31999..=100_000).contains(&pt.y) {
        return None;
    }
    Some((pt.x, pt.y + 8))
}

pub fn caret_screen_position(target_hwnd: isize) -> Option<(i32, i32)> {
    unsafe {
        let tid = GetWindowThreadProcessId(HWND(target_hwnd as *mut _), None);
        if tid == 0 { return None; }
        let mut info = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
        GetGUIThreadInfo(tid, &mut info).ok()?;
        let rect = info.rcCaret;
        if info.hwndCaret.0.is_null() || rect == RECT::default() { return None; }
        let mut pt = POINT { x: rect.left, y: rect.bottom };
        ClientToScreen(info.hwndCaret, &mut pt).ok().ok()?;
        if MonitorFromPoint(pt, windows::Win32::Graphics::Gdi::MONITOR_DEFAULTTONULL).0.is_null() {
            return None;
        }
        caret_anchor(pt)
    }
}

pub fn monitor_work_area(x: i32, y: i32) -> (RECT, f32) {
    unsafe {
        let monitor = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let mut dpi_x = 96;
        let mut dpi_y = 96;
        let _ = windows::Win32::UI::HiDpi::GetDpiForMonitor(monitor,
            windows::Win32::UI::HiDpi::MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
        if GetMonitorInfoW(monitor, &mut info).as_bool() {
            (info.rcWork, dpi_x.max(96) as f32 / 96.0)
        } else {
            (RECT { left: 0, top: 0, right: 1920, bottom: 1080 }, 1.0)
        }
    }
}

/// 优先使用显式登记的主浮窗句柄。
pub fn find_ui_hwnd() -> Option<HWND> {
    let cached = UI_HWND.load(Ordering::Relaxed);
    if cached != 0 && unsafe { IsWindow(HWND(cached as *mut _)) }.as_bool() {
        return Some(HWND(cached as *mut _));
    }

    struct SearchCtx {
        target_pid: u32,
        hidden_raw: isize,
        found: HWND,
    }

    unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut SearchCtx);
        if hwnd.0 as isize == ctx.hidden_raw {
            return BOOL(1);
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == ctx.target_pid && IsWindowVisible(hwnd).as_bool() {
            let mut rect = RECT::default();
            if GetWindowRect(hwnd, &mut rect).is_ok()
                && (rect.right - rect.left) >= 200
                && (rect.bottom - rect.top) >= 200
            {
                ctx.found = hwnd;
                return BOOL(0);
            }
        }
        BOOL(1)
    }

    unsafe {
        let mut ctx = SearchCtx {
            target_pid: GetCurrentProcessId(),
            hidden_raw: HIDDEN_HWND.load(Ordering::Relaxed),
            found: HWND(ptr::null_mut()),
        };
        let _ = EnumWindows(Some(enum_cb), LPARAM(&mut ctx as *mut _ as isize));
        if !ctx.found.0.is_null() {
            UI_HWND.store(ctx.found.0 as isize, Ordering::Relaxed);
            return Some(ctx.found);
        }
    }
    None
}

/// 读取当前 UI 窗口屏幕位置与物理宽高 (left, top, width, height)
pub fn get_ui_window_rect() -> Option<(i32, i32, i32, i32)> {
    let hwnd = find_ui_hwnd()?;
    unsafe {
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_ok() {
            let w = (rect.right - rect.left).max(0);
            let h = (rect.bottom - rect.top).max(0);
            return Some((rect.left, rect.top, w, h));
        }
    }
    None
}

/// 按物理像素设置 UI 窗口尺寸（用于恢复上次用户自定义缩放的大小）
pub fn set_ui_window_size(width: i32, height: i32) {
    if width <= 200 || height <= 200 {
        return;
    }
    if let Some(hwnd) = find_ui_hwnd() {
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                HWND(ptr::null_mut()),
                0,
                0,
                width,
                height,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
}

/// 为无边框浮窗应用 Win11 原生圆角、置顶、任务栏显示开关并激活前台焦点。
pub fn style_and_focus_ui_window(show_taskbar_icon: bool, activate: bool) {
    let Some(hwnd) = find_ui_hwnd() else {
        return;
    };
    PANEL_NOACTIVATE.store(!activate, Ordering::Relaxed);
    request_mouse_hook_sync();
    unsafe {
        // 1. Win11 原生圆角与阴影
        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const _,
            std::mem::size_of_val(&corner) as u32,
        );

        // 2. 控制任务栏图标显示/隐藏（对齐 EcoPaste showTaskbarIcon）
        let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE);
        let mut new_style = if show_taskbar_icon {
            (ex_style | WS_EX_APPWINDOW.0 as i32) & !(WS_EX_TOOLWINDOW.0 as i32)
        } else {
            (ex_style | WS_EX_TOOLWINDOW.0 as i32) & !(WS_EX_APPWINDOW.0 as i32)
        };
        if activate { new_style &= !(WS_EX_NOACTIVATE.0 as i32); }
        else { new_style |= WS_EX_NOACTIVATE.0 as i32; }
        if new_style != ex_style {
            SetWindowLongW(hwnd, GWL_EXSTYLE, new_style);
        }

        // 3. 置顶并刷新扩展样式，然后拉至前台获取键盘输入焦点
        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW | SWP_FRAMECHANGED | SWP_NOACTIVATE,
        );
        if activate { activate_window(hwnd); }
    }
}

// ---------------------------------------------------------------------------
// 多窗口（iced / winit）按 HWND 精确定制样式：前端通过 raw-window-handle 取得
// `Win32WindowHandle::hwnd` 后直接调用，避免 EnumWindows 猜测窗口。
// ---------------------------------------------------------------------------

/// DWMWA_USE_IMMERSIVE_DARK_MODE（Win10 20H1+ = 20）
const DWMWA_DARK_MODE_ATTR: u32 = 20;
/// DWMWA_SYSTEMBACKDROP_TYPE（Win11 22H2+ = 38）
const DWMWA_BACKDROP_ATTR: u32 = 38;

/// 将设置中的材质名映射为 DWM_SYSTEMBACKDROP_TYPE：Mica=2 / TransientAcrylic=3 / None=1。
pub fn backdrop_type_value(backdrop: &str) -> i32 {
    match backdrop {
        "mica" => 2,
        "acrylic" => 3,
        _ => 1,
    }
}

fn hwnd_from_raw(hwnd_raw: isize) -> Option<HWND> {
    let hwnd = HWND(hwnd_raw as *mut _);
    (hwnd_raw != 0 && unsafe { IsWindow(hwnd) }.as_bool()).then_some(hwnd)
}

/// 应用沉浸式深色标题栏与系统背景材质；旧系统不支持的属性返回错误时静默忽略。
unsafe fn apply_dwm_theme(hwnd: HWND, dark: bool, backdrop: &str) -> bool {
    let dark_flag: BOOL = BOOL::from(dark);
    let _ = DwmSetWindowAttribute(
        hwnd,
        windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE(DWMWA_DARK_MODE_ATTR as i32),
        &dark_flag as *const _ as *const _,
        std::mem::size_of_val(&dark_flag) as u32,
    );
    use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
    static SUPPORTS_BACKDROP: OnceLock<bool> = OnceLock::new();
    if !SUPPORTS_BACKDROP.get_or_init(|| {
        #[link(name="ntdll")]
        extern "system" { fn RtlGetVersion(info: *mut OSVERSIONINFOW) -> i32; }
        let mut info = OSVERSIONINFOW {
            dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32,
            ..Default::default()
        };
        RtlGetVersion(&mut info) == 0 && info.dwBuildNumber >= 22621
    }) { return false; }
    let kind = backdrop_type_value(backdrop);
    DwmSetWindowAttribute(
        hwnd,
        windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE(DWMWA_BACKDROP_ATTR as i32),
        &kind as *const _ as *const _,
        std::mem::size_of_val(&kind) as u32,
    ).is_ok()
}

/// 登记主浮窗 HWND，供失焦外部点击钩子、拖拽与粘贴焦点追踪使用；传 0 清除。
pub fn register_popup_hwnd(hwnd_raw: isize) {
    UI_HWND.store(hwnd_raw, Ordering::Relaxed);
    if hwnd_raw == 0 {
        PANEL_NOACTIVATE.store(false, Ordering::Relaxed);
        set_panel_visible(false);
    }
}

/// 当前登记的主浮窗 HWND（0 表示无）。
pub fn popup_hwnd() -> isize {
    UI_HWND.load(Ordering::Relaxed)
}

/// 为无边框主浮窗（Popup）应用 Win11 圆角、深色模式、背景材质、任务栏开关、
/// 免激活（WS_EX_NOACTIVATE）与 HWND_TOPMOST，并登记为 UI_HWND。
pub fn style_popup_hwnd(hwnd_raw: isize, dark: bool, backdrop: &str, show_taskbar_icon: bool, activate: bool) -> bool {
    let Some(hwnd) = hwnd_from_raw(hwnd_raw) else { return false };
    UI_HWND.store(hwnd_raw, Ordering::Relaxed);
    PANEL_NOACTIVATE.store(!activate, Ordering::Relaxed);
    request_mouse_hook_sync();
    unsafe {
        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const _,
            std::mem::size_of_val(&corner) as u32,
        );
        let supported = apply_dwm_theme(hwnd, dark, backdrop);
        let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE);
        let mut new_style = if show_taskbar_icon {
            (ex_style | WS_EX_APPWINDOW.0 as i32) & !(WS_EX_TOOLWINDOW.0 as i32)
        } else {
            (ex_style | WS_EX_TOOLWINDOW.0 as i32) & !(WS_EX_APPWINDOW.0 as i32)
        };
        if activate { new_style &= !(WS_EX_NOACTIVATE.0 as i32); } else { new_style |= WS_EX_NOACTIVATE.0 as i32; }
        if new_style != ex_style {
            SetWindowLongW(hwnd, GWL_EXSTYLE, new_style);
        }
        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_FRAMECHANGED | SWP_NOACTIVATE,
        );
        if activate { activate_window(hwnd); }
        supported
    }
}

/// 为标准窗口（Preferences 780x560 / Preview 680x540）应用深色标题栏与可选背景材质，
/// 保持正常任务栏存在，是否置顶由 UI 根据钉住和可见状态统一管理。
pub fn style_standard_hwnd(hwnd_raw: isize, dark: bool, backdrop: &str) {
    let Some(hwnd) = hwnd_from_raw(hwnd_raw) else { return };
    unsafe {
        apply_dwm_theme(hwnd, dark, backdrop);
        let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE);
        let new_style = (ex_style | WS_EX_APPWINDOW.0 as i32) & !(WS_EX_TOOLWINDOW.0 as i32) & !(WS_EX_NOACTIVATE.0 as i32);
        if new_style != ex_style {
            SetWindowLongW(hwnd, GWL_EXSTYLE, new_style);
        }
        let _ = SetWindowPos(
            hwnd,
            HWND::default(),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_FRAMECHANGED | SWP_NOACTIVATE | SWP_NOZORDER,
        );
    }
}

/// 仅应用于本进程的顶层窗口。失败时交给界面提示，不能默认为已保护。
pub fn set_capture_protection(hwnd_raw: isize, enabled: bool) -> Result<(), String> {
    use windows::Win32::UI::WindowsAndMessaging::{
        SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE, WDA_NONE,
    };
    let hwnd = hwnd_from_raw(hwnd_raw).ok_or("防截屏设置失败，窗口句柄无效")?;
    let affinity = if enabled { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE };
    unsafe { SetWindowDisplayAffinity(hwnd, affinity) }
        .map_err(|e| format!("防截屏设置失败，系统未应用更改：{e}"))
}

pub fn control_down() -> bool {
    unsafe { GetAsyncKeyState(VK_CONTROL.0 as i32) < 0 }
}

/// 解除主浮窗免激活状态并拉至前台，使搜索框可接收键盘输入。
pub fn focus_popup_hwnd(hwnd_raw: isize) {
    if hwnd_from_raw(hwnd_raw).is_some() {
        UI_HWND.store(hwnd_raw, Ordering::Relaxed);
        focus_search_window();
    }
}

/// 将指定 HWND 拉至前台（标准窗口的重复打开聚焦）。
pub fn activate_hwnd(hwnd_raw: isize) -> bool {
    hwnd_from_raw(hwnd_raw).is_some_and(activate_window)
}

/// 从 UI 线程发起条目 OLE 拖出（阻塞至放下或取消）。
pub fn start_ole_drag_for_item(item: &crate::storage::ClipItem, storage: &crate::storage::Storage) -> Result<bool, String> {
    crate::drag_out::start_drag_item(item, storage)
}

static DRAG_ACTIVE: AtomicBool = AtomicBool::new(false);
static DRAG_WIN_X: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
static DRAG_WIN_Y: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
static DRAG_CUR_X: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
static DRAG_CUR_Y: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

/// 开始无模态拖拽：记录按下瞬间窗口坐标与鼠标物理坐标（绝不吞掉 WM_LBUTTONUP）
pub fn start_window_drag() -> bool {
    let Some(hwnd) = hwnd_from_raw(popup_hwnd()) else {
        return false;
    };
    unsafe {
        let mut rect = RECT::default();
        let mut pt = POINT::default();
        if GetWindowRect(hwnd, &mut rect).is_ok() && GetCursorPos(&mut pt).is_ok() {
            DRAG_WIN_X.store(rect.left, Ordering::Relaxed);
            DRAG_WIN_Y.store(rect.top, Ordering::Relaxed);
            DRAG_CUR_X.store(pt.x, Ordering::Relaxed);
            DRAG_CUR_Y.store(pt.y, Ordering::Relaxed);
            DRAG_ACTIVE.store(true, Ordering::Relaxed);
            return true;
        }
    }
    false
}

/// 指针离开窗口或消息丢失时仍能结束拖动，不需要安装全局鼠标钩子。
pub fn left_button_down() -> bool {
    unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) < 0 }
}

/// 拖动过程中按鼠标绝对物理位移平滑更新窗口位置
pub fn update_window_drag() {
    if !DRAG_ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    let Some(hwnd) = hwnd_from_raw(popup_hwnd()) else {
        return;
    };
    unsafe {
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_ok() {
            let nx = DRAG_WIN_X.load(Ordering::Relaxed) + (pt.x - DRAG_CUR_X.load(Ordering::Relaxed));
            let ny = DRAG_WIN_Y.load(Ordering::Relaxed) + (pt.y - DRAG_CUR_Y.load(Ordering::Relaxed));
            let _ = SetWindowPos(
                hwnd,
                HWND(ptr::null_mut()),
                nx,
                ny,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
}

/// 结束无模态拖拽
pub fn end_window_drag() {
    DRAG_ACTIVE.store(false, Ordering::Relaxed);
}

// 八向无模态缩放状态（位掩码：1=左, 2=右, 4=上, 8=下）
static RESIZE_DIR: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
static RESIZE_L0: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
static RESIZE_T0: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
static RESIZE_R0: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
static RESIZE_B0: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
static RESIZE_CX0: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
static RESIZE_CY0: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

/// 开始无模态边缘/角点缩放（绝不触发系统模态循环吞掉 WM_LBUTTONUP）
pub fn start_window_resize(dir: i32) -> bool {
    if !matches!(dir, 1 | 2 | 4 | 5 | 6 | 8 | 9 | 10) {
        return false;
    }
    let Some(hwnd) = hwnd_from_raw(popup_hwnd()) else {
        return false;
    };
    unsafe {
        let mut rect = RECT::default();
        let mut pt = POINT::default();
        if GetWindowRect(hwnd, &mut rect).is_ok() && GetCursorPos(&mut pt).is_ok() {
            RESIZE_L0.store(rect.left, Ordering::Relaxed);
            RESIZE_T0.store(rect.top, Ordering::Relaxed);
            RESIZE_R0.store(rect.right, Ordering::Relaxed);
            RESIZE_B0.store(rect.bottom, Ordering::Relaxed);
            RESIZE_CX0.store(pt.x, Ordering::Relaxed);
            RESIZE_CY0.store(pt.y, Ordering::Relaxed);
            RESIZE_DIR.store(dir, Ordering::Relaxed);
            return true;
        }
    }
    false
}

fn resized_rect(
    mut rect: RECT,
    dir: i32,
    (dx, dy): (i32, i32),
    (min_w, min_h): (i32, i32),
    (max_w, max_h): (i32, i32),
) -> RECT {
    // 左边和上边达到尺寸限制时，对面的边仍固定在原屏幕坐标。
    if dir & 1 != 0 {
        rect.left = (rect.left + dx).clamp(rect.right - max_w, rect.right - min_w);
    } else if dir & 2 != 0 {
        rect.right = (rect.right + dx).clamp(rect.left + min_w, rect.left + max_w);
    }
    if dir & 4 != 0 {
        rect.top = (rect.top + dy).clamp(rect.bottom - max_h, rect.bottom - min_h);
    } else if dir & 8 != 0 {
        rect.bottom = (rect.bottom + dy).clamp(rect.top + min_h, rect.top + max_h);
    }
    rect
}

/// 拖动边缘或角点过程中原子更新窗口坐标与宽高
pub fn update_window_resize(min: (i32, i32), max: (i32, i32)) {
    let dir = RESIZE_DIR.load(Ordering::Relaxed);
    if dir == 0 {
        return;
    }
    let Some(hwnd) = hwnd_from_raw(popup_hwnd()) else {
        return;
    };
    unsafe {
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_ok() {
            let dx = pt.x - RESIZE_CX0.load(Ordering::Relaxed);
            let dy = pt.y - RESIZE_CY0.load(Ordering::Relaxed);

            let original = RECT {
                left: RESIZE_L0.load(Ordering::Relaxed),
                top: RESIZE_T0.load(Ordering::Relaxed),
                right: RESIZE_R0.load(Ordering::Relaxed),
                bottom: RESIZE_B0.load(Ordering::Relaxed),
            };
            let rect = resized_rect(original, dir, (dx, dy), min, max);
            let _ = SetWindowPos(
                hwnd,
                HWND(ptr::null_mut()),
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
}

/// 结束无模态缩放
pub fn end_window_resize() {
    RESIZE_DIR.store(0, Ordering::Relaxed);
}

/// 检查当前是否已开启开机静默自启
pub fn is_autostart_enabled() -> bool {
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, RUN_REG_PATH, 0, KEY_READ, &mut hkey).is_err() {
            return false;
        }
        let exists = RegQueryValueExW(hkey, RUN_VALUE_NAME, None, None, None, None).is_ok();
        let _ = RegCloseKey(hkey);
        exists
    }
}

/// 切换开机静默自启（写入或移除 HKCU\...\Run 的 `--hidden` 启动项）
pub fn toggle_autostart() -> Result<bool, String> {
    let currently_enabled = is_autostart_enabled();
    unsafe {
        let mut hkey = HKEY::default();
        RegOpenKeyExW(HKEY_CURRENT_USER, RUN_REG_PATH, 0, KEY_WRITE, &mut hkey)
            .ok()
            .map_err(|e| format!("打开注册表启动项失败: {e}"))?;

        let result = (|| {
            if currently_enabled {
                RegDeleteValueW(hkey, RUN_VALUE_NAME).ok()
                    .map_err(|e| format!("删除开机自启失败: {e}"))?;
                Ok(false)
            } else {
                let exe = std::env::current_exe()
                    .map_err(|e| format!("获取当前程序路径失败: {e}"))?;
                let cmd = format!("\"{}\" --hidden", exe.display());
                let wide: Vec<u16> = OsStr::new(&cmd)
                    .encode_wide()
                    .chain(std::iter::once(0))
                    .collect();
                let bytes = std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
                RegSetValueExW(hkey, RUN_VALUE_NAME, 0, REG_SZ, Some(bytes))
                    .ok()
                    .map_err(|e| format!("写入开机自启失败: {e}"))?;
                Ok(true)
            }
        })();

        let _ = RegCloseKey(hkey);
        result
    }
}

static KEYBOARD_HOOK: AtomicIsize = AtomicIsize::new(0);
static KEYBOARD_HOOK_OK: AtomicBool = AtomicBool::new(false);
static CLIPBOARD_LISTENER_OK: AtomicBool = AtomicBool::new(false);
static TRAY_ICON_OK: AtomicBool = AtomicBool::new(false);

#[derive(Debug)]
pub struct WinHooksHealth {
    pub host_alive: bool,
    pub keyboard_hook: bool,
    pub clipboard_listener: bool,
    pub tray_icon: bool,
    pub wake_hotkey: String,
    pub settings_hotkey: String,
    pub pause_hotkey: String,
}

pub fn health_snapshot() -> WinHooksHealth {
    let (wake_hotkey, settings_hotkey, pause_hotkey) = HOTKEY_CONFIG.get()
        .and_then(|config| config.lock().ok().map(|t| t.clone())).unwrap_or_default();
    WinHooksHealth {
        host_alive: HIDDEN_HWND.load(Ordering::Acquire) != 0,
        keyboard_hook: KEYBOARD_HOOK_OK.load(Ordering::Relaxed),
        clipboard_listener: CLIPBOARD_LISTENER_OK.load(Ordering::Relaxed),
        tray_icon: TRAY_ICON_OK.load(Ordering::Relaxed),
        wake_hotkey, settings_hotkey, pause_hotkey,
    }
}

unsafe fn ensure_keyboard_hook() {
    if KEYBOARD_HOOK.load(Ordering::Relaxed) != 0 { return; }
    let module = GetModuleHandleW(None).unwrap_or_default();
    let hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(low_level_keyboard_proc), HINSTANCE(module.0), 0)
        .unwrap_or_default();
    KEYBOARD_HOOK.store(hook.0 as isize, Ordering::Relaxed);
    KEYBOARD_HOOK_OK.store(!hook.0.is_null(), Ordering::Relaxed);
}

unsafe fn refresh_tray(hwnd: HWND) {
    let icon = HICON(TRAY_ICON.load(Ordering::Relaxed) as *mut _);
    if hwnd.0.is_null() || icon.0.is_null() { return; }
    let health = health_snapshot();
    let data = build_tray_data(hwnd, icon, &health.wake_hotkey);
    let ok = (health.tray_icon && Shell_NotifyIconW(NIM_MODIFY, &data).as_bool())
        || Shell_NotifyIconW(NIM_ADD, &data).as_bool();
    TRAY_ICON_OK.store(ok, Ordering::Relaxed);
}

unsafe fn run_win32_loop() {
    let hmodule = GetModuleHandleW(None).unwrap_or_default();
    let hinstance = HINSTANCE(hmodule.0);
    let class = host_class_name();
    let class_name = PCWSTR(class.as_ptr());

    let wc = WNDCLASSW {
        lpfnWndProc: Some(wnd_proc),
        hInstance: hinstance,
        lpszClassName: class_name,
        ..Default::default()
    };
    RegisterClassW(&wc);

    let hwnd = CreateWindowExW(
        Default::default(),
        class_name,
        w!("LitePasteHost"),
        WS_OVERLAPPED,
        0,
        0,
        0,
        0,
        None,
        None,
        hinstance,
        None,
    )
    .expect("创建隐藏 Win32 宿主窗口失败");

    HIDDEN_HWND.store(hwnd.0 as isize, Ordering::SeqCst);
    let _ = windows::Win32::System::RemoteDesktop::WTSRegisterSessionNotification(hwnd, 0);
    if SHUTDOWN_REQUESTED.load(Ordering::SeqCst) { request_shutdown(); }
    TASKBAR_CREATED.store(RegisterWindowMessageW(w!("TaskbarCreated")), Ordering::Relaxed);

    // 1. 注册系统剪贴板监听
    CLIPBOARD_LISTENER_OK.store(AddClipboardFormatListener(hwnd).is_ok(), Ordering::Relaxed);

    // 2. 注册偏好设置全局快捷键 Alt + X（呼出统一由 Win + V 负责）
    let settings_registered = RegisterHotKey(
        hwnd,
        HOTKEY_ALT_X,
        HOT_KEY_MODIFIERS(MOD_ALT.0 | MOD_NOREPEAT.0),
        b'X' as u32,
    ).is_ok();
    SETTINGS_COMBO.store(
        if settings_registered {
            Hotkey { modifiers: crate::shortcuts::MOD_ALT, key: b'X' as u32 }.encode()
        } else {
            0
        },
        Ordering::Relaxed,
    );
    let _ = HOTKEY_CONFIG.set(Mutex::new(("Win+V".into(), if settings_registered { "Alt+X".into() } else { String::new() }, String::new())));

    // 3. 安装低级键盘钩子接管 Win + V
    ensure_keyboard_hook();

    sync_mouse_hook();

    // 4. 安装前台窗口切换事件钩子（实现点击外部自动失焦隐藏，零轮询）
    let fg_hook: HWINEVENTHOOK = SetWinEventHook(
        EVENT_SYSTEM_FOREGROUND,
        EVENT_SYSTEM_FOREGROUND,
        None,
        Some(foreground_event_proc),
        0,
        0,
        WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
    );

    // 5. 添加自定义图标的系统托盘
    let (tray_icon, own_icon) = create_custom_tray_icon();
    TRAY_ICON.store(tray_icon.0 as isize, Ordering::Relaxed);
    let nid = build_tray_data(hwnd, tray_icon, &health_snapshot().wake_hotkey);
    TRAY_ICON_OK.store(Shell_NotifyIconW(NIM_ADD, &nid).as_bool(), Ordering::Relaxed);

    // 6. 运行标准 Win32 消息泵（GetMessageW 返回 -1 表示错误，必须退出避免死循环）
    let mut msg = MSG::default();
    while GetMessageW(&mut msg, HWND(ptr::null_mut()), 0, 0).0 > 0 {
        let _ = TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }

    // 7. 退出前彻底清理所有内核/系统资源，避免残留幽灵图标或钩子
    let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    if own_icon && !tray_icon.0.is_null() {
        let _ = DestroyIcon(tray_icon);
    }
    if !fg_hook.0.is_null() {
        let _ = UnhookWinEvent(fg_hook);
    }
    clear_mouse_hook();
    let hook = HHOOK(KEYBOARD_HOOK.swap(0, Ordering::Relaxed) as *mut _);
    KEYBOARD_HOOK_OK.store(false, Ordering::Relaxed);
    CLIPBOARD_LISTENER_OK.store(false, Ordering::Relaxed);
    TRAY_ICON_OK.store(false, Ordering::Relaxed);
    if !hook.0.is_null() {
        let _ = UnhookWindowsHookEx(hook);
    }
    let _ = UnregisterHotKey(hwnd, HOTKEY_ALT_X);
    let _ = UnregisterHotKey(hwnd, HOTKEY_WAKE);
    let _ = UnregisterHotKey(hwnd, HOTKEY_PAUSE);
    let _ = RemoveClipboardFormatListener(hwnd);
    HIDDEN_HWND.store(0, Ordering::SeqCst);
    TRAY_ICON.store(0, Ordering::Relaxed);
}

fn hotkey_label(label: &str, key: &str) -> String {
    if key.is_empty() { label.into() } else { format!("{label} ({key})") }
}

fn build_tray_data(hwnd: HWND, icon: HICON, wake_hotkey: &str) -> NOTIFYICONDATAW {
    let mut tip = [0u16; 128];
    let title = if is_capture_paused() { "LitePaste · 已暂停监听" } else { "LitePaste 轻量剪贴板" };
    let text = hotkey_label(title, wake_hotkey);
    for (i, ch) in text.encode_utf16().take(127).enumerate() {
        tip[i] = ch;
    }

    NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: WM_TRAY_ICON,
        hIcon: icon,
        szTip: tip,
        ..Default::default()
    }
}

/// 前台窗口变化回调（仅在切到其他进程窗口时触发，用于失焦自动隐藏）
unsafe extern "system" fn foreground_event_proc(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _event_thread: u32,
    _event_time: u32,
) {
    if hwnd.0.is_null() {
        return;
    }
    if hwnd.0 as isize != PANEL_NAV_TARGET.load(Ordering::Acquire) {
        set_popup_navigation(false);
    }
    remember_external(hwnd);
    let mut pid: u32 = 0;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid != 0 && pid != GetCurrentProcessId() {
        let was_recording = RECORDING_HOTKEY.swap(false, Ordering::Relaxed);
        if was_recording || !PANEL_NOACTIVATE.load(Ordering::Relaxed) {
            emit(WinEvent::FocusLost);
        }
    }
}

/// 返回 0 放行、1 吞键、2 首次触发；不调用 I/O 或消息回调。
fn consume_v_event(consumed: &AtomicBool, msg: u32, win: bool, modified: bool) -> u8 {
    if matches!(msg, WM_KEYUP | WM_SYSKEYUP) {
        return u8::from(consumed.swap(false, Ordering::Relaxed));
    }
    if !matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN) {
        return 0;
    }
    if !win {
        // 锁屏可能丢失 keyup；普通 V 按下时清除旧状态。
        consumed.store(false, Ordering::Relaxed);
        return 0;
    }
    if consumed.load(Ordering::Relaxed) {
        return 1;
    }
    if !modified {
        consumed.store(true, Ordering::Relaxed);
        return 2;
    }
    0
}

fn should_dismiss_tooltip(visible: bool, msg: u32, key: i32) -> bool {
    visible && (matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN)
        || (msg == WM_HOTKEY && matches!(key, HOTKEY_WAKE | HOTKEY_ALT_X | HOTKEY_PAUSE)))
}

fn control_change(msg: u32, vk: u32, is_down: impl Fn(i32) -> bool) -> Option<bool> {
    if !matches!(vk, 0x11 | 0xA2 | 0xA3) { return None; }
    // 低级钩子先于键盘状态更新；松开一侧时只检查另一侧。
    match msg {
        WM_KEYDOWN | WM_SYSKEYDOWN => Some(true),
        WM_KEYUP | WM_SYSKEYUP => Some(vk == 0xA2 && is_down(0xA3) || vk == 0xA3 && is_down(0xA2)),
        _ => None,
    }
}

fn repeating_shield_key(vk: u32, modifiers: u32, is_down: impl FnOnce(i32) -> bool) -> bool {
    // 钩子先于异步键状态更新。长按 Ctrl+H 时，第二次到达前 H 已处于按下状态。
    vk == 0x48 && modifiers == 2 && is_down(vk as i32)
}

/// 低级键盘钩子：拦截 Win + V 并防止松开 Win 时触发开始菜单
unsafe extern "system" fn low_level_keyboard_proc(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if code >= 0 {
        let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
        if kb.flags.contains(LLKHF_INJECTED) {
            return CallNextHookEx(HHOOK::default(), code, wparam, lparam);
        }
        let msg = wparam.0 as u32;
        // 免激活窗口收不到 winit 的修饰键事件。只同步 Ctrl 状态，不拦截按键。
        if PANEL_VISIBLE.load(Ordering::Relaxed) {
            if let Some(down) = control_change(msg, kb.vkCode, |vk| GetAsyncKeyState(vk) < 0) {
                let host = HIDDEN_HWND.load(Ordering::Relaxed);
                if host != 0 {
                    let _ = PostMessageW(HWND(host as *mut _), WM_APP_CONTROL_CHANGED,
                                         WPARAM(down as usize), LPARAM(0));
                }
            }
        }
        // 激活窗口和录制热键时也要先隐藏提示，避免按键被提前消费。
        if should_dismiss_tooltip(PANEL_VISIBLE.load(Ordering::Relaxed), msg, kb.vkCode as i32)
            && !TOOLTIP_DISMISS_QUEUED.swap(true, Ordering::Relaxed)
        {
            let host = HIDDEN_HWND.load(Ordering::Relaxed);
            if host == 0
                || PostMessageW(
                    HWND(host as *mut _),
                    WM_APP_DISMISS_TOOLTIP,
                    WPARAM(0),
                    LPARAM(0),
                )
                .is_err()
            {
                TOOLTIP_DISMISS_QUEUED.store(false, Ordering::Relaxed);
            }
        }
        if crate::drag_out::DRAG_OUT_ACTIVE.load(Ordering::Acquire) {
            return CallNextHookEx(HHOOK::default(), code, wparam, lparam);
        }
        let modifiers=(if GetAsyncKeyState(VK_MENU.0 as i32)<0 {1}else{0})|(if GetAsyncKeyState(VK_CONTROL.0 as i32)<0 {2}else{0})|(if GetAsyncKeyState(VK_SHIFT.0 as i32)<0 {4}else{0})|(if GetAsyncKeyState(VK_LWIN.0 as i32)<0||GetAsyncKeyState(VK_RWIN.0 as i32)<0 {8}else{0});
        if RECORDING_HOTKEY.load(Ordering::Relaxed) {
            let fg = GetForegroundWindow();
            let mut fg_pid = 0u32;
            if !fg.0.is_null() {
                GetWindowThreadProcessId(fg, Some(&mut fg_pid));
            }
            if fg_pid != GetCurrentProcessId() {
                RECORDING_HOTKEY.store(false, Ordering::Relaxed);
                emit(WinEvent::FocusLost);
            } else if matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN)
                && !matches!(kb.vkCode, 0x10..=0x12 | 0x5B..=0x5C | 0xA0..=0xA5)
            {
                let _ = PostMessageW(
                    HWND(HIDDEN_HWND.load(Ordering::Relaxed) as *mut _),
                    WM_APP_RECORD_HOTKEY,
                    WPARAM((kb.vkCode | (modifiers << 8)) as usize),
                    LPARAM(0),
                );
                return LRESULT(1);
            }
        }
        let combo=kb.vkCode|(modifiers<<8);
        if combo!=0 && ((combo==WAKE_COMBO.load(Ordering::Relaxed)&&!WIN_V_ENABLED.load(Ordering::Relaxed))||combo==SETTINGS_COMBO.load(Ordering::Relaxed)||combo==PAUSE_COMBO.load(Ordering::Relaxed)) {return CallNextHookEx(HHOOK::default(),code,wparam,lparam);}

        if popup_navigation_active() {
            let ctrl = GetAsyncKeyState(VK_CONTROL.0 as i32) < 0;
            let alt = GetAsyncKeyState(VK_MENU.0 as i32) < 0;
            let shift = GetAsyncKeyState(VK_SHIFT.0 as i32) < 0;
            let win = GetAsyncKeyState(VK_LWIN.0 as i32) < 0 || GetAsyncKeyState(VK_RWIN.0 as i32) < 0;
            let typing = !ctrl && !win && !alt && popup_printable_key(kb.vkCode);
            if typing || crate::shortcuts::is_hook_panel_nav_key(kb.vkCode, ctrl, shift, alt, win) {
                if matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN) {
                    if repeating_shield_key(kb.vkCode, modifiers, |vk| GetAsyncKeyState(vk) < 0) {
                        return LRESULT(1);
                    }
                    let host = HWND(HIDDEN_HWND.load(Ordering::Relaxed) as *mut _);
                    let _ = PostMessageW(host, WM_APP_NAVIGATE, WPARAM(kb.vkCode as usize | ((ctrl as usize)<<8) | ((shift as usize)<<9) | ((alt as usize)<<10)), LPARAM(0));
                }
                return LRESULT(1);
            }
        }
        if WIN_V_ENABLED.load(Ordering::Relaxed) && kb.vkCode == b'V' as u32 {
            let down = |vk: u16| (GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0;
            let win = down(VK_LWIN.0) || down(VK_RWIN.0);
            let modified = down(VK_CONTROL.0) || down(VK_MENU.0) || down(VK_SHIFT.0);
            match consume_v_event(&V_CONSUMED, msg, win, modified) {
                1 => return LRESULT(1),
                2 => {
                    let host = HIDDEN_HWND.load(Ordering::Relaxed);
                    if host != 0 {
                        let prev = last_external_hwnd();
                        if PostMessageW(HWND(host as *mut _), WM_APP_SUPPRESS_START,
                            WPARAM(prev as usize), LPARAM(0)).is_ok() {
                            return LRESULT(1);
                        }
                    }
                    V_CONSUMED.store(false, Ordering::Relaxed);
                }
                _ => {}
            }
        }
    }

    CallNextHookEx(HHOOK(ptr::null_mut()), code, wparam, lparam)
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let taskbar_created = TASKBAR_CREATED.load(Ordering::Relaxed);
    if msg == WM_POWERBROADCAST || (taskbar_created != 0 && msg == taskbar_created) {
        V_CONSUMED.store(false, Ordering::Relaxed);
        let health = health_snapshot();
        if !health.host_alive { return LRESULT(0); }
        if !health.keyboard_hook { ensure_keyboard_hook(); }
        if !health.clipboard_listener {
            CLIPBOARD_LISTENER_OK.store(AddClipboardFormatListener(hwnd).is_ok(), Ordering::Relaxed);
        }
        refresh_tray(hwnd);
        return LRESULT((msg == WM_POWERBROADCAST) as isize);
    }
    match msg {
        WM_APP_REBIND_HOTKEYS => {
            if let Some((wake, settings, pause, best_effort, reply)) = take_hotkey_request() {
                let old = health_snapshot();
                let result = rebind_hotkeys(hwnd, &wake, &settings, &pause, best_effort);
                let changed = result.is_ok() || best_effort;
                if reply.send(result).is_err() && changed && !best_effort {
                    let _ = rebind_hotkeys(hwnd, &old.wake_hotkey, &old.settings_hotkey, &old.pause_hotkey, false);
                }
                refresh_tray(hwnd);
            }
            LRESULT(0)
        }
        WM_APP_RECORD_HOTKEY => {emit(WinEvent::RecordHotkey(wparam.0 as u32));LRESULT(0)}
        WM_APP_CONTROL_CHANGED => {
            if PANEL_VISIBLE.load(Ordering::Relaxed) {
                emit(WinEvent::ControlChanged(wparam.0 != 0));
            }
            LRESULT(0)
        }
        WM_APP_DISMISS_TOOLTIP => {
            TOOLTIP_DISMISS_QUEUED.store(false, Ordering::Relaxed);
            emit(WinEvent::DismissTooltip);
            LRESULT(0)
        }
        WM_APP_REFRESH_TRAY => {
            refresh_tray(hwnd);
            LRESULT(0)
        }
        WM_APP_SYNC_MOUSE_HOOK => { sync_mouse_hook(); LRESULT(0) }
        windows::Win32::UI::WindowsAndMessaging::WM_SETTINGCHANGE => { emit(WinEvent::SystemThemeChanged(is_system_dark_mode())); LRESULT(0) }
        WM_APP_NAVIGATE => {
            if popup_navigation_active() { emit(WinEvent::Navigate(wparam.0 as u32)); }
            LRESULT(0)
        }
        WM_APP_OUTSIDE => { emit(WinEvent::FocusLost); LRESULT(0) }
        windows::Win32::UI::WindowsAndMessaging::WM_WTSSESSION_CHANGE
            if wparam.0 as u32 == windows::Win32::UI::WindowsAndMessaging::WTS_SESSION_LOCK => {
            emit(WinEvent::SessionLocked);
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == IDLE_TIMER => {
            let _ = KillTimer(hwnd, IDLE_TIMER);
            if !PANEL_VISIBLE.load(Ordering::Acquire) { emit(WinEvent::PopupIdle); }
            LRESULT(0)
        }
        WM_CLIPBOARDUPDATE => {
            SetTimer(hwnd, CLIPBOARD_TIMER, 45, None);
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == CLIPBOARD_TIMER => {
            let _ = KillTimer(hwnd, CLIPBOARD_TIMER);
            emit(WinEvent::ClipboardChanged);
            LRESULT(0)
        }
        WM_APP_SUPPRESS_START => {
            clipboard::suppress_start_menu();
            let _ = PostMessageW(hwnd, WM_APP_TOGGLE, wparam, LPARAM(0));
            LRESULT(0)
        }
        WM_HOTKEY => {
            let id = wparam.0 as i32;
            if should_dismiss_tooltip(PANEL_VISIBLE.load(Ordering::Relaxed), msg, id) {
                emit(WinEvent::DismissTooltip);
            }
            match id {
                HOTKEY_WAKE => {
                    let _ = PostMessageW(hwnd, WM_APP_TOGGLE, WPARAM(last_external_hwnd() as usize), LPARAM(0));
                }
                HOTKEY_ALT_X => {
                    let mut pt = POINT::default();
                    let _ = GetCursorPos(&mut pt);
                    emit(WinEvent::OpenSettings {
                        cursor_x: pt.x,
                        cursor_y: pt.y,
                    });
                }
                HOTKEY_PAUSE => toggle_user_capture_paused(),
                _ => {}
            }
            LRESULT(0)
        }
        WM_APP_TOGGLE => {
            let prev_hwnd = wparam.0 as isize;
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            emit(WinEvent::TogglePopup {
                prev_hwnd,
                cursor_x: pt.x,
                cursor_y: pt.y,
            });
            LRESULT(0)
        }
        WM_APP_WAKE => {
            let prev_hwnd = wparam.0 as isize;
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            emit(WinEvent::WakeShow {
                prev_hwnd,
                cursor_x: pt.x,
                cursor_y: pt.y,
            });
            LRESULT(0)
        }
        WM_TRAY_ICON => {
            let mouse_msg = lparam.0 as u32;
            if mouse_msg == WM_LBUTTONUP {
                let prev_hwnd = last_external_hwnd();
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                emit(WinEvent::TogglePopup {
                    prev_hwnd,
                    cursor_x: pt.x,
                    cursor_y: pt.y,
                });
            } else if mouse_msg == WM_RBUTTONUP {
                show_tray_menu(hwnd);
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            match wparam.0 & 0xFFFF {
                MENU_OPEN => {
                    let prev_hwnd = last_external_hwnd();
                    let mut pt = POINT::default();
                    let _ = GetCursorPos(&mut pt);
                    emit(WinEvent::WakeShow {
                        prev_hwnd,
                        cursor_x: pt.x,
                        cursor_y: pt.y,
                    });
                }
                MENU_SETTINGS => {
                    let mut pt = POINT::default();
                    let _ = GetCursorPos(&mut pt);
                    emit(WinEvent::OpenSettings {
                        cursor_x: pt.x,
                        cursor_y: pt.y,
                    });
                }
                MENU_ABOUT => {
                    let (cursor_x, cursor_y) = cursor_position();
                    emit(WinEvent::OpenAbout { cursor_x, cursor_y });
                }
                MENU_PAUSE_CAPTURE => toggle_user_capture_paused(),
                MENU_IMPORT => emit(WinEvent::ImportEcoPaste),
                MENU_AUTOSTART => {
                    match toggle_autostart() {
                        Ok(enabled) => emit(WinEvent::AutostartChanged(enabled)),
                        Err(_) => {
                            crate::diagnostics::event("win_hooks", "autostart", "failed", 1);
                            emit(WinEvent::AutostartChanged(is_autostart_enabled()));
                        }
                    }
                }
                MENU_CLEAR => emit(WinEvent::ClearUnpinned),
                MENU_EXIT => emit(WinEvent::ExitRequested),
                _ => {}
            }
            LRESULT(0)
        }
        WM_APP_SHUTDOWN => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = windows::Win32::System::RemoteDesktop::WTSUnRegisterSessionNotification(hwnd);
            let _ = KillTimer(hwnd, IDLE_TIMER);
            clear_mouse_hook();
            let _ = KillTimer(hwnd, CLIPBOARD_TIMER);
            V_CONSUMED.store(false, Ordering::Relaxed);
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn show_tray_menu(hwnd: HWND) {
    let Ok(menu) = CreatePopupMenu() else {
        return;
    };
    let auto_flags = if is_autostart_enabled() {
        MF_STRING | MF_CHECKED
    } else {
        MF_STRING | MF_UNCHECKED
    };

    let health = health_snapshot();
    let open = windows::core::HSTRING::from(hotkey_label("打开 LitePaste", &health.wake_hotkey));
    let pause = windows::core::HSTRING::from(hotkey_label(
        if is_capture_paused() { "暂停剪贴板监听（点击恢复）" } else { "暂停剪贴板监听" },
        &health.pause_hotkey,
    ));
    let settings = windows::core::HSTRING::from(hotkey_label("偏好设置", &health.settings_hotkey));
    let _ = AppendMenuW(menu, MF_STRING, MENU_OPEN, &open);
    let _ = AppendMenuW(menu, if is_capture_paused() { MF_STRING | MF_CHECKED } else { MF_STRING }, MENU_PAUSE_CAPTURE, &pause);
    let _ = AppendMenuW(menu, MF_STRING, MENU_SETTINGS, &settings);
    let _ = AppendMenuW(menu, MF_STRING, MENU_ABOUT, w!("关于 LitePaste…"));
    let _ = AppendMenuW(menu, MF_STRING, MENU_IMPORT, w!("导入 EcoPaste 历史记录"));
    let _ = AppendMenuW(menu, auto_flags, MENU_AUTOSTART, w!("开机静默自启 (--hidden)"));
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
    let _ = AppendMenuW(menu, MF_STRING, MENU_CLEAR, w!("清空未收藏历史"));
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
    let _ = AppendMenuW(menu, MF_STRING, MENU_EXIT, w!("退出 LitePaste"));

    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    let _ = SetForegroundWindow(hwnd);
    let _ = TrackPopupMenu(
        menu,
        TPM_LEFTALIGN | TPM_BOTTOMALIGN,
        pt.x,
        pt.y,
        0,
        hwnd,
        None,
    );
    let _ = DestroyMenu(menu);
}

pub fn is_system_dark_mode() -> bool {
    unsafe {
        let mut key=HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER,w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),0,KEY_READ,&mut key).is_err() { return true; }
        let mut value=1u32; let mut len=4u32; let mut kind=windows::Win32::System::Registry::REG_VALUE_TYPE::default();
        let status=RegQueryValueExW(key,w!("AppsUseLightTheme"),None,Some(&mut kind),Some(&mut value as *mut u32 as *mut u8),Some(&mut len));
        let _=RegCloseKey(key);
        status.is_err() || kind!=windows::Win32::System::Registry::REG_DWORD || len!=4 || value==0
    }
}

/// 查询 Windows 系统“客户端区域动画”开关；关闭时启用减少动效模式。
pub fn is_reduced_motion_enabled() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    };
    let mut anim = BOOL(0);
    unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&mut anim as *mut BOOL).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok()
            && anim.0 == 0
    }
}

pub fn is_current_process_elevated()->bool {crate::clipboard::process_elevated(std::process::id()).unwrap_or(false)}
pub fn restart_as_admin()->Result<(),String> {
    let exe=std::env::current_exe().map_err(|e|e.to_string())?;let wide:Vec<u16>=exe.as_os_str().encode_wide().chain(Some(0)).collect();
    let result=unsafe {windows::Win32::UI::Shell::ShellExecuteW(None,w!("runas"),PCWSTR(wide.as_ptr()),w!("--wait-prev --no-elevate"),None,windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL)};
    if result.0 as isize<=32 {return Err("已取消提权或无法以管理员身份启动".into());}Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn popup_resize_moves_only_requested_edges() {
        let start = RECT { left: -800, top: -90, right: -300, bottom: 610 };
        for (dir, expected) in [
            (1, (-765, -90, -300, 610)),
            (2, (-800, -90, -265, 610)),
            (4, (-800, -110, -300, 610)),
            (8, (-800, -90, -300, 590)),
            (5, (-765, -110, -300, 610)),
            (6, (-800, -110, -265, 610)),
            (9, (-765, -90, -300, 590)),
            (10, (-800, -90, -265, 590)),
        ] {
            let r = resized_rect(start, dir, (35, -20), (360, 440), (640, 4000));
            assert_eq!((r.left, r.top, r.right, r.bottom), expected, "dir = {dir}");
        }
    }

    #[test]
    fn popup_resize_limits_keep_the_opposite_corner_anchored() {
        let start = RECT { left: 50, top: 30, right: 650, bottom: 930 };
        let resize = |dir, delta| resized_rect(start, dir, delta, (540, 660), (960, 6000));
        for (dir, delta, expected) in [
            (5, (10000, 10000), (110, 270, 650, 930)),
            (5, (-10000, -10000), (-310, -5070, 650, 930)),
            (10, (10000, 10000), (50, 30, 1010, 6030)),
            (10, (-10000, -10000), (50, 30, 590, 690)),
        ] {
            let r = resize(dir, delta);
            assert_eq!((r.left, r.top, r.right, r.bottom), expected);
        }
    }

    #[test]
    fn failed_hotkey_rollback_reports_only_live_bindings() {
        let previous = ["F6", "F7", "F8"];
        for (stolen, expected) in [
            ("F6", ["Win+V", "F7", "F8"]),
            ("F7", ["F6", "", "F8"]),
            ("F8", ["F6", "F7", ""]),
        ] {
            // 用本地注册表模拟新键冲突和旧键被抢占，不占用桌面热键。
            let registered = std::cell::RefCell::new(std::collections::HashMap::new());
            let mut attempts = 0;
            let (live, result) = register_hotkeys_with_rollback(
                ["F9", "F10", "F11"],
                previous,
                false,
                || {
                    attempts += 1;
                    registered.borrow_mut().clear();
                },
                |id, raw| {
                    if raw == "F10" || raw == stolen {
                        return Err(format!("{raw} 被占用"));
                    }
                    assert!(registered.borrow_mut().insert(id, raw.to_string()).is_none());
                    Ok(())
                },
            );
            let err = result.unwrap_err();
            assert!(err.contains("F10") && err.contains(stolen));
            assert_eq!(attempts, 3);
            assert_eq!(live, expected);
            let registered = registered.into_inner();
            for (id, raw) in [HOTKEY_WAKE, HOTKEY_ALT_X, HOTKEY_PAUSE].into_iter().zip(live) {
                let os_key = registered.get(&id).map(String::as_str);
                if raw.is_empty() || raw == "Win+V" {
                    assert!(os_key.is_none());
                } else {
                    assert_eq!(os_key, Some(raw));
                }
            }
        }
    }

    #[test]
    fn strict_hotkey_failure_keeps_original_error_after_full_rollback() {
        let previous = ["F6", "F7", "F8"];
        let mut attempts = 0;
        let (live, result) = register_hotkeys_with_rollback(
            ["F9", "F10", "F11"],
            previous,
            false,
            || attempts += 1,
            |_, raw| if raw == "F10" { Err("F10 被占用".into()) } else { Ok(()) },
        );
        assert_eq!(attempts, 2);
        assert_eq!(live, previous);
        assert_eq!(result.unwrap_err(), "F10 被占用");
    }

    #[test]
    fn holding_ctrl_h_is_a_single_toggle_and_does_not_affect_typing() {
        assert!(!repeating_shield_key(0x48, 2, |_| false));
        assert!(repeating_shield_key(0x48, 2, |key| key == 0x48));
        assert!(!repeating_shield_key(0x48, 0, |_| true));
        assert!(!repeating_shield_key(0x28, 2, |_| true));
    }

    #[test]
    fn control_badges_track_both_keys_without_consuming_other_input() {
        for (vk, other) in [(0xA2, 0xA3), (0xA3, 0xA2)] {
            assert_eq!(control_change(WM_KEYDOWN, vk, |_| false), Some(true));
            assert_eq!(control_change(WM_SYSKEYUP, vk, |k| k == other), Some(true));
            assert_eq!(control_change(WM_KEYUP, vk, |_| false), Some(false));
        }
        assert_eq!(control_change(WM_SYSKEYDOWN, 0x11, |_| false), Some(true));
        assert_eq!(control_change(WM_KEYUP, 0x11, |_| false), Some(false));
        assert_eq!(control_change(WM_KEYDOWN, 0x48, |_| true), None);
    }

    #[test]
    fn visible_panel_dismisses_tooltip_on_keydown_and_known_hotkeys() {
        for msg in [WM_KEYDOWN, WM_SYSKEYDOWN] {
            for key in [0x10, 0x41, 0x78] {
                assert!(should_dismiss_tooltip(true, msg, key));
                assert!(!should_dismiss_tooltip(false, msg, key));
            }
        }
        for id in [HOTKEY_WAKE, HOTKEY_ALT_X, HOTKEY_PAUSE] {
            assert!(should_dismiss_tooltip(true, WM_HOTKEY, id));
            assert!(!should_dismiss_tooltip(false, WM_HOTKEY, id));
        }
        assert!(!should_dismiss_tooltip(true, WM_HOTKEY, -1));
        assert!(!should_dismiss_tooltip(true, WM_KEYUP, 0x78));
        assert!(!should_dismiss_tooltip(true, WM_SYSKEYUP, 0x78));
    }

    #[test]
    fn rebind_messages_only_take_local_requests() {
        assert!(take_hotkey_request().is_none());
        // 直接调用本进程的窗口过程，不创建窗口，也不向任何宿主投递消息。
        let result = unsafe { wnd_proc(HWND::default(), WM_APP_REBIND_HOTKEYS, WPARAM(123), LPARAM(-1)) };
        assert_eq!(result.0, 0);
        for key in ["F2", "F3"] {
            let (tx, rx) = mpsc::sync_channel(1);
            HOTKEY_REQUESTS.lock().unwrap().push_back((key.into(), String::new(), String::new(), false, tx));
            let (wake, settings, pause, best_effort, reply) = take_hotkey_request().unwrap();
            assert_eq!(wake, key);
            assert!(!best_effort && settings.is_empty() && pause.is_empty() && HOTKEY_REQUESTS.try_lock().is_ok());
            reply.send(Ok(())).unwrap();
            assert_eq!(rx.recv_timeout(Duration::from_millis(50)), Ok(Ok(())));
        }
        assert!(take_hotkey_request().is_none());
    }

    #[test]
    fn tray_labels_health_and_multi_monitor_caret() {
        let health = health_snapshot();
        assert!(!health.host_alive && !health.keyboard_hook && !health.clipboard_listener && !health.tray_icon);
        assert_eq!(hotkey_label("偏好设置", ""), "偏好设置");
        assert_eq!(hotkey_label("打开", "Ctrl+V"), "打开 (Ctrl+V)");
        assert_eq!(caret_anchor(POINT { x: -1900, y: -45 }), Some((-1900, -37)));
        assert_eq!(caret_anchor(POINT { x: -32000, y: 0 }), None);
        assert_eq!(caret_anchor(POINT { x: 0, y: i32::MAX }), None);
    }

    #[test]
    fn instance_names_preserve_default_namespace() {
        let mutex = r"Local\LitePaste_SingleInstance_Mutex_v1";
        let class = "LitePasteHiddenHostClass";
        assert_eq!(instance_name(mutex, None).to_string_lossy(), mutex);
        assert_eq!(host_class_name().to_string_lossy(), class);
        for base in [mutex, class] {
            assert_eq!(instance_name(base, Some("QA-1")).to_string_lossy(), format!("{base}_QA-1"));
        }
    }

    #[test]
    fn hotkey_validation_and_instance_handoff() {
        for raw in ["Win+V","Alt+X","Ctrl+Shift+V","Alt+Space","Ctrl+Alt+C","F9"] {assert!(parse_hotkey(raw).is_ok(),"{raw}");}
        for raw in ["V","Enter","Space","Ctrl","Ctrl+Ctrl+V","Ctrl+A+B","F13",""] {assert!(parse_hotkey(raw).is_err(),"{raw}");}
        assert_eq!(format_hotkey(86,6),"Ctrl+Shift+V");
        let name=format!("Local\\LitePaste_TestHandoff_{}",std::process::id());let owner_name=name.clone();let (tx,rx)=std::sync::mpsc::channel();
        let owner=thread::spawn(move || {let wide:Vec<_>=owner_name.encode_utf16().chain(Some(0)).collect();let guard=acquire_named_instance(PCWSTR(wide.as_ptr()),false).unwrap();tx.send(()).unwrap();thread::sleep(std::time::Duration::from_millis(150));drop(guard);});
        rx.recv().unwrap();let wide:Vec<_>=name.encode_utf16().chain(Some(0)).collect();assert!(acquire_named_instance(PCWSTR(wide.as_ptr()),false).is_none());
        let next=acquire_named_instance(PCWSTR(wide.as_ptr()),true).unwrap();owner.join().unwrap();drop(next);
    }

    #[test]
    #[ignore = "需要桌面会话，验证全局鼠标钩子生命周期"]
    fn mouse_hook_only_exists_for_visible_nonactivating_panel() {
        start_win_service(|_| {});
        let wait_for = |condition: &dyn Fn() -> bool| {
            for _ in 0..100 {
                if condition() { return; }
                thread::sleep(std::time::Duration::from_millis(10));
            }
            assert!(condition());
        };
        wait_for(&|| HIDDEN_HWND.load(Ordering::Relaxed) != 0);
        set_capture_paused(true); assert!(is_capture_paused());
        set_capture_paused(false); assert!(!is_capture_paused());
        assert_eq!(MOUSE_HOOK.load(Ordering::Relaxed), 0);
        // 宿主本身不是主浮窗。提供真实 HWND，覆盖应用实际使用的样式切换路径。
        let popup = unsafe {
            CreateWindowExW(Default::default(), w!("STATIC"), w!("LitePasteHookTest"),
                WS_OVERLAPPED, 0, 0, 380, 600, None, None, None, None).unwrap()
        };
        let raw = popup.0 as isize;
        style_popup_hwnd(raw, false, "solid", false, false);
        set_panel_visible(true);
        wait_for(&|| MOUSE_HOOK.load(Ordering::Relaxed) != 0);
        style_popup_hwnd(raw, false, "solid", false, true);
        wait_for(&|| MOUSE_HOOK.load(Ordering::Relaxed) == 0);
        style_popup_hwnd(raw, false, "solid", false, false);
        wait_for(&|| MOUSE_HOOK.load(Ordering::Relaxed) != 0);
        set_panel_visible(false);
        wait_for(&|| MOUSE_HOOK.load(Ordering::Relaxed) == 0);
        register_popup_hwnd(0);
        unsafe { DestroyWindow(popup).unwrap(); }
        shutdown_win_service();
        wait_for(&|| HIDDEN_HWND.load(Ordering::Relaxed) == 0);
    }

    #[test]
    fn win_v_repeats_and_paired_release() {
        let state = AtomicBool::new(false);
        assert_eq!(consume_v_event(&state, WM_KEYDOWN, true, false), 2);
        assert_eq!(consume_v_event(&state, WM_KEYDOWN, true, false), 1);
        assert_eq!(consume_v_event(&state, WM_SYSKEYUP, false, false), 1);
        assert_eq!(consume_v_event(&state, WM_KEYUP, false, false), 0);
    }

    #[test]
    fn missed_release_does_not_disable_plain_v() {
        let state = AtomicBool::new(true);
        assert_eq!(consume_v_event(&state, WM_KEYDOWN, false, false), 0);
        assert_eq!(consume_v_event(&state, WM_KEYUP, false, false), 0);
        assert_eq!(consume_v_event(&state, WM_KEYDOWN, true, true), 0);
        assert_eq!(consume_v_event(&state, WM_SYSKEYDOWN, true, false), 2);
    }

    #[test]
    fn ingest_stop_signal_joins_worker_and_settings_combo_matches_parse() {
        let (tx, rx) = mpsc::sync_channel(1);
        let pending = AtomicU32::new(6);
        let stop = AtomicBool::new(true);
        let events = std::sync::Arc::new(Mutex::new(Vec::new()));
        let seen = events.clone();
        let handle = thread::spawn(move || {
            run_ingest_loop(&rx, &pending, &stop, move |ev| {
                seen.lock().unwrap().push(matches!(ev, WinEvent::ClearUnpinned));
            });
        });
        tx.try_send(()).unwrap();
        handle.join().unwrap();
        assert!(events.lock().unwrap().is_empty());
        assert_eq!(
            Hotkey { modifiers: crate::shortcuts::MOD_ALT, key: b'X' as u32 }.encode(),
            parse_hotkey("Alt+X").unwrap().encode()
        );
    }

    #[test]
    fn reduced_motion_query_runs_without_panic() {
        let _ = is_reduced_motion_enabled();
    }
}
