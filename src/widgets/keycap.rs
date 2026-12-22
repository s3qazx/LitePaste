use crate::{preferences::PrefsMsg, skin::palette, Msg};
use iced::{
    border, color,
    widget::{button, container, row, text},
    Center, Color, Element, Font, Shadow, Vector,
};

pub(crate) fn binding<'a>(
    target: &'static str,
    combo: &'a str,
    recording: bool,
    pulse: bool,
    occupied: bool,
) -> Element<'a, Msg> {
    let mut keys = row![].align_y(Center).spacing(4);
    if recording {
        keys = keys.push(text("请按组合键…").size(13));
    } else if combo.is_empty() {
        keys = keys.push(text("未设置").size(13).style(|theme| text::Style {
            color: Some(palette(theme).muted),
        }));
    } else {
        for key in combo.split('+') {
            keys = keys.push(
                container(text(key).font(Font::with_name("Consolas")).size(14))
                    .padding([3, 8])
                    .style(|theme| {
                        let p = palette(theme);
                        container::Style {
                            text_color: Some(p.text),
                            background: Some(p.surface.into()),
                            border: border::rounded(6).color(p.line).width(1),
                            shadow: if crate::skin::use_shadows() {
                                Shadow {
                                    color: p.line,
                                    offset: Vector::new(0.0, 2.0),
                                    blur_radius: 0.0,
                                }
                            } else {
                                Shadow::default()
                            },
                            ..Default::default()
                        }
                    }),
            );
        }
    }
    let message = if recording {
        PrefsMsg::Cancel
    } else {
        PrefsMsg::Record(target)
    };
    let control = button(keys)
        .padding([6, 7])
        .on_press(Msg::Prefs(message))
        .style(move |theme, status| {
            let p = palette(theme);
            let hover = matches!(status, button::Status::Hovered | button::Status::Pressed);
            button::Style {
                background: (recording || hover).then_some(p.soft.into()),
                text_color: p.blue(),
                border: border::rounded(8).width(1).color(if recording {
                    p.accent.scale_alpha(if pulse { 1.0 } else { 0.35 })
                } else {
                    Color::TRANSPARENT
                }),
                ..Default::default()
            }
        });
    let mut group = row![].align_y(Center).spacing(6);
    if occupied && !recording {
        group = group.push(
            container(text("被占用").size(12))
                .padding([2, 7])
                .style(|theme| container::Style {
                    background: Some(color!(0xF59E0B).scale_alpha(0.15).into()),
                    text_color: Some(if palette(theme).dark {
                        color!(0xFCD34D)
                    } else {
                        color!(0x92400E)
                    }),
                    border: border::rounded(10),
                    ..Default::default()
                }),
        );
    }
    group.push(control).into()
}
