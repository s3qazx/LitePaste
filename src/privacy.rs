//! 列表明文仅归当前揭示请求持有，不进入共享布局和缩略图缓存。
use crate::{assets, hooks, App, Msg, Page};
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

pub fn redact(item: &mut ClipItem) {
    item.content.zeroize();
    item.preview.zeroize();
    item.match_source.zeroize();
    item.ocr_text.zeroize();
    item.image_path.zeroize();
    item.thumb_path.zeroize();
}

pub fn private_image(width: u32, height: u32, pixels: Vec<u8>) -> image::Handle {
    image::Handle::from_rgba(width, height, Bytes::from_owner(Zeroizing::new(pixels)))
}

impl App {
    pub fn is_masked(&self, item: &ClipItem) -> bool {
        self.cfg.mask_with_note && !item.note.trim().is_empty()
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
        self.sync_reveal_layout();
    }

    pub fn sync_reveal_layout(&mut self) {
        self.layout.set_reveal(
            self.revealed_clip.as_ref(),
            self.cfg.card_density == "compact",
        );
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
        if !self.visible {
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
                let thumb = if assets::supports_thumbnail(&item) && valid() {
                    storage
                        .reveal_thumb_at_generation(&item, generation)
                        .map(|img| private_image(img.width(), img.height(), img.into_raw()))
                } else {
                    None
                };
                if thumb.is_none() {
                    *text_preview = std::mem::take(&mut item.preview);
                }
                redact(&mut item);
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
            self.sync_reveal_layout();
        }
        Ok(())
    }
}
