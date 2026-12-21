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
    Center, Color, Element, Fill, Font, Length,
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
    let hint: Element<'_, Msg> = if query.is_empty() {
        let key = &app.cfg.panel_shortcuts.focus_search;
        container(
            text(key)
                .size(11)
                .font(Font::with_name("Consolas"))
                .wrapping(text::Wrapping::None)
                .style(|t| text::Style {
                    color: Some(skin::palette(t).muted),
                }),
        )
        .max_width(57)
        .clip(true)
        .into()
    } else {
        tool("close", "清空搜索", Msg::Search(String::new()), false)
    };
    let mut editor = stack![search].width(Fill);
    if !app.search_focused {
        editor = editor.push(
            mouse_area(space().width(Fill).height(Fill))
                .on_press(Msg::Focus)
                .interaction(Interaction::Text),
        );
    }
    let field = row![icon("search", 15.0), editor, hint]
        .spacing(6)
        .align_y(Center);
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
    let p = skin::palette(&app.theme());
    let status = if !app.status.is_empty() {
        app.status.as_str()
    } else if app.paused {
        "已暂停采集"
    } else if app.demo {
        "演示模式"
    } else if !app.history.source.is_empty() {
        app.history.source.as_str()
    } else {
        ""
    };
    let label = container(
        text(status)
            .size(11)
            .color(p.muted)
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
        let key = text(&app.cfg.panel_shortcuts.undo_delete)
            .size(11)
            .font(Font::with_name("Consolas"));
        bar = bar.push(
            button(row![text("撤销").size(12), key].spacing(4).align_y(Center))
                .style(button::text)
                .padding([2, 4])
                .on_press(Msg::Undo),
        );
    }
    bar = bar
        .push(
            text(format!("共 {} 条", app.history.total))
                .size(11)
                .color(p.muted),
        )
        .push(tool(
            "keyboard",
            "快捷键速查",
            Msg::Open(Page::Shortcuts),
            false,
        ));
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

impl App {
    pub fn popup(&self) -> Element<'_, Msg> {
        let solid = self.effective_backdrop == "solid";
        let panel = column![
            header(self),
            filter_strip::view(self),
            virtual_list::view(self),
            footer(self)
        ]
        .width(Fill)
        .height(Fill);
        let base = container(panel).style(move |theme| {
            let p = skin::palette(theme);
            container::Style {
                text_color: Some(p.text),
                background: Some(if solid { p.bg } else { p.mica }.into()),
                border: border::rounded(10).width(1).color(p.subtle),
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
