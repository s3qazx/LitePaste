#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod backup;
mod fs_guard;
mod runtime_state;
mod sound;
mod updater;
mod secrets;
mod shortcuts;
mod diagnostics;
mod drag_out;
mod clipboard;
mod content;
use content::parse_css_color;
mod icon;
mod ocr;
mod storage;
mod win_hooks;

mod view_model;
use view_model::*;
use chrono::Local;
use slint::{
    CloseRequestResponse, Color, ComponentHandle, Image, Model, ModelRc, PhysicalPosition,
    Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel,
};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicIsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::Duration;
use storage::{AppSettings, ClipItem, Storage};
use win_hooks::WinEvent;

slint::include_modules!();

const SAFE_MESSAGE: &str = "已进入安全模式：自动采集与后台 OCR 已暂停，可安全导出备份或迁移目录";
const DEFAULT_STATUS_HINT: &str = "";
mod card_assets;
use card_assets::*;

thread_local! {
    static UI_MODEL_GENERATION: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static CAPTURE_NOTICE: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) };
    static PANEL_KEYS: RefCell<shortcuts::PanelShortcuts> = RefCell::default();
}

fn ui_item_ops_ready(storage: &Storage) -> bool {
    !win_hooks::is_maintenance_paused()
        && UI_MODEL_GENERATION.with(|g| g.get() == storage.generation())
}

/// 格式化相对时间（刚刚 / N分钟前 / 小时前 / 月-日）
fn format_relative_time(ts_ms: i64) -> String {
    format_relative_time_at(ts_ms, Local::now())
}

/// 检测文件类记录引用的本地路径是否已全部失效（跳过 UNC 网络路径防止阻塞 UI，放行 \\?\ 本机长路径）
fn file_status(content:&str)->(bool,bool) {
    let (mut has_any,mut any_present_or_unc,mut reveal)=(false,false,false);
    for value in content.lines().map(str::trim).filter(|p|!p.is_empty()) {
        has_any=true;
        let path=Path::new(value);
        if fs_guard::is_unc_like(path) {any_present_or_unc=true;continue;}
        if path.exists(){any_present_or_unc=true;if path.is_absolute(){reveal=true;break;}}
    }
    (has_any && !any_present_or_unc,reveal)
}

fn compute_ext_action(item: &ClipItem) -> &'static str {
    if item.kind == "files" || item.sub_kind == "path" {
        return if clipboard::first_local_path(&item.content).is_some() { "reveal_file" } else { "" };
    }
    local_action(item)
}

fn local_action(item: &ClipItem) -> &'static str {
    let text = if item.content.is_empty() { &item.preview } else { &item.content };
    match (item.kind.as_str(), item.sub_kind.as_str()) {
        ("image", _) => "save_image",
        (_, "url") if clipboard::external_url(text, false).is_ok() => "open_url",
        (_, "email") if clipboard::external_url(text, true).is_ok() => "send_email",
        _ => "",
    }
}

type SettingsSaveErrorHandler = Rc<dyn Fn(String, Option<&AppSettings>)>;

fn bind_group_callbacks(
    app: &AppWindow,
    storage: &Storage,
    settings: &Arc<Mutex<AppSettings>>,
    on_save_error: SettingsSaveErrorHandler,
) {
    {
        let st=storage.clone(); let weak=app.as_weak();
        app.on_select_source_app(move |source| { if let Some(win)=weak.upgrade() { win.set_active_source_app(source); win.set_selected_index(0); refresh_rows(&win, &st, Refresh::Rows); } });
    }
    let weak=app.as_weak();
    app.on_prepare_group_bar(move || { if let Some(win)=weak.upgrade() { if win.get_group_bar_mode()=="rename" {
        let groups=win.get_groups();
        for i in 0..groups.row_count() { if let Some(g)=groups.row_data(i) { if g.id==win.get_active_group_id() { win.set_group_input_text(g.name); break; } } }
    } } });
    let st=storage.clone(); let weak=app.as_weak();
    app.on_select_group(move |id| { if let Some(win)=weak.upgrade() { win.set_active_group_id(id); win.set_selected_index(0); refresh_rows(&win, &st, Refresh::Rows); } });
    let weak=app.as_weak();
    app.on_cycle_group(move |direction| { if let Some(win)=weak.upgrade() {
        let groups=win.get_groups(); let ids:Vec<i32>=std::iter::once(0).chain((0..groups.row_count()).filter_map(|i|groups.row_data(i).map(|g|g.id))).collect();
        let current=ids.iter().position(|&id|id==win.get_active_group_id()).unwrap_or(0) as i32;
        win.invoke_select_group(ids[(current+direction).rem_euclid(ids.len() as i32) as usize]);
    } });
    let st = storage.clone();
    let weak = app.as_weak();
    app.on_submit_group_bar(move || {
        if !ui_item_ops_ready(&st) {
            return;
        }
        if let Some(win) = weak.upgrade() {
            let result = if win.get_group_bar_mode() == "rename" {
                st.rename_group(win.get_active_group_id() as i64, &win.get_group_input_text())
                    .map(|()| win.get_active_group_id() as i64)
            } else {
                st.create_group(&win.get_group_input_text())
            };
            match result {
                Ok(id) => {
                    win.set_group_bar_open(false);
                    win.invoke_focus_root();
                    win.invoke_restore_panel_focus_mode();
                    win.invoke_select_group(id as i32);
                }
                Err(e) => win.set_status_hint(e.into()),
            }
        }
    });
    let st = storage.clone();
    let weak = app.as_weak();
    app.on_delete_active_group(move || {
        if !ui_item_ops_ready(&st) {
            return;
        }
        if let Some(win) = weak.upgrade() {
            match st.delete_group(win.get_active_group_id() as i64) {
                Ok(()) => {
                    win.invoke_select_group(0);
                    win.set_status_hint("✓ 已删除分组，记录已保留".into());
                }
                Err(e) => win.set_status_hint(e.into()),
            }
        }
    });
    let weak = app.as_weak();
    app.on_open_assign_group(move |id| {
        if win_hooks::is_maintenance_paused() {
            return;
        }
        if let Some(win) = weak.upgrade() {
            win.set_group_target_clip_id(id);
            win.invoke_open_group_bar("assign".into());
        }
    });
    let st = storage.clone();
    let weak = app.as_weak();
    app.on_assign_clip_group(move |id, group| {
        if !ui_item_ops_ready(&st) {
            return;
        }
        if let Some(win) = weak.upgrade() {
            match st.set_item_group(id as i64, group as i64) {
                Ok(()) => {
                    win.set_group_bar_open(false);
                    win.invoke_focus_root();
                    win.invoke_restore_panel_focus_mode();
                    refresh_ui_list(&win, &st);
                }
                Err(e) => win.set_status_hint(e.into()),
            }
        }
    });
    let st = storage.clone();
    let weak = app.as_weak();
    app.on_toggle_top_pin(move |id| {
        if !ui_item_ops_ready(&st) {
            return;
        }
        if let Some(win) = weak.upgrade() {
            match st.toggle_top_pin(id as i64) {
                Ok(_) => refresh_ui_list(&win, &st),
                Err(e) => win.set_status_hint(e.into()),
            }
        }
    });
    let st=storage.clone(); let cfg=settings.clone(); let weak=app.as_weak();
    app.on_change_sort_mode(move |mode| {
        if let Some(win) = weak.upgrade() {
            if let Ok(mut settings) = cfg.lock() {
                let mut next = settings.clone();
                next.sort_mode = mode.to_string();
                if let Err(e) = st.save_settings(&next) {
                    drop(settings);
                    on_save_error(e, None);
                    return;
                }
                *settings = next;
            }
            win.set_set_sort_mode(mode);
            refresh_ui_list(&win, &st);
        }
    });
    let weak=app.as_weak();
    app.on_toggle_capture_paused(move || {
        if let Some(win) = weak.upgrade() {
            if !win.get_safe_message().is_empty() {
                win.set_status_hint("安全模式下已暂停监听，正常启动后可恢复".into());
                return;
            }
            if win_hooks::is_maintenance_paused() {
                win.set_status_hint("正在迁移或处理备份数据，完成后将自动恢复原监听状态".into());
                return;
            }
            win_hooks::toggle_user_capture_paused();
            win.set_capture_paused(win_hooks::is_capture_paused());
        }
    });
}

/// 将存储层 ClipItem 映射为 Slint UI 卡片模型（带缩略图内存缓存、搜索词高亮、色块与失效检测）
fn can_show_thumbnail(item: &ClipItem) -> bool {
    if item.kind=="image" {return true;}
    if item.kind=="files" && matches!(item.hash_ver, 1 | 3) {return false;}
    let mut paths=item.content.lines().map(str::trim).filter(|p|!p.is_empty());
    item.kind=="files" && paths.next().is_some_and(|p|!fs_guard::is_unc_like(Path::new(p)) && clipboard::is_image_file_path(p)) && paths.next().is_none()
}

#[cfg(test)]
fn to_card_data(item: &ClipItem, keyword: &str, _data_dir: &Path) -> ClipCardData {
    to_card_data_with_thumb(item, keyword, None)
}

fn to_card_data_with_thumb(item: &ClipItem, keyword: &str, reused_sensitive_thumb: Option<Image>) -> ClipCardData {
    let meta = format_card_meta(item);
    if item.is_sensitive { remove_thumb_cache(item.id); }
    let cached_icon = APP_ICON_CACHE.with(|cache| cache.borrow_mut().get(&item.source_exe));
    let thumbnail = can_show_thumbnail(item);
    let thumb = if thumbnail {
        if item.is_sensitive {
            reused_sensitive_thumb
        } else {
            THUMB_CACHE.with(|c| c.borrow_mut().get(&item.id).flatten())
        }
    } else { None };
    if (cached_icon.is_none() && !item.source_exe.is_empty()) || (thumb.is_none() && thumbnail) {
        queue_thumbnail(item);
    }
    let app_icon = cached_icon.flatten();
    let probe = item.kind == "files" || item.sub_kind == "path";
    if probe { queue_probe(item.id); }
    let key = (UI_MODEL_GENERATION.with(|g| g.get()), item.id);
    let ocr_busy = ocr_pending().try_lock().is_ok_and(|m| m.contains_key(&key));
    let ocr_failed = !ocr_busy && ocr_errors_map().lock().is_ok_and(|m| m.contains_key(&key));

    let (is_color, swatch_color) = if item.kind == "text" && item.sub_kind == "color" {
        match parse_css_color(&item.preview) {
            Some((r, g, b, a)) => (true, Color::from_argb_u8(a, r, g, b)),
            None => (false, Color::from_argb_u8(0, 0, 0, 0)),
        }
    } else {
        (false, Color::from_argb_u8(0, 0, 0, 0))
    };


    let ocr_single = ocr_summary(&item.ocr_text);
    let (has_match, match_before, match_hit, match_after) =
        match extract_match_snippet(&item.match_source, "", keyword) {
            Some((b, h, a)) => (true, b, h, a),
            None => (false, String::new(), String::new(), String::new()),
        };

    ClipCardData {
        id: item.id as i32,
        card_x: 0.0,
        card_width: 0.0,
        note: item.note.clone().into(),
        has_app_icon: app_icon.is_some(),
        app_icon: app_icon.unwrap_or_default(),
        card_y: 0.0,
        card_height: 0.0,
        kind: SharedString::from(item.kind.as_str()),
        preview: SharedString::from(item.preview.as_str()),
        ocr_text: SharedString::from(ocr_single),
        has_ocr: !item.ocr_text.trim().is_empty(),
        has_match,
        match_before: SharedString::from(match_before),
        match_hit: SharedString::from(match_hit),
        match_after: SharedString::from(match_after),
        ocr_busy, ocr_failed,
        has_thumb: thumb.is_some(),
        thumb: thumb.unwrap_or_default(),
        is_color,
        swatch_color,
        file_missing: false,
        meta: SharedString::from(meta),
        time_text: SharedString::from(format_relative_time(item.updated_at)),
        is_sensitive:item.is_sensitive,
        pinned: item.pinned,
        top_pinned:item.top_pinned, group_id:item.group_id as i32, group_name:item.group_name.clone().into(), ext_action:local_action(item).into(),
    }
}

static OCR_ERRORS: std::sync::OnceLock<Mutex<std::collections::HashMap<(u64, i64), String>>> =
    std::sync::OnceLock::new();
type OcrRequests = std::collections::HashMap<(u64, i64), (u64, bool)>;
static OCR_PENDING: OnceLock<Mutex<OcrRequests>> = OnceLock::new();
static OCR_REQ_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn ocr_errors_map() -> &'static Mutex<std::collections::HashMap<(u64, i64), String>> {
    OCR_ERRORS.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

fn ocr_pending() -> &'static Mutex<OcrRequests> {
    OCR_PENDING.get_or_init(|| Mutex::new(OcrRequests::new()))
}

fn begin_ocr(generation: u64, id: i64, manual: bool) -> Option<u64> {
    let mut pending = ocr_pending().lock().ok()?;
    if pending.get(&(generation, id)).is_some_and(|p| p.1 || !manual) { return None; }
    let request = OCR_REQ_SEQ.fetch_add(1, Ordering::Relaxed);
    pending.insert((generation, id), (request, manual));
    Some(request)
}

fn finish_ocr(st: &Storage, generation: u64, id: i64, request: u64) -> bool {
    let Ok(mut pending) = ocr_pending().lock() else { return false };
    if pending.get(&(generation, id)).map(|p| p.0) != Some(request) { return false; }
    pending.remove(&(generation, id));
    st.generation() == generation
}

fn record_ocr_error(generation: u64, clip_id: i64, msg: String) {
    if let Ok(mut errs) = ocr_errors_map().lock() {
        if !errs.contains_key(&(generation, clip_id)) && errs.len() >= 128 {
            if let Some(key) = errs.keys().next().copied() { errs.remove(&key); }
        }
        errs.insert((generation, clip_id), msg.chars().take(256).collect());
    }
}

fn invalidate_old_requests(generation: u64) {
    if let Some(pending) = THUMB_PENDING.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        pending.retain(|&(gen, _)| gen == generation);
    }
    if let Ok(mut errs) = ocr_errors_map().lock() {
        errs.retain(|&(gen, _), _| gen == generation);
    }
    if let Ok(mut pending) = ocr_pending().lock() {
        pending.retain(|&(gen, _), _| gen == generation);
    }
}

fn app_config_dir_or_fallback() -> std::path::PathBuf {
    Storage::app_config_dir().unwrap_or_else(|_| std::env::temp_dir().join("LitePaste-config"))
}

fn sync_shortcuts_to_ui(win: &AppWindow, s: &AppSettings) {
    PANEL_KEYS.with(|keys| keys.replace(s.panel_shortcuts.clone()));
    shortcuts::sync_active_panel_hooks(&s.panel_shortcuts);
    let actual = win_hooks::health_snapshot();
    let live_wake = if actual.host_alive {
        actual.wake_hotkey.as_str()
    } else {
        s.wake_hotkey.as_str()
    };
    let live_settings = if actual.host_alive {
        actual.settings_hotkey.as_str()
    } else {
        s.settings_hotkey.as_str()
    };
    let live_pause = if actual.host_alive {
        actual.pause_hotkey.as_str()
    } else {
        s.pause_hotkey.as_str()
    };
    win.set_set_wake_hotkey(s.wake_hotkey.as_str().into());
    win.set_set_settings_hotkey(s.settings_hotkey.as_str().into());
    win.set_set_pause_hotkey(s.pause_hotkey.as_str().into());
    let p = &s.panel_shortcuts;
    win.set_sc_labels(ShortcutLabels {
        wake: live_wake.into(),
        settings: live_settings.into(),
        pause_capture: live_pause.into(),
        paste_plain: p.paste_plain.as_str().into(),
        copy_only: p.copy_only.as_str().into(),
        preview: p.preview.as_str().into(),
        toggle_pin: p.toggle_pin.as_str().into(),
        toggle_top_pin: p.toggle_top_pin.as_str().into(),
        edit_note: p.edit_note.as_str().into(),
        ext_action: p.ext_action.as_str().into(),
        delete_item: p.delete_item.as_str().into(),
        undo_delete: p.undo_delete.as_str().into(),
        toggle_fav_range: p.toggle_fav_range.as_str().into(),
        new_group: p.new_group.as_str().into(),
        focus_search: p.focus_search.as_str().into(),
        pin_window: p.pin_window.as_str().into(),
        open_shortcuts: p.open_shortcuts.as_str().into(),
    });
    let global_rows: Vec<ShortcutRowData> = shortcuts::GLOBAL_SPECS
        .iter()
        .map(|spec| {
            let (desired, live) = match spec.id {
                "wake" => (s.wake_hotkey.as_str(), live_wake),
                "settings" => (s.settings_hotkey.as_str(), live_settings),
                "pause_capture" => (s.pause_hotkey.as_str(), live_pause),
                _ => ("", ""),
            };
            let display = if actual.host_alive && !desired.is_empty() && desired != live {
                format!("{desired} (被占用)")
            } else {
                desired.to_string()
            };
            ShortcutRowData {
                id: spec.id.into(),
                label: spec.label.into(),
                shortcut: display.into(),
                required: spec.required,
            }
        })
        .collect();
    win.set_global_shortcut_rows(Rc::new(VecModel::from(global_rows)).into());
    let panel_rows: Vec<ShortcutRowData> = shortcuts::PANEL_SPECS
        .iter()
        .map(|spec| ShortcutRowData {
            id: spec.id.into(),
            label: spec.label.into(),
            shortcut: p.get(spec.id).unwrap_or("").into(),
            required: spec.required,
        })
        .collect();
    win.set_panel_shortcut_rows(Rc::new(VecModel::from(panel_rows)).into());
}

fn bind_shortcut_resolver(app: &AppWindow, settings: Arc<Mutex<AppSettings>>) {
    if let Ok(cur) = settings.lock() {
        sync_shortcuts_to_ui(app, &cur);
    }
    app.on_selectable_text(|text| text.len() <= 64 * 1024);
    let timer = slint::Timer::default();
    let weak = app.as_weak();
    app.on_feedback_changed(move |message| {
        timer.stop();
        if message.is_empty() || feedback_level(&message) < 0 { return; }
        let weak = weak.clone();
        timer.start(slint::TimerMode::SingleShot, Duration::from_secs(4), move || {
            if let Some(win) = weak.upgrade() {
                if win.get_status_hint() == message { win.set_status_hint("".into()); }
            }
        });
    });
    app.on_map_key_code(|text| shortcuts::slint_text_to_vk(&text) as i32);
    app.on_resolve_panel_action(move |vk, ctrl, shift, alt, editing, empty, pending, preview_open| {
        PANEL_KEYS.with(|panel|         shortcuts::resolve_panel_action(
            vk.max(0) as u32,
            ctrl,
            shift,
            alt,
            editing,
            empty,
            pending,
            preview_open,
            &panel.borrow(),
        ).into())
    });
}

/// 将 AppSettings 同步到 Slint UI 属性
fn sync_settings_to_ui(win: &AppWindow, s: &AppSettings) {
    let is_dark = if s.theme_mode == "system" { win_hooks::is_system_dark_mode() } else { s.theme_mode != "light" };
    win.set_set_theme_mode(s.theme_mode.as_str().into());
    win.set_set_secret_policy(s.secret_policy.as_str().into());
    win.set_set_excluded_apps(s.excluded_apps.as_str().into());
    win.set_set_auto_favorite_note(s.auto_favorite_on_note);
    win.invoke_apply_theme(is_dark);
    win.set_set_autostart(win_hooks::is_autostart_enabled());
    win.set_set_confirm_delete(s.confirm_delete);
    win.set_set_blur_hide(s.blur_auto_hide);
    win.set_set_show_taskbar(s.show_taskbar_icon);
    win.set_set_window_position(SharedString::from(s.window_position.as_str()));
    win.set_set_default_focus_search(s.default_focus_search);
    win.set_set_auto_clear_search(s.auto_clear_search);
    win.set_set_back_top(s.back_top_on_show);
    win.set_set_show_all(s.show_all_on_show);
    win.set_set_auto_paste(SharedString::from(s.auto_paste.as_str()));
    win.set_set_enable_ocr(s.enable_ocr);
    win.set_set_ocr_backend(s.ocr_backend.as_str().into());
    win.set_set_ocr_model_dir(s.ocr_model_dir.as_str().into());
    win.set_set_ocr_rapidocr_exe(s.ocr_rapidocr_exe.as_str().into());
    win.set_set_ocr_vision_url(s.ocr_vision_url.as_str().into());
    win.set_set_ocr_vision_model(s.ocr_vision_model.as_str().into());
    win.set_set_ocr_vision_prompt(s.ocr_vision_prompt.as_str().into());
    win.set_set_ocr_vision_auto(s.ocr_vision_auto);
    win.set_set_ocr_has_api_key(secrets::has_ocr_api_key(&app_config_dir_or_fallback()));
    sync_shortcuts_to_ui(win, s);
    win.set_set_copy_sound(s.copy_sound);win.set_set_run_admin(s.run_as_admin);win.set_set_auto_update(s.auto_check_update);
    win.set_is_admin(win_hooks::is_current_process_elevated());
    let install_mode = updater::detect_install_mode();
    let portable_data = Storage::portable_root().is_some();
    win.set_version_label(
        format!(
            "v{} · {}",
            env!("CARGO_PKG_VERSION"),
            install_mode.label(portable_data)
        )
        .into(),
    );
    win.set_set_auto_sort(s.auto_sort_on_paste);
    win.set_set_sort_mode(s.sort_mode.clone().into());
    win.set_set_max_history(s.max_history);
    win.set_set_retention_days(s.retention_days);
}

fn sync_data_dir_to_ui(win: &AppWindow, storage: &Storage) {
    win.set_data_dir_path(SharedString::from(
        storage.data_dir().to_string_lossy().as_ref(),
    ));
    win.set_data_dir_mode_label(SharedString::from(storage.data_dir_mode_label()));
    win.set_data_dir_is_custom(storage.is_custom_data_dir());
}

/// 刷新 Slint 列表视图
fn refresh_ui_list(app: &AppWindow, storage: &Storage) {
    refresh_rows(app, storage, Refresh::All);
}

#[derive(PartialEq)]
enum Refresh { All, Rows, Append }

fn refresh_rows(app: &AppWindow, storage: &Storage, mode: Refresh) {
    let generation = storage.generation();
    let range = app.get_active_range().to_string();
    let category = app.get_active_category().to_string();
    let keyword = app.get_search_text().to_string();
    let group=app.get_active_group_id();
    let sort=app.get_set_sort_mode();
    let source=app.get_active_source_app();
    let query_key = serde_json::to_string(&(&range, &category, &keyword,group,sort.as_str(),source.as_str())).unwrap();
    let previous = UI_MODEL_GENERATION.with(|g| g.get());
    let changed = app.get_list_query_key().as_str() != query_key || previous != generation;
    if previous != generation { clear_thumb_cache(); }
    if changed {
        app.invoke_reset_private_state();
        app.set_list_query_key(query_key.into());
        app.set_loaded_limit(80);
    }
    let (rows, filtered_count) = match storage
        .query_filtered(&range, &category, group as i64, &sort, &source, &keyword, app.get_loaded_limit().max(80) as usize)
    {
        Ok(result) if storage.generation() == generation => result,
        _ => {
            diagnostics::event("storage", "query", "failed", 1);
            UI_MODEL_GENERATION.with(|g| g.set(u64::MAX));
            app.invoke_reset_private_state();
            app.invoke_clear_preview_buffers();
            app.set_context_open(false);
            app.set_preview_open(false);
            reset_geometry(app, u64::MAX);
            app.set_items(ModelRc::default());
            app.set_selected_index(-1);
            app.set_total_count(0);
            app.set_can_undo_delete(false);
            app.set_search_pending(false);
            app.set_query_failed(true);
            app.set_status_hint("查询失败，已暂停条目操作，请重试".into());
            return;
        }
    };
    UI_MODEL_GENERATION.with(|g| g.set(generation));
    if app.get_query_failed() {
        app.set_query_failed(false);
        app.set_status_hint("".into());
    }
    let model = app.get_items();
    let mut sensitive_thumbs = HashMap::new();
    if mode == Refresh::Rows && !changed {
        for i in 0..model.row_count() {
            if let Some(row) = model.row_data(i) {
                if row.is_sensitive && row.has_thumb {
                    sensitive_thumbs.insert(row.id as i64, row.thumb);
                }
            }
        }
    }
    let existing = model.as_any().downcast_ref::<VecModel<ClipCardData>>().filter(|old| {
        mode == Refresh::Append && !changed && old.row_count() <= rows.len() && (0..old.row_count()).all(|i|
            old.row_data(i).is_some_and(|row| row.id as i64 == rows[i].id && row.is_sensitive == rows[i].is_sensitive))
    });
    let len = rows.len() as i32;
    let cards = rows.iter().skip(existing.map_or(0, Model::row_count))
        .map(|item| to_card_data_with_thumb(
            item,
            &keyword,
            item.is_sensitive.then(|| sensitive_thumbs.remove(&item.id)).flatten(),
        ));
    app.set_context_open(false);
    if let Some(old) = existing {
        old.extend(cards);
    } else {
        reset_geometry(app, generation);
        app.set_items(Rc::new(VecModel::from(cards.collect::<Vec<_>>())).into());
    }
    app.set_total_count(filtered_count as i32);
    app.set_can_undo_delete(storage.can_undo_delete());
    if mode == Refresh::All || previous != generation {
        if let Ok(groups)=storage.list_groups() { app.set_groups(Rc::new(VecModel::from(groups.into_iter().map(|g| GroupTabData { id:g.id as i32,name:g.name.into(),count:g.item_count as i32 }).collect::<Vec<_>>())).into()); }

        if let Ok(apps)=storage.list_source_apps() { app.set_source_apps(Rc::new(VecModel::from(apps.into_iter().map(|(name,count)|GroupTabData {id:0,name:name.into(),count:count as i32}).collect::<Vec<_>>())).into()); }
    }
    let sel = app.get_selected_index();
    if len == 0 {
        app.set_selected_index(0);
    } else if sel >= len {
        app.set_selected_index(len - 1);
    } else if sel < 0 {
        app.set_selected_index(0);
    }
    app.set_search_pending(false);
}

/// 持久化记录当前窗口的位置与尺寸
fn persist_window_geometry(storage: &Storage, settings: &Mutex<AppSettings>) {
    if win_hooks::is_maintenance_paused() {
        return;
    }
    if let Some((x, y, w, h)) = win_hooks::get_ui_window_rect() {
        let (_, scale) = win_hooks::monitor_work_area(x + w / 2, y + h / 2);
        let w = (w as f32 / scale).round() as i32;
        let h = (h as f32 / scale).round() as i32;
        if let Ok(mut s) = settings.lock() {
            let mut dirty = false;
            if s.last_x != x || s.last_y != y {
                s.last_x = x;
                s.last_y = y;
                dirty = true;
            }
            if w >= 360 && h >= 440 && (s.win_width != w || s.win_height != h) {
                s.win_width = w;
                s.win_height = h;
                dirty = true;
            }
            if dirty {
                let _ = storage.save_window_geometry(
                    s.last_x,
                    s.last_y,
                    s.win_width,
                    s.win_height,
                    false,
                );
            }
        }
    }
}

/// 隐藏窗口到托盘，记住上次窗口位置与大小，并主动释放缩略图缓存与进程工作集内存
fn hide_and_trim(
    win: &AppWindow,
    storage: &Storage,
    settings: &Mutex<AppSettings>,
    is_visible: &AtomicBool,
) {
    persist_window_geometry(storage, settings);
    win.invoke_begin_hotkey_recording("".into());
    win.invoke_reset_private_state();
    win.set_search_pending(false);
    win.invoke_clear_preview_buffers();
    win.set_group_bar_open(false);
    win.set_note_editing(false);
    win.set_settings_open(false);
    win.set_set_ocr_vision_key_input("".into());
    is_visible.store(false, Ordering::SeqCst);
    win_hooks::set_panel_visible(false);
    let _ = win.hide();
    release_hidden_cards(win);
    win.set_confirm_kind("".into());
    win_hooks::request_prune_history();
}

fn notify_skip(win: &AppWindow) {
    thread_local! { static LAST: std::cell::Cell<Option<std::time::Instant>> = const { std::cell::Cell::new(None) }; }
    LAST.with(|last| {
        if last.get().is_some_and(|at| at.elapsed() < Duration::from_secs(10)) { return; }
        last.set(Some(std::time::Instant::now()));
        let message = "已按隐私设置跳过敏感内容";
        if win.window().is_visible() {
            if feedback_level(&win.get_status_hint()) >= 0 { win.set_status_hint(message.into()); }
        } else {
            CAPTURE_NOTICE.with(|n| { if n.get().is_none() { n.set(Some(message)); } });
        }
    });
}

fn copied_feedback(win: &AppWindow, id: i32) {
    win.set_copied_item_id(id);
    win.set_status_hint("✓ 已复制到剪贴板".into());
    let weak = win.as_weak();
    slint::Timer::single_shot(Duration::from_millis(1100), move || {
        if let Some(win) = weak.upgrade() {
            if win.get_copied_item_id() == id { win.set_copied_item_id(-1); }
            if win.get_status_hint() == "✓ 已复制到剪贴板" { win.set_status_hint(DEFAULT_STATUS_HINT.into()); }
        }
    });
}

fn paste_to_external(
    weak: slint::Weak<AppWindow>, storage: Storage, settings: Arc<Mutex<AppSettings>>,
    visible: Arc<AtomicBool>, pinned: Arc<AtomicBool>, seq: u32,
) {
    let target = win_hooks::last_external_hwnd();
    clipboard::restore_focus_and_paste(target, Some(seq), move |result| {
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(win) = weak.upgrade() {
                match result {
                    Ok(()) => {
                        if !pinned.load(Ordering::Relaxed) {
                            hide_and_trim(&win, &storage, &settings, &visible);
                        }
                        if pinned.load(Ordering::Relaxed) {
                            let show_taskbar = settings.lock().map(|s| s.show_taskbar_icon).unwrap_or(false);
                            win.invoke_focus_root();
                            win_hooks::style_and_focus_ui_window(show_taskbar, false);
                        }
                        win.set_status_hint("✓ 已粘贴".into());
                        let weak = win.as_weak();
                        slint::Timer::single_shot(Duration::from_millis(1100), move || {
                            if let Some(win) = weak.upgrade() {
                                if win.get_status_hint() == "✓ 已粘贴" {
                                    win.set_status_hint(DEFAULT_STATUS_HINT.into());
                                }
                            }
                        });
                    }
                    Err(message) => win.set_status_hint(message.into()),
                }
            }
        });
    });
}

/// 按用户偏好位置（记住上次 / 跟随鼠标 / 居中）弹出窗口，应用 Win11 样式并按需聚焦搜索框
fn show_popup_window(
    win: &AppWindow,
    storage: &Storage,
    settings: &Mutex<AppSettings>,
    is_visible: &AtomicBool,
    last_show_ms: &AtomicI64,
    cursor: (i32, i32),
    open_settings_panel: bool,
) {
    win.global::<Motion>().set_reduced(win_hooks::is_reduced_motion_enabled());
    let cfg = settings.lock().map(|g| g.clone()).unwrap_or_default();
    if cfg.auto_clear_search && !win.get_search_text().is_empty() {
        win.set_search_text(SharedString::from(""));
    }
    if cfg.show_all_on_show
        && (win.get_active_range() != "all" || !win.get_active_category().is_empty() || win.get_active_group_id()!=0 || !win.get_active_source_app().is_empty())
    {
        win.set_active_range(SharedString::from("all"));
        win.set_active_category(SharedString::from(""));
        win.set_active_group_id(0);
        win.set_active_source_app("".into());
    }
    is_visible.store(true, Ordering::SeqCst);
    refresh_ui_list(win, storage);
    if cfg.back_top_on_show && !win.get_query_failed() {
        win.set_selected_index(0);
        win.invoke_scroll_to_index(0);
    }
    if !win.get_query_failed() { win.set_status_hint(CAPTURE_NOTICE.with(|n| n.take()).map(Into::into).unwrap_or_else(|| win.get_startup_warning())); }
    if open_settings_panel {
        win.invoke_reset_private_state();
        win.invoke_clear_preview_buffers();
        sync_data_dir_to_ui(win, storage);
        sync_settings_to_ui(win, &cfg);
        win.set_settings_open(true);
    }

    let caret = (cfg.window_position == "caret")
        .then(|| win_hooks::caret_screen_position(win_hooks::last_external_hwnd())).flatten();
    let (target_x, target_y) = if cfg.window_position == "remember" && cfg.last_x != i32::MIN && cfg.last_y != i32::MIN {
        (cfg.last_x, cfg.last_y)
    } else { caret.unwrap_or(cursor) };
    let (work, scale) = win_hooks::monitor_work_area(target_x, target_y);
    let (pos_x, pos_y, win_w, win_h) = popup_geometry(&cfg, (target_x, target_y),
        [work.left, work.top, work.right, work.bottom], scale, caret.is_some());
    win.window().set_position(PhysicalPosition::new(pos_x, pos_y));
    let size = slint::PhysicalSize::new(win_w as u32, win_h as u32);
    if win.window().size() != size { win.window().set_size(size); }

    last_show_ms.store(Local::now().timestamp_millis(), Ordering::SeqCst);
    if !cfg.default_focus_search || open_settings_panel { win.invoke_focus_root(); }
    let _ = win.show();
    win_hooks::set_panel_visible(true);
    let weak = win.as_weak();
    let show_tb = cfg.show_taskbar_icon;
    let focus_search = cfg.default_focus_search && !open_settings_panel;
    let activate = cfg.default_focus_search || open_settings_panel;
    let _ = slint::invoke_from_event_loop(move || {
        let Some(window) = weak.upgrade() else { return };
        if !window.window().is_visible() { return; }
        if window.window().size() != size { win_hooks::set_ui_window_size(win_w, win_h); }
        if !activate { window.invoke_focus_root(); }
        win_hooks::style_and_focus_ui_window(show_tb, activate);
        if focus_search {
            if let Some(w) = weak.upgrade() {
                w.invoke_focus_search();
            }
        }
    });
}

/// 构造 Slint 窗口图标 Image
fn build_slint_app_icon() -> Image {
    let rgba = win_hooks::generate_app_icon_rgba();
    let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&rgba, 32, 32);
    Image::from_rgba8(buf)
}

fn deletion_feedback(win: &AppWindow, storage: &Storage, message: String) {
    refresh_ui_list(win, storage);
    win.set_status_hint(message.into());
    win.set_undo_highlight(true);
    let weak = win.as_weak();
    slint::Timer::single_shot(Duration::from_secs(8), move || {
        if let Some(win) = weak.upgrade() { win.set_undo_highlight(false); }
    });
}

fn execute_soft_delete_one(win: &AppWindow, storage: &Storage, id: i64) {
    match storage.soft_delete(id) {
        Ok(true) => {
            let key = (storage.generation(), id);
            if let Ok(mut pending) = ocr_pending().lock() { pending.remove(&key); }
            if let Ok(mut errors) = ocr_errors_map().lock() { errors.remove(&key); }
            remove_thumb_cache(id); deletion_feedback(win, storage, "已移入删除缓冲".into()); },
        Ok(false) => {},
        Err(error) => win.set_status_hint(error.into()),
    }
}

fn bind_delete_callbacks(
    app: &AppWindow,
    storage: &Storage,
    settings: &Arc<Mutex<AppSettings>>,
    on_save_error: SettingsSaveErrorHandler,
) {
    let weak = app.as_weak(); let st = storage.clone(); let cfg = settings.clone();
    app.on_delete_item(move |id| {
        if !ui_item_ops_ready(&st) { return; }
        if let (Some(win), Ok(Some(item))) = (weak.upgrade(), st.get_by_id(id as i64)) {
            if item.is_sensitive || item.pinned || item.top_pinned || !item.note.trim().is_empty() || cfg.lock().map(|s| s.confirm_delete).unwrap_or(true) {
                win.set_confirm_kind("delete-one".into()); win.set_confirm_target_id(id);
                win.set_confirm_message(if item.pinned || item.top_pinned { "该记录已收藏或置顶，确认删除？" } else if !item.note.is_empty() { "该记录含备注，确认删除？" } else if item.is_sensitive { "该记录含敏感凭据，确认删除？" } else { "确认删除这条记录？" }.into());
            } else { execute_soft_delete_one(&win,&st,id as i64); }
        }
    });
    let weak = app.as_weak();
    app.on_delete_selected(move || {
        if let Some(win) = weak.upgrade() {
            if let Some(row) = win.get_items().row_data(win.get_selected_index().max(0) as usize) { win.invoke_delete_item(row.id); }
        }
    });
    let weak = app.as_weak(); let st = storage.clone();
    app.on_clear_unpinned(move || {
        if !ui_item_ops_ready(&st) { return; }
        if let Some(win) = weak.upgrade() {
            let count = st.count_unpinned_active();
            if count == 0 { win.set_status_hint("暂无可清空的未收藏记录".into()); return; }
            win.set_confirm_kind("clear-unpinned".into());
            win.set_confirm_message(format!("清空 {count} 条未收藏记录？可撤销").into());
        }
    });
    let weak = app.as_weak();
    app.on_confirm_cancel(move || { if let Some(win) = weak.upgrade() { win.set_confirm_kind("".into()); win.set_confirm_target_id(-1); } });
    let weak = app.as_weak(); let st = storage.clone();
    app.on_confirm_proceed(move || {
        if !ui_item_ops_ready(&st) { return; }
        if let Some(win) = weak.upgrade() {
            let kind = win.get_confirm_kind(); let id = win.get_confirm_target_id();
            win.set_confirm_kind("".into()); win.set_confirm_target_id(-1);
            match kind.as_str() {
                "delete-one" => execute_soft_delete_one(&win,&st,id as i64),
                "clear-unpinned" => match st.soft_clear_unpinned() {
                    Ok(count) => {
                        if let Ok(mut errors) = ocr_errors_map().lock() { errors.clear(); }
                        clear_thumb_cache(); deletion_feedback(&win,&st,format!("已清空 {count} 条记录（可撤销）")); },
                    Err(error) => win.set_status_hint(error.into()),
                },
                _ => {},
            }
        }
    });
    let weak = app.as_weak(); let st = storage.clone();
    app.on_undo_delete(move || {
        if !ui_item_ops_ready(&st) { return; }
        if let Some(win) = weak.upgrade() {
            match st.undo_last_delete() {
                Ok(count) => { refresh_ui_list(&win,&st); win.set_status_hint(if count > 0 { format!("✓ 已恢复 {count} 条记录") } else { "没有可撤销的删除记录".into() }.into()); },
                Err(error) => win.set_status_hint(error.into()),
            }
        }
    });
    let weak = app.as_weak(); let st = storage.clone(); let cfg = settings.clone();
    app.on_toggle_confirm_delete(move || {
        if let (Some(win), Ok(mut settings)) = (weak.upgrade(), cfg.lock()) {
            let mut next = settings.clone();
            next.confirm_delete = !next.confirm_delete;
            match st.save_settings(&next) {
                Ok(()) => {
                    *settings = next;
                    win.set_set_confirm_delete(settings.confirm_delete);
                }
                Err(error) => {
                    drop(settings);
                    on_save_error(error, None);
                }
            }
        }
    });
}

fn populate_preview(win:&AppWindow,st:&Storage,item:&ClipItem){
    win.invoke_focus_root();
    win.set_note_editing(false);
    win.set_preview_note(item.note.clone().into());
    win.set_preview_id(item.id as i32);
    win.set_preview_sensitive(item.is_sensitive);
    win.set_preview_kind(SharedString::from(item.kind.as_str()));
    win.set_preview_meta(SharedString::from(format_item_meta(item)));
    let (html,rtf)=st.get_rich_payload(item.id).unwrap_or_default();
    win.set_preview_source_mode(false);
    win.set_preview_rich_source(String::from_utf8_lossy(if !html.is_empty() {&html} else {&rtf}).as_ref().into());
    win.set_preview_body(if !html.is_empty() {content::format_html_readable(&html).into()} else {item.content.as_str().into()});
    let gen = st.generation();
    win.set_preview_ocr(SharedString::from(item.ocr_text.as_str()));
    let is_busy = ocr_pending()
        .lock()
        .ok()
        .is_some_and(|m| matches!(m.get(&(gen, item.id)), Some((_, true))));
    win.set_preview_ocr_busy(is_busy);
    let err_status = if is_busy {
        "正在使用当前引擎识别文字…".to_string()
    } else {
        ocr_errors_map()
            .lock()
            .ok()
            .and_then(|m| m.get(&(gen, item.id)).cloned())
            .unwrap_or_default()
    };
    win.set_preview_ocr_status(SharedString::from(err_status.as_str()));
    win.set_preview_has_image(false);
    win.set_preview_image(Image::default());
    if can_show_thumbnail(item) { queue_preview(win, st, item.id); }
    win.set_preview_open(true);
}
#[derive(Clone, Copy, Default)]
struct CardRect {
    card_x: f32, card_y: f32, card_width: f32, card_height: f32,
}

#[derive(Default)]
struct CardGeoCache {
    model_epoch: i32,
    generation: u64,
    rects: HashMap<i32, CardRect>,
    pending_scroll: Option<(i32, bool)>,
}

thread_local! {
    static GEOMETRY: Rc<RefCell<CardGeoCache>> = Rc::default();
}

fn reset_geometry(app: &AppWindow, generation: u64) {
    let epoch = GEOMETRY.with(|cache| {
        let mut cache = cache.borrow_mut();
        let model_epoch = cache.model_epoch.wrapping_add(1);
        *cache = CardGeoCache { generation, model_epoch, ..Default::default() };
        model_epoch
    });
    app.set_layout_epoch(epoch);
}

fn apply_geometry(app: &AppWindow, index: i32, menu: bool, rect: CardRect) {
    app.invoke_position_card(index, rect.card_x, rect.card_y, rect.card_width, rect.card_height, menu);
}

#[cfg(test)]
fn measured_card(index: i32) -> CardRect {
    GEOMETRY.with(|c| c.borrow().rects[&index])
}

fn bind_card_geometry(app: &AppWindow) {
    reset_geometry(app, UI_MODEL_GENERATION.with(|g| g.get()));
    let cache = GEOMETRY.with(Rc::clone);
    let weak = app.as_weak();
    app.on_request_card_position(move |index, menu| {
        let Some(app) = weak.upgrade() else { return };
        let mut c = cache.borrow_mut();
        if c.generation != UI_MODEL_GENERATION.with(|g| g.get()) { return; }
        c.pending_scroll = None;
        if let Some(rect) = c.rects.get(&index).copied() {
            drop(c);
            apply_geometry(&app, index, menu, rect);
        } else { c.pending_scroll = Some((index, menu)); }
    });
    let cache = GEOMETRY.with(Rc::clone);
    let weak = app.as_weak();
    app.on_card_geometry(move |index, x, y, width, height| {
        let Some(app) = weak.upgrade() else { return };
        let mut c = cache.borrow_mut();
        if c.generation != UI_MODEL_GENERATION.with(|g| g.get()) || c.model_epoch != app.get_layout_epoch()
            || index < 0 || index as usize >= app.get_items().row_count() || width <= 0.0 || height <= 0.0 { return; }
        let rect = CardRect { card_x:x, card_y:y, card_width:width, card_height:height };
        c.rects.insert(index, rect);
        if let Some((target, menu)) = c.pending_scroll {
            if index == target {
                c.pending_scroll = None;
                drop(c);
                apply_geometry(&app, index, menu, rect);
            }
        }
    });
}

fn bind_search(app: &AppWindow, storage: &Storage) {
    let timer = Rc::new(slint::Timer::default());
    let debounce = timer.clone();
    let weak = app.as_weak();
    app.on_search_changed(move |_| {
        if let Some(win) = weak.upgrade() {
            win.invoke_reset_private_state();
            win.set_search_pending(true);
            win.set_loaded_limit(80);
            win.set_selected_index(0);
            win.invoke_scroll_to_index(0);
            let weak = weak.clone();
            debounce.start(slint::TimerMode::SingleShot, Duration::from_millis(60), move || {
                if let Some(win) = weak.upgrade() {
                    if win.get_search_pending() { win.invoke_flush_pending_search(); }
                }
            });
        }
    });
    let weak = app.as_weak();
    let st = storage.clone();
    app.on_flush_pending_search(move || {
        timer.stop();
        if let Some(win) = weak.upgrade() { refresh_rows(&win, &st, Refresh::Rows); }
    });
    let weak = app.as_weak();
    app.on_filter_changed(move |_, _| {
        if let Some(win) = weak.upgrade() {
            win.invoke_reset_private_state();
            win.set_selected_index(0);
            win.invoke_scroll_to_index(0);
            win.invoke_flush_pending_search();
        }
    });
}

#[derive(Default)]
struct LaunchOptions<'a> {
    diagnose: bool,
    output: Option<&'a Path>,
    tag: Option<&'a str>,
    safe_mode: bool,
    wait: bool,
}

impl<'a> LaunchOptions<'a> {
    fn parse(args: &'a [String]) -> Result<Self, &'static str> {
        let mut options = Self::default();
        let mut args = args.iter().map(String::as_str);
        while let Some(arg) = args.next() {
            match arg {
                "--diagnose" => options.diagnose = true,
                "--diagnose-out" => {
                    let path = args.next().filter(|v| !v.is_empty() && !v.starts_with("--"))
                        .ok_or("--diagnose-out 缺少输出路径")?;
                    options.diagnose = true;
                    options.output = Some(Path::new(path));
                }
                "--instance-id" => {
                    let tag = args.next().ok_or("--instance-id 缺少标签")?;
                    if options.tag.is_some() || !(1..=24).contains(&tag.len()) || tag.starts_with("--")
                        || !tag.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')) {
                        return Err("实例标签必须为 1–24 个 ASCII 字母、数字、下划线或连字符");
                    }
                    options.tag = Some(tag);
                }
                "--safe-mode" => options.safe_mode = true,
                "--wait-prev" => options.wait = true,
                "--query" | "--size" | "--range" | "--category" | "--updated" | "--update-failed" => { args.next(); }
                _ => {}
            }
        }
        Ok(options)
    }
}

fn preopen_report() -> Result<String, String> {
    Ok(diagnostics::collect_preopen_diagnostics(
        &Storage::bootstrap_dir()?, &Storage::app_config_dir()?, Storage::portable_root().is_some(),
    ))
}

fn emit_cli_stdout(report: &str) {
    use std::io::Write;
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        extern "system" {
            fn AttachConsole(dwProcessId: u32) -> i32;
        }
        let handle = std::io::stdout().as_raw_handle();
        if handle.is_null() || handle as isize == -1 {
            unsafe {
                let _ = AttachConsole(u32::MAX);
            }
        }
    }
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{report}");
    let _ = out.flush();
}

fn write_diagnostics(path: &Path, report: &str) -> std::io::Result<()> {
    use std::io::Write;
    let name = path.file_name().ok_or(std::io::ErrorKind::InvalidInput)?.to_string_lossy();
    if matches!(name.to_ascii_lowercase().as_str(), "litepaste.db" | "litepaste.db-wal" | "litepaste.db-shm" | "litepaste.db-journal") {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    let tmp = path.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    let mut file = std::fs::File::create_new(&tmp)?;
    let result = file.write_all(report.as_bytes()).and_then(|_| file.sync_all());
    drop(file);
    let result = result.and_then(|_| std::fs::rename(&tmp, path));
    if result.is_err() { let _ = std::fs::remove_file(tmp); }
    result
}

fn health_report(storage: &Storage, safe_mode: bool) -> Result<(String, String), String> {
    let config = storage.paths.config_dir.as_deref().ok_or("缺少配置目录")?;
    let raw = diagnostics::collect_preopen_diagnostics(
        &storage.paths.bootstrap, config, Storage::portable_root().is_some(),
    );
    let mut report: serde_json::Value = serde_json::from_str(&raw).map_err(|_| "诊断数据格式错误")?;
    let count: u64 = report["event_counts"].as_object().into_iter()
        .flat_map(|counts| counts.values()).filter_map(serde_json::Value::as_u64).sum();
    let hooks = win_hooks::health_snapshot();
    let wake = win_hooks::parse_hotkey(&hooks.wake_hotkey)
        .map(|key| win_hooks::format_hotkey(key.key, key.modifiers)).unwrap_or_else(|_| "未注册".into());
    let mode = updater::detect_install_mode().label(report["portable"] == true);
    let listener = if !hooks.clipboard_listener { "不可用" }
        else if win_hooks::is_capture_paused() { "已暂停" } else { "正常" };
    let hook = if hooks.keyboard_hook { "正常" } else { "不可用" };
    let db = match report["quick_check"].as_str() {
        Some("ok") => "正常", Some("failed") => "异常", _ => "未验证",
    };
    let fts = match report["clips_fts_and_triggers"].as_bool() {
        Some(true) => "完整", Some(false) => "缺失", None => "未验证",
    };
    let asset = |key: &str| if report[key] == true { "就绪" } else { "缺失" };
    let root = if storage.is_degraded_fallback() { "临时保护模式" }
        else { report["data_root"].as_str().unwrap_or("未知") };
    let session = if safe_mode { "安全模式" } else { "标准模式" };
    let arch = std::env::consts::ARCH;
    let summary = format!("{mode} · Windows {arch} · {session}\n\
        剪贴板监听 {listener}　键盘钩子 {hook}\n\
        唤醒键 {wake}　近期异常 {count} 条\n\
        存储 {root}\n\
        SQLite {db}　全文索引 {fts}\n\
        离线 OCR　运行库{} · 模型{}", asset("onnxruntime"), asset("ppocr_v5_mobile"));
    report["environment"] = serde_json::json!({
        "summary": summary, "host": hooks.host_alive, "tray": hooks.tray_icon,
        "storage_warning": storage.startup_warning().is_some(), "recent_events": count,
    });
    Ok((summary, report.to_string()))
}

fn open_document(notices: bool) -> Result<(), String> {
    let name = if notices { "THIRD-PARTY-NOTICES.txt" } else { "PRIVACY.md" };
    let exe = std::env::current_exe().map_err(|_| "无法定位程序目录")?;
    let dir = exe.parent().ok_or("无法定位程序目录")?;
    let repo = dir.ancestors().find(|p| p.file_name().is_some_and(|name| name == "target"))
        .and_then(Path::parent).filter(|p| p.join("Cargo.toml").is_file() && p.join("ui/app.slint").is_file());
    for base in std::iter::once(dir).chain(repo) {
        let path = base.join("docs").join(name);
        if path.is_file() {
            let file = windows::core::HSTRING::from(path.as_os_str());
            let result = unsafe { windows::Win32::UI::Shell::ShellExecuteW(None, windows::core::w!("open"),
                &file, None, None, windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL) };
            if result.0 as isize > 32 { return Ok(()); }
        }
    }
    clipboard::open_url_or_mailto(&format!("https://github.com/s3qazx/LitePaste/blob/master/docs/{name}"), false)
}

fn with_file_dialog<T>(win: &AppWindow, vis: &AtomicBool, last_show: &AtomicI64,
    cfg: &Mutex<AppSettings>, choose: impl FnOnce() -> T) -> T {
    vis.store(false, Ordering::Relaxed);
    win_hooks::set_panel_visible(false);
    let _ = win.hide();
    let selected = choose();
    last_show.store(Local::now().timestamp_millis(), Ordering::Relaxed);
    let _ = win.show();
    vis.store(true, Ordering::Relaxed);
    win_hooks::set_panel_visible(true);
    let show_tb = cfg.lock().map(|s| s.show_taskbar_icon).unwrap_or(false);
    win_hooks::style_and_focus_ui_window(show_tb, true);
    selected
}

fn bind_diagnostics(app: &AppWindow, storage: &Storage, safe_mode: bool) {
    app.on_feedback_level(|text| feedback_level(&text));
    let weak = app.as_weak();
    app.on_open_document(move |notices| {
        if let (Err(e), Some(win)) = (open_document(notices), weak.upgrade()) {
            win.set_status_hint(format!("打开文档失败：{e}").into());
        }
    });
    let weak = app.as_weak();
    let st = storage.clone();
    app.on_refresh_diagnostics(move |copy| {
        let Some(win) = weak.upgrade() else { return };
        if copy { win.set_diag_copy_requested(true); }
        if win.get_diag_busy() { return; }
        win.set_diag_busy(true);
        let weak = weak.clone();
        let st = st.clone();
        std::thread::spawn(move || {
            let result = health_report(&st, safe_mode);
            let _ = slint::invoke_from_event_loop(move || {
                let Some(win) = weak.upgrade() else { return };
                win.set_diag_busy(false);
                let copy = win.get_diag_copy_requested();
                win.set_diag_copy_requested(false);
                match result {
                    Ok((summary, report)) => {
                        win.set_diag_summary(summary.into());
                        if copy {
                            let message = match clipboard::write_text_to_clipboard(&report) {
                                Ok(_) => "✓ 已复制脱敏诊断报告（不含任何剪贴板正文与隐私路径）".into(),
                                Err(e) => format!("复制诊断失败：{e}"),
                            };
                            win.set_status_hint(message.into());
                        }
                    }
                    Err(e) => win.set_status_hint(format!("诊断失败：{e}").into()),
                }
            });
        });
    });
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // 0. 外置离线 OCR Worker 与便携更新器模式：在单实例与 UI 初始化前拦截，保证零窗口与零句柄污染
    let cli_args: Vec<String> = std::env::args().collect();
    if cli_args.get(1).map(String::as_str) == Some("--ocr-worker") {
        return ocr::worker::run_stdio_worker();
    }
    if cli_args.get(1).map(String::as_str) == Some("--apply-update") {
        return updater::run_apply_update_cli(&cli_args);
    }

    let options = LaunchOptions::parse(&cli_args[1..])?;
    if options.diagnose {
        let report = preopen_report()?;
        if let Some(path) = options.output { write_diagnostics(path, &report)?; }
        emit_cli_stdout(&report);
        return Ok(());
    }
    let safe_mode = options.safe_mode;

    // 1. 单实例保护：若已有实例在后台运行，直接唤醒已有窗口并退出
    let Some(_instance_guard) = win_hooks::acquire_single_instance(options.tag, options.wait) else {
        return Ok(());
    };
    // 清理上次更新遗留的临时目录；若刚由更新器拉起，1.5s 后再顺手回收刚退出的 updater 自身目录
    updater::cleanup_stale_update_temp_dirs();
    if cli_args.iter().any(|a| a == "--updated" || a == "--update-failed") {
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(1500));
            updater::cleanup_stale_update_temp_dirs();
        });
    }

    unsafe {
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    diagnostics::install_panic_hook(app_config_dir_or_fallback());
    let storage = Storage::open().map_err(|e| format!("初始化存储失败: {e}"))?;
    let ocr_config_dir = app_config_dir_or_fallback();
    if let Some(origin) = storage.legacy_vision_origin() {
        let _ = secrets::bind_legacy_key(&ocr_config_dir, &origin);
    }
    let mut initial_settings = storage.load_settings();
    if !safe_mode && options.tag.is_none() && initial_settings.run_as_admin && !win_hooks::is_current_process_elevated() && !std::env::args().any(|a|a=="--no-elevate")
        && win_hooks::restart_as_admin().is_ok() { return Ok(()); }
    let (cursor_x, cursor_y) = win_hooks::cursor_position();
    storage.migrate_window_dip(&mut initial_settings, win_hooks::monitor_work_area(cursor_x, cursor_y).1)?;
    let settings = Arc::new(Mutex::new(initial_settings.clone()));
    let blur_auto_hide = Arc::new(AtomicBool::new(initial_settings.blur_auto_hide));

    slint::BackendSelector::new()
        .with_winit_window_attributes_hook(|attributes| attributes.with_active(false))
        .select()?;
    let app = AppWindow::new()?;
    app.global::<Motion>().set_reduced(win_hooks::is_reduced_motion_enabled());
    bind_diagnostics(&app, &storage, safe_mode);
    if let Some(warn) = storage.startup_warning() {
        app.set_startup_warning(warn.as_str().into());
        app.set_status_hint(warn.into());
    }
    if safe_mode {
        win_hooks::set_capture_paused(true);
        app.set_capture_paused(true);
        app.set_safe_message(SAFE_MESSAGE.into());
    } else if storage.is_degraded_fallback() {
        win_hooks::set_capture_paused(true);
        app.set_capture_paused(true);
        app.set_safe_message("自定义数据目录不可达，已进入临时只读保护模式（自动采集与后台 OCR 已暂停），请恢复磁盘或重新指定存储目录".into());
    } else if storage.is_policy_untrusted() {
        win_hooks::set_capture_paused(true);
        app.set_capture_paused(true);
        app.set_safe_message(
            storage
                .startup_warning()
                .unwrap_or_else(|| "本机安全配置校验异常，已进入严格隐私保护模式并暂停自动采集".into())
                .into(),
        );
    }
    app.on_activate_search(win_hooks::focus_search_window);
    {
        let weak = app.as_weak();
        let cfg = settings.clone();
        app.on_restore_panel_focus_mode(move || {
            if let Some(win) = weak.upgrade() {
                let (focus_search, show_tb) = cfg.lock().map(|s| (s.default_focus_search, s.show_taskbar_icon)).unwrap_or((true, false));
                if focus_search { win.invoke_focus_search(); }
                else {
                    win.invoke_focus_root();
                    win_hooks::style_and_focus_ui_window(show_tb, false);
                    let target = win_hooks::last_external_hwnd();
                    if target != 0 { win_hooks::activate_window(windows::Win32::Foundation::HWND(target as *mut _)); }
                }
            }
        });
    }
    bind_card_geometry(&app);
    bind_shortcut_resolver(&app, settings.clone());
    app.set_app_icon(build_slint_app_icon());
    sync_data_dir_to_ui(&app, &storage);
    sync_settings_to_ui(&app, &initial_settings);
    let app_weak = app.as_weak();

    let prev_hwnd = Arc::new(AtomicIsize::new(0));
    let is_visible = Arc::new(AtomicBool::new(false));
    {let weak=app_weak.clone();let st=storage.clone();let visible=is_visible.clone();
        storage.spawn_phase_b_worker(move |generation,pairs|{let weak=weak.clone();let st=st.clone();let visible=visible.clone();
            let _=slint::invoke_from_event_loop(move ||{if st.generation()!=generation{return;}
                for &(loser,winner) in &pairs {remove_thumb_cache(loser);remove_thumb_cache(winner);}
                if let Some(win)=weak.upgrade(){let winner_for=|id:i64|pairs.iter().find(|&&(loser,winner)|loser==id || winner==id).map(|pair|pair.1);
                    if visible.load(Ordering::Relaxed){let selected=win.get_items().row_data(win.get_selected_index() as usize).map(|card|winner_for(card.id as i64).unwrap_or(card.id as i64));
                        refresh_ui_list(&win,&st);let model=win.get_items();if let Some(index)=(0..model.row_count()).find(|&i|model.row_data(i).is_some_and(|card|Some(card.id as i64)==selected)){win.set_selected_index(index as i32);}}
                    if win.get_preview_open(){if let Some(id)=winner_for(win.get_preview_id() as i64){if let Ok(Some(item))=st.get_by_id(id){populate_preview(&win,&st,&item);}}}
                }
            });
        });
    }
    start_thumbnail_worker(storage.clone(), app_weak.clone(), is_visible.clone());
    let pin_window = Arc::new(AtomicBool::new(false));
    let last_show_ms = Arc::new(AtomicI64::new(Local::now().timestamp_millis()));

    // 2. 启动三引擎 OCR 后台调度线程（外置离线 Worker 空闲 30s 自动退出，识别完回写 SQLite 并联动凭据扫描）
    let ocr_storage = storage.clone();
    let ocr_cfg_state = settings.clone();
    let ocr_weak = app_weak.clone();
    let ocr_vis = is_visible.clone();
    let current = storage.clone();
    let ocr_tx = ocr::spawn_ocr_supervisor(
        ocr::OcrConfig::from_settings(&initial_settings, ocr_config_dir.clone()),
        move |generation,id,req| current.generation() == generation &&
            ocr_pending().lock().is_ok_and(|p| p.get(&(generation,id)).is_some_and(|v| v.0 == req)),
        move |event| match event {
            ocr::OcrEvent::ClipSkipped { generation, clip_id, request_id } => {
                if finish_ocr(&ocr_storage, generation, clip_id, request_id) {
                    let (st, ui) = (ocr_storage.clone(), ocr_weak.clone());
                    let _ = slint::invoke_from_event_loop(move || {
                        if st.generation() == generation && ocr_pending().lock().is_ok_and(|m| !m.contains_key(&(generation, clip_id))) {
                            if let Some(win) = ui.upgrade() { update_card(&win, clip_id, |row| row.ocr_busy = false); }
                        }
                    });
                }
            }
            ocr::OcrEvent::ClipSucceeded {
                clip_id,
                generation,
                text,
                engine_label,
                manual,
                request_id,
            } => {
                let policy = ocr_cfg_state.lock().map(|s| s.secret_policy.clone()).unwrap_or_else(|_| "skip".into());
                let valid = {
                    let Ok(pending) = ocr_pending().lock() else { return };
                    pending.get(&(generation, clip_id)) == Some(&(request_id, manual))
                };
                if !valid { return; }
                if ocr_storage.generation() != generation {
                    finish_ocr(&ocr_storage, generation, clip_id, request_id);
                    return;
                }
                let mut text = text;
                let sensitive = policy != "off" && secrets::contains_secret(&text);
                // 校验通过后立即释放 ocr_pending，避免 store_ocr_result 阻塞 UI 读取；保留令牌直至 finish_ocr。
                let write_res = ocr_storage.store_ocr_result_classified(clip_id, &mut text, generation, &policy, manual, sensitive);
                let withheld = policy == "skip" && sensitive;
                if withheld { zeroize::Zeroize::zeroize(&mut text); }
                if ocr_vis.load(Ordering::Relaxed) || manual || sensitive || !matches!(write_res, Ok(false)) {
                    let st = ocr_storage.clone();
                    let weak = ocr_weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if !finish_ocr(&st, generation, clip_id, request_id) { return; }
                        if write_res.is_ok() {
                            if let Ok(mut errs) = ocr_errors_map().lock() {
                                errs.remove(&(generation, clip_id));
                            }
                        }
                        if let Some(win) = weak.upgrade() {
                            if sensitive { remove_thumb_cache(clip_id); }
                            if withheld { notify_skip(&win); }
                            if !win.window().is_visible() {
                                if let Err(ref e) = write_res {
                                    if st.get_by_id(clip_id).ok().flatten().is_some() {
                                        record_ocr_error(generation, clip_id, format!("保存结果失败：{e}"));
                                    }
                                }
                                return;
                            }
                            match write_res {
                                Ok(true) => {
                                    remove_thumb_cache(clip_id);
                                    if win.get_preview_open() && win.get_preview_id() == clip_id as i32 {
                                        win.invoke_close_subview();
                                    }
                                    refresh_ui_list(&win, &st);
                                }
                                Ok(false) => {
                                    refresh_rows(&win, &st, Refresh::Rows);
                                    if win.get_preview_open()
                                        && win.get_preview_id() == clip_id as i32
                                    {
                                        let Ok(Some(updated)) = st.get_by_id(clip_id) else {
                                            win.invoke_close_subview();
                                            return;
                                        };
                                        if st.generation() != generation { return; }
                                        win.set_preview_sensitive(updated.is_sensitive);
                                        win.set_preview_ocr(SharedString::from(text.as_str()));
                                        win.set_preview_ocr_busy(false);
                                        let status = if withheld { "敏感识别文字未保存".to_string() } else if text.is_empty() {
                                            format!("未检出文字（{engine_label}）")
                                        } else {
                                            format!("已识别（{engine_label}）")
                                        };
                                        win.set_preview_ocr_status(status.as_str().into());
                                        if manual {
                                            win.set_status_hint(status.into());
                                        }
                                    } else if manual && !withheld {
                                        win.set_status_hint(
                                            format!("已重新识别（{engine_label}）").into(),
                                        );
                                    }
                                }
                                Err(e) => {
                                    update_card(&win, clip_id, |row| { row.ocr_busy = false; row.ocr_failed = true; });
                                    // 若因敏感原图被占用转入墓碑队列（get_by_id 已不可见），同步刷新列表并关闭预览
                                    if st.get_by_id(clip_id).ok().flatten().is_none() {
                                        remove_thumb_cache(clip_id);
                                        if win.get_preview_open() && win.get_preview_id() == clip_id as i32 {
                                            win.invoke_close_subview();
                                        }
                                        refresh_ui_list(&win, &st);
                                    } else {
                                        record_ocr_error(generation, clip_id, format!("保存结果失败：{e}"));
                                        if win.get_preview_open() && win.get_preview_id() == clip_id as i32 {
                                            win.set_preview_ocr_busy(false);
                                            win.set_preview_ocr_status(format!("保存结果失败：{e}").into());
                                        }
                                    }
                                    if manual {
                                        win.set_status_hint(format!("保存识别结果失败：{e}").into());
                                    }
                                }
                            }
                        }
                    });
                } else {
                    if let Ok(mut errs) = ocr_errors_map().lock() {
                        errs.remove(&(generation, clip_id));
                    }
                    finish_ocr(&ocr_storage, generation, clip_id, request_id);
                }
            }
            ocr::OcrEvent::ClipFailed {
                clip_id,
                generation,
                error,
                manual,
                request_id,
            } => {
                let st = ocr_storage.clone();
                let weak = ocr_weak.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if !finish_ocr(&st, generation, clip_id, request_id) { return; }
                    let msg = format!("识别失败：{error}");
                    record_ocr_error(generation, clip_id, msg.clone());
                    if let Some(win) = weak.upgrade() {
                        update_card(&win, clip_id, |row| { row.ocr_busy = false; row.ocr_failed = true; });
                        if win.get_preview_open() && win.get_preview_id() == clip_id as i32 {
                            win.set_preview_ocr_busy(false);
                            win.set_preview_ocr_status(msg.as_str().into());
                        }
                        if manual { win.set_status_hint(msg.into()); }
                    }
                });
            }
            ocr::OcrEvent::SelfTestFinished { summary } => {
                let weak = ocr_weak.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(win) = weak.upgrade() {
                        win.set_ocr_test_busy(false);
                        win.set_ocr_test_status(summary.as_str().into());
                        win.set_status_hint(summary.into());
                    }
                });
            }
        },
    );

    // 初次查询推迟到面板实际显示，避免静默启动构建图片模型。

    // 4. 点击关闭按钮时隐藏至托盘并释放缓存
    {
        let vis = is_visible.clone();
        let weak = app_weak.clone();
        let st = storage.clone();
        let cfg = settings.clone();
        app.window().on_close_requested(move || {
            if let Some(win) = weak.upgrade() {
                hide_and_trim(&win, &st, &cfg, &vis);
            }
            CloseRequestResponse::HideWindow
        });
    }

    bind_search(&app, &storage);
    {
        let st = storage.clone();
        let weak = app_weak.clone();
        app.on_load_more(move || {
            if let Some(win) = weak.upgrade() {
                if win.get_items().row_count() < win.get_total_count().max(0) as usize {
                    win.set_loaded_limit(win.get_loaded_limit().saturating_add(80));
                    refresh_rows(&win, &st, Refresh::Append);
                }
            }
        });
    }

    // 6. 键盘上下选择 + 自动滚动跟随
    {
        let weak = app_weak.clone();
        app.on_move_selection(move |delta| {
            if let Some(win) = weak.upgrade() {
                let len = win.get_items().row_count() as i32;
                if len > 0 {
                    let next = (win.get_selected_index() + delta).clamp(0, len - 1);
                    win.set_selected_index(next);
                    win.invoke_scroll_to_index(next);
                }
            }
        });
    }

    // 7. 隐藏窗口 / 钉住窗口 / 无边框拖拽 / 打开设置 / 打开数据目录
    {
        let weak = app_weak.clone();
        let vis = is_visible.clone();
        let st = storage.clone();
        let cfg = settings.clone();
        app.on_hide_requested(move || {
            if let Some(win) = weak.upgrade() {
                hide_and_trim(&win, &st, &cfg, &vis);
            }
        });
    }
    {
        let weak = app_weak.clone();
        let pinned = pin_window.clone();
        app.on_toggle_pin_window(move || {
            let next = !pinned.load(Ordering::SeqCst);
            pinned.store(next, Ordering::SeqCst);
            if let Some(win) = weak.upgrade() {
                win.set_pin_window(next);
                win.set_status_hint(SharedString::from(if next {
                    "窗口已钉住（点击外部不会自动隐藏）"
                } else {
                    DEFAULT_STATUS_HINT
                }));
            }
        });
    }
    app.on_drag_start(move || {
        win_hooks::start_window_drag();
    });
    app.on_drag_move(move || {
        win_hooks::update_window_drag();
    });
    {
        let st = storage.clone();
        let cfg = settings.clone();
        app.on_drag_end(move || {
            win_hooks::end_window_drag();
            persist_window_geometry(&st, &cfg);
        });
    }
    app.on_resize_start(move |dir| {
        win_hooks::start_window_resize(dir);
    });
    {
        let weak = app_weak.clone();
        app.on_resize_move(move || {
            let sf = weak
                .upgrade()
                .map(|w| w.window().scale_factor().max(1.0))
                .unwrap_or(1.0);
            let min_w = (360.0 * sf) as i32;
            let min_h = (440.0 * sf) as i32;
            win_hooks::update_window_resize(min_w, min_h);
        });
    }
    {
        let st = storage.clone();
        let cfg = settings.clone();
        app.on_resize_end(move || {
            win_hooks::end_window_resize();
            persist_window_geometry(&st, &cfg);
        });
    }
    {
        let weak = app_weak.clone();
        let cfg = settings.clone();
        let st_dir = storage.clone();
        app.on_open_settings(move || {
            if let Some(win) = weak.upgrade() {
                let next = !win.get_settings_open();
                if next {
                    win_hooks::focus_search_window();
                    sync_data_dir_to_ui(&win, &st_dir);
                    if let Ok(s) = cfg.lock() {
                        sync_settings_to_ui(&win, &s);
                    }
                }
                if next {
                    win.invoke_reset_private_state();
                    win.invoke_clear_preview_buffers();
                    win.set_settings_open(true);
                    if win.get_settings_tab() == "about" { win.invoke_refresh_diagnostics(false); }
                    win.invoke_focus_root();
                }
                else { win.invoke_close_subview(); }
            }
        });
    }
    {
        let weak = app_weak.clone();
        let cfg = settings.clone();
        app.on_open_shortcuts(move || {
            win_hooks::focus_search_window();
            if let Some(win) = weak.upgrade() {
                if let Ok(s) = cfg.lock() {
                    sync_settings_to_ui(&win, &s);
                }
                win.invoke_reset_private_state();
                win.invoke_clear_preview_buffers();
                win.set_settings_tab(SharedString::from("shortcut"));
                win.invoke_focus_root();
                win.set_settings_open(true);
            }
        });
    }
    {
        let st = storage.clone();
        app.on_open_data_dir(move || {
            let _ = std::process::Command::new("explorer.exe")
                .arg(st.data_dir())
                .spawn();
        });
    }

    // 8. 保存失败时先释放设置锁，再按本机策略状态同步运行时和界面。
    let on_save_error: SettingsSaveErrorHandler = {
        let st = storage.clone();
        let cfg = settings.clone();
        let weak = app_weak.clone();
        let blur = blur_auto_hide.clone();
        let ocr_ctrl = ocr_tx.clone();
        let cfg_dir = ocr_config_dir.clone();
        Rc::new(move |mut e, rollback_hotkeys| {
            if st.is_policy_untrusted() {
                // SQLite 可能已提交，以重新加载的严格配置为准，不能回滚到旧热键。
                win_hooks::set_capture_paused(true);
                win_hooks::set_recording_hotkey(false);
                let enforced = st.load_settings();
                if let Ok(mut current) = cfg.lock() {
                    *current = enforced.clone();
                }
                blur.store(enforced.blur_auto_hide, Ordering::Relaxed);
                ocr_ctrl.update_config(ocr::OcrConfig::from_settings(&enforced, cfg_dir.clone()));
                let _ = win_hooks::apply_global_hotkeys_best_effort(
                    &enforced.wake_hotkey,
                    &enforced.settings_hotkey,
                    &enforced.pause_hotkey,
                );
                if let Some(win) = weak.upgrade() {
                    win.set_recording_hotkey("".into());
                    win.set_capture_paused(true);
                    win.set_safe_message(
                        "本机安全配置校验异常，已进入严格隐私保护模式并暂停自动采集".into(),
                    );
                    sync_settings_to_ui(&win, &enforced);
                    win.set_status_hint(e.into());
                }
                return;
            }
            if let Some(old) = rollback_hotkeys {
                if let Err(rb_err) = win_hooks::apply_global_hotkeys_best_effort(
                    &old.wake_hotkey,
                    &old.settings_hotkey,
                    &old.pause_hotkey,
                ) {
                    e = format!("{e}；且回滚旧全局热键失败：{rb_err}");
                }
            }
            if let Some(win) = weak.upgrade() {
                if let Ok(current) = cfg.lock().map(|s| s.clone()) {
                    sync_settings_to_ui(&win, &current);
                }
                win.set_status_hint(e.into());
            }
        })
    };
    {
        let st = storage.clone();
        let cfg = settings.clone();
        let weak = app_weak.clone();
        let on_save_error = on_save_error.clone();
        app.on_change_theme_mode(move |mode| {
            if let Ok(mut s) = cfg.lock() {
                let mut next = s.clone();
                next.theme_mode = mode.to_string();
                match st.save_settings(&next) {
                    Ok(()) => {
                        let is_dark = if mode == "system" { win_hooks::is_system_dark_mode() } else { mode != "light" };
                        *s = next;
                        if let Some(win) = weak.upgrade() {
                            win.set_set_theme_mode(SharedString::from(s.theme_mode.as_str()));
                            win.invoke_apply_theme(is_dark);
                        }
                    }
                    Err(e) => {
                        drop(s);
                        on_save_error(e, None);
                    }
                }
            }
        });
    }
    {
        let weak = app_weak.clone();
        app.on_toggle_autostart(move || {
            if let Ok(enabled) = win_hooks::toggle_autostart() {
                if let Some(win) = weak.upgrade() {
                    win.set_set_autostart(enabled);
                    win.set_status_hint(SharedString::from(if enabled {
                        "✓ 已开启开机静默自启 (--hidden)"
                    } else {
                        "已关闭开机自启"
                    }));
                }
            }
        });
    }
    {
        let st = storage.clone();
        let cfg = settings.clone();
        let weak = app_weak.clone();
        let blur_hide = blur_auto_hide.clone();
        let on_save_error = on_save_error.clone();
        app.on_toggle_blur_hide(move || {
            if let Ok(mut s) = cfg.lock() {
                let mut next = s.clone();
                next.blur_auto_hide = !next.blur_auto_hide;
                match st.save_settings(&next) {
                    Ok(()) => {
                        *s = next;
                        blur_hide.store(s.blur_auto_hide, Ordering::Relaxed);
                        if let Some(win) = weak.upgrade() {
                            win.set_set_blur_hide(s.blur_auto_hide);
                        }
                    }
                    Err(e) => {
                        drop(s);
                        on_save_error(e, None);
                    }
                }
            }
        });
    }
    {
        let st = storage.clone();
        let cfg = settings.clone();
        let weak = app_weak.clone();
        let on_save_error = on_save_error.clone();
        app.on_toggle_show_taskbar(move || {
            if let Ok(mut s) = cfg.lock() {
                let mut next = s.clone();
                next.show_taskbar_icon = !next.show_taskbar_icon;
                match st.save_settings(&next) {
                    Ok(()) => {
                        *s = next;
                        let show_tb = s.show_taskbar_icon;
                        if let Some(win) = weak.upgrade() {
                            win.set_set_show_taskbar(show_tb);
                        }
                        win_hooks::style_and_focus_ui_window(show_tb, true);
                    }
                    Err(e) => {
                        drop(s);
                        on_save_error(e, None);
                    }
                }
            }
        });
    }
    {
        let st = storage.clone();
        let cfg = settings.clone();
        let weak = app_weak.clone();
        let on_save_error = on_save_error.clone();
        app.on_change_window_position(move |pos| {
            if let Ok(mut s) = cfg.lock() {
                let mut next = s.clone();
                next.window_position = pos.to_string();
                match st.save_settings(&next) {
                    Ok(()) => {
                        *s = next;
                        if let Some(win) = weak.upgrade() {
                            win.set_set_window_position(pos);
                        }
                    }
                    Err(e) => {
                        drop(s);
                        on_save_error(e, None);
                    }
                }
            }
        });
    }
    {
        let st = storage.clone();
        let cfg = settings.clone();
        let weak = app_weak.clone();
        let on_save_error = on_save_error.clone();
        app.on_toggle_default_focus_search(move || {
            if let Ok(mut s) = cfg.lock() {
                let mut next = s.clone();
                next.default_focus_search = !next.default_focus_search;
                match st.save_settings(&next) {
                    Ok(()) => {
                        *s = next;
                        if let Some(win) = weak.upgrade() {
                            win.set_set_default_focus_search(s.default_focus_search);
                        }
                    }
                    Err(e) => {
                        drop(s);
                        on_save_error(e, None);
                    }
                }
            }
        });
    }
    {
        let st = storage.clone();
        let cfg = settings.clone();
        let weak = app_weak.clone();
        let on_save_error = on_save_error.clone();
        app.on_toggle_auto_clear_search(move || {
            if let Ok(mut s) = cfg.lock() {
                let mut next = s.clone();
                next.auto_clear_search = !next.auto_clear_search;
                match st.save_settings(&next) {
                    Ok(()) => {
                        *s = next;
                        if let Some(win) = weak.upgrade() {
                            win.set_set_auto_clear_search(s.auto_clear_search);
                        }
                    }
                    Err(e) => {
                        drop(s);
                        on_save_error(e, None);
                    }
                }
            }
        });
    }
    {
        let st = storage.clone();
        let cfg = settings.clone();
        let weak = app_weak.clone();
        let on_save_error = on_save_error.clone();
        app.on_toggle_back_top(move || {
            if let Ok(mut s) = cfg.lock() {
                let mut next = s.clone();
                next.back_top_on_show = !next.back_top_on_show;
                match st.save_settings(&next) {
                    Ok(()) => {
                        *s = next;
                        if let Some(win) = weak.upgrade() {
                            win.set_set_back_top(s.back_top_on_show);
                        }
                    }
                    Err(e) => {
                        drop(s);
                        on_save_error(e, None);
                    }
                }
            }
        });
    }
    {
        let st = storage.clone();
        let cfg = settings.clone();
        let weak = app_weak.clone();
        let on_save_error = on_save_error.clone();
        app.on_toggle_show_all(move || {
            if let Ok(mut s) = cfg.lock() {
                let mut next = s.clone();
                next.show_all_on_show = !next.show_all_on_show;
                match st.save_settings(&next) {
                    Ok(()) => {
                        *s = next;
                        if let Some(win) = weak.upgrade() {
                            win.set_set_show_all(s.show_all_on_show);
                        }
                    }
                    Err(e) => {
                        drop(s);
                        on_save_error(e, None);
                    }
                }
            }
        });
    }
    {
        let st = storage.clone();
        let cfg = settings.clone();
        let weak = app_weak.clone();
        let on_save_error = on_save_error.clone();
        app.on_change_auto_paste(move |mode| {
            if let Ok(mut s) = cfg.lock() {
                let mut next = s.clone();
                next.auto_paste = mode.to_string();
                match st.save_settings(&next) {
                    Ok(()) => {
                        *s = next;
                        if let Some(win) = weak.upgrade() {
                            win.set_set_auto_paste(mode);
                        }
                    }
                    Err(e) => {
                        drop(s);
                        on_save_error(e, None);
                    }
                }
            }
        });
    }
    {
        let st = storage.clone();
        let cfg = settings.clone();
        let weak = app_weak.clone();
        let ocr_ctrl = ocr_tx.clone();
        let cfg_dir = ocr_config_dir.clone();
        let on_save_error = on_save_error.clone();
        app.on_toggle_enable_ocr(move || {
            if let Ok(mut s) = cfg.lock() {
                let mut next = s.clone();
                next.enable_ocr = !next.enable_ocr;
                match st.save_settings(&next) {
                    Ok(()) => {
                        *s = next;
                        ocr_ctrl.update_config(ocr::OcrConfig::from_settings(&s, cfg_dir.clone()));
                        if let Some(win) = weak.upgrade() {
                            win.set_set_enable_ocr(s.enable_ocr);
                        }
                    }
                    Err(e) => {
                        drop(s);
                        on_save_error(e, None);
                    }
                }
            }
        });
    }
    // 自定义 OCR 引擎配置、DPAPI 密钥存取、自检与预览页重识回调
    {
        let st = storage.clone();
        let cfg = settings.clone();
        let weak = app_weak.clone();
        let ocr_ctrl = ocr_tx.clone();
        let cfg_dir = ocr_config_dir.clone();
        let on_save_error = on_save_error.clone();
        app.on_change_ocr_backend(move |backend| {
            let next_backend = match backend.as_str() {
                "win_native" | "openai_vision" => backend.to_string(),
                _ => "local_onnx".to_string(),
            };
            if let Ok(mut s) = cfg.lock() {
                let mut next = s.clone();
                next.ocr_backend = next_backend.clone();
                match st.save_settings(&next) {
                    Ok(()) => {
                        *s = next;
                        ocr_ctrl.update_config(ocr::OcrConfig::from_settings(&s, cfg_dir.clone()));
                        if let Some(win) = weak.upgrade() {
                            win.set_set_ocr_backend(next_backend.into());
                            win.set_ocr_test_status("".into());
                        }
                    }
                    Err(e) => {
                        drop(s);
                        on_save_error(e, None);
                    }
                }
            }
        });
    }
    {
        let st = storage.clone();
        let cfg = settings.clone();
        let weak = app_weak.clone();
        let vis = is_visible.clone();
        let last_show = last_show_ms.clone();
        let ocr_ctrl = ocr_tx.clone();
        let cfg_dir = ocr_config_dir.clone();
        let on_save_error = on_save_error.clone();
        app.on_pick_ocr_model_dir(move || {
            let Some(win) = weak.upgrade() else { return; };
            if win_hooks::is_maintenance_paused() || win.get_backup_busy() {
                win.set_status_hint("正在执行数据迁移或备份维护，请稍候再修改设置".into());
                return;
            }
            let gen_before = st.generation();
            let picked = with_file_dialog(&win, &vis, &last_show, &cfg, clipboard::choose_ocr_model_directory);
            if win_hooks::is_maintenance_paused() || st.generation() != gen_before {
                win.set_status_hint("数据目录已发生切换，请重新选择模型目录".into());
                return;
            }
            match picked {
                Ok(Some(path)) => match ocr::model_dir::resolve_model_dir(&path) {
                    Ok(_) => {
                        let text = path.to_string_lossy().to_string();
                        if let Ok(mut s) = cfg.lock() {
                            let mut next = s.clone();
                            next.ocr_model_dir = text.clone();
                            if let Err(e) = st.save_settings(&next) {
                                drop(s);
                                on_save_error(e, None);
                                return;
                            }
                            *s = next;
                            ocr_ctrl.update_config(ocr::OcrConfig::from_settings(&s, cfg_dir.clone()));
                        }
                        win.set_set_ocr_model_dir(text.into());
                        win.set_ocr_test_status("".into());
                        win.set_status_hint("已切换自定义 ONNX 模型目录".into());
                    }
                    Err(e) => {
                        win.set_ocr_test_status(format!("校验失败：{e}").into());
                        win.set_status_hint(e.into());
                    }
                },
                Ok(None) => {}
                Err(e) => win.set_status_hint(e.into()),
            }
        });
    }
    {
        let st = storage.clone();
        let cfg = settings.clone();
        let weak = app_weak.clone();
        let ocr_ctrl = ocr_tx.clone();
        let cfg_dir = ocr_config_dir.clone();
        let on_save_error = on_save_error.clone();
        app.on_reset_ocr_model_dir(move || {
            if win_hooks::is_maintenance_paused() {
                if let Some(win) = weak.upgrade() {
                    win.set_status_hint("正在执行数据迁移或备份维护，请稍候再修改设置".into());
                }
                return;
            }
            if let Ok(mut s) = cfg.lock() {
                let mut next = s.clone();
                next.ocr_model_dir.clear();
                if let Err(e) = st.save_settings(&next) {
                    drop(s);
                    on_save_error(e, None);
                    return;
                }
                *s = next;
                ocr_ctrl.update_config(ocr::OcrConfig::from_settings(&s, cfg_dir.clone()));
            }
            if let Some(win) = weak.upgrade() {
                win.set_set_ocr_model_dir("".into());
                win.set_ocr_test_status("".into());
                win.set_status_hint("✓ 已恢复随包默认 PP-OCRv5 模型目录".into());
            }
        });
    }
    {
        let st = storage.clone();
        let cfg = settings.clone();
        let weak = app_weak.clone();
        let vis = is_visible.clone();
        let last_show = last_show_ms.clone();
        let ocr_ctrl = ocr_tx.clone();
        let cfg_dir = ocr_config_dir.clone();
        let on_save_error = on_save_error.clone();
        app.on_pick_ocr_rapidocr_exe(move || {
            let Some(win) = weak.upgrade() else { return; };
            if win_hooks::is_maintenance_paused() || win.get_backup_busy() {
                win.set_status_hint("正在执行数据迁移或备份维护，请稍候再修改设置".into());
                return;
            }
            let gen_before = st.generation();
            let picked = with_file_dialog(&win, &vis, &last_show, &cfg, clipboard::choose_rapidocr_executable);
            if win_hooks::is_maintenance_paused() || st.generation() != gen_before {
                win.set_status_hint("数据目录已发生切换，请重新选择引擎程序".into());
                return;
            }
            match picked {
                Ok(Some(path)) => {
                    let text = path.to_string_lossy().to_string();
                    if fs_guard::is_unc_like(&path) {
                        win.set_status_hint("安全限制：外部引擎禁止选择网络 UNC 路径".into());
                        return;
                    }
                    if let Ok(mut s) = cfg.lock() {
                        let mut next = s.clone();
                        next.ocr_rapidocr_exe = text.clone();
                        if let Err(e) = st.save_settings(&next) {
                            drop(s);
                            on_save_error(e, None);
                            return;
                        }
                        *s = next;
                        ocr_ctrl.update_config(ocr::OcrConfig::from_settings(&s, cfg_dir.clone()));
                    }
                    win.set_set_ocr_rapidocr_exe(text.into());
                    win.set_ocr_test_status("".into());
                    win.set_status_hint("已配置外部 RapidOCR-json.exe".into());
                }
                Ok(None) => {}
                Err(e) => win.set_status_hint(e.into()),
            }
        });
    }
    {
        let st = storage.clone();
        let cfg = settings.clone();
        let weak = app_weak.clone();
        let ocr_ctrl = ocr_tx.clone();
        let cfg_dir = ocr_config_dir.clone();
        let on_save_error = on_save_error.clone();
        app.on_clear_ocr_rapidocr_exe(move || {
            if win_hooks::is_maintenance_paused() {
                if let Some(win) = weak.upgrade() {
                    win.set_status_hint("正在执行数据迁移或备份维护，请稍候再修改设置".into());
                }
                return;
            }
            if let Ok(mut s) = cfg.lock() {
                let mut next = s.clone();
                next.ocr_rapidocr_exe.clear();
                if let Err(e) = st.save_settings(&next) {
                    drop(s);
                    on_save_error(e, None);
                    return;
                }
                *s = next;
                ocr_ctrl.update_config(ocr::OcrConfig::from_settings(&s, cfg_dir.clone()));
            }
            if let Some(win) = weak.upgrade() {
                win.set_set_ocr_rapidocr_exe("".into());
                win.set_ocr_test_status("".into());
                win.set_status_hint("✓ 已切回内置 --ocr-worker".into());
            }
        });
    }
    {
        let st = storage.clone();
        let cfg = settings.clone();
        let ocr_ctrl = ocr_tx.clone();
        let cfg_dir = ocr_config_dir.clone();
        let on_save_error = on_save_error.clone();
        app.on_save_ocr_vision(move |url, model, prompt, auto| {
            if let Ok(mut s) = cfg.lock() {
                let mut next = s.clone();
                next.ocr_vision_url = url.trim().to_string();
                next.ocr_vision_model = model.trim().to_string();
                next.ocr_vision_prompt = prompt.trim().to_string();
                next.ocr_vision_auto = auto;
                match st.save_settings(&next) {
                    Ok(()) => {
                        *s = next;
                        ocr_ctrl.update_config(ocr::OcrConfig::from_settings(&s, cfg_dir.clone()));
                    }
                    Err(e) => {
                        drop(s);
                        on_save_error(e, None);
                    }
                }
            }
        });
    }
    {
        let weak = app_weak.clone();
        let cfg_dir = ocr_config_dir.clone();
        let cfg = settings.clone();
        app.on_save_ocr_api_key(move |key| {
            let trimmed = key.trim();
            if trimmed.is_empty() {
                if let Some(win) = weak.upgrade() {
                    win.set_status_hint("请先输入 API Key，或点击“清除”移除已有密钥".into());
                }
                return;
            }
            let res = cfg.lock().map_err(|_| "无法读取 Vision 配置".to_string())
                .and_then(|s| ocr::vision::endpoint_origin(&s.ocr_vision_url))
                .and_then(|origin| secrets::save_ocr_api_key_for_origin(&cfg_dir, &origin, trimmed));
            if let Some(win) = weak.upgrade() {
                win.set_set_ocr_vision_key_input("".into());
                win.set_set_ocr_has_api_key(secrets::has_ocr_api_key(&cfg_dir));
                win.set_status_hint(match res {
                    Ok(()) => "✓ API Key 已通过 Windows DPAPI 本机加密保存".into(),
                    Err(e) => e.into(),
                });
            }
        });
    }
    {
        let weak = app_weak.clone();
        let cfg_dir = ocr_config_dir.clone();
        app.on_clear_ocr_api_key(move || {
            let res = secrets::save_ocr_api_key_for_origin(&cfg_dir, "", "");
            if let Some(win) = weak.upgrade() {
                win.set_set_ocr_vision_key_input("".into());
                win.set_set_ocr_has_api_key(secrets::has_ocr_api_key(&cfg_dir));
                win.set_status_hint(match res {
                    Ok(()) => "✓ 已清除本机加密保存的 OCR API Key".into(),
                    Err(e) => e.into(),
                });
            }
        });
    }
    {
        let weak = app_weak.clone();
        let ocr_ctrl = ocr_tx.clone();
        app.on_run_ocr_self_test(move || {
            if let Some(win) = weak.upgrade() {
                win.set_ocr_test_busy(true);
                win.set_ocr_test_status("正在执行 OCR 引擎自检…".into());
            }
            ocr_ctrl.run_self_test();
        });
    }
    {
        let st = storage.clone();
        let weak = app_weak.clone();
        let ocr_ctrl = ocr_tx.clone();
        app.on_retry_preview_ocr(move |id| {
            let Some(win) = weak.upgrade() else { return; };
            let gen = st.generation();
            if !ui_item_ops_ready(&st) { return; }
            match st.get_by_id(id as i64) {
                Ok(Some(item)) if item.kind == "image" => {
                    if let Some(path) = st.resolve_image_source_path(&item) {
                        let Some(req_id) = begin_ocr(gen, item.id, true) else { return };
                        win.set_preview_ocr_busy(true);
                        win.set_preview_ocr_status("正在使用当前引擎识别文字…".into());
                        update_card(&win, item.id, |row| { row.ocr_busy = true; row.ocr_failed = false; });
                        ocr_ctrl.submit_manual(item.id, gen, path, req_id);
                    } else {
                        win.set_preview_ocr_status("识别失败：找不到原图文件".into());
                        win.set_status_hint("识别失败：找不到原图文件".into());
                    }
                }
                _ => win.set_preview_ocr_status("识别失败：记录不存在".into()),
            }
        });
    }
    {
        let st = storage.clone();
        let cfg = settings.clone();
        let weak = app_weak.clone();
        let on_save_error = on_save_error.clone();
        app.on_toggle_auto_sort(move || {
            if let Ok(mut s) = cfg.lock() {
                let mut next = s.clone();
                next.auto_sort_on_paste = !next.auto_sort_on_paste;
                match st.save_settings(&next) {
                    Ok(()) => {
                        *s = next;
                        if let Some(win) = weak.upgrade() {
                            win.set_set_auto_sort(s.auto_sort_on_paste);
                            win.set_set_sort_mode(s.sort_mode.clone().into());
                        }
                    }
                    Err(e) => {
                        drop(s);
                        on_save_error(e, None);
                    }
                }
            }
        });
    }
    {
        let st = storage.clone();
        let cfg = settings.clone();
        let weak = app_weak.clone();
        let on_save_error = on_save_error.clone();
        app.on_change_max_history(move |max_n| {
            if let Ok(mut s) = cfg.lock() {
                let mut next = s.clone();
                next.max_history = max_n;
                if let Err(e) = st.save_settings(&next) {
                    drop(s);
                    on_save_error(e, None);
                    return;
                }
                *s = next;
            }
            win_hooks::request_prune_history();
            if let Some(win) = weak.upgrade() {
                win.set_set_max_history(max_n);
                refresh_ui_list(&win, &st);
            }
        });
    }
    {
        let st = storage.clone();
        let cfg = settings.clone();
        let weak = app_weak.clone();
        let on_save_error = on_save_error.clone();
        app.on_change_retention_days(move |days| {
            if let Ok(mut s) = cfg.lock() {
                let mut next = s.clone();
                next.retention_days = days;
                if let Err(e) = st.save_settings(&next) {
                    drop(s);
                    on_save_error(e, None);
                    return;
                }
                *s = next;
            }
            win_hooks::request_prune_history();
            if let Some(win) = weak.upgrade() {
                win.set_set_retention_days(days);
                refresh_ui_list(&win, &st);
            }
        });
    }

    bind_group_callbacks(&app, &storage, &settings, on_save_error.clone());
    {
        let st = storage.clone();
        let cfg = settings.clone();
        let on_save_error = on_save_error.clone();
        app.on_change_runtime_options(move |sound, admin, update| {
            if let Ok(mut s) = cfg.lock() {
                let mut next = s.clone();
                next.copy_sound = sound;
                next.run_as_admin = admin;
                next.auto_check_update = update;
                match st.save_settings(&next) {
                    Ok(()) => *s = next,
                    Err(e) => {
                        drop(s);
                        on_save_error(e, None);
                    }
                }
            }
        });
    }
    app.on_preview_copy_sound(sound::play_copy_sound);
    {
        let weak=app_weak.clone();app.on_restart_admin(move || {match win_hooks::restart_as_admin(){Ok(())=>{win_hooks::request_shutdown();let _=slint::quit_event_loop();},Err(e)=>if let Some(win)=weak.upgrade(){win.set_status_hint(e.into());}}});
    }
    {
        let automatic = std::cell::Cell::new(!safe_mode && initial_settings.auto_check_update);
        let checking = Arc::new(AtomicBool::new(false));
        let updating = Arc::new(AtomicBool::new(false));
        let latest_release: Arc<Mutex<Option<updater::ReleaseInfo>>> = Arc::new(Mutex::new(None));
        {
            let weak = app_weak.clone();
            let checking = checking.clone();
            let updating = updating.clone();
            let latest_release = latest_release.clone();
            app.on_check_update(move || {
                let silent = automatic.replace(false);
                if updating.load(Ordering::Acquire) || checking.swap(true, Ordering::AcqRel) {
                    return;
                }
                if let Some(win) = weak.upgrade() {
                    win.set_update_busy(true);
                    win.set_update_message("正在检查更新…".into());
                    if !silent { win.set_status_hint("正在检查更新…".into()); }
                }
                let weak = weak.clone();
                let checking = checking.clone();
                let latest_release = latest_release.clone();
                std::thread::spawn(move || {
                    let result = updater::check_latest();
                    checking.store(false, Ordering::Release);
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(win) = weak.upgrade() {
                            win.set_update_busy(false);
                            match result {
                                Ok(Some(info)) => {
                                    let mode = updater::detect_install_mode();
                                    let can_install = info.can_self_update(mode);
                                    let msg = if can_install {
                                        format!("发现新版本 {}，可点击“立即更新”原地覆盖升级", info.tag)
                                    } else {
                                        format!("发现新版本 {}（该版本暂缺完整校验资产，请前往下载页获取）", info.tag)
                                    };
                                    let url = info.html_url.clone();
                                    if let Ok(mut guard) = latest_release.lock() {
                                        *guard = Some(info);
                                    }
                                    win.set_update_can_install(can_install);
                                    win.set_update_url(url.into());
                                    win.set_update_message(msg.as_str().into());
                                    win.set_status_hint(msg.into());
                                }
                                Ok(None) => {
                                    if let Ok(mut guard) = latest_release.lock() {
                                        *guard = None;
                                    }
                                    let msg = format!("当前已是最新版本 (v{})", env!("CARGO_PKG_VERSION"));
                                    win.set_update_can_install(false);
                                    win.set_update_url("".into());
                                    win.set_update_message(msg.as_str().into());
                                    if !silent { win.set_status_hint(msg.into()); }
                                }
                                Err(e) => {
                                    let msg = format!("检查更新失败：{e}");
                                    win.set_update_can_install(false);
                                    win.set_update_url("".into());
                                    win.set_update_message(msg.as_str().into());
                                    if !silent { win.set_status_hint(msg.into()); }
                                }
                            }
                        }
                    });
                });
            });
        }
        {
            let weak = app_weak.clone();
            let updating = updating.clone();
            let latest_release = latest_release.clone();
            let ocr_ctrl = ocr_tx.clone();
            app.on_install_update(move || {
                if updating.swap(true, Ordering::AcqRel) {
                    return;
                }
                let Some(release) = latest_release.lock().ok().and_then(|g| g.clone()) else {
                    updating.store(false, Ordering::Release);
                    return;
                };
                if let Some(win) = weak.upgrade() {
                    win.set_update_busy(true);
                    win.set_update_message("正在准备覆盖更新…".into());
                }
                let weak = weak.clone();
                let updating = updating.clone();
                let ocr_ctrl = ocr_ctrl.clone();
                std::thread::spawn(move || {
                    let mode = updater::detect_install_mode();
                    let weak_progress = weak.clone();
                    let prepared = updater::download_and_prepare_update(&release, mode, move |msg| {
                        let weak_ui = weak_progress.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(win) = weak_ui.upgrade() {
                                win.set_update_message(msg.as_str().into());
                                win.set_status_hint(msg.into());
                            }
                        });
                    });
                    let launch_res = prepared.and_then(updater::spawn_prepared_update);
                    match launch_res {
                        Ok(()) => {
                            let _ = slint::invoke_from_event_loop(move || {
                                ocr_ctrl.shutdown();
                                win_hooks::request_shutdown();
                                let _ = slint::quit_event_loop();
                            });
                        }
                        Err(e) => {
                            updating.store(false, Ordering::Release);
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(win) = weak.upgrade() {
                                    win.set_update_busy(false);
                                    let msg = format!("更新失败：{e}");
                                    win.set_update_message(msg.as_str().into());
                                    win.set_status_hint(msg.into());
                                }
                            });
                        }
                    }
                });
            });
        }
        let weak = app_weak.clone();
        app.on_open_update(move || {
            if let Some(win) = weak.upgrade() {
                if let Err(e) = clipboard::open_url_or_mailto(&win.get_update_url(), false) {
                    win.set_status_hint(e.into());
                }
            }
        });
    }
    let apply_shortcut_edit = {
        let st = storage.clone();
        let cfg = settings.clone();
        let weak = app_weak.clone();
        let on_save_error = on_save_error.clone();
        Rc::new(move |target_id: &str, new_raw: Option<String>| {
            let result = (|| -> Result<(), String> {
                if win_hooks::is_maintenance_paused() {
                    return Err("正在执行数据迁移或备份维护，请稍候再修改快捷键".into());
                }
                let mut guard = cfg.lock().map_err(|e| e.to_string())?;
                let old = guard.clone();
                let mut next = old.clone();
                let mut need_global_rebind = false;
                let feedback = match new_raw {
                    None => {
                        next.wake_hotkey = "Win+V".into();
                        next.settings_hotkey = "Alt+X".into();
                        next.pause_hotkey.clear();
                        next.panel_shortcuts = shortcuts::PanelShortcuts::default();
                        need_global_rebind = true;
                        "✓ 所有快捷键已恢复默认".to_string()
                    }
                    Some(raw) => {
                        let spec = shortcuts::find_spec(target_id)
                            .ok_or_else(|| "未知快捷键项".to_string())?;
                        let trimmed = raw.trim();
                        let canonical = if trimmed.is_empty() {
                            if spec.required {
                                return Err(format!("「{}」为必选热键，不可清空", spec.label));
                            }
                            String::new()
                        } else {
                            let combo = shortcuts::parse_combo_for_scope(trimmed, spec.scope)?;
                            shortcuts::check_conflict(
                                target_id,
                                combo,
                                &old.wake_hotkey,
                                &old.settings_hotkey,
                                &old.pause_hotkey,
                                &old.panel_shortcuts,
                            )?;
                            shortcuts::format_combo(combo.key, combo.modifiers)
                        };
                        match spec.scope {
                            shortcuts::ShortcutScope::Global => {
                                need_global_rebind = true;
                                match target_id {
                                    "wake" => next.wake_hotkey = canonical.clone(),
                                    "settings" => next.settings_hotkey = canonical.clone(),
                                    "pause_capture" => next.pause_hotkey = canonical.clone(),
                                    _ => return Err("未知全局热键项".into()),
                                }
                            }
                            shortcuts::ShortcutScope::Panel => {
                                if !next.panel_shortcuts.set(target_id, canonical.clone()) {
                                    return Err("未知面板快捷键项".into());
                                }
                            }
                        }
                        if canonical.is_empty() {
                            format!("✓ 已清空「{}」快捷键", spec.label)
                        } else {
                            format!("✓ 「{}」已设为 {canonical}", spec.label)
                        }
                    }
                };
                if need_global_rebind {
                    if let Err(e) = win_hooks::apply_global_hotkeys(
                        &next.wake_hotkey,
                        &next.settings_hotkey,
                        &next.pause_hotkey,
                    ) {
                        drop(guard);
                        if let Some(win) = weak.upgrade() {
                            sync_shortcuts_to_ui(&win, &old);
                        }
                        return Err(e);
                    }
                }
                if let Err(e) = st.save_settings(&next) {
                    drop(guard);
                    on_save_error(e, need_global_rebind.then_some(&old));
                    return Ok(());
                }
                *guard = next.clone();
                drop(guard);
                if let Some(win) = weak.upgrade() {
                    sync_settings_to_ui(&win, &next);
                    win.set_recording_hotkey("".into());
                    win.set_status_hint(feedback.into());
                }
                win_hooks::set_recording_hotkey(false);
                Ok(())
            })();
            if let (Err(err), Some(win)) = (result, weak.upgrade()) {
                win.set_status_hint(err.into());
            }
        })
    };
    let handle_recorded_vk = {
        let apply = apply_shortcut_edit.clone();
        let weak = app_weak.clone();
        Rc::new(move |vk: u32, modifiers: u32| {
            let Some(win) = weak.upgrade() else { return; };
            let target = win.get_recording_hotkey().to_string();
            if target.is_empty() || vk == 0 {
                return;
            }
            if vk == 0x1B && modifiers == 0 {
                win.invoke_begin_hotkey_recording("".into());
                return;
            }
            if shortcuts::is_recording_clear_key(&target, vk, modifiers) {
                apply(&target, Some(String::new()));
                return;
            }
            let text = shortcuts::format_combo(vk, modifiers);
            if text.is_empty() {
                win.set_status_hint("不支持该按键，请换用字母、数字、F1–F12 或常用功能键".into());
                return;
            }
            apply(&target, Some(text));
        })
    };
    {
        let weak = app_weak.clone();
        app.on_begin_hotkey_recording(move |target| {
            let recording = !target.is_empty();
            win_hooks::set_recording_hotkey(recording);
            if let Some(win) = weak.upgrade() {
                win.set_recording_hotkey(target);
                if recording {
                    win_hooks::focus_search_window();
                    win.invoke_focus_root();
                }
            }
        });
        let record_fn = handle_recorded_vk.clone();
        app.on_record_encoded_hotkey(move |encoded| {
            let raw = encoded.max(0) as u32;
            record_fn(raw & 0xFF, (raw >> 8) & 0x0F);
        });
        let record_fn = handle_recorded_vk.clone();
        app.on_capture_hotkey(move |text, ctrl, alt, shift, meta| {
            let vk = shortcuts::slint_text_to_vk(&text);
            if vk != 0 {
                let mods = (alt as u32) | ((ctrl as u32) << 1) | ((shift as u32) << 2) | ((meta as u32) << 3);
                record_fn(vk, mods);
            }
        });
        let apply = apply_shortcut_edit.clone();
        app.on_clear_shortcut(move |target| {
            if !target.is_empty() {
                apply(&target, Some(String::new()));
            }
        });
        let apply = apply_shortcut_edit.clone();
        app.on_reset_hotkeys(move || apply("", None));
    }
    {
        let busy = Arc::new(AtomicBool::new(false));
        let st = storage.clone();
        let cfg = settings.clone();
        let weak = app_weak.clone();
        let vis = is_visible.clone();
        let last_show = last_show_ms.clone();
        let blur = blur_auto_hide.clone();
        let ocr_ctrl = ocr_tx.clone();
        let cfg_dir = ocr_config_dir.clone();
        app.on_backup_action(move |action| {
            if busy.swap(true, Ordering::AcqRel) {
                return;
            }
            let Some(win) = weak.upgrade() else {
                busy.store(false, Ordering::Release);
                return;
            };
            if action == "export" && win.get_backup_password() != win.get_backup_confirm() {
                win.set_status_hint("两次输入的备份密码不一致，请重新确认".into());
                busy.store(false, Ordering::Release);
                return;
            }
            let password = zeroize::Zeroizing::new(win.get_backup_password().to_string());
            win.invoke_reset_private_state();
            let path_opt = if action == "reset_dir" {
                None
            } else {
                let selected = with_file_dialog(&win, &vis, &last_show, &cfg, || {
                    if action == "relocate" {
                        clipboard::choose_data_directory(Some(&st.data_dir()))
                    } else {
                        clipboard::choose_backup_path(action == "export", !password.is_empty())
                    }
                });
                match selected {
                    Ok(Some(path)) => Some(path),
                    Ok(None) => {
                        busy.store(false, Ordering::Release);
                        return;
                    }
                    Err(e) => {
                        win.set_status_hint(e.into());
                        busy.store(false, Ordering::Release);
                        return;
                    }
                }
            };
            let prev_group_name = {
                let active_gid = win.get_active_group_id();
                if active_gid == 0 {
                    None
                } else {
                    let gs = win.get_groups();
                    (0..gs.row_count()).find_map(|i| {
                        gs.row_data(i)
                            .filter(|g| g.id == active_gid)
                            .map(|g| g.name.to_string())
                    })
                }
            };
            win.set_backup_busy(true);
            let was_degraded = st.is_degraded_fallback();
            let gen_before = st.generation();
            struct MaintenanceGuard {
                busy: Arc<AtomicBool>,
            }
            impl Drop for MaintenanceGuard {
                fn drop(&mut self) {
                    win_hooks::set_maintenance_paused(false);
                    self.busy.store(false, Ordering::Release);
                }
            }
            win_hooks::set_maintenance_paused(true);
            let maint_guard = MaintenanceGuard { busy: busy.clone() };
            let st = st.clone();
            let cfg = cfg.clone();
            let weak = weak.clone();
            let blur = blur.clone();
            let ocr_ctrl = ocr_ctrl.clone();
            let cfg_dir = cfg_dir.clone();
            std::thread::spawn(move || {
                let is_relocate = matches!(action.as_str(), "relocate" | "reset_dir");
                let resets_ids = matches!(
                    action.as_str(),
                    "merge" | "overwrite" | "relocate" | "reset_dir"
                );
                let format_relocate_msg = |rep: backup::RelocateReport| -> String {
                    let tail = match (rep.rich_conflict_preserved, rep.cleanup_incomplete) {
                        (true, _) => "（检测到同文异格式富文本，原目录数据库已保留备份以防格式丢失）",
                        (false, true) => "（原目录个别占用文件可稍后清理）",
                        (false, false) => "",
                    };
                    match rep.kind {
                        backup::RelocateKind::Unchanged => "所选目录已是当前存储目录".into(),
                        backup::RelocateKind::Migrated => {
                            format!("✓ 存储目录已迁移至 {}{tail}", rep.path.display())
                        }
                        backup::RelocateKind::MergedExisting => {
                            format!("✓ 已无损合并并切换至 {}{tail}", rep.path.display())
                        }
                        backup::RelocateKind::CreatedSubfolder { merged: false } => {
                            format!("✓ 已自动创建子目录并迁移至 {}{tail}", rep.path.display())
                        }
                        backup::RelocateKind::CreatedSubfolder { merged: true } => {
                            format!("✓ 已自动定位子目录并无损合并至 {}{tail}", rep.path.display())
                        }
                        backup::RelocateKind::ResetToDefault { merged: false } => {
                            format!("✓ 已恢复默认存储目录 {}{tail}", rep.path.display())
                        }
                        backup::RelocateKind::ResetToDefault { merged: true } => {
                            format!("✓ 已无损合并并恢复默认存储目录 {}{tail}", rep.path.display())
                        }
                    }
                };
                let result: Result<String, String> = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    match (action.as_str(), path_opt.as_deref()) {
                        ("export", Some(path)) => {
                            backup::export(&st, path, password).map(|()| "✓ 备份文件已成功导出".into())
                        }
                        ("merge", Some(path)) => {
                            backup::restore(&st, path, password, backup::RestoreMode::Merge)
                                .map(|()| "✓ 备份数据已合并导入".into())
                        }
                        ("overwrite", Some(path)) => {
                            backup::restore(&st, path, password, backup::RestoreMode::Overwrite)
                                .map(|()| "✓ 备份数据已完成覆盖恢复".into())
                        }
                        ("relocate", Some(path)) => {
                            backup::relocate_data_dir(&st, path).map(format_relocate_msg)
                        }
                        ("reset_dir", None) => {
                            backup::reset_data_dir_to_default(&st).map(format_relocate_msg)
                        }
                        _ => Err("未知数据目录或备份操作".into()),
                    }
                }))
                .unwrap_or_else(|_| Err("备份或迁移任务发生内部异常，已中止并恢复监听".into()));
                let _ = slint::invoke_from_event_loop(move || {
                    let maint_guard = maint_guard;
                    let succeeded = result.is_ok();
                    let db_switched = st.generation() != gen_before;
                    if let Some(win) = weak.upgrade() {
                        let latest = st.load_settings();
                        let policy_untrusted = st.is_policy_untrusted();
                        if policy_untrusted {
                            win_hooks::set_capture_paused(true);
                            win.set_safe_message(
                                "本机安全配置校验异常，已进入严格隐私保护模式并暂停自动采集".into(),
                            );
                        } else if succeeded && is_relocate && !safe_mode && !st.is_degraded_fallback() {
                            win.set_safe_message("".into());
                            win.set_startup_warning("".into());
                        }
                        if let Ok(mut cur) = cfg.lock() {
                            *cur = latest.clone();
                        }

                        // 切库后策略同步仍可能失败，旧库的缓存和记录 ID 必须一并失效。
                        let refresh_caches = succeeded || db_switched;
                        if refresh_caches {
                            if db_switched { invalidate_old_requests(st.generation()); }
                            clear_thumb_cache();
                            if resets_ids {
                                win.invoke_clear_preview_buffers();
                                win.set_confirm_kind("".into());
                                win.set_confirm_target_id(-1);
                                win.set_group_bar_open(false);
                                let mapped_gid = prev_group_name
                                    .as_deref()
                                    .and_then(|gname| {
                                        st.list_groups().ok().and_then(|list| {
                                            list.into_iter()
                                                .find(|g| g.name == gname)
                                                .map(|g| g.id as i32)
                                        })
                                    })
                                    .unwrap_or(0);
                                win.set_active_group_id(mapped_gid);
                            }
                        }
                        let hotkey_error = if refresh_caches || policy_untrusted {
                            blur.store(latest.blur_auto_hide, Ordering::Relaxed);
                            ocr_ctrl.update_config(ocr::OcrConfig::from_settings(
                                &latest,
                                cfg_dir.clone(),
                            ));
                            win_hooks::apply_global_hotkeys_best_effort(
                                &latest.wake_hotkey,
                                &latest.settings_hotkey,
                                &latest.pause_hotkey,
                            )
                            .err()
                        } else {
                            None
                        };

                        // 注册后同步实际热键状态，热键占用提示不能覆盖备份或迁移错误。
                        sync_settings_to_ui(&win, &latest);
                        sync_data_dir_to_ui(&win, &st);
                        refresh_ui_list(&win, &st);
                        if refresh_caches && win.get_settings_tab() == "about" {
                            win.invoke_refresh_diagnostics(false);
                        }
                        let message = match result {
                            Ok(message) => hotkey_error.unwrap_or(message),
                            Err(e) => e,
                        };
                        win.set_status_hint(message.into());
                        if is_relocate && succeeded && was_degraded && !safe_mode
                            && !st.is_degraded_fallback() && !st.is_policy_untrusted()
                        {
                            win_hooks::set_capture_paused(false);
                        }
                        drop(maint_guard);
                        win.set_capture_paused(win_hooks::is_capture_paused());
                        win.set_backup_busy(false);
                    } else {
                        drop(maint_guard);
                    }
                });
            });
        });
    }

    {
        let st = storage.clone();
        let cfg = settings.clone();
        let on_save_error = on_save_error.clone();
        app.on_change_privacy(move |policy, excluded, favorite| {
            if let Ok(mut s) = cfg.lock() {
                let mut next = s.clone();
                next.secret_policy = policy.to_string();
                next.excluded_apps = excluded.to_string();
                next.auto_favorite_on_note = favorite;
                match st.save_settings(&next) {
                    Ok(()) => *s = next,
                    Err(e) => {
                        drop(s);
                        on_save_error(e, None);
                    }
                }
            }
        });
    }
    {
        let st=storage.clone(); let weak=app_weak.clone(); let cfg=settings.clone(); let pinned=pin_window.clone(); let vis=is_visible.clone();
        app.on_start_card_drag(move |id| {
            if !ui_item_ops_ready(&st) { return; }
            let Ok(Some(item))=st.get_by_id(id as i64) else { return; };
            if item.kind=="image" {clipboard::record_image_writeback(&item.hash,cfg.lock().map(|s|s.auto_sort_on_paste).unwrap_or(false));}
            let result=drag_out::start_drag_item(&item,&st);
            if let Some(win)=weak.upgrade() { match result {
                Ok(true)=>{ let settings=cfg.lock().map(|s|s.clone()).unwrap_or_default(); let _=st.record_item_use(id as i64,settings.auto_sort_on_paste); refresh_rows(&win, &st, Refresh::Rows);
                    if !pinned.load(Ordering::Relaxed) && settings.blur_auto_hide { hide_and_trim(&win,&st,&cfg,&vis); }
                }, Ok(false)=>{}, Err(e)=>win.set_status_hint(e.into())
            } }
        });
    }

    {
        let st=storage.clone(); let cfg=settings.clone(); let weak=app_weak.clone(); let vis=is_visible.clone(); let pinned=pin_window.clone();
        let (store, ui) = (st.clone(), weak.clone());
        app.on_copy_image_path(move |id| {
            if !ui_item_ops_ready(&store) { return; }
            if let (Some(win), Ok(Some(item))) = (ui.upgrade(), store.get_by_id(id as i64)) {
                if item.kind != "image" || item.image_path.is_empty() { return; }
                match clipboard::write_text_to_clipboard(&item.image_path) {
                    Ok(_) => copied_feedback(&win, id),
                    Err(e) => win.set_status_hint(e.into()),
                }
            }
        });
        app.on_paste_plain_item(move |id| {
            if !ui_item_ops_ready(&st) { return; }
            if let Ok(Some(item))=st.get_by_id(id as i64) {
                let text=if item.kind=="image" { if item.ocr_text.trim().is_empty() { &item.image_path } else { &item.ocr_text } } else { &item.content };
                match clipboard::write_text_to_clipboard(text) {
                    Ok(seq)=>{
                        let _=st.record_item_use(id as i64,cfg.lock().map(|s|s.auto_sort_on_paste).unwrap_or(false));
                        if let Some(win)=weak.upgrade() { refresh_rows(&win, &st, Refresh::Rows); }
                        paste_to_external(weak.clone(),st.clone(),cfg.clone(),vis.clone(),pinned.clone(), seq);
                    },Err(e)=>if let Some(win)=weak.upgrade() { win.set_status_hint(e.into()); }
                }
            }
        });
    }
    {
        let st=storage.clone(); let weak=app_weak.clone(); let cfg=settings.clone(); let vis=is_visible.clone(); let last_show=last_show_ms.clone();
        app.on_trigger_ext_action(move |id| {
            if !ui_item_ops_ready(&st) { return; }
            let Ok(Some(item))=st.get_by_id(id as i64) else { return; };
            let Some(win)=weak.upgrade() else { return; };
            if item.kind == "files" || item.sub_kind == "path" {
                let weak = win.as_weak();
                let st = st.clone();
                let generation = st.generation();
                std::thread::spawn(move || {
                    if st.generation() != generation { return; }
                    let result = clipboard::reveal_in_explorer(&item.content);
                    let _ = slint::invoke_from_event_loop(move || {
                        if st.generation() == generation {
                            if let Some(win) = weak.upgrade() {
                                win.set_status_hint(result.err().unwrap_or_else(|| "✓ 已定位文件".into()).into());
                            }
                        }
                    });
                });
                return;
            }
            let result=match local_action(&item) {
                "open_url"=>clipboard::open_url_or_mailto(&item.content,false).map(|()|Some("✓ 已打开链接".to_string())),
                "send_email"=>clipboard::open_url_or_mailto(&item.content,true).map(|()|Some("✓ 已打开邮件程序".to_string())),
                "save_image"=>{
                    if let Some(src)=st.resolve_image_source_path(&item) {
                        with_file_dialog(&win, &vis, &last_show, &cfg, || clipboard::save_image_as(&src, id as i64))
                            .map(|p| p.map(|p| format!("✓ 图片已另存为 {}", p.display())))
                    } else { Err("图片文件不存在".into()) }
                },_=>Err("此记录没有可用外延动作".into())
            };
            match result { Ok(Some(message))|Err(message)=>win.set_status_hint(message.into()),Ok(None)=>{} }
        });
    }

    // 9. 回填剪贴板辅助闭包（支持“仅复制”和“回填 + 自动粘贴”）
    let write_item_to_clip = |item: &ClipItem, st: &Storage, auto_sort:bool| -> Result<u32, String> {
        match item.kind.as_str() {
            "image" => {
                let path = st
                    .resolve_image_source_path(item)
                    .ok_or_else(|| "图片文件不存在或路径不受信任".to_string())?;
                let seq = clipboard::write_image_file_to_clipboard(&path)?;
                clipboard::record_image_writeback(&item.hash, auto_sort);
                Ok(seq)
            }
            "files" => {
                let paths: Vec<String> = item
                    .content
                    .lines()
                    .map(|s| s.to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                clipboard::write_files_to_clipboard(&paths)
            }
            _ => {
                let (html, rtf) = st.get_rich_payload(item.id).map_err(|e| format!("读取富文本失败：{e}"))?;
                clipboard::write_rich_text_to_clipboard(&item.content,
                    (!html.is_empty()).then_some(html.as_slice()), (!rtf.is_empty()).then_some(rtf.as_slice()))
            }
        }
    };

    let do_paste = {
        let st = storage.clone();
        let cfg = settings.clone();
        let weak = app_weak.clone();
        let pinned = pin_window.clone();
        let vis = is_visible.clone();
        Rc::new(move |id: i64| {
            if !ui_item_ops_ready(&st) { return; }
            let Ok(Some(item)) = st.get_by_id(id) else {
                return;
            };
            let auto_sort = cfg.lock().map(|s| s.auto_sort_on_paste).unwrap_or(false);
            match write_item_to_clip(&item, &st, auto_sort) {
                Err(e) => if let Some(win) = weak.upgrade() { win.set_status_hint(e.into()); },
                Ok(seq) => {
                    let _ = st.record_item_use(id,auto_sort);
                    if let Some(win)=weak.upgrade() { refresh_rows(&win, &st, Refresh::Rows); }
                    let copy_only = cfg.lock().map(|s| s.auto_paste == "off").unwrap_or(false);
                    if copy_only {
                        if let Some(win) = weak.upgrade() { copied_feedback(&win, id as i32); }
                    } else {
                        paste_to_external(weak.clone(), st.clone(), cfg.clone(), vis.clone(), pinned.clone(), seq);
                    }
                }
            }
        })
    };

    {
        let paste_fn = do_paste.clone();
        app.on_paste_item(move |id| paste_fn(id as i64));
    }
    {
        let paste_fn = do_paste.clone();
        let weak = app_weak.clone();
        app.on_paste_selected(move || {
            if let Some(win) = weak.upgrade() {
                if win.get_search_pending() { win.invoke_flush_pending_search(); }
                let idx = win.get_selected_index() as usize;
                if let Some(card) = win.get_items().row_data(idx) {
                    paste_fn(card.id as i64);
                }
            }
        });
    }
    {
        let paste_fn = do_paste.clone();
        let weak = app_weak.clone();
        app.on_paste_by_slot(move |slot| {
            if let Some(win) = weak.upgrade() {
                if win.get_search_pending() { win.invoke_flush_pending_search(); }
                if let Some(card) = win.get_items().row_data(slot as usize) {
                    paste_fn(card.id as i64);
                }
            }
        });
    }

    // 10. 仅复制到剪贴板（不自动发送 Ctrl+V，卡片复制图标变为绿色 ✓ 持续 1.1s）
    {
        let st = storage.clone();
        let weak = app_weak.clone();
        let cfg = settings.clone();
        app.on_copy_only_item(move |id| {
            if !ui_item_ops_ready(&st) { return; }
            if let Ok(Some(item)) = st.get_by_id(id as i64) {
                let auto_sort = cfg.lock().map(|s| s.auto_sort_on_paste).unwrap_or(false);
                if let Err(e) = write_item_to_clip(&item, &st, auto_sort) {
                    if let Some(win) = weak.upgrade() { win.set_status_hint(e.into()); }
                    return;
                }
                let _ = st.record_item_use(id as i64, auto_sort);
                if let Some(win) = weak.upgrade() {
                    refresh_rows(&win, &st, Refresh::Rows);
                    copied_feedback(&win, id);
                }
            }
        });
    }

    // 11. 一键复制图片 OCR 文字并自动粘贴
    {
        let st = storage.clone();
        let cfg = settings.clone();
        let weak = app_weak.clone();
        let pinned = pin_window.clone();
        let vis = is_visible.clone();
        app.on_copy_ocr_text(move |id, copy_only| {
            if !ui_item_ops_ready(&st) { return; }
            if let Ok(Some(item)) = st.get_by_id(id as i64) {
                if !item.ocr_text.trim().is_empty() {
                    let seq = match clipboard::write_text_to_clipboard(&item.ocr_text) {
                        Ok(seq) => seq,
                        Err(e) => {
                            if let Some(win) = weak.upgrade() { win.set_status_hint(e.into()); }
                            return;
                        }
                    };
                    let _ = st.record_item_use(id as i64,cfg.lock().map(|s| s.auto_sort_on_paste).unwrap_or(false));
                    if let Some(win)=weak.upgrade() { refresh_rows(&win, &st, Refresh::Rows); }
                    if copy_only || cfg.lock().map(|s| s.auto_paste == "off").unwrap_or(false) {
                        if let Some(win) = weak.upgrade() { copied_feedback(&win, id); }
                    } else {
                        paste_to_external(weak.clone(), st.clone(), cfg.clone(), vis.clone(), pinned.clone(), seq);
                    }
                }
            }
        });
    }

    // 12. 全文 / 高清大图预览浮层
    let open_preview_by_id = {
        let st = storage.clone();
        let weak = app_weak.clone();
        Rc::new(move |id: i64| {
            if !ui_item_ops_ready(&st) { return; }
            let Ok(Some(item)) = st.get_by_id(id) else {
                return;
            };
            if let Some(win) = weak.upgrade() {
                populate_preview(&win,&st,&item);
                win_hooks::focus_search_window();
                win.invoke_focus_root();
            }
        })
    };
    {
        let weak = app_weak.clone();
        let preview = open_preview_by_id.clone();
        app.on_edit_note_selected(move || {
            if let Some(win) = weak.upgrade() {
                let id = if win.get_preview_open() { Some(win.get_preview_id()) } else { win.get_items().row_data(win.get_selected_index().max(0) as usize).map(|c| c.id) };
                if let Some(id) = id { preview(id as i64); win.set_note_editing(true); }
            }
        });
    }
    bind_note_save(&app, &storage);
    {
        let preview_fn = open_preview_by_id.clone();
        app.on_open_preview(move |id| preview_fn(id as i64));
    }
    {
        let preview_fn = open_preview_by_id.clone();
        let weak = app_weak.clone();
        app.on_preview_selected(move || {
            if let Some(win) = weak.upgrade() {
                let idx = win.get_selected_index() as usize;
                if let Some(card) = win.get_items().row_data(idx) {
                    preview_fn(card.id as i64);
                }
            }
        });
    }

    // 13. 异步导入原 EcoPaste 历史与收藏
    let trigger_import = {
        let importing = Arc::new(AtomicBool::new(false));
        let st = storage.clone();
        let weak = app_weak.clone();
        Arc::new(move || {
            if win_hooks::is_maintenance_paused() || st.is_degraded_fallback() || st.is_policy_untrusted() {
                if let Some(win) = weak.upgrade() {
                    win.set_status_hint("当前处于维护或保护模式，暂不可导入 EcoPaste 历史".into());
                }
                return;
            }
            if importing.swap(true, Ordering::AcqRel) { return; }
            let gen_before = st.generation();
            let importing = importing.clone();
            let st_bg = st.clone();
            let weak_bg = weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(win) = weak_bg.upgrade() {
                    win.set_status_hint(SharedString::from("正在只读导入 EcoPaste 历史记录…"));
                }
            });
            let weak_done = weak.clone();
            std::thread::spawn(move || {
                let res = st_bg.import_from_ecopaste();
                importing.store(false, Ordering::Release);
                let st_ui = st_bg.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(win) = weak_done.upgrade() {
                        match res {
                            Ok(report) if st_ui.generation() == gen_before => {
                                refresh_ui_list(&win, &st_ui);
                                win.invoke_close_subview();
                                win.set_status_hint(SharedString::from(format!(
                                    "✓ 导入完成：新增 {} 条，合并/略过 {} 条（共扫描 {} 条）",
                                    report.imported, report.skipped, report.total_scanned
                                )));
                            }
                            Ok(_) => {
                                win.set_status_hint("数据目录已切换，导入已完成但未覆盖当前视图".into());
                            }
                            Err(msg) => {
                                win.set_status_hint(SharedString::from(format!("导入失败：{msg}")));
                            }
                        }
                    }
                });
            });
        })
    };
    {
        let import_fn = trigger_import.clone();
        app.on_import_ecopaste(move || import_fn());
    }

    // 14. 收藏切换 / 删除 / 清空未收藏
    {
        let st = storage.clone();
        let weak = app_weak.clone();
        app.on_toggle_pin(move |id| {
            if !ui_item_ops_ready(&st) { return; }
            if let Some(win) = weak.upgrade() {
                match st.toggle_pin(id as i64) {
                    Ok(()) => refresh_ui_list(&win, &st),
                    Err(e) => win.set_status_hint(e.into()),
                }
            }
        });
    }
    bind_delete_callbacks(&app, &storage, &settings, on_save_error);
    let deletion_cleanup = slint::Timer::default();
    deletion_cleanup.start(slint::TimerMode::Repeated, Duration::from_secs(60), win_hooks::request_prune_history);

    // 15. 启动 Win32 后台服务（剪贴板监听 + Win+V + Alt+C + Alt+X 设置 + 失焦钩子 + 托盘）
    {
        let st = storage.clone();
        let cfg = settings.clone();
        let weak = app_weak.clone();
        let ocr_sender = ocr_tx.clone();
        let prev = prev_hwnd.clone();
        let vis = is_visible.clone();
        let pinned = pin_window.clone();
        let last_show = last_show_ms.clone();
        let import_fn = trigger_import.clone();

        win_hooks::start_win_service(move |ev| match ev {
            WinEvent::DismissTooltip => {
                let weak_ui = weak.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(win) = weak_ui.upgrade() {
                        win.invoke_dismiss_tooltip();
                    }
                });
            }
            WinEvent::Navigate(key) => {
                let weak_ui = weak.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(win) = weak_ui.upgrade() {
                        if !win.window().is_visible() { return; }
                        win.invoke_dispatch_key((key & 255) as i32,key & 256 != 0,key & 512 != 0,key & 1024 != 0);
                    }
                });
            }
            WinEvent::CapturePausedChanged(paused) => {
                if (safe_mode || st.is_degraded_fallback() || st.is_policy_untrusted()) && !paused {
                    win_hooks::set_capture_paused(true);
                    return;
                }
                let weak_ui=weak.clone();
                let _=slint::invoke_from_event_loop(move || { if let Some(win)=weak_ui.upgrade() { win.set_capture_paused(paused); } });
            }
            WinEvent::AutostartChanged(enabled) => {
                let weak_ui = weak.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(win) = weak_ui.upgrade() {
                        win.set_set_autostart(enabled);
                    }
                });
            }
            WinEvent::PruneHistory => {
                if win_hooks::is_maintenance_paused() {
                    return;
                }
                let (max_h, days) = cfg.lock()
                    .map(|s| (s.max_history, s.retention_days)).unwrap_or((0, 0));
                let _ = st.prune_history(max_h, days);
                if !vis.load(Ordering::Relaxed) || win_hooks::is_maintenance_paused() { return; }
                let st_ui = st.clone();
                let weak_ui = weak.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(win) = weak_ui.upgrade() {
                        if win.window().is_visible() { refresh_ui_list(&win, &st_ui); }
                    }
                });
            }
            WinEvent::ClipboardChanged => {
                let generation = st.generation();
                if safe_mode || st.is_degraded_fallback() || st.is_policy_untrusted() || win_hooks::is_capture_paused() { let _=clipboard::take_ignore_next_update(); return; }
                let Ok(capture_settings) = cfg.lock().map(|s| s.clone()) else { return };
                let notify = |failure: bool| {
                    let (weak, st) = (weak.clone(), st.clone());
                    let _ = slint::invoke_from_event_loop(move || {
                        if st.generation() != generation { return; }
                        if let Some(win) = weak.upgrade() {
                            if !failure { notify_skip(&win); return; }
                            let message = "保存剪贴板记录失败，请检查磁盘空间和数据目录权限";
                            if win.window().is_visible() { win.set_status_hint(message.into()); }
                            else { CAPTURE_NOTICE.with(|n| n.set(Some(message))); }
                        }
                    });
                };
                if let Some(snap) = clipboard::read_clipboard_snapshot(&capture_settings.excluded_apps,Some(&st.data_dir().join("images"))) {
                    let (enable_ocr, max_h, days) = (capture_settings.enable_ocr, capture_settings.max_history, capture_settings.retention_days);
                    let changed = match snap {
                        clipboard::ClipboardSnapshot::Text { text, html, rtf, source_app, source_exe } => {
                            let sensitive=capture_settings.secret_policy != "off" && secrets::contains_secret_in_payload(&text, html.as_deref(), rtf.as_deref());
                            if sensitive && capture_settings.secret_policy == "skip" {
                                notify(false);
                                return;
                            }
                            st.upsert_text_full_at_generation(
                                &text,
                                &source_app,
                                &source_exe,
                                html.as_deref(),
                                rtf.as_deref(),
                                sensitive,
                                Some(generation),
                            )
                            .map(|_| true)
                        }
                        clipboard::ClipboardSnapshot::Files { paths, source_app, source_exe } => {
                            st.upsert_files_with_exe_at_generation(
                                &paths,
                                &source_app,
                                &source_exe,
                                Some(generation),
                            )
                            .map(|_| true)
                        }
                        clipboard::ClipboardSnapshot::Image {
                            rgba,
                            raw_original, is_animated:_,hash,trust,width,height,source_app,source_exe,
                        } => match st.upsert_image_snapshot_at_generation(
                            rgba,
                            raw_original.as_ref().map(|(b, ext)| (b.as_slice(), *ext)),
                            width,
                            height,
                            &hash,
                            &source_app,
                            &source_exe,
                            trust,
                            Some(generation),
                        ) {
                            Ok(storage::UpsertImageOutcome::AbsorbedSilent{id})=>{debug_assert!(id>0); Ok(false)},
                            Ok(storage::UpsertImageOutcome::Inserted{id,image_path:img_path,need_ocr}|storage::UpsertImageOutcome::UpdatedVisible{id,image_path:img_path,need_ocr}) => {
                                if !safe_mode && need_ocr && enable_ocr {
                                    if let Some(req) = begin_ocr(generation, id, false) {
                                        ocr_sender.submit_auto(id, generation, img_path, req);
                                    }
                                }
                                Ok(true)
                            }
                            Err(e) => Err(e),
                        },
                    };
                    let Ok(changed) = changed else {
                        if st.generation() == generation && !win_hooks::is_capture_paused() {
                            diagnostics::event("storage", "ingest", "failed", 1);
                            notify(true);
                        }
                        return;
                    };
                    if changed {
                        if capture_settings.copy_sound {sound::play_copy_sound();}
                        if (max_h > 0 || days > 0)
                            && st.generation() == generation
                            && !win_hooks::is_maintenance_paused()
                        {
                            let _ = st.prune_history(max_h, days);
                        }
                        if vis.load(Ordering::Relaxed) {
                            let st_ui = st.clone();
                            let weak_ui = weak.clone();
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(win) = weak_ui.upgrade() {
                                    if win.window().is_visible() && st_ui.generation() == generation { refresh_ui_list(&win, &st_ui); }
                                }
                            });
                        }
                    }
                }
            }
            WinEvent::TogglePopup {
                prev_hwnd: hwnd,
                cursor_x,
                cursor_y,
            } => {
                let st_ui = st.clone();
                let cfg_ui = cfg.clone();
                let weak_ui = weak.clone();
                let prev_ui = prev.clone();
                let vis_ui = vis.clone();
                let last_show_ui = last_show.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(win) = weak_ui.upgrade() {
                        if vis_ui.load(Ordering::SeqCst) {
                            hide_and_trim(&win, &st_ui, &cfg_ui, &vis_ui);
                        } else {
                            prev_ui.store(hwnd, Ordering::SeqCst);
                            show_popup_window(
                                &win,
                                &st_ui,
                                &cfg_ui,
                                &vis_ui,
                                &last_show_ui,
                                (cursor_x, cursor_y),
                                false,
                            );
                        }
                    }
                });
            }
            WinEvent::WakeShow {
                prev_hwnd: hwnd,
                cursor_x,
                cursor_y,
            } => {
                let st_ui = st.clone();
                let cfg_ui = cfg.clone();
                let weak_ui = weak.clone();
                let prev_ui = prev.clone();
                let vis_ui = vis.clone();
                let last_show_ui = last_show.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(win) = weak_ui.upgrade() {
                        prev_ui.store(hwnd, Ordering::SeqCst);
                        show_popup_window(
                            &win,
                            &st_ui,
                            &cfg_ui,
                            &vis_ui,
                            &last_show_ui,
                            (cursor_x, cursor_y),
                            false,
                        );
                    }
                });
            }
            WinEvent::OpenSettings { cursor_x, cursor_y } | WinEvent::OpenAbout { cursor_x, cursor_y } => {
                let toggle = matches!(ev, WinEvent::OpenSettings { .. });
                let st_ui = st.clone();
                let cfg_ui = cfg.clone();
                let weak_ui = weak.clone();
                let vis_ui = vis.clone();
                let last_show_ui = last_show.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(win) = weak_ui.upgrade() {
                        if !toggle {
                            win.set_settings_tab("about".into());
                            win.invoke_begin_hotkey_recording("".into());
                        }
                        if toggle && win.get_settings_open() && vis_ui.load(Ordering::Relaxed) { win.invoke_close_subview(); return; }
                        show_popup_window(
                            &win,
                            &st_ui,
                            &cfg_ui,
                            &vis_ui,
                            &last_show_ui,
                            (cursor_x, cursor_y),
                            true,
                        );
                        if win.get_settings_tab() == "about" { win.invoke_refresh_diagnostics(false); }
                    }
                });
            }
            WinEvent::RecordHotkey(encoded) => {
                let weak = weak.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(win) = weak.upgrade() {
                        win.invoke_record_encoded_hotkey(encoded as i32);
                    }
                });
            }
            WinEvent::SystemThemeChanged(dark) => {
                if cfg.lock().map(|s|s.theme_mode=="system").unwrap_or(false) { let weak=weak.clone(); let _=slint::invoke_from_event_loop(move || { if let Some(win)=weak.upgrade() { win.invoke_apply_theme(dark); } }); }
            }
            WinEvent::FocusLost => {
                win_hooks::set_recording_hotkey(false);
                if drag_out::DRAG_OUT_ACTIVE.load(Ordering::Acquire) { return; }
                let blur_hide = blur_auto_hide.load(Ordering::Relaxed);
                let elapsed = Local::now().timestamp_millis() - last_show.load(Ordering::Relaxed);
                let should_hide = blur_hide
                    && vis.load(Ordering::Relaxed)
                    && !pinned.load(Ordering::Relaxed)
                    && elapsed > 280;
                let st_ui = st.clone();
                let cfg_ui = cfg.clone();
                let weak_ui = weak.clone();
                let vis_ui = vis.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(win) = weak_ui.upgrade() {
                        if !win.get_recording_hotkey().is_empty() {
                            win.invoke_begin_hotkey_recording("".into());
                        }
                        if !win.get_preview_open() && !win.get_settings_open() && !win.get_group_bar_open() {
                            win.invoke_focus_root();
                        }
                        if should_hide
                            && !drag_out::DRAG_OUT_ACTIVE.load(Ordering::Acquire)
                            && win.get_confirm_kind().is_empty()
                        {
                            hide_and_trim(&win, &st_ui, &cfg_ui, &vis_ui);
                        }
                    }
                });
            }
            WinEvent::ImportEcoPaste => {
                import_fn();
            }
            WinEvent::ClearUnpinned => {
                let st_ui = st.clone(); let cfg_ui = cfg.clone(); let weak_ui = weak.clone();
                let vis_ui = vis.clone(); let last_ui = last_show.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(win) = weak_ui.upgrade() {
                        if !vis_ui.load(Ordering::Relaxed) {
                            let mut confirm_settings = cfg_ui.lock().map(|s| s.clone()).unwrap_or_default();
                            confirm_settings.default_focus_search = false;
                            show_popup_window(&win,&st_ui,&Mutex::new(confirm_settings),&vis_ui,&last_ui,win_hooks::cursor_position(),false);
                        }
                        win.invoke_clear_unpinned();
                    }
                });
            }
            WinEvent::ExitRequested => {
                ocr_sender.shutdown();
                win_hooks::request_shutdown();
                let _ = slint::quit_event_loop();
            }
        });
    }

    if let Err(e) = win_hooks::apply_global_hotkeys_best_effort(
        &initial_settings.wake_hotkey,
        &initial_settings.settings_hotkey,
        &initial_settings.pause_hotkey,
    ) {
        // P1-04: 启动时若有热键被其他软件临时占用，保留用户数据库原始配置并在界面标记占用项
        app.set_status_hint(e.into());
    }
    sync_shortcuts_to_ui(&app, &initial_settings);
    if !safe_mode && initial_settings.auto_check_update {app.invoke_check_update();}

    // 16. 支持 --hidden / --settings / --query / --light / --dark / --size WxH 启动参数
    let args = cli_args;
    let start_hidden = !safe_mode && args.iter().any(|a| a == "--hidden");
    let start_settings = args.iter().any(|a| a == "--settings");
    let mut cli_size: Option<(i32, i32)> = None;
    if let Some(pos) = args.iter().position(|a| a == "--size") {
        if let Some(raw) = args.get(pos + 1) {
            if let Some((ws, hs)) = raw.split_once('x') {
                if let (Ok(w), Ok(h)) = (ws.parse::<i32>(), hs.parse::<i32>()) {
                    cli_size = Some((w, h));
                }
            }
        }
    }
    if args.iter().any(|a| a == "--light") {
        app.set_set_theme_mode(SharedString::from("light"));
        app.invoke_apply_theme(false);
        if let Ok(mut s) = settings.lock() { s.theme_mode = "light".into(); }
    } else if args.iter().any(|a| a == "--dark") {
        app.set_set_theme_mode(SharedString::from("dark"));
        app.invoke_apply_theme(true);
        if let Ok(mut s) = settings.lock() { s.theme_mode = "dark".into(); }
    }
    if let Some(pos) = args.iter().position(|a| a == "--range") {
        if let Some(r) = args.get(pos + 1) {
            app.set_active_range(SharedString::from(r.as_str()));
        }
    }
    if let Some(pos) = args.iter().position(|a| a == "--category") {
        if let Some(c) = args.get(pos + 1) {
            app.set_active_category(SharedString::from(c.as_str()));
        }
    }
    if let Some(pos) = args.iter().position(|a| a == "--query") {
        if let Some(q) = args.get(pos + 1) {
            app.set_search_text(SharedString::from(q.as_str()));
        }
    }
    let updated_tag = args
        .iter()
        .position(|a| a == "--updated")
        .and_then(|pos| args.get(pos + 1))
        .cloned();
    let update_failed_msg = args
        .iter()
        .position(|a| a == "--update-failed")
        .and_then(|pos| args.get(pos + 1))
        .cloned();

    if start_hidden {
        is_visible.store(false, Ordering::SeqCst);
        release_hidden_cards(&app);
        win_hooks::trim_working_set();
        let _ = slint::run_event_loop_until_quit();
    } else {
        if let Some((width, height)) = cli_size {
            if let Ok(mut s) = settings.lock() { s.win_width = width; s.win_height = height; }
        }
        let (x, y) = win_hooks::cursor_position();
        show_popup_window(&app, &storage, &settings, &is_visible, &last_show_ms, (x, y), start_settings);
        if let Some(tag) = updated_tag {
            let msg = format!("✓ 已覆盖更新至 {tag}");
            app.set_update_message(msg.as_str().into());
            app.set_status_hint(msg.into());
        } else if let Some(err) = update_failed_msg {
            let msg = format!("覆盖更新失败，已自动回滚：{err}");
            app.set_update_message(msg.as_str().into());
            app.set_status_hint(msg.into());
        }
        let _ = slint::run_event_loop_until_quit();
    }

    ocr_tx.shutdown();
    win_hooks::shutdown_win_service();
    Ok(())
}

fn bind_note_save(app: &AppWindow, storage: &Storage) {
    let weak = app.as_weak(); let st = storage.clone();
    app.on_save_note(move |id, note| {
        if !ui_item_ops_ready(&st) { return; }
        if let Some(win) = weak.upgrade() {
            match st.update_note(id as i64, note.as_str()) {
                Ok(()) => { win.set_preview_note(note.trim().into()); win.set_note_editing(false); refresh_rows(&win, &st, Refresh::Rows); win.set_status_hint("✓ 备注已保存".into()); win.invoke_focus_root(); }
                Err(e) => win.set_status_hint(e.into()),
            }
        }
    });
}

#[cfg(test)]
mod ui_tests {
    use super::*;

    #[test]
    fn launch_flags_and_instance_validation() {
        let args = ["--safe-mode", "--hidden", "--instance-id", "QA_18-a"].map(String::from);
        let opts = LaunchOptions::parse(&args).unwrap();
        assert!(opts.safe_mode && !opts.diagnose);
        assert_eq!(opts.tag, Some("QA_18-a"));
        for invalid in ["", "测试", "a b", "../", "tag.", "1234567890123456789012345"] {
            assert!(LaunchOptions::parse(&["--instance-id".into(), invalid.into()]).is_err());
        }
        assert!(LaunchOptions::parse(&["--instance-id".into()]).is_err());
        assert!(LaunchOptions::parse(&["--diagnose-out".into()]).is_err());
        assert!(!LaunchOptions::parse(&["--query".into(), "--diagnose".into()]).unwrap().diagnose);
        assert_eq!(feedback_level("✓ 已保存"), 1);
        for word in ["失败", "错误", "拒绝", "损坏", "不可用"] {
            assert_eq!(feedback_level(word), -2);
        }
    }

    #[test]
    fn diagnose_out_is_redacted_and_replaces_atomically() {
        let store = storage::tests::fixture();
        store.upsert_text("private-body-987", "private-app").unwrap();
        let root = store.data_dir();
        drop(store);
        let db = root.join("litepaste.db");
        let before = std::fs::read(&db).unwrap();
        let output = root.join("报告.json");
        let args = ["--diagnose".into(), "--diagnose-out".into(), output.to_string_lossy().into_owned()];
        let opts = LaunchOptions::parse(&args).unwrap();
        assert!(opts.diagnose);
        std::fs::write(&output, "previous").unwrap();
        let report = diagnostics::collect_preopen_diagnostics(&root, &root, true);
        write_diagnostics(opts.output.unwrap(), &report).unwrap();
        assert_eq!(std::fs::read_to_string(&output).unwrap(), report);
        assert!(!report.contains("private-") && !report.contains("storage-tests"));
        let json: serde_json::Value = serde_json::from_str(&report).unwrap();
        assert_eq!(json["quick_check"], "ok");
        assert!(write_diagnostics(&db, &report).is_err());
        assert_eq!(std::fs::read(&db).unwrap(), before);
    }

    #[test]
    fn stale_ocr_completion_cannot_clear_newer_manual_request() {
        let store = storage::tests::fixture();
        let gen = 123456;
        store.generation.store(gen, Ordering::Release);
        let old = begin_ocr(gen, 42, false).unwrap();
        assert!(begin_ocr(gen, 42, false).is_none());
        let manual = begin_ocr(gen, 42, true).unwrap();
        assert!(!finish_ocr(&store, gen, 42, old));
        assert!(begin_ocr(gen, 42, false).is_none());
        store.generation.fetch_add(1, Ordering::AcqRel);
        let next = begin_ocr(gen + 1, 42, true).unwrap();
        assert!(!finish_ocr(&store, gen, 42, manual));
        assert!(finish_ocr(&store, gen + 1, 42, next));
    }

    #[test]
    fn ocr_error_cap_updates_in_place_and_sensitive_thumb_reuse_skips_lru() {
        let gen = 999_001;
        for id in 0..128 {
            record_ocr_error(gen, id, format!("err-{id}"));
        }
        record_ocr_error(gen, 5, "updated-5".into());
        {
            let mut errs = ocr_errors_map().lock().unwrap();
            assert_eq!(errs.get(&(gen, 5)).map(String::as_str), Some("updated-5"));
            assert_eq!(errs.len(), 128);
            errs.retain(|&(g, _), _| g != gen);
        }

        let store = storage::tests::fixture();
        let (id, _, _) = store.upsert_image(&[12, 34, 56, 255], None, 1, 1, "test").unwrap();
        let mut item = store.get_by_id(id).unwrap().unwrap();
        item.is_sensitive = true;
        item.source_exe.clear();
        let reused = Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::new(2, 2));
        let card = to_card_data_with_thumb(&item, "", Some(reused));
        assert!(card.has_thumb);
        assert!(!THUMB_CACHE.with(|c| c.borrow().contains_key(&id)));
        assert!(THUMB_PENDING.lock().unwrap().as_ref().is_none_or(|s| !s.contains(&(UI_MODEL_GENERATION.with(|g| g.get()), id))));
    }

    #[test]
    fn pending_search_dispatches_only_current_results_and_resets_secrets() {
        use slint::platform::{software_renderer::MinimalSoftwareWindow, Platform, WindowAdapter};
        struct Headless;
        impl Platform for Headless {
            fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
                Ok(MinimalSoftwareWindow::new(Default::default()))
            }
        }
        slint::platform::set_platform(Box::new(Headless)).unwrap();
        let app = AppWindow::new().unwrap();
        bind_shortcut_resolver(&app, Arc::new(Mutex::new(AppSettings::default())));
        let store = storage::tests::fixture();
        let fresh = store.upsert_text_full("needle", "test", "", None, None, true).unwrap() as i32;
        store.upsert_text("old", "test").unwrap();
        bind_search(&app, &store);
        let hits = Rc::new(RefCell::new(Vec::new()));
        for key in [13, 49, 46] {
            let hits = hits.clone();
            let weak = app.as_weak();
            let record = move || {
                let app = weak.upgrade().unwrap();
                assert!(!app.get_search_pending());
                if let Some(card) = app.get_items().row_data(0) { hits.borrow_mut().push(card.id); }
            };
            match key {
                13 => app.on_paste_selected(record),
                49 => app.on_paste_by_slot(move |slot| { assert_eq!(slot, 0); record(); }),
                _ => app.on_delete_selected(record),
            }
        }
        let copy = hits.clone();
        app.on_copy_only_item(move |id| copy.borrow_mut().push(id));
        let plain = hits.clone();
        app.on_paste_plain_item(move |id| plain.borrow_mut().push(id));
        for (key, ctrl) in [(13, false), (13, true), (49, true), (67, true), (46, false)] {
            app.set_search_text("old".into());
            refresh_ui_list(&app, &store);
            assert_ne!(app.get_items().row_data(0).unwrap().id, fresh);
            app.set_revealed_secret_id(fresh);
            app.set_backup_password("secret".into());
            app.set_backup_confirm("secret".into());
            app.set_backup_visible(true);
            app.set_backup_overwrite_confirm(true);
            app.set_search_text("needle".into());
            app.invoke_search_changed("needle".into());
            assert!(app.get_search_pending());
            assert_eq!(app.get_revealed_secret_id(), -1);
            assert!(app.get_backup_confirm().is_empty() && !app.get_backup_visible());
            assert!(app.get_backup_password().is_empty() && !app.get_backup_overwrite_confirm());
            assert!(app.invoke_dispatch_key(key, ctrl, false, false));
            assert_eq!(hits.take(), [fresh]);
            assert!(app.get_items().row_data(0).unwrap().is_sensitive);
        }
        app.set_search_text("not-found".into());
        app.invoke_search_changed("not-found".into());
        assert!(app.invoke_dispatch_key(13, false, false, false));
        assert!(hits.take().is_empty());
        app.set_revealed_secret_id(fresh);
        app.invoke_filter_changed("all".into(), "".into());
        assert_eq!(app.get_revealed_secret_id(), -1);
        let secret_item = store.get_by_id(fresh as i64).unwrap().unwrap();
        populate_preview(&app, &store, &secret_item);
        assert!(app.get_preview_open() && app.get_preview_sensitive() && app.get_revealed_secret_id() == -1);
        app.set_revealed_secret_id(fresh);
        app.set_preview_has_image(true);
        app.set_preview_image(build_slint_app_icon());
        app.set_preview_body("secret".into());
        app.set_preview_rich_source("private".into());
        app.invoke_close_subview();
        assert_eq!(app.get_revealed_secret_id(), -1);
        assert!(!app.get_preview_sensitive());
        assert!(app.get_preview_body().is_empty() && app.get_preview_rich_source().is_empty());
        assert!(!app.get_preview_has_image() && app.get_preview_image().size().width == 0);
        assert!(!app.get_query_failed());
        app.set_search_text("needle".into());
        refresh_ui_list(&app, &store);
        assert!(ui_item_ops_ready(&store));
        store.conn.lock().unwrap().execute_batch("BEGIN; DROP TABLE clips_fts;").unwrap();
        refresh_ui_list(&app, &store);
        assert!(app.get_query_failed() && !ui_item_ops_ready(&store));
        if std::env::var_os("LITEPASTE_RENDER_BATCH_A").is_some() {
            app.set_app_icon(build_slint_app_icon());
            app.on_feedback_level(|s| feedback_level(&s));
            app.window().set_size(slint::PhysicalSize::new(360, 720));
            app.show().unwrap();
            let snapshot = |name: &str| {
                let shot = app.window().take_snapshot().unwrap();
                image::save_buffer(format!("target/verification-logs/{name}.png"), shot.as_bytes(),
                    shot.width(), shot.height(), image::ColorType::Rgba8).unwrap();
            };
            snapshot("batch_a_query_error");
            app.set_settings_open(true);
            app.set_settings_tab("history".into());
            app.set_data_dir_mode_label("默认目录".into());
            app.set_data_dir_path("D:\\LitePaste\\data".into());
            app.set_status_hint("".into());
            snapshot("batch_a_backup");
            app.set_backup_password("sample".into());
            app.set_backup_confirm("sample".into());
            snapshot("batch_a_masked");
            app.set_backup_visible(true);
            snapshot("batch_a_visible");
            app.set_settings_open(false);
            app.invoke_reset_private_state();
            app.hide().unwrap();
        }
        assert_eq!(app.get_items().row_count(), 0);
        assert_eq!(app.get_selected_index(), -1);
        assert!(!app.get_status_hint().contains("needle"));
        store.conn.lock().unwrap().execute_batch("ROLLBACK").unwrap();
        refresh_ui_list(&app, &store);
        assert!(!app.get_query_failed() && ui_item_ops_ready(&store));
        assert_eq!(app.get_items().row_count(), 1);
        app.set_search_text("".into());
        for i in 0..90 { store.upsert_text(&format!("row {i}"), "test").unwrap(); }
        refresh_ui_list(&app, &store);
        assert_eq!(app.get_items().row_count(), 80);
        let first_page = app.get_items();
        let epoch = app.get_layout_epoch();
        app.set_loaded_limit(160);
        refresh_rows(&app, &store, Refresh::Append);
        assert_eq!(first_page.row_count(), 92);
        assert_eq!(app.get_layout_epoch(), epoch);
        assert_eq!(first_page.row_data(0).unwrap().card_width, 0.0);
        drop(first_page);
        release_hidden_cards(&app);
        assert_eq!(app.get_items().row_count(), 0);
        assert_eq!(app.get_loaded_limit(), 80);
        assert_ne!(app.get_layout_epoch(), epoch);
        if std::env::var_os("LITEPASTE_RENDER_BATCH_B").is_some() { render_batch_b(&app); }
    }

    fn render_batch_b(app: &AppWindow) {
        use slint::platform::{WindowEvent, Key};
        bind_card_geometry(app);
        app.on_feedback_level(|s| feedback_level(&s));
        app.set_search_text("".into());
        app.set_app_icon(build_slint_app_icon());
        app.set_groups(Rc::new(VecModel::from((1..10).map(|id| GroupTabData {
            id, name: format!("设计资料 {id}").into(), count: 5,
        }).collect::<Vec<_>>())).into());
        app.set_source_apps(app.get_groups());
        app.set_items(Rc::new(VecModel::from((0..9).map(|id| ClipCardData {
            id, kind: if id == 0 { "image" } else { "text" }.into(),
            note: if id == 1 { "会议纪要" } else { "" }.into(),
            preview: format!("第 {} 条记录 · 版本发布计划", id+1).into(),
            meta: if id == 0 { "Snipaste · 1920×1080" } else { "VS Code · 文本 · 128 字" }.into(),
            time_text: "刚刚".into(), has_ocr: id == 0, ocr_text:"设计草稿".into(),
            ext_action: "open_url".into(), ..Default::default()
        }).collect::<Vec<_>>())).into());
        app.set_total_count(9);
        app.set_selected_index(1);
        app.window().set_size(slint::PhysicalSize::new(360, 660));
        app.show().unwrap();
        let snapshot = |name: &str| {
            let _ = app.window().take_snapshot().unwrap();
            slint::platform::update_timers_and_animations();
            let shot = app.window().take_snapshot().unwrap();
            image::save_buffer(format!("target/verification-logs/batch_b_{name}.png"), shot.as_bytes(),
                shot.width(), shot.height(), image::ColorType::Rgba8).unwrap();
        };
        snapshot("360");
        app.set_safe_message(SAFE_MESSAGE.into());
        snapshot("safe");
        app.set_safe_message("".into());
        app.invoke_focus_search();
        snapshot("search");
        assert!(!app.invoke_dispatch_key(46,false,false,false));
        assert!(!app.invoke_dispatch_key(32,false,false,false));
        app.invoke_focus_root();
        app.window().set_size(slint::PhysicalSize::new(400,660));
        snapshot("400");
        let actions = Rc::new(RefCell::new(Vec::new()));
        let log = actions.clone(); app.on_copy_only_item(move |id| log.borrow_mut().push(("copy",id)));
        let log = actions.clone(); app.on_toggle_pin(move |id| log.borrow_mut().push(("star",id)));
        let log = actions.clone(); app.on_open_preview(move |id| log.borrow_mut().push(("preview",id)));
        let log = actions.clone(); app.on_delete_item(move |id| log.borrow_mut().push(("delete",id)));
        let rect = measured_card(1);
        for offset in [86.,64.,42.,20.] {
            let position = slint::LogicalPosition::new(rect.card_x + rect.card_width - offset, 70.+rect.card_y+16.);
            let button = slint::platform::PointerEventButton::Left;
            app.window().dispatch_event(WindowEvent::PointerMoved {position});
            app.window().dispatch_event(WindowEvent::PointerPressed {position,button});
            app.window().dispatch_event(WindowEvent::PointerReleased {position,button});
        }
        assert_eq!(*actions.borrow(), [("preview",1),("copy",1),("star",1),("delete",1)]);
        app.window().set_size(slint::PhysicalSize::new(440, 660));
        snapshot("440");
        app.window().dispatch_event(WindowEvent::PointerScrolled {
            position: slint::LogicalPosition::new(260.,55.), delta_x:0., delta_y:-120.,
        });
        snapshot("wheel");
        app.set_active_source_app("设计资料 2".into());
        app.set_group_bar_mode("app".into()); app.set_group_bar_open(true);
        snapshot("source");
        app.set_group_bar_open(false);
        app.set_active_source_app("".into());
        app.set_selected_index(0);
        snapshot("before_menu");
        assert!(app.invoke_dispatch_key(121,false,true,false));
        snapshot("menu");
        assert!(app.get_context_open());
        for _ in 0..4 { assert!(app.invoke_dispatch_key(40,false,false,false)); }
        snapshot("menu_down");
        let retry = Rc::new(std::cell::Cell::new(-1));
        let capture = retry.clone();
        app.on_retry_preview_ocr(move |id| capture.set(id));
        assert!(app.invoke_dispatch_key(13,false,false,false));
        assert_eq!(retry.get(),0);
        app.set_preview_kind("text".into());
        app.set_preview_body("项目讨论记录\n确认发布版本和验收时间。".into());
        app.set_preview_open(true);
        snapshot("detail");
        let key = |text: SharedString, down| app.window().dispatch_event(if down {
            WindowEvent::KeyPressed { text }
        } else { WindowEvent::KeyReleased { text } });
        let position = slint::LogicalPosition::new(58.,156.);
        app.window().dispatch_event(WindowEvent::PointerPressed {position,button:slint::platform::PointerEventButton::Left});
        app.window().dispatch_event(WindowEvent::PointerReleased {position,button:slint::platform::PointerEventButton::Left});
        key(Key::Control.into(),true); key("a".into(),true); key("a".into(),false); key(Key::Control.into(),false);
        snapshot("selection");
        assert!(app.get_preview_selection());
        assert!(!app.invoke_dispatch_key(67,true,false,false));
        app.set_note_editing(true);
        assert!(app.invoke_dispatch_key(27,false,false,false));
        assert!(!app.get_note_editing() && app.get_preview_open());
        app.set_preview_body("文本".repeat(11000).into());
        snapshot("large");
        app.invoke_close_subview();
        app.set_settings_open(true);
        app.window().set_size(slint::PhysicalSize::new(360,720));
        app.set_settings_tab("general".into());
        snapshot("general");
        app.set_settings_tab("clipboard".into());
        app.window().dispatch_event(WindowEvent::PointerScrolled {
            position: slint::LogicalPosition::new(200.,300.), delta_x:0., delta_y:-5000.,
        });
        snapshot("sound");
        app.set_settings_open(false);
        app.set_preview_kind("image".into());
        app.set_preview_ocr("软件渲染检查 · 识别文字".into());
        app.set_preview_has_image(true);
        app.set_preview_image(build_slint_app_icon());
        app.set_preview_open(true);
        snapshot("ocr");
        let position = slint::LogicalPosition::new(50.,628.);
        let button = slint::platform::PointerEventButton::Left;
        app.window().dispatch_event(WindowEvent::PointerPressed {position,button});
        app.window().dispatch_event(WindowEvent::PointerReleased {position,button});
        key(Key::Control.into(),true); key("a".into(),true); key("a".into(),false); key(Key::Control.into(),false);
        snapshot("ocr_selection");
        assert!(app.get_preview_selection());
        app.invoke_close_subview();
        app.set_preview_kind("text".into());
        app.set_preview_rich_source("<b>测试</b>".into());
        app.set_preview_body("测试".into());
        app.set_preview_open(true);
        snapshot("rich");
        app.invoke_close_subview();
        app.set_safe_message("".into());
        app.set_status_hint("".into());
        // 渲染浅色主题及快捷键/关于页快照，覆盖双主题对比度与整合后的卡片布局
        app.set_version_label(format!("v{} · 便携版", env!("CARGO_PKG_VERSION")).into());
        app.set_diag_summary("便携版 · Windows x86_64 · 标准模式\n剪贴板监听 正常　键盘钩子 正常\n唤醒键 Win+V　近期异常 0 条\n存储 默认目录\nSQLite 正常　全文索引 完整\n离线 OCR　运行库就绪 · 模型就绪".into());
        app.set_update_can_install(true);
        app.set_update_message("发现新版本 v1.2.0，可点击“立即更新”原地覆盖升级".into());
        app.set_settings_open(true);
        app.window().set_size(slint::PhysicalSize::new(360, 720));
        app.set_settings_tab("shortcut".into());
        snapshot("shortcuts");
        app.set_settings_tab("about".into());
        snapshot("about");
        app.set_set_theme_mode("light".into());
        app.invoke_apply_theme(false);
        app.set_settings_tab("general".into());
        snapshot("light_general");
        app.set_settings_open(false);
        app.window().set_size(slint::PhysicalSize::new(360, 660));
        snapshot("light_360");
        app.window().set_size(slint::PhysicalSize::new(440, 660));
        snapshot("light_440");
        app.set_update_can_install(false);
        app.set_update_message("".into());
        app.set_set_theme_mode("dark".into());
        app.invoke_apply_theme(true);
        app.window().set_size(slint::PhysicalSize::new(440, 660));
        let model = app.get_items();
        for cycle in 1..=20 {
            app.set_items(model.clone());
            reset_geometry(app, UI_MODEL_GENERATION.with(|g| g.get()));
            app.invoke_scroll_to_index(1);
            app.show().unwrap();
            let _ = app.window().take_snapshot().unwrap();
            slint::platform::update_timers_and_animations();
            assert_eq!(app.get_items().row_data(1).unwrap().card_height, 0.);
            assert!(GEOMETRY.with(|cache| cache.borrow().pending_scroll.is_none()));
            app.hide().unwrap();
            release_hidden_cards(app);
            if matches!(cycle, 1 | 10 | 20) {
                use windows::Win32::System::{ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX}, Threading::GetCurrentProcess};
                let mut stats = PROCESS_MEMORY_COUNTERS_EX::default();
                let size = std::mem::size_of_val(&stats) as u32;
                // Windows 以 cb 区分基础和扩展计数结构。
                unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), std::ptr::from_mut(&mut stats).cast(), size).ok().unwrap(); }
                println!("software-render test process cycle {cycle}: private={} working_set={} peak_ws={}",
                    stats.PrivateUsage, stats.WorkingSetSize, stats.PeakWorkingSetSize);
            }
        }
    }

    fn sample_file_cards(store:&Storage) -> (ClipItem,ClipItem,ClipItem) {
        let root=store.data_dir();let path=root.join("design_mockup_v2.png");
        let design=image::RgbaImage::from_fn(180,90,|x,y|image::Rgba(if x/30+y/30<4 {[39,91,151,255]} else {[249,160,86,255]}));
        design.save(&path).unwrap();
        let insert=|names:&[&str]| {
            let paths:Vec<_>=names.iter().map(|name|root.join(name).to_string_lossy().into_owned()).collect();
            let id=store.upsert_files(&paths,"UI-B 示例").unwrap();store.get_by_id(id).unwrap().unwrap()
        };
        let missing=insert(&["missing_doc.pdf"]);
        for name in ["README.md","archive.zip"] {std::fs::write(root.join(name),b"fixture").unwrap();}
        let multi=insert(&["README.md","archive.zip"]);let single=insert(&["design_mockup_v2.png"]);
        store.ensure_thumb_for_item(&single).unwrap();(store.get_by_id(single.id).unwrap().unwrap(),multi,missing)
    }

    #[test]
    fn file_cards_only_show_live_single_image_thumbnails() {
        let store=storage::tests::fixture();let (single,mut multi,mut missing)=sample_file_cards(&store);
                for remote in [r"\\offline-host\share\photo.png","//offline-host/share/photo.png"] {let mut unc=single.clone();unc.content=remote.into();assert!(store.resolve_image_source_path(&unc).is_none());let card=resolved_card(&store,&unc);assert!(!card.has_thumb && !card.file_missing);}
        for prefix in [r"\\offline-server\share\a.txt","//offline-server/share/a.txt","target"] {
            let mut mixed=multi.clone();mixed.content=format!("{prefix}\n{}",single.content);let card=resolved_card(&store,&mixed);
            assert!(!card.file_missing);assert_eq!(card.ext_action.as_str(),"reveal_file");
        }
        multi.thumb_path=single.thumb_path.clone();missing.thumb_path=single.thumb_path.clone();
        for (item,thumb,gone,preview) in [(&single,true,false,"design_mockup_v2.png"),(&multi,false,false,"README.md\narchive.zip"),(&missing,false,true,"missing_doc.pdf")] {
            let card=resolved_card(&store,item);assert_eq!(card.kind.as_str(),"files");assert_eq!(card.preview.as_str(),preview);assert_eq!((card.has_thumb,card.file_missing),(thumb,gone));
        }
    }

    fn snapshot_file_comparison(app:&AppWindow,store:&Storage) {
        let save=|name| {let _=app.window().take_snapshot().unwrap();let shot=app.window().take_snapshot().unwrap();image::save_buffer(name,shot.as_bytes(),shot.width(),shot.height(),image::ColorType::Rgba8).unwrap();};
        store.upsert_text("设计稿已更新，请核对配色。","UI-B 示例").unwrap();
        let (single,_,_)=sample_file_cards(store);
        let gradient=image::RgbaImage::from_fn(240,120,|x,y|image::Rgba([x as u8,(40+y) as u8,(235-x/2) as u8,255]));
        let (id,_,_)=store.upsert_image(gradient.as_raw(),None,240,120,"UI-B 示例").unwrap();store.update_ocr_text(id,"彩色渐变截图").unwrap();
        app.set_active_source_app("UI-B 示例".into());refresh_ui_list(app,store);
        for row in app.get_items().iter() {
            let item = store.get_by_id(row.id as i64).unwrap().unwrap();
            update_card(app, item.id, |row| *row = resolved_card(store, &item));
        }
        save("target/uib-cards-comparison.png");
        let model=app.get_items();assert_eq!(model.row_count(),5);let card=model.iter().find(|row|row.id==single.id as i32).unwrap();assert!(card.has_thumb && !card.file_missing);
        populate_preview(app,store,&single);resolve_preview(app,store,&single);assert!(app.get_preview_open() && app.get_preview_kind()=="files" && app.get_preview_has_image());assert!(app.get_preview_body().contains(&single.content));
        app.set_status_hint("保存失败：测试反馈".into());
        save("target/uib-files-detail-preview.png");
        app.invoke_close_subview();
        assert_eq!(app.get_preview_image().size().width, 0);
        app.set_status_hint("".into());
        app.set_active_source_app("".into());
    }

    #[test]
    fn external_action_url_whitelist() {
        let store=storage::tests::fixture();
        for (text,expected) in [("https://example.com","open_url"),("www.example.com","open_url"),("user@domain.com","send_email")] {
            let id=store.upsert_text(text,"test").unwrap(); let item=store.get_by_id(id).unwrap().unwrap();assert_eq!(compute_ext_action(&item),expected);
        }
        let id=store.upsert_text("plain","test").unwrap();let mut item=store.get_by_id(id).unwrap().unwrap();item.sub_kind="url".into();
        for bad in ["javascript:alert(1)","file:///C:/run.exe","cmd:test","https://example.com\ncmd:test"] { item.content=bad.into();assert_eq!(compute_ext_action(&item),"");assert!(clipboard::external_url(bad,false).is_err()); }
        let path=store.data_dir().join("file.txt");std::fs::write(&path,"test").unwrap();item.kind="files".into();item.content=path.to_string_lossy().into_owned();assert_eq!(compute_ext_action(&item),"reveal_file");
        item.kind="image".into();assert_eq!(compute_ext_action(&item),"save_image");
        assert!(clipboard::external_url("user@domain.com?subject=bad",true).is_err());
    }

    #[test]
    fn long_color_preview_uses_bounded_list_preview() {
        let store = storage::tests::fixture();
        let color = format!("hsla(210.12345,{}100.00000%, 50.00000%, 0.75000)", " ".repeat(30));
        assert!(color.len() > 64 && color.len() <= 128);
        store.upsert_text(&color, "test").unwrap();
        let item = store.query("all", "", "", 80).unwrap().0.remove(0);
        assert!(item.content.is_empty());
        assert_eq!(item.sub_kind, "color");
        assert!(to_card_data(&item, "", &store.data_dir()).is_color);
    }

    #[test]
    #[ignore = "需要桌面会话，生成加载更多布局截图"]
    fn render_load_more() {
        use slint::winit_030::winit::platform::windows::EventLoopBuilderExtWindows;
        let mut builder = slint::winit_030::winit::event_loop::EventLoop::<slint::winit_030::SlintEvent>::with_user_event();
        builder.with_any_thread(true);
        slint::BackendSelector::new().with_winit_event_loop_builder(builder).select().unwrap();
        let app = AppWindow::new().unwrap();
        bind_card_geometry(&app);
        bind_shortcut_resolver(&app, Arc::new(Mutex::new(AppSettings::default())));
        app.set_app_icon(build_slint_app_icon());
        app.set_set_wake_hotkey("Win+V".into());
        app.set_set_settings_hotkey("Alt+X".into());
        app.set_version_label(format!("v{} · 便携版", env!("CARGO_PKG_VERSION")).into());
        app.on_feedback_level(|text| feedback_level(&text));
        app.set_diag_summary("便携版 · Windows x86_64 · 标准模式\n剪贴板监听 正常　键盘钩子 正常\n唤醒键 Win+V　近期异常 0 条\n存储 未配置自定义目录\nSQLite 正常　全文索引 完整\n离线 OCR　运行库就绪 · 模型就绪".into());
        app.set_is_admin(false);
        app.set_data_dir_path("D:\\LitePasteVault\\LitePasteData".into());
        app.set_data_dir_mode_label("自定义目录".into());
        app.set_data_dir_is_custom(true);
        app.set_items(Rc::new(VecModel::from((0..12).map(|id| ClipCardData {
            id, kind: "text".into(), preview: if id == 2 { "第一行代码\n第二行代码\n第三行不应完整显示".into() } else { format!("测试记录 {}：100% user_id ＡＢＣ 😀", id + 1).into() },
            is_sensitive: id == 3, meta: "文本".into(), time_text: "2分钟前".into(), top_pinned:id==0, group_name:if id==0 { "工作资料".into() } else { "".into() }, ext_action:if id==0 { "open_url".into() } else { "".into() }, ..Default::default()
        }).collect::<Vec<_>>())).into());
        app.set_groups(Rc::new(VecModel::from(vec![GroupTabData {id:1,name:"工作资料".into(),count:12},GroupTabData {id:2,name:"账号与常用链接".into(),count:9},GroupTabData {id:3,name:"稍后处理".into(),count:3}])).into());
        app.set_total_count(160);
        app.set_set_auto_paste("single".into());
        let actions = Rc::new(RefCell::new(Vec::new()));
        let copied = actions.clone();
        app.on_copy_only_item(move |id| copied.borrow_mut().push(("copy", id)));
        let pasted = actions.clone();
        app.on_paste_item(move |id| pasted.borrow_mut().push(("paste", id)));
        let starred = actions.clone();
        app.on_toggle_pin(move |id| starred.borrow_mut().push(("star", id)));
        let previewed = actions.clone();
        app.on_open_preview(move |id| previewed.borrow_mut().push(("preview", id)));
        let deleted = actions.clone();
        app.on_delete_item(move |id| deleted.borrow_mut().push(("delete", id)));
        app.window().set_size(slint::LogicalSize::new(440.0, 660.0));
        let weak = app.as_weak();
        capture_hig_views(weak.clone(), 0, Box::new(move || {
            let app = weak.upgrade().unwrap();
            let snapshot = app.window().take_snapshot().unwrap();
            image::save_buffer("target/load-more-preview.png", snapshot.as_bytes(),
                snapshot.width(), snapshot.height(), image::ColorType::Rgba8).unwrap();
            use slint::platform::{PointerEventButton, WindowEvent};
            let row = measured_card(1);
            assert!((48.0..=58.0).contains(&row.card_height), "卡片高度 {}",row.card_height);
            let multiline = measured_card(2);
            assert!(multiline.card_height > row.card_height && multiline.card_height <= 78.0);
            let y = 70.0 + row.card_y + 6.0 + 10.0;
            let point = |x,y| slint::LogicalPosition::new(x,y);
            app.window().dispatch_event(WindowEvent::PointerMoved { position: point(row.card_x+25.0,y+20.0) });
            for offset in [64.0,42.0,86.0,20.0] {
                let position = point(row.card_x + row.card_width - offset,y);
                app.window().dispatch_event(WindowEvent::PointerMoved { position });
                let hovered = app.window().take_snapshot().unwrap();
                image::save_buffer("target/followup-hover-preview.png",hovered.as_bytes(),hovered.width(),hovered.height(),image::ColorType::Rgba8).unwrap();
                app.window().dispatch_event(WindowEvent::PointerPressed { position,button: PointerEventButton::Left });
                app.window().dispatch_event(WindowEvent::PointerReleased { position,button: PointerEventButton::Left });
            }
            assert_eq!(*actions.borrow(), [("copy", 1), ("star", 1), ("preview", 1), ("delete", 1)]);
            let drag_actions=actions.clone(); app.on_start_card_drag(move |id|drag_actions.borrow_mut().push(("drag",id)));
            let position=point(row.card_x+30.0,y+20.0);
            app.window().dispatch_event(WindowEvent::PointerPressed {position,button:PointerEventButton::Left});
            app.window().dispatch_event(WindowEvent::PointerMoved {position:point(position.x+7.0,position.y)});
            assert_eq!(actions.borrow().len(),4);
            app.window().dispatch_event(WindowEvent::PointerMoved {position:point(position.x+10.0,position.y)});
            app.window().dispatch_event(WindowEvent::PointerMoved {position:point(position.x+20.0,position.y)});
            app.window().dispatch_event(WindowEvent::PointerReleased {position:point(position.x+20.0,position.y),button:PointerEventButton::Left});
            assert_eq!(actions.borrow().last(),Some(&("drag",1)));
            assert_eq!(actions.borrow().len(),5);
            let top_actions=actions.clone(); app.on_toggle_top_pin(move |id| top_actions.borrow_mut().push(("top",id)));
            let position=point(row.card_x+row.card_width-132.0,y);
            app.window().dispatch_event(WindowEvent::PointerMoved { position });
            let _=app.window().take_snapshot().unwrap();
            app.window().dispatch_event(WindowEvent::PointerPressed {position,button:PointerEventButton::Left});
            app.window().dispatch_event(WindowEvent::PointerReleased {position,button:PointerEventButton::Left});
            assert_eq!(actions.borrow().last(),Some(&("top",1)));
            // 菜单操作必须绑定右击行，不能沿用旧选中项或穿透到卡片。
            let click = |position, button| {
                app.window().dispatch_event(WindowEvent::PointerMoved { position });
                app.window().dispatch_event(WindowEvent::PointerPressed { position, button });
                app.window().dispatch_event(WindowEvent::PointerReleased { position, button });
            };
            let anchor = point(row.card_x + 30.0, y + 20.0);
            click(anchor, PointerEventButton::Right);
            assert!(app.get_context_open());
            assert_eq!(app.get_selected_index(), 1);
            let _ = app.window().take_snapshot().unwrap();
            click(point(anchor.x + 35.0, anchor.y + 76.0), PointerEventButton::Left);
            assert!(!app.get_context_open());
            assert_eq!(actions.borrow().last(), Some(&("copy", 1)));
            app.set_selected_index(0);
            let slots=actions.clone(); app.on_paste_by_slot(move |slot|slots.borrow_mut().push(("slot",slot)));
            app.invoke_focus_root();
            assert!(app.invoke_dispatch_key(48,true,false,false));
            assert_eq!(actions.borrow().last(),Some(&("slot",9)));
            let key = |text: SharedString, pressed: bool| app.window().dispatch_event(if pressed { WindowEvent::KeyPressed { text } } else { WindowEvent::KeyReleased { text } });
            key(slint::platform::Key::Control.into(),true); key("0".into(),true);key("0".into(),false);key(slint::platform::Key::Control.into(),false);
            assert_eq!(actions.borrow().iter().filter(|a|**a==("slot",9)).count(),2);
            let plain_actions=actions.clone();app.on_paste_plain_item(move |id|plain_actions.borrow_mut().push(("plain",id)));
            app.invoke_focus_search();app.set_search_text("needle".into());let _=app.window().take_snapshot().unwrap();
            key(slint::platform::Key::Control.into(),true);key(slint::platform::Key::Return.into(),true);key(slint::platform::Key::Return.into(),false);key(slint::platform::Key::Control.into(),false);
            assert_eq!(actions.borrow().last(),Some(&("plain",0)));
            let previews=actions.clone(); app.on_preview_selected(move ||previews.borrow_mut().push(("preview-key",0)));
            key(slint::platform::Key::Control.into(),true);key(" ".into(),true);key(" ".into(),false);key(slint::platform::Key::Control.into(),false);
            assert_eq!(actions.borrow().last(),Some(&("preview-key",0)));
            let count=actions.borrow().len();
            key(slint::platform::Key::Control.into(),true);key("c".into(),true);key("c".into(),false);key(slint::platform::Key::Control.into(),false);
            assert_eq!(actions.borrow().len(),count);
            key(" ".into(),true);key(" ".into(),false);assert!(app.get_search_text().contains(' '));
            assert!(!app.invoke_dispatch_key(37,false,false,false));
            app.set_search_text("".into());app.invoke_focus_root();let _=app.window().take_snapshot().unwrap();


            let store = storage::tests::fixture();
            let plain = store.upsert_text("ordinary", "test").unwrap();
            let protected = store.upsert_text("sensitive body", "test").unwrap();
            store.update_note(protected,"账号备注").unwrap();
            bind_search(&app, &store);
            app.set_search_text("sensitive".into());
            refresh_ui_list(&app, &store);
            assert_eq!(app.get_items().row_data(0).unwrap().id, protected as i32);
            app.set_search_text("".into());
            app.invoke_focus_search();
            let _ = app.window().take_snapshot().unwrap();
            for ch in ["o", "r", "d"] {
                key(ch.into(), true);
                key(ch.into(), false);
                assert!(app.get_search_pending());
            }
            assert_eq!(app.get_search_text(), "ord");
            key(slint::platform::Key::Control.into(), true);
            key(slint::platform::Key::Return.into(), true);
            key(slint::platform::Key::Return.into(), false);
            key(slint::platform::Key::Control.into(), false);
            assert!(!app.get_search_pending());
            assert_eq!(actions.borrow().last(), Some(&("plain", plain as i32)));
            app.set_search_text("".into());
            app.invoke_flush_pending_search();
            app.invoke_focus_root();
            let cfg = Arc::new(Mutex::new(AppSettings::default()));
            let on_save_error: SettingsSaveErrorHandler = Rc::new(|e, _| panic!("{e}"));
            bind_delete_callbacks(&app, &store, &cfg, on_save_error.clone());
            bind_group_callbacks(&app, &store, &cfg, on_save_error);
            app.invoke_open_group_bar("app".into());
            app.invoke_select_source_app("nonexistent-app".into());assert_eq!(app.get_total_count(),0);
            app.invoke_select_source_app("".into());assert_eq!(app.get_total_count(),2);
            let shot=app.window().take_snapshot().unwrap();image::save_buffer("target/v04-source-filter.png",shot.as_bytes(),shot.width(),shot.height(),image::ColorType::Rgba8).unwrap();
            app.invoke_open_group_bar("create".into()); app.set_group_input_text("回归分组".into());
            let shot=app.window().take_snapshot().unwrap();image::save_buffer("target/v03-create-group.png",shot.as_bytes(),shot.width(),shot.height(),image::ColorType::Rgba8).unwrap();
            key(slint::platform::Key::Return.into(),true);key(slint::platform::Key::Return.into(),false);
            let group=app.get_active_group_id(); assert!(group>0);
            app.invoke_open_assign_group(plain as i32);
            let shot=app.window().take_snapshot().unwrap();image::save_buffer("target/v03-assign-group.png",shot.as_bytes(),shot.width(),shot.height(),image::ColorType::Rgba8).unwrap();
            app.invoke_assign_clip_group(plain as i32,group);
            assert_eq!(app.get_total_count(),1);
            app.invoke_open_group_bar("rename".into()); assert_eq!(app.get_group_input_text(),"回归分组");
            app.set_group_input_text("改名后".into());app.invoke_submit_group_bar();assert_eq!(store.list_groups().unwrap()[0].name,"改名后");
            assert!(app.invoke_dispatch_key(9,false,false,false));assert_eq!(app.get_active_group_id(),0);
            assert!(app.invoke_dispatch_key(9,false,true,false));assert_eq!(app.get_active_group_id(),group);
            app.invoke_toggle_top_pin(plain as i32); assert!(store.get_by_id(plain).unwrap().unwrap().top_pinned);
            app.invoke_toggle_top_pin(plain as i32);
            app.invoke_delete_active_group();assert_eq!(store.get_by_id(plain).unwrap().unwrap().group_id,0);
            refresh_ui_list(&app,&store);
            app.invoke_delete_item(protected as i32);
            assert_eq!(app.get_confirm_kind(),"delete-one");
            assert!(store.get_by_id(protected).unwrap().is_some());
            let confirmation = app.window().take_snapshot().unwrap();
            image::save_buffer("target/alignment-confirm-preview.png",confirmation.as_bytes(),confirmation.width(),confirmation.height(),image::ColorType::Rgba8).unwrap();
            app.invoke_focus_root();
            app.window().dispatch_event(WindowEvent::KeyPressed { text: slint::platform::Key::Escape.into() });
            app.window().dispatch_event(WindowEvent::KeyReleased { text: slint::platform::Key::Escape.into() });
            assert!(app.get_confirm_kind().is_empty());
            assert!(store.get_by_id(protected).unwrap().is_some());
            app.invoke_delete_item(protected as i32);
            app.window().dispatch_event(WindowEvent::KeyPressed { text: slint::platform::Key::Return.into() });
            app.window().dispatch_event(WindowEvent::KeyReleased { text: slint::platform::Key::Return.into() });
            assert!(store.get_by_id(protected).unwrap().is_none());
            app.invoke_delete_item(plain as i32);
            assert!(app.get_confirm_kind().is_empty());
            app.invoke_undo_delete();
            assert!(store.get_by_id(plain).unwrap().is_some());
            assert!(store.get_by_id(protected).unwrap().is_none());
            app.invoke_undo_delete();
            assert_eq!(store.get_by_id(protected).unwrap().unwrap().note,"账号备注");
            app.invoke_clear_unpinned();
            assert_eq!(app.get_confirm_kind(),"clear-unpinned");
            app.invoke_confirm_proceed();
            assert_eq!(store.total_count(),0);
            app.invoke_undo_delete();
            assert_eq!(store.total_count(),2);
            bind_note_save(&app, &store);
            app.set_preview_id(protected as i32);
            app.set_preview_kind("text".into());
            app.set_preview_body("sensitive body".into());
            app.set_preview_note("更新后的账号备注 😀".into());
            app.set_preview_open(true);
            app.set_preview_rich_source("<p>示例 <strong>富文本</strong></p>".into());
            app.set_preview_body("示例 富文本".into());
            let shot=app.window().take_snapshot().unwrap();image::save_buffer("target/v04-rich-preview.png",shot.as_bytes(),shot.width(),shot.height(),image::ColorType::Rgba8).unwrap();
            app.set_preview_source_mode(true);
            let shot=app.window().take_snapshot().unwrap();image::save_buffer("target/v04-rich-source.png",shot.as_bytes(),shot.width(),shot.height(),image::ColorType::Rgba8).unwrap();
            app.set_preview_rich_source("".into());app.set_preview_source_mode(false);
            app.set_note_editing(true);
            let note = app.window().take_snapshot().unwrap();
            image::save_buffer("target/alignment-note-preview.png",note.as_bytes(),note.width(),note.height(),image::ColorType::Rgba8).unwrap();
            app.window().dispatch_event(WindowEvent::KeyPressed { text: " ".into() });
            app.window().dispatch_event(WindowEvent::KeyReleased { text: " ".into() });
            assert!(app.get_preview_open());
            app.invoke_focus_root();
            let _ = app.window().take_snapshot().unwrap();
            assert!(!app.get_note_editing());
            app.set_note_editing(true);
            let _ = app.window().take_snapshot().unwrap();
            app.window().dispatch_event(WindowEvent::KeyPressed { text: slint::platform::Key::Return.into() });
            app.window().dispatch_event(WindowEvent::KeyReleased { text: slint::platform::Key::Return.into() });
            assert_eq!(store.get_by_id(protected).unwrap().unwrap().note,"更新后的账号备注 😀");
            assert!(!app.get_note_editing());
            app.window().dispatch_event(WindowEvent::KeyPressed { text: " ".into() });
            app.window().dispatch_event(WindowEvent::KeyReleased { text: " ".into() });
            assert!(!app.get_preview_open());
            assert!(app.get_preview_body().is_empty() && !app.get_preview_has_image());
            snapshot_file_comparison(&app,&store);
            snapshot_ocr_views(&app, &store);
            let weak_after_tip = app.as_weak();
            verify_v11_tooltips(app.as_weak(), Box::new(move || {
                let app = weak_after_tip.upgrade().unwrap();
                let (id, _, _) = store.upsert_image(&[40, 100, 120, 255], None, 1, 1, "thumb-test").unwrap();
                let item = store.get_by_id(id).unwrap().unwrap();
                std::fs::remove_file(&item.thumb_path).unwrap();
                let store_dir = store.data_dir();
                start_thumbnail_worker(store, app.as_weak(), Arc::new(AtomicBool::new(true)));
                let row = to_card_data(&item, "", &store_dir);
                assert!(!row.has_thumb);
                app.set_items(Rc::new(VecModel::from(vec![row])).into());
                queue_thumbnail(&item);
                finish_thumbnail_test(app.as_weak(), id, 250);
            }));
        }));
        app.run().unwrap();
    }

    fn verify_v11_tooltips(weak: slint::Weak<AppWindow>, next: Box<dyn FnOnce()>) {
        use slint::platform::{PointerEventButton, WindowEvent};
        let app = weak.upgrade().unwrap();
        app.invoke_apply_theme(true);
        app.set_settings_open(false);
        app.set_preview_open(false);
        app.window().set_size(slint::LogicalSize::new(440.0, 660.0));
        // 等待前序 360 -> 440 原生 WM_SIZE 在高 DPI 下落实后再派发 x=416 右上角坐标事件
        slint::Timer::single_shot(Duration::from_millis(150), move || {
            let app = weak.upgrade().unwrap();
            let blank = slint::LogicalPosition::new(42.0, 20.0);
            app.window().dispatch_event(WindowEvent::PointerMoved { position: blank });
            app.window().dispatch_event(WindowEvent::PointerPressed { position: blank, button: PointerEventButton::Left });
            app.window().dispatch_event(WindowEvent::PointerReleased { position: blank, button: PointerEventButton::Left });
            let _ = app.window().take_snapshot().unwrap();
            assert!(!app.invoke_is_tooltip_visible());

            // 1. 悬停右上角「偏好设置」纯图标按钮：0ms 尚未弹出，100ms 后弹出且右边缘严格 <= 432px 防裁切
            let set_pos = slint::LogicalPosition::new(416.0, 20.0);
            app.window().dispatch_event(WindowEvent::PointerMoved { position: set_pos });
            let _ = app.window().take_snapshot().unwrap();
            assert!(!app.invoke_is_tooltip_visible());

            slint::Timer::single_shot(Duration::from_millis(180), move || {
                let app = weak.upgrade().unwrap();
                let shot = app.window().take_snapshot().unwrap();
                assert!(app.invoke_is_tooltip_visible(), "100ms 后右上角纯图标按钮应弹出悬浮提示");
                assert_eq!(app.invoke_active_tooltip_text(), "偏好设置 · Ctrl+, / Alt+X");
                let tx = app.invoke_tooltip_rect_x();
                let tw = app.invoke_tooltip_rect_w();
                assert!(tx >= 7.5 && tx + tw <= 432.5, "悬浮提示右边缘贴边防溢出失效: x={tx}, w={tw}");
                image::save_buffer(
                    "target/v11-tooltip-top-right-dark.png",
                    shot.as_bytes(),
                    shot.width(),
                    shot.height(),
                    image::ColorType::Rgba8,
                )
                .unwrap();

                // 2. 横向跨越 6px 间隙滑向相邻「固定面板置顶」纯图标按钮：120ms 热窗口内 0ms 瞬时切换且动态响应改键
                let pin_pos = slint::LogicalPosition::new(382.0, 20.0);
                app.window().dispatch_event(WindowEvent::PointerMoved { position: pin_pos });
                let shot = app.window().take_snapshot().unwrap();
                assert!(app.invoke_is_tooltip_visible(), "相邻纯图标按钮间滑过应 0ms 即时切换提示");
                assert_eq!(app.invoke_active_tooltip_text(), "固定面板置顶 · Ctrl+P");
                let mut labels = app.get_sc_labels();
                labels.pin_window = "Alt+T".into();
                app.set_sc_labels(labels.clone());
                let _ = app.window().take_snapshot().unwrap();
                assert_eq!(app.invoke_active_tooltip_text(), "固定面板置顶 · Alt+T");
                labels.pin_window = "Ctrl+P".into();
                app.set_sc_labels(labels);
                image::save_buffer(
                    "target/v11-tooltip-handoff-dark.png",
                    shot.as_bytes(),
                    shot.width(),
                    shot.height(),
                    image::ColorType::Rgba8,
                )
                .unwrap();

                // 3. 移出纯图标按钮进入空白区域应 0ms 立即消失，绝不残留遮挡下方列表内容
                app.window().dispatch_event(WindowEvent::PointerMoved { position: blank });
                let _ = app.window().take_snapshot().unwrap();
                assert!(!app.invoke_is_tooltip_visible(), "移出图标按钮后提示层应 0ms 立即隐藏");
                app.window().dispatch_event(WindowEvent::PointerPressed { position: blank, button: PointerEventButton::Left });
                app.window().dispatch_event(WindowEvent::PointerReleased { position: blank, button: PointerEventButton::Left });

                // 4. 悬停右下角底栏「快捷键设置与速查」纯图标按钮：100ms 后弹出且自动向上翻转不越底边
                let kbd_pos = slint::LogicalPosition::new(412.0, 646.0);
                app.window().dispatch_event(WindowEvent::PointerMoved { position: kbd_pos });
                let _ = app.window().take_snapshot().unwrap();
                slint::Timer::single_shot(Duration::from_millis(180), move || {
                    let app = weak.upgrade().unwrap();
                    let shot = app.window().take_snapshot().unwrap();
                    assert!(app.invoke_is_tooltip_visible(), "底栏键盘纯图标按钮应弹出悬浮提示");
                    assert_eq!(app.invoke_active_tooltip_text(), "快捷键设置与速查 · Ctrl+K");
                    let ty = app.invoke_tooltip_rect_y();
                    let th = app.invoke_tooltip_rect_h();
                    assert!(ty + th <= 634.5, "底栏悬浮提示应自动上翻防裁切: y={ty}, h={th}");
                    image::save_buffer(
                        "target/v11-tooltip-bottom-flip-dark.png",
                        shot.as_bytes(),
                        shot.width(),
                        shot.height(),
                        image::ColorType::Rgba8,
                    )
                    .unwrap();

                    // 按下鼠标左键应 0ms 立即收起悬浮提示
                    app.window().dispatch_event(WindowEvent::PointerPressed {
                        position: blank,
                        button: PointerEventButton::Left,
                    });
                    app.window().dispatch_event(WindowEvent::PointerReleased {
                        position: blank,
                        button: PointerEventButton::Left,
                    });
                    assert!(!app.invoke_is_tooltip_visible());

                    // 5. 单独修饰键与边界滚轮事件均须 0ms 立即取消提示，且文字按钮 (QuietAction) 悬停 180ms 绝不弹出提示
                    app.window().dispatch_event(WindowEvent::PointerMoved { position: set_pos });
                    let _ = app.window().take_snapshot().unwrap();
                    slint::Timer::single_shot(Duration::from_millis(160), move || {
                        let app = weak.upgrade().unwrap();
                        let _ = app.window().take_snapshot().unwrap();
                        assert!(app.invoke_is_tooltip_visible());
                        app.window().dispatch_event(WindowEvent::KeyPressed {
                            text: slint::platform::Key::Shift.into(),
                        });
                        app.window().dispatch_event(WindowEvent::KeyReleased {
                            text: slint::platform::Key::Shift.into(),
                        });
                        let _ = app.window().take_snapshot().unwrap();
                        assert!(!app.invoke_is_tooltip_visible(), "单独修饰键按下应立即收起提示");

                        app.window().dispatch_event(WindowEvent::PointerMoved { position: blank });
                        let _ = app.window().take_snapshot().unwrap();
                        app.window().dispatch_event(WindowEvent::PointerMoved { position: kbd_pos });
                        let _ = app.window().take_snapshot().unwrap();
                        slint::Timer::single_shot(Duration::from_millis(160), move || {
                            let app = weak.upgrade().unwrap();
                            let _ = app.window().take_snapshot().unwrap();
                            assert!(app.invoke_is_tooltip_visible());
                            app.window().dispatch_event(WindowEvent::PointerScrolled {
                                position: kbd_pos,
                                delta_x: 0.0,
                                delta_y: 120.0,
                            });
                            let _ = app.window().take_snapshot().unwrap();
                            assert!(!app.invoke_is_tooltip_visible(), "边界滚轮滚动应立即收起提示");

                            // P1-07: 验证非激活面板低级钩子 WinEvent::DismissTooltip 对应的 invoke_dismiss_tooltip 0ms 收起提示
                            app.window().dispatch_event(WindowEvent::PointerMoved { position: blank });
                            let _ = app.window().take_snapshot().unwrap();
                            app.window().dispatch_event(WindowEvent::PointerMoved { position: set_pos });
                            let _ = app.window().take_snapshot().unwrap();
                            slint::Timer::single_shot(Duration::from_millis(150), move || {
                                let app = weak.upgrade().unwrap();
                                let _ = app.window().take_snapshot().unwrap();
                                assert!(app.invoke_is_tooltip_visible());
                                app.invoke_dismiss_tooltip();
                                assert!(!app.invoke_is_tooltip_visible(), "低级钩子按键消除通知应立即隐藏提示");

                                // P1-02 & P1-03: 验证备注编辑框不被自定义 Space->open_shortcuts 抢占，且 Ctrl+Shift+F10 不会误开右键菜单
                                assert!(!app.invoke_dispatch_key(121, true, true, false));
                                assert!(!app.get_context_open(), "Ctrl+Shift+F10 不应被误识别为 Shift+F10 菜单键");
                                app.set_preview_open(true);
                                app.set_note_editing(true);
                                app.window().dispatch_event(WindowEvent::KeyPressed { text: " ".into() });
                                app.window().dispatch_event(WindowEvent::KeyReleased { text: " ".into() });
                                assert!(app.get_preview_open() && !app.get_settings_open(), "编辑备注时输入空格绝不应抢占跳转设置");
                                app.set_note_editing(false);
                                app.set_preview_open(false);

                                // 负向断言：打开偏好设置页悬停顶部「完成 (Esc)」文字按钮 180ms 绝不触发悬浮提示
                                app.set_settings_open(true);
                                let text_btn_pos = slint::LogicalPosition::new(396.0, 58.0);
                                app.window().dispatch_event(WindowEvent::PointerMoved { position: text_btn_pos });
                                let _ = app.window().take_snapshot().unwrap();
                                slint::Timer::single_shot(Duration::from_millis(180), move || {
                                    let app = weak.upgrade().unwrap();
                                    let _ = app.window().take_snapshot().unwrap();
                                    assert!(!app.invoke_is_tooltip_visible(), "文字按钮绝不应弹出悬浮提示");
                                    app.set_settings_open(false);
                                    next();
                                });
                            });
                        });
                    });
                });
            });
        });
    }

    /// 在同一 Slint 平台线程内截取 Vision 设置页与图片预览 OCR 重识栏快照，避免多线程二次初始化 Slint 平台报错
    fn snapshot_ocr_views(app: &AppWindow, store: &Storage) {
        let (img_id, _, _) = store
            .upsert_image(&vec![240u8; 200 * 120 * 4], None, 200, 120, "OCR 预览示例")
            .unwrap();
        store
            .update_ocr_text(img_id, "LitePaste 自定义 OCR 引擎 2026\nfn main() -> Result<(), String>")
            .unwrap();
        let item = store.get_by_id(img_id).unwrap().unwrap();
        app.invoke_apply_theme(true);
        app.set_set_enable_ocr(true);
        app.set_set_ocr_backend("openai_vision".into());
        app.set_set_ocr_vision_url("http://127.0.0.1:11434/v1/chat/completions".into());
        app.set_set_ocr_vision_model("glm-ocr".into());
        app.set_set_ocr_has_api_key(true);
        app.set_ocr_test_status("自检通过：本地高精 (ORT 1.22.0)（82 ms）：LITEPASTE 2026".into());
        app.set_settings_open(true);
        app.set_settings_tab("clipboard".into());
        app.window().dispatch_event(slint::platform::WindowEvent::PointerScrolled {
            position: slint::LogicalPosition::new(220.0, 400.0),
            delta_x: 0.0,
            delta_y: -5000.0,
        });
        let shot = app.window().take_snapshot().unwrap();
        image::save_buffer(
            "target/ocr-vision-settings-dark-440.png",
            shot.as_bytes(),
            shot.width(),
            shot.height(),
            image::ColorType::Rgba8,
        )
        .unwrap();

        app.set_settings_open(false);
        populate_preview(app, store, &item);
        resolve_preview(app, store, &item);
        app.set_preview_ocr_status("已识别（本地高精 ORT 1.22.0）".into());
        let shot = app.window().take_snapshot().unwrap();
        image::save_buffer(
            "target/ocr-image-preview-dark-440.png",
            shot.as_bytes(),
            shot.width(),
            shot.height(),
            image::ColorType::Rgba8,
        )
        .unwrap();
        app.invoke_close_subview();
        app.set_set_ocr_backend("local_onnx".into());

        // 截取“发现新版本可原地一键更新”状态的通用设置底部视图（440px 深色 + 360px 浅色）
        app.set_version_label("v0.7.0 · 安装版".into());
        app.set_update_can_install(true);
        app.set_update_busy(false);
        app.set_update_url("https://github.com/s3qazx/LitePaste/releases/tag/v0.7.1".into());
        app.set_update_message("发现新版本 v0.7.1，可点击“立即更新”原地覆盖升级".into());
        app.set_settings_open(true);
        app.set_settings_tab("general".into());
        for (theme_name, dark, width) in [("dark", true, 440.0f32), ("light", false, 360.0f32)] {
            app.invoke_apply_theme(dark);
            app.window().set_size(slint::LogicalSize::new(width, 660.0));
            app.window().dispatch_event(slint::platform::WindowEvent::PointerScrolled {
                position: slint::LogicalPosition::new(width / 2.0, 400.0),
                delta_x: 0.0,
                delta_y: -5000.0,
            });
            let shot = app.window().take_snapshot().unwrap();
            image::save_buffer(
                format!("target/updater-ready-{theme_name}-{}.png", width as i32),
                shot.as_bytes(),
                shot.width(),
                shot.height(),
                image::ColorType::Rgba8,
            )
            .unwrap();
        }
        app.invoke_apply_theme(true);
        app.window().set_size(slint::LogicalSize::new(440.0, 660.0));
        app.set_settings_open(false);
        app.set_update_can_install(false);
        app.set_update_url("".into());
        app.set_update_message("".into());
    }

    fn capture_hig_views(weak: slint::Weak<AppWindow>, index: usize, done: Box<dyn FnOnce()>) {
        let app = weak.upgrade().unwrap();
        if index == 24 {
            app.set_settings_open(false);
            app.set_status_hint("".into());
            app.set_groups(Rc::new(VecModel::<GroupTabData>::default()).into());
            app.invoke_apply_theme(true);
            app.window().set_size(slint::LogicalSize::new(440.0, 660.0));
            slint::Timer::single_shot(Duration::from_millis(200), done);
            return;
        }
        let theme = if index < 12 { "dark" } else { "light" };
        let width = if index % 12 < 6 { 440.0 } else { 360.0 };
        let page = ["list", "clipboard", "history", "general", "shortcut", "about"][index % 6];
        app.invoke_apply_theme(theme == "dark");
        app.set_set_theme_mode(theme.into());
        app.window().set_size(slint::LogicalSize::new(width, 660.0));
        app.set_status_hint(if page == "about" { "✓ 已复制脱敏诊断报告（不含任何剪贴板正文与隐私路径）" } else { "" }.into());
        app.set_settings_open(page != "list");
        app.set_settings_tab(page.into());
        // 等待原生窗口尺寸和短过渡动画落实，截图才代表目标布局。
        slint::Timer::single_shot(Duration::from_millis(200), move || {
            let app = weak.upgrade().unwrap();
            let scale = app.window().scale_factor();
            let shot = app.window().take_snapshot().unwrap();
            assert!((shot.width() as f32 - width * scale).abs() <= 1.0);
            image::save_buffer(format!("target/hig-{theme}-{page}-{width}-{}.png", (scale * 100.0).round()),
                shot.as_bytes(), shot.width(), shot.height(), image::ColorType::Rgba8).unwrap();
            if page == "list" {
                use slint::platform::{PointerEventButton, WindowEvent};
                let click = |position, button| {
                    app.window().dispatch_event(WindowEvent::PointerMoved { position });
                    app.window().dispatch_event(WindowEvent::PointerPressed { position, button });
                    app.window().dispatch_event(WindowEvent::PointerReleased { position, button });
                };
                let first = measured_card(0);
                let point = slint::LogicalPosition::new(width - 40.0, 70.0 + first.card_y + 39.0);
                click(point, PointerEventButton::Right);
                assert!(app.get_context_open());
                assert_eq!(app.get_selected_index(), 0);
                let menu = app.window().take_snapshot().unwrap();
                image::save_buffer(format!("target/v1-context-menu-{theme}-{width}.png"),
                    menu.as_bytes(), menu.width(), menu.height(), image::ColorType::Rgba8).unwrap();
                assert!(app.invoke_dispatch_key(27, false, false, false));
                assert!(!app.get_context_open());
                assert!(app.invoke_dispatch_key(121, false, true, false));
                assert!(app.get_context_open());
                click(slint::LogicalPosition::new(25.0, 50.0), PointerEventButton::Left);
                assert!(!app.get_context_open());
                let row = app.get_items().row_data(3).unwrap();
                let rect = measured_card(3);
                let pill = slint::LogicalPosition::new(rect.card_x + 52.0, 70.0 + rect.card_y + 16.0);
                let body = slint::LogicalPosition::new(pill.x, pill.y + 20.0);
                app.window().dispatch_event(WindowEvent::PointerMoved { position: body });
                let masked = app.window().take_snapshot().unwrap();
                // 悬停时替换正文，遮罩行的像素必须完全相同。
                let mut changed = row.clone();
                changed.preview = "SHOULD NEVER RENDER".into();
                app.get_items().set_row_data(3, changed);
                let hidden = app.window().take_snapshot().unwrap();
                let stride = masked.width() as usize * 4;
                let region = ((body.y - 3.0) * scale) as usize * stride..((body.y + 10.0) * scale) as usize * stride;
                assert!(masked.as_bytes()[region.clone()] == hidden.as_bytes()[region.clone()]);
                app.get_items().set_row_data(3, row);
                assert_eq!(app.get_revealed_secret_id(), -1);
                click(pill, PointerEventButton::Left);
                assert_eq!(app.get_revealed_secret_id(), 3);
                let revealed = app.window().take_snapshot().unwrap();
                assert!(masked.as_bytes()[region.clone()] != revealed.as_bytes()[region]);
                click(pill, PointerEventButton::Left);
                assert_eq!(app.get_revealed_secret_id(), -1);
                let bottom = measured_card(8);
                click(slint::LogicalPosition::new(width - 25.0, 70.0 + bottom.card_y + 37.0), PointerEventButton::Right);
                assert!(app.get_context_open());
                assert_eq!(app.get_selected_index(), 8);
                let edge = app.window().take_snapshot().unwrap();
                image::save_buffer(format!("target/v1-menu-edge-{theme}-{width}.png"),
                    edge.as_bytes(), edge.width(), edge.height(), image::ColorType::Rgba8).unwrap();
                assert!(app.invoke_dispatch_key(27, false, false, false));
                app.set_selected_index(0);
                if width == 360.0 {
                    app.set_capture_paused(true);
                    app.set_safe_message(SAFE_MESSAGE.into());
                    let safe = app.window().take_snapshot().unwrap();
                    image::save_buffer(format!("target/v1-safe-{theme}-{width}.png"),
                        safe.as_bytes(), safe.width(), safe.height(), image::ColorType::Rgba8).unwrap();
                    app.set_safe_message("".into());
                    app.set_capture_paused(false);
                }
            }
            if page == "about" {
                image::save_buffer(format!("target/v1-about-{theme}-{width}.png"),
                    shot.as_bytes(), shot.width(), shot.height(), image::ColorType::Rgba8).unwrap();
            }
            if page == "general" || page == "clipboard" || page == "about" {
                app.window().dispatch_event(slint::platform::WindowEvent::PointerScrolled {
                    position: slint::LogicalPosition::new(width / 2.0, 400.0), delta_x: 0.0, delta_y: -5000.0,
                });
                slint::Timer::single_shot(Duration::from_millis(150), move || {
                    let app=weak.upgrade().unwrap();
                    let shot=app.window().take_snapshot().unwrap();
                    image::save_buffer(format!("target/v05-{theme}-{page}-bottom-{width}-{}.png", (scale * 100.0).round()),
                        shot.as_bytes(),shot.width(),shot.height(),image::ColorType::Rgba8).unwrap();
                    app.window().dispatch_event(slint::platform::WindowEvent::PointerScrolled {
                        position: slint::LogicalPosition::new(width / 2.0, 400.0), delta_x: 0.0, delta_y: 5000.0,
                    });
                    capture_hig_views(weak,index + 1,done);
                });
            } else { capture_hig_views(weak, index + 1, done); }
        });
    }

    fn finish_thumbnail_test(weak: slint::Weak<AppWindow>, id: i64, attempts: usize) {
        slint::Timer::single_shot(Duration::from_millis(20), move || {
            let app = weak.upgrade().unwrap();
            if app.get_items().row_data(0).unwrap().has_thumb {
                assert!(THUMB_CACHE.with(|cache| cache.borrow().contains_key(&id)));
                assert!(!THUMB_PENDING.lock().unwrap().as_ref().unwrap().contains(&(UI_MODEL_GENERATION.with(|g| g.get()), id)));
                slint::quit_event_loop().unwrap();
            } else {
                assert!(attempts > 0, "后台缩略图未更新对应行");
                finish_thumbnail_test(weak, id, attempts - 1);
            }
        });
    }

}
