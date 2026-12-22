//! 视图只为可见条目和两侧各 240px 缓冲区创建组件。
use crate::{assets, skin, App, Msg};
use chrono::Local;
use iced::widget::{button, column, container, scrollable, space, text};
use iced::{color, highlighter, Center, Color, Element, Fill, Padding};
use litepaste_core::{
    content::parse_css_color,
    storage::ClipItem,
    view_model::{extract_match_snippet, format_relative_time_at, ocr_summary},
};
use std::ops::Range;
use zeroize::Zeroize;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tag {
    Text,
    Html,
    Rtf,
    Code,
    Link,
    Email,
    Color,
    Files,
    Image,
}

pub struct Span {
    pub text: String,
    pub matched: bool,
    pub syntax: Option<(Option<Color>, Option<Color>)>,
}

impl Span {
    fn plain(text: String) -> Self {
        Self {
            text,
            matched: false,
            syntax: None,
        }
    }
}

pub struct CardRowVm {
    pub id: i64,
    pub masked: bool,
    pub tag: Tag,
    pub label: String,
    pub swatch: Option<Color>,
    pub source: String,
    pub source_exe_key: String,
    pub thumb_key: Option<String>,
    pub file_missing: bool,
    pub body: Vec<Span>,
    pub note: String,
    pub group: String,
    pub shortcut_slot: Option<usize>,
    pub time: String,
    pub pinned: bool,
    pub top_pinned: bool,
    pub image_height: f32,
    pub body_height: f32,
    pub estimated_height: f32,
}

impl Drop for CardRowVm {
    fn drop(&mut self) {
        // 普通卡片被改为隐私记录时，同步擦除已有的摘要、域名和高亮片段。
        self.label.zeroize();
        self.note.zeroize();
        for span in &mut self.body {
            span.text.zeroize();
        }
    }
}

#[derive(Clone, Copy)]
struct LayoutMode {
    probe_files: bool,
    mask_with_note: bool,
}

fn text_height(chars: impl Iterator<Item = char>, compact: bool) -> f32 {
    let (max_lines, line_height): (usize, f32) = if compact { (2, 17.55) } else { (3, 19.17) };
    let mut lines = 1;
    let mut width = 0;
    for ch in chars {
        width += if ch.is_ascii() { 1 } else { 2 };
        if ch == '\n' || width > 46 {
            lines += 1;
            if lines == max_lines {
                break;
            }
            width = 0;
        }
    }
    (lines as f32 * line_height).ceil()
}

fn language(body: &str) -> Option<(&'static str, &'static str)> {
    let s = body.trim_start();
    if ["fn ", "pub fn ", "let ", "use std::", "impl "]
        .iter()
        .any(|p| s.starts_with(*p))
    {
        Some(("Rust", "rs"))
    } else if s.starts_with('{') && s.contains("\":") || s.starts_with("[{") {
        Some(("JSON", "json"))
    } else if s.starts_with("def ") || s.starts_with("from ") && s.contains(" import ") {
        Some(("Python", "py"))
    } else if s.starts_with("function ") || s.starts_with("const ") && s.contains('=') {
        Some(("JavaScript", "js"))
    } else if s
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("select "))
    {
        Some(("SQL", "sql"))
    } else {
        None
    }
}

fn highlighted(token: &str, body: &str, lines: usize) -> Vec<Span> {
    use highlighter::{Settings, Stream, Theme};
    let stream = |theme| {
        Stream::new(&Settings {
            token: token.into(),
            theme,
        })
    };
    let mut light = stream(Theme::InspiredGitHub);
    let mut dark = stream(Theme::Base16Ocean);
    let mut spans = Vec::new();
    for (index, line) in body.lines().take(lines).enumerate() {
        if index > 0 {
            spans.push(Span::plain("\n".into()));
        }
        for ((range, a), (_, b)) in light.highlight_line(line).zip(dark.highlight_line(line)) {
            spans.push(Span {
                text: line[range].into(),
                matched: false,
                syntax: Some((a.color(), b.color())),
            });
        }
        light.commit();
        dark.commit();
    }
    spans
}

fn classify(item: &ClipItem, masked: bool) -> (Tag, String, Option<&'static str>) {
    // 备注卡片只标明基础类型，不带原文长度、尺寸、文件数量或域名。
    if masked {
        let (tag, label) = match (item.kind.as_str(), item.sub_kind.as_str()) {
            ("image", _) => (Tag::Image, "图片"),
            ("files", _) => (Tag::Files, "文件"),
            (_, "html") => (Tag::Html, "HTML"),
            (_, "rtf") => (Tag::Rtf, "RTF"),
            (_, "email") => (Tag::Email, "邮件"),
            (_, "path") => (Tag::Files, "路径"),
            (_, "color") => (Tag::Color, "颜色"),
            (_, "url") => (Tag::Link, "链接"),
            (_, "code") => (Tag::Code, "代码"),
            _ if item.rich_flags & 1 != 0 => (Tag::Html, "HTML"),
            _ if item.rich_flags & 2 != 0 => (Tag::Rtf, "RTF"),
            _ if language(&item.preview).is_some() => (Tag::Code, "代码"),
            _ => (Tag::Text, "文本"),
        };
        return (tag, label.into(), None);
    }
    let n = item.char_count;
    let pair = if item.kind == "image" {
        (Tag::Image, format!("{}×{}", item.width, item.height))
    } else if item.kind == "files" {
        (Tag::Files, format!("{n} 个文件"))
    } else if item.rich_flags & 1 != 0 || item.sub_kind == "html" {
        (Tag::Html, format!("HTML · {n} 字"))
    } else if item.rich_flags & 2 != 0 || item.sub_kind == "rtf" {
        (Tag::Rtf, format!("RTF · {n} 字"))
    } else {
        match item.sub_kind.as_str() {
            "email" => (Tag::Email, "邮件".into()),
            "path" => (Tag::Files, "路径".into()),
            "color" => (Tag::Color, item.preview.chars().take(16).collect()),
            "url" => {
                let s = &item.preview;
                let domain = s
                    .split_once("://")
                    .map_or(s.as_str(), |(_, host)| host)
                    .split(['/', '?', '#'])
                    .next()
                    .unwrap_or_default()
                    .rsplit('@')
                    .next()
                    .unwrap_or_default();
                let domain = domain.strip_prefix("www.").unwrap_or(domain);
                let label = if domain.chars().count() > 17 {
                    format!("链接 · {}…", domain.chars().take(14).collect::<String>())
                } else {
                    format!("链接 · {domain}")
                };
                (Tag::Link, label)
            }
            _ => {
                if let Some((name, token)) = language(&item.preview) {
                    return (Tag::Code, format!("代码 · {name}"), Some(token));
                }
                (Tag::Text, format!("文本 · {n} 字"))
            }
        }
    };
    (pair.0, pair.1, None)
}

impl CardRowVm {
    fn new(
        item: &ClipItem,
        i: usize,
        query: &str,
        compact: bool,
        now: chrono::DateTime<Local>,
        mode: LayoutMode,
    ) -> Self {
        let note = item.note.trim();
        let masked = mode.mask_with_note && !note.is_empty();
        let (tag, label, syntax) = classify(item, masked);
        let max_lines = if compact { 2 } else { 3 };
        let swatch = if !masked && tag == Tag::Color {
            parse_css_color(&item.preview)
                .map(|(r, g, b, a)| Color::from_rgba8(r, g, b, a as f32 / 255.0))
        } else {
            None
        };
        // 原文或 OCR 即使命中搜索，也只能从备注中截取展示片段。
        let search = if masked { note } else { &item.match_source };
        let body = if let Some((before, hit, after)) = extract_match_snippet(search, "", query) {
            vec![
                Span::plain(before),
                Span {
                    text: hit,
                    matched: true,
                    syntax: None,
                },
                Span::plain(after),
            ]
        } else if masked {
            vec![Span::plain(note.to_owned())]
        } else if let Some(token) = syntax {
            highlighted(token, &item.preview, max_lines)
        } else if tag == Tag::Image {
            if item.ocr_text.is_empty() {
                vec![]
            } else {
                vec![Span::plain(ocr_summary(&item.ocr_text))]
            }
        } else {
            vec![Span::plain(item.preview.clone())]
        };
        let (file_missing, thumb_key) = if masked {
            (false, None)
        } else if tag == Tag::Image {
            (false, Some(item.hash.clone()))
        } else if mode.probe_files {
            assets::file_info(item)
        } else {
            (false, None)
        };
        let image_height = if masked {
            0.0
        } else if tag == Tag::Image {
            let h = item.height.max(1) as f32;
            if compact {
                (106.0 * h / item.width.max(1) as f32)
                    .min(h)
                    .min(72.0)
                    .ceil()
            } else {
                h.min(116.0)
            }
        } else if thumb_key.is_some() {
            if compact {
                44.0
            } else {
                58.0
            }
        } else {
            0.0
        };
        let body_height = if !masked && tag == Tag::Image {
            let caption = if body.is_empty() { 0.0 } else { 22.0 };
            if compact {
                image_height.max(38.0)
            } else {
                image_height + caption
            }
        } else {
            text_height(body.iter().flat_map(|span| span.text.chars()), compact).max(image_height)
        };
        let group = item.group_name.clone();
        let labels = if (masked || note.is_empty()) && group.is_empty() {
            0.0
        } else {
            24.0
        };
        let estimated_height = if compact {
            16.0 + 20.0 + 5.0
        } else {
            24.0 + 20.0 + 8.0
        } + body_height
            + labels;
        Self {
            id: item.id,
            masked,
            tag,
            label,
            swatch,
            source: item.source_app.clone(),
            source_exe_key: item.source_exe.to_ascii_lowercase(),
            thumb_key,
            file_missing,
            body,
            note: note.to_owned(),
            group,
            shortcut_slot: (i < litepaste_core::shortcuts::QUICK_COUNT).then_some(i),
            time: format_relative_time_at(item.updated_at, now),
            pinned: item.pinned,
            top_pinned: item.top_pinned,
            image_height,
            body_height,
            estimated_height,
        }
    }
}

pub struct Layout {
    pub prefix_y: Vec<f32>,
    pub rows: Vec<CardRowVm>,
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            prefix_y: vec![0.0],
            rows: Vec::new(),
        }
    }
}

// 首尾留白只属于完整列表的边界，不能随可见区的起止行移动。
fn row_padding(index: usize, len: usize, compact: bool) -> Padding {
    let half = if compact { 2.5 } else { 4. };
    Padding {
        top: half + if index == 0 { 4. } else { 0. },
        bottom: half + if index + 1 == len { 4. } else { 0. },
        left: 10.,
        right: 10.,
    }
}

impl Layout {
    pub fn new(items: &[ClipItem], query: &str, compact: bool) -> Self {
        Self::build(
            items,
            query,
            compact,
            LayoutMode {
                probe_files: false,
                mask_with_note: true,
            },
        )
    }

    /// 仅供后台查询任务使用，渲染和滚动压测使用纯内存布局。
    pub fn for_query(items: &[ClipItem], query: &str, compact: bool, mask_with_note: bool) -> Self {
        Self::build(
            items,
            query,
            compact,
            LayoutMode {
                probe_files: true,
                mask_with_note,
            },
        )
    }

    fn build(items: &[ClipItem], query: &str, compact: bool, mode: LayoutMode) -> Self {
        let mut prefix_y = Vec::with_capacity(items.len() + 1);
        let mut rows = Vec::with_capacity(items.len());
        let now = Local::now();
        prefix_y.push(0.0);
        for (i, item) in items.iter().enumerate() {
            let row = CardRowVm::new(item, i, query, compact, now, mode);
            let padding = row_padding(i, items.len(), compact);
            prefix_y.push(prefix_y[i] + row.estimated_height + padding.top + padding.bottom);
            rows.push(row);
        }
        Self { prefix_y, rows }
    }

    pub fn range(&self, offset: f32, viewport: f32) -> Range<usize> {
        let first = self
            .prefix_y
            .partition_point(|&y| y < (offset - 240.0).max(0.0))
            .saturating_sub(1);
        let last = self
            .prefix_y
            .partition_point(|&y| y < offset + viewport + 240.0)
            + 1;
        first..last.min(self.rows.len())
    }
}

pub fn view(app: &App) -> Element<'_, Msg> {
    if let Some(error) = &app.query_error {
        return container(
            column![
                skin::glyph("info", 32.0, |p| if p.dark {
                    color!(0xFCA5A5)
                } else {
                    color!(0xB91C1C)
                }),
                text("历史记录查询失败").size(15),
                text(error).size(12).center().style(|t| text::Style {
                    color: Some(skin::palette(t).muted),
                }),
                button(text("重新查询").size(13))
                    .padding([7, 18])
                    .on_press(Msg::RetryQuery),
            ]
            .spacing(12)
            .align_x(Center)
            .padding(24),
        )
        .center(Fill)
        .into();
    }
    if app.layout.rows.is_empty() {
        let filtered = !app.history.query.is_empty()
            || !app.history.source.is_empty()
            || app.history.group != 0
            || app.history.category != 0
            || app.history.favorites;
        let (title, hint) = if app.loading {
            ("正在读取历史记录…", "")
        } else if filtered {
            ("没有匹配的记录", "试试其他关键词或切换筛选条件")
        } else {
            ("剪贴板是空的", "复制文字、图片或文件后，会在这里显示")
        };
        return container(
            column![
                skin::icon(if filtered { "search" } else { "clipboard" }, 32.0),
                text(title).size(15),
                text(hint).size(12).style(|t| text::Style {
                    color: Some(skin::palette(t).muted)
                })
            ]
            .spacing(10)
            .align_x(Center),
        )
        .center(Fill)
        .into();
    }
    let compact = app.cfg.card_density == "compact";
    let palette = skin::palette(&app.theme());
    let range = app.layout.range(app.offset, app.viewport);
    let y = &app.layout.prefix_y;
    // 用记录 ID 绑定鼠标手势状态，翻页后同一屏幕位置不能继承上一条的双击。
    let mut visible = iced::widget::keyed::Column::new().width(Fill);
    let start = range.start;
    let end = range.end;
    for i in range {
        let row = &app.layout.rows[i];
        let padding = row_padding(i, app.layout.rows.len(), compact);
        if app
            .history
            .items
            .get(i)
            .is_none_or(|item| item.id != row.id || (app.is_masked(item) && !row.masked))
        {
            // 模式切换时不能用过期布局回显上一次的明文。
            visible = visible.push(
                row.id,
                container(space().height(row.estimated_height)).padding(padding),
            );
            continue;
        }
        let reveal = app
            .revealed_clip
            .as_ref()
            .filter(|clip| row.masked && clip.id == row.id && app.is_revealed(row.id));
        let card = super::clip_card::card(
            row,
            app.history.selected == i,
            compact,
            palette,
            super::clip_card::Media {
                thumb: if row.masked {
                    reveal.and_then(|clip| clip.thumb.as_ref())
                } else {
                    app.thumbs.get(&row.id)
                },
                icon: app.icons.get(&row.source_exe_key),
                ocr_busy: app.ocr_busy_ids.contains(&row.id),
                ocr_failed: app.ocr_failed_ids.contains_key(&row.id),
                revealed_text: reveal
                    .filter(|clip| clip.thumb.is_none())
                    .map(|clip| clip.text_preview.as_str()),
                card_width: app.size.width - padding.x(),
                hover_paused: app.hover_paused,
                tooltip_above: y[i] - app.offset > app.viewport - (y[i + 1] - app.offset),
                ctrl: app.registry.ctrl,
            },
            &app.cfg,
        );
        visible = visible.push(row.id, container(card).padding(padding));
    }
    let list = column![
        space().height(y[start]),
        visible,
        space().height(y[app.layout.rows.len()] - y[end])
    ]
    .width(Fill);
    let bar = scrollable::Scrollbar::new()
        .width(4)
        .scroller_width(4)
        .margin(1);
    scrollable(list)
        .id("history")
        .direction(scrollable::Direction::Vertical(bar))
        .height(Fill)
        .width(Fill)
        .on_scroll(|viewport| Msg::Scroll(viewport.absolute_offset().y, viewport.bounds().height))
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::{mouse, Event, Point, Size, Theme};
    use iced_test::Simulator;

    fn item() -> ClipItem {
        ClipItem {
            id: 42,
            hash: String::new(),
            kind: "text".into(),
            content: "private".into(),
            preview: "private".into(),
            sub_kind: String::new(),
            note: String::new(),
            source_exe: String::new(),
            match_source: String::new(),
            ocr_text: String::new(),
            image_path: String::new(),
            thumb_path: String::new(),
            width: 0,
            height: 0,
            char_count: 7,
            source_app: "记事本".into(),
            pinned: false,
            top_pinned: false,
            group_id: 0,
            group_name: String::new(),
            use_count: 0,
            rich_flags: 0,
            is_sensitive: false,
            hash_ver: 2,
            updated_at: Local::now().timestamp_millis(),
        }
    }

    #[test]
    fn virtual_padding_is_counted_once_at_each_end() {
        for (compact, gap) in [(true, 5.), (false, 8.)] {
            for len in [1, 2, 120] {
                let layout = Layout::new(&vec![item(); len], "", compact);
                let total = (layout.rows[0].estimated_height + gap) * len as f32 + 8.;
                assert_eq!(layout.prefix_y[0], 0.);
                assert_eq!(layout.prefix_y[len], total);
                assert_eq!(row_padding(0, len, compact).top, gap / 2. + 4.);
                assert_eq!(row_padding(len - 1, len, compact).bottom, gap / 2. + 4.);
            }
        }
    }

    #[test]
    fn variable_height_range_covers_scrolling_without_building_ten_thousand_widgets() {
        assert_eq!(Layout::default().range(0.0, 492.0), 0..0);
        let mut items = vec![item(); 10_000];
        for (i, item) in items.iter_mut().enumerate() {
            item.id = i as i64;
            if i % 3 == 1 {
                item.kind = "image".into();
                item.width = 4000;
                item.height = 2250;
            } else if i % 3 == 2 {
                item.note = "会议".into();
                item.preview = "第一行\n第二行\n第三行".into();
            }
        }
        for compact in [false, true] {
            let layout = Layout::new(&items, "", compact);
            let y = &layout.prefix_y;
            assert_eq!(y.len(), 10_001);
            assert!(y.windows(2).all(|pair| pair[1] > pair[0]));
            assert_eq!(layout.rows[9].shortcut_slot, Some(9));
            assert_eq!(layout.rows[10].shortcut_slot, None);
            assert_eq!(
                layout.rows[1].image_height,
                if compact { 60.0 } else { 116.0 }
            );
            for i in 0..items.len() {
                let view = layout.range(y[i], 492.0);
                assert!(view.contains(&i));
                assert!(view.len() <= 16);
                assert!(y[view.start] <= (y[i] - 240.0).max(0.0));
                assert!(view.end == items.len() || y[view.end] >= y[i] + 732.0);
            }
        }
    }

    #[test]
    fn shows_missing_source_and_live_ocr_badges_without_detail_leaks() {
        let mut app = crate::tests::sample("file-ocr-badges");
        app.cfg.card_density = "compact".into();
        let photo = app
            .history
            .items
            .iter()
            .find(|i| i.kind == "image")
            .unwrap()
            .clone();
        let mut missing = item();
        missing.id = 101;
        missing.kind = "files".into();
        missing.char_count = 1;
        missing.source_app = "资源管理器".into();
        missing.preview = "旅行计划.pdf".into();
        missing.content = app
            .storage
            .data_dir()
            .join("missing.pdf")
            .to_string_lossy()
            .into_owned();
        let mut picture = missing.clone();
        picture.id = 102;
        picture.content = app
            .storage
            .resolve_image_source_path(&photo)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        picture.preview = "海面日出.png".into();
        let mut failed = photo.clone();
        failed.id = 103;
        let thumb = app.thumbs[&photo.id].clone();
        app.thumbs.insert(picture.id, thumb.clone());
        app.thumbs.insert(failed.id, thumb);
        app.ocr_busy_ids.insert(photo.id);
        app.ocr_failed_ids
            .insert(failed.id, "private OCR detail".into());
        app.history.items = vec![picture, missing, photo, failed];
        app.history.total = app.history.items.len();
        app.layout = Layout::for_query(&app.history.items, "", true, true);
        assert!(app.layout.rows[0].image_height > 0.);
        assert!(app.layout.rows[1].file_missing);
        let mut ui = Simulator::with_size(iced::Settings::default(), app.size, view(&app));
        for badge in ["源文件已移动或删除", "识别中…", "识别失败"] {
            assert!(ui.find(badge).is_ok(), "{badge}");
        }
        assert!(ui.find("private OCR detail").is_err());
        crate::tests::capture(&app, "popup-file-ocr-badges", app.size, app.popup());
    }

    #[test]
    fn note_masks_only_the_original_and_searches_the_note_exclusively() {
        let mut clip = item();
        clip.kind = "image".into();
        clip.is_sensitive = true;
        clip.note = "  生产数据库密码  ".into();
        clip.source_exe = "Notepad.exe".into();
        clip.group_name = "项目".into();
        clip.match_source = "private match".into();
        clip.ocr_text = "private OCR".into();
        for query in ["", "private", "OCR", "数据库"] {
            let layout = Layout::for_query(std::slice::from_ref(&clip), query, false, true);
            let vm = &layout.rows[0];
            assert!(vm.masked && vm.thumb_key.is_none() && !vm.file_missing);
            assert_eq!(vm.tag, Tag::Image);
            assert_eq!(vm.label, "图片");
            assert_eq!(vm.source, "记事本");
            assert_eq!(vm.source_exe_key, "notepad.exe");
            assert_eq!(vm.group, "项目");
            assert_eq!(vm.image_height, 0.);
            assert_eq!(vm.body_height, 20.);
            let displayed: String = vm.body.iter().map(|s| s.text.as_str()).collect();
            assert_eq!(displayed, "生产数据库密码");
            assert_eq!(
                vm.body.iter().any(|s| s.matched && s.text == "数据库"),
                query == "数据库"
            );
        }
        let normal = Layout::for_query(&[clip], "", false, false);
        assert!(!normal.rows[0].masked);
        assert!(normal.rows[0].thumb_key.is_some());
        assert_eq!(normal.rows[0].note, "生产数据库密码");
    }

    #[test]
    fn note_content_uses_normal_text_height_and_generic_type_labels() {
        let mut clip = item();
        clip.note = "待处理".into();
        clip.match_source = "private match".into();
        let plain = Layout::new(&[item()], "", false);
        for (kind, subtype, preview, expected) in [
            ("text", "", "private", "文本"),
            ("text", "", "fn private() {}", "代码"),
            ("text", "url", "https://private.example/", "链接"),
            ("text", "color", "#5E5CE6", "颜色"),
            ("files", "", "private.pdf", "文件"),
            ("image", "", "private.png", "图片"),
        ] {
            clip.kind = kind.into();
            clip.sub_kind = subtype.into();
            clip.preview = preview.repeat(100);
            clip.char_count = 1000;
            clip.width = 1024;
            clip.height = 768;
            let layout = Layout::for_query(std::slice::from_ref(&clip), "private", false, true);
            assert_eq!(plain.prefix_y, layout.prefix_y);
            let vm = &layout.rows[0];
            assert!(vm.masked && vm.body.len() == 1);
            assert!(vm.swatch.is_none() && vm.thumb_key.is_none() && !vm.file_missing);
            assert_eq!(vm.label, expected);
            assert_eq!(vm.body[0].text, "待处理");
            assert!(vm.body[0].syntax.is_none());
        }
    }

    #[test]
    fn legacy_sensitive_flag_alone_does_not_hide_any_format() {
        let mut clip = item();
        clip.is_sensitive = true;
        for note in ["", " \t\n "] {
            clip.note = note.into();
            for (kind, preview, expected) in [
                ("text", "private", Tag::Text),
                ("text", "fn private() {}", Tag::Code),
                ("files", "private.pdf", Tag::Files),
                ("image", "private.png", Tag::Image),
            ] {
                clip.kind = kind.into();
                clip.preview = preview.into();
                let layout = Layout::new(std::slice::from_ref(&clip), "", false);
                let vm = &layout.rows[0];
                assert!(!vm.masked && vm.note.is_empty());
                assert_eq!(vm.tag, expected);
                if expected == Tag::Image {
                    assert!(vm.thumb_key.is_some() && vm.image_height > 0.);
                } else {
                    let rendered: String = vm.body.iter().map(|s| s.text.as_str()).collect();
                    assert_eq!(rendered, preview);
                }
            }
        }
    }

    #[test]
    fn note_hover_reveals_without_triggering_paste_or_duplicating_the_note() {
        use super::super::clip_card::{card, Media};
        let cfg = litepaste_core::storage::AppSettings::default();
        for compact in [false, true] {
            let mut clip = item();
            clip.note = "备注内容".into();
            let layout = Layout::new(&[clip], "", compact);
            let vm = &layout.rows[0];
            for revealed in [false, true] {
                let media = Media {
                    card_width: 332.,
                    revealed_text: revealed.then_some("temporary"),
                    ..Default::default()
                };
                let view = card(vm, true, compact, skin::palette(&Theme::Light), media, &cfg);
                let mut ui = Simulator::with_size(
                    iced::Settings::default(),
                    Size::new(332., vm.estimated_height),
                    view,
                );
                assert!(ui.find("private").is_err());
                assert_eq!(ui.find("temporary").is_ok(), revealed);
                assert_eq!(ui.find("备注内容").is_ok(), !revealed);
                let mut move_to = |position| {
                    ui.point_at(position);
                    ui.simulate([Event::Mouse(mouse::Event::CursorMoved { position })]);
                };
                move_to(Point::new(30., vm.estimated_height - 15.));
                move_to(Point::new(225., 20.));
                move_to(Point::new(282., 20.));
                ui.simulate(iced_test::simulator::click());
                ui.point_at(Point::new(350., 10.));
                ui.simulate([Event::Mouse(mouse::Event::CursorLeft)]);
                let events = ui.into_messages().collect::<Vec<_>>();
                assert!(
                    matches!(
                        events.as_slice(),
                        [Msg::HoverEnter(42), Msg::Favorite(42), Msg::HoverExit(42)]
                    ),
                    "{events:?}"
                );
            }
            assert_eq!(vm.body[0].text, "备注内容");
        }
    }

    #[test]
    fn hover_overlay_preserves_double_click_and_context_menu() {
        use super::super::clip_card::{card, Media};
        let mut item = item();
        item.note = "仅备注".into();
        let layout = Layout::new(&[item], "", false);
        let row = &layout.rows[0];
        let cfg = litepaste_core::storage::AppSettings::default();
        let image = iced::widget::image::Handle::from_rgba(1, 1, vec![0; 4]);
        for thumb in [None, Some(&image)] {
            let media = Media {
                thumb,
                card_width: 360.,
                revealed_text: Some("first\nsecond"),
                ..Default::default()
            };
            let view = card(row, true, false, skin::palette(&Theme::Light), media, &cfg);
            let mut ui =
                Simulator::with_size(iced::Settings::default(), Size::new(360., 310.), view);
            let position = Point::new(55., 50.);
            ui.point_at(position);
            ui.simulate([Event::Mouse(mouse::Event::CursorMoved { position })]);
            ui.simulate(iced_test::simulator::click());
            ui.simulate(iced_test::simulator::click());
            ui.simulate([Event::Mouse(mouse::Event::ButtonPressed(
                mouse::Button::Right,
            ))]);
            let events = ui.into_messages().collect::<Vec<_>>();
            assert!(
                matches!(
                    events.as_slice(),
                    [
                        Msg::HoverEnter(42),
                        Msg::Press(42),
                        Msg::Release(42),
                        Msg::Press(42),
                        Msg::Double(42),
                        Msg::Release(42),
                        Msg::Menu(42)
                    ]
                ),
                "{events:?}"
            );
        }
    }

    #[test]
    fn keyword_and_code_highlighting_preserve_text() {
        let mut item = item();
        item.preview = "fn main() {\n    let n = 12;\n}".into();
        item.match_source = item.preview.clone();
        let plain = Layout::new(std::slice::from_ref(&item), "", false);
        assert_eq!(plain.rows[0].tag, Tag::Code);
        let value: String = plain.rows[0].body.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(value, item.preview);
        assert!(plain.rows[0].body.iter().any(|s| s.syntax.is_some()));
        let result = Layout::new(&[item], "MAIN", false);
        assert!(result.rows[0]
            .body
            .iter()
            .any(|span| span.matched && span.text == "main"));
    }

    #[test]
    fn card_actions_do_not_trigger_paste_gestures() {
        let layout = Layout::new(&[item()], "", false);
        let row = &layout.rows[0];
        let mut cfg = litepaste_core::storage::AppSettings::default();
        cfg.panel_shortcuts.set("quick_1", "Alt+F3".into());
        cfg.shortcut_badges = "always".into();
        let view = super::super::clip_card::card(
            row,
            true,
            false,
            skin::palette(&Theme::Light),
            Default::default(),
            &cfg,
        );
        let mut ui = Simulator::with_size(
            iced::Settings::default(),
            Size::new(360.0, row.estimated_height),
            view,
        );
        assert!(ui.find("Alt+F3").is_ok());
        assert!(ui.find("Ctrl+1").is_err());
        let position = ui
            .find("private")
            .unwrap()
            .visible_bounds()
            .unwrap()
            .center();
        ui.point_at(position);
        ui.simulate([Event::Mouse(mouse::Event::CursorMoved { position })]);
        ui.simulate(iced_test::simulator::click());
        ui.simulate([Event::Mouse(mouse::Event::ButtonPressed(
            mouse::Button::Right,
        ))]);
        for x in [255.0, 282.0, 309.0, 336.0] {
            ui.point_at(Point::new(x, 20.0));
            ui.simulate(iced_test::simulator::click());
        }
        assert!(matches!(
            ui.into_messages().collect::<Vec<_>>().as_slice(),
            [
                Msg::HoverEnter(42),
                Msg::Press(42),
                Msg::Release(42),
                Msg::Menu(42),
                Msg::Write(42, false, true),
                Msg::Detail(42),
                Msg::Favorite(42),
                Msg::Menu(42)
            ]
        ));
    }
}
