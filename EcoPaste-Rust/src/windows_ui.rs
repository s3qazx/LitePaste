use crate::{bridge, App, Msg, Page, PrefsMsg, PreviewMsg};
use ::windows::Win32::{Foundation::HWND, UI::WindowsAndMessaging::*};
use iced::window::raw_window_handle::RawWindowHandle;
use iced::{
    event, keyboard, mouse, widget::operation, window, Element, Event, Size, Subscription, Task,
    Theme,
};
use litepaste_core::{icon, view_model, win_hooks as hooks};
use std::collections::HashMap;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Popup,
    Preview,
    Preferences,
}

#[derive(Default)]
pub struct WindowRegistry {
    pub popup: Option<window::Id>,
    pub preview: Option<window::Id>,
    pub prefs: Option<window::Id>,
    roles: HashMap<window::Id, Role>,
    handles: HashMap<window::Id, isize>,
    anchor: (i32, i32),
    ctrl: bool,
    cold_open: Option<(window::Id, Instant)>,
    slow_start: bool,
}

impl WindowRegistry {
    fn slot(&mut self, role: Role) -> &mut Option<window::Id> {
        match role {
            Role::Popup => &mut self.popup,
            Role::Preview => &mut self.preview,
            Role::Preferences => &mut self.prefs,
        }
    }

    fn open(&mut self, role: Role, settings: window::Settings) -> Task<Msg> {
        if let Some(id) = *self.slot(role) {
            return window::gain_focus(id);
        }
        let cold = self.roles.is_empty();
        if cold
            && self.slow_start
            && std::env::var_os("ICED_BACKEND").is_none()
            && std::env::var_os("WGPU_BACKEND").is_none()
        {
            // Iced 在最后一扇窗口销毁时释放合成器。慢驱动只在本进程下次冷建窗时切换。
            std::env::set_var("ICED_BACKEND", "tiny-skia,wgpu");
        }
        let icon = window::icon::from_rgba(icon::generate_app_icon_rgba_sized(64), 64, 64).ok();
        let (id, open) = window::open(window::Settings {
            icon,
            exit_on_close_request: false,
            ..settings
        });
        *self.slot(role) = Some(id);
        if cold {
            self.cold_open = Some((id, Instant::now()));
        }
        self.roles.insert(id, role);
        open.then(|id| {
            window::run(id, move |win| {
                let raw = match win.window_handle().map(|h| h.as_raw()) {
                    Ok(RawWindowHandle::Win32(handle)) => handle.hwnd.get(),
                    _ => 0,
                };
                Msg::Ready(id, raw)
            })
        })
    }

    fn close(&mut self, role: Role) -> Task<Msg> {
        let Some(id) = self.slot(role).take() else {
            return Task::none();
        };
        self.roles.remove(&id);
        if let Some(raw) = self.handles.remove(&id) {
            hooks::track_window(raw, false);
        }
        window::close(id)
    }
}

impl App {
    pub fn title(&self, id: window::Id) -> String {
        match self.registry.roles.get(&id) {
            Some(Role::Preview) => "LitePaste 预览",
            Some(Role::Preferences) => "LitePaste 偏好设置",
            _ => "LitePaste",
        }
        .into()
    }

    pub fn view(&self, id: window::Id) -> Element<'_, Msg> {
        match self.registry.roles.get(&id) {
            Some(Role::Preview) => self.preview_view(),
            Some(Role::Preferences) => self.preferences_view(),
            Some(Role::Popup) if self.visible => self.popup(),
            _ => iced::widget::space().into(),
        }
    }

    pub fn subscription(&self) -> Subscription<Msg> {
        let events = event::listen_with(|event, status, id| match &event {
            // 输入框已消费的文字由 on_input 更新，不能再走全局的首字符兜底。
            Event::Keyboard(keyboard::Event::KeyPressed {
                key: keyboard::Key::Character(_),
                text: Some(text),
                modifiers,
                ..
            }) if status == event::Status::Captured
                && !modifiers.control()
                && !modifiers.alt()
                && !modifiers.logo()
                && !text.trim().is_empty() =>
            {
                None
            }
            Event::Window(
                window::Event::Resized(_)
                | window::Event::CloseRequested
                | window::Event::Unfocused,
            )
            | Event::Keyboard(
                keyboard::Event::KeyPressed { .. } | keyboard::Event::ModifiersChanged(_),
            )
            | Event::Mouse(
                mouse::Event::WheelScrolled { .. }
                | mouse::Event::CursorMoved { .. }
                | mouse::Event::ButtonReleased(_)
                | mouse::Event::ButtonPressed(_),
            ) => Some(Msg::Ui(id, event)),
            _ => None,
        });
        let frames = if self.probe.is_some() {
            window::frames().map(Msg::ProbeFrame)
        } else {
            Subscription::none()
        };
        Subscription::batch([events, bridge::subscription(), frames])
    }

    pub fn ui_event(&mut self, id: window::Id, event: Event) -> Result<Task<Msg>, String> {
        let Some(&role) = self.registry.roles.get(&id) else {
            return Ok(Task::none());
        };
        match event {
            Event::Window(window::Event::CloseRequested) => return Ok(self.close_role(role)),
            Event::Window(window::Event::Unfocused) if role == Role::Preferences => {
                return self.handle_prefs(PrefsMsg::Blur)
            }
            Event::Window(window::Event::Resized(size)) if role == Role::Popup => {
                self.size = size;
                self.viewport = (size.height - 108.).max(100.);
                self.load_assets();
            }
            Event::Keyboard(keyboard::Event::ModifiersChanged(mods)) => {
                self.registry.ctrl = mods.control()
            }
            Event::Keyboard(keyboard::Event::KeyPressed {
                key,
                text,
                modifiers,
                repeat,
                ..
            }) => {
                if role == Role::Popup
                    && self.visible
                    && self.page == Page::List
                    && matches!(key, keyboard::Key::Character(_))
                    && !modifiers.control()
                    && !modifiers.alt()
                    && !modifiers.logo()
                {
                    if let Some(value) =
                        text.filter(|s| !s.trim().is_empty() && !s.chars().any(char::is_control))
                    {
                        return self.type_to_search(&value);
                    }
                }
                let vk = crate::keyboard::virtual_key(&key);
                if vk == 0 || repeat && !matches!(vk, 0x21..=0x28) {
                    return Ok(Task::none());
                }
                let (c, s, a, w) = (
                    modifiers.control(),
                    modifiers.shift(),
                    modifiers.alt(),
                    modifiers.logo(),
                );
                if role == Role::Preferences {
                    return Ok(self.prefs_key(vk, c, s, a, w));
                }
                if role == Role::Preview && self.preview.editing {
                    if vk == 0x1b {
                        return self.handle_preview(PreviewMsg::CancelNote);
                    }
                    return Ok(Task::none());
                }
                if !w {
                    return self.key_action(vk, c, s, a, role == Role::Preview);
                }
            }
            Event::Mouse(mouse::Event::WheelScrolled { delta })
                if role == Role::Preview && self.registry.ctrl =>
            {
                self.preview_zoom(match delta {
                    mouse::ScrollDelta::Lines { y, .. } | mouse::ScrollDelta::Pixels { y, .. } => y,
                });
            }
            Event::Mouse(mouse::Event::CursorMoved { position }) if role == Role::Popup => {
                self.cursor = position;
                if let Some((clip, origin)) = self.press {
                    if position.distance(origin) >= 6.0 {
                        self.press = None;
                        if !self.demo {
                            let db = self.storage.clone();
                            let generation = self.list_generation;
                            return Ok(Task::perform(
                                async move {
                                    let stale = || {
                                        generation != db.generation()
                                            || hooks::is_maintenance_paused()
                                    };
                                    if stale() {
                                        return Err("数据目录已切换，请重新拖出".into());
                                    }
                                    let item = db.get_by_id(clip)?.ok_or("记录已不存在")?;
                                    if item.is_sensitive {
                                        return Err("敏感记录不能直接拖出".into());
                                    }
                                    if stale() {
                                        return Err("数据目录已切换，请重新拖出".into());
                                    }
                                    hooks::start_ole_drag_for_item(&item, &db).map(|_| ())
                                },
                                Msg::Notice,
                            ));
                        }
                    }
                }
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left))
                if role == Role::Popup =>
            {
                self.press = None
            }
            Event::Mouse(mouse::Event::ButtonReleased(_)) if role == Role::Preferences => {
                return Ok(self.prefs_tick())
            }
            _ => {}
        }
        Ok(Task::none())
    }

    pub fn open_prefs(&mut self, page: Page) -> Task<Msg> {
        let task = self.registry.open(
            Role::Preferences,
            window::Settings {
                size: Size::new(780., 560.),
                min_size: Some(Size::new(740., 500.)),
                position: window::Position::Centered,
                ..Default::default()
            },
        );
        Task::batch([task, self.prefs_open(page)])
    }

    pub fn open_preview(&mut self, id: i64) -> Task<Msg> {
        self.page = Page::List;
        if let Some(i) = self.history.items.iter().position(|i| i.id == id) {
            self.history.selected = i;
        }
        let task = self.registry.open(
            Role::Preview,
            window::Settings {
                size: Size::new(680., 540.),
                min_size: Some(Size::new(480., 380.)),
                position: window::Position::Centered,
                ..Default::default()
            },
        );
        Task::batch([task, self.preview_clip(id)])
    }

    pub fn sync_preview(&mut self) -> Task<Msg> {
        if self.registry.preview.is_some() {
            return match self.selected() {
                Some(id) if self.preview.id != Some(id) => self.preview_clip(id),
                None => self.close_role(Role::Preview),
                _ => Task::none(),
            };
        }
        Task::none()
    }

    pub fn close_role(&mut self, role: Role) -> Task<Msg> {
        match role {
            Role::Popup => return self.hide(),
            Role::Preview => {
                self.registry.ctrl = false;
                self.preview_closed();
            }
            Role::Preferences => {
                if self.prefs.busy.is_some() {
                    self.status = "请等待当前操作完成".into();
                    return Task::none();
                }
                self.prefs_closed();
            }
        }
        let close = self.registry.close(role);
        if self.demo && self.registry.roles.is_empty() {
            return iced::exit();
        }
        close
    }

    pub fn show(&mut self, target: isize, cursor: (i32, i32)) -> Task<Msg> {
        self.target = target;
        self.visible = true;
        self.search_focused =
            (self.cfg.default_focus_search && !self.pinned) || self.page != Page::List;
        let caret = (self.cfg.window_position == "caret")
            .then(|| hooks::caret_screen_position(target))
            .flatten();
        let point = caret.unwrap_or(cursor);
        let (area, scale) = hooks::monitor_work_area(point.0, point.1);
        let (x, y, w, h) = view_model::popup_geometry(
            &self.cfg,
            point,
            [area.left, area.top, area.right, area.bottom],
            scale,
            caret.is_some(),
        );
        self.registry.anchor = (x, y);
        self.size = Size::new(w as f32 / scale, h as f32 / scale);
        self.viewport = (self.size.height - 108.).max(100.);
        let mut tasks = vec![];
        if self.dirty || self.cfg.back_top_on_show {
            tasks.push(self.query(self.cfg.back_top_on_show, false));
        } else {
            self.load_assets();
        }
        if let Some(id) = self.registry.popup {
            if let Some(&raw) = self.registry.handles.get(&id) {
                tasks.push(self.ready(id, raw));
            }
        } else {
            tasks.push(self.registry.open(
                Role::Popup,
                window::Settings {
                    size: self.size,
                    min_size: Some(Size::new(360., 440.)),
                    max_size: Some(Size::new(640., 4000.)),
                    visible: false,
                    decorations: false,
                    transparent: true,
                    level: window::Level::AlwaysOnTop,
                    platform_specific: window::settings::PlatformSpecific {
                        skip_taskbar: !self.demo && !self.cfg.show_taskbar_icon,
                        undecorated_shadow: true,
                        ..Default::default()
                    },
                    ..Default::default()
                },
            ));
        }
        Task::batch(tasks)
    }

    pub fn ready(&mut self, id: window::Id, raw: isize) -> Task<Msg> {
        let Some(role) = self.registry.roles.get(&id).copied() else {
            return Task::none();
        };
        if let Some((opening, start)) = self.registry.cold_open {
            if opening == id {
                self.registry.slow_start = start.elapsed() >= Duration::from_millis(45);
                self.registry.cold_open = None;
            }
        }
        self.registry.handles.insert(id, raw);
        hooks::track_window(raw, true);
        if raw == 0 {
            self.effective_backdrop = "solid".into();
            return window::set_mode(id, window::Mode::Windowed);
        }
        if role != Role::Popup {
            hooks::style_standard_hwnd(raw, self.theme() == Theme::Dark, &self.cfg.window_backdrop);
            return window::gain_focus(id);
        }
        if !self.visible {
            return self.reclaim();
        }
        self.apply_styles();
        let (x, y) = self.registry.anchor;
        let scale = hooks::monitor_work_area(x, y).1;
        let (w, h) = (
            (self.size.width * scale).round() as i32,
            (self.size.height * scale).round() as i32,
        );
        unsafe {
            let hwnd = HWND(raw as *mut _);
            let _ = SetWindowPos(hwnd, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE);
            let _ = ShowWindow(hwnd, SW_SHOWNA);
        }
        hooks::set_panel_visible(true);
        hooks::set_popup_navigation(!self.search_focused && !self.pinned && !self.demo);
        let scroll = self.scroll_selected();
        if self.search_focused {
            self.focus_popup();
            return scroll.chain(operation::focus("search"));
        }
        scroll
    }

    pub fn focus_popup(&mut self) {
        self.search_focused = true;
        if let Some(raw) = self
            .registry
            .popup
            .and_then(|id| self.registry.handles.get(&id))
        {
            hooks::focus_popup_hwnd(*raw);
        }
    }

    pub fn apply_styles(&mut self) {
        if self.pinned {
            hooks::set_popup_navigation(false);
        }
        let dark = self.theme() == Theme::Dark;
        let cfg = &self.cfg;
        for (&id, &raw) in &self.registry.handles {
            if Some(id) == self.registry.popup {
                let visible = self.visible
                    && self.search_focused
                    && unsafe { GetForegroundWindow() == HWND(raw as *mut _) };
                let ok = hooks::style_popup_hwnd(
                    raw,
                    dark,
                    &cfg.window_backdrop,
                    self.demo || cfg.show_taskbar_icon,
                    visible,
                );
                self.effective_backdrop = if ok {
                    cfg.window_backdrop.clone()
                } else {
                    "solid".into()
                };
            } else {
                hooks::style_standard_hwnd(raw, dark, &cfg.window_backdrop);
            }
        }
    }

    pub fn hide(&mut self) -> Task<Msg> {
        if self.demo {
            return iced::exit();
        }
        if !self.visible {
            return Task::none();
        }
        self.visible = false;
        self.press = None;
        self.pending_key = None;
        self.revision
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        self.loading = false;
        self.search_focused = false;
        self.page = Page::List;
        self.edit.clear();
        self.thumbs.clear();
        self.icons.clear();
        self.status.clear();
        hooks::set_panel_visible(false);
        let mut tasks = vec![self.close_role(Role::Preview)];
        let cfg = &mut self.cfg;
        if let Some(raw) = self
            .registry
            .popup
            .and_then(|id| self.registry.handles.get(&id))
        {
            if let Some((x, y, _, _)) = hooks::get_ui_window_rect() {
                let w = self.size.width.round() as i32;
                let h = self.size.height.round() as i32;
                if (x, y, w, h) != (cfg.last_x, cfg.last_y, cfg.win_width, cfg.win_height) {
                    (cfg.last_x, cfg.last_y, cfg.win_width, cfg.win_height) = (x, y, w, h);
                    let storage = self.storage.clone();
                    tasks.push(Task::perform(
                        async move { storage.save_window_geometry(x, y, w, h, true) },
                        Msg::Notice,
                    ));
                }
            }
            unsafe {
                let _ = ShowWindow(HWND(*raw as *mut _), SW_HIDE);
            }
        }
        if cfg.show_all_on_show {
            self.history.category = 0;
            self.history.group = 0;
            self.history.favorites = false;
            self.history.source.clear();
            self.dirty = true;
        }
        if cfg.auto_clear_search {
            self.history.query.clear();
            self.dirty = true;
        }
        Task::batch(tasks)
    }

    pub fn reclaim(&mut self) -> Task<Msg> {
        if self.visible {
            return Task::none();
        }
        self.assets.clear();
        self.history.items.clear();
        self.layout = Default::default();
        self.dirty = true;
        hooks::register_popup_hwnd(0);
        self.registry.close(Role::Popup).chain(Task::perform(
            async {
                std::thread::sleep(std::time::Duration::from_millis(150));
                hooks::trim_working_set();
            },
            |_| Msg::Notice(Ok(())),
        ))
    }
}

impl Drop for App {
    fn drop(&mut self) {
        for &hwnd in self.registry.handles.values() {
            hooks::track_window(hwnd, false);
        }
        hooks::register_popup_hwnd(0);
        if !self.demo {
            hooks::request_shutdown();
        }
        if let Some(ocr) = &self.ocr {
            ocr.shutdown();
        }
    }
}
