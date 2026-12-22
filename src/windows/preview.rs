//! 独立预览窗口。切换条目和关闭窗口都会使在途加载失效。
#[path = "../preview_data.rs"]
mod data;

use crate::{
    skin::{accent_icon, icon, palette, status_color, tool},
    App, Msg,
};
use data::{Document, Picture, TextData, Viewer};
use iced::{
    border, color, highlighter,
    widget::{
        button, column, container, image, operation, responsive, row, scrollable, space, text,
        text_editor, text_input,
    },
    Center, Color, ContentFit, Element, Fill, Font, Task, Theme,
};
use litepaste_core::clipboard;
use std::sync::{atomic::Ordering, Arc};
use zeroize::{Zeroize, Zeroizing};

const MONO: Font = Font::with_name("Consolas");

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Read,
    Code,
    Html,
    Rtf,
}

#[derive(Clone)]
pub enum PreviewMsg {
    Loaded(u64, Result<Option<Arc<Document>>, String>),
    Updated(u64, u64, Result<(bool, String, String), String>),
    Reveal,
    Mode(Mode),
    CloseDrawer,
    Zoom(Option<f32>),
    Editor(text_editor::Action),
    CopySelection,
    Locate(String),
    Completed(u64, Result<(), String>),
    EditNote,
    Note(String),
    SaveNote,
    Saved(u64, Result<(), String>),
    CancelNote,
}

// 备注、路径和 OCR 正文都可能包含敏感信息。
impl std::fmt::Debug for PreviewMsg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("PreviewMsg")
            .field(&std::mem::discriminant(self))
            .finish()
    }
}

#[derive(Default)]
pub struct Preview {
    pub id: Option<i64>,
    pub editing: bool,
    revision: u64,
    refresh: u64,
    generation: u64,
    locked: bool,
    revealing: bool,
    doc: Option<Arc<Document>>,
    failure: Option<String>,
    mode: Mode,
    zoom: Option<f32>,
    drawer: bool,
    editor: text_editor::Content,
    ocr_text: String,
    note: String,
    draft: String,
    saving: bool,
}

impl Preview {
    pub fn ready(&self) -> bool {
        self.doc.is_some()
    }

    fn clear(&mut self) {
        self.note.zeroize();
        self.draft.zeroize();
        self.ocr_text.zeroize();
        *self = Self {
            revision: self.revision.wrapping_add(1),
            ..Self::default()
        };
    }

    fn show_mode(&mut self, mode: Mode) {
        let Some(doc) = &self.doc else { return };
        let Viewer::Text(data) = &doc.view else {
            return;
        };
        self.mode = mode;
        self.editor = match mode {
            Mode::Read | Mode::Code => text_editor::Content::with_text(&doc.item.content),
            Mode::Html => text_editor::Content::with_text(&data.html),
            Mode::Rtf => text_editor::Content::with_text(&data.rtf),
        };
    }

    fn install(&mut self, doc: Arc<Document>) {
        self.note.clone_from(&doc.item.note);
        self.doc = Some(doc.clone());
        match &doc.view {
            Viewer::Image(_) => {
                self.ocr_text.clone_from(&doc.item.ocr_text);
                self.drawer = !self.ocr_text.is_empty();
                self.editor = text_editor::Content::with_text(&self.ocr_text);
            }
            Viewer::Text(data) => self.show_mode(if data.language.is_some() {
                Mode::Code
            } else {
                Mode::Read
            }),
            Viewer::Files(_) => {}
        }
    }
}

impl App {
    pub fn preview_clip(&mut self, id: i64) -> Task<Msg> {
        self.load_preview(id, false)
    }

    pub fn relock_preview(&mut self) {
        let p = &mut self.preview;
        if let Some(id) = p.id {
            if self.cfg.privacy_mode
                || p.revealing
                || p.doc.as_ref().is_some_and(|d| d.item.is_sensitive)
            {
                p.clear();
                p.id = Some(id);
                p.generation = self.list_generation;
                p.locked = true;
            }
        }
    }

    fn load_preview(&mut self, id: i64, reveal: bool) -> Task<Msg> {
        self.preview.clear();
        let generation = self.list_generation;
        if !data::current(&self.storage, generation) {
            return Task::done(Msg::ClosePreview);
        }
        let p = &mut self.preview;
        p.id = Some(id);
        p.generation = generation;
        let shield = self.cfg.privacy_mode;
        if (shield && !reveal) || self.changing_mask == Some(id) {
            p.locked = true;
            return Task::none();
        }
        p.revealing = reveal;
        let revision = p.revision;
        let storage = self.storage.clone();
        Task::perform(
            async move { data::load(storage, generation, id, reveal, shield) },
            move |result| Msg::Preview(PreviewMsg::Loaded(revision, result)),
        )
    }

    pub fn preview_closed(&mut self) {
        self.preview.clear();
    }

    pub fn preview_zoom(&mut self, delta: f32) {
        let p = &mut self.preview;
        if matches!(p.doc.as_deref().map(|d| &d.view), Some(Viewer::Image(_))) && delta != 0.0 {
            let zoom = p.zoom.unwrap_or(1.0);
            p.zoom = Some((zoom + delta.signum() * 0.25).clamp(0.25, 4.0));
        }
    }

    pub fn refresh_preview(&mut self) -> Task<Msg> {
        let p = &mut self.preview;
        let Some(id) = p.id else { return Task::none() };
        if p.generation != self.list_generation || !data::current(&self.storage, p.generation) {
            self.preview_closed();
            return Task::done(Msg::ClosePreview);
        }
        p.refresh = p.refresh.wrapping_add(1);
        if !p.ready() {
            return Task::none();
        }
        let (revision, refresh, generation) = (p.revision, p.refresh, p.generation);
        let revealed = p.doc.as_ref().is_some_and(|d| d.item.is_sensitive);
        let storage = self.storage.clone();
        Task::perform(
            async move {
                let _guard = data::guard(&storage, generation)?;
                let mut clip = storage.get_by_id(id)?.ok_or("记录已不存在")?;
                if clip.is_sensitive && !revealed {
                    crate::privacy::redact(&mut clip, false);
                    return Ok((true, String::new(), String::new()));
                }
                let note = std::mem::take(&mut clip.note);
                let ocr = std::mem::take(&mut clip.ocr_text);
                crate::privacy::redact(&mut clip, false);
                Ok((clip.is_sensitive, note, ocr))
            },
            move |result| Msg::Preview(PreviewMsg::Updated(revision, refresh, result)),
        )
    }

    pub fn handle_preview(&mut self, msg: PreviewMsg) -> Result<Task<Msg>, String> {
        use PreviewMsg::*;
        if matches!(msg, Saved(..)) {
            self.writes -= 1;
        }
        let p = &mut self.preview;
        let Some(id) = p.id else {
            if let Saved(_, result) = msg {
                return Ok(Task::done(Msg::Refresh(result)));
            }
            return Ok(Task::none());
        };
        if p.generation != self.list_generation || !data::current(&self.storage, p.generation) {
            self.preview_closed();
            return Ok(Task::done(Msg::ClosePreview));
        }
        match msg {
            Loaded(rev, result) if rev == p.revision => match result {
                // 图片解码时 OCR 可能刚把该条标为敏感或移除，先重新读库再展示。
                Ok(Some(doc)) if p.refresh != 0 => {
                    return Ok(self.load_preview(id, doc.item.is_sensitive))
                }
                Ok(Some(doc)) => p.install(doc),
                Ok(None) => p.locked = true,
                Err(error) => p.failure = Some(error),
            },
            Updated(rev, req, result) if rev == p.revision && req == p.refresh => {
                let Ok((sensitive, note, ocr)) = result else {
                    return Ok(self.preview_clip(id));
                };
                if sensitive && p.doc.as_ref().is_some_and(|d| !d.item.is_sensitive) {
                    return Ok(self.preview_clip(id));
                }
                p.note = note;
                if p.ocr_text != ocr {
                    p.editor = text_editor::Content::with_text(&ocr);
                    p.ocr_text = ocr;
                    p.drawer = true;
                }
            }
            Reveal => {
                let reveal = p.locked;
                self.clear_reveal();
                return Ok(self.load_preview(id, reveal));
            }
            Mode(mode) => p.show_mode(mode),
            CloseDrawer => p.drawer = !p.drawer,
            Zoom(value) => p.zoom = value,
            Editor(action) if p.ready() && !action.is_edit() => p.editor.perform(action),
            CopySelection if p.ready() && !self.pasting => {
                if self.demo {
                    return Err("演示模式不会更改剪贴板".into());
                }
                if let Some(value) = p.editor.selection().filter(|value| !value.is_empty()) {
                    let generation = p.generation;
                    let storage = self.storage.clone();
                    let value = Zeroizing::new(value);
                    let epoch = self.paste_epoch.clone();
                    let ticket = epoch.fetch_add(1, Ordering::AcqRel) + 1;
                    self.pasting = true;
                    return Ok(Task::perform(
                        async move {
                            let _guard = data::guard(&storage, generation)?;
                            if ticket != epoch.load(Ordering::Acquire) {
                                return Err("复制已取消".into());
                            }
                            clipboard::write_text_to_clipboard(&value).map(|_| false)
                        },
                        move |result| Msg::Pasted(ticket, result),
                    ));
                }
            }
            Locate(path) if p.ready() => {
                if self.demo {
                    return Err("演示模式不打开外部应用".into());
                }
                let (revision, generation) = (p.revision, p.generation);
                let storage = self.storage.clone();
                return Ok(Task::perform(
                    async move {
                        if !data::current(&storage, generation) {
                            return Err("预览记录已过期".into());
                        }
                        clipboard::reveal_in_explorer(&path)
                    },
                    move |r| Msg::Preview(Completed(revision, r)),
                ));
            }
            Completed(rev, result) if rev == p.revision => result?,
            EditNote if p.ready() => {
                p.editing = true;
                p.draft.clone_from(&p.note);
                return Ok(operation::focus("preview-note")
                    .chain(operation::move_cursor_to_end("preview-note")));
            }
            Note(value) if p.editing && !p.saving => p.draft = value,
            SaveNote if p.editing && !p.saving => {
                let storage = self.storage.clone();
                let note = Zeroizing::new(p.draft.trim().to_owned());
                let (revision, generation) = (p.revision, p.generation);
                p.saving = true;
                self.writes += 1;
                return Ok(Task::perform(
                    async move {
                        let _guard = data::guard(&storage, generation)?;
                        storage.update_note(id, &note)
                    },
                    move |result| Msg::Preview(Saved(revision, result)),
                ));
            }
            Saved(rev, result) => {
                if rev == p.revision {
                    p.saving = false;
                    result?;
                    p.note = p.draft.trim().to_owned();
                    p.editing = false;
                    p.draft.zeroize();
                    return Ok(Task::done(Msg::Refresh(Ok(()))));
                }
                return Ok(Task::done(Msg::Refresh(result)));
            }
            CancelNote if !p.saving => {
                p.editing = false;
                p.draft.zeroize();
            }
            _ => {}
        }
        Ok(Task::none())
    }

    pub fn preview_view(&self) -> Element<'_, Msg> {
        let p = &self.preview;
        if p.generation != self.list_generation || !data::current(&self.storage, p.generation) {
            return container(text("数据目录正在维护或已切换"))
                .center(Fill)
                .into();
        }
        let mut base = column![].spacing(10).padding(14).width(Fill).height(Fill);
        if let Some(doc) = &p.doc {
            let id = doc.item.id;
            let (kind, title) = match &doc.view {
                Viewer::Image(pic) => (
                    "image",
                    format!(
                        "{} × {}   ·   {}",
                        pic.width,
                        pic.height,
                        data::size_label(pic.bytes as u64)
                    ),
                ),
                Viewer::Files(files) => ("folder", format!("文件列表   ·   {} 项", files.len())),
                Viewer::Text(data) if data.language.is_some() => (
                    "code",
                    format!(
                        "{}   ·   第 {} / {} 行",
                        data.language.unwrap_or_default(),
                        p.editor.cursor().position.line + 1,
                        p.editor.line_count()
                    ),
                ),
                Viewer::Text(_) => (
                    "text",
                    format!(
                        "{}   ·   {} 字符",
                        if doc.item.rich_flags == 0 {
                            "文本"
                        } else {
                            "富文本"
                        },
                        doc.item.char_count
                    ),
                ),
            };
            let mut heading = row![
                accent_icon(kind, 18.0),
                text(title).size(14),
                space::horizontal()
            ]
            .spacing(8)
            .align_y(Center);
            if doc.item.is_sensitive {
                heading = heading.push(tool(
                    "lock",
                    "隐藏敏感内容",
                    Msg::Preview(PreviewMsg::Reveal),
                    true,
                ));
            }
            if matches!(doc.item.sub_kind.as_str(), "url" | "email" | "path") {
                heading = heading.push(tool("external", "打开或定位", Msg::External(id), false));
            }
            heading = heading.push(tool("copy", "仅复制", Msg::Write(id, false, false), false));
            let body: Element<'_, Msg> = match &doc.view {
                Viewer::Image(pic) => p.picture(id, pic, self.cfg.ocr_backend == "openai_vision"),
                Viewer::Files(files) => p.files(id, files),
                Viewer::Text(data) => p.text(id, data, self.theme() == Theme::Dark),
            };
            base = base.push(heading).push(body).push(p.notes());
        } else if p.locked {
            base = base.push(
                container(
                    column![
                        accent_icon("lock", 26.0),
                        text("隐私内容已遮罩").size(16),
                        action("显示内容", Msg::Preview(PreviewMsg::Reveal), true),
                    ]
                    .align_x(Center)
                    .spacing(14),
                )
                .center(Fill),
            );
        } else {
            base = base.push(
                container(text(p.failure.as_deref().unwrap_or("正在加载预览…")).size(14))
                    .center(Fill),
            );
        }
        if !self.status.is_empty() {
            base = base.push(
                text(&self.status)
                    .size(12)
                    .height(18)
                    .wrapping(text::Wrapping::None)
                    .color(status_color(&self.theme(), &self.status)),
            );
        }
        container(base)
            .style(|theme| {
                let p = palette(theme);
                container::Style {
                    background: Some(p.bg.into()),
                    text_color: Some(p.text),
                    ..Default::default()
                }
            })
            .into()
    }
}

fn muted(theme: &Theme) -> text::Style {
    text::Style {
        color: Some(palette(theme).muted),
    }
}

fn paper(theme: &Theme) -> container::Style {
    let p = palette(theme);
    container::Style {
        background: Some(p.surface.into()),
        border: border::rounded(10).width(1).color(p.subtle),
        ..Default::default()
    }
}

fn action<'a>(label: &'a str, msg: Msg, active: bool) -> Element<'a, Msg> {
    button(text(label).size(12))
        .padding([6, 9])
        .on_press(msg)
        .style(move |theme, status| {
            let p = palette(theme);
            let hover = matches!(status, button::Status::Hovered | button::Status::Pressed);
            button::Style {
                background: Some(
                    if active {
                        p.accent
                    } else if hover {
                        p.soft
                    } else {
                        p.surface
                    }
                    .into(),
                ),
                text_color: if active { Color::WHITE } else { p.text },
                border: border::rounded(7)
                    .width(1)
                    .color(if active { p.accent } else { p.subtle }),
                ..Default::default()
            }
        })
        .into()
}

fn scroll_axes() -> scrollable::Direction {
    scrollable::Direction::Both {
        horizontal: Default::default(),
        vertical: Default::default(),
    }
}

impl Preview {
    fn notes(&self) -> Element<'_, Msg> {
        if self.editing {
            return row![
                text_input("输入备注", &self.draft)
                    .id("preview-note")
                    .size(13)
                    .padding(7)
                    .on_input(|s| Msg::Preview(PreviewMsg::Note(s)))
                    .on_submit(Msg::Preview(PreviewMsg::SaveNote)),
                action("取消", Msg::Preview(PreviewMsg::CancelNote), false),
                action(
                    if self.saving { "保存中" } else { "保存" },
                    Msg::Preview(PreviewMsg::SaveNote),
                    true
                ),
            ]
            .spacing(8)
            .align_y(Center)
            .into();
        }
        button(
            row![
                icon("note", 16.0),
                text(if self.note.is_empty() {
                    "添加备注"
                } else {
                    self.note.as_str()
                })
                .size(13)
                .width(Fill)
                .height(20)
                .wrapping(text::Wrapping::None)
                .style(muted),
                icon("edit", 15.0),
            ]
            .align_y(Center)
            .spacing(8),
        )
        .padding([5, 8])
        .width(Fill)
        .style(button::text)
        .on_press(Msg::Preview(PreviewMsg::EditNote))
        .into()
    }

    fn selectable(&self, syntax: Option<(&str, highlighter::Theme)>) -> Element<'_, Msg> {
        use text_editor::Binding;
        let mono = self.mode != Mode::Read;
        let editor = text_editor(&self.editor)
            .id("preview-editor")
            .height(Fill)
            .padding(12)
            .size(if mono { 13 } else { 14 })
            .line_height(1.55)
            .style(|theme, status| {
                let p = palette(theme);
                text_editor::Style {
                    background: p.surface.into(),
                    border: border::rounded(10).width(1).color(p.subtle),
                    value: p.text,
                    ..text_editor::default(theme, status)
                }
            })
            .on_action(|action| Msg::Preview(PreviewMsg::Editor(action)))
            .key_binding(|key| match Binding::from_key_press(key)? {
                Binding::Copy => Some(Binding::Custom(Msg::Preview(PreviewMsg::CopySelection))),
                binding @ (Binding::Select(_)
                | Binding::SelectAll
                | Binding::SelectWord
                | Binding::SelectLine
                | Binding::Move(_)) => Some(binding),
                _ => None,
            });
        if let Some((token, theme)) = syntax {
            editor.font(MONO).highlight(token, theme).into()
        } else if mono {
            editor.font(MONO).into()
        } else {
            editor.into()
        }
    }

    fn text<'a>(&'a self, id: i64, data: &'a TextData, dark: bool) -> Element<'a, Msg> {
        let tab = |name, mode| {
            action(
                name,
                Msg::Preview(PreviewMsg::Mode(mode)),
                self.mode == mode,
            )
        };
        let mut controls = row![].spacing(6).align_y(Center);
        let rich = !data.html.is_empty() || !data.rtf.is_empty();
        if data.language.is_some() {
            controls = controls
                .push(tab("代码", Mode::Code))
                .push(tab("纯文本", Mode::Read));
        } else if rich {
            controls = controls.push(tab("阅读", Mode::Read));
            if !data.html.is_empty() {
                controls = controls.push(tab("HTML 源码", Mode::Html));
            }
            if !data.rtf.is_empty() {
                controls = controls.push(tab("RTF 源码", Mode::Rtf));
            }
        } else {
            controls = controls.push(text("可选择部分文字复制").size(12).style(muted));
        }
        controls = controls.push(space::horizontal());
        if rich {
            controls = controls.push(action("纯文本粘贴", Msg::Write(id, true, true), false));
        }
        controls = controls.push(action(
            if rich { "保留格式粘贴" } else { "粘贴" },
            Msg::Write(id, false, true),
            true,
        ));
        let syntax = if self.mode == Mode::Code {
            let theme = if dark {
                highlighter::Theme::Base16Ocean
            } else {
                highlighter::Theme::InspiredGitHub
            };
            data.language.map(|lang| (data::syntax_token(lang), theme))
        } else {
            None
        };
        column![controls, self.selectable(syntax)]
            .height(Fill)
            .spacing(10)
            .into()
    }

    fn picture<'a>(&'a self, id: i64, pic: &'a Picture, online: bool) -> Element<'a, Msg> {
        let zoom = self
            .zoom
            .map(|z| format!("{:.0}%", z * 100.0))
            .unwrap_or_else(|| "Ctrl + 滚轮缩放".into());
        let bar = row![
            action(
                "Fit",
                Msg::Preview(PreviewMsg::Zoom(None)),
                self.zoom.is_none()
            ),
            action(
                "1:1",
                Msg::Preview(PreviewMsg::Zoom(Some(1.0))),
                self.zoom == Some(1.0)
            ),
            text(zoom).size(12).style(muted),
            space::horizontal(),
            action(
                "定位文件",
                Msg::Preview(PreviewMsg::Locate(pic.path.to_string_lossy().into_owned())),
                false
            ),
            action("另存为…", Msg::External(id), false),
            action("粘贴原图", Msg::Write(id, false, true), true),
        ]
        .spacing(6)
        .align_y(Center);
        let stage: Element<'_, Msg> = match self.zoom {
            None => responsive(move |stage| {
                // 高 DPI 屏上，按原尺寸显示时使用最近邻，避免把小图标再次线性插值。
                let native = pic.width as f32 <= stage.width && pic.height as f32 <= stage.height;
                image(pic.handle.clone())
                    .width(Fill)
                    .height(Fill)
                    .content_fit(ContentFit::ScaleDown)
                    .filter_method(if native {
                        image::FilterMethod::Nearest
                    } else {
                        image::FilterMethod::Linear
                    })
                    .into()
            })
            .into(),
            Some(scale) => {
                let photo = image(pic.handle.clone())
                    .width(pic.width as f32 * scale)
                    .height(pic.height as f32 * scale)
                    .filter_method(if scale >= 1.0 {
                        image::FilterMethod::Nearest
                    } else {
                        image::FilterMethod::Linear
                    });
                container(scrollable(photo).direction(scroll_axes()))
                    .center(Fill)
                    .into()
            }
        };
        let mut drawer = row![
            tool(
                if self.drawer { "down" } else { "up" },
                "展开或折叠识别文字",
                Msg::Preview(PreviewMsg::CloseDrawer),
                self.drawer
            ),
            button(text("识别结果").size(13))
                .style(button::text)
                .on_press(Msg::Preview(PreviewMsg::CloseDrawer)),
            space::horizontal(),
        ]
        .spacing(6)
        .align_y(Center);
        if !self.ocr_text.is_empty() {
            drawer = drawer.push(action("复制全部文字", Msg::Write(id, true, false), false));
        }
        let label = if online {
            "使用 Vision 识别"
        } else if self.ocr_text.is_empty() {
            "识别文字"
        } else {
            "重新识别"
        };
        drawer = drawer.push(action(label, Msg::Ocr(id), false));
        let mut body = column![
            bar,
            container(stage).center(Fill).style(paper).padding(6),
            drawer,
        ]
        .spacing(8)
        .height(Fill);
        if self.drawer {
            let content = if self.ocr_text.is_empty() {
                container(text("未识别到文字").size(13).style(muted))
                    .center(Fill)
                    .style(paper)
                    .into()
            } else {
                self.selectable(None)
            };
            body = body.push(container(content).height(105));
        }
        body.into()
    }

    fn files<'a>(&self, id: i64, files: &'a [data::FileRow]) -> Element<'a, Msg> {
        let mut list = column![].spacing(7).padding([0, 6]);
        for file in files {
            let available = file.info.is_some();
            let status: Element<'_, Msg> = if let Some(info) = &file.info {
                row![text(info).size(12).style(muted), icon("external", 14.0)]
                    .spacing(12)
                    .align_y(Center)
                    .into()
            } else {
                container(text("已失效").size(12))
                    .padding([3, 7])
                    .style(|theme| container::Style {
                        text_color: Some(if palette(theme).dark {
                            color!(0xFCD34D)
                        } else {
                            color!(0x92400E)
                        }),
                        background: Some(color!(0xF59E0B).scale_alpha(0.13).into()),
                        border: border::rounded(6),
                        ..Default::default()
                    })
                    .into()
            };
            let mut entry = button(
                row![
                    accent_icon(if file.directory { "folder" } else { "file" }, 18.0),
                    text(&file.path)
                        .width(Fill)
                        .size(13)
                        .wrapping(text::Wrapping::WordOrGlyph),
                    status,
                ]
                .align_y(Center)
                .spacing(12),
            )
            .width(Fill)
            .padding(12)
            .style(|theme, status| {
                let p = palette(theme);
                button::Style {
                    background: Some(
                        if status == button::Status::Hovered {
                            p.soft
                        } else {
                            p.surface
                        }
                        .into(),
                    ),
                    text_color: p.text,
                    border: border::rounded(8).width(1).color(p.subtle),
                    ..Default::default()
                }
            });
            if available {
                entry = entry.on_press(Msg::Preview(PreviewMsg::Locate(file.path.clone())));
            }
            list = list.push(entry);
        }
        column![
            row![
                text("单击条目可在资源管理器中定位").size(12).style(muted),
                space::horizontal(),
                action("复制路径", Msg::Write(id, true, false), false),
                action("粘贴文件", Msg::Write(id, false, true), true),
            ]
            .spacing(6)
            .align_y(Center),
            scrollable(list).height(Fill).width(Fill),
        ]
        .height(Fill)
        .spacing(10)
        .into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{capture, drive, sample};
    use iced::Size;

    const SIZE: Size = Size::new(680., 540.);

    fn inspect(app: &mut App, id: i64, name: &str) {
        let task = app.preview_clip(id);
        drive(app, task);
        assert!(app.preview.ready(), "{name}: {:?}", app.preview.failure);
        capture(app, name, SIZE, app.preview_view());
    }

    fn preview_ui(app: &App) -> iced_test::Simulator<'_, Msg> {
        iced_test::Simulator::with_size(
            iced::Settings {
                default_font: crate::launch::FONT,
                ..Default::default()
            },
            SIZE,
            app.preview_view(),
        )
    }

    fn click(app: &mut App, label: &'static str) {
        let mut ui = preview_ui(app);
        ui.click(label).unwrap();
        let events: Vec<_> = ui.into_messages().collect();
        assert!(!events.is_empty(), "{label}");
        for event in events {
            let Msg::Preview(msg) = event else {
                panic!("预览操作产生了非预期事件：{label}");
            };
            let task = app.handle_preview(msg).unwrap();
            drive(app, task);
        }
    }

    #[test]
    fn quicklook_image_drawer_small_icon_and_tall_scroll() {
        let mut app = sample("preview-images");
        let photo = app
            .history
            .items
            .iter()
            .find(|i| i.kind == "image")
            .unwrap()
            .id;
        app.storage
            .update_ocr_text(photo, "海边日出\n清晨五点半集合")
            .unwrap();
        inspect(&mut app, photo, "preview-image");
        assert!(app.preview.drawer);
        click(&mut app, "识别结果");
        assert!(!app.preview.drawer);
        let icon = litepaste_core::icon::generate_app_icon_rgba_sized(32);
        let (id, _, _) = app
            .storage
            .upsert_image(&icon, None, 32, 32, "图标")
            .unwrap();
        inspect(&mut app, id, "preview-icon");
        assert!(matches!(
            &app.preview.doc.as_ref().unwrap().view,
            Viewer::Image(Picture {
                width: 32,
                height: 32,
                ..
            })
        ));
        assert!(app.preview.zoom.is_none() && !app.preview.drawer);
        let tall = ::image::RgbaImage::from_fn(480, 4000, |x, y| {
            let band = y / 250;
            if y % 250 < 4 || x < 12 {
                ::image::Rgba([43, 100, 170, 255])
            } else {
                ::image::Rgba([165, 210 - band as u8 * 6, 230, 255])
            }
        });
        let (id, _, _) = app
            .storage
            .upsert_image(tall.as_raw(), None, 480, 4000, "截图")
            .unwrap();
        inspect(&mut app, id, "preview-tall-fit");
        assert!(matches!(
            &app.preview.doc.as_ref().unwrap().view,
            Viewer::Image(Picture {
                width: 480,
                height: 4000,
                ..
            })
        ));
        click(&mut app, "1:1");
        assert_eq!(app.preview.zoom, Some(1.0));
        capture(&app, "preview-tall-scroll", SIZE, app.preview_view());
        for _ in 0..20 {
            app.preview_zoom(1.0);
        }
        assert_eq!(app.preview.zoom, Some(4.0));
        for _ in 0..20 {
            app.preview_zoom(-1.0);
        }
        assert_eq!(app.preview.zoom, Some(0.25));
        click(&mut app, "Fit");
        assert!(app.preview.zoom.is_none());
        let old = Arc::downgrade(app.preview.doc.as_ref().unwrap());
        app.preview_closed();
        assert!(old.upgrade().is_none());
    }

    #[test]
    fn code_selection_copies_only_source_and_remains_read_only() {
        use iced::{keyboard, mouse, Event, Point};
        use text_editor::{Action, Edit};

        let mut app = sample("preview-code-selection");
        assert!(app.demo);
        for (name, code, theme, status) in [
            (
                "rust",
                "fn main() {\n    println!(\"你好\");\n}",
                "light",
                "复制失败",
            ),
            ("json", "{\n    \"name\": \"海边\"\n}", "dark", "已暂停采集"),
        ] {
            app.cfg.theme_mode = theme.into();
            let id = app.storage.upsert_text(code, "编辑器").unwrap();
            let task = app.preview_clip(id);
            drive(&mut app, task);
            assert_eq!(app.preview.mode, Mode::Code);
            let mut ui = preview_ui(&app);
            let bounds = ui
                .find(iced_test::selector::id("preview-editor"))
                .unwrap()
                .bounds();
            // 从第二行行首拖到右侧空白区域，确保复制内容只有原始代码。
            let y = bounds.y + 42.;
            ui.point_at(Point::new(bounds.x + 12., y));
            ui.simulate([Event::Mouse(mouse::Event::ButtonPressed(
                mouse::Button::Left,
            ))]);
            let position = Point::new(bounds.x + bounds.width - 20., y);
            ui.point_at(position);
            ui.simulate([
                Event::Mouse(mouse::Event::CursorMoved { position }),
                Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
            ]);
            ui.typewrite("x");
            for key in ["x", "v", "c"] {
                let mut event =
                    iced_test::simulator::press_key(keyboard::Key::Character(key.into()), None);
                if let Event::Keyboard(keyboard::Event::KeyPressed { modifiers, .. }) = &mut event {
                    *modifiers = keyboard::Modifiers::COMMAND;
                }
                ui.simulate([event]);
            }
            let events: Vec<_> = ui.into_messages().collect();
            let mut copies = 0;
            for event in events {
                match event {
                    Msg::Preview(PreviewMsg::Editor(action)) => {
                        assert!(!action.is_edit());
                        let _ = app.handle_preview(PreviewMsg::Editor(action)).unwrap();
                    }
                    Msg::Preview(PreviewMsg::CopySelection) => {
                        copies += 1;
                        assert_eq!(
                            app.preview.editor.selection().as_deref(),
                            code.lines().nth(1)
                        );
                        assert!(app.handle_preview(PreviewMsg::CopySelection).is_err());
                    }
                    _ => panic!("非预期的代码视图操作"),
                }
            }
            assert_eq!(copies, 1);
            assert!(!app.pasting);
            let _ = app
                .handle_preview(PreviewMsg::Editor(Action::Edit(Edit::Insert('x'))))
                .unwrap();
            assert_eq!(app.preview.editor.text().replace("\r\n", "\n"), code);
            assert_eq!(
                app.preview.editor.selection().as_deref(),
                code.lines().nth(1)
            );
            app.status = status.into();
            // 新建的模拟器需重新聚焦才会绘制选区，不应用这次单击产生的光标移动消息。
            let mut ui = preview_ui(&app);
            ui.click(iced_test::selector::id("preview-editor")).unwrap();
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("target/screenshots")
                .join(std::process::id().to_string())
                .join(format!("preview-code-selected-{name}.png"));
            assert!(ui
                .snapshot(&app.theme())
                .unwrap()
                .matches_image(path)
                .unwrap());
        }
    }

    #[test]
    fn quicklook_code_rich_files_and_private_text() {
        let mut app = sample("preview");
        let code =
            "fn main() {\n    let colors = [\"蓝\", \"绿\"];\n    println!(\"{colors:?}\");\n}";
        let id = app.storage.upsert_text(code, "编辑器").unwrap();
        inspect(&mut app, id, "preview-code");
        assert_eq!(app.preview.mode, Mode::Code);
        click(&mut app, "纯文本");
        assert_eq!(app.preview.editor.text().replace("\r\n", "\n"), code);
        let html = "<h2>海边散步计划</h2><ul><li>查看潮汐表</li><li>带上相机</li></ul>";
        let rtf = r"{\rtf1 Trip itinerary}";
        let id = app
            .storage
            .upsert_text_full(
                "海边散步计划",
                "文档",
                "",
                Some(html.as_bytes()),
                Some(rtf.as_bytes()),
                false,
            )
            .unwrap();
        inspect(&mut app, id, "preview-rich");
        assert!(app.preview.editor.text().contains("带上相机"));
        click(&mut app, "HTML 源码");
        assert_eq!(app.preview.editor.text(), html);
        click(&mut app, "RTF 源码");
        assert_eq!(app.preview.editor.text(), rtf);
        let paths = [
            r"C:\Windows\System32\notepad.exe".into(),
            r"C:\Windows\Fonts".into(),
            r"C:\示例\海边散步计划.pdf".into(),
        ];
        let id = app.storage.upsert_files(&paths, "资源管理器").unwrap();
        inspect(&mut app, id, "preview-files");
        let Viewer::Files(files) = &app.preview.doc.as_ref().unwrap().view else {
            panic!("文件预览类型错误");
        };
        assert_eq!(files.len(), paths.len());
        let id = app
            .storage
            .upsert_text_full("模拟私密内容", "测试", "", None, None, true)
            .unwrap();
        let task = app.preview_clip(id);
        drive(&mut app, task);
        assert!(app.preview.locked && !app.preview.ready());
        assert!(app.preview.editor.is_empty());
        click(&mut app, "显示内容");
        assert_eq!(app.preview.editor.text(), "模拟私密内容");
        let lock = app.update(Msg::Locked);
        drive(&mut app, lock);
        assert!(app.preview.id.is_none() && app.preview.editor.is_empty());
    }

    #[test]
    fn preview_ignores_stale_reads_and_saves_only_to_the_original_database() {
        let mut app = sample("preview-generation");
        let a = app.storage.upsert_text("甲", "测试").unwrap();
        let b = app.storage.upsert_text("乙", "测试").unwrap();
        let old = app.preview_clip(a);
        let latest = app.preview_clip(b);
        drive(&mut app, latest);
        drive(&mut app, old);
        assert_eq!(app.preview.editor.text(), "乙");
        let _ = app.handle_preview(PreviewMsg::EditNote).unwrap();
        let _ = app
            .handle_preview(PreviewMsg::Note("旧库备注".into()))
            .unwrap();
        let save = app.handle_preview(PreviewMsg::SaveNote).unwrap();
        assert_eq!(app.writes, 1);
        let read = app.preview_clip(a);
        app.storage.generation.fetch_add(1, Ordering::AcqRel);
        drive(&mut app, read);
        assert!(app.preview.id.is_none());
        let stale = app.preview_clip(b);
        drive(&mut app, stale);
        assert!(!app.preview.ready());
        drive(&mut app, save);
        assert_eq!(app.writes, 0);
        assert!(app.storage.get_by_id(b).unwrap().unwrap().note.is_empty());
    }

    #[test]
    fn fit_never_upscales_small_icons_and_shrinks_long_images() {
        let bounds = Size::new(620.0, 360.0);
        let icon = Size::new(32.0, 32.0);
        assert_eq!(ContentFit::ScaleDown.fit(icon, bounds), icon);
        assert_eq!(
            ContentFit::ScaleDown.fit(Size::new(1000.0, 4000.0), bounds),
            Size::new(90.0, 360.0)
        );
    }

    #[test]
    fn closing_invalidates_pending_loads_and_drops_private_buffers() {
        let mut preview = Preview {
            id: Some(9),
            revision: 10,
            note: "private".into(),
            ocr_text: "hidden".into(),
            editor: text_editor::Content::with_text("private"),
            ..Default::default()
        };
        preview.clear();
        assert_eq!(preview.revision, 11);
        assert!(!preview.ready());
        assert!(preview.id.is_none() && preview.note.is_empty() && preview.ocr_text.is_empty());
        assert!(preview.editor.is_empty());
        assert!(!format!("{:?}", PreviewMsg::Note("private".into())).contains("private"));
    }
}
