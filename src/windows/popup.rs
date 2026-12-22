use crate::{
    skin::{self, icon, tool},
    widgets::{context_menu, filter_strip, virtual_list},
    App, Msg, Page,
};
use iced::{
    border,
    mouse::Interaction,
    widget::{
        button, column, container, image, mouse_area, row, space, stack, text, text_input, tooltip,
    },
    window::Direction,
    Center, Color, Element, Fill, Length,
};
use std::sync::OnceLock;

fn logo<'a>() -> Element<'a, Msg> {
    static LOGO: OnceLock<image::Handle> = OnceLock::new();
    let handle = LOGO.get_or_init(|| {
        image::Handle::from_rgba(32, 32, litepaste_core::icon::generate_app_icon_rgba())
    });
    image(handle.clone()).width(23).height(23).into()
}

fn header(app: &App) -> Element<'_, Msg> {
    let query = &app.history.query;
    let search = text_input("搜索历史与备注…", query)
        .id("search")
        .size(13)
        .padding([5, 0])
        .on_input(Msg::Search)
        .style(|theme, _| {
            let p = skin::palette(theme);
            text_input::Style {
                background: Color::TRANSPARENT.into(),
                border: border::rounded(0),
                icon: p.muted,
                placeholder: p.muted,
                value: p.text,
                selection: p.accent.scale_alpha(0.23),
            }
        });
    let mut editor = stack![search].width(Fill);
    if !app.search_focused {
        editor = editor.push(
            mouse_area(space().width(Fill).height(Fill))
                .on_press(Msg::Focus)
                .interaction(Interaction::Text),
        );
    }
    let mut field = row![icon("search", 15.0), editor]
        .spacing(6)
        .align_y(Center);
    if !query.is_empty() {
        field = field.push(tool("close", "清空搜索", Msg::Search(String::new()), false));
    }
    let input = mouse_area(
        container(field)
            .width(Fill)
            .center_y(30)
            .padding([0, 8])
            .style(|theme| {
                let p = skin::palette(theme);
                container::Style {
                    border: border::rounded(9).color(p.line).width(1),
                    background: Some(p.surface.into()),
                    ..Default::default()
                }
            }),
    )
    .on_press(Msg::Focus);
    let controls = row![
        logo(),
        input,
        tool(
            if app.paused { "play" } else { "pause" },
            if app.paused {
                "继续采集"
            } else {
                "暂停采集"
            },
            Msg::Pause,
            app.paused
        ),
        tool(
            "pin",
            if app.pinned {
                "取消钉住窗口"
            } else {
                "钉住窗口"
            },
            Msg::Pin,
            app.pinned
        ),
        tool("settings", "偏好设置", Msg::Open(Page::Settings), false)
    ]
    .spacing(5)
    .align_y(Center);
    mouse_area(container(controls).padding([0, 10]).center_y(44))
        .on_press(Msg::Drag)
        .interaction(Interaction::Grab)
        .into()
}

fn footer(app: &App) -> Element<'_, Msg> {
    let theme = app.theme();
    let p = skin::palette(&theme);
    let status = if !app.status.is_empty() {
        app.status.as_str()
    } else if app.paused {
        "已暂停采集"
    } else if app.demo {
        "演示模式"
    } else {
        ""
    };
    let undo_width = if app.can_undo { 38. } else { 0. };
    let total = app.history.total.to_string();
    let label_width = app.size.width - 64. - total.len() as f32 * 7. - undo_width;
    let label = container(
        text(filter_strip::short_label(
            status,
            (label_width / 6.).max(6.) as usize,
        ))
        .size(11)
        .color(skin::status_color(&theme, status))
        .wrapping(text::Wrapping::None),
    )
    .width(Fill)
    .clip(true);
    let mut bar = row![].spacing(6).align_y(Center);
    if app.status.is_empty() {
        bar = bar.push(label);
    } else {
        let full = container(text(status).size(12).color(p.text)).max_width(300);
        bar = bar.push(
            tooltip(label, full, tooltip::Position::Top).style(move |_| container::Style {
                background: Some(p.surface.into()),
                border: border::rounded(6).color(p.subtle).width(1),
                ..Default::default()
            }),
        );
    }
    if app.can_undo {
        let undo = button(text("撤销").size(12))
            .style(button::text)
            .padding([2, 4])
            .on_press(Msg::Undo);
        let key = &app.cfg.panel_shortcuts.undo_delete;
        let hint = if key.is_empty() {
            "撤销删除".to_string()
        } else {
            format!("撤销删除 ({key})")
        };
        bar = bar.push(
            tooltip(undo, text(hint).size(12), tooltip::Position::Top)
                .gap(4)
                .style(move |_| container::Style {
                    background: Some(p.text.into()),
                    text_color: Some(p.surface),
                    border: border::rounded(5),
                    ..Default::default()
                }),
        );
    }
    bar = bar.push(text(format!("共 {total} 条")).size(11).color(p.muted));
    mouse_area(container(bar).padding([0, 10]).center_y(28))
        .on_press(Msg::Drag)
        .interaction(Interaction::Grab)
        .into()
}

fn edge<'a>(dir: Direction, w: Length, h: Length) -> Element<'a, Msg> {
    use Direction::*;
    let cursor = match dir {
        North | South => Interaction::ResizingVertically,
        East | West => Interaction::ResizingHorizontally,
        NorthWest | SouthEast => Interaction::ResizingDiagonallyDown,
        NorthEast | SouthWest => Interaction::ResizingDiagonallyUp,
    };
    mouse_area(space().width(w).height(h))
        .interaction(cursor)
        .on_press(Msg::ResizeEdge(dir))
        .into()
}

fn borders<'a>() -> Element<'a, Msg> {
    use Direction::*;
    let s = Length::Fixed(4.0);
    column![
        row![
            edge(NorthWest, s, s),
            edge(North, Fill, s),
            edge(NorthEast, s, s)
        ],
        row![
            edge(West, s, Fill),
            space().width(Fill).height(Fill),
            edge(East, s, Fill)
        ],
        row![
            edge(SouthWest, s, s),
            edge(South, Fill, s),
            edge(SouthEast, s, s)
        ],
    ]
    .width(Fill)
    .height(Fill)
    .into()
}

fn protection(app: &App) -> Element<'_, Msg> {
    let warning = if app.storage.is_degraded_fallback() {
        "数据库异常，已临时切入只读恢复模式"
    } else if app.storage.is_policy_untrusted() {
        "安全策略校验异常，历史写入已锁定"
    } else {
        "安全模式：已暂停采集与自动清理"
    };
    container(
        row![
            text(warning).size(12).width(Fill),
            button(text("备份与恢复").size(12))
                .padding([3, 6])
                .on_press(Msg::Open(Page::Privacy))
                .style(button::text)
        ]
        .align_y(Center),
    )
    .padding([0, 10])
    .height(32)
    .center_y(32)
    .width(Fill)
    .style(|theme| {
        let (bg, fg) = if skin::palette(theme).dark {
            (iced::color!(0x463313), iced::color!(0xffda85))
        } else {
            (iced::color!(0xfff1ca), iced::color!(0x784000))
        };
        container::Style {
            background: Some(bg.into()),
            text_color: Some(fg),
            ..Default::default()
        }
    })
    .into()
}

impl App {
    pub fn popup(&self) -> Element<'_, Msg> {
        let solid = self.effective_backdrop == "solid";
        // 筛选条的 36 DIP 中始终保留 1 DIP，滚动时只改变分隔线颜色。
        let scrolled = self.offset > 2.;
        let divider = container(space())
            .width(Fill)
            .height(1)
            .style(move |theme| {
                if scrolled {
                    skin::palette(theme).subtle.into()
                } else {
                    container::Style::default()
                }
            });
        let panel = column![header(self)]
            .extend((self.safe_mode || self.protected).then(|| protection(self)))
            .push(filter_strip::view(self))
            .push(divider)
            .push(virtual_list::view(self))
            .push(footer(self))
            .width(Fill)
            .height(Fill);
        let base = container(panel).style(move |theme| {
            let p = skin::palette(theme);
            container::Style {
                text_color: Some(p.text),
                background: Some(if solid { p.bg } else { p.mica }.into()),
                border: border::rounded(8).width(1).color(p.subtle),
                ..Default::default()
            }
        });
        let mut layers = stack![base, borders()];
        if let Some(menu) = context_menu::overlay(self) {
            layers = layers.push(menu);
        }
        layers.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{capture, sample};
    use iced::{Point, Size};
    use iced_test::{selector, Simulator};

    #[test]
    fn popup_badges_track_ctrl_and_custom_keys_without_search_or_footer_labels() {
        let mut app = sample("popup-badges");
        app.can_undo = true;
        app.cfg.panel_shortcuts.set("quick_1", "Alt+F3".into());
        for (mode, ctrl, shown) in [
            ("hide", false, false),
            ("hide", true, false),
            ("hold_ctrl", false, false),
            ("hold_ctrl", true, true),
            ("hold_ctrl", false, false),
            ("always", false, true),
        ] {
            app.cfg.shortcut_badges = mode.into();
            app.registry.ctrl = ctrl;
            let mut ui = Simulator::with_size(iced::Settings::default(), app.size, app.popup());
            assert_eq!(ui.find("Alt+F3").is_ok(), shown);
            assert!(ui.find("Ctrl+F").is_err());
            assert!(ui.find("Ctrl+Z").is_err());
            assert!(ui.find("撤销").is_ok());
        }
    }

    #[test]
    fn header_ends_with_capture_pin_and_settings() {
        let mut app = sample("popup-controls");
        app.size = Size::new(360., 600.);
        let mut ui = Simulator::with_size(iced::Settings::default(), app.size, app.popup());
        for x in [275., 306., 337.] {
            ui.point_at(Point::new(x, 22.));
            ui.simulate(iced_test::simulator::click());
        }
        assert!(matches!(
            ui.into_messages().collect::<Vec<_>>().as_slice(),
            [Msg::Pause, Msg::Pin, Msg::Open(Page::Settings)]
        ));
    }

    #[test]
    fn notes_replace_both_text_and_cached_images_even_during_layout_refresh() {
        let mut app = sample("popup-note-ui");
        app.size = Size::new(360., 600.);
        let original = app.history.items[0].preview.clone();
        app.history.items[0].note = "生产数据库密码".into();
        let photo = app
            .history
            .items
            .iter_mut()
            .find(|i| i.kind == "image")
            .unwrap();
        assert!(app.thumbs.contains_key(&photo.id));
        photo.note = "周六日出参考图".into();
        let mut stale = Simulator::with_size(iced::Settings::default(), app.size, app.popup());
        assert!(stale.find(original.as_str()).is_err());
        drop(stale);
        for compact in [false, true] {
            app.cfg.card_density = if compact { "compact" } else { "comfortable" }.into();
            app.cfg.theme_mode = if compact { "dark" } else { "light" }.into();
            app.layout = crate::Layout::new(&app.history.items, "", compact);
            let mut ui = Simulator::with_size(iced::Settings::default(), app.size, app.popup());
            assert!(ui.find(original.as_str()).is_err());
            assert!(ui.find("生产数据库密码").is_ok());
            assert!(ui.find("周六日出参考图").is_ok());
            assert!(ui.find("微信").is_ok());
            assert!(ui.find("旅行").is_ok());
            let name = if compact {
                "popup-note-ui-dark"
            } else {
                "popup-note-ui"
            };
            capture(&app, name, app.size, app.popup());
        }
    }

    #[test]
    fn popup_scroll_indicator_does_not_shift_the_viewport() {
        let mut app = sample("filter-height");
        app.size = Size::new(360., 440.);
        app.history.source = "微信".into();
        app.paused = true;
        app.can_undo = true;
        for protected in [false, true] {
            app.protected = protected;
            app.viewport = App::list_height(app.size.height, protected);
            for offset in [0., 2., 32.] {
                app.offset = offset;
                let mut ui = Simulator::with_size(
                    iced::Settings {
                        default_font: crate::launch::FONT,
                        ..Default::default()
                    },
                    app.size,
                    app.popup(),
                );
                let bounds = ui.find(selector::id("history")).unwrap().bounds();
                assert_eq!(bounds.height, app.viewport);
                assert_eq!(bounds.y, if protected { 112. } else { 80. });
                assert!(ui.find("已暂停采集").is_ok());
                assert!(ui.find("撤销").is_ok());
            }
        }
        app.protected = false;
        app.viewport = App::list_height(app.size.height, false);
        capture(&app, "popup-source-paused", app.size, app.popup());
        app.cfg.theme_mode = "dark".into();
        app.history.source = "Visual Studio Code".into();
        app.status = "图片识别失败，无法读取对应文件，请检查后再重试。".into();
        capture(&app, "popup-source-error-dark", app.size, app.popup());
    }
}
