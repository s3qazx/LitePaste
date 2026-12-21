use crate::{
    history::CATEGORIES,
    skin::{self, tool},
    App, Msg, Page,
};
use iced::{
    border,
    mouse::ScrollDelta,
    widget::{button, container, mouse_area, row, scrollable, space, text},
    Center, Element, Fill, Font,
};

fn chip<'a>(label: &'a str, count: Option<usize>, selected: bool, msg: Msg) -> Element<'a, Msg> {
    let mut content = row![].spacing(4).align_y(Center);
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
        .padding([0, 7])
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

pub fn view(app: &App) -> Element<'_, Msg> {
    let h = &app.history;
    let mut chips = row![].spacing(2).align_y(Center);
    for (i, name) in CATEGORIES.iter().enumerate() {
        chips = chips.push(chip(
            if i == 0 { "全部" } else { name },
            None,
            h.category == i,
            Msg::Category(i),
        ));
    }
    chips = chips.push(chip(
        "",
        None,
        h.favorites,
        Msg::Group(if h.favorites { 0 } else { -1 }),
    ));
    if !h.groups.is_empty() {
        chips = chips.push(
            container(
                container(space())
                    .width(1)
                    .height(14)
                    .style(|theme| skin::palette(theme).line.into()),
            )
            .padding([0, 4]),
        );
    }
    for group in &h.groups {
        let active = h.group == group.id;
        chips = chips.push(chip(
            &group.name,
            Some(group.item_count),
            active,
            Msg::Group(if active { 0 } else { group.id }),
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
    container(
        row![
            filters,
            tool("plus", "新建分组", Msg::Open(Page::NewGroup), false),
            tool(
                "filter",
                "筛选来源与管理分组",
                Msg::Open(Page::Filter),
                !h.source.is_empty()
            ),
        ]
        .spacing(2)
        .align_y(Center),
    )
    .padding([0, 9])
    .center_y(36)
    .into()
}
