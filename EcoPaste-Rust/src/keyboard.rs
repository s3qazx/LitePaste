use crate::{shortcuts, App, Msg, Page, PreviewMsg, Role};
use iced::{keyboard::Key, widget::operation, Task};

pub fn virtual_key(key: &Key) -> u32 {
    match key.as_ref() {
        Key::Character(value) => shortcuts::key_event_to_vk(value),
        Key::Named(name) => shortcuts::key_event_to_vk(&format!("{name:?}")),
        _ => 0,
    }
}

fn first_char(vk: u32, shift: bool) -> Option<char> {
    let code = match vk {
        0x41..=0x5A => {
            if shift {
                vk
            } else {
                vk + 32
            }
        }
        0x30..=0x39 if !shift => vk,
        0x30..=0x39 => b")!@#$%^&*("[(vk - 0x30) as usize] as u32,
        0xBA..=0xC0 => (if shift { b":+<_>?~" } else { b";=,-./`" })[(vk - 0xBA) as usize] as u32,
        0xDB..=0xDE => (if shift { b"{|}\"" } else { b"[\\]'" })[(vk - 0xDB) as usize] as u32,
        _ => return None,
    };
    char::from_u32(code)
}

impl App {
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
        if !preview && !self.search_focused && !c && !a {
            if let Some(ch) = first_char(vk, s) {
                return self.type_to_search(ch.encode_utf8(&mut [0; 4]));
            }
        }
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
