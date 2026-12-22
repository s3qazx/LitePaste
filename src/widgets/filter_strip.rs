use crate::{
    history::CATEGORIES,
    skin::{self, tool},
    App, Msg, Page,
};
use iced::{
    border, gradient,
    mouse::ScrollDelta,
    widget::{button, container, mouse_area, row, scrollable, space, stack, text, tooltip},
    Center, Element, Fill, Font, Padding,
};
use litepaste_core::shortcuts::{EXTENDED_SPECS, PANEL_SPECS};
use std::borrow::Cow;

fn chip<'a>(
    label: &'a str,
    count: Option<usize>,
    selected: bool,
    msg: Msg,
    inset: u16,
) -> Element<'a, Msg> {
    let mut content = row![].spacing(3).align_y(Center);
    if label.is_empty() {
        content = content.push(if selected {
            skin::accent_icon("star", 15.0)
        } else {
            skin::icon("star", 15.0)
        });
    } else {
        content = content.push(text(label).size(12).wrapping(text::Wrapping::None));
    }
    if let Some(count) = count {
        content = content.push(
            container(text(count).size(11).font(Font::with_name("Consolas")))
                .padding([0, 4])
                .center_y(15)
                .style(move |theme| {
                    let p = skin::palette(theme);
                    container::Style {
                        background: Some(
                            if selected {
                                p.accent.scale_alpha(0.13)
                            } else {
                                p.subtle
                            }
                            .into(),
                        ),
                        border: border::rounded(7),
                        ..Default::default()
                    }
                }),
        );
    }
    button(container(content).center_y(25))
        .padding([0, inset])
        .on_press(msg)
        .style(move |theme, status| {
            let p = skin::palette(theme);
            let over = matches!(status, button::Status::Hovered | button::Status::Pressed);
            button::Style {
                text_color: if selected { p.blue() } else { p.muted },
                background: (selected || over).then(|| {
                    if selected {
                        p.accent.scale_alpha(0.12)
                    } else {
                        p.subtle
                    }
                    .into()
                }),
                border: border::rounded(13),
                ..Default::default()
            }
        })
        .into()
}

/// 窄栏保留省略号位置，完整原文由提示显示。
pub fn short_label(source: &str, limit: usize) -> Cow<'_, str> {
    let mut units = 0;
    let mut cut = 0;
    for (i, c) in source.char_indices() {
        if matches!(c, '\n' | '\r') {
            return Cow::Owned(format!("{}…", source[..i].trim_end()));
        }
        units += if c.is_ascii() { 1 } else { 2 };
        if units + 2 <= limit {
            cut = i + c.len_utf8();
        } else if units > limit {
            return Cow::Owned(format!("{}…", source[..cut].trim_end()));
        }
    }
    Cow::Borrowed(source)
}

fn source_chip(source: &str) -> Element<'_, Msg> {
    let label = row![
        skin::accent_icon("filter", 13.),
        text(short_label(source, 10))
            .size(12)
            .wrapping(text::Wrapping::None),
        skin::accent_icon("close", 12.),
    ]
    .spacing(4)
    .align_y(Center);
    let clear = button(container(label).center_y(25))
        .padding([0, 7])
        .on_press(Msg::Source(String::new()))
        .style(|theme, status| {
            let p = skin::palette(theme);
            let over = matches!(status, button::Status::Hovered | button::Status::Pressed);
            button::Style {
                text_color: p.blue(),
                background: Some(p.accent.scale_alpha(if over { 0.2 } else { 0.12 }).into()),
                border: border::rounded(13),
                ..Default::default()
            }
        });
    let hint = container(text(format!("清除来源筛选 · {source}")).size(12)).max_width(250);
    tooltip(clear, hint, tooltip::Position::Bottom)
        .gap(4)
        .delay(std::time::Duration::from_millis(420))
        .style(|theme| {
            let p = skin::palette(theme);
            container::Style {
                background: Some(p.text.into()),
                text_color: Some(p.surface),
                border: border::rounded(5),
                ..Default::default()
            }
        })
        .into()
}

fn filter_hint(app: &App) -> &'static str {
    let cfg = &app.cfg;
    let available = |key: &str| {
        ![&cfg.wake_hotkey, &cfg.settings_hotkey, &cfg.pause_hotkey]
            .iter()
            .any(|bound| bound.eq_ignore_ascii_case(key))
            && !PANEL_SPECS.iter().chain(&EXTENDED_SPECS).any(|spec| {
                cfg.panel_shortcuts
                    .get(spec.id)
                    .is_some_and(|bound| bound.eq_ignore_ascii_case(key))
            })
    };
    match (available("Ctrl+L"), available("Ctrl+G")) {
        (true, true) => "筛选来源 Ctrl+L · 管理分组 Ctrl+G",
        (true, false) => "筛选来源 Ctrl+L · 管理分组",
        (false, true) => "筛选来源 · 管理分组 Ctrl+G",
        (false, false) => "筛选来源与管理分组",
    }
}

fn divider<'a>() -> Element<'a, Msg> {
    container(space())
        .width(1)
        .height(15)
        .style(|theme| skin::palette(theme).line.into())
        .into()
}

pub fn view(app: &App) -> Element<'_, Msg> {
    let h = &app.history;
    let inset = if app.size.width < 372. && h.source.chars().count() > 5 {
        5
    } else if app.size.width < 372. || !h.source.is_empty() {
        3
    } else if app.size.width < 406. {
        4
    } else {
        7
    };
    let mut chips = row![].spacing(2).padding([0, 6]).align_y(Center);
    for (i, name) in CATEGORIES.iter().enumerate() {
        chips = chips.push(chip(
            if i == 0 { "全部" } else { name },
            None,
            h.category == i,
            Msg::Category(i),
            inset,
        ));
    }
    chips = chips.push(chip(
        "",
        None,
        h.favorites,
        Msg::Group(if h.favorites { 0 } else { -1 }),
        inset,
    ));
    if !h.groups.is_empty() {
        chips = chips.push(container(divider()).padding([0, 3]));
    }
    for group in &h.groups {
        let active = h.group == group.id;
        chips = chips.push(chip(
            &group.name,
            Some(group.item_count),
            active,
            Msg::Group(if active { 0 } else { group.id }),
            inset,
        ));
    }
    let wheel = mouse_area(chips).on_scroll(|delta| {
        Msg::FilterScroll(match delta {
            ScrollDelta::Lines { x, y } => -(if x.abs() > y.abs() { x } else { y }) * 48.0,
            ScrollDelta::Pixels { x, y } => -(if x.abs() > y.abs() { x } else { y }),
        })
    });
    let filters = scrollable(wheel)
        .id("filters")
        .width(Fill)
        .height(26)
        .direction(scrollable::Direction::Horizontal(
            scrollable::Scrollbar::hidden(),
        ));
    // 末尾的 6 DIP 留白让最后一个计数完整露出，滚动中半露的标签渐隐。
    let fade = container(space()).width(6).height(26).style(|theme| {
        let bg = skin::palette(theme).bg;
        container::Style {
            background: Some(
                gradient::Linear::new(std::f32::consts::FRAC_PI_2)
                    .add_stop(0., bg.scale_alpha(0.))
                    .add_stop(1., bg)
                    .into(),
            ),
            ..Default::default()
        }
    });
    let scroll = stack![filters, row![space().width(Fill), fade]].width(Fill);
    let mut strip = row![].spacing(2).align_y(Center);
    if !h.source.is_empty() {
        strip = strip.push(container(source_chip(&h.source)).padding(Padding::default().left(6)));
    }
    let strip = strip
        .push(scroll)
        .push(divider())
        .push(tool("plus", "新建分组", Msg::Open(Page::NewGroup), false))
        .push(tool(
            "filter",
            filter_hint(app),
            Msg::Open(Page::Filter),
            !h.source.is_empty(),
        ));
    container(strip)
        .padding(Padding::default().left(4).right(9))
        .center_y(35)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::sample;
    use iced::Size;
    use iced_test::Simulator;
    use litepaste_core::storage::ClipGroup;

    #[test]
    fn compact_strip_keeps_trailing_counter_and_source_clear_reachable() {
        let mut app = sample("source-chip");
        app.history.groups = vec![
            ClipGroup {
                id: 51,
                name: "开发".into(),
                item_count: 4,
            },
            ClipGroup {
                id: 52,
                name: "旅行".into(),
                item_count: 7,
            },
        ];
        let settings = || iced::Settings {
            default_font: crate::launch::FONT,
            ..Default::default()
        };
        for width in [360., 380., 420.] {
            app.size = Size::new(width, 440.);
            let mut ui = Simulator::with_size(settings(), Size::new(width, 35.), view(&app));
            let last = ui.click("7").unwrap();
            assert!((last.visible_bounds().unwrap().width - last.bounds().width).abs() < 0.5);
            assert!(ui.into_messages().any(|msg| matches!(msg, Msg::Group(52))));
        }
        app.history.source = "Visual Studio Code".into();
        let mut ui = Simulator::with_size(settings(), Size::new(360., 35.), view(&app));
        let source = ui.click("Visual S…").unwrap();
        assert!((source.visible_bounds().unwrap().width - source.bounds().width).abs() < 0.5);
        assert!(ui
            .into_messages()
            .any(|msg| matches!(msg, Msg::Source(s) if s.is_empty())));
    }

    #[test]
    fn filter_hint_hides_overridden_bindings() {
        let mut app = sample("source-hint");
        assert!(filter_hint(&app).contains("Ctrl+L") && filter_hint(&app).contains("Ctrl+G"));
        app.cfg.panel_shortcuts.set("quick_7", "Ctrl+G".into());
        assert!(filter_hint(&app).contains("Ctrl+L") && !filter_hint(&app).contains("Ctrl+G"));
        app.cfg.settings_hotkey = "Ctrl+L".into();
        assert!(!filter_hint(&app).contains("Ctrl+L"));
        assert_eq!(short_label("微信", 10), "微信");
        assert_eq!(short_label("超出宽度的中文应用名", 10), "超出宽度…");
    }
}
