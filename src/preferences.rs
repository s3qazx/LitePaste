//! 独立偏好窗口的编辑状态。耗时操作由 prefs_jobs 处理。
use crate::{App, Msg, Page};
use iced::{widget::operation, Task};
use litepaste_core::{
    ocr, shortcuts, storage::AppSettings, updater::ReleaseInfo, win_hooks as hooks,
};
use std::{path::PathBuf, time::Duration};
use zeroize::{Zeroize, Zeroizing};

#[path = "prefs_jobs.rs"]
mod jobs;
pub(crate) use jobs::{Job, Reply, SystemInfo, Transfer};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    General,
    Clipboard,
    History,
    Ocr,
    Privacy,
    Keys,
    About,
}

impl Tab {
    pub const ALL: [Self; 7] = [
        Self::General,
        Self::Clipboard,
        Self::History,
        Self::Ocr,
        Self::Privacy,
        Self::Keys,
        Self::About,
    ];
    pub fn label(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::General => ("general", "通用设置", "settings"),
            Self::Clipboard => ("clipboard", "剪贴板与交互", "clipboard"),
            Self::History => ("history", "历史与存储", "history"),
            Self::Ocr => ("ocr", "文字识别 OCR", "scan"),
            Self::Privacy => ("privacy", "隐私与备份", "shield"),
            Self::Keys => ("shortcuts", "快捷键设置", "keyboard"),
            Self::About => ("about", "关于与诊断", "info"),
        }
    }
    fn from_key(value: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|tab| tab.label().0 == value)
            .unwrap_or_default()
    }

    fn adjacent(self, reverse: bool) -> Self {
        let index = Self::ALL.iter().position(|&tab| tab == self).unwrap();
        let count = Self::ALL.len();
        Self::ALL[(index + if reverse { count - 1 } else { 1 }) % count]
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Setting {
    Theme(&'static str),
    Backdrop(&'static str),
    Renderer(&'static str),
    Density(&'static str),
    ShortcutBadges(&'static str),
    PreventCapture(bool),
    Position(&'static str),
    Click(&'static str),
    Sort(&'static str),
    MaskWithNote(bool),
    SkipSecrets(bool),
    Engine(&'static str),
    Admin(bool),
    Taskbar(bool),
    Update(bool),
    Ocr(bool),
    AutoVision(bool),
    FocusSearch(bool),
    ClearSearch(bool),
    ResetFilters(bool),
    ScrollTop(bool),
    HideOnBlur(bool),
    UpdateOnPaste(bool),
    FavoriteNote(bool),
    ConfirmDelete(bool),
    CopySound(bool),
    ResetModel,
    ResetExecutable,
}

impl Setting {
    fn apply(self, cfg: &mut AppSettings) {
        match self {
            Self::Theme(mode) => cfg.theme_mode = mode.into(),
            Self::Backdrop(mode) => cfg.window_backdrop = mode.into(),
            Self::Renderer(mode) => cfg.renderer_backend = mode.into(),
            Self::Density(mode) => cfg.card_density = mode.into(),
            Self::ShortcutBadges(mode) => cfg.shortcut_badges = mode.into(),
            Self::PreventCapture(on) => cfg.prevent_capture = on,
            Self::Position(mode) => cfg.window_position = mode.into(),
            Self::Click(mode) => {
                cfg.auto_paste = mode.into();
                cfg.single_click_paste = mode == "single";
            }
            Self::Sort(mode) => cfg.sort_mode = mode.into(),
            Self::MaskWithNote(on) => cfg.mask_with_note = on,
            Self::SkipSecrets(on) => cfg.secret_policy = if on { "skip" } else { "off" }.into(),
            Self::Engine(mode) => {
                if mode == "openai_vision" && cfg.ocr_backend != mode {
                    cfg.ocr_vision_auto = false;
                }
                cfg.ocr_backend = mode.into();
            }
            Self::Admin(on) => cfg.run_as_admin = on,
            Self::Taskbar(on) => cfg.show_taskbar_icon = on,
            Self::Update(on) => cfg.auto_check_update = on,
            Self::Ocr(on) => cfg.enable_ocr = on,
            Self::AutoVision(on) => cfg.ocr_vision_auto = on,
            Self::FocusSearch(on) => cfg.default_focus_search = on,
            Self::ClearSearch(on) => cfg.auto_clear_search = on,
            Self::ResetFilters(on) => cfg.show_all_on_show = on,
            Self::ScrollTop(on) => cfg.back_top_on_show = on,
            Self::HideOnBlur(on) => cfg.blur_auto_hide = on,
            Self::UpdateOnPaste(on) => cfg.auto_sort_on_paste = on,
            Self::FavoriteNote(on) => cfg.auto_favorite_on_note = on,
            Self::ConfirmDelete(on) => cfg.confirm_delete = on,
            Self::CopySound(on) => cfg.copy_sound = on,
            Self::ResetModel => cfg.ocr_model_dir.clear(),
            Self::ResetExecutable => cfg.ocr_rapidocr_exe.clear(),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Field {
    Count,
    Days,
    Url,
    Model,
    Prompt,
    Key,
    Excluded,
    Password,
    Confirm,
}

#[derive(Clone)]
pub enum PrefsMsg {
    Select(Tab),
    Set(Setting),
    Edit(Field, String),
    SaveHistory,
    SavePrivacy,
    SaveVision,
    DiscardDraft,
    ShowPasswords(bool),
    Run(Job),
    Done(Result<Box<Reply>, String>),
    System(Box<SystemInfo>),
    AutoUpdate,
    Autostart(bool),
    UpdateChecked(Result<Option<(ReleaseInfo, String)>, String>),
    ResetKeys,
    Record(&'static str),
    Recorded(u32),
    Blur,
    Pulse,
    Cancel,
    Confirm,
    SelfTest,
}

// 输入和异步回执可能含密钥、备份口令或私有路径。
impl std::fmt::Debug for PrefsMsg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("PrefsMsg")
            .field(&std::mem::discriminant(self))
            .finish()
    }
}

#[derive(Clone)]
pub enum Pending {
    Directory(PathBuf, Option<Transfer>),
    Danger(Job),
    AutoVision,
    RestoreDefaults,
}

struct Maintenance {
    generation: u64,
    merge: bool,
}

// 切页和关窗只在存盘成功后执行，期间失焦不能覆盖用户的目标。
enum AfterSave {
    Stay,
    Select(Tab),
    Close,
    Exit,
    Run(Job),
}

impl Maintenance {
    fn needs_reload_on_error(&self, generation: u64, untrusted: bool) -> bool {
        // 合并可能在事务提交后因 DETACH 失败而报错，且合并不会增加数据库代次。
        self.merge || self.generation != generation || untrusted
    }
}

#[derive(Default)]
pub struct Prefs {
    pub tab: Tab,
    pub count: String,
    pub days: String,
    pub url: String,
    pub model: String,
    pub prompt: String,
    pub key: Zeroizing<String>,
    pub excluded: String,
    pub password: Zeroizing<String>,
    pub confirm: Zeroizing<String>,
    pub show_passwords: bool,
    pub recording: Option<&'static str>,
    pub pulse: bool,
    pulse_scheduled: bool,
    pub system: SystemInfo,
    pub summary: String,
    pub report: String,
    pub update: String,
    pub checking: bool,
    pub release: Option<ReleaseInfo>,
    pub pending: Option<Pending>,
    pub busy: Option<&'static str>,
    pub save_error: Option<String>,
    open: bool,
    after_save: Option<AfterSave>,
    history_dirty: bool,
    vision_dirty: bool,
    excluded_dirty: bool,
    maintenance: Option<Maintenance>,
}

impl Prefs {
    pub fn sync(&mut self, cfg: &AppSettings) {
        self.reset_drafts(cfg);
        self.clear_secrets();
    }
    fn reset_drafts(&mut self, cfg: &AppSettings) {
        self.count = cfg.max_history.to_string();
        self.days = cfg.retention_days.to_string();
        self.excluded.clone_from(&cfg.excluded_apps);
        self.url.clone_from(&cfg.ocr_vision_url);
        self.model.clone_from(&cfg.ocr_vision_model);
        self.prompt.clone_from(&cfg.ocr_vision_prompt);
        self.history_dirty = false;
        self.vision_dirty = false;
        self.excluded_dirty = false;
        self.save_error = None;
    }
    pub fn dirty(&self) -> bool {
        self.history_dirty || self.vision_dirty || self.excluded_dirty
    }
    fn apply_drafts(&self, cfg: &mut AppSettings) -> Result<bool, String> {
        let mut changed = false;
        if self.history_dirty {
            let limit = |value: &str, label: &str| {
                value
                    .trim()
                    .parse::<i32>()
                    .ok()
                    .filter(|n| *n >= 0)
                    .ok_or_else(|| format!("{label}须为 0 至 {} 的整数，0 表示不限", i32::MAX))
            };
            let count = limit(&self.count, "最多保留条数")?;
            let days = limit(&self.days, "保留天数")?;
            changed |= (count, days) != (cfg.max_history, cfg.retention_days);
            cfg.max_history = count;
            cfg.retention_days = days;
        }
        if self.vision_dirty {
            let url = self.url.trim();
            ocr::vision::endpoint_origin(url)?;
            let model = self.model.trim();
            if model.is_empty() {
                return Err("请填写 Vision 模型名称".into());
            }
            let prompt = self.prompt.trim();
            changed |= cfg.ocr_vision_url != url
                || cfg.ocr_vision_model != model
                || cfg.ocr_vision_prompt != prompt;
            if cfg.ocr_vision_url != url {
                cfg.ocr_vision_auto = false;
            }
            cfg.ocr_vision_url = url.into();
            cfg.ocr_vision_model = model.into();
            cfg.ocr_vision_prompt = prompt.into();
        }
        if self.excluded_dirty {
            let excluded = process_list(&self.excluded)?;
            changed |= cfg.excluded_apps != excluded;
            cfg.excluded_apps = excluded;
        }
        Ok(changed)
    }
    fn clear_secrets(&mut self) {
        self.password.zeroize();
        self.confirm.zeroize();
        self.key.zeroize();
        self.show_passwords = false;
    }
    fn edit(&mut self, field: Field, value: String) {
        let (field, dirty) = match field {
            Field::Count => (&mut self.count, &mut self.history_dirty),
            Field::Days => (&mut self.days, &mut self.history_dirty),
            Field::Url => (&mut self.url, &mut self.vision_dirty),
            Field::Model => (&mut self.model, &mut self.vision_dirty),
            Field::Prompt => (&mut self.prompt, &mut self.vision_dirty),
            Field::Excluded => (&mut self.excluded, &mut self.excluded_dirty),
            Field::Key => {
                self.key = Zeroizing::new(value);
                return;
            }
            Field::Password => {
                self.password = Zeroizing::new(value);
                return;
            }
            Field::Confirm => {
                self.confirm = Zeroizing::new(value);
                return;
            }
        };
        *field = value;
        *dirty = true;
        if matches!(self.after_save, Some(AfterSave::Stay)) {
            self.after_save = None;
        }
        self.save_error = None;
    }
    fn set_recording(&mut self, key: Option<&'static str>, demo: bool) {
        self.recording = key;
        self.pulse = key.is_some();
        if !demo {
            hooks::set_recording_hotkey(key.is_some());
        }
    }
}

fn process_list(raw: &str) -> Result<String, String> {
    let mut names: Vec<&str> = Vec::new();
    for name in raw
        .split([',', ';', '，', '；', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if name.len() <= 4
            || !name.to_ascii_lowercase().ends_with(".exe")
            || name.contains(['\\', '/', ':', '?', '*', '"', '<', '>', '|'])
            || name.chars().any(char::is_control)
        {
            return Err("请填写进程文件名，例如 KeePass.exe，多个名称用逗号分隔".into());
        }
        if !names.iter().any(|old| old.eq_ignore_ascii_case(name)) {
            names.push(name);
        }
    }
    Ok(names.join(", "))
}

fn bind_key(cfg: &mut AppSettings, target: &str, vk: u32, mods: u32) -> Result<(), String> {
    let spec = shortcuts::find_spec(target).ok_or("未知快捷键")?;
    let binding = if shortcuts::is_recording_clear_key(target, vk, mods) {
        String::new()
    } else {
        let value = shortcuts::format_combo(vk, mods);
        if value.is_empty() {
            return Err("不支持此按键".into());
        }
        let candidate = shortcuts::parse_combo_for_target(&value, spec)?;
        shortcuts::check_conflict(
            target,
            candidate,
            &cfg.wake_hotkey,
            &cfg.settings_hotkey,
            &cfg.pause_hotkey,
            &cfg.panel_shortcuts,
        )?;
        value
    };
    match target {
        "wake" => cfg.wake_hotkey = binding,
        "settings" => cfg.settings_hotkey = binding,
        "pause_capture" => cfg.pause_hotkey = binding,
        _ => {
            cfg.panel_shortcuts.set(target, binding);
        }
    }
    Ok(())
}

fn pulse() -> Task<Msg> {
    Task::perform(
        async { std::thread::sleep(Duration::from_millis(500)) },
        |_| Msg::Prefs(PrefsMsg::Pulse),
    )
}

fn scroll_top() -> Task<Msg> {
    operation::scroll_to("prefs-scroll", operation::AbsoluteOffset { x: 0.0, y: 0.0 })
}

impl App {
    pub fn prefs_open(&mut self, page: Page) -> Task<Msg> {
        let target = match page {
            Page::About => Some(Tab::About),
            Page::Shortcuts => Some(Tab::Keys),
            Page::Privacy => Some(Tab::Privacy),
            _ => None,
        };
        if self.prefs.open {
            if matches!(
                self.prefs.after_save,
                Some(AfterSave::Close | AfterSave::Exit)
            ) {
                self.prefs.after_save = Some(AfterSave::Stay);
            }
            if let Some(tab) = target.filter(|t| *t != self.prefs.tab) {
                return self.update(Msg::Prefs(PrefsMsg::Select(tab)));
            }
            return Task::none();
        }
        self.prefs.open = true;
        self.prefs.set_recording(None, self.demo);
        self.prefs.sync(&self.cfg);
        self.prefs.pending = None;
        self.prefs.tab = target.unwrap_or_else(|| Tab::from_key(&self.cfg.prefs_tab_last));
        let mut tasks = vec![scroll_top(), self.prefs_system()];
        if self.prefs.tab == Tab::About && !self.demo {
            tasks.push(Task::done(Msg::Prefs(PrefsMsg::Run(Job::Diagnostics))));
        }
        Task::batch(tasks)
    }

    pub fn prefs_closed(&mut self) {
        self.prefs.set_recording(None, self.demo);
        self.prefs.pending = None;
        self.prefs.open = false;
        self.prefs.after_save = None;
        self.prefs.sync(&self.cfg);
    }

    pub fn prefs_close_request(&mut self) -> Option<Task<Msg>> {
        (self.prefs.open && (self.prefs.dirty() || self.saving))
            .then(|| self.flush_dirty_prefs(AfterSave::Close))
    }

    pub fn prefs_exit_request(&mut self) -> Option<Task<Msg>> {
        (self.prefs.open && self.prefs.dirty()).then(|| self.flush_dirty_prefs(AfterSave::Exit))
    }

    pub fn prefs_save_failed(&mut self, error: &str) {
        self.prefs.after_save = None;
        self.prefs.save_error = Some(error.to_owned());
    }

    pub fn prefs_saved(&mut self) -> Task<Msg> {
        if !self.prefs.dirty() {
            if self.prefs.save_error.as_deref() == Some(self.status.as_str()) {
                self.status.clear();
            }
            self.prefs.save_error = None;
        }
        match self.prefs.after_save.take() {
            Some(next) => self.flush_dirty_prefs(next),
            None => Task::none(),
        }
    }

    fn flush_dirty_prefs(&mut self, next: AfterSave) -> Task<Msg> {
        if self.saving {
            if self.prefs.after_save.is_none() || !matches!(next, AfterSave::Stay) {
                self.prefs.after_save = Some(next);
            }
            return Task::none();
        }
        match self.try_flush_prefs(next) {
            Ok(task) => task,
            Err(error) => {
                self.prefs_save_failed(&error);
                self.status = error;
                Task::none()
            }
        }
    }

    fn try_flush_prefs(&mut self, next: AfterSave) -> Result<Task<Msg>, String> {
        let mut cfg = self.cfg.clone();
        let mut changed = self.prefs.apply_drafts(&mut cfg)?;
        if let AfterSave::Select(tab) = &next {
            if !self.protected && cfg.prefs_tab_last != tab.label().0 {
                cfg.prefs_tab_last = tab.label().0.into();
                changed = true;
            }
        }
        if changed {
            if self.prefs.vision_dirty {
                self.ocr_report.clear();
            }
            let task = self.save_config(cfg)?;
            self.prefs.after_save = Some(next);
            return Ok(task);
        }
        // 回执到达后用最新草稿复核，避免较早的写入覆盖用户刚输入的内容。
        if self.prefs.dirty() {
            self.prefs.reset_drafts(&self.cfg);
            self.status = "✓ 已保存偏好设置".into();
        }
        match next {
            AfterSave::Stay => Ok(Task::none()),
            AfterSave::Close => Ok(self.close_role(crate::Role::Preferences)),
            AfterSave::Exit => Ok(Task::done(Msg::Exit)),
            AfterSave::Run(job) => self.start_job(job),
            AfterSave::Select(tab) => {
                self.prefs.set_recording(None, self.demo);
                self.prefs.clear_secrets();
                self.prefs.pending = None;
                self.prefs.save_error = None;
                self.prefs.tab = tab;
                self.status.clear();
                let mut tasks = vec![scroll_top()];
                if tab == Tab::About && !self.demo {
                    tasks.push(Task::done(Msg::Prefs(PrefsMsg::Run(Job::Diagnostics))));
                }
                if tab == Tab::Keys {
                    tasks.push(self.prefs_system());
                }
                Ok(Task::batch(tasks))
            }
        }
    }

    pub fn prefs_tick(&mut self) -> Task<Msg> {
        if self.prefs.excluded_dirty
            && self.prefs.tab == Tab::Privacy
            && !self.saving
            && self.prefs.busy.is_none()
            && self.prefs.save_error.is_none()
        {
            return operation::is_focused("excluded-apps").then(|focused| {
                if focused {
                    Task::none()
                } else {
                    Task::done(Msg::Prefs(PrefsMsg::SavePrivacy))
                }
            });
        }
        Task::none()
    }

    pub fn prefs_key(
        &mut self,
        vk: u32,
        ctrl: bool,
        shift: bool,
        alt: bool,
        win: bool,
    ) -> Task<Msg> {
        if self.prefs.recording.is_some() {
            if vk == 0 || matches!(vk, 0x10..=0x12 | 0x5B..=0x5C | 0xA0..=0xA5) {
                return Task::none();
            }
            let mods = u32::from(alt)
                | (u32::from(ctrl) << 1)
                | (u32::from(shift) << 2)
                | (u32::from(win) << 3);
            return Task::done(Msg::Prefs(PrefsMsg::Recorded(vk | mods << 8)));
        }
        if vk == 0x1B {
            return Task::done(if self.prefs.pending.is_some() {
                Msg::Prefs(PrefsMsg::Cancel)
            } else {
                Msg::ClosePrefs
            });
        }
        if ctrl && !alt && !win && self.prefs.pending.is_none() && self.prefs.busy.is_none() {
            if vk == 0x09 {
                let current = match self.prefs.after_save {
                    Some(AfterSave::Select(tab)) => tab,
                    _ => self.prefs.tab,
                };
                return self.flush_dirty_prefs(AfterSave::Select(current.adjacent(shift)));
            }
            if vk == 0x53 && !shift {
                if self.prefs.dirty() {
                    return self.flush_dirty_prefs(AfterSave::Stay);
                }
                if !self.saving {
                    self.status = if self.prefs.key.is_empty() {
                        "没有待保存的设置"
                    } else {
                        "请单独点击「绑定密钥」保存 API Key"
                    }
                    .into();
                }
            }
        }
        Task::none()
    }

    fn prefs_system(&self) -> Task<Msg> {
        if self.demo {
            return Task::none();
        }
        let storage = self.storage.clone();
        Task::perform(async move { SystemInfo::load(&storage) }, |info| {
            Msg::Prefs(PrefsMsg::System(Box::new(info)))
        })
    }

    fn check_release(&mut self) -> Task<Msg> {
        if self.prefs.checking {
            return Task::none();
        }
        self.prefs.checking = true;
        self.prefs.release = None;
        self.prefs.update = "正在检查更新…".into();
        Task::perform(
            async { litepaste_core::updater::check_latest_with_notes() },
            |result| Msg::Prefs(PrefsMsg::UpdateChecked(result)),
        )
    }

    fn start_job(&mut self, job: Job) -> Result<Task<Msg>, String> {
        if self.demo {
            return Err("演示模式不执行外部操作".into());
        }
        if self.prefs.busy.is_some() {
            return Err("请等待当前操作完成".into());
        }
        if self.prefs.dirty()
            && (job.maintenance() || matches!(job, Job::Directory | Job::PickOverwrite))
        {
            return Ok(self.flush_dirty_prefs(AfterSave::Run(job)));
        }
        if (self.saving || self.importing) && !matches!(job, Job::Diagnostics) {
            return Err("正在保存设置或导入数据，请稍后重试".into());
        }
        if job.maintenance() && (self.writes != 0 || self.pasting) {
            return Err("正在更新记录，请稍后重试".into());
        }
        if job.requires_trusted_policy() && self.storage.is_policy_untrusted() {
            return Err("安全策略校验异常，无法更改历史数据".into());
        }
        let secret = match &job {
            Job::SaveKey => {
                if self.prefs.url.trim() != self.cfg.ocr_vision_url {
                    return Err("请先保存新的接口地址，再绑定 API Key".into());
                }
                if self.prefs.key.trim().is_empty() {
                    return Err("请输入 API Key".into());
                }
                std::mem::take(&mut self.prefs.key)
            }
            Job::Export | Job::Merge | Job::Overwrite(_) => {
                if matches!(job, Job::Export) {
                    if self.prefs.password.is_empty() {
                        return Err("加密导出需要输入备份密码".into());
                    }
                    if self.prefs.password != self.prefs.confirm {
                        return Err("两次输入的密码不一致".into());
                    }
                }
                self.prefs.confirm.zeroize();
                self.prefs.show_passwords = false;
                std::mem::take(&mut self.prefs.password)
            }
            _ => Zeroizing::default(),
        };
        let ctx = jobs::Context {
            storage: self.storage.clone(),
            endpoint: self.cfg.ocr_vision_url.clone(),
            release: self.prefs.release.clone(),
            report: if matches!(job, Job::CopyReport) {
                self.prefs.report.clone()
            } else {
                String::new()
            },
            secret,
        };
        self.prefs.busy = Some(job.progress());
        let mut close = Task::none();
        if job.maintenance() {
            self.prefs.maintenance = Some(Maintenance {
                generation: self.storage.generation(),
                merge: matches!(job, Job::Merge),
            });
            hooks::set_maintenance_paused(true);
            if !matches!(job, Job::Export) {
                close = self.invalidate_history();
            }
        }
        self.status.clear();
        Ok(Task::batch([
            close,
            Task::perform(async move { jobs::run(job, ctx) }, |result| {
                Msg::Prefs(PrefsMsg::Done(result.map(Box::new)))
            }),
        ]))
    }

    fn finish_job(&mut self, result: Result<Box<Reply>, String>) -> Result<Task<Msg>, String> {
        self.prefs.busy = None;
        let maintained = self.prefs.maintenance.is_some();
        if let Some(start) = self.prefs.maintenance.take() {
            let untrusted = self.storage.is_policy_untrusted();
            if untrusted {
                hooks::set_capture_paused(true);
            }
            hooks::set_maintenance_paused(false);
            // 指针提交后仍可能遇到日志清理、策略提交或连接激活错误。
            if let Err(error) = &result {
                if start.needs_reload_on_error(self.storage.generation(), untrusted) {
                    self.status = error.clone();
                    return Ok(Task::batch([self.reload_settings(), self.prefs_system()]));
                }
                self.status = error.clone();
                return Ok(self.query(false, false));
            }
        }
        match *result? {
            Reply::Done(message) => {
                self.status = message;
                if maintained {
                    return Ok(self.query(false, false));
                }
            }
            Reply::AutoStart(enabled) => self.prefs.system.autostart = enabled,
            Reply::Key(exists) => self.prefs.system.has_key = exists,
            Reply::Exit => return Ok(Task::done(Msg::Exit)),
            Reply::Reload(message) => {
                self.status = message;
                return Ok(Task::batch([self.reload_settings(), self.prefs_system()]));
            }
            Reply::Diagnostics(summary, report) => {
                self.prefs.summary = summary;
                self.prefs.report = report;
            }
            Reply::Pending(pending) => self.prefs.pending = Some(pending),
            Reply::Model(path) => {
                let mut cfg = self.cfg.clone();
                cfg.ocr_model_dir = path.to_string_lossy().into_owned();
                self.ocr_report.clear();
                return self.save_config(cfg);
            }
            Reply::Engine(path) => {
                let mut cfg = self.cfg.clone();
                cfg.ocr_rapidocr_exe = path.to_string_lossy().into_owned();
                self.ocr_report.clear();
                return self.save_config(cfg);
            }
        }
        Ok(Task::none())
    }

    pub fn handle_prefs(&mut self, message: PrefsMsg) -> Result<Task<Msg>, String> {
        use PrefsMsg::*;
        let mut cfg = self.cfg.clone();
        match message {
            System(info) => self.prefs.system = *info,
            AutoUpdate => {
                if self.demo {
                    self.prefs.update = "演示模式不会连接更新服务".into();
                    return Ok(Task::none());
                }
                return Ok(self.check_release());
            }
            Autostart(enabled) => self.prefs.system.autostart = enabled,
            UpdateChecked(result) => {
                self.prefs.checking = false;
                self.prefs.release = None;
                match result {
                    Ok(Some((release, notes))) => {
                        self.prefs.update = format!("发现新版本 {}\n{}", release.tag, notes);
                        self.prefs.release = Some(release);
                    }
                    Ok(None) => self.prefs.update = "当前已是最新版本".into(),
                    Err(error) => self.prefs.update = format!("检查失败 · {error}"),
                }
            }
            Done(result) => return self.finish_job(result),
            Edit(field, value) => {
                if self.prefs.save_error.is_some() {
                    self.status.clear();
                }
                self.prefs.edit(field, value);
            }
            ShowPasswords(show) => self.prefs.show_passwords = show,
            Pulse => {
                if self.prefs.recording.is_some() {
                    self.prefs.pulse = !self.prefs.pulse;
                    return Ok(pulse());
                }
                self.prefs.pulse_scheduled = false;
            }
            Blur => {
                self.prefs.set_recording(None, self.demo);
                self.prefs.show_passwords = false;
                if self.prefs.dirty() && self.prefs.busy.is_none() {
                    return Ok(self.flush_dirty_prefs(AfterSave::Stay));
                }
            }
            Cancel => {
                self.prefs.pending = None;
                self.prefs.set_recording(None, self.demo);
            }
            _ if self.prefs.busy.is_some() => return Err("请等待当前操作完成".into()),
            DiscardDraft if !self.saving => {
                self.prefs.reset_drafts(&cfg);
                self.status.clear();
            }
            DiscardDraft => {}
            Select(tab) => return Ok(self.flush_dirty_prefs(AfterSave::Select(tab))),
            Set(setting) => {
                if matches!(setting, Setting::AutoVision(true)) {
                    if self.prefs.url.trim() != cfg.ocr_vision_url
                        || self.prefs.model.trim() != cfg.ocr_vision_model
                        || cfg.ocr_vision_model.is_empty()
                    {
                        return Err("请先保存接口地址和模型，再开启自动识别".into());
                    }
                    ocr::vision::endpoint_origin(&cfg.ocr_vision_url)?;
                    self.prefs.pending = Some(Pending::AutoVision);
                    return Ok(Task::none());
                }
                let save_drafts = self.prefs.dirty()
                    && matches!(setting, Setting::SkipSecrets(_) | Setting::Engine(_));
                if save_drafts {
                    if let Err(err) = self.prefs.apply_drafts(&mut cfg) {
                        self.prefs.save_error = Some(err.clone());
                        return Err(err);
                    }
                }
                if matches!(
                    setting,
                    Setting::Engine(_) | Setting::ResetExecutable | Setting::ResetModel
                ) {
                    self.ocr_report.clear();
                }
                setting.apply(&mut cfg);
                let task = self.save_config(cfg)?;
                if save_drafts {
                    self.prefs.after_save = Some(AfterSave::Stay);
                }
                return Ok(task);
            }
            SaveHistory | SavePrivacy | SaveVision => {
                if matches!(message, SaveVision) {
                    self.prefs.vision_dirty = true;
                }
                return Ok(self.flush_dirty_prefs(AfterSave::Stay));
            }
            SelfTest => {
                if self.demo || self.protected {
                    return Err("当前模式无法运行 OCR 自检".into());
                }
                if self.saving {
                    return Err("请等待当前设置保存后再运行自检".into());
                }
                if cfg.ocr_backend == "openai_vision"
                    && (self.prefs.url.trim() != cfg.ocr_vision_url
                        || self.prefs.model.trim() != cfg.ocr_vision_model
                        || self.prefs.prompt.trim() != cfg.ocr_vision_prompt
                        || !self.prefs.key.is_empty())
                {
                    return Err("请先保存接口设置和密钥，再运行自检".into());
                }
                self.ocr.as_ref().ok_or("OCR 尚未启动")?.run_self_test();
                self.ocr_report = "正在自检…".into();
            }
            Run(job @ (Job::ClearKey | Job::Admin | Job::Install | Job::ResetDirectory)) => {
                self.prefs.pending = Some(Pending::Danger(job));
            }
            Run(job @ Job::Transfer(..)) => {
                self.prefs.pending = None;
                return self.start_job(job);
            }
            Run(job) => return self.start_job(job),
            Confirm => match self.prefs.pending.take() {
                Some(Pending::Danger(job)) => return self.start_job(job),
                Some(Pending::AutoVision) => {
                    cfg.ocr_vision_auto = true;
                    return self.save_config(cfg);
                }
                Some(Pending::RestoreDefaults) => {
                    let defaults = AppSettings::default();
                    cfg.wake_hotkey = defaults.wake_hotkey;
                    cfg.settings_hotkey = defaults.settings_hotkey;
                    cfg.pause_hotkey = defaults.pause_hotkey;
                    cfg.panel_shortcuts = defaults.panel_shortcuts;
                    return self.save_config(cfg);
                }
                _ => {}
            },
            ResetKeys => {
                self.prefs.set_recording(None, self.demo);
                self.prefs.pending = Some(Pending::RestoreDefaults);
            }
            Record(target) => {
                shortcuts::find_spec(target).ok_or("未知快捷键")?;
                self.status.clear();
                self.prefs.set_recording(Some(target), self.demo);
                if !std::mem::replace(&mut self.prefs.pulse_scheduled, true) {
                    return Ok(pulse());
                }
            }
            Recorded(encoded) => {
                if let Some(target) = self.prefs.recording.take() {
                    self.prefs.set_recording(None, self.demo);
                    let vk = encoded & 0xff;
                    if vk != 0x1B {
                        bind_key(&mut cfg, target, vk, (encoded >> 8) & 15)?;
                        return self.save_config(cfg);
                    }
                }
            }
        }
        Ok(Task::none())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{capture, drive, sample};

    fn send(app: &mut App, message: PrefsMsg) {
        let task = app.update(Msg::Prefs(message));
        drive(app, task);
    }

    #[test]
    fn keyboard_settings_navigation_saves_drafts_and_respects_validation() {
        let mut app = sample("prefs-keyboard");
        let _ = app.prefs_open(Page::Settings);
        let press = |app: &mut App, key, shift| {
            let task = app.prefs_key(key, true, shift, false, false);
            drive(app, task);
        };
        press(&mut app, 0x09, true);
        assert_eq!(app.prefs.tab, Tab::About);
        press(&mut app, 0x09, false);
        assert_eq!(app.prefs.tab, Tab::General);
        send(&mut app, PrefsMsg::Select(Tab::History));
        send(&mut app, PrefsMsg::Edit(Field::Count, "-8".into()));
        press(&mut app, 0x09, false);
        assert_eq!(app.prefs.tab, Tab::History);
        assert!(app.prefs.save_error.is_some());
        send(&mut app, PrefsMsg::Edit(Field::Count, "500".into()));
        press(&mut app, 0x53, false);
        assert_eq!(app.prefs.tab, Tab::History);
        assert_eq!(app.storage.load_settings().max_history, 500);
        assert!(app.status.starts_with('✓'));
        press(&mut app, 0x09, false);
        assert_eq!(app.prefs.tab, Tab::Ocr);
    }

    #[test]
    fn settings_switches_in_dark_theme() {
        let mut app = sample("prefs-switches");
        app.cfg.theme_mode = "dark".into();
        for tab in [Tab::General, Tab::Privacy] {
            app.prefs.tab = tab;
            capture(
                &app,
                &format!("prefs-{}-dark", tab.label().0),
                iced::Size::new(780., 600.),
                app.preferences_view(),
            );
        }
    }

    #[test]
    fn history_flushes_on_blur_switch_and_escape_after_pending_save() {
        use PrefsMsg::*;
        let mut app = sample("prefs-history");
        let _ = app.prefs_open(Page::Settings);
        send(&mut app, Select(Tab::History));
        send(&mut app, Edit(Field::Count, "500".into()));
        let _ = app.prefs_open(Page::Settings);
        assert_eq!(app.prefs.count, "500");
        send(&mut app, Blur);
        assert_eq!(app.storage.load_settings().max_history, 500);
        send(&mut app, Edit(Field::Days, "45".into()));
        send(&mut app, Select(Tab::General));
        assert_eq!(app.prefs.tab, Tab::General);
        assert_eq!(app.storage.load_settings().retention_days, 45);

        send(&mut app, Select(Tab::History));
        send(&mut app, Edit(Field::Count, "600".into()));
        let pending = app.update(Msg::Prefs(SaveHistory));
        assert!(app.saving);
        send(&mut app, Edit(Field::Count, "700".into()));
        let escape = app.prefs_key(0x1b, false, false, false, false);
        drive(&mut app, escape);
        send(&mut app, Blur);
        assert!(app.prefs.open);
        drive(&mut app, pending);
        assert!(!app.prefs.open);
        assert_eq!(app.storage.load_settings().max_history, 700);
        let _ = app.prefs_open(Page::Settings);
        assert_eq!(app.prefs.tab, Tab::History);
        assert_eq!(app.prefs.count, "700");
    }

    #[test]
    fn failed_drafts_keep_the_tab_and_input_until_corrected_or_discarded() {
        use PrefsMsg::*;
        let mut app = sample("prefs-invalid");
        let _ = app.prefs_open(Page::Settings);
        send(&mut app, Select(Tab::History));
        for invalid in ["-1", "1.2", "", "2147483648"] {
            send(&mut app, Edit(Field::Days, invalid.into()));
            send(&mut app, Select(Tab::General));
            assert_eq!(app.prefs.tab, Tab::History);
            assert!(app.status.contains("天数"));
            assert_eq!(app.prefs.days, invalid);
            assert!(!app.saving);
        }
        send(&mut app, Edit(Field::Days, "7".into()));
        // 丢弃未轮询的写入任务，模拟相同回执通道返回磁盘故障。
        let _ = app.update(Msg::Prefs(Select(Tab::Privacy)));
        let _ = app.update(Msg::Saved(Err("测试写入失败".into())));
        assert!(app.prefs.dirty());
        assert_eq!(app.prefs.days, "7");
        assert_eq!(app.prefs.tab, Tab::History);
        send(&mut app, DiscardDraft);
        assert!(!app.prefs.dirty());
        assert_eq!(app.prefs.days, "0");
        let opened = app.prefs_open(Page::Privacy);
        drive(&mut app, opened);
        assert_eq!(app.prefs.tab, Tab::Privacy);
        send(&mut app, Edit(Field::Excluded, "C:\\app.exe".into()));
        send(&mut app, Blur);
        assert!(app.prefs.dirty());
        send(&mut app, Edit(Field::Excluded, "a.exe, A.exe".into()));
        send(&mut app, Blur);
        assert_eq!(app.storage.load_settings().excluded_apps, "a.exe");
    }

    #[test]
    fn invalid_vision_endpoint_prevents_close_and_reopen_preserves_draft() {
        use PrefsMsg::*;
        let mut app = sample("prefs-vision");
        app.cfg.ocr_backend = "openai_vision".into();
        app.cfg.ocr_vision_auto = true;
        app.cfg.theme_mode = "dark".into();
        let _ = app.prefs_open(Page::Settings);
        send(&mut app, Select(Tab::Ocr));
        send(&mut app, Edit(Field::Url, "http://example.org".into()));
        send(&mut app, Edit(Field::Model, "vision".into()));
        send(&mut app, Edit(Field::Prompt, "保留换行".into()));
        let close = app.update(Msg::ClosePrefs);
        drive(&mut app, close);
        assert!(app.prefs.open && app.status.contains("https://"));
        let _ = app.prefs_open(Page::Settings);
        assert_eq!(app.prefs.url, "http://example.org");
        assert_eq!(app.prefs.tab, Tab::Ocr);
        capture(
            &app,
            "prefs-invalid",
            iced::Size::new(740., 500.),
            app.preferences_view(),
        );
        send(
            &mut app,
            Edit(Field::Url, " https://example.org/v1 ".into()),
        );
        send(&mut app, Blur);
        let saved = app.storage.load_settings();
        assert_eq!(saved.ocr_vision_url, "https://example.org/v1");
        assert_eq!(saved.ocr_vision_model, "vision");
        assert_eq!(saved.ocr_vision_prompt, "保留换行");
        assert!(!saved.ocr_vision_auto);
        assert!(!app.prefs.dirty());
    }

    #[test]
    fn reloads_after_late_errors_and_partial_merge() {
        let change = Maintenance {
            generation: 7,
            merge: false,
        };
        assert!(!change.needs_reload_on_error(7, false));
        assert!(change.needs_reload_on_error(8, false));
        assert!(change.needs_reload_on_error(7, true));
        let merge = Maintenance {
            merge: true,
            ..change
        };
        assert!(merge.needs_reload_on_error(7, false));
    }
    #[test]
    fn normalizes_exclusions_and_rejects_paths() {
        assert_eq!(
            process_list(" A.exe；b.EXE, a.exe").unwrap(),
            "A.exe, b.EXE"
        );
        assert!(process_list(r"C:\app.exe").is_err());
        assert!(process_list("*.exe").is_err());
    }
    #[test]
    fn optional_bindings_are_clearable_and_conflicts_do_not_mutate() {
        let mut cfg = AppSettings::default();
        let original = cfg.wake_hotkey.clone();
        assert!(bind_key(&mut cfg, "wake", 0x58, shortcuts::MOD_ALT).is_err());
        assert_eq!(cfg.wake_hotkey, original);
        bind_key(&mut cfg, "settings", 0x08, 0).unwrap();
        assert!(cfg.settings_hotkey.is_empty());
    }
    #[test]
    fn extended_bindings_are_scoped_and_clearable() {
        let mut cfg = AppSettings::default();
        bind_key(&mut cfg, "quick_1", 0x72, shortcuts::MOD_ALT).unwrap();
        assert!(bind_key(&mut cfg, "category_text", 0x72, shortcuts::MOD_ALT).is_err());
        assert!(bind_key(&mut cfg, "wake", 0x72, shortcuts::MOD_ALT).is_err());
        assert!(bind_key(&mut cfg, "quick_1", 0x32, shortcuts::MOD_CTRL).is_err());
        assert!(bind_key(&mut cfg, "quick_1", 0x44, shortcuts::MOD_CTRL).is_err());
        assert_eq!(cfg.panel_shortcuts.quick_label(0), Some("Alt+F3"));
        bind_key(&mut cfg, "quick_1", 0x08, 0).unwrap();
        assert_eq!(cfg.panel_shortcuts.quick_label(0), None);
        assert!(bind_key(&mut cfg, "category_text", 0x31, shortcuts::MOD_CTRL).is_err());
        bind_key(&mut cfg, "quick_1", 0x31, shortcuts::MOD_CTRL).unwrap();
        assert_eq!(cfg.panel_shortcuts.quick_label(0), Some("Ctrl+1"));
        bind_key(&mut cfg, "category_files", 0x72, shortcuts::MOD_ALT).unwrap();
        bind_key(&mut cfg, "category_files", 0x2e, 0).unwrap();
        assert_eq!(cfg.panel_shortcuts.get("category_files"), Some(""));
    }
    #[test]
    fn renderer_choice_preserves_ocr_backend() {
        let mut cfg = AppSettings::default();
        let ocr = cfg.ocr_backend.clone();
        for backend in ["wgpu", "tiny-skia"] {
            Setting::Renderer(backend).apply(&mut cfg);
            assert_eq!(cfg.renderer_backend, backend);
            assert_eq!(cfg.ocr_backend, ocr);
        }
    }

    #[test]
    fn switching_to_vision_does_not_turn_on_uploads() {
        let mut cfg = AppSettings {
            ocr_vision_auto: true,
            ..Default::default()
        };
        Setting::Engine("openai_vision").apply(&mut cfg);
        assert!(!cfg.ocr_vision_auto);
        assert!(!format!("{:?}", PrefsMsg::Edit(Field::Key, "example".into())).contains("example"));
    }
}
