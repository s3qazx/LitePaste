use crate::{
    preferences::{PrefsMsg, Setting},
    skin::{self, icon, tool},
    App, Msg, Page,
};
use iced::{
    border, color,
    widget::{
        button, column, container, mouse_area, opaque, pin, row, scrollable, space, stack, text,
        text_input,
    },
    Center, Color, Element, Fill, Font, Point,
};

fn entry<'a>(symbol: &str, name: &'a str, key: &'a str, msg: Msg) -> Element<'a, Msg> {
    let danger = symbol == "delete";
    button(
        row![
            icon(symbol, 15.0),
            container(text(name).size(13).wrapping(text::Wrapping::None))
                .width(Fill)
                .clip(true),
            text(key)
                .size(11)
                .font(Font::with_name("Consolas"))
                .style(|t| text::Style {
                    color: Some(skin::palette(t).muted),
                }),
        ]
        .spacing(8)
        .align_y(Center),
    )
    .width(Fill)
    .height(29)
    .padding([6, 8])
    .on_press(msg)
    .style(move |theme, status| {
        let p = skin::palette(theme);
        let over = matches!(status, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            background: over.then(|| p.soft.into()),
            text_color: if danger {
                if p.dark {
                    color!(0xFCA5A5)
                } else {
                    color!(0xB91C1C)
                }
            } else {
                p.text
            },
            border: border::rounded(6),
            ..Default::default()
        }
    })
    .into()
}

fn divider<'a>() -> Element<'a, Msg> {
    container(
        container(space())
            .height(1)
            .width(Fill)
            .style(|theme| skin::palette(theme).subtle.into()),
    )
    .padding([4, 5])
    .into()
}

fn menu(app: &App, id: i64) -> Element<'_, Msg> {
    let key = &app.cfg.panel_shortcuts;
    let item = app.history.items.iter().find(|item| item.id == id);
    let fav = item.is_some_and(|i| i.pinned);
    let top = item.is_some_and(|i| i.top_pinned);
    let copy = app.cfg.auto_paste == "off";
    let mut actions = column![
        entry(
            "paste",
            if copy { "仅复制" } else { "粘贴" },
            "Enter",
            Msg::Write(id, false, !copy)
        ),
        entry(
            "text",
            if copy {
                "复制为纯文本"
            } else {
                "粘贴为纯文本"
            },
            &key.paste_plain,
            Msg::Write(id, true, !copy)
        ),
    ];
    if !copy {
        actions = actions.push(entry(
            "copy",
            "仅复制",
            &key.copy_only,
            Msg::Write(id, false, false),
        ));
    }
    actions = actions
        .push(divider())
        .push(entry("detail", "查看详情", &key.preview, Msg::Detail(id)))
        .push(entry(
            "star",
            if fav { "取消收藏" } else { "收藏" },
            &key.toggle_pin,
            Msg::Favorite(id),
        ))
        .push(entry(
            "pin",
            if top { "取消置顶" } else { "置顶" },
            &key.toggle_top_pin,
            Msg::Top(id),
        ))
        .push(entry("edit", "编辑备注", &key.edit_note, Msg::EditNote(id)))
        .push(entry("layers", "移至分组", "", Msg::Open(Page::Move(id))));
    if let Some(item) = item.filter(|i| !i.is_sensitive) {
        let external = match (item.kind.as_str(), item.sub_kind.as_str()) {
            ("image", _) => Some("图片另存为"),
            ("files", _) | (_, "path") => Some("显示文件位置"),
            (_, "url") => Some("打开链接"),
            (_, "email") => Some("发送邮件"),
            _ => None,
        };
        if let Some(label) = external {
            actions = actions.push(entry("external", label, &key.ext_action, Msg::External(id)));
        }
    }
    actions = actions.push(divider()).push(entry(
        "delete",
        "删除记录",
        &key.delete_item,
        Msg::Open(Page::Delete(id)),
    ));
    let position = Point::new(
        app.menu_point
            .x
            .clamp(8.0, (app.size.width - 242.0).max(8.0)),
        app.menu_point
            .y
            .clamp(8.0, (app.size.height - 330.0).max(8.0)),
    );
    let content = container(actions).padding(6).width(234).style(floating);
    pin(opaque(content)).position(position).into()
}

fn floating(theme: &iced::Theme) -> container::Style {
    let p = skin::palette(theme);
    container::Style {
        background: Some(p.surface.into()),
        text_color: Some(p.text),
        border: border::rounded(12).color(p.subtle).width(1),
        shadow: p.shadow(2),
        ..Default::default()
    }
}

fn groups(app: &App, item: Option<i64>) -> Element<'_, Msg> {
    let mut list = column![].spacing(4);
    if let Some(id) = item {
        list = list.push(entry("minus", "移出分组", "", Msg::Assign(id, 0)));
    }
    for group in &app.history.groups {
        let id = group.id;
        let mut line = row![].spacing(4).align_y(Center);
        if let Some(item_id) = item {
            line = line.push(entry("layers", &group.name, "", Msg::Assign(item_id, id)));
        } else {
            line = line
                .push(entry("layers", &group.name, "", Msg::Group(id)))
                .push(tool("edit", "重命名", Msg::Open(Page::Rename(id)), false))
                .push(tool(
                    "delete",
                    "删除分组",
                    Msg::Open(Page::RemoveGroup(id)),
                    false,
                ));
        }
        list = list.push(line);
    }
    list.push(entry(
        "plus",
        "新建分组",
        &app.cfg.panel_shortcuts.new_group,
        Msg::Open(Page::NewGroup),
    ))
    .into()
}

fn filters(app: &App) -> Element<'_, Msg> {
    let mut list = column![
        entry("layers", "管理分组", "", Msg::Open(Page::Groups)),
        divider(),
    ];
    for (id, name) in [
        ("updated", "最近更新"),
        ("created", "创建时间"),
        ("use_count", "使用次数"),
    ] {
        list = list.push(entry(
            if app.cfg.sort_mode == id {
                "check"
            } else {
                "history"
            },
            name,
            "",
            Msg::Prefs(PrefsMsg::Set(Setting::Sort(id))),
        ));
    }
    let source = &app.history.source;
    list = list.push(divider()).push(entry(
        if source.is_empty() { "check" } else { "filter" },
        "所有来源",
        "",
        Msg::Source(String::new()),
    ));
    for (name, count) in &app.sources {
        let line = row![
            entry(
                if source == name { "check" } else { "layers" },
                name,
                "",
                Msg::Source(name.clone())
            ),
            text(count).size(12),
        ]
        .align_y(Center);
        list = list.push(line);
    }
    list.into()
}

fn dialog<'a>(app: &'a App, title: &str, body: Element<'a, Msg>) -> Element<'a, Msg> {
    let heading = row![
        text(title.to_owned()).size(15).width(Fill),
        tool("close", "关闭", Msg::Back, false),
    ]
    .align_y(Center);
    let content = column![
        heading,
        container(scrollable(body).width(Fill)).max_height((app.size.height - 126.0).max(100.0)),
    ]
    .spacing(10);
    let panel = container(content).padding(16).width(320).style(floating);
    container(opaque(panel)).center(Fill).into()
}

fn edit<'a>(app: &'a App, title: &str, hint: &str) -> Element<'a, Msg> {
    let field = text_input(hint, &app.edit)
        .id("edit")
        .padding(9)
        .size(13)
        .on_input(Msg::Edit)
        .on_submit(Msg::Save);
    let body = column![field, buttons("保存", Msg::Save)].spacing(14);
    dialog(app, title, body.into())
}

fn buttons(label: &'static str, msg: Msg) -> Element<'static, Msg> {
    row![
        space().width(Fill),
        button(text("取消").size(13))
            .padding([6, 12])
            .style(button::secondary)
            .on_press(Msg::Back),
        button(text(label).size(13)).padding([6, 12]).on_press(msg),
    ]
    .spacing(8)
    .into()
}

pub fn overlay(app: &App) -> Option<Element<'_, Msg>> {
    let front = match app.page {
        Page::Menu(id) => menu(app, id),
        Page::Filter => dialog(app, "筛选与排序", filters(app)),
        Page::Groups => dialog(app, "管理分组", groups(app, None)),
        Page::Move(id) => dialog(app, "移至分组", groups(app, Some(id))),
        Page::NewGroup => edit(app, "新建分组", "输入分组名称"),
        Page::Rename(_) => edit(app, "重命名分组", "输入分组名称"),
        Page::Note(_) => edit(app, "编辑备注", "为这条记录添加备注"),
        Page::Delete(_) | Page::Clear | Page::Import | Page::RemoveGroup(_) => {
            let (title, hint, label) = match app.page {
                Page::Delete(_) => ("删除这条记录？", "删除后可在底栏撤销。", "删除"),
                Page::Clear => ("清空历史记录？", "将移除所有未收藏的记录。", "清空"),
                Page::Import => (
                    "导入 EcoPaste 历史？",
                    "只读导入本机历史，保留现有记录。",
                    "导入",
                ),
                _ => ("删除分组？", "分组中的记录将保留在全部历史中。", "删除"),
            };
            let body = column![text(hint).size(13), buttons(label, Msg::Confirm)].spacing(16);
            dialog(app, title, body.into())
        }
        _ => return None,
    };
    let menu = matches!(app.page, Page::Menu(_));
    let backdrop = container(space())
        .width(Fill)
        .height(Fill)
        .style(move |_| container::Style {
            background: (!menu).then(|| Color::BLACK.scale_alpha(0.24).into()),
            ..Default::default()
        });
    let dismiss = mouse_area(backdrop)
        .on_press(Msg::Back)
        .on_right_press(Msg::Back);
    Some(opaque(stack![dismiss, front]))
}
