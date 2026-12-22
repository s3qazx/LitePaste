use super::Palette;
use crate::Msg;
use iced::widget::svg;
use iced::{Color, Element};

pub fn icon<'a>(name: &str, size: f32) -> Element<'a, Msg> {
    glyph(name, size, |p| p.muted)
}

pub fn accent_icon<'a>(name: &str, size: f32) -> Element<'a, Msg> {
    glyph(name, size, |p| p.accent)
}

pub fn glyph<'a>(name: &str, size: f32, tint: impl Fn(Palette) -> Color + 'a) -> Element<'a, Msg> {
    // 同一个图标在所有卡片之间共享 SVG 数据和渲染缓存。
    macro_rules! path {
        ($d:literal) => {{
            static HANDLE: std::sync::OnceLock<svg::Handle> = std::sync::OnceLock::new();
            HANDLE
                .get_or_init(|| {
                    let xml = concat!(
                        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">"#,
                        r#"<path fill="none" stroke="black" stroke-width="1.8" "#,
                        r#"stroke-linecap="round" stroke-linejoin="round" d=""#,
                        $d,
                        r#""/></svg>"#
                    );
                    svg::Handle::from_memory(xml.as_bytes())
                })
                .clone()
        }};
    }
    let handle = match name {
        "search" => path!("M17 10a7 7 0 1 1-14 0 7 7 0 1 1 14 0M15 15l6 6"),
        "pin" => path!("M13 3l8 8-2 1-2-1-4 5v3L5 11h3l5-4-1-2zM9 15l-6 6"),
        "settings" => path!(
            "M10 2h4l.7 2.6 2 .9 2.5-1.1 2 3.5-2 1.8v4.6l2 1.8-2 3.5-2.5-1.1-2 .9L14 22h-4l-.7-2.6-2-.9-2.5 1.1-2-3.5 2-1.8V9.7l-2-1.8 2-3.5 2.5 1.1 2-.9zM15.4 12a3.4 3.4 0 1 0-6.8 0 3.4 3.4 0 1 0 6.8 0"
        ),
        "close" => path!("M5 5l14 14M19 5L5 19"),
        "star" => path!("M12 2.5l2.9 6 6.6 1-4.8 4.7 1.1 6.6-5.8-3.1-5.8 3.1 1.1-6.6-4.8-4.7 6.6-1z"),
        "plus" => path!("M4 12h16M12 4v16"),
        "back" => path!("M20 12H4m7-7-7 7 7 7"),
        "copy" => path!("M6 15H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h8a2 2 0 0 1 2 2v1M11 9h8q2 0 2 2v8q0 2-2 2h-8q-2 0-2-2v-8q0-2 2-2z"),
        "delete" => path!("M3 6h18M9 6V3h6v3M5 6l1 13q0 2 2 2h8q2 0 2-2l1-13M10 10v7m4-7v7"),
        "more" => path!("M4.7 12h.6m6.4 0h.6m6.4 0h.6"),
        "check" => path!("M4 12l5 5L20 6"),
        "down" => path!("M5 9l7 7 7-7"),
        "up" => path!("M5 15l7-7 7 7"),
        "pause" => path!("M8 5v14m8-14v14"),
        "play" => path!("M6 4l14 8-14 8z"),
        "edit" => path!("M4 15L16 3q1-1 2 0l3 3q1 1 0 2L9 20l-6 1zM14 5l5 5"),
        "filter" => path!("M3 4h18v2l-7 8v5l-4 2v-7L3 6z"),
        "layers" => path!("M2 7l10-5 10 5-10 5zM2 12l10 5 10-5M2 17l10 5 10-5"),
        "detail" => path!("M4 4h16v16H4zM4 9h16M12 9v11M7 13h2m-2 3h2"),
        "eye" => path!("M2 12Q12-3 22 12 12 27 2 12zM15 12a3 3 0 1 0-6 0 3 3 0 1 0 6 0"),
        "eye-off" => path!("M3 3l18 18M6.2 6.2A16 16 0 0 0 2 12q7 11 15.2 5.2M10 4.8Q16.5 3.4 22 12a19 19 0 0 1-2.2 3M10 10a3 3 0 0 0 4 4"),
        "lock" => path!("M6 10h12q2 0 2 2v7q0 2-2 2H6q-2 0-2-2v-7q0-2 2-2zM8 10V7a4 4 0 0 1 8 0v3M12 14v3"),
        "image" => path!("M5 4h14q2 0 2 2v12q0 2-2 2H5q-2 0-2-2V6q0-2 2-2zM3 17l5-5 4 4 4-5 5 5M10 9a1 1 0 1 0-2 0 1 1 0 1 0 2 0"),
        "files" | "folder" => path!("M3 7q0-2 2-2h5l2 2h7q2 0 2 2v9q0 2-2 2H5q-2 0-2-2zM3 10h18"),
        "link" | "url" => path!("M9 15l6-6M12 6l2-2a4.3 4.3 0 0 1 6 6l-3 3q-2 2-4 1M12 18l-2 2a4.3 4.3 0 0 1-6-6l3-3q2-2 4-1"),
        "text" => path!("M4 5v3M4 5h16v3M12 5v14M8 19h8"),
        "keyboard" => path!("M4 5h16q2 0 2 2v10q0 2-2 2H4q-2 0-2-2V7q0-2 2-2zM6 9h.1M10 9h.1M14 9h.1M18 9h.1M6 12h.1M10 12h.1M14 12h.1M18 12h.1M8 15h8"),
        "shield" => path!("M12 2l8 3v7q0 6-8 10-8-4-8-10V5zM8 12l3 3 5-6"),
        "clipboard" | "paste" => path!("M8 5H6q-2 0-2 2v12q0 2 2 2h12q2 0 2-2V7q0-2-2-2h-2M8 3h8v4H8zM8 12h8M8 16h5"),
        "history" => path!("M3 10a9 9 0 1 1 0 5M3 5v5h5M12 7v5l4 2"),
        "scan" => path!("M3 8V4h5m8 0h5v4M3 16v4h5m8 0h5v-4M8 9h8m-4 0v7"),
        "info" => path!("M21 12a9 9 0 1 1-18 0 9 9 0 1 1 18 0M12 11v5m0-9v.5"),
        "external" => path!("M10 5H4v15h15v-6M13 3h8v8M21 3L10 14"),
        "file" => path!("M5 3h9l5 5v13H5zM14 3v6h5M9 13h6m-6 4h5"),
        "refresh" => path!("M4 9a8.6 8.6 0 0 1 16 0m-5 0h5V4M20 15a8.6 8.6 0 0 1-16 0m5 0H4v5"),
        "code" => path!("M7 6l-5 6 5 6M17 6l5 6-5 6M14 4l-4 16"),
        "download" => path!("M12 3v12m-5-5 5 5 5-5M4 16v4h16v-4"),
        "upload" => path!("M12 15V3m-5 5 5-5 5 5M4 16v4h16v-4"),
        "minus" => path!("M4 12h16"),
        "sun" => path!("M17 12a5 5 0 1 1-10 0 5 5 0 1 1 10 0M12 2v2m0 16v2M2 12h2m16 0h2M5 5l1 1m12 12 1 1M5 19l1-1M18 6l1-1"),
        "moon" => path!("M20 15A9 9 0 0 1 9 4a9 9 0 1 0 11 11z"),
        "note" => path!("M4 4h16v11l-5 5H4zM15 20v-5h5M8 9h8m-8 4h4"),
        _ => path!("M5 4h14v16H5zM9 9h6M9 13h6M9 17h3"),
    };
    svg(handle)
        .width(size)
        .height(size)
        .style(move |theme, _| svg::Style {
            color: Some(tint(super::palette(theme))),
        })
        .into()
}
