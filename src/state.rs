use history::History;
use iced::{
    widget::{image, operation},
    window, Point, Size, Task, Theme,
};
use litepaste_core::{
    clipboard,
    ocr::OcrHandle,
    shortcuts,
    storage::{AppSettings, Storage},
    win_hooks as hooks,
};
use preferences::{Prefs, PrefsMsg};
use privacy::RevealedClip;
use std::{
    collections::{HashMap, HashSet},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
};
use widgets::virtual_list::Layout;
use windows::preview::{Preview, PreviewMsg};
use windows_ui::{Role, WindowRegistry};
use zeroize::Zeroize;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Page {
    List,
    Settings,
    Privacy,
    About,
    Shortcuts,
    Groups,
    Filter,
    NewGroup,
    Rename(i64),
    RemoveGroup(i64),
    Move(i64),
    Menu(i64),
    Note(i64),
    Delete(i64),
    Import,
    Clear,
}

#[derive(Clone)]
enum Msg {
    Wake(isize, (i32, i32), bool),
    Ready(window::Id, isize),
    Blur,
    Redraw,
    ProbeFrame(std::time::Instant),
    Exit,
    Ui(window::Id, iced::Event),
    Idle,
    Locked,
    ControlChanged(bool),
    HoverEnter(i64),
    HoverDwell(u64, i64),
    HoverExit(i64),
    Revealed(u64, Result<Arc<RevealedClip>, String>),
    Drag,
    ResizeEdge(window::Direction),
    WindowMotion(u64),
    Focus,
    Pin,
    Pause,
    Paused(bool),
    Refresh(Result<(), String>),
    OcrReport(String),
    OcrStarted(u64, i64),
    OcrFinished(u64, i64, Option<Result<(), String>>),
    Navigate(u32, bool, bool, bool),
    Scroll(f32, f32),
    FilterScroll(f32),
    Search(String),
    SearchDebounced(u64),
    RetryQuery,
    Group(i64),
    Category(usize),
    Source(String),
    Press(i64),
    Release(i64),
    Double(i64),
    Detail(i64),
    Menu(i64),
    Favorite(i64),
    Top(i64),
    External(i64),
    EditNote(i64),
    Open(Page),
    Back,
    Edit(String),
    Save,
    Confirm,
    Undo,
    Ocr(i64),
    CopyImagePath(i64),
    ImagePathCopied(u64, Result<(), String>),
    Assign(i64, i64),
    Write(i64, bool, bool),
    Pasted(u64, Result<bool, String>),
    Done(u64, Page, Result<String, String>),
    Imported(Result<String, String>),
    Prefs(PrefsMsg),
    Preview(PreviewMsg),
    ClosePrefs,
    ClosePreview,
    Loaded(u64, Result<Arc<Results>, String>),
    Asset(assets::Decoded),
    Saved(Result<Box<AppSettings>, String>),
    Reloaded(Box<AppSettings>),
    GroupCreated(u64, Result<i64, String>),
    Sources(u64, Result<Vec<(String, usize)>, String>),
    Notice(Result<(), String>),
}

// Iced 的调试输出不可带入剪贴板正文、密钥或用户输入。
impl std::fmt::Debug for Msg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::mem::discriminant(self).fmt(f)
    }
}

struct Results {
    history: History,
    layout: Layout,
    can_undo: bool,
    generation: u64,
}

struct App {
    storage: Storage,
    list_generation: u64,
    page_revision: u64,
    paste_epoch: Arc<AtomicU64>,
    writes: usize,
    cfg: AppSettings,
    history: History,
    layout: Layout,
    page: Page,
    menu_index: usize,
    query_error: Option<String>,
    search_seq: u64,
    search_waiting: bool,
    registry: WindowRegistry,
    visible: bool,
    search_focused: bool,
    target: isize,
    demo: bool,
    protected: bool,
    safe_mode: bool,
    paused: bool,
    pinned: bool,
    pasting: bool,
    saving: bool,
    importing: bool,
    loading: bool,
    dirty: bool,
    can_undo: bool,
    system_dark: bool,
    effective_backdrop: String,
    status: String,
    edit: String,
    thumbs: HashMap<i64, image::Handle>,
    icons: HashMap<String, image::Handle>,
    ocr_busy_ids: HashSet<i64>,
    ocr_failed_ids: HashMap<i64, String>,
    assets: assets::Cache,
    hovered_id: Option<i64>,
    hover_seq: u64,
    hover_paused: bool,
    revealed_clip: Option<RevealedClip>,
    reveal_seq: Arc<AtomicU64>,
    pending_reveal: Option<i64>,
    sources: Vec<(String, usize)>,
    cursor: Point,
    menu_point: Point,
    press: Option<(i64, Point)>,
    offset: f32,
    viewport: f32,
    size: Size,
    revision: Arc<AtomicU64>,
    pending_key: Option<(u32, bool, bool, bool)>,
    ocr: Option<OcrHandle>,
    ocr_report: String,
    prefs: Prefs,
    preview: Preview,
    probe: Option<scroll_probe::ScrollProbe>,
}

impl App {
    fn new(storage: Storage, cfg: AppSettings, demo: bool, protected: bool) -> Self {
        let size = Size::new(
            cfg.win_width.clamp(360, 640) as f32,
            cfg.win_height.max(440) as f32,
        );
        Self {
            status: storage.startup_warning().unwrap_or_default(),
            list_generation: storage.generation(),
            page_revision: 0,
            paste_epoch: Arc::default(),
            writes: 0,
            storage,
            cfg,
            demo,
            protected,
            size,
            viewport: Self::list_height(size.height, protected),
            offset: 0.0,
            registry: WindowRegistry::default(),
            visible: false,
            search_focused: false,
            safe_mode: false,
            history: History::default(),
            layout: Layout::default(),
            target: 0,
            page: Page::List,
            menu_index: 0,
            query_error: None,
            search_seq: 0,
            search_waiting: false,
            paused: protected,
            pinned: false,
            pasting: false,
            importing: false,
            saving: false,
            loading: false,
            dirty: true,
            can_undo: false,
            system_dark: hooks::is_system_dark_mode(),
            effective_backdrop: "solid".into(),
            edit: String::new(),
            sources: vec![],
            thumbs: HashMap::new(),
            icons: HashMap::new(),
            ocr_busy_ids: HashSet::new(),
            ocr_failed_ids: HashMap::new(),
            assets: assets::Cache::default(),
            hovered_id: None,
            hover_seq: 0,
            hover_paused: false,
            revealed_clip: None,
            reveal_seq: Arc::default(),
            pending_reveal: None,
            cursor: Point::ORIGIN,
            menu_point: Point::ORIGIN,
            press: None,
            revision: Arc::default(),
            pending_key: None,
            ocr: None,
            ocr_report: String::new(),
            prefs: Prefs::default(),
            preview: Preview::default(),
            probe: None,
        }
    }

    fn theme(&self) -> Theme {
        match self.cfg.theme_mode.as_str() {
            "dark" => Theme::Dark,
            "system" if self.system_dark => Theme::Dark,
            _ => Theme::Light,
        }
    }

    fn selected(&self) -> Option<i64> {
        self.history.current().map(|item| item.id)
    }

    fn list_height(height: f32, protected: bool) -> f32 {
        (height - 108.0 - if protected { 32.0 } else { 0.0 }).max(100.0)
    }

    fn reset_rows(&mut self) {
        self.clear_reveal();
        self.history.items.clear();
        self.history.selected = 0;
        self.history.total = 0;
        self.layout = Layout::default();
        self.pending_key = None;
        self.press = None;
        self.offset = 0.0;
        self.query_error = None;
    }

    // 筛选时立即使旧结果失效。异步结果必须同时匹配查询序号和数据库代次。
    fn query(&mut self, reset: bool, more: bool) -> Task<Msg> {
        self.dirty = true;
        if reset {
            self.search_waiting = false;
            self.reset_rows();
        }
        if !self.visible || self.search_waiting || hooks::is_maintenance_paused() {
            return Task::none();
        }
        self.loading = true;
        let revision = self.revision.clone();
        let ticket = revision.fetch_add(1, Ordering::AcqRel) + 1;
        let mut history = History {
            query: self.history.query.clone(),
            category: self.history.category,
            group: self.history.group,
            favorites: self.history.favorites,
            source: self.history.source.clone(),
            ..History::default()
        };
        let page = history::PAGE_SIZE;
        let mut limit = if reset {
            page
        } else {
            self.history.items.len().max(page)
        };
        if more {
            limit += page;
        }
        let storage = self.storage.clone();
        let sort = self.cfg.sort_mode.clone();
        let compact = self.cfg.card_density == "compact";
        let mask_with_note = self.cfg.mask_with_note;
        Task::perform(
            async move {
                if revision.load(Ordering::Acquire) != ticket {
                    return Err(String::new());
                }
                let generation = storage.generation();
                history.load(&storage, &sort, true, limit)?;
                let layout =
                    Layout::for_query(&history.items, &history.query, compact, mask_with_note);
                for item in history
                    .items
                    .iter_mut()
                    .filter(|i| mask_with_note && !i.note.trim().is_empty())
                {
                    privacy::redact(item);
                }
                if revision.load(Ordering::Acquire) != ticket {
                    return Err(String::new());
                }
                Ok(Arc::new(Results {
                    history,
                    layout,
                    can_undo: storage.can_undo_delete(),
                    generation,
                }))
            },
            move |r| Msg::Loaded(ticket, r),
        )
    }

    fn results(
        &mut self,
        ticket: u64,
        result: Result<Arc<Results>, String>,
    ) -> Result<Task<Msg>, String> {
        if !self.visible || ticket != self.revision.load(Ordering::Acquire) {
            return Ok(Task::none());
        }
        self.loading = false;
        let data = match result {
            Ok(data) => Arc::into_inner(data).ok_or("加载结果重复使用")?,
            Err(err) if err.is_empty() => return Ok(Task::none()),
            Err(_) => {
                self.reset_rows();
                self.history.groups.clear();
                self.can_undo = false;
                self.page_revision += 1;
                self.page = Page::List;
                self.edit.zeroize();
                self.query_error = Some("无法读取本地数据库，请稍后重试。".into());
                return Ok(self.close_role(Role::Preview));
            }
        };
        self.query_error = None;
        if data.generation != self.storage.generation() {
            return Ok(self.query(true, false));
        }
        let prev = self.selected();
        let index = self.history.selected;
        if let Some(id) = self.hovered_id {
            // 加载下一页可保留悬停，重排或切换数据库后不能沿用旧位置的请求。
            let unchanged = self.list_generation == data.generation
                && self
                    .layout
                    .rows
                    .iter()
                    .position(|row| row.id == id)
                    .is_some_and(|i| {
                        data.layout
                            .rows
                            .get(i)
                            .is_some_and(|row| row.id == id && row.masked)
                            && self.layout.prefix_y[i..=i + 1] == data.layout.prefix_y[i..=i + 1]
                    });
            if !unchanged {
                self.clear_reveal();
            }
        }
        self.list_generation = data.generation;
        if self.cfg.mask_with_note {
            self.assets.forget_noted(&data.history.items);
        }
        self.history = data.history;
        self.layout = data.layout;
        self.can_undo = data.can_undo;
        self.dirty = false;
        self.history.selected = prev
            .and_then(|id| self.history.items.iter().position(|i| i.id == id))
            .unwrap_or_else(|| index.min(self.history.items.len().saturating_sub(1)));
        self.offset = self
            .offset
            .min((self.layout.prefix_y.last().copied().unwrap_or(0.0) - self.viewport).max(0.0));
        self.load_assets();
        if let Some((vk, c, s, a)) = self.pending_key.take() {
            return self.key_action(vk, c, s, a, false);
        }
        if prev.is_none() {
            return Ok(Task::batch([self.scroll_selected(), self.sync_preview()]));
        }
        if self.preview.id.is_some() && prev != self.selected() {
            return Ok(self.sync_preview());
        }
        Ok(Task::none())
    }

    fn scroll_selected(&mut self) -> Task<Msg> {
        let y = &self.layout.prefix_y;
        let i = self.history.selected;
        let top = y.get(i).copied().unwrap_or_default();
        let end = y.get(i + 1).copied().unwrap_or(top);
        self.offset = self.offset.min(top).max(end - self.viewport).max(0.0);
        self.load_assets();
        operation::scroll_to(
            "history",
            operation::AbsoluteOffset {
                x: 0.0,
                y: self.offset,
            },
        )
    }

    fn filter(&mut self) -> Task<Msg> {
        self.search(false).chain(operation::focus("search"))
    }

    fn search(&mut self, typing: bool) -> Task<Msg> {
        self.page_revision += 1;
        self.page = Page::List;
        self.status.clear();
        self.search_seq = self.search_seq.wrapping_add(1);
        if !typing || self.history.query.is_empty() {
            return self.query(true, false);
        }
        // 输入期间立即禁用旧行，包括已经在途的数据库回调。
        self.revision.fetch_add(1, Ordering::AcqRel);
        self.reset_rows();
        self.search_waiting = true;
        self.dirty = true;
        self.loading = true;
        let seq = self.search_seq;
        Task::perform(
            async {
                std::thread::sleep(std::time::Duration::from_millis(60));
            },
            move |_| Msg::SearchDebounced(seq),
        )
    }

    fn open(&mut self, page: Page) -> Result<Task<Msg>, String> {
        if page != Page::List {
            self.clear_reveal();
        }
        if matches!(
            page,
            Page::Settings | Page::Shortcuts | Page::About | Page::Privacy
        ) {
            return Ok(self.open_prefs(page));
        }
        self.page_revision += 1;
        self.press = None;
        self.status.clear();
        self.edit.clear();
        let mut tasks = vec![];
        if matches!(
            page,
            Page::Menu(_) | Page::Move(_) | Page::Filter | Page::Groups
        ) {
            self.menu_index = 0;
            tasks.push(operation::scroll_to(
                "popup-menu",
                operation::AbsoluteOffset { x: 0., y: 0. },
            ));
        }
        if !self.visible {
            tasks.push(self.show(hooks::last_external_hwnd(), hooks::cursor_position()));
        }
        if page != Page::List {
            self.focus_popup();
        }
        match page {
            Page::Filter => {
                let storage = self.storage.clone();
                let ticket = self.page_revision;
                tasks.push(Task::perform(
                    async move { storage.list_source_apps() },
                    move |r| Msg::Sources(ticket, r),
                ));
            }
            Page::Menu(id) | Page::Note(id) | Page::Delete(id) => {
                self.menu_point = self.cursor;
                let Some(i) = self.history.items.iter().position(|i| i.id == id) else {
                    return Err("记录已不存在".into());
                };
                self.history.selected = i;
                let item = &self.history.items[i];
                if page == Page::Note(id) {
                    self.edit.clone_from(&item.note);
                }
                if page == Page::Delete(id)
                    && !self.cfg.confirm_delete
                    && !item.pinned
                    && !item.top_pinned
                    && item.note.is_empty()
                {
                    self.page = page;
                    return self.confirm();
                }
            }
            Page::Rename(id) => {
                self.edit = self
                    .history
                    .groups
                    .iter()
                    .find(|g| g.id == id)
                    .ok_or("找不到分组")?
                    .name
                    .clone()
            }
            _ => {}
        }
        self.page = page;
        if matches!(page, Page::NewGroup | Page::Rename(_) | Page::Note(_)) {
            tasks.push(operation::focus("edit").chain(operation::move_cursor_to_end("edit")));
        } else if self.search_focused && page == Page::List {
            tasks.push(operation::focus("search"));
        }
        Ok(Task::batch(tasks))
    }

    fn save_config(&mut self, cfg: AppSettings) -> Result<Task<Msg>, String> {
        if self.saving {
            return Err("正在保存设置，请稍后再试".into());
        }
        self.saving = true;
        let old = self.cfg.clone();
        let storage = self.storage.clone();
        let demo = self.demo;
        Ok(Task::perform(
            async move {
                let changed = !demo
                    && (cfg.wake_hotkey != old.wake_hotkey
                        || cfg.settings_hotkey != old.settings_hotkey
                        || cfg.pause_hotkey != old.pause_hotkey);
                let bind = |s: &AppSettings| {
                    hooks::apply_global_hotkeys(&s.wake_hotkey, &s.settings_hotkey, &s.pause_hotkey)
                };
                if changed {
                    bind(&cfg)?;
                }
                if let Err(err) = storage.save_settings(&cfg) {
                    if changed {
                        let _ = bind(&old);
                    }
                    return Err(err);
                }
                Ok(Box::new(cfg))
            },
            Msg::Saved,
        ))
    }

    // 切库、恢复和锁屏时，旧记录 ID、未提交表单及迟到回调同时失效。
    fn invalidate_history(&mut self) -> Task<Msg> {
        self.clear_reveal();
        self.search_waiting = false;
        self.query_error = None;
        self.ocr_busy_ids.clear();
        self.ocr_failed_ids.clear();
        self.page_revision += 1;
        self.revision.fetch_add(1, Ordering::AcqRel);
        self.paste_epoch.fetch_add(1, Ordering::AcqRel);
        self.pasting = false;
        self.pending_key = None;
        self.press = None;
        self.page = Page::List;
        self.edit.zeroize();
        self.history.query.zeroize();
        self.history = History::default();
        self.layout = Layout::default();
        self.offset = 0.0;
        self.can_undo = false;
        self.loading = false;
        self.dirty = true;
        self.sources.clear();
        self.icons.clear();
        self.thumbs.clear();
        self.assets.clear();
        self.close_role(Role::Preview)
    }

    fn reload_settings(&mut self) -> Task<Msg> {
        self.saving = true;
        let storage = self.storage.clone();
        let closed = self.invalidate_history();
        Task::batch([
            closed,
            Task::perform(
                async move { Box::new(storage.load_settings()) },
                Msg::Reloaded,
            ),
        ])
    }

    fn configured(&mut self, cfg: AppSettings, reload: bool) -> Task<Msg> {
        if !reload && self.cfg.renderer_backend != cfg.renderer_backend {
            self.status = "✓ 已保存渲染引擎设置，重启后生效".into();
        }
        self.protected = self.safe_mode
            || self.storage.is_policy_untrusted()
            || self.storage.is_degraded_fallback();
        self.viewport = Self::list_height(self.size.height, self.protected);
        let privacy_changed = self.cfg.mask_with_note != cfg.mask_with_note;
        let capture_changed = reload || self.cfg.prevent_capture != cfg.prevent_capture;
        let refresh = reload
            || privacy_changed
            || self.cfg.card_density != cfg.card_density
            || self.cfg.sort_mode != cfg.sort_mode;
        let style = self.cfg.theme_mode != cfg.theme_mode
            || self.cfg.window_backdrop != cfg.window_backdrop
            || self.cfg.show_taskbar_icon != cfg.show_taskbar_icon;
        self.cfg = cfg;
        if reload {
            self.prefs.sync(&self.cfg);
        }
        if !self.demo {
            shortcuts::sync_active_panel_hooks(&self.cfg.panel_shortcuts);
            if let Some(ocr) = &self.ocr {
                service::update_ocr(ocr, &self.cfg, &self.storage);
            }
            if reload {
                let cfg = self.cfg.clone();
                std::thread::spawn(move || {
                    if let Err(e) = hooks::apply_global_hotkeys_best_effort(
                        &cfg.wake_hotkey,
                        &cfg.settings_hotkey,
                        &cfg.pause_hotkey,
                    ) {
                        bridge::emit(Msg::Notice(Err(e)));
                    }
                });
            }
        }
        if style {
            self.apply_styles();
        }
        if capture_changed {
            if let Err(error) = self.sync_capture_protection() {
                self.status = error;
            }
        }
        let mut tasks = Vec::new();
        if privacy_changed {
            self.clear_reveal();
            tasks.push(self.close_role(Role::Preview));
        }
        if refresh {
            tasks.push(self.query(reload || privacy_changed, false));
        }
        Task::batch(tasks)
    }

    fn update(&mut self, msg: Msg) -> Task<Msg> {
        match self.handle(msg) {
            Ok(task) => task,
            Err(err) => {
                self.status = err;
                Task::none()
            }
        }
    }

    fn handle(&mut self, msg: Msg) -> Result<Task<Msg>, String> {
        if self.probe.is_some()
            && !matches!(
                msg,
                Msg::Ready(..) | Msg::Loaded(..) | Msg::ProbeFrame(_) | Msg::Exit
            )
        {
            return Ok(
                if matches!(
                    msg,
                    Msg::Ui(_, iced::Event::Window(window::Event::CloseRequested))
                ) {
                    iced::exit()
                } else {
                    Task::none()
                },
            );
        }
        match msg {
            Msg::ProbeFrame(at) => return Ok(self.probe_frame(at)),
            Msg::Wake(target, xy, toggle) => {
                if self.pasting {
                    self.paste_epoch.fetch_add(1, Ordering::AcqRel);
                    self.pasting = false;
                }
                if toggle && self.visible {
                    return Ok(self.hide());
                }
                return Ok(self.show(target, xy));
            }
            Msg::Ready(id, raw) => return Ok(self.ready(id, raw)),
            Msg::Ui(id, event) => return self.ui_event(id, event),
            Msg::Idle => return Ok(self.reclaim()),
            Msg::ControlChanged(down) => self.registry.ctrl = self.visible && down,
            Msg::HoverEnter(id) => return Ok(self.on_hover_enter(id)),
            Msg::HoverDwell(seq, id) => return self.on_hover_dwell(seq, id),
            Msg::HoverExit(id) => self.on_hover_exit(id),
            Msg::Revealed(ticket, result) => self.accept_reveal(ticket, result)?,
            Msg::Locked => {
                self.prefs_closed();
                let clear = self.invalidate_history();
                let prefs = self.close_role(Role::Preferences);
                let hide = self.hide();
                return Ok(Task::batch([clear, prefs, hide, self.reclaim()]));
            }
            Msg::Exit
                if self.prefs.busy.is_some()
                    || self.saving
                    || self.importing
                    || self.writes != 0 =>
            {
                return Err("请等待数据操作完成后再退出".into())
            }
            Msg::Exit => return Ok(self.prefs_exit_request().unwrap_or_else(iced::exit)),
            Msg::Blur
                if !self.pinned
                    && !self.pasting
                    && self.visible
                    && self.cfg.blur_auto_hide
                    && !litepaste_core::drag_out::DRAG_OUT_ACTIVE.load(Ordering::Acquire) =>
            {
                return Ok(self.hide())
            }
            Msg::Blur => {}
            Msg::Redraw => {
                self.system_dark = hooks::is_system_dark_mode();
                self.apply_styles();
            }
            Msg::Drag => return Ok(self.begin_window_motion(None)),
            Msg::ResizeEdge(dir) => return Ok(self.begin_window_motion(Some(dir))),
            Msg::WindowMotion(ticket) => return Ok(self.window_motion_tick(ticket)),
            Msg::Pin => {
                self.pinned = !self.pinned;
                self.apply_styles();
                if !self.pinned && self.visible && !self.search_focused && !self.demo {
                    hooks::resume_popup_navigation(self.target);
                }
            }
            Msg::Focus => {
                self.focus_popup();
                return Ok(operation::focus("search"));
            }
            Msg::Pause if !self.protected && !self.demo => hooks::toggle_user_capture_paused(),
            Msg::Pause => self.status = "当前模式已禁用采集".into(),
            Msg::Paused(paused) => {
                if self.protected && !paused {
                    hooks::set_capture_paused(true);
                }
                self.paused = self.protected || paused;
            }
            Msg::Refresh(r) => {
                if let Err(error) = r {
                    self.status = error;
                } else if self.status == "正在识别图片" {
                    self.status.clear();
                }
                return Ok(Task::batch([
                    self.query(false, false),
                    self.refresh_preview(),
                ]));
            }
            Msg::OcrReport(s) => self.ocr_report = s,
            Msg::OcrStarted(generation, id) => {
                if generation == self.storage.generation() {
                    self.ocr_failed_ids.remove(&id);
                    self.ocr_busy_ids.insert(id);
                }
            }
            Msg::OcrFinished(generation, id, result) => {
                if generation == self.storage.generation() {
                    self.ocr_busy_ids.remove(&id);
                    if let Some(r) = result {
                        if let Err(err) = &r {
                            self.ocr_failed_ids.insert(id, err.clone());
                        } else {
                            self.ocr_failed_ids.remove(&id);
                        }
                        return self.handle(Msg::Refresh(r));
                    }
                }
            }
            Msg::Loaded(ticket, r) => return self.results(ticket, r),
            Msg::RetryQuery => return Ok(self.query(true, false)),
            Msg::Asset(result) => self.accept_asset(result),
            Msg::Navigate(vk, c, s, a) => {
                if hooks::popup_navigation_active() {
                    if !c && !a && self.page == Page::List && self.visible {
                        if let Some(value) = hooks::popup_typed_text(vk, s) {
                            return self.type_to_search(&value);
                        }
                    }
                    return self.key_action(vk, c, s, a, false);
                }
            }
            Msg::Scroll(y, h) => {
                // 首帧也会上报视口大小，同一位置的通知不能取消静止悬停。
                if y != self.offset {
                    self.pause_hover_for_scroll();
                }
                self.offset = y;
                self.viewport = h;
                self.load_assets();
                if !self.loading
                    && self.history.items.len() < self.history.total
                    && y + h + 320.0 >= self.layout.prefix_y.last().copied().unwrap_or_default()
                {
                    return Ok(self.query(false, true));
                }
            }
            Msg::FilterScroll(x) => {
                return Ok(operation::scroll_by(
                    "filters",
                    operation::AbsoluteOffset { x, y: 0.0 },
                ))
            }
            Msg::Search(q) => {
                if self.page != Page::List || (q == " " && self.history.query.is_empty()) {
                    return Ok(Task::none());
                }
                self.history.query = q;
                return Ok(self.search(true));
            }
            Msg::SearchDebounced(seq) => {
                if self.search_waiting && self.search_seq == seq {
                    let pending = self.pending_key.take();
                    let task = self.query(true, false);
                    self.pending_key = pending;
                    return Ok(task);
                }
            }
            Msg::Group(id) => {
                self.history.group = id.max(0);
                self.history.favorites = id < 0;
                return Ok(self.filter());
            }
            Msg::Category(i) => {
                self.history.category = i;
                return Ok(self.filter());
            }
            Msg::Source(app) => {
                self.history.source = app;
                return Ok(self.filter());
            }
            Msg::Sources(ticket, r) => {
                if ticket == self.page_revision && self.page == Page::Filter {
                    self.sources = r?;
                    self.menu_index = 0;
                }
            }
            Msg::Press(id) => {
                if let Some(i) = self.history.items.iter().position(|i| i.id == id) {
                    self.hide_other_reveal(Some(id));
                    self.history.selected = i;
                    self.press = Some((id, self.cursor));
                    let sync = self.sync_preview();
                    return Ok(if self.search_focused && self.page == Page::List {
                        Task::batch([sync, operation::focus("search")])
                    } else {
                        sync
                    });
                }
            }
            Msg::Release(id) => {
                if self.press.take().is_some_and(|(pressed, _)| pressed == id)
                    && (self.cfg.auto_paste == "single" || self.cfg.single_click_paste)
                {
                    return self.write(id, false, true);
                }
            }
            Msg::Double(id) => {
                if self.cfg.auto_paste != "single" && !self.cfg.single_click_paste {
                    self.press = None;
                    return self.write(id, false, true);
                }
            }
            Msg::Detail(id) => return Ok(self.open_preview(id)),
            Msg::Menu(id) => return self.open(Page::Menu(id)),
            Msg::EditNote(id) => return self.open(Page::Note(id)),
            Msg::Open(page) => return self.open(page),
            Msg::Back => match self.page {
                Page::List if !self.history.query.is_empty() => {
                    return self.handle(Msg::Search(String::new()))
                }
                Page::List => return Ok(self.hide()),
                Page::Move(id) => return self.open(Page::Menu(id)),
                Page::Rename(_) | Page::RemoveGroup(_) => return self.open(Page::Groups),
                _ => return self.open(Page::List),
            },
            Msg::Edit(s) => {
                self.page_revision += 1;
                self.edit = s;
            }
            Msg::Save => {
                let value = self.edit.trim().to_owned();
                return match self.page {
                    Page::Note(id) => {
                        self.clear_reveal();
                        Ok(self.mutate(move |db| {
                            db.update_note(id, &value).map(|_| "备注已保存".into())
                        }))
                    }
                    Page::Rename(id) => Ok(self.mutate(move |db| {
                        db.rename_group(id, &value).map(|_| "分组已重命名".into())
                    })),
                    Page::NewGroup => {
                        self.check_list()?;
                        self.writes += 1;
                        let ticket = self.page_revision;
                        let storage = self.storage.clone();
                        Ok(Task::perform(
                            async move { storage.create_group(&value) },
                            move |r| Msg::GroupCreated(ticket, r),
                        ))
                    }
                    _ => Ok(Task::none()),
                };
            }
            Msg::GroupCreated(ticket, r) => {
                self.writes -= 1;
                if ticket == self.page_revision && self.page == Page::NewGroup {
                    return self.handle(Msg::Group(r?));
                }
                return Ok(self.query(false, false));
            }
            Msg::Favorite(id) => {
                return Ok(self.mutate(move |db| db.toggle_pin(id).map(|_| String::new())))
            }
            Msg::Top(id) => {
                return Ok(self.mutate(move |db| db.toggle_top_pin(id).map(|_| String::new())))
            }
            Msg::Assign(id, g) => {
                return Ok(
                    self.mutate(move |db| db.set_item_group(id, g).map(|_| "已移动分组".into()))
                )
            }
            Msg::Confirm => return self.confirm(),
            Msg::Undo => {
                return Ok(
                    self.mutate(|db| db.undo_last_delete().map(|n| format!("已恢复 {n} 条记录")))
                )
            }
            Msg::Write(id, plain, paste) => return self.write(id, plain, paste),
            Msg::Pasted(ticket, result) => {
                if ticket != self.paste_epoch.load(Ordering::Acquire) {
                    return Ok(Task::none());
                }
                self.pasting = false;
                match result {
                    Err(err) => {
                        self.status = err;
                        if !self.visible {
                            return Ok(self.show(self.target, hooks::cursor_position()));
                        }
                    }
                    Ok(sent) => {
                        self.status = if sent {
                            String::new()
                        } else {
                            "✓ 已复制到剪贴板".into()
                        };
                        self.page = Page::List;
                        if self.pinned && sent {
                            self.search_focused = false;
                            self.apply_styles();
                        }
                        return Ok(self.query(false, false));
                    }
                }
            }
            Msg::External(id) => return self.external(id),
            Msg::CopyImagePath(id) => return self.copy_image_path(id),
            Msg::ImagePathCopied(ticket, result) => {
                if ticket == self.paste_epoch.load(Ordering::Acquire) {
                    self.pasting = false;
                    result?;
                    self.status = "✓ 已复制图片路径".into();
                }
            }
            Msg::Ocr(id) => {
                self.check_list()?;
                if self
                    .history
                    .items
                    .iter()
                    .any(|i| i.id == id && self.is_masked(i))
                    && !(self.preview.id == Some(id) && self.preview.ready())
                {
                    return Err("请先在预览中显示遮罩内容".into());
                }
                self.page = Page::List;
                if self.ocr_busy_ids.contains(&id) {
                    return Ok(Task::none());
                }
                let ocr = self.ocr.clone().ok_or("演示模式不执行识别")?;
                let cfg = self.cfg.clone();
                let storage = self.storage.clone();
                self.status = "正在识别图片".into();
                return Ok(Task::perform(
                    async move { service::manual_ocr(&storage, &cfg, &ocr, id) },
                    Msg::Notice,
                ));
            }
            Msg::Notice(r) => r?,
            Msg::Imported(r) => {
                self.importing = false;
                self.status = r?;
                return Ok(self.query(false, false));
            }
            Msg::Done(ticket, page, r) => {
                self.writes -= 1;
                if ticket == self.page_revision && self.page == page {
                    self.status = r?;
                    self.edit.zeroize();
                    self.page = Page::List;
                } else {
                    r?;
                }
                return Ok(Task::batch([
                    self.query(false, false),
                    self.refresh_preview(),
                ]));
            }
            Msg::Prefs(p) => return self.handle_prefs(p),
            Msg::Preview(p) => return self.handle_preview(p),
            Msg::ClosePreview => return Ok(self.close_role(Role::Preview)),
            Msg::ClosePrefs => return Ok(self.close_role(Role::Preferences)),
            Msg::Saved(r) => {
                self.saving = false;
                match r {
                    Ok(mut cfg) => {
                        self.reconcile_window_geometry(&mut cfg);
                        let applied = self.configured(*cfg, false);
                        return Ok(Task::batch([applied, self.prefs_saved()]));
                    }
                    Err(err) => {
                        self.prefs_save_failed(&err);
                        return Err(err);
                    }
                }
            }
            Msg::Reloaded(cfg) => {
                self.saving = false;
                let applied = self.configured(*cfg, true);
                return Ok(Task::batch([applied, self.prefs_saved()]));
            }
        }
        Ok(Task::none())
    }

    fn check_list(&self) -> Result<(), String> {
        if self.query_error.is_some() || self.search_waiting {
            return Err("请等待历史记录加载完成".into());
        }
        if self.list_generation != self.storage.generation() || hooks::is_maintenance_paused() {
            return Err("数据库正在切换，请稍后再试".into());
        }
        Ok(())
    }

    fn mutate(
        &mut self,
        f: impl FnOnce(&Storage) -> Result<String, String> + Send + 'static,
    ) -> Task<Msg> {
        if let Err(err) = self.check_list() {
            self.status = err;
            return Task::none();
        }
        let storage = self.storage.clone();
        let generation = self.list_generation;
        let page = self.page;
        let ticket = self.page_revision;
        self.writes += 1;
        Task::perform(
            async move {
                if generation != storage.generation() || hooks::is_maintenance_paused() {
                    return Err("数据库已切换，请重试".into());
                }
                f(&storage)
            },
            move |r| Msg::Done(ticket, page, r),
        )
    }

    fn confirm(&mut self) -> Result<Task<Msg>, String> {
        Ok(match self.page {
            Page::Delete(id) => self.mutate(move |db| {
                db.soft_delete(id)
                    .map(|_| "已删除，可在 5 分钟内撤销".into())
            }),
            Page::Clear => self.mutate(|db| {
                db.soft_clear_unpinned()
                    .map(|n| format!("已移除 {n} 条记录"))
            }),
            Page::RemoveGroup(id) => {
                self.mutate(move |db| db.delete_group(id).map(|_| "分组已删除，记录已保留".into()))
            }
            Page::Import if !self.demo && !self.importing => {
                self.check_list()?;
                self.importing = true;
                self.status = "正在导入 EcoPaste 历史".into();
                self.page = Page::List;
                let db = self.storage.clone();
                Task::perform(
                    async move {
                        db.import_from_ecopaste()
                            .map(|r| format!("已导入 {} 条，跳过 {} 条", r.imported, r.skipped))
                    },
                    Msg::Imported,
                )
            }
            _ => return Err("当前模式无法执行此操作".into()),
        })
    }

    fn copy_image_path(&mut self, id: i64) -> Result<Task<Msg>, String> {
        self.check_list()?;
        if self.demo {
            return Err("演示模式不会更改剪贴板".into());
        }
        if self.pasting {
            return Ok(Task::none());
        }
        let storage = self.storage.clone();
        let generation = self.list_generation;
        let epoch = self.paste_epoch.clone();
        let ticket = epoch.fetch_add(1, Ordering::AcqRel) + 1;
        self.pasting = true;
        self.page = Page::List;
        Ok(Task::perform(
            async move {
                let item = storage
                    .get_by_id(id)?
                    .filter(|i| i.kind == "image")
                    .ok_or("当前记录不可复制图片路径")?;
                let path = storage
                    .resolve_image_source_path(&item)
                    .ok_or("原图不存在或路径不受信任")?;
                if generation != storage.generation()
                    || ticket != epoch.load(Ordering::Acquire)
                    || hooks::is_maintenance_paused()
                {
                    return Err("复制已取消".into());
                }
                clipboard::write_text_to_clipboard(path.to_str().ok_or("图片路径无法转换为文本")?)
                    .map(|_| ())
            },
            move |r| Msg::ImagePathCopied(ticket, r),
        ))
    }

    fn write(&mut self, id: i64, plain: bool, paste: bool) -> Result<Task<Msg>, String> {
        if self.pasting {
            return Ok(Task::none());
        }
        if self.demo {
            return Err("演示模式不会更改剪贴板".into());
        }
        self.check_list()?;
        let paste = paste && self.cfg.auto_paste != "off";
        let target = if self.pinned {
            hooks::last_external_hwnd()
        } else {
            self.target
        };
        let touch = self.cfg.auto_sort_on_paste;
        let storage = self.storage.clone();
        let generation = self.list_generation;
        let epoch = self.paste_epoch.clone();
        let ticket = epoch.fetch_add(1, Ordering::AcqRel) + 1;
        self.pasting = true;
        let hide = if paste && !self.pinned {
            self.hide()
        } else {
            Task::none()
        };
        let write = Task::perform(
            async move {
                if generation != storage.generation() || ticket != epoch.load(Ordering::Acquire) {
                    return Err("数据库已切换".into());
                }
                let seq = service::write_clip(&storage, id, plain, touch)?;
                if generation != storage.generation() || ticket != epoch.load(Ordering::Acquire) {
                    return Err("粘贴已取消".into());
                }
                storage.record_item_use(id, touch)?;
                if !paste {
                    return Ok(false);
                }
                if target == 0 {
                    return Err("未找到目标窗口，已复制，请手动粘贴".into());
                }
                let (tx, rx) = iced::futures::channel::oneshot::channel();
                clipboard::restore_focus_and_paste(
                    target,
                    Some(seq),
                    move || {
                        ticket == epoch.load(Ordering::Acquire)
                            && generation == storage.generation()
                    },
                    move |r| {
                        let _ = tx.send(r);
                    },
                );
                rx.await.map_err(|_| "粘贴已取消")??;
                Ok(true)
            },
            move |r| Msg::Pasted(ticket, r),
        );
        Ok(Task::batch([hide, write]))
    }

    fn external(&self, id: i64) -> Result<Task<Msg>, String> {
        self.check_list()?;
        if self.demo {
            return Err("演示模式不打开外部应用".into());
        }
        let storage = self.storage.clone();
        let generation = self.list_generation;
        let revealed = self.preview.id == Some(id) && self.preview.ready();
        let mask_with_note = self.cfg.mask_with_note;
        Ok(Task::perform(
            async move {
                let item = storage.get_by_id(id)?.ok_or("记录已不存在")?;
                if storage.generation() != generation || hooks::is_maintenance_paused() {
                    return Err("数据库已切换，请重试".into());
                }
                if mask_with_note && !item.note.trim().is_empty() && !revealed {
                    return Err("请先按空格预览原文".into());
                }
                match (item.kind.as_str(), item.sub_kind.as_str()) {
                    ("image", _) => {
                        let path = storage
                            .resolve_image_source_path(&item)
                            .ok_or("原图不可用")?;
                        clipboard::save_image_as(&path, id).map(|_| ())
                    }
                    ("files", _) | (_, "path") => clipboard::reveal_in_explorer(&item.content),
                    (_, "url" | "email") => {
                        clipboard::open_url_or_mailto(&item.content, item.sub_kind == "email")
                    }
                    _ => Err("当前记录没有可打开的内容".into()),
                }
            },
            Msg::Notice,
        ))
    }
}
