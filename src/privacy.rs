//! 列表明文仅归当前揭示请求持有，不进入共享布局和缩略图缓存。
use crate::{assets, hooks, App, Msg, Page};
use iced::{advanced::graphics::core::Bytes, widget::image, Task};
use litepaste_core::storage::ClipItem;
use std::{
    sync::{atomic::Ordering, Arc},
    time::{Duration, Instant},
};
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
            && self.page == Page::List
            && self.hovered_id == Some(id)
            && self.revealed_clip.as_ref().is_some_and(|clip| {
                clip.id == id
                    && clip.generation == self.list_generation
                    && clip.generation == self.storage.generation()
                    && !hooks::is_maintenance_paused()
            })
    }

    pub fn clear_reveal(&mut self) {
        self.hovered_id = None;
        self.hover_seq = self.hover_seq.wrapping_add(1);
        self.reveal_seq.fetch_add(1, Ordering::AcqRel);
        self.pending_reveal = None;
        self.revealed_clip = None;
    }

    // 滚动会让静止指针下的卡片收到 Enter。等窗口报告实际移动后再开始计时。
    pub fn pause_hover_for_scroll(&mut self) {
        self.clear_reveal();
        self.hover_paused = true;
    }

    pub fn resume_hover(&mut self) -> Task<Msg> {
        self.hover_paused = false;
        self.hovered_id
            .take()
            .map_or_else(Task::none, |id| self.on_hover_enter(id))
    }

    pub fn hide_other_reveal(&mut self, selected: Option<i64>) {
        if self.hovered_id != selected {
            self.clear_reveal();
        }
    }

    pub fn on_hover_exit(&mut self, id: i64) {
        if self.hovered_id == Some(id) {
            self.clear_reveal();
        }
    }

    fn masked_row(&self, id: i64) -> bool {
        self.history
            .items
            .iter()
            .find(|item| item.id == id)
            .is_some_and(|item| self.is_masked(item))
    }

    pub fn on_hover_enter(&mut self, id: i64) -> Task<Msg> {
        if !self.visible || self.page != Page::List || self.hovered_id == Some(id) {
            return Task::none();
        }
        self.clear_reveal();
        self.hovered_id = Some(id);
        if self.hover_paused || !self.masked_row(id) {
            return Task::none();
        }
        let seq = self.hover_seq;
        let deadline = Instant::now() + Duration::from_millis(120);
        Task::perform(
            async move {
                std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
            },
            move |_| Msg::HoverDwell(seq, id),
        )
    }

    pub fn on_hover_dwell(&mut self, seq: u64, id: i64) -> Result<Task<Msg>, String> {
        if !self.visible
            || self.page != Page::List
            || self.hovered_id != Some(id)
            || self.hover_paused
            || self.hover_seq != seq
            || !self.masked_row(id)
            || self.check_list().is_err()
        {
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
        Ok(read)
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
        if self.hovered_id != Some(id)
            || self.page != Page::List
            || self.check_list().is_err()
            || !self.masked_row(id)
        {
            return Ok(());
        }
        let clip = result?;
        if clip.id == id && clip.generation == self.list_generation {
            self.revealed_clip = Arc::into_inner(clip);
        }
        Ok(())
    }
}
