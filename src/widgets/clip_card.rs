//! 卡片布局只消费预计算的摘要和已解码的图片句柄。
use super::{
    filter_strip::short_label,
    virtual_list::{CardRowVm, Tag},
};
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

#[derive(Default)]
pub struct Media<'a> {
    pub thumb: Option<&'a image::Handle>,
    pub icon: Option<&'a image::Handle>,
    pub revealed_text: Option<&'a str>,
    pub ctrl: bool,
    pub ocr_busy: bool,
    pub ocr_failed: bool,
}

fn status(vm: &CardRowVm, media: &Media<'_>, p: Palette) -> Option<Element<'static, Msg>> {
    let (label, ink, base) = if vm.file_missing {
        (
            "源文件已移动或删除",
            if p.dark {
                color!(0xFCD34D)
            } else {
                color!(0x92400E)
            },
            color!(0xF59E0B),
        )
    } else if vm.tag == Tag::Image && media.ocr_busy {
        ("识别中…", p.blue(), p.accent)
    } else if vm.tag == Tag::Image && media.ocr_failed {
        (
            "识别失败",
            if p.dark {
                color!(0xFCA5A5)
            } else {
                color!(0xB91C1C)
            },
            color!(0xEF4444),
        )
    } else {
        return None;
    };
    Some(
        container(
            text(label)
                .color(ink)
                .size(11)
                .wrapping(text::Wrapping::None),
        )
        .padding([0, 6])
        .center_y(20)
        .style(move |_| container::Style {
            background: Some(base.scale_alpha(0.14).into()),
            border: border::rounded(6),
            ..Default::default()
        })
        .into(),
    )
}

fn badge(row: &CardRowVm, p: Palette) -> Element<'_, Msg> {
    let (base, dark, light) = match row.tag {
        Tag::Code => (0x10B981, 0x6EE7B7, 0x047857),
        Tag::Html | Tag::Rtf => (0x8B5CF6, 0xC4B5FD, 0x6D28D9),
        Tag::Link | Tag::Email => (0x0EA5E9, 0x7DD3FC, 0x03699F),
        Tag::Image => (0x22C55E, 0x86EFAC, 0x15803D),
        Tag::Files => (0xF59E0B, 0xFCD34D, 0x92400E),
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
    }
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
        background: Some(rgb(base).scale_alpha(0.14).into()),
        border: border::rounded(6),
        ..Default::default()
    })
    .into()
}

fn source<'a>(
    vm: &'a CardRowVm,
    media: &Media<'_>,
    p: Palette,
    show_name: bool,
) -> Element<'a, Msg> {
    let icon = if let Some(handle) = media.icon {
        image(handle.clone()).width(16).height(16).into()
    } else {
        let name = match vm.tag {
            Tag::Code => "code",
            Tag::Files => "folder",
            Tag::Image => "image",
            Tag::Link => "link",
            _ => "clipboard",
        };
        glyph(name, 15.0, move |_| p.muted)
    };
    if !show_name || vm.source.is_empty() {
        return icon;
    }
    row![
        icon,
        container(
            text(short_label(&vm.source, 11))
                .size(12)
                .color(p.muted)
                .wrapping(text::Wrapping::None)
        )
        .max_width(68)
        .clip(true)
    ]
    .spacing(5)
    .align_y(Center)
    .into()
}

fn privacy_controls<'a>(id: i64, revealed: bool, p: Palette) -> Element<'a, Msg> {
    let ink = if p.dark {
        color!(0xFDA4AF)
    } else {
        color!(0xB42336)
    };
    let shield = container(
        row![
            glyph("shield", 13., move |_| ink),
            text(if revealed {
                "临时显示中"
            } else {
                "隐私已遮罩"
            })
            .size(11)
            .color(ink)
        ]
        .spacing(4)
        .align_y(Center),
    )
    .padding([0, 7])
    .center_y(20)
    .style(move |_| container::Style {
        background: Some(color!(0xF05E70).scale_alpha(0.14).into()),
        border: border::rounded(6),
        ..Default::default()
    });
    let toggle = button(
        row![
            glyph(if revealed { "eye-off" } else { "eye" }, 14., move |_| p
                .blue()),
            text(if revealed { "隐藏" } else { "显示" }).size(11)
        ]
        .spacing(4)
        .align_y(Center),
    )
    .on_press(Msg::ToggleReveal(id))
    .padding([2, 7])
    .height(20)
    .style(move |_, status| {
        let over = matches!(status, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            background: Some(
                p.accent
                    .scale_alpha(if revealed || over { 0.18 } else { 0.08 })
                    .into(),
            ),
            text_color: p.blue(),
            border: border::rounded(6),
            ..Default::default()
        }
    });
    row![shield, toggle].spacing(5).align_y(Center).into()
}

fn header<'a>(
    vm: &'a CardRowVm,
    media: &Media<'_>,
    p: Palette,
    shortcut: Option<&'a str>,
) -> Element<'a, Msg> {
    let mut left = row![].spacing(5).align_y(Center);
    if vm.masked {
        // 显隐固定在左侧。最窄面板也能容纳右侧悬浮的五个动作。
        left = left.push(privacy_controls(vm.id, media.revealed_text.is_some(), p));
    } else {
        let state = status(vm, media, p);
        left = left
            .push(source(vm, media, p, state.is_none()))
            .push(badge(vm, p));
        if let Some(status) = state {
            left = left.push(status);
        }
    }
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
                    .wrapping(text::Wrapping::None)
                    .color(p.muted),
            )
            .padding([1, 4])
            .max_width(96)
            .clip(true)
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

fn private_body<'a>(
    vm: &CardRowVm,
    media: &Media<'a>,
    compact: bool,
    p: Palette,
) -> Element<'a, Msg> {
    if let Some(value) = media.revealed_text {
        if let Some(handle) = media.thumb {
            return image(handle.clone())
                .width(Fill)
                .height(vm.body_height)
                .content_fit(ContentFit::Contain)
                .border_radius(7)
                .into();
        }
        // 直接借用会话缓冲区，绝不把揭示内容写回布局、搜索片段或缩略图缓存。
        return container(
            text(value)
                .size(if compact { 13. } else { 13.5 })
                .line_height(Pixels(if compact { 17.55 } else { 19.17 }))
                .wrapping(text::Wrapping::WordOrGlyph)
                .width(Fill)
                .color(p.text),
        )
        .height(vm.body_height)
        .width(Fill)
        .clip(true)
        .into();
    }
    if vm.tag == Tag::Image {
        let show = button(
            row![
                glyph("lock", 15., move |_| p.muted),
                text("图片已隐私遮罩 · 点击显示").size(12)
            ]
            .align_y(Center)
            .spacing(5),
        )
        .padding([5, 9])
        .on_press(Msg::ToggleReveal(vm.id))
        .style(move |_, status| button::Style {
            text_color: p.muted,
            background: matches!(status, button::Status::Hovered | button::Status::Pressed)
                .then(|| p.subtle.into()),
            border: border::rounded(6),
            ..Default::default()
        });
        return container(show)
            .center_x(Fill)
            .center_y(vm.body_height)
            .style(move |_| container::Style {
                background: Some(p.muted.scale_alpha(0.08).into()),
                border: border::rounded(8).width(1).color(p.subtle),
                ..Default::default()
            })
            .into();
    }
    let strip = |dots: &'static str| {
        container(
            text(dots)
                .size(13)
                .font(Font::with_name("Consolas"))
                .color(p.muted.scale_alpha(0.76))
                .wrapping(text::Wrapping::None),
        )
        .center_y(if compact { 16 } else { 18 })
        .padding([0, 8])
        .style(move |_| container::Style {
            background: Some(p.muted.scale_alpha(0.09).into()),
            border: border::rounded(5),
            ..Default::default()
        })
    };
    column![
        strip("••••••••••••••••••••••••"),
        strip("••••••••••••••••••")
    ]
    .spacing(4)
    .height(vm.body_height)
    .into()
}

fn body<'a>(vm: &'a CardRowVm, compact: bool, p: Palette, media: &Media<'a>) -> Element<'a, Msg> {
    if vm.masked {
        return private_body(vm, media, compact, p);
    }
    if vm.image_height == 0.0 {
        return container(lines(vm, compact, p))
            .clip(true)
            .width(Fill)
            .height(vm.body_height)
            .into();
    }
    let width = if vm.tag == Tag::Files {
        iced::Length::Fixed(vm.image_height)
    } else if compact {
        iced::Length::Fixed(106.0)
    } else {
        Fill
    };
    let photo: Element<'_, Msg> = if let Some(handle) = media.thumb {
        image(handle.clone())
            .width(width)
            .height(vm.image_height)
            .content_fit(if vm.tag == Tag::Files {
                ContentFit::ScaleDown
            } else {
                ContentFit::Contain
            })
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
    if compact || vm.tag == Tag::Files {
        let caption = if vm.body.is_empty() {
            text("空格查看原图").size(12).color(p.muted).into()
        } else {
            lines(vm, compact, p)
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

fn actions<'a>(vm: &CardRowVm, copy: bool, revealed: bool, p: Palette) -> Element<'a, Msg> {
    let id = vm.id;
    let mut controls = row![].spacing(1);
    if vm.masked {
        controls = controls.push(tool(
            if revealed { "eye-off" } else { "eye" },
            if revealed {
                "隐藏遮罩内容"
            } else {
                "显示遮罩内容"
            },
            Msg::ToggleReveal(id),
            revealed,
        ));
    }
    let controls = controls.extend([
        tool(
            if copy { "copy" } else { "paste" },
            if copy { "仅复制" } else { "粘贴" },
            Msg::Write(id, false, !copy),
            false,
        ),
        tool("detail", "查看详情", Msg::Detail(id), false),
        tool(
            "star",
            if vm.pinned { "取消收藏" } else { "收藏" },
            Msg::Favorite(id),
            vm.pinned,
        ),
        tool("more", "更多操作", Msg::Menu(id), false),
    ]);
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
    media: Media<'a>,
    cfg: &'a litepaste_core::storage::AppSettings,
) -> Element<'a, Msg> {
    let id = vm.id;
    let shortcut = vm
        .shortcut_slot
        .filter(|_| {
            cfg.shortcut_badges == "always" || (cfg.shortcut_badges == "hold_ctrl" && media.ctrl)
        })
        .and_then(|index| cfg.panel_shortcuts.quick_label(index));
    let mut content = column![
        header(vm, &media, p, shortcut),
        space().height(if compact { 5 } else { 8 }),
        body(vm, compact, p, &media),
    ]
    .width(Fill);
    if vm.masked || !vm.group.is_empty() || !vm.note.is_empty() {
        let mut labels = row![].spacing(5).align_y(Center).height(19);
        if vm.masked {
            labels = labels.push(source(vm, &media, p, true)).push(badge(vm, p));
        }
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
        content = content
            .push(space().height(5))
            .push(container(labels).width(Fill).clip(true));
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
    hover(
        base,
        actions(
            vm,
            cfg.auto_paste == "off",
            media.revealed_text.is_some(),
            p,
        ),
    )
}
