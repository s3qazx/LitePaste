use crate::{bridge, App, Msg, Page, PrefsMsg, PreviewMsg};
use ::windows::Win32::{
    Foundation::{HWND, LPARAM, RECT, WPARAM},
    System::Threading::GetCurrentThreadId,
    UI::{HiDpi::GetDpiForWindow, WindowsAndMessaging::*},
};
use iced::window::raw_window_handle::RawWindowHandle;
use iced::{
    event, keyboard, mouse, widget::operation, window, Element, Event, Size, Subscription, Task,
    Theme,
};
use litepaste_core::{icon, storage::AppSettings, view_model, win_hooks as hooks};
use std::collections::HashMap;
use std::time::Duration;
use zeroize::Zeroize;

const POPUP_MIN: Size = Size::new(360., 440.);
const POPUP_MAX: Size = Size::new(640., 4000.);

fn resize_mask(dir: window::Direction) -> i32 {
    use window::Direction::*;
    match dir {
        West => 1,
        East => 2,
        North => 4,
        South => 8,
        NorthWest => 5,
        NorthEast => 6,
        SouthWest => 9,
        SouthEast => 10,
    }
}

fn physical_size(size: Size, scale: f32) -> (i32, i32) {
    (
        (size.width * scale).round() as i32,
        (size.height * scale).round() as i32,
    )
}

fn geometry(cfg: &AppSettings) -> (i32, i32, i32, i32) {
    (cfg.last_x, cfg.last_y, cfg.win_width, cfg.win_height)
}

fn remember_geometry(cfg: &mut AppSettings, rect: RECT, scale: f32) -> bool {
    let old = geometry(cfg);
    if cfg.window_position == "remember" {
        (cfg.last_x, cfg.last_y) = (rect.left, rect.top);
    }
    // 屏幕坐标始终为物理像素，尺寸按最终所在显示器的 DPI 换算。
    cfg.win_width = ((rect.right - rect.left) as f32 / scale).round() as i32;
    cfg.win_height = ((rect.bottom - rect.top) as f32 / scale).round() as i32;
    geometry(cfg) != old
}

#[derive(Clone, Copy)]
struct WindowMotion {
    raw: isize,
    resizing: bool,
}

impl WindowMotion {
    fn update(self) {
        if hooks::popup_hwnd() != self.raw {
            return;
        }
        if !self.resizing {
            hooks::update_window_drag();
            return;
        }
        let scale = unsafe { GetDpiForWindow(HWND(self.raw as *mut _)) }.max(96) as f32 / 96.;
        hooks::update_window_resize(
            physical_size(POPUP_MIN, scale),
            physical_size(POPUP_MAX, scale),
        );
    }

    fn end(self) {
        if self.resizing {
            hooks::end_window_resize();
        } else {
            hooks::end_window_drag();
        }
    }
}

fn motion_timer(ticket: u64) -> Task<Msg> {
    Task::perform(
        async { std::thread::sleep(Duration::from_millis(16)) },
        move |_| Msg::WindowMotion(ticket),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Popup,
    Preview,
    Preferences,
}

impl Role {
    fn topmost(self, visible: bool, pinned: bool) -> bool {
        self != Role::Preferences || (visible && pinned)
    }
}

#[derive(Default)]
pub struct WindowRegistry {
    pub popup: Option<window::Id>,
    pub preview: Option<window::Id>,
    pub prefs: Option<window::Id>,
    roles: HashMap<window::Id, Role>,
    handles: HashMap<window::Id, isize>,
    anchor: (i32, i32),
    pub(crate) ctrl: bool,
    motion: Option<WindowMotion>,
    motion_ticket: u64,
}

impl WindowRegistry {
    fn raw(&self, role: Role) -> Option<isize> {
        let id = match role {
            Role::Popup => self.popup,
            Role::Preview => self.preview,
            Role::Preferences => self.prefs,
        }?;
        self.handles.get(&id).copied().filter(|raw| *raw != 0)
    }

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
        let icon = window::icon::from_rgba(icon::generate_app_icon_rgba_sized(64), 64, 64).ok();
        let (id, open) = window::open(window::Settings {
            icon,
            exit_on_close_request: false,
            ..settings
        });
        *self.slot(role) = Some(id);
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
    pub fn begin_window_motion(&mut self, edge: Option<window::Direction>) -> Task<Msg> {
        let Some(&raw) = self
            .registry
            .popup
            .and_then(|id| self.registry.handles.get(&id))
        else {
            return Task::none();
        };
        if !self.visible || raw == 0 || hooks::popup_hwnd() != raw || !hooks::left_button_down() {
            return Task::none();
        }
        self.finish_window_motion();
        let started = match edge {
            Some(dir) => hooks::start_window_resize(resize_mask(dir)),
            None => hooks::start_window_drag(),
        };
        if !started {
            return Task::none();
        }
        self.press = None;
        self.registry.motion = Some(WindowMotion {
            raw,
            resizing: edge.is_some(),
        });
        self.registry.motion_ticket += 1;
        motion_timer(self.registry.motion_ticket)
    }

    // 仅手势期间轮询物理左键。旧手势迟到的定时消息不能驱动下次拖拽。
    pub fn window_motion_tick(&mut self, ticket: u64) -> Task<Msg> {
        let Some(motion) = self
            .registry
            .motion
            .filter(|_| ticket == self.registry.motion_ticket)
        else {
            return Task::none();
        };
        if !self.visible || hooks::popup_hwnd() != motion.raw {
            self.finish_window_motion();
            return Task::none();
        }
        motion.update();
        if hooks::left_button_down() {
            motion_timer(ticket)
        } else {
            self.finish_window_motion();
            Task::none()
        }
    }

    fn finish_window_motion(&mut self) {
        let Some(motion) = self.registry.motion.take() else {
            return;
        };
        motion.end();
        if hooks::popup_hwnd() != motion.raw {
            return;
        }
        let hwnd = HWND(motion.raw as *mut _);
        let mut rect = RECT::default();
        if unsafe { GetWindowRect(hwnd, &mut rect) }.is_err() {
            return;
        }
        let scale = unsafe { GetDpiForWindow(hwnd) }.max(96) as f32 / 96.;
        if remember_geometry(&mut self.cfg, rect, scale) {
            self.persist_window_geometry();
        }
    }

    fn persist_window_geometry(&mut self) {
        let (x, y, w, h) = geometry(&self.cfg);
        if let Err(err) = self.storage.save_window_geometry(x, y, w, h, true) {
            self.status = format!("未能保存窗口位置和大小：{err}");
        }
    }

    // 偏好设置异步保存的是旧快照，不能覆盖期间已完成的缩放。
    pub fn reconcile_window_geometry(&mut self, saved: &mut AppSettings) {
        if geometry(saved) != geometry(&self.cfg) {
            (
                saved.last_x,
                saved.last_y,
                saved.win_width,
                saved.win_height,
            ) = geometry(&self.cfg);
            self.persist_window_geometry();
        }
    }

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
                | window::Event::Focused
                | window::Event::Unfocused,
            )
            | Event::Keyboard(
                keyboard::Event::KeyPressed { .. } | keyboard::Event::ModifiersChanged(_),
            )
            | Event::Mouse(
                mouse::Event::WheelScrolled { .. }
                | mouse::Event::CursorLeft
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
            Event::Window(window::Event::Focused) => {
                self.registry.ctrl = hooks::control_down();
                self.sync_window_layers(Some(role));
            }
            Event::Mouse(mouse::Event::CursorLeft) if role == Role::Popup => self.clear_reveal(),
            Event::Mouse(mouse::Event::WheelScrolled { .. }) if role == Role::Popup => {
                self.pause_hover_for_scroll()
            }
            Event::Window(window::Event::Unfocused) => {
                if role == Role::Popup {
                    self.clear_reveal();
                }
                self.registry.ctrl = self.visible && hooks::control_down();
                if role == Role::Preferences {
                    return self.handle_prefs(PrefsMsg::Blur);
                }
            }
            Event::Window(window::Event::Resized(size)) if role == Role::Popup => {
                self.size = size;
                self.viewport = Self::list_height(size.height, self.protected);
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
            // WS_EX_NOACTIVATE 下点击主面板不会发出 Focused 事件。
            Event::Mouse(mouse::Event::ButtonPressed(_))
                if self.visible && self.pinned && role == Role::Popup =>
            {
                self.sync_window_layers(Some(role));
            }
            Event::Mouse(mouse::Event::CursorMoved { position }) if role == Role::Popup => {
                let moved = self.cursor != position;
                self.cursor = position;
                if let Some((clip, origin)) = self.press {
                    if position.distance(origin) >= 6.0 {
                        self.press = None;
                        if !self.demo {
                            if self
                                .history
                                .items
                                .iter()
                                .find(|item| item.id == clip)
                                .is_none_or(|item| self.is_masked(item))
                            {
                                return Err("已遮罩的记录不能直接拖出".into());
                            }
                            let db = self.storage.clone();
                            let mask_with_note = self.cfg.mask_with_note;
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
                                    if mask_with_note && !item.note.trim().is_empty() {
                                        return Err("已遮罩的记录不能直接拖出".into());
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
                if moved && self.hover_paused {
                    return Ok(self.resume_hover());
                }
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left))
                if role == Role::Popup =>
            {
                self.press = None;
                if let Some(motion) = self.registry.motion {
                    motion.update();
                    self.finish_window_motion();
                }
            }
            Event::Mouse(mouse::Event::ButtonReleased(_)) if role == Role::Preferences => {
                return Ok(self.prefs_tick())
            }
            _ => {}
        }
        Ok(Task::none())
    }

    pub fn open_prefs(&mut self, page: Page) -> Task<Msg> {
        let conceal = if self.visible && !self.pinned {
            self.conceal_popup()
        } else {
            Task::none()
        };
        let task = self.registry.open(
            Role::Preferences,
            window::Settings {
                size: Size::new(780., 560.),
                min_size: Some(Size::new(740., 500.)),
                position: window::Position::Centered,
                visible: false,
                level: if self.visible && self.pinned {
                    window::Level::AlwaysOnTop
                } else {
                    window::Level::Normal
                },
                ..Default::default()
            },
        );
        if let Some(raw) = self.registry.raw(Role::Preferences) {
            self.present_companion(Role::Preferences, raw);
        }
        Task::batch([conceal, task, self.prefs_open(page)])
    }

    pub fn open_preview(&mut self, id: i64) -> Task<Msg> {
        self.clear_reveal();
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
                visible: false,
                level: window::Level::AlwaysOnTop,
                ..Default::default()
            },
        );
        if let Some(raw) = self.registry.raw(Role::Preview) {
            self.present_companion(Role::Preview, raw);
        }
        Task::batch([task, self.preview_clip(id)])
    }

    fn present_companion(&self, role: Role, raw: isize) {
        let hwnd = HWND(raw as *mut _);
        let desired = match role {
            Role::Preferences => (780, 560),
            Role::Preview => (680, 540),
            Role::Popup => return,
        };
        let topmost = role.topmost(self.visible, self.pinned);
        let popup = self
            .registry
            .raw(Role::Popup)
            .filter(|_| topmost && self.visible)
            .and_then(|raw| {
                let mut rect = RECT::default();
                unsafe { GetWindowRect(HWND(raw as *mut _), &mut rect) }.ok()?;
                Some([rect.left, rect.top, rect.right, rect.bottom])
            });
        let (cx, cy) = popup
            .map(|[l, t, r, b]| (l + (r - l) / 2, t + (b - t) / 2))
            .unwrap_or_else(hooks::cursor_position);
        let (area, scale) = hooks::monitor_work_area(cx, cy);
        let (x, y, w, h) = view_model::companion_window_geometry(
            popup,
            [area.left, area.top, area.right, area.bottom],
            scale,
            desired,
        );
        unsafe {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
            // 物理坐标和尺寸来自同一工作区，不经 winit 的初始显示器缩放转换。
            if !IsZoomed(hwnd).as_bool() {
                let layer = if topmost {
                    HWND_TOPMOST
                } else {
                    HWND_NOTOPMOST
                };
                let _ = SetWindowPos(hwnd, layer, x, y, w, h, SET_WINDOW_POS_FLAGS(0));
            }
            let _ = ShowWindow(hwnd, SW_SHOW);
        }
        self.sync_window_layers(Some(role));
        hooks::activate_hwnd(raw);
    }

    pub fn sync_window_layers(&self, front: Option<Role>) {
        // 只调整层级发生改变的窗口，最后才提升目标窗口，避免盖住模态文件框。
        for role in [Role::Popup, Role::Preferences, Role::Preview]
            .into_iter()
            .filter(|role| Some(*role) != front)
            .chain(front)
        {
            if role == Role::Popup && !self.visible {
                continue;
            }
            let Some(raw) = self.registry.raw(role) else {
                continue;
            };
            let hwnd = HWND(raw as *mut _);
            let topmost = role.topmost(self.visible, self.pinned);
            unsafe {
                let current = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0;
                if current != topmost || (topmost && Some(role) == front) {
                    let layer = if topmost {
                        HWND_TOPMOST
                    } else {
                        HWND_NOTOPMOST
                    };
                    let _ = SetWindowPos(
                        hwnd,
                        layer,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
                    );
                }
            }
        }
    }

    pub fn sync_capture_protection(&self) -> Result<(), String> {
        let mut result = Ok(());
        for &raw in self.registry.handles.values() {
            if let Err(err) = hooks::set_capture_protection(raw, self.cfg.prevent_capture) {
                result = Err(err);
            }
        }
        result
    }

    pub fn sync_preview(&mut self) -> Task<Msg> {
        if self.registry.preview.is_some() {
            return match self.selected() {
                // 仅用户主动打开详情时展示有备注的原文，搜索与自动跟随不能揭示它。
                Some(id)
                    if self.preview.id != Some(id)
                        && self
                            .history
                            .current()
                            .is_some_and(|item| self.is_masked(item)) =>
                {
                    self.close_role(Role::Preview)
                }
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
                if let Some(task) = self.prefs_close_request() {
                    return task;
                }
                self.prefs_closed();
            }
        }
        let close = self.registry.close(role);
        if self.demo
            && !self.visible
            && self.registry.prefs.is_none()
            && self.registry.preview.is_none()
        {
            return close.chain(iced::exit());
        }
        close
    }

    pub fn show(&mut self, target: isize, cursor: (i32, i32)) -> Task<Msg> {
        self.finish_window_motion();
        self.target = target;
        self.visible = true;
        self.search_focused =
            (self.cfg.default_focus_search && !self.pinned) || self.page != Page::List;
        let caret = (self.cfg.window_position == "caret")
            .then(|| hooks::caret_screen_position(target))
            .flatten();
        let point = if self.cfg.window_position == "remember"
            && self.cfg.last_x != i32::MIN
            && self.cfg.last_y != i32::MIN
        {
            (self.cfg.last_x, self.cfg.last_y)
        } else {
            caret.unwrap_or(cursor)
        };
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
        self.viewport = Self::list_height(self.size.height, self.protected);
        let mut tasks = vec![];
        if self.dirty
            || self.cfg.back_top_on_show
            || self
                .history
                .items
                .iter()
                .any(|i| i.kind == "files" || i.sub_kind == "path")
        {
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
                    min_size: Some(POPUP_MIN),
                    max_size: Some(POPUP_MAX),
                    // 边框由面板自行命中，禁用 Win32 原生模态缩放。
                    resizable: false,
                    visible: false,
                    decorations: false,
                    transparent: true,
                    level: window::Level::AlwaysOnTop,
                    platform_specific: window::settings::PlatformSpecific {
                        skip_taskbar: !self.demo && !self.cfg.show_taskbar_icon,
                        // 保留 DWM 圆角，避免 winit 无边框阴影额外绘制顶部亮线。
                        undecorated_shadow: false,
                        corner_preference: window::settings::platform::CornerPreference::Round,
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
        self.registry.handles.insert(id, raw);
        hooks::track_window(raw, true);
        if self.cfg.prevent_capture {
            if let Err(err) = hooks::set_capture_protection(raw, true) {
                self.status = err;
            }
        }
        if raw == 0 {
            self.effective_backdrop = "solid".into();
            return window::set_mode(id, window::Mode::Windowed);
        }
        if role != Role::Popup {
            hooks::style_standard_hwnd(raw, self.theme() == Theme::Dark, &self.cfg.window_backdrop);
            self.present_companion(role, raw);
            return window::gain_focus(id);
        }
        if !self.visible {
            return self.reclaim();
        }
        // 演示模式没有托盘宿主，也必须显式登记当前主浮窗。
        hooks::register_popup_hwnd(raw);
        self.apply_styles();
        let (x, y) = self.registry.anchor;
        let scale = hooks::monitor_work_area(x, y).1;
        let (w, h) = physical_size(self.size, scale);
        unsafe {
            let hwnd = HWND(raw as *mut _);
            let _ = SetWindowPos(hwnd, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE);
            let _ = ShowWindow(hwnd, SW_SHOWNA);
        }
        hooks::set_panel_visible(true);
        self.registry.ctrl = hooks::control_down();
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
        let fg = unsafe { GetForegroundWindow() }.0 as isize;
        let front = self.registry.handles.iter().find_map(|(id, raw)| {
            (*raw == fg)
                .then(|| self.registry.roles.get(id).copied())
                .flatten()
        });
        self.sync_window_layers(front);
    }

    pub fn hide(&mut self) -> Task<Msg> {
        let close = self.conceal_popup();
        if self.demo && self.registry.prefs.is_none() {
            return close.chain(iced::exit());
        }
        close
    }

    pub(crate) fn conceal_popup(&mut self) -> Task<Msg> {
        self.finish_window_motion();
        self.clear_reveal();
        self.hover_paused = false;
        self.registry.ctrl = false;
        self.visible = false;
        self.search_waiting = false;
        self.press = None;
        self.pending_key = None;
        self.revision
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        self.loading = false;
        self.search_focused = false;
        self.page = Page::List;
        self.edit.zeroize();
        self.thumbs.clear();
        self.icons.clear();
        self.status.clear();
        hooks::set_panel_visible(false);
        self.preview_closed();
        let close = self.registry.close(Role::Preview);
        if let Some(raw) = self
            .registry
            .popup
            .and_then(|id| self.registry.handles.get(&id))
        {
            unsafe {
                let _ = ShowWindow(HWND(*raw as *mut _), SW_HIDE);
            }
        }
        self.sync_window_layers(None);
        if self.cfg.show_all_on_show {
            self.history.category = 0;
            self.history.group = 0;
            self.history.favorites = false;
            self.history.source.clear();
            self.dirty = true;
        }
        if self.cfg.auto_clear_search {
            self.history.query.clear();
            self.dirty = true;
        }
        close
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
        if let Some(motion) = self.registry.motion.take() {
            motion.end();
        }
        for &hwnd in self.registry.handles.values() {
            hooks::track_window(hwnd, false);
        }
        hooks::register_popup_hwnd(0);
        if !self.demo {
            hooks::request_shutdown();
            // 纯托盘启动时，winit 0.30 可能在 AboutToWait 里处理退出后再次等待。
            // UI 线程此时没有可关闭的窗口，留下空消息让它及时检查退出标记。
            unsafe {
                let _ = PostThreadMessageW(GetCurrentThreadId(), WM_NULL, WPARAM(0), LPARAM(0));
            }
        }
        if let Some(ocr) = &self.ocr {
            ocr.shutdown();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exits(task: Task<Msg>) -> bool {
        use iced::futures::{executor::block_on, StreamExt};
        use iced_test::runtime::{task, Action};
        task::into_stream(task).is_some_and(|stream| {
            block_on(stream.any(|action| async move { matches!(action, Action::Exit) }))
        })
    }

    #[test]
    fn popup_leave_wheel_and_blur_clear_hover_even_when_pinned() {
        let mut app = crate::tests::sample("hover-window");
        let _ = app.registry.open(Role::Popup, window::Settings::default());
        let popup = app.registry.popup.unwrap();
        app.pinned = true;
        let id = app.selected().unwrap();
        app.storage.update_note(id, "仅显示备注").unwrap();
        let task = app.query(true, false);
        crate::tests::drive(&mut app, task);
        for event in [
            Event::Mouse(mouse::Event::CursorLeft),
            Event::Window(window::Event::Unfocused),
            Event::Mouse(mouse::Event::WheelScrolled {
                delta: mouse::ScrollDelta::Lines { x: 0., y: 1. },
            }),
        ] {
            let _ = app.update(Msg::HoverEnter(id));
            let read = app.update(Msg::HoverDwell(app.hover_seq, id));
            crate::tests::drive(&mut app, read);
            assert!(app.is_revealed(id));
            let _ = app.update(Msg::Ui(popup, event));
            assert!(app.hovered_id.is_none() && app.revealed_clip.is_none());
        }
        let stationary = app.update(Msg::HoverEnter(id));
        assert!(iced_test::runtime::task::into_stream(stationary).is_none());
        let motion = Event::Mouse(mouse::Event::CursorMoved {
            position: iced::Point::new(45., 136.),
        });
        let resume = app.update(Msg::Ui(popup, motion));
        crate::tests::drive(&mut app, resume);
        assert!(app.is_revealed(id));
    }

    #[test]
    fn only_visible_pinned_popup_keeps_preferences_topmost() {
        for visible in [false, true] {
            for pinned in [false, true] {
                assert!(Role::Preview.topmost(visible, pinned));
                assert!(Role::Popup.topmost(visible, pinned));
                assert_eq!(
                    Role::Preferences.topmost(visible, pinned),
                    visible && pinned
                );
            }
        }
    }

    #[test]
    fn demo_preferences_outlive_hidden_popup_until_the_last_close() {
        let mut app = crate::tests::sample("demo-prefs");
        let _ = app.registry.open(Role::Popup, window::Settings::default());
        let _ = app.open_preview(app.history.items[0].id);
        app.registry.ctrl = true;
        app.pinned = false;
        let _ = app.open_prefs(Page::Settings);
        assert!(!app.visible && !app.registry.ctrl && app.registry.preview.is_none());
        let prefs = app.registry.prefs.unwrap();
        assert!(app.registry.popup.is_some());
        assert!(!exits(app.open_prefs(Page::Settings)));
        assert_eq!(app.registry.prefs, Some(prefs));
        assert!(!exits(app.hide()));
        assert!(exits(app.close_role(Role::Preferences)));
    }

    #[test]
    fn pinned_preferences_keep_popup_and_preview_until_hide() {
        let mut app = crate::tests::sample("pinned-prefs");
        app.pinned = true;
        let _ = app.open_preview(app.history.items[0].id);
        let _ = app.open_prefs(Page::Settings);
        assert!(app.visible && app.registry.preview.is_some());
        assert!(!exits(app.hide()));
        assert!(!app.visible && app.registry.preview.is_none() && app.registry.prefs.is_some());
        assert!(app.sync_capture_protection().is_ok());
        app.registry.handles.insert(app.registry.prefs.unwrap(), 0);
        assert!(app.sync_capture_protection().is_err());
    }

    #[test]
    fn resize_edges_match_win32_masks() {
        use window::Direction::*;
        let directions = [
            West, East, North, South, NorthWest, NorthEast, SouthWest, SouthEast,
        ];
        assert_eq!(directions.map(resize_mask), [1, 2, 4, 8, 5, 6, 9, 10]);
    }

    #[test]
    fn remembered_coordinates_are_physical_and_size_is_dip() {
        let mut cfg = AppSettings {
            window_position: "remember".into(),
            ..AppSettings::default()
        };
        for scale in [1., 1.25, 1.5, 2.] {
            let (w, h) = physical_size(Size::new(429., 615.), scale);
            let bounds = RECT {
                left: -1640,
                top: -220,
                right: -1640 + w,
                bottom: -220 + h,
            };
            remember_geometry(&mut cfg, bounds, scale);
            assert_eq!(geometry(&cfg), (-1640, -220, 429, 615));
            assert!(!remember_geometry(&mut cfg, bounds, scale));
        }
        assert_eq!(physical_size(POPUP_MIN, 1.5), (540, 660));
        assert_eq!(physical_size(POPUP_MAX, 1.5), (960, 6000));
    }

    #[test]
    fn following_cursor_preserves_the_previous_remembered_anchor() {
        let mut cfg = AppSettings {
            window_position: "follow".into(),
            last_x: 53,
            last_y: 112,
            ..AppSettings::default()
        };
        let changed = RECT {
            left: 12,
            top: 65,
            right: 612,
            bottom: 965,
        };
        assert!(remember_geometry(&mut cfg, changed, 1.5));
        assert_eq!(geometry(&cfg), (53, 112, 400, 600));
    }
}
