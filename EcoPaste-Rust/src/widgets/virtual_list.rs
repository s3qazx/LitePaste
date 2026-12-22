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
    Sensitive,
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

fn classify(item: &ClipItem) -> (Tag, String, Option<&'static str>) {
    let n = item.char_count;
    let pair = if item.is_sensitive {
        (Tag::Sensitive, "敏感凭据已遮罩".into())
    } else if item.kind == "image" {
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
        probe_files: bool,
    ) -> Self {
        let (tag, label, syntax) = classify(item);
        let max_lines = if compact { 2 } else { 3 };
        let swatch = if tag == Tag::Color {
            parse_css_color(&item.preview)
                .map(|(r, g, b, a)| Color::from_rgba8(r, g, b, a as f32 / 255.0))
        } else {
            None
        };
        // 敏感项在切分搜索片段、色块和代码之前即短路，不生成含明文的展示缓存。
        let body = if item.is_sensitive {
            vec![Span::plain("内容已隐藏，打开详情后可查看".into())]
        } else if let Some((before, hit, after)) =
            extract_match_snippet(&item.match_source, "", query)
        {
            vec![
                Span::plain(before),
                Span {
                    text: hit,
                    matched: true,
                    syntax: None,
                },
                Span::plain(after),
            ]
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
        let (file_missing, thumb_key) = if tag == Tag::Image {
            (false, Some(item.hash.clone()))
        } else if probe_files {
            assets::file_info(item)
        } else {
            (false, None)
        };
        let image_height = if tag == Tag::Image {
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
        let line_height = if compact { 13.0 * 1.35 } else { 13.5 * 1.42 };
        let mut lines = 1;
        let mut width = 0;
        for ch in body.iter().flat_map(|span| span.text.chars()) {
            width += if ch.is_ascii() { 1 } else { 2 };
            if ch == '\n' || width > 46 {
                width = 0;
                lines += 1;
            }
        }
        let body_height = if tag == Tag::Image {
            let caption = if body.is_empty() { 0.0 } else { 22.0 };
            if compact {
                image_height.max(38.0)
            } else {
                image_height + caption
            }
        } else {
            (lines.min(max_lines) as f32 * line_height)
                .ceil()
                .max(image_height)
        };
        let safe = |value: &str| {
            if item.is_sensitive {
                String::new()
            } else {
                value.to_owned()
            }
        };
        let note = safe(&item.note);
        let group = safe(&item.group_name);
        let labels = if note.is_empty() && group.is_empty() {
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
            tag,
            label,
            swatch,
            source: safe(&item.source_app),
            source_exe_key: if item.is_sensitive {
                String::new()
            } else {
                item.source_exe.to_ascii_lowercase()
            },
            thumb_key,
            file_missing,
            body,
            note,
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
        Self::build(items, query, compact, false)
    }

    /// 仅供后台查询任务使用，渲染和滚动压测使用纯内存布局。
    pub fn for_query(items: &[ClipItem], query: &str, compact: bool) -> Self {
        Self::build(items, query, compact, true)
    }

    fn build(items: &[ClipItem], query: &str, compact: bool, probe_files: bool) -> Self {
        let mut prefix_y = Vec::with_capacity(items.len() + 1);
        let mut rows = Vec::with_capacity(items.len());
        let now = Local::now();
        prefix_y.push(0.0);
        for (i, item) in items.iter().enumerate() {
            let row = CardRowVm::new(item, i, query, compact, now, probe_files);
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
        let card = super::clip_card::card(
            row,
            app.history.selected == i,
            compact,
            palette,
            super::clip_card::Media {
                thumb: app.thumbs.get(&row.id),
                icon: app.icons.get(&row.source_exe_key),
                ocr_busy: app.ocr_busy_ids.contains(&row.id),
                ocr_failed: app.ocr_failed_ids.contains_key(&row.id),
            },
            &app.cfg,
        );
        visible = visible.push(
            row.id,
            container(card).padding(row_padding(i, app.layout.rows.len(), compact)),
        );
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
        app.layout = Layout::for_query(&app.history.items, "", true);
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
    fn masked_items_never_enter_highlight_thumbnail_or_note_paths() {
        let mut item = item();
        item.kind = "image".into();
        item.is_sensitive = true;
        item.note = "private note".into();
        item.source_exe = "secret.exe".into();
        item.group_name = "private group".into();
        item.match_source = "private match".into();
        item.ocr_text = "private OCR".into();
        let layout = Layout::new(&[item], "private", false);
        let vm = &layout.rows[0];
        assert_eq!(vm.tag, Tag::Sensitive);
        assert_eq!(vm.image_height, 0.0);
        assert!(vm.note.is_empty() && vm.group.is_empty() && vm.source.is_empty());
        assert!(vm.source_exe_key.is_empty() && vm.thumb_key.is_none() && !vm.file_missing);
        assert!(vm
            .body
            .iter()
            .all(|part| !part.matched && !part.text.contains("private")));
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
        ui.click("private").unwrap();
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
