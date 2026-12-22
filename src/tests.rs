use super::*;
use iced::{
    futures::{executor::block_on, StreamExt},
    Element,
};
use iced_test::{
    runtime::{task, Action},
    Simulator,
};
use std::path::PathBuf;

pub fn sample(name: &str) -> App {
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/test-data")
        .join(format!(
            "{name}-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap()
        ));
    let storage = Storage::open_at(base).unwrap();
    history::seed_demo(&storage).unwrap();
    let cfg = AppSettings {
        theme_mode: "light".into(),
        ..Default::default()
    };
    let mut app = App::new(storage, cfg, true, false);
    app.visible = true;
    app.history.refresh(&app.storage, "updated", true).unwrap();
    app.layout = Layout::new(&app.history.items, "", false);
    app.search_focused = true;
    for item in app.history.items.iter().filter(|i| i.kind == "image") {
        let path = app
            .storage
            .ensure_thumb_at_generation(item, app.storage.generation())
            .unwrap();
        let image = ::image::open(path).unwrap().into_rgba8();
        app.thumbs.insert(
            item.id,
            iced::widget::image::Handle::from_rgba(image.width(), image.height(), image.into_raw()),
        );
    }
    app.prefs.sync(&app.cfg);
    app
}

pub fn drive(app: &mut App, task: Task<Msg>) {
    let mut tasks = vec![task];
    while let Some(task) = tasks.pop() {
        if let Some(mut stream) = task::into_stream(task) {
            while let Some(action) = block_on(stream.next()) {
                if let Action::Output(msg) = action {
                    tasks.push(app.update(msg));
                }
            }
        }
    }
}

fn simulator(view: Element<'_, Msg>, size: Size) -> Simulator<'_, Msg> {
    Simulator::with_size(
        iced::Settings {
            default_font: launch::FONT,
            ..Default::default()
        },
        size,
        view,
    )
}

pub fn capture(app: &App, name: &str, size: Size, view: Element<'_, Msg>) {
    let mut ui = simulator(view, size);
    let frame = ui.snapshot(&app.theme()).unwrap();
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/screenshots")
        .join(std::process::id().to_string());
    let path = base.join(format!("{name}.png"));
    assert!(frame.matches_image(&path).unwrap());
    assert!(
        ui.snapshot(&app.theme())
            .unwrap()
            .matches_image(path)
            .unwrap(),
        "连续帧不一致 {name}"
    );
}

#[test]
fn popup_and_preferences_visuals() {
    let mut app = sample("popup");
    assert_eq!(app.size, Size::new(380., 600.));
    capture(&app, "popup-light", app.size, app.popup());
    let mut ui = simulator(app.popup(), app.size);
    ui.click("图片").unwrap();
    assert!(ui
        .into_messages()
        .any(|msg| matches!(msg, Msg::Category(2))));
    app.page = Page::Menu(app.history.items[0].id);
    app.menu_point = Point::new(334., 163.);
    capture(&app, "popup-menu", app.size, app.popup());
    app.page = Page::List;
    app.cfg.theme_mode = "dark".into();
    capture(&app, "popup-dark", app.size, app.popup());
    app.cfg.card_density = "compact".into();
    app.layout = Layout::new(&app.history.items, "", true);
    capture(&app, "popup-compact", app.size, app.popup());
    app.cfg.theme_mode = "light".into();
    let size = Size::new(780., 560.);
    for tab in preferences::Tab::ALL {
        app.prefs.tab = tab;
        capture(
            &app,
            &format!("prefs-{}", tab.label().0),
            size,
            app.preferences_view(),
        );
    }
    app.cfg.theme_mode = "dark".into();
    app.prefs.tab = preferences::Tab::Clipboard;
    capture(&app, "prefs-dark", size, app.preferences_view());
    let mut ui = simulator(app.preferences_view(), size);
    ui.click("通用设置").unwrap();
    assert!(ui
        .into_messages()
        .any(|msg| matches!(msg, Msg::Prefs(PrefsMsg::Select(preferences::Tab::General)))));
}

#[test]
fn query_order_enter_and_hidden_state() {
    let mut app = sample("filter");
    let old = app.update(Msg::Search("海边".into()));
    let fresh = app.update(Msg::Search("Figma".into()));
    let _ = app.key_action(13, false, false, false, false).unwrap();
    assert!(app.pending_key.is_some());
    drive(&mut app, old);
    assert!(app.history.items.is_empty());
    drive(&mut app, fresh);
    assert_eq!(app.history.total, 1);
    assert_eq!(app.history.current().unwrap().source_app, "Figma");
    assert!(app.status.contains("演示模式"));
    app.visible = false;
    let last = app.revision.load(Ordering::Acquire);
    let _ = app.update(Msg::Refresh(Ok(())));
    assert!(app.dirty);
    assert_eq!(app.revision.load(Ordering::Acquire), last);
}

#[test]
fn keyboard_guards_and_undo() {
    let mut app = sample("commands");
    let task = app.update(Msg::Search("Figma".into()));
    drive(&mut app, task);
    let id = app.selected().unwrap();
    let task = app.key_action(0x2e, false, false, false, false).unwrap();
    drive(&mut app, task);
    assert_eq!(app.selected(), Some(id));
    assert_eq!(app.page, Page::List);
    let task = app.update(Msg::Search(String::new()));
    drive(&mut app, task);
    let protected = app.history.items.iter().find(|i| i.pinned).unwrap().id;
    let _ = app.handle(Msg::Open(Page::Delete(protected))).unwrap();
    assert_eq!(app.page, Page::Delete(protected));
    let task = app.handle(Msg::Confirm).unwrap();
    drive(&mut app, task);
    assert!(app.storage.get_by_id(protected).unwrap().is_none());
    assert!(app.can_undo);
    let task = app.handle(Msg::Undo).unwrap();
    drive(&mut app, task);
    assert!(app.storage.get_by_id(protected).unwrap().is_some());
}

#[test]
fn explicit_press_is_required_for_single_click() {
    let mut app = sample("gesture");
    let id = app.selected().unwrap();
    app.cfg.auto_paste = "single".into();
    let _ = app.handle(Msg::Release(id)).unwrap();
    let _ = app.handle(Msg::Press(id)).unwrap();
    assert_eq!(app.press.unwrap().0, id);
    let err = app.handle(Msg::Release(id)).err().unwrap();
    assert!(err.contains("演示模式"));
    assert!(app.press.is_none());
    assert!(app.handle(Msg::Release(id)).is_ok());
}

#[test]
fn invalidated_forms_cannot_write_and_old_callbacks_cannot_reopen() {
    let mut app = sample("generation");
    let id = app.selected().unwrap();
    let _ = app.handle(Msg::EditNote(id)).unwrap();
    app.edit = "old note".into();
    app.press = Some((id, Point::ORIGIN));
    app.pending_key = Some((13, false, false, false));
    let _ = app.reload_settings();
    assert!(app.history.items.is_empty() && app.press.is_none() && app.pending_key.is_none());
    assert!(app.edit.is_empty() && app.page == Page::List);
    assert!(app.handle(Msg::Confirm).is_err());
    app.list_generation = app.storage.generation().wrapping_add(1);
    let _ = app.update(Msg::Favorite(id));
    assert_eq!(app.writes, 0);
    assert!(app.status.contains("切换"));

    app.demo = false;
    let ticket = app.paste_epoch.load(Ordering::Acquire);
    let _ = app.update(Msg::Locked);
    let _ = app.update(Msg::Pasted(ticket, Err("expired".into())));
    assert!(!app.visible && app.registry.popup.is_none());
    app.demo = true;
}

#[test]
fn late_mutation_keeps_new_editor_and_import_alive() {
    let mut app = sample("late");
    let id = app.selected().unwrap();
    let task = app.update(Msg::Top(id));
    let _ = app.update(Msg::Open(Page::NewGroup));
    let _ = app.update(Msg::Edit("new draft".into()));
    app.importing = true;
    drive(&mut app, task);
    assert_eq!(app.writes, 0);
    assert_eq!(app.page, Page::NewGroup);
    assert_eq!(app.edit, "new draft");
    assert!(app.importing);
}

#[test]
fn popup_view_with_ten_thousand_rows() {
    use std::{hint::black_box, time::Instant};
    let mut app = sample("perf");
    let mut item = app
        .history
        .items
        .iter()
        .find(|i| i.kind == "text")
        .unwrap()
        .clone();
    item.preview = "LitePaste · 万条本地历史滚动测试".into();
    app.history.items = (1..=10000)
        .map(|id| {
            item.id = id;
            item.clone()
        })
        .collect();
    app.history.total = app.history.items.len();
    app.layout = Layout::new(&app.history.items, "", false);
    let mut times = Vec::with_capacity(1000);
    for n in 0..1000 {
        let i = (n * 173) % 10000;
        app.offset = app.layout.prefix_y[i];
        app.history.selected = i;
        let t = Instant::now();
        let tree = black_box(app.popup());
        times.push(t.elapsed().as_nanos());
        drop(tree);
    }
    times.sort_unstable();
    println!(
        "Popup 10000 rows / 1000 view() calls, p50={} ns p95={} ns p99={} ns",
        times[500], times[950], times[990]
    );
    assert!(app.layout.range(app.offset, app.viewport).len() <= 16);
}

#[test]
fn protection_banner_and_query_retry_do_not_disclose_details() {
    let mut app = sample("protection");
    app.safe_mode = true;
    let _ = app.configured(app.cfg.clone(), false);
    assert_eq!(app.viewport, app.size.height - 140.);
    let mut view = simulator(app.popup(), app.size);
    view.find("安全模式：已暂停采集与自动清理").unwrap();
    view.click("备份与恢复").unwrap();
    let open = view
        .into_messages()
        .find(|m| matches!(m, Msg::Open(Page::Privacy)))
        .unwrap();
    let _ = app.update(open);
    assert!(app.prefs.tab == preferences::Tab::Privacy);
    assert!(!app.visible);
    // 普通面板打开设置后已收起，隐藏期间迟到的错误不能清除旧列表。
    let hidden = app.revision.load(Ordering::Acquire);
    let _ = app.update(Msg::Loaded(hidden, Err("late".into())));
    assert!(app.query_error.is_none() && app.selected().is_some());
    dispatch(&mut app, Msg::Wake(0, (60, 64), false));
    let ticket = app.revision.load(Ordering::Acquire);
    let _ = app.update(Msg::Loaded(ticket, Err("private.db 详情".into())));
    assert!(app.selected().is_none());
    assert!(app.check_list().is_err());
    assert!(!app.query_error.as_ref().unwrap().contains("private.db"));
    capture(&app, "popup-protection", app.size, app.popup());
    let mut view = simulator(app.popup(), app.size);
    view.find("历史记录查询失败").unwrap();
    assert!(view.find("剪贴板是空的").is_err());
    view.click("重新查询").unwrap();
    let retry = view
        .into_messages()
        .find(|m| matches!(m, Msg::RetryQuery))
        .unwrap();
    let task = app.update(retry);
    drive(&mut app, task);
    assert!(app.query_error.is_none() && app.selected().is_some());
}

#[test]
fn search_coalesces_five_keys_and_tracks_the_preview() {
    let mut app = sample("coalesce");
    let old = app
        .history
        .items
        .iter()
        .find(|i| i.source_app != "Figma" && !i.is_sensitive)
        .unwrap()
        .id;
    let preview = app.open_preview(old);
    drive(&mut app, preview);
    let window = app.registry.preview.unwrap();
    let pending = ["F", "Fi", "Fig", "Figm", "Figma"].map(|q| app.update(Msg::Search(q.into())));
    let before = app.revision.load(Ordering::Acquire);
    for task in pending {
        drive(&mut app, task);
        assert_eq!(app.registry.preview, Some(window));
    }
    assert_eq!(app.revision.load(Ordering::Acquire), before + 1);
    assert_eq!(app.history.current().unwrap().source_app, "Figma");
    assert_eq!(app.preview.id, app.selected());
    assert_ne!(app.preview.id, Some(old));
    let pending = app.update(Msg::Search("no result".into()));
    let clear = app.update(Msg::Search(String::new()));
    drive(&mut app, clear);
    let restored = app.history.total;
    drive(&mut app, pending);
    assert!(restored > 1 && app.history.total == restored);
    let empty = app.update(Msg::Search("no matching result 038293".into()));
    drive(&mut app, empty);
    assert!(app.registry.preview.is_none());
}

fn dispatch(app: &mut App, message: Msg) {
    let task = app.update(message);
    drive(app, task);
}

#[test]
fn gear_click_hides_demo_panel_and_preview_without_quitting() {
    let mut app = sample("demo-gear");
    let id = app.selected().unwrap();
    dispatch(&mut app, Msg::Detail(id));
    assert!(app.preview.ready());
    let mut ui = simulator(app.popup(), app.size);
    ui.point_at(Point::new(app.size.width - 23.0, 22.));
    ui.simulate(iced_test::simulator::click());
    let actions = ui.into_messages().collect::<Vec<_>>();
    assert!(matches!(actions.as_slice(), [Msg::Open(Page::Settings)]));
    let task = app.update(actions.into_iter().next().unwrap());
    assert!(!app.visible && !app.preview.ready() && app.registry.prefs.is_some());
    let mut stream = task::into_stream(task).unwrap();
    while let Some(action) = block_on(stream.next()) {
        assert!(!matches!(action, Action::Exit));
    }
}

#[test]
fn masked_text_and_image_use_only_one_ephemeral_preview() {
    let mut app = sample("single-reveal");
    let text = app.selected().unwrap();
    let img = app
        .history
        .items
        .iter()
        .find(|i| i.kind == "image")
        .unwrap()
        .id;
    let first = app.storage.get_by_id(text).unwrap().unwrap().preview;
    let path = app.storage.get_by_id(img).unwrap().unwrap().thumb_path;
    assert!(!first.is_empty() && std::path::Path::new(&path).exists());
    let stale = app.query(false, false);
    let pending = app.update(Msg::SetSensitive(text, true));
    assert!(app.history.current().unwrap().preview.is_empty());
    assert!(app.layout.rows[0].body.is_empty());
    drive(&mut app, pending);
    drive(&mut app, stale);
    dispatch(&mut app, Msg::SetSensitive(img, true));
    assert!(app.storage.get_by_id(text).unwrap().unwrap().is_sensitive);
    assert!(app.storage.get_by_id(img).unwrap().unwrap().is_sensitive);
    assert!(app.thumbs.is_empty() && !std::path::Path::new(&path).exists());
    assert!(app
        .history
        .items
        .iter()
        .filter(|i| i.is_sensitive)
        .all(|i| i.preview.is_empty() && i.content.is_empty() && i.image_path.is_empty()));
    capture(&app, "popup-masked", app.size, app.popup());
    let mut ui = simulator(app.popup(), app.size);
    ui.click("显示").unwrap();
    let messages = ui.into_messages().collect::<Vec<_>>();
    assert!(messages
        .iter()
        .any(|m| matches!(m, Msg::ToggleReveal(id) if *id == text)));
    assert!(!messages
        .iter()
        .any(|m| matches!(m, Msg::Press(_) | Msg::Write(..) | Msg::Double(_))));
    dispatch(&mut app, Msg::ToggleReveal(text));
    assert!(app.is_revealed(text));
    assert_eq!(*app.revealed_clip.as_ref().unwrap().text_preview, first);
    capture(&app, "popup-revealed", app.size, app.popup());
    dispatch(&mut app, Msg::ToggleReveal(img));
    let clip = app.revealed_clip.as_ref().unwrap();
    assert_eq!(clip.id, img);
    assert!(clip.thumb.is_some() && clip.text_preview.is_empty());
    assert!(app.thumbs.is_empty() && !std::path::Path::new(&path).exists());
    capture(&app, "popup-revealed-image", app.size, app.popup());
    dispatch(&mut app, Msg::ToggleReveal(img));
    assert!(app.revealed_clip.is_none());
    dispatch(&mut app, Msg::SetSensitive(text, false));
    dispatch(&mut app, Msg::SetSensitive(img, false));
    assert!(!app.storage.get_by_id(img).unwrap().unwrap().is_sensitive);
    assert_eq!(
        app.history
            .items
            .iter()
            .find(|i| i.id == text)
            .unwrap()
            .preview,
        first
    );
}

#[test]
fn reveal_cannot_resurface_after_navigation_hide_or_lock() {
    let mut app = sample("reveal-races");
    let a = app
        .storage
        .upsert_text_full("private-a", "应用", "", None, None, true)
        .unwrap();
    let b = app
        .storage
        .upsert_text_full("private-b", "应用", "", None, None, true)
        .unwrap();
    dispatch(&mut app, Msg::Refresh(Ok(())));
    let first = app.update(Msg::ToggleReveal(a));
    dispatch(&mut app, Msg::ToggleReveal(b));
    drive(&mut app, first);
    assert!(app.is_revealed(b) && !app.is_revealed(a));
    dispatch(&mut app, Msg::Press(a));
    assert!(app.revealed_clip.is_none());
    let stale = app.update(Msg::ToggleReveal(a));
    dispatch(&mut app, Msg::Category(1));
    drive(&mut app, stale);
    assert!(app.reveal_id().is_none());
    dispatch(&mut app, Msg::ToggleReveal(a));
    let query = app.update(Msg::Search("private-a".into()));
    assert!(app.reveal_id().is_none());
    drive(&mut app, query);
    assert!(app.history.current().unwrap().match_source.is_empty());
    dispatch(&mut app, Msg::ToggleReveal(a));
    let hide = app.conceal_popup();
    drive(&mut app, hide);
    assert!(!app.visible && app.reveal_id().is_none());
    app.visible = true;
    let late = app.update(Msg::ToggleReveal(a));
    dispatch(&mut app, Msg::Locked);
    drive(&mut app, late);
    assert!(app.reveal_id().is_none() && app.history.items.is_empty());
}

#[test]
fn shield_is_immediate_persistent_and_requires_preview_consent() {
    let mut app = sample("global-shield");
    let id = app.selected().unwrap();
    assert!(shortcuts::is_hook_panel_nav_key(
        0x48, true, false, false, false
    ));
    let toggle = app.key_action(0x48, true, false, false, false).unwrap();
    assert!(app.cfg.privacy_mode && app.thumbs.is_empty());
    assert!(app
        .layout
        .rows
        .iter()
        .all(|r| r.body.is_empty() && r.thumb_key.is_none()));
    drive(&mut app, toggle);
    assert!(app.storage.load_settings().privacy_mode);
    assert!(app
        .history
        .items
        .iter()
        .all(|i| !i.is_sensitive && i.preview.is_empty()));
    capture(&app, "popup-shield", app.size, app.popup());
    app.cfg.theme_mode = "dark".into();
    app.cfg.card_density = "compact".into();
    app.size = Size::new(360., 440.);
    app.layout = Layout::masked(&app.history.items, true);
    capture(&app, "popup-shield-compact", app.size, app.popup());
    dispatch(&mut app, Msg::ToggleReveal(id));
    assert!(app.is_revealed(id));
    dispatch(&mut app, Msg::Detail(id));
    assert!(!app.is_revealed(id) && !app.preview.ready());
    dispatch(&mut app, Msg::Preview(PreviewMsg::Reveal));
    assert!(app.preview.ready());
    dispatch(&mut app, Msg::ToggleReveal(id));
    assert!(app.is_revealed(id) && !app.preview.ready());
    dispatch(&mut app, Msg::TogglePrivacy);
    assert!(!app.storage.load_settings().privacy_mode && app.revealed_clip.is_none());
    assert!(app.history.items.iter().any(|i| !i.preview.is_empty()));
    app.cfg.pause_hotkey = "Ctrl+H".into();
    let _ = app.key_action(0x48, true, false, false, false).unwrap();
    assert!(!app.cfg.privacy_mode);
    app.cfg.pause_hotkey.clear();
    app.cfg.panel_shortcuts.set("pin_window", "Ctrl+H".into());
    let _ = app.key_action(0x48, true, false, false, false).unwrap();
    assert!(app.pinned && !app.cfg.privacy_mode);
}

#[test]
fn badges_and_shield_never_disable_quick_paste_or_enter() {
    let mut app = sample("badges");
    for (mode, held, shown) in [
        ("hide", true, false),
        ("hold_ctrl", true, true),
        ("hold_ctrl", false, false),
        ("always", false, true),
    ] {
        dispatch(
            &mut app,
            Msg::Prefs(PrefsMsg::Set(preferences::Setting::ShortcutBadges(mode))),
        );
        dispatch(&mut app, Msg::ControlChanged(held));
        assert_eq!(app.storage.load_settings().shortcut_badges, mode);
        let mut ui = simulator(app.popup(), app.size);
        assert_eq!(ui.find("Ctrl+1").is_ok(), shown);
        assert!(ui.find("Ctrl+F").is_err());
        drop(ui);
        if mode == "hold_ctrl" && shown {
            capture(&app, "popup-ctrl", app.size, app.popup());
        }
        // 演示库到达真正的写入入口就拦截，确保测试绝不触碰系统剪贴板。
        assert!(
            matches!(app.key_action(0x31, true, false, false, false), Err(e) if e.contains("演示模式"))
        );
    }
    dispatch(&mut app, Msg::TogglePrivacy);
    let id = app.selected().unwrap();
    assert!(
        matches!(app.key_action(13, false, false, false, false), Err(e) if e.contains("演示模式"))
    );
    assert!(matches!(app.handle(Msg::Double(id)), Err(e) if e.contains("演示模式")));
    dispatch(
        &mut app,
        Msg::Prefs(PrefsMsg::Set(preferences::Setting::PreventCapture(true))),
    );
    assert!(app.storage.load_settings().prevent_capture);
}
