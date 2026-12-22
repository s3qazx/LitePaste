//! 列表明文仅归当前揭示请求持有，不进入共享布局和缩略图缓存。
use crate::{hooks, App, Layout, Msg, Page, Role};
use iced::{advanced::graphics::core::Bytes, widget::image, Task};
use litepaste_core::storage::ClipItem;
use std::sync::{atomic::Ordering, Arc};
use zeroize::{Zeroize, Zeroizing};

pub struct RevealedClip {
    pub id: i64,
    pub generation: u64,
    pub text_preview: Zeroizing<String>,
    pub thumb: Option<image::Handle>,
}

pub fn redact(item: &mut ClipItem, keep_note: bool) {
    item.content.zeroize();
    item.preview.zeroize();
    item.match_source.zeroize();
    item.ocr_text.zeroize();
    item.image_path.zeroize();
    item.thumb_path.zeroize();
    if !keep_note {
        item.note.zeroize();
    }
}

pub fn private_image(width: u32, height: u32, pixels: Vec<u8>) -> image::Handle {
    image::Handle::from_rgba(width, height, Bytes::from_owner(Zeroizing::new(pixels)))
}

impl App {
    pub fn is_masked(&self, item: &ClipItem) -> bool {
        self.cfg.privacy_mode || item.is_sensitive
    }

    pub fn is_revealed(&self, id: i64) -> bool {
        self.visible
            && self.revealed_clip.as_ref().is_some_and(|clip| {
                clip.id == id
                    && clip.generation == self.list_generation
                    && clip.generation == self.storage.generation()
                    && !hooks::is_maintenance_paused()
            })
    }

    pub fn clear_reveal(&mut self) {
        self.reveal_seq.fetch_add(1, Ordering::AcqRel);
        self.pending_reveal = None;
        self.revealed_clip = None;
    }

    pub fn reveal_id(&self) -> Option<i64> {
        self.pending_reveal
            .or_else(|| self.revealed_clip.as_ref().map(|c| c.id))
    }

    pub fn hide_other_reveal(&mut self, selected: Option<i64>) {
        if self.reveal_id() != selected {
            self.clear_reveal();
        }
    }

    pub fn toggle_reveal(&mut self, id: i64) -> Result<Task<Msg>, String> {
        self.check_list()?;
        if !self.visible || self.changing_mask == Some(id) {
            return Ok(Task::none());
        }
        let Some(index) = self
            .history
            .items
            .iter()
            .position(|i| i.id == id && self.is_masked(i))
        else {
            return Ok(Task::none());
        };
        self.page = Page::List;
        self.press = None;
        self.history.selected = index;
        let hide = self.reveal_id() == Some(id);
        self.clear_reveal();
        if hide {
            return Ok(Task::none());
        }
        self.relock_preview();
        self.pending_reveal = Some(id);
        let generation = self.list_generation;
        let storage = self.storage.clone();
        let seq = self.reveal_seq.clone();
        let ticket = seq.load(Ordering::Acquire);
        let read = Task::perform(
            async move {
                let valid = || {
                    seq.load(Ordering::Acquire) == ticket
                        && storage.generation() == generation
                        && !hooks::is_maintenance_paused()
                };
                if !valid() {
                    return Err("揭示请求已过期".into());
                }
                let mut item = storage.get_by_id(id)?.ok_or("记录已不存在")?;
                let mut text_preview = Zeroizing::new(String::new());
                let thumb = if item.kind == "image" && valid() {
                    storage
                        .reveal_thumb_at_generation(&item, generation)
                        .map(|img| private_image(img.width(), img.height(), img.into_raw()))
                } else {
                    *text_preview = std::mem::take(&mut item.preview);
                    None
                };
                redact(&mut item, false);
                if !valid() {
                    return Err("揭示请求已过期".into());
                }
                if item.kind == "image" && thumb.is_none() {
                    return Err("原图不可用，无法显示".into());
                }
                Ok(Arc::new(RevealedClip {
                    id,
                    generation,
                    text_preview,
                    thumb,
                }))
            },
            move |result| Msg::Revealed(ticket, result),
        );
        Ok(Task::batch([self.sync_preview(), read]))
    }

    pub fn accept_reveal(
        &mut self,
        ticket: u64,
        result: Result<Arc<RevealedClip>, String>,
    ) -> Result<(), String> {
        if ticket != self.reveal_seq.load(Ordering::Acquire) || !self.visible {
            return Ok(());
        }
        let Some(id) = self.pending_reveal.take() else {
            return Ok(());
        };
        let clip = result?;
        if clip.id == id
            && clip.generation == self.list_generation
            && self.check_list().is_ok()
            && self
                .history
                .items
                .iter()
                .any(|i| i.id == id && self.is_masked(i))
        {
            self.revealed_clip = Arc::into_inner(clip);
        }
        Ok(())
    }

    pub fn toggle_privacy(&mut self) -> Result<Task<Msg>, String> {
        let mut cfg = self.cfg.clone();
        cfg.privacy_mode = !cfg.privacy_mode;
        let save = self.save_config(cfg)?;
        self.clear_reveal();
        self.press = None;
        self.page = Page::List;
        self.edit.zeroize();
        let close = self.close_role(Role::Preview);
        if self.cfg.privacy_mode {
            // 关闭时等保存成功后再恢复内容。
            return Ok(Task::batch([close, save]));
        }
        // 开启时同一帧遮罩并作废旧的异步查询，不等待磁盘写入。
        self.cfg.privacy_mode = true;
        self.revision.fetch_add(1, Ordering::AcqRel);
        self.thumbs.clear();
        self.assets.clear();
        for item in &mut self.history.items {
            redact(item, !item.is_sensitive);
        }
        self.layout = Layout::masked(&self.history.items, self.cfg.card_density == "compact");
        Ok(Task::batch([close, save, self.query(false, false)]))
    }

    pub fn set_sensitive(&mut self, id: i64, on: bool) -> Result<Task<Msg>, String> {
        self.check_list()?;
        if !self.visible || self.changing_mask.is_some() {
            return Ok(Task::none());
        }
        let Some(index) = self
            .history
            .items
            .iter()
            .position(|i| i.id == id && i.is_sensitive != on)
        else {
            return Ok(Task::none());
        };
        self.clear_reveal();
        self.press = None;
        self.page = Page::List;
        self.changing_mask = Some(id);
        self.revision.fetch_add(1, Ordering::AcqRel);
        self.writes += 1;
        if on {
            let item = &mut self.history.items[index];
            item.is_sensitive = true;
            redact(item, false);
            self.layout
                .mask_row(index, item, self.cfg.card_density == "compact");
            self.assets.forget_id(id);
            self.thumbs.remove(&id);
        }
        let generation = self.list_generation;
        let db = self.storage.clone();
        let save = Task::perform(
            async move { db.set_item_sensitive_at_generation(id, on, generation) },
            move |r| Msg::SensitivitySaved(id, generation, r),
        );
        Ok(Task::batch([self.close_role(Role::Preview), save]))
    }

    pub fn sensitivity_saved(
        &mut self,
        id: i64,
        generation: u64,
        result: Result<(), String>,
    ) -> Task<Msg> {
        self.writes -= 1;
        self.changing_mask = None;
        if generation == self.storage.generation() {
            self.clear_reveal();
            self.assets.forget_id(id);
            self.thumbs.remove(&id);
            if let Err(error) = result {
                self.status = error;
            }
        }
        self.query(false, false)
    }
}
