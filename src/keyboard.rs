use crate::{shortcuts, widgets::context_menu, App, Msg, Page, PreviewMsg, Role};
use iced::{keyboard::Key, widget::operation, Task};

pub fn virtual_key(key: &Key) -> u32 {
    match key.as_ref() {
        Key::Character(value) => shortcuts::key_event_to_vk(value),
        Key::Named(name) => shortcuts::key_event_to_vk(&format!("{name:?}")),
        _ => 0,
    }
}

impl App {
    fn menu_key(&mut self, vk: u32, shift: bool) -> Result<Task<Msg>, String> {
        let entries = context_menu::active_entries(self);
        if entries.is_empty() {
            return Ok(Task::none());
        }
        let count = entries.len();
        let index = self.menu_index;
        let next = match (vk, shift) {
            (0x26, false) | (0x09, true) => (index.min(count) + count - 1) % count,
            (0x28 | 0x09, false) => (index + 1) % count,
            (0x24, false) => 0,
            (0x23, false) => count - 1,
            (0x0D, false) => {
                let Some(action) = entries.get(index) else {
                    return Ok(Task::none());
                };
                return self.handle(action.msg.clone());
            }
            _ => return Ok(Task::none()),
        };
        let scroll = context_menu::reveal(self, &entries, next);
        self.menu_index = next;
        Ok(scroll)
    }

    pub fn type_to_search(&mut self, value: &str) -> Result<Task<Msg>, String> {
        self.focus_popup();
        let mut query = self.history.query.clone();
        query.push_str(value);
        Ok(Task::batch([
            self.handle(Msg::Search(query))?,
            operation::focus("search"),
        ]))
    }

    pub fn key_action(
        &mut self,
        vk: u32,
        c: bool,
        s: bool,
        a: bool,
        preview: bool,
    ) -> Result<Task<Msg>, String> {
        if !preview && !self.visible {
            return Ok(Task::none());
        }
        let plain = !c && !s && !a;
        if vk == 0x1B {
            return self.handle(if preview {
                Msg::ClosePreview
            } else {
                Msg::Back
            });
        }
        if self.page != Page::List && !preview {
            if vk == 0x5D && plain {
                return self.handle(Msg::Back);
            }
            if matches!(
                self.page,
                Page::Menu(_) | Page::Move(_) | Page::Groups | Page::Filter
            ) && !c
                && !a
            {
                return self.menu_key(vk, s);
            }
            if vk == 0x0D
                && matches!(
                    self.page,
                    Page::Delete(_) | Page::RemoveGroup(_) | Page::Clear | Page::Import
                )
            {
                return self.confirm();
            }
            return Ok(Task::none());
        }
        if preview && vk == 0x20 && plain {
            return Ok(self.close_role(Role::Preview));
        }
        if preview && c && vk == 0x43 {
            return Ok(Task::none());
        }
        if vk == 0xBC && c && !s && !a {
            return self.open(Page::Settings);
        }
        let editing = self.search_focused && !preview && !self.history.query.is_empty();
        if vk == 9 && !c && !a {
            self.history.cycle_group(s);
            return Ok(self.filter());
        }
        if plain && matches!(vk, 0x25 | 0x27) && !editing {
            return self.handle(Msg::Category(
                (self.history.category + if vk == 0x25 { 3 } else { 1 }) % 4,
            ));
        }
        let action = shortcuts::resolve_panel_action(
            vk,
            c,
            s,
            a,
            editing,
            self.history.query.is_empty(),
            self.loading,
            preview,
            &self.cfg.panel_shortcuts,
        );
        match action {
            "" if !preview && c && !s && !a && vk == 0x4C => return self.open(Page::Filter),
            "" if !preview && c && !s && !a && vk == 0x47 => return self.open(Page::Groups),
            "" if !preview && c && !s && !a && vk == 0x48 => {
                if [
                    &self.cfg.wake_hotkey,
                    &self.cfg.settings_hotkey,
                    &self.cfg.pause_hotkey,
                ]
                .iter()
                .any(|key| key.eq_ignore_ascii_case("Ctrl+H"))
                {
                    return Ok(Task::none());
                }
                return self.handle(Msg::TogglePrivacy);
            }
            "focus_search" => {
                self.focus_popup();
                return Ok(operation::focus("search").chain(operation::select_all("search")));
            }
            "open_shortcuts" => return self.open(Page::Shortcuts),
            "pin_window" => return self.handle(Msg::Pin),
            "new_group" => return self.open(Page::NewGroup),
            "toggle_fav_range" => {
                return self.handle(Msg::Group(if self.history.favorites { 0 } else { -1 }))
            }
            "undo_delete" => return self.handle(Msg::Undo),
            _ => {}
        }
        if let Some(category) = shortcuts::category_index(action) {
            return self.handle(Msg::Category(category));
        }
        let quick = shortcuts::quick_index(action);
        if self.loading && self.history.items.is_empty() && !preview {
            if vk == 0x0D || quick.is_some() || action == "preview" {
                self.pending_key = Some((vk, c, s, a));
            }
            return Ok(Task::none());
        }
        if let Some(index) = quick {
            if !preview || self.preview.ready() {
                if let Some(item) = self.history.items.get(index) {
                    return self.write(item.id, false, true);
                }
            }
            return Ok(Task::none());
        }
        if plain
            && (matches!(vk, 0x21..=0x22 | 0x26 | 0x28) || (!editing && matches!(vk, 0x23 | 0x24)))
        {
            let rows = (self.viewport
                / if self.cfg.card_density == "compact" {
                    75.
                } else {
                    98.
                })
            .floor()
            .max(1.0) as isize;
            let delta = match vk {
                0x26 => -1,
                0x28 => 1,
                0x21 => -rows,
                0x22 => rows,
                0x24 => isize::MIN,
                _ => isize::MAX,
            };
            self.history.step(delta);
            self.hide_other_reveal(self.selected());
            let mut tasks = vec![self.scroll_selected(), self.sync_preview()];
            if self.history.selected + 8 >= self.history.items.len()
                && self.history.total > self.history.items.len()
                && !self.loading
            {
                tasks.push(self.query(false, true));
            }
            return Ok(Task::batch(tasks));
        }
        if preview && !self.preview.ready() {
            return Ok(Task::none());
        }
        let Some(id) = (if preview {
            self.preview.id
        } else {
            self.selected()
        }) else {
            return Ok(Task::none());
        };
        let msg = match action {
            "paste_plain" => Msg::Write(id, true, true),
            "copy_only" => Msg::Write(id, false, false),
            "preview" if self.registry.preview.is_some() => Msg::ClosePreview,
            "preview" => Msg::Detail(id),
            "toggle_pin" => Msg::Favorite(id),
            "toggle_top_pin" => Msg::Top(id),
            "edit_note" if preview => Msg::Preview(PreviewMsg::EditNote),
            "edit_note" => Msg::EditNote(id),
            "ext_action" => Msg::External(id),
            "delete_item" => Msg::Open(Page::Delete(id)),
            _ if vk == 0x0D && plain => Msg::Write(id, false, true),
            _ if (vk == 0x79 && s) || vk == 0x5D => Msg::Menu(id),
            _ => return Ok(Task::none()),
        };
        self.handle(msg)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn list_shortcuts_reach_both_menus_without_overriding_custom_keys() {
        let mut app = crate::tests::sample("menu-shortcuts");
        for (vk, page) in [(0x47, crate::Page::Groups), (0x4C, crate::Page::Filter)] {
            assert!(crate::shortcuts::is_hook_panel_nav_key(
                vk, true, false, false, false
            ));
            let _ = app.key_action(vk, true, false, false, false).unwrap();
            assert_eq!(app.page, page);
            let _ = app.update(crate::Msg::Back);
        }
        app.cfg.panel_shortcuts.set("pin_window", "Ctrl+G".into());
        let _ = app.key_action(0x47, true, false, false, false).unwrap();
        assert!(app.pinned);
        assert_eq!(app.page, crate::Page::List);
    }

    #[test]
    fn virtual_keys_do_not_fabricate_a_us_layout_search_prefix() {
        let mut app = crate::tests::sample("native-search");
        app.search_focused = false;
        for (vk, shift) in [(0x41, false), (0x31, true), (0xBA, true)] {
            let _ = app.key_action(vk, false, shift, false, false).unwrap();
        }
        assert!(app.history.query.is_empty());
        assert!(!app.search_focused);
        let _ = app.type_to_search("É中文").unwrap();
        assert_eq!(app.history.query, "É中文");
        assert!(app.search_focused);
    }
}
