use crate::{
    preferences::{PrefsMsg, Setting},
    skin::{self, icon, tool},
    App, Msg, Page,
};
use iced::{
    border, color,
    widget::{
        button, column, container, mouse_area, opaque, operation, pin, row, scrollable, space,
        stack, text, text_input,
    },
    Center, Color, Element, Fill, Font, Point, Task,
};
use std::borrow::Cow;

// 在最小 440 DIP 面板中，已识别图片的 14 个操作和分隔线仍可完整显示。
const ROW: f32 = 27.;
const DIVIDER: f32 = 9.;
const MENU_WIDTH: f32 = 248.;

pub struct MenuEntry<'a> {
    symbol: &'static str,
    label: &'a str,
    hint: Cow<'a, str>,
    pub msg: Msg,
    divider: bool,
    inline: bool,
}

impl<'a> MenuEntry<'a> {
    fn new(symbol: &'static str, label: &'a str, msg: Msg) -> Self {
        Self {
            symbol,
            label,
            hint: Cow::Borrowed(""),
            msg,
            divider: false,
            inline: false,
        }
    }

    fn hint(mut self, hint: impl Into<Cow<'a, str>>) -> Self {
        self.hint = hint.into();
        self
    }

    fn section(mut self) -> Self {
        self.divider = true;
        self
    }

    fn inline(mut self) -> Self {
        self.inline = true;
        self
    }

    fn height(&self) -> f32 {
        if self.inline {
            0.
        } else if self.divider {
            ROW + DIVIDER
        } else {
            ROW
        }
    }
}

/// 鼠标和键盘按相同顺序访问动作。行内按钮占独立索引，分隔线不占索引。
pub fn active_entries(app: &App) -> Vec<MenuEntry<'_>> {
    use MenuEntry as Entry;
    let key = &app.cfg.panel_shortcuts;
    let mut actions = Vec::new();
    match app.page {
        Page::Menu(id) => {
            let Some(item) = app.history.items.iter().find(|row| row.id == id) else {
                return actions;
            };
            let copy = app.cfg.auto_paste == "off";
            let masked = app.is_masked(item);
            let image = item.kind == "image" && !masked;
            let recognized = !item.ocr_text.is_empty();
            actions.push(
                Entry::new(
                    if copy { "copy" } else { "paste" },
                    if copy { "仅复制" } else { "粘贴" },
                    Msg::Write(id, false, !copy),
                )
                .hint("Enter"),
            );
            if item.kind != "image" || (image && recognized && !copy) {
                actions.push(
                    Entry::new(
                        "text",
                        if copy {
                            "复制为纯文本"
                        } else {
                            "粘贴为纯文本"
                        },
                        Msg::Write(id, true, !copy),
                    )
                    .hint(key.paste_plain.as_str()),
                );
            }
            if !copy {
                actions.push(
                    Entry::new("copy", "仅复制", Msg::Write(id, false, false))
                        .hint(key.copy_only.as_str()),
                );
            }
            let (symbol, label) = if masked {
                ("lock", "查看敏感内容")
            } else {
                ("detail", "查看详情")
            };
            actions.push(
                Entry::new(symbol, label, Msg::Detail(id))
                    .hint(key.preview.as_str())
                    .section(),
            );
            if image {
                actions.push(Entry::new(
                    "scan",
                    if recognized {
                        "重新识别文字"
                    } else {
                        "识别文字"
                    },
                    Msg::Ocr(id),
                ));
                if recognized {
                    actions.push(Entry::new(
                        "text",
                        "复制识别文字",
                        Msg::Write(id, true, false),
                    ));
                }
                actions.push(Entry::new("folder", "复制图片路径", Msg::CopyImagePath(id)));
            }
            if masked {
                let (symbol, label) = if app.is_revealed(id) {
                    ("eye-off", "隐藏遮罩内容")
                } else {
                    ("eye", "显示遮罩内容")
                };
                actions.push(Entry::new(symbol, label, Msg::ToggleReveal(id)));
            }
            actions.push(Entry::new(
                "shield",
                if item.is_sensitive {
                    "取消隐私遮罩"
                } else {
                    "设为隐私遮罩"
                },
                Msg::SetSensitive(id, !item.is_sensitive),
            ));
            if !masked {
                let external = match (item.kind.as_str(), item.sub_kind.as_str()) {
                    ("image", _) => Some("图片另存为"),
                    ("files", _) | (_, "path") => Some("显示文件位置"),
                    (_, "url") => Some("打开链接"),
                    (_, "email") => Some("发送邮件"),
                    _ => None,
                };
                if let Some(label) = external {
                    actions.push(
                        Entry::new("external", label, Msg::External(id))
                            .hint(key.ext_action.as_str()),
                    );
                }
            }
            actions.extend([
                Entry::new(
                    "star",
                    if item.pinned {
                        "取消收藏"
                    } else {
                        "收藏"
                    },
                    Msg::Favorite(id),
                )
                .hint(key.toggle_pin.as_str())
                .section(),
                Entry::new(
                    "pin",
                    if item.top_pinned {
                        "取消置顶"
                    } else {
                        "置顶"
                    },
                    Msg::Top(id),
                )
                .hint(key.toggle_top_pin.as_str()),
                Entry::new("edit", "编辑备注", Msg::EditNote(id)).hint(key.edit_note.as_str()),
                Entry::new("layers", "移至分组", Msg::Open(Page::Move(id))),
                Entry::new("delete", "删除记录", Msg::Open(Page::Delete(id)))
                    .hint(key.delete_item.as_str())
                    .section(),
            ]);
        }
        Page::Groups | Page::Move(_) => {
            if let Page::Move(id) = app.page {
                actions.push(Entry::new("minus", "移出分组", Msg::Assign(id, 0)));
            }
            for group in &app.history.groups {
                let id = group.id;
                if let Page::Move(clip) = app.page {
                    actions.push(Entry::new("layers", &group.name, Msg::Assign(clip, id)));
                } else {
                    actions.extend([
                        Entry::new("layers", &group.name, Msg::Group(id)),
                        Entry::new("edit", "重命名", Msg::Open(Page::Rename(id))).inline(),
                        Entry::new("delete", "删除分组", Msg::Open(Page::RemoveGroup(id))).inline(),
                    ]);
                }
            }
            actions.push(
                Entry::new("plus", "新建分组", Msg::Open(Page::NewGroup))
                    .hint(key.new_group.as_str()),
            );
        }
        Page::Filter => {
            actions.push(Entry::new("layers", "管理分组", Msg::Open(Page::Groups)));
            for (id, label) in [
                ("updated", "最近更新"),
                ("created", "创建时间"),
                ("use_count", "使用次数"),
            ] {
                let symbol = if app.cfg.sort_mode == id {
                    "check"
                } else {
                    "history"
                };
                let mut sort =
                    Entry::new(symbol, label, Msg::Prefs(PrefsMsg::Set(Setting::Sort(id))));
                sort.divider = id == "updated";
                actions.push(sort);
            }
            let source = &app.history.source;
            actions.push(
                Entry::new(
                    if source.is_empty() { "check" } else { "filter" },
                    "所有来源",
                    Msg::Source(String::new()),
                )
                .section(),
            );
            for (name, count) in &app.sources {
                actions.push(
                    Entry::new(
                        if source == name { "check" } else { "layers" },
                        name,
                        Msg::Source(name.clone()),
                    )
                    .hint(count.to_string()),
                );
            }
        }
        _ => {}
    }
    actions
}

fn entry<'a>(action: MenuEntry<'a>, selected: bool) -> Element<'a, Msg> {
    let danger = action.symbol == "delete";
    button(
        row![
            icon(action.symbol, 15.0),
            container(text(action.label).size(13).wrapping(text::Wrapping::None))
                .width(Fill)
                .clip(true),
            text(action.hint)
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
    .height(ROW)
    .padding([5, 8])
    .on_press(action.msg)
    .style(move |theme, status| {
        let p = skin::palette(theme);
        let over = matches!(status, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            background: if selected {
                Some(p.soft.into())
            } else {
                over.then(|| p.subtle.into())
            },
            text_color: if danger {
                if p.dark {
                    color!(0xFCA5A5)
                } else {
                    color!(0xB91C1C)
                }
            } else if selected {
                p.accent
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
    .height(DIVIDER)
    .padding([4, 5])
    .into()
}

fn visible_height(app: &App, entries: &[MenuEntry<'_>]) -> f32 {
    let padding = if matches!(app.page, Page::Menu(_)) {
        28.
    } else {
        126.
    };
    let full: f32 = entries.iter().map(MenuEntry::height).sum();
    (app.size.height - padding).max(ROW).min(full)
}

fn scroll_offset(app: &App, entries: &[MenuEntry<'_>], index: usize) -> f32 {
    // 行内的重命名和删除与左侧分组名共享同一行的下边界。
    let bottom: f32 = entries.iter().take(index + 1).map(MenuEntry::height).sum();
    let view = visible_height(app, entries);
    let full: f32 = entries.iter().map(MenuEntry::height).sum();
    (bottom - (view + ROW) / 2.).clamp(0., (full - view).max(0.))
}

pub fn reveal(app: &App, entries: &[MenuEntry<'_>], index: usize) -> Task<Msg> {
    operation::scroll_to(
        "popup-menu",
        operation::AbsoluteOffset {
            x: 0.,
            y: scroll_offset(app, entries, index),
        },
    )
}

fn menu(app: &App) -> Element<'_, Msg> {
    let entries = active_entries(app);
    if entries.is_empty() {
        return dialog(
            "记录已更新",
            text("这条记录已不在当前列表中。").size(13).into(),
        );
    }
    let height = visible_height(app, &entries);
    let mut list = column![];
    let mut actions = entries.into_iter().enumerate().peekable();
    while let Some((index, action)) = actions.next() {
        if action.divider {
            list = list.push(divider());
        }
        let mut line = row![entry(action, index == app.menu_index)]
            .spacing(4)
            .align_y(Center);
        while actions.peek().is_some_and(|(_, child)| child.inline) {
            let (slot, child) = actions.next().unwrap();
            line = line.push(tool(
                child.symbol,
                child.label,
                child.msg,
                slot == app.menu_index,
            ));
        }
        list = list.push(line);
    }
    let bar = scrollable::Scrollbar::new()
        .width(4)
        .scroller_width(4)
        .margin(1);
    let body = scrollable(list)
        .id("popup-menu")
        .direction(scrollable::Direction::Vertical(bar))
        .height(height)
        .width(Fill);
    match app.page {
        Page::Menu(_) => {
            let position = Point::new(
                app.menu_point
                    .x
                    .clamp(8., (app.size.width - MENU_WIDTH - 8.).max(8.)),
                app.menu_point
                    .y
                    .clamp(8., (app.size.height - height - 20.).max(8.)),
            );
            let content = container(body).padding(6).width(MENU_WIDTH).style(floating);
            pin(opaque(content)).position(position).into()
        }
        Page::Filter => dialog("筛选与排序", body.into()),
        Page::Groups => dialog("管理分组", body.into()),
        Page::Move(_) => dialog("移至分组", body.into()),
        _ => unreachable!(),
    }
}

fn floating(theme: &iced::Theme) -> container::Style {
    let p = skin::palette(theme);
    container::Style {
        background: Some(p.surface.into()),
        text_color: Some(p.text),
        border: border::rounded(12).color(p.line).width(1),
        shadow: p.shadow(2),
        ..Default::default()
    }
}

fn dialog<'a>(title: &str, body: Element<'a, Msg>) -> Element<'a, Msg> {
    let heading = row![
        text(title.to_owned()).size(15).width(Fill),
        tool("close", "关闭", Msg::Back, false),
    ]
    .align_y(Center);
    let content = column![heading, body,].spacing(10);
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
    dialog(title, body.into())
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
        Page::Menu(_) | Page::Filter | Page::Groups | Page::Move(_) => menu(app),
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
            dialog(title, body.into())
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{capture, sample};
    use iced::{keyboard::key::Named, Size};
    use iced_test::Simulator;
    use litepaste_core::storage::ClipGroup;

    fn press(app: &mut App, key: Named, shift: bool) {
        let vk = crate::keyboard::virtual_key(&iced::keyboard::Key::Named(key));
        assert_ne!(vk, 0);
        // 键盘订阅属于应用层，Simulator 只负责渲染和鼠标命中。
        let _ = app.key_action(vk, false, shift, false, false).unwrap();
    }

    fn image_menu() -> (App, i64) {
        let mut app = sample("image-menu");
        app.history.selected = app
            .history
            .items
            .iter()
            .position(|i| i.kind == "image")
            .unwrap();
        let id = app.selected().unwrap();
        app.size = Size::new(360., 440.);
        app.cursor = Point::new(356., 436.);
        press(&mut app, Named::F10, true);
        assert_eq!(app.page, Page::Menu(id));
        assert_eq!(app.menu_index, 0);
        (app, id)
    }

    #[test]
    fn image_menu_keyboard_and_pointer_use_the_same_actions() {
        let (mut app, id) = image_menu();
        app.history.items[app.history.selected].ocr_text.clear();
        let mut ui = Simulator::with_size(iced::Settings::default(), app.size, app.popup());
        assert!(ui.find("复制识别文字").is_err());
        ui.click("识别文字").unwrap();
        assert!(ui
            .into_messages()
            .any(|msg| matches!(msg, Msg::Ocr(clip) if clip == id)));
        let detail = active_entries(&app)
            .iter()
            .position(|e| e.label == "查看详情")
            .unwrap();
        for _ in 0..detail {
            press(&mut app, Named::ArrowDown, false);
        }
        assert_eq!(app.menu_index, detail);
        press(&mut app, Named::Enter, false);
        assert_eq!(app.preview.id, Some(id));
        let _ = app.key_action(0x1b, false, false, false, true).unwrap();
        assert!(app.preview.id.is_none());
        assert_eq!(app.page, Page::List);
        press(&mut app, Named::ContextMenu, false);
        press(&mut app, Named::Escape, false);
        assert_eq!(app.page, Page::List);
    }

    #[test]
    fn recognized_image_actions_are_hidden_for_sensitive_records() {
        let (mut app, id) = image_menu();
        app.history.items[app.history.selected].ocr_text = "示例".into();
        let entries = active_entries(&app);
        assert_eq!(
            visible_height(&app, &entries),
            entries.iter().map(MenuEntry::height).sum::<f32>()
        );
        assert!(entries
            .iter()
            .any(|e| e.label == "重新识别文字" && matches!(e.msg, Msg::Ocr(i) if i == id)));
        assert!(entries
            .iter()
            .any(|e| e.label == "复制识别文字"
                && matches!(e.msg, Msg::Write(i, true, false) if i == id)));
        assert!(entries
            .iter()
            .any(|e| matches!(e.msg, Msg::CopyImagePath(i) if i == id)));
        assert!(entries
            .iter()
            .any(|e| e.label == "设为隐私遮罩"
                && matches!(e.msg, Msg::SetSensitive(i, true) if i == id)));
        capture(&app, "popup-image-menu", app.size, app.popup());
        app.history.items[app.history.selected].is_sensitive = true;
        let protected = active_entries(&app);
        assert!(protected
            .iter()
            .any(|e| e.label == "查看敏感内容" && matches!(e.msg, Msg::Detail(i) if i == id)));
        assert!(protected.iter().any(|e| e.label == "取消隐私遮罩"
            && matches!(e.msg, Msg::SetSensitive(i, false) if i == id)));
        assert!(
            protected
                .iter()
                .any(|e| e.label == "显示遮罩内容"
                    && matches!(e.msg, Msg::ToggleReveal(i) if i == id))
        );
        assert!(!protected.iter().any(|e| matches!(
            e.msg,
            Msg::Ocr(_) | Msg::External(_) | Msg::CopyImagePath(_) | Msg::Write(_, true, _)
        )));
    }

    #[test]
    fn global_shield_keeps_permanent_and_temporary_actions_distinct() {
        let (mut app, id) = image_menu();
        app.cfg.privacy_mode = true;
        app.layout = crate::Layout::masked(&app.history.items, false);
        let mut ui = Simulator::with_size(iced::Settings::default(), app.size, app.popup());
        assert!(ui.find("识别文字").is_err());
        assert!(ui.find("图片另存为").is_err());
        ui.click("显示遮罩内容").unwrap();
        ui.click("设为隐私遮罩").unwrap();
        assert!(matches!(
            ui.into_messages().collect::<Vec<_>>().as_slice(),
            [Msg::ToggleReveal(a), Msg::SetSensitive(b, true)] if *a == id && *b == id
        ));
        capture(&app, "popup-shield-menu", app.size, app.popup());
    }

    #[test]
    fn groups_keyboard_reaches_inline_tools_and_returns_from_submenus() {
        let mut app = sample("menu-keys");
        app.history.groups = vec![ClipGroup {
            id: 17,
            name: "示例分组".into(),
            item_count: 0,
        }];
        let _ = app.open(Page::Filter).unwrap();
        press(&mut app, Named::Enter, false);
        assert_eq!(app.page, Page::Groups);
        press(&mut app, Named::Tab, true);
        assert_eq!(app.menu_index, 3);
        press(&mut app, Named::ArrowDown, false);
        assert_eq!(app.menu_index, 0);
        press(&mut app, Named::Tab, false);
        press(&mut app, Named::Enter, false);
        assert_eq!(app.page, Page::Rename(17));
        press(&mut app, Named::Escape, false);
        assert_eq!(app.menu_index, 0);
        press(&mut app, Named::End, false);
        press(&mut app, Named::ArrowUp, false);
        press(&mut app, Named::Enter, false);
        assert_eq!(app.page, Page::RemoveGroup(17));
        press(&mut app, Named::Escape, false);
        assert_eq!(app.page, Page::Groups);
        let id = app.selected().unwrap();
        let _ = app.open(Page::Move(id)).unwrap();
        press(&mut app, Named::End, false);
        press(&mut app, Named::Home, false);
        assert!(matches!(active_entries(&app)[app.menu_index].msg, Msg::Assign(i, 0) if i == id));
        press(&mut app, Named::ContextMenu, false);
        assert_eq!(app.page, Page::Menu(id));
        press(&mut app, Named::Escape, false);
        assert_eq!(app.page, Page::List);
    }

    #[test]
    fn keyboard_scroll_includes_separators_and_inline_actions() {
        let mut app = sample("menu-scroll");
        app.size = Size::new(360., 440.);
        app.sources = (1..=40).map(|i| (format!("应用 {i}"), i)).collect();
        app.history.groups = (1..=35)
            .map(|id| ClipGroup {
                id,
                name: format!("分组 {id}"),
                item_count: 0,
            })
            .collect();
        for page in [Page::Filter, Page::Groups, Page::Move(1)] {
            app.page = page;
            let entries = active_entries(&app);
            let height = visible_height(&app, &entries);
            let mut bottom = 0.;
            for (i, action) in entries.iter().enumerate() {
                bottom += action.height();
                let top = scroll_offset(&app, &entries, i);
                assert!(
                    top <= bottom - ROW && top + height >= bottom,
                    "{page:?} {i}"
                );
            }
            assert_eq!(
                scroll_offset(&app, &entries, entries.len() - 1),
                bottom - height
            );
        }
    }
}
