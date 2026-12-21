//! 跨窗口的主题与无文字工具按钮。
#[path = "icons.rs"]
mod icons;
#[path = "theme.rs"]
mod theme;

use crate::Msg;
use iced::widget::{button, container, text, tooltip};
use iced::{border, Element};
pub use icons::{accent_icon, glyph, icon};
use std::time::Duration;
pub use theme::{palette, Palette};

pub fn tool<'a>(name: &str, label: &'a str, msg: Msg, active: bool) -> Element<'a, Msg> {
    let symbol = if active {
        accent_icon(name, 16.0)
    } else {
        icon(name, 16.0)
    };
    let control = button(container(symbol).center(26))
        .padding(0)
        .on_press(msg)
        .style(move |theme, status| {
            let p = palette(theme);
            let over = matches!(status, button::Status::Hovered | button::Status::Pressed);
            button::Style {
                background: (over || active)
                    .then(|| p.accent.scale_alpha(if over { 0.16 } else { 0.1 }).into()),
                border: border::rounded(7),
                ..Default::default()
            }
        });
    tooltip(control, text(label).size(12), tooltip::Position::Bottom)
        .delay(Duration::from_millis(420))
        .gap(4)
        .style(|theme| {
            let p = palette(theme);
            container::Style {
                background: Some(p.text.into()),
                text_color: Some(p.surface),
                border: border::rounded(5),
                ..Default::default()
            }
        })
        .into()
}
