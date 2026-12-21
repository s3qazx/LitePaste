//! 卡片布局只消费预计算的摘要和已解码的图片句柄。
use super::virtual_list::{CardRowVm, Tag};
use crate::{
    skin::{glyph, tool, Palette},
    Msg,
};
use iced::{
    border, color, mouse,
    widget::{
        button, column, container, hover, image, mouse_area, rich_text, row, space, span, stack,
        text,
    },
    Center, Color, ContentFit, Element, Fill, Font, Pixels,
};

fn badge(row: &CardRowVm, p: Palette) -> Element<'_, Msg> {
    let (base, dark, light) = match row.tag {
        Tag::Code => (0x10B981, 0x6EE7B7, 0x047857),
        Tag::Html | Tag::Rtf => (0x8B5CF6, 0xC4B5FD, 0x6D28D9),
        Tag::Link | Tag::Email => (0x0EA5E9, 0x7DD3FC, 0x03699F),
        Tag::Image => (0x22C55E, 0x86EFAC, 0x15803D),
        Tag::Files => (0xF59E0B, 0xFCD34D, 0x92400E),
        Tag::Sensitive => (0xEF4444, 0xFCA5A5, 0xB91C1C),
        _ => (0x64748B, 0xCBD5E1, 0x475569),
    };
    let rgb = |hex: u32| Color::from_rgb8((hex >> 16) as u8, (hex >> 8) as u8, hex as u8);
    let ink = rgb(if p.dark { dark } else { light });
    let mut tag = row![].spacing(4).align_y(Center);
    if let Some(c) = row.swatch {
        tag = tag.push(
            container(space())
                .width(10)
                .height(10)
                .style(move |_| container::Style {
                    background: Some(c.into()),
                    border: border::rounded(5).color(p.subtle).width(1),
                    ..Default::default()
                }),
        );
    } else if row.tag == Tag::Sensitive {
        tag = tag.push(glyph("shield", 13.0, move |_| ink));
    }
    let alpha = if row.tag == Tag::Sensitive {
        0.15
    } else {
        0.14
    };
    container(
        tag.push(
            text(&row.label)
                .color(ink)
                .size(11)
                .wrapping(text::Wrapping::None),
        ),
    )
    .padding([0, 7])
    .center_y(20)
    .max_width(148)
    .clip(true)
    .style(move |_| container::Style {
        background: Some(rgb(base).scale_alpha(alpha).into()),
        border: border::rounded(6),
        ..Default::default()
    })
    .into()
}

fn header<'a>(
    vm: &'a CardRowVm,
    app_icon: Option<&image::Handle>,
    p: Palette,
    shortcut: Option<&'a str>,
) -> Element<'a, Msg> {
    let mut left = row![].spacing(5).align_y(Center);
    if vm.tag != Tag::Sensitive {
        if let Some(handle) = app_icon {
            left = left.push(image(handle.clone()).width(16).height(16));
        } else {
            let name = match vm.tag {
                Tag::Code => "code",
                Tag::Files => "folder",
                Tag::Image => "image",
                Tag::Link => "link",
                _ => "clipboard",
            };
            left = left.push(glyph(name, 15.0, move |_| p.muted));
        }
        if !vm.source.is_empty() {
            left = left.push(
                container(
                    text(&vm.source)
                        .size(12)
                        .color(p.muted)
                        .wrapping(text::Wrapping::None),
                )
                .max_width(68)
                .clip(true),
            );
        }
    }
    left = left.push(badge(vm, p));
    if vm.top_pinned {
        left = left.push(glyph("pin", 13.0, move |_| p.blue()));
    }
    if vm.pinned {
        left = left.push(glyph("star", 14.0, |_| color!(0xD79411)));
    }
    let mut header = row![container(left).width(Fill).clip(true)]
        .spacing(6)
        .align_y(Center);
    if let Some(shortcut) = shortcut {
        header = header.push(
            container(
                text(shortcut)
                    .size(11)
                    .font(Font::with_name("Consolas"))
                    .color(p.muted),
            )
            .padding([1, 4])
            .style(move |_| container::Style {
                background: Some(p.subtle.into()),
                border: border::rounded(4),
                ..Default::default()
            }),
        );
    }
    header
        .push(text(&vm.time).size(11).color(p.muted))
        .height(20)
        .width(Fill)
        .into()
}

fn lines(vm: &CardRowVm, compact: bool, p: Palette) -> Element<'_, Msg> {
    let (size, height) = if compact {
        (13.0, 17.55)
    } else {
        (13.5, 19.17)
    };
    if vm.body.len() == 1 && vm.tag != Tag::Code {
        return text(&vm.body[0].text)
            .size(size)
            .line_height(Pixels(height))
            .width(Fill)
            .wrapping(text::Wrapping::WordOrGlyph)
            .color(p.text)
            .into();
    }
    let spans: Vec<_> = vm
        .body
        .iter()
        .map(|part| {
            let part_color = part
                .syntax
                .and_then(|(light, dark)| if p.dark { dark } else { light });
            let value = span::<(), _>(part.text.as_str()).color(part_color.unwrap_or(p.text));
            if part.matched {
                value.background(p.highlight).border(border::rounded(3))
            } else {
                value
            }
        })
        .collect();
    let text = rich_text(spans)
        .size(size)
        .width(Fill)
        .line_height(Pixels(height))
        .wrapping(text::Wrapping::WordOrGlyph);
    if vm.tag == Tag::Code {
        text.font(Font::with_name("Consolas")).into()
    } else {
        text.into()
    }
}

fn body<'a>(
    vm: &'a CardRowVm,
    compact: bool,
    p: Palette,
    thumb: Option<&image::Handle>,
) -> Element<'a, Msg> {
    if vm.tag != Tag::Image {
        return container(lines(vm, compact, p))
            .clip(true)
            .width(Fill)
            .height(vm.body_height)
            .into();
    }
    let width = if compact {
        iced::Length::Fixed(106.0)
    } else {
        Fill
    };
    let photo: Element<'_, Msg> = if let Some(handle) = thumb {
        image(handle.clone())
            .width(width)
            .height(vm.image_height)
            .content_fit(ContentFit::Contain)
            .border_radius(7)
            .into()
    } else {
        container(glyph("image", 22.0, move |_| p.muted))
            .center_x(width)
            .center_y(vm.image_height)
            .style(move |_| container::Style {
                background: Some(p.subtle.into()),
                border: border::rounded(7),
                ..Default::default()
            })
            .into()
    };
    if compact {
        let caption = if vm.body.is_empty() {
            text("空格查看原图").size(12).color(p.muted).into()
        } else {
            lines(vm, true, p)
        };
        row![
            photo,
            container(caption).center_y(vm.body_height).clip(true)
        ]
        .spacing(10)
        .align_y(Center)
        .into()
    } else {
        let mut content = column![photo].spacing(2);
        if !vm.body.is_empty() {
            content = content.push(container(lines(vm, false, p)).height(20).clip(true));
        }
        content.into()
    }
}

fn actions<'a>(vm: &CardRowVm, copy: bool, p: Palette) -> Element<'a, Msg> {
    let id = vm.id;
    let controls = row![
        tool(
            if copy { "copy" } else { "paste" },
            if copy { "仅复制" } else { "粘贴" },
            Msg::Write(id, false, !copy),
            false
        ),
        tool("detail", "查看详情", Msg::Detail(id), false),
        tool(
            "star",
            if vm.pinned { "取消收藏" } else { "收藏" },
            Msg::Favorite(id),
            vm.pinned
        ),
        tool("more", "更多操作", Msg::Menu(id), false)
    ]
    .spacing(1);
    let pill = container(controls)
        .padding([2, 4])
        .style(move |_| container::Style {
            background: Some(p.pill.into()),
            border: border::rounded(16).width(1).color(p.subtle),
            shadow: p.shadow(1),
            ..Default::default()
        });
    container(pill).align_right(Fill).padding([5, 7]).into()
}

pub fn card<'a>(
    vm: &'a CardRowVm,
    selected: bool,
    compact: bool,
    p: Palette,
    thumb: Option<&image::Handle>,
    app_icon: Option<&image::Handle>,
    cfg: &'a litepaste_core::storage::AppSettings,
) -> Element<'a, Msg> {
    let id = vm.id;
    let shortcut = vm
        .shortcut_slot
        .and_then(|index| cfg.panel_shortcuts.quick_label(index));
    let mut content = column![
        header(vm, app_icon, p, shortcut),
        space().height(if compact { 5 } else { 8 }),
        body(vm, compact, p, thumb),
    ]
    .width(Fill);
    if !vm.group.is_empty() || !vm.note.is_empty() {
        let mut labels = row![].spacing(5).align_y(Center).height(19);
        for (name, value) in [("layers", &vm.group), ("note", &vm.note)] {
            if value.is_empty() {
                continue;
            }
            let tag = row![
                glyph(name, 12.0, move |_| p.muted),
                text(value)
                    .size(11)
                    .color(p.muted)
                    .wrapping(text::Wrapping::None)
            ]
            .align_y(Center)
            .spacing(4);
            labels = labels.push(
                container(tag)
                    .clip(true)
                    .padding([2, 5])
                    .max_width(if name == "layers" { 100 } else { 202 })
                    .style(move |_| container::Style {
                        border: border::rounded(5),
                        background: Some(p.subtle.into()),
                        ..Default::default()
                    }),
            );
        }
        content = content.push(space().height(5)).push(labels);
    }
    let area = mouse_area(
        container(content)
            .padding(if compact { [8, 11] } else { [12, 14] })
            .width(Fill)
            .height(vm.estimated_height),
    )
    .on_press(Msg::Press(id))
    .on_release(Msg::Release(id))
    .on_double_click(Msg::Double(id))
    .on_right_press(Msg::Menu(id))
    .interaction(mouse::Interaction::Pointer);
    // 内层 MouseArea 消费手势；外层只根据悬停状态绘制底色与阴影。
    let surface = button(area)
        .padding(0)
        .width(Fill)
        .height(vm.estimated_height)
        .on_press(Msg::Release(id))
        .style(move |_, status| {
            let over = matches!(status, button::Status::Hovered | button::Status::Pressed);
            let bg = if selected {
                p.soft
            } else if over {
                p.hover
            } else {
                p.surface
            };
            button::Style {
                background: Some(bg.into()),
                text_color: p.text,
                border: border::rounded(if compact { 8 } else { 10 })
                    .width(1)
                    .color(if selected {
                        p.accent.scale_alpha(0.36)
                    } else {
                        p.subtle
                    }),
                shadow: p.shadow(u8::from(over)),
                ..Default::default()
            }
        });
    let mut base = stack![surface];
    if selected {
        let mark = container(space())
            .width(3)
            .height(Fill)
            .style(move |_| container::Style {
                border: border::rounded(2),
                background: Some(p.accent.into()),
                ..Default::default()
            });
        base = base.push(container(mark).height(Fill).padding([10, 0]));
    }
    hover(base, actions(vm, cfg.auto_paste == "off", p))
}
